//! Layout planning and serialization.
//!
//! Planning decides where every IFD table and value goes before anything is
//! written, so serialization is a single forward pass and the exact output
//! size is known up front. What keeps its source offset is copied from the
//! source: (with a source) the image data the model references by offset,
//! unchanged values and an unchanged thumbnail. The allocator places the
//! rest in write order, stepping over those ranges and the anchored
//! MakerNote.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use super::source::Source;
use super::{ExifWriter, MakerNotePolicy};
use crate::container::{Piece, Pieces};
use crate::error::{Error, Result};
use crate::exif::{Exif, SourceLayout};
use crate::ifd::{Entry, Ifd, IfdKind};
use crate::ranges::{any_overlap, merge_ranges, overlaps, subtract, widen};
use crate::tag::{Role, Tag, TagInfo};
use crate::tiff::{ByteOrder, Header, Type, table_len};
use crate::value::UnicodeForm;

/// Where an entry's value comes from.
#[derive(Clone)]
enum Data {
    /// Encoded bytes.
    Bytes(Vec<u8>),
    /// Encoded bytes kept at the given offset: the anchored MakerNote's.
    Anchored(Vec<u8>, u64),
    /// The source's bytes at the given offset, unchanged: copied from the
    /// source, not written.
    Copied(u64),
    /// Offsets of child IFD tables, known after layout.
    Tables(Vec<IfdKind>),
    /// Offset of the thumbnail blob, known after layout.
    ThumbnailOffset,
    /// `OffsetSchema` for a moved MakerNote: `base + (new - original)`.
    Schema { base: i32, original: u32 },
}

/// One entry to write, and where its value goes.
struct Out {
    id: u16,
    ty: Type,
    count: u32,
    data: Data,
    /// Offset of out-of-line data; unused when the value fits inline.
    at: u64,
}

impl Out {
    /// An entry of `count` values of `ty`, placed by the layout.
    const fn new(id: u16, ty: Type, count: u32, data: Data) -> Self {
        Self {
            id,
            ty,
            count,
            data,
            at: 0,
        }
    }

    fn byte_len(&self) -> u64 {
        u64::from(self.count).saturating_mul(u64::from(self.ty.size()))
    }
}

/// One IFD to write: its entries, sorted by tag, and its table's offset.
struct Node {
    kind: IfdKind,
    entries: Vec<Out>,
    at: u64,
}

/// Where everything in the output block goes.
pub(super) struct Plan<'a> {
    order: ByteOrder,
    nodes: Vec<Node>,
    /// The offset of each IFD's table.
    tables: BTreeMap<IfdKind, u32>,
    /// The thumbnail's offset and bytes, when it is written; one kept at
    /// its source offset is copied.
    thumbnail: Option<(u64, &'a [u8])>,
    /// Source ranges copied to the same offsets in the output, sorted and
    /// merged.
    copies: Vec<Range<u64>>,
    len: u64,
    magic: u16,
}

/// A pointer tag to write in a parent IFD: its id and the IFDs it lists.
type PointerTag = (u16, Vec<IfdKind>);

impl Exif {
    /// The IFD whose pointer tag leads to `kind` in the written block.
    fn written_parent(&self, kind: IfdKind) -> Option<IfdKind> {
        match kind {
            IfdKind::Primary | IfdKind::Thumbnail | IfdKind::Chain(_) => kind.prev_in_chain(),
            IfdKind::Exif | IfdKind::Gps => Some(IfdKind::Primary),
            IfdKind::Interop => Some(IfdKind::Exif),
            IfdKind::SubIfd(_) => Some(
                self.ifd(kind)
                    .and_then(Ifd::parent)
                    .unwrap_or(IfdKind::Primary),
            ),
        }
    }
}

/// `at` if the source holds exactly `bytes` there (past the header) and
/// they do not overlap `anchor`, the anchored MakerNote's range: the value
/// is unchanged and can stay where it was. A value in the anchor's range
/// moves instead, as the MakerNote written there need not match the
/// source.
fn pinned_at(
    source: Option<&dyn Source>,
    at: Option<u32>,
    bytes: &[u8],
    anchor: Option<&Range<u64>>,
) -> Option<u64> {
    let at = at?;
    if (at as usize) < Header::LEN || bytes.len() <= 4 {
        return None;
    }
    let start = u64::from(at);
    let end = start.checked_add(u64::try_from(bytes.len()).ok()?)?;
    if anchor.is_some_and(|anchor| overlaps(&(start..end), anchor)) {
        return None;
    }
    (*source?.get(start..end)? == *bytes).then_some(start)
}

/// Places blocks in order, stepping over reserved ranges.
struct Allocator {
    pos: u64,
    /// Sorted and merged.
    reserved: Vec<Range<u64>>,
    /// The first reserved range not yet passed: `pos` only grows, so a
    /// range ending at or before it is passed for good.
    next: usize,
}

impl Allocator {
    fn new(reserved: Vec<Range<u64>>) -> Self {
        Self {
            pos: Header::LEN as u64,
            reserved: merge_ranges(reserved),
            next: 0,
        }
    }

    /// The offset of `len` bytes: the first even one past the last block
    /// that overlaps no reserved range.
    fn alloc(&mut self, len: u64) -> u64 {
        let mut at = self.pos.saturating_add(self.pos & 1);
        while let Some(range) = self.reserved.get(self.next) {
            if range.start >= at.saturating_add(len.max(1)) {
                break;
            }
            if range.end > at {
                at = range.end.saturating_add(range.end & 1);
            }
            self.next += 1;
        }
        self.pos = at.saturating_add(len);
        at
    }

    fn end(&self) -> u64 {
        self.reserved
            .last()
            .map_or(self.pos, |r| r.end.max(self.pos))
    }
}

/// What every step of planning reads: the model, the writer's options and
/// the source.
#[derive(Clone, Copy)]
struct Context<'s> {
    exif: &'s Exif,
    options: &'s ExifWriter<'s>,
    /// The output's byte order.
    order: ByteOrder,
    source: Option<&'s dyn Source>,
    /// The model's layout as read. Its offsets are relative to the TIFF
    /// start, so the MakerNote can keep its offset, and `OffsetSchema` its
    /// meaning, whatever the source.
    read_layout: Option<&'s SourceLayout>,
    /// The model's layout when `source` is the block it was read from: only
    /// then do the source's bytes match it, so values can keep their
    /// offsets and unreferenced bytes stay. `None` for a clean write.
    source_layout: Option<&'s SourceLayout>,
}

impl<'s> Context<'s> {
    fn new(exif: &'s Exif, options: &'s ExifWriter<'s>, source: Option<&'s dyn Source>) -> Self {
        let read_layout = exif.layout.as_ref();
        let source_layout =
            source.and_then(|source| read_layout.filter(|l| u64::from(l.len) == source.len()));
        Self {
            exif,
            options,
            order: options.byte_order.unwrap_or(exif.byte_order()),
            source,
            read_layout,
            source_layout,
        }
    }

    /// The source, when the model was read from it: only there can a value
    /// stay at its source offset.
    fn layout_source(&self) -> Option<&'s dyn Source> {
        self.source_layout.and(self.source)
    }
}

/// The source ranges the output keeps in place, sorted and merged.
///
/// With the source this model was read from, every byte the model does not
/// account for (MakerNote data, image strips, vendor data referenced by
/// offset, padding) stays in place, unless the writer is told not to
/// preserve unreferenced bytes. A source the model was not read from only
/// keeps the image data it references.
///
/// # Errors
///
/// [`Error::Unsupported`] if the model references image data by offset and
/// there is no source to copy it from.
fn reserved_ranges(cx: Context<'_>) -> Result<Vec<Range<u64>>> {
    let exif = cx.exif;
    Ok(match (cx.source, cx.source_layout) {
        // Data a removed reference pointed at is freed too, however the
        // reference was removed. Without the references read, what was
        // removed is unknown: only what the model references is kept.
        // Nothing the model still references is freed, even what the
        // layout freed (an extracted thumbnail whose bytes a strip shares).
        // The MakerNote is written anew, anchored or moved.
        (Some(_), Some(layout))
            if let Some(referenced) = &layout.referenced
                && cx.options.preserve_unreferenced =>
        {
            let mut free = layout.free.clone();
            free.extend_from_slice(referenced);
            let mut free = subtract(&merge_ranges(free), &exif.referenced(layout.len));
            free.extend(layout.maker_note.as_ref().map(|(_, range)| range.clone()));
            let block = Header::LEN as u32..layout.len;
            subtract(core::slice::from_ref(&block), &merge_ranges(free))
                .iter()
                .map(widen)
                .collect()
        }
        (Some(source), _) => merge_ranges(exif.data_ranges(source.len())?),
        (None, _) if references_data(exif) => {
            return Err(Error::Unsupported {
                what: "image data referenced by offset (strips, tiles or an unextracted \
                       thumbnail) needs ExifWriter::source",
            });
        }
        (None, _) => Vec::new(),
    })
}

/// Whether the model references image data by offset, which only a source
/// can supply. An extracted thumbnail's offset and length do not count: the
/// writer writes the thumbnail itself.
fn references_data(exif: &Exif) -> bool {
    exif.entries().any(|(kind, entry)| {
        entry.tag().is_data_reference() && !exif.is_managed_thumbnail(kind, entry.tag())
    })
}

/// The MakerNote the writer tracks, and what happens to it: whether it
/// keeps its source offset, and the `OffsetSchema` that tells readers how
/// far it moved.
struct MakerNotePlan {
    /// The IFD holding the MakerNote written: the one read from the source
    /// (tracked), or for a model built by hand the first that has one
    /// (located); `None` without one, or when it is dropped.
    ifd: Option<IfdKind>,
    /// Its source range, when it keeps its offset.
    anchor: Option<Range<u64>>,
    /// The `OffsetSchema` to write in the Exif IFD, if any.
    schema: Option<Data>,
}

impl MakerNotePlan {
    /// Decides where the MakerNote goes, as the writer's
    /// [`MakerNotePolicy`] says. It can keep its offset only past the
    /// header and clear of `reserved` (sorted and merged).
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] with [`MakerNotePolicy::RequireAnchored`] if
    /// a MakerNote read from the source cannot keep its offset.
    fn new(cx: Context<'_>, reserved: &[Range<u64>]) -> Result<Self> {
        let Context {
            exif,
            options,
            order,
            read_layout,
            ..
        } = cx;
        // The MakerNote the reader tracked, in the IFD it came from. Other
        // MakerNote entries (duplicates elsewhere) are ordinary values.
        let tracked = read_layout.and_then(|l| l.maker_note.as_ref());
        let maker_note = tracked
            .map(|&(kind, _)| kind)
            .or_else(|| {
                // A model built by hand: its MakerNote has no original offset,
                // so it is only located, never anchored.
                [IfdKind::Exif, IfdKind::Primary].into_iter().find(|&kind| {
                    exif.ifd(kind)
                        .is_some_and(|ifd| ifd.entry(Tag::MAKER_NOTE).is_some())
                })
            })
            .and_then(|kind| Some((kind, exif.ifd(kind)?.entry(Tag::MAKER_NOTE)?)));
        let maker_note = maker_note.filter(|_| options.maker_note != MakerNotePolicy::Drop);
        let maker_note_len = maker_note
            .and_then(|(_, e)| e.value().encoded_len())
            .unwrap_or(0);
        let original = tracked.map(|(_, range)| range.start);
        let offset_schema = read_layout.and_then(|l| l.offset_schema);
        let anchor_range =
            original.map(|m| u64::from(m)..u64::from(m).saturating_add(maker_note_len));
        let can_anchor = maker_note.is_some()
            && maker_note_len > 4
            && anchor_range.as_ref().is_some_and(|r| {
                r.start >= Header::LEN as u64
                    && r.end <= u64::from(u32::MAX)
                    && !any_overlap(reserved, r)
            });
        let anchored = match options.maker_note {
            MakerNotePolicy::Anchor => can_anchor,
            MakerNotePolicy::RequireAnchored => {
                if !can_anchor && maker_note.is_some() && original.is_some() {
                    return Err(Error::Unsupported {
                        what: "the MakerNote cannot keep its original offset",
                    });
                }
                can_anchor
            }
            MakerNotePolicy::Move | MakerNotePolicy::Drop => false,
        };

        // OffsetSchema: unchanged when anchored, updated when moved, and
        // dropped when there is no MakerNote it could describe.
        let schema = match (maker_note, original, anchored) {
            _ if maker_note_len <= 4 => None,
            (Some(_), Some(_), true) => offset_schema
                .map(|value| Data::Bytes(order.u32_bytes(value.cast_unsigned()).to_vec())),
            (Some(_), Some(m), false) => Some(Data::Schema {
                base: offset_schema.unwrap_or(0),
                original: m,
            }),
            _ => None,
        };
        Ok(Self {
            ifd: maker_note.map(|(kind, _)| kind),
            anchor: anchor_range.filter(|_| anchored),
            schema,
        })
    }
}

/// The IFDs to write, in write order: the model's, IFD1 for a thumbnail,
/// the Exif IFD for `OffsetSchema` (`offset_schema`), and every parent they
/// need.
fn written_ifds(exif: &Exif, offset_schema: bool) -> Vec<IfdKind> {
    let mut by_rank: BTreeMap<(u8, u16), IfdKind> = BTreeMap::new();
    let mut add = |kind: IfdKind| {
        let mut next = Some(kind);
        while let Some(k) = next {
            if by_rank.insert(k.write_rank(), k).is_some() {
                break;
            }
            next = exif.written_parent(k);
        }
    };
    add(IfdKind::Primary);
    for ifd in exif.ifds() {
        add(ifd.kind());
    }
    if exif.thumbnail().is_some() {
        add(IfdKind::Thumbnail);
    }
    if offset_schema {
        add(IfdKind::Exif);
    }
    by_rank.into_values().collect()
}

/// The pointer entries of the `written` IFDs, by the parent's write rank:
/// each parent's pointer tags and the children each lists.
fn pointer_tags(exif: &Exif, written: &[IfdKind]) -> BTreeMap<(u8, u16), Vec<PointerTag>> {
    let mut pointers: BTreeMap<(u8, u16), Vec<PointerTag>> = BTreeMap::new();
    for &kind in written {
        let tag = match kind {
            IfdKind::Exif => Tag::EXIF_IFD_POINTER,
            IfdKind::Gps => Tag::GPS_INFO_IFD_POINTER,
            IfdKind::Interop => Tag::INTEROPERABILITY_IFD_POINTER,
            IfdKind::SubIfd(_) => Tag::SUB_IFDS,
            _ => continue,
        };
        let Some(parent) = exif.written_parent(kind) else {
            continue;
        };
        let list = pointers.entry(parent.write_rank()).or_default();
        match list.iter_mut().find(|(id, _)| *id == tag.id()) {
            Some((_, children)) => children.push(kind),
            None => list.push((tag.id(), vec![kind])),
        }
    }
    pointers
}

/// The IFD `kind` to write: the model's values in it, the `pointers` to
/// its children, and what the writer manages itself (the thumbnail's offset
/// and length, `OffsetSchema`), sorted by tag.
///
/// # Errors
///
/// [`Error::TooLarge`] for a thumbnail of 4 GiB or more.
fn node(
    cx: Context<'_>,
    kind: IfdKind,
    maker_note: &MakerNotePlan,
    pointers: Vec<PointerTag>,
) -> Result<Node> {
    let mut entries = Vec::new();
    if let Some(ifd) = cx.exif.ifd(kind) {
        entries.extend(
            ifd.entries()
                .iter()
                .filter_map(|entry| written_value(cx, ifd, entry, maker_note)),
        );
    }
    for (id, children) in pointers {
        let count = u32::try_from(children.len()).unwrap_or(u32::MAX);
        entries.push(Out::new(id, Type::Long, count, Data::Tables(children)));
    }
    if kind == IfdKind::Thumbnail
        && let Some(jpeg) = cx.exif.thumbnail()
    {
        let len = u32::try_from(jpeg.len()).map_err(|_| Error::too_large(jpeg.len(), u32::MAX))?;
        entries.push(Out::new(
            Tag::JPEG_INTERCHANGE_FORMAT.id(),
            Type::Long,
            1,
            Data::ThumbnailOffset,
        ));
        entries.push(Out::new(
            Tag::JPEG_INTERCHANGE_FORMAT_LENGTH.id(),
            Type::Long,
            1,
            Data::Bytes(cx.order.u32_bytes(len).to_vec()),
        ));
    }
    if kind == IfdKind::Exif
        && let Some(schema) = &maker_note.schema
    {
        entries.push(Out::new(
            Tag::OFFSET_SCHEMA.id(),
            Type::SLong,
            1,
            schema.clone(),
        ));
    }
    entries.sort_by_key(|e| e.id);
    Ok(Node {
        kind,
        entries,
        at: 0,
    })
}

/// `entry` of `ifd` as written, or `None` where the writer leaves it out:
/// pointers, computed tags and the extracted thumbnail's offset and length
/// (written anew), a data reference dangling in the source, a dropped
/// MakerNote, and a value of unknown type.
fn written_value(
    cx: Context<'_>,
    ifd: &Ifd,
    entry: &Entry,
    maker_note: &MakerNotePlan,
) -> Option<Out> {
    let kind = ifd.kind();
    let tag = entry.tag();
    let role = tag.info().map_or(Role::Value, |i| i.role());
    if matches!(role, Role::Pointer(_) | Role::Computed) || cx.exif.is_managed_thumbnail(kind, tag)
    {
        return None;
    }
    // A data reference whose data runs past the end of the source
    // would point at unrelated bytes in the output: drop it.
    if let Some(source) = cx.source
        && tag.is_data_reference()
        && ifd.dangles(tag, source.len())
    {
        return None;
    }
    if tag == Tag::MAKER_NOTE && cx.options.maker_note == MakerNotePolicy::Drop {
        return None;
    }
    // Unknown types cannot be written: their size is unknown.
    let (ty, mut count, mut bytes) = entry.value().encode(cx.order)?;
    if ty == Type::Undefined
        && let Some(layout) = tag.info().and_then(TagInfo::layout)
    {
        let unicode = UnicodeForm::of_version(cx.exif.exif_version());
        layout.reorder(&mut bytes, cx.exif.byte_order(), cx.order, unicode);
        // Text rewritten as UTF-8 may have changed length.
        count = u32::try_from(bytes.len()).ok()?;
    }
    if maker_note.ifd == Some(kind)
        && tag == Tag::MAKER_NOTE
        && let Some(anchor) = &maker_note.anchor
    {
        return Some(Out::new(
            tag.id(),
            ty,
            count,
            Data::Anchored(bytes, anchor.start),
        ));
    }
    // An unchanged value keeps its source offset, so anything
    // that points into it (an embedded MakerNote, vendor data)
    // stays valid.
    let pinned = pinned_at(
        cx.layout_source(),
        entry.source(),
        &bytes,
        maker_note.anchor.as_ref(),
    );
    let data = match pinned {
        Some(at) => Data::Copied(at),
        None => Data::Bytes(bytes),
    };
    Some(Out::new(tag.id(), ty, count, data))
}

impl<'a> Plan<'a> {
    pub(super) fn new(exif: &'a Exif, options: &ExifWriter<'a>) -> Result<Self> {
        Self::with_source(
            exif,
            options,
            options.source.as_ref().map(|s| s as &dyn Source),
        )
    }

    /// Plans with `source` instead of [`ExifWriter::source`], which may be
    /// a stream. The plan keeps no reference to it: copies are ranges.
    ///
    /// A value kept at its source offset is read twice from the source:
    /// once here, to compare it with the value written, and again when the
    /// pieces copy it. For a stream the page cache usually absorbs the
    /// second read.
    fn with_source(
        exif: &'a Exif,
        options: &ExifWriter<'_>,
        source: Option<&dyn Source>,
    ) -> Result<Self> {
        let cx = Context::new(exif, options, source);
        let reserved = reserved_ranges(cx)?;
        let maker_note = MakerNotePlan::new(cx, &reserved)?;

        let written = written_ifds(exif, maker_note.schema.is_some());
        let mut pointers = pointer_tags(exif, &written);
        let nodes = written
            .iter()
            .map(|&kind| {
                let children = pointers.remove(&kind.write_rank()).unwrap_or_default();
                node(cx, kind, &maker_note, children)
            })
            .collect::<Result<Vec<_>>>()?;
        let thumbnail = exif.thumbnail().map(|jpeg| {
            let at = cx.source_layout.and_then(|l| l.thumbnail);
            let pinned = pinned_at(cx.layout_source(), at, jpeg, maker_note.anchor.as_ref());
            (pinned, jpeg)
        });

        // Unchanged values and an unchanged thumbnail are copied with the
        // reserved ranges.
        let mut copies = reserved;
        for entry in nodes.iter().flat_map(|node| &node.entries) {
            if let Data::Copied(at) = entry.data {
                copies.push(at..at.saturating_add(entry.byte_len()));
            }
        }
        if let Some((Some(at), jpeg)) = thumbnail {
            copies.push(at..at.saturating_add(u64::try_from(jpeg.len()).unwrap_or(u64::MAX)));
        }
        let mut plan = Self {
            order: cx.order,
            nodes,
            tables: BTreeMap::new(),
            thumbnail: None,
            copies: merge_ranges(copies),
            len: 0,
            magic: Header::TIFF,
        };
        plan.place(&maker_note, thumbnail)?;
        Ok(plan)
    }

    /// Lays out the tables, their out-of-line values and the thumbnail
    /// (kept at its source offset when pinned there), stepping over the
    /// copies and the anchored MakerNote; then gives the values that hold
    /// offsets their bytes.
    ///
    /// # Errors
    ///
    /// [`Error::TooLarge`] if the block, or `OffsetSchema`, does not fit;
    /// [`Error::internal`] if the layout is inconsistent.
    fn place(
        &mut self,
        maker_note: &MakerNotePlan,
        thumbnail: Option<(Option<u64>, &'a [u8])>,
    ) -> Result<()> {
        let mut reserved = self.copies.clone();
        reserved.extend(maker_note.anchor.clone());
        let mut allocator = Allocator::new(reserved);
        let mut tables = BTreeMap::new();
        let mut maker_note_at = None;
        for node in &mut self.nodes {
            node.at = allocator.alloc(table_len(node.entries.len() as u64));
            tables.insert(node.kind, node.at);
            for entry in &mut node.entries {
                let len = entry.byte_len();
                if len > 4 {
                    entry.at = match entry.data {
                        Data::Anchored(_, at) | Data::Copied(at) => at,
                        _ => allocator.alloc(len),
                    };
                    if maker_note.ifd == Some(node.kind) && entry.id == Tag::MAKER_NOTE.id() {
                        maker_note_at = Some(entry.at);
                    }
                }
            }
        }
        let thumbnail_at = thumbnail.map(|(pinned, jpeg)| {
            pinned.unwrap_or_else(|| allocator.alloc(u64::try_from(jpeg.len()).unwrap_or(u64::MAX)))
        });
        if let (Some((None, jpeg)), Some(at)) = (thumbnail, thumbnail_at) {
            self.thumbnail = Some((at, jpeg));
        }
        let len = allocator.end();
        if len > u64::from(u32::MAX) {
            return Err(Error::too_large(len, u32::MAX));
        }
        self.len = len;

        // Everything is placed within the block, so every offset fits.
        let offset = |at: u64| u32::try_from(at).map_err(|_| Error::internal());
        self.tables = tables
            .into_iter()
            .map(|(kind, at)| Ok((kind, offset(at)?)))
            .collect::<Result<_>>()?;
        for entry in self.nodes.iter_mut().flat_map(|node| &mut node.entries) {
            let values = match &entry.data {
                Data::Tables(children) => children
                    .iter()
                    .map(|child| self.tables.get(child).copied().ok_or(Error::internal()))
                    .collect::<Result<Vec<_>>>()?,
                Data::ThumbnailOffset => vec![offset(thumbnail_at.unwrap_or(0))?],
                // `OffsetSchema` gets its value now that the moved
                // MakerNote's place is known, so a value that does not fit
                // fails `encoded_len` as it fails `encode`.
                &Data::Schema { base, original } => {
                    let new = maker_note_at.ok_or(Error::internal())?;
                    vec![schema_value(base, original, new)?.cast_unsigned()]
                }
                Data::Bytes(_) | Data::Anchored(..) | Data::Copied(_) => continue,
            };
            entry.data = Data::Bytes(
                values
                    .into_iter()
                    .flat_map(|v| self.order.u32_bytes(v))
                    .collect(),
            );
        }
        Ok(())
    }

    /// Writes `magic` in the header instead of 42: a raw format (ORF, RW2)
    /// rewritten in place keeps its own.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] if the output byte order cannot carry it
    /// (RW2 and ORF `IIRS` are little-endian only): such a header would be
    /// unreadable, and writing 42 would silently change the format.
    #[cfg(feature = "tiff")]
    pub(crate) fn with_magic(mut self, magic: u16) -> Result<Self> {
        if !Header::is_known(self.order, magic) {
            return Err(Error::Unsupported {
                what: "this raw format in the requested byte order (RW2 and ORF `IIRS` are little-endian only)",
            });
        }
        self.magic = magic;
        Ok(self)
    }

    pub(super) fn len(&self) -> usize {
        usize::try_from(self.len).unwrap_or(usize::MAX)
    }

    /// Writes the block in memory. `source` is the block the copies come
    /// from, if any.
    pub(super) fn serialize(self, source: Option<&[u8]>) -> Result<Vec<u8>> {
        self.into_pieces()?
            .to_vec(&mut crate::container::Slice(source.unwrap_or_default()))
    }

    /// The block as pieces: copies are ranges of the source (at the same
    /// offsets), everything else new bytes, and the gaps zeros. So a stream
    /// can be rewritten without holding its image data, and the slice and
    /// stream writers share one path. Consumes the plan, so encoded values
    /// move into the pieces instead of being copied.
    ///
    /// # Errors
    ///
    /// [`Error::TooLarge`] for an IFD of more than 65535 entries;
    /// [`Error::internal`] if the layout is inconsistent.
    pub(crate) fn into_pieces(self) -> Result<Pieces> {
        let Self {
            order,
            nodes,
            tables,
            thumbnail,
            copies,
            len,
            magic,
        } = self;
        let ifd0 = tables.get(&IfdKind::Primary).copied();
        let header = Header {
            magic,
            ..Header::new(order, ifd0.unwrap_or(Header::LEN as u32))
        };
        let mut items = vec![(0, Piece::Bytes(header.to_bytes().to_vec()))];
        items.extend(
            copies
                .into_iter()
                .map(|range| (range.start, Piece::Copy(range))),
        );
        for node in nodes {
            let count = node.entries.len();
            let mut table =
                Vec::with_capacity(usize::try_from(table_len(count as u64)).unwrap_or(0));
            order.put_u16(
                &mut table,
                u16::try_from(count).map_err(|_| Error::too_large(count, u16::MAX))?,
            );
            for entry in node.entries {
                order.put_u16(&mut table, entry.id);
                order.put_u16(&mut table, entry.ty.to_u16());
                order.put_u32(&mut table, entry.count);
                let inline = entry.byte_len() <= 4;
                let at = || u32::try_from(entry.at).map_err(|_| Error::internal());
                match (entry.data, inline) {
                    (Data::Bytes(bytes), true) => {
                        let mut field = [0u8; 4];
                        field
                            .iter_mut()
                            .zip(bytes)
                            .for_each(|(to, from)| *to = from);
                        table.extend_from_slice(&field);
                    }
                    (Data::Bytes(bytes) | Data::Anchored(bytes, _), false) => {
                        order.put_u32(&mut table, at()?);
                        items.push((entry.at, Piece::Bytes(bytes)));
                    }
                    (Data::Copied(_), false) => order.put_u32(&mut table, at()?),
                    // Placeholders are resolved by `place`; only values past
                    // 4 bytes are anchored or copied.
                    _ => return Err(Error::internal()),
                }
            }
            let next = node.kind.next_in_chain().and_then(|next| tables.get(&next));
            order.put_u32(&mut table, next.copied().unwrap_or(0));
            items.push((node.at, Piece::Bytes(table)));
        }
        if let Some((at, jpeg)) = thumbnail {
            items.push((at, Piece::Bytes(jpeg.to_vec())));
        }
        // Lay the items out in order, with zeros in the gaps. Nothing
        // overlaps: the allocator steps over the copies and the anchored
        // MakerNote, which is not copied.
        items.sort_by_key(|(at, _)| *at);
        let mut out = Pieces::default();
        for (at, piece) in items {
            let gap = at.checked_sub(out.len()).ok_or(Error::internal())?;
            out.zeros(gap);
            out.push(piece);
        }
        let tail = len.checked_sub(out.len()).ok_or(Error::internal())?;
        out.zeros(tail);
        Ok(out)
    }
}

/// `OffsetSchema` for a MakerNote moved from `original` to `new`: `base`
/// plus the distance moved.
///
/// # Errors
///
/// [`Error::TooLarge`] if the value does not fit an SLONG.
fn schema_value(base: i32, original: u32, new: u64) -> Result<i32> {
    let moved = i64::try_from(new).unwrap_or(i64::MAX) - i64::from(original);
    let value = i64::from(base).saturating_add(moved);
    i32::try_from(value).map_err(|_| Error::too_large(new, i32::MAX))
}

/// Rewriting a TIFF file, whose Exif data is its own structure: the model is
/// written against the file (or a caller's source), keeping its magic
/// number, and the image data is copied through by range.
#[cfg(feature = "tiff")]
impl Exif {
    /// Plans a TIFF file rewritten against `source`, keeping `magic` (a raw
    /// format's own). The pieces copy image data from `source` by range.
    pub(crate) fn tiff_pieces(
        &self,
        options: &ExifWriter<'_>,
        source: &dyn Source,
        magic: u16,
    ) -> Result<Pieces> {
        Plan::with_source(self, options, Some(source))?
            .with_magic(magic)?
            .into_pieces()
    }
}
