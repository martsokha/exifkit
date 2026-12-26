//! Layout planning and serialization.
//!
//! Planning decides where every IFD table and value goes before anything is
//! written, so serialization is a single forward pass and the exact output
//! size is known up front. What keeps its source offset is copied from the
//! source: (with a source) the image data the model references by offset,
//! unchanged values and an unchanged thumbnail. The allocator places the
//! rest in write order, stepping over those ranges and the anchored
//! MakerNote.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use super::source::Source;
use super::value::Encoded;
use super::{ExifWriter, MakerNotePolicy};
use crate::container::{Piece, Pieces};
use crate::error::{Error, Result};
use crate::exif::{Exif, SourceLayout};
use crate::ifd::{Entry, Ifd, IfdKind, Rank};
use crate::ranges::{any_overlap, complement, merge_ranges, overlaps, subtract, widen};
use crate::tag::{Role, Tag};
use crate::tiff::{ByteOrder, Header, Type, table_len};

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
    /// `OffsetSchema` for the moved MakerNote in IFD `maker_note`:
    /// `base + (new - original)`.
    Schema {
        base: i32,
        original: u32,
        maker_note: IfdKind,
    },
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
    /// A CR2 file's header extension, to write naming its raw IFD.
    cr2: Option<Cr2Header>,
}

impl Exif {
    /// Bytes 8 to 16 of `source`, the file this model was read from
    /// ([`Header::CR2`]), if they are a CR2 header extension: `CR` and
    /// version 2, before IFD0 and in no data the model holds there: image
    /// data it references, the extracted thumbnail or a value. Such data
    /// there (a strip at offset 8, say) can start with the same bytes.
    pub(crate) fn cr2_extension<'s>(&self, source: &'s dyn Source) -> Option<Cow<'s, [u8]>> {
        let extension = source.get(Header::CR2)?;
        let len = u32::try_from(source.len()).unwrap_or(u32::MAX);
        let before_ifd0 = self
            .ifd(IfdKind::Primary)
            .and_then(Ifd::offset)
            .is_some_and(|ifd0| u64::from(ifd0) >= Header::CR2.end);
        let values = self
            .ifds()
            .iter()
            .flat_map(|ifd| ifd.entries().iter().chain(ifd.duplicates()))
            .filter_map(|e| e.at.clone());
        let in_data = self
            .referenced(len)
            .iter()
            .map(widen)
            .chain(self.thumbnail_source())
            .chain(values)
            .any(|range| overlaps(&range, &Header::CR2));
        (extension.starts_with(b"CR\x02") && before_ifd0 && !in_data).then_some(extension)
    }
}

/// A CR2 file's header extension, which a rewrite points at its raw IFD
/// wherever that goes.
struct Cr2Header {
    /// `CR` and its version.
    marker: [u8; 4],
    /// The IFD the raw image is in.
    raw: IfdKind,
}

impl Cr2Header {
    /// The header extension of the CR2 file `cx` rewrites, if it is one
    /// ([`Exif::cr2_extension`]), the model was read from it and holds the
    /// IFD it names. Without such an IFD, the extension is left as the
    /// source has it, kept with the bytes the model does not account for.
    fn of(cx: Context<'_>) -> Option<Self> {
        let extension = cx.exif.cr2_extension(cx.layout_source()?)?;
        let (marker, at) = extension.split_first_chunk::<4>()?;
        let at = cx.exif.byte_order().u32(*at.first_chunk()?);
        let raw = cx
            .exif
            .ifds()
            .iter()
            .find(|ifd| ifd.offset() == Some(at))?
            .kind();
        Some(Self {
            marker: *marker,
            raw,
        })
    }

    /// The extension, in `order`, naming the raw IFD at its place in
    /// `tables`.
    ///
    /// # Errors
    ///
    /// [`Error::internal`] if the raw IFD has no table: the model holds it,
    /// so it is written.
    fn bytes(self, order: ByteOrder, tables: &BTreeMap<IfdKind, u32>) -> Result<Vec<u8>> {
        let at = tables.get(&self.raw).copied().ok_or(Error::internal())?;
        let mut bytes = self.marker.to_vec();
        order.put_u32(&mut bytes, at);
        Ok(bytes)
    }
}

/// A pointer tag to write in a parent IFD: its id and the IFDs it lists.
type PointerTag = (u16, Vec<IfdKind>);

/// `at` if the source holds exactly `bytes` there (past the header) and
/// they do not overlap `anchors`, the anchored MakerNotes' ranges: the
/// value is unchanged and can stay where it was. A value in an anchor's
/// range moves instead, as the MakerNote written there need not match the
/// source.
fn pinned_at(
    source: Option<&dyn Source>,
    at: Option<u32>,
    bytes: &[u8],
    anchors: &[Range<u64>],
) -> Option<u64> {
    let at = at?;
    if (at as usize) < Header::LEN || bytes.len() <= 4 {
        return None;
    }
    let start = u64::from(at);
    let end = start.checked_add(u64::try_from(bytes.len()).ok()?)?;
    if anchors.iter().any(|anchor| overlaps(&(start..end), anchor)) {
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
    /// The model's layout when `source` is the block it was read from: only
    /// then do the source's bytes match it, so values can keep their
    /// offsets and unreferenced bytes stay. `None` for a clean write.
    source_layout: Option<&'s SourceLayout>,
}

impl<'s> Context<'s> {
    fn new(exif: &'s Exif, options: &'s ExifWriter<'s>, source: Option<&'s dyn Source>) -> Self {
        let source_layout = source.and_then(|source| {
            exif.layout
                .as_ref()
                .filter(|l| u64::from(l.len) == source.len())
        });
        Self {
            exif,
            options,
            order: options.byte_order.unwrap_or(exif.byte_order()),
            source,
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
        // The MakerNotes are written anew, anchored or moved. Nothing the
        // model still references is freed, even what the layout or a
        // MakerNote freed (an extracted thumbnail whose bytes a strip
        // shares, a MakerNote overlapping one): those bytes are copied, and
        // a MakerNote over them cannot anchor there.
        (Some(_), Some(layout))
            if let Some(referenced) = &layout.referenced
                && cx.options.preserve_unreferenced =>
        {
            let mut free = layout.free.clone();
            free.extend_from_slice(referenced);
            free.extend(exif.maker_notes.values().map(|o| o.range.clone()));
            let free = subtract(&merge_ranges(free), &exif.referenced(layout.len));
            complement(Header::LEN as u32..layout.len, &merge_ranges(free))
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

/// A MakerNote the writer tracks, and what happens to it: whether it keeps
/// its source offset, and the `OffsetSchema` that tells readers how far it
/// moved.
struct MakerNotePlan {
    /// The IFD holding it.
    ifd: IfdKind,
    /// Its source range, when it keeps its offset.
    anchor: Option<Range<u64>>,
    /// The `OffsetSchema` to write in the Exif IFD of its set, if any.
    schema: Option<Data>,
}

impl MakerNotePlan {
    /// The Exif IFD its `OffsetSchema` goes in: its set's, as a page's
    /// MakerNote is described in the page's Exif IFD.
    fn schema_ifd(&self) -> Option<IfdKind> {
        self.schema.as_ref()?;
        Some(IfdKind::Exif(self.ifd.owner()))
    }
}

/// What happens to every MakerNote the reader tracked, one per set, IFD0's
/// first. Another MakerNote (a duplicate, or one in a model built by hand,
/// which has no source offset) is an ordinary value.
#[derive(Default)]
struct MakerNotes {
    plans: Vec<MakerNotePlan>,
    /// The source ranges of those that keep their offsets.
    anchors: Vec<Range<u64>>,
}

impl MakerNotes {
    /// Decides where each MakerNote goes, as the writer's
    /// [`MakerNotePolicy`] says. One can keep its offset only past the
    /// header, clear of `reserved` (sorted and merged) and of the MakerNotes
    /// anchored before it: of two that overlap in the source, the first set's
    /// keeps its place.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] with [`MakerNotePolicy::RequireAnchored`] if
    /// one cannot keep its offset.
    fn new(cx: Context<'_>, reserved: &[Range<u64>]) -> Result<Self> {
        let Context {
            exif,
            options,
            order,
            ..
        } = cx;
        if options.maker_note == MakerNotePolicy::Drop {
            return Ok(Self::default());
        }
        let mut this = Self::default();
        for origin in exif.maker_notes.values() {
            let Some(entry) = exif
                .ifd(origin.ifd)
                .and_then(|ifd| ifd.entry(Tag::MAKER_NOTE))
            else {
                continue;
            };
            let len = entry.value().encoded_len().unwrap_or(0);
            let start = u64::from(origin.range.start);
            let range = start..start.saturating_add(len);
            let can_anchor = len > 4
                && range.start >= Header::LEN as u64
                && range.end <= u64::from(u32::MAX)
                && !any_overlap(reserved, &range)
                && !this.anchors.iter().any(|anchor| overlaps(anchor, &range));
            let anchored = match options.maker_note {
                MakerNotePolicy::Anchor => can_anchor,
                MakerNotePolicy::RequireAnchored if !can_anchor => {
                    return Err(Error::Unsupported {
                        what: "the MakerNote cannot keep its original offset",
                    });
                }
                MakerNotePolicy::RequireAnchored => true,
                MakerNotePolicy::Move | MakerNotePolicy::Drop => false,
            };
            if len <= 4 {
                // Inline: it has no offset to keep or describe.
                continue;
            }
            // OffsetSchema: unchanged when anchored, updated when moved.
            let schema = if anchored {
                origin
                    .offset_schema
                    .map(|value| Data::Bytes(order.u32_bytes(value.cast_unsigned()).to_vec()))
            } else {
                Some(Data::Schema {
                    base: origin.offset_schema.unwrap_or(0),
                    original: origin.range.start,
                    maker_note: origin.ifd,
                })
            };
            if anchored {
                this.anchors.push(range.clone());
            }
            this.plans.push(MakerNotePlan {
                ifd: origin.ifd,
                anchor: anchored.then_some(range),
                schema,
            });
        }
        Ok(this)
    }

    /// The plan of the MakerNote in IFD `kind`, if it holds a tracked one.
    fn of(&self, kind: IfdKind) -> Option<&MakerNotePlan> {
        self.plans.iter().find(|plan| plan.ifd == kind)
    }

    /// The `OffsetSchema` to write in IFD `kind`, if one goes there.
    fn schema_in(&self, kind: IfdKind) -> Option<&Data> {
        self.plans
            .iter()
            .find(|plan| plan.schema_ifd() == Some(kind))?
            .schema
            .as_ref()
    }

    /// The Exif IFDs an `OffsetSchema` goes in.
    fn schema_ifds(&self) -> impl Iterator<Item = IfdKind> + '_ {
        self.plans.iter().filter_map(MakerNotePlan::schema_ifd)
    }
}

/// The IFDs to write, in write order: the model's, IFD1 for a thumbnail,
/// the Exif IFDs for `OffsetSchema` (`schema_ifds`), and the parents the
/// writer makes up for them, which [`Exif::unlinked`] limits to IFD0 and an
/// Interoperability IFD's Exif IFD (IFD1 is the thumbnail's).
fn written_ifds(exif: &Exif, schema_ifds: impl Iterator<Item = IfdKind>) -> Vec<IfdKind> {
    let mut by_rank: BTreeMap<Rank, IfdKind> = BTreeMap::new();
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
    for kind in schema_ifds {
        add(kind);
    }
    by_rank.into_values().collect()
}

/// The pointer entries of the `written` IFDs, by the parent's write rank:
/// each parent's pointer tags and the children each lists.
fn pointer_tags(exif: &Exif, written: &[IfdKind]) -> BTreeMap<Rank, Vec<PointerTag>> {
    let mut pointers: BTreeMap<Rank, Vec<PointerTag>> = BTreeMap::new();
    for &kind in written {
        let Some(tag) = kind.pointer_tag() else {
            continue;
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
    maker_notes: &MakerNotes,
    pointers: Vec<PointerTag>,
) -> Result<Node> {
    let mut entries = Vec::new();
    if let Some(ifd) = cx.exif.ifd(kind) {
        entries.extend(
            ifd.entries()
                .iter()
                .filter_map(|entry| written_value(cx, ifd, entry, maker_notes)),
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
    if let Some(schema) = maker_notes.schema_in(kind) {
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
    maker_notes: &MakerNotes,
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
    let Encoded {
        ty,
        mut count,
        mut bytes,
    } = entry.value().encode(cx.order)?;
    if let Some(layout) = crate::tag::Layout::of(tag, Some(ty)) {
        let unicode = cx.exif.context_in(ifd.kind()).unicode;
        if let Some(utf8) = layout.reorder(&mut bytes, cx.exif.byte_order(), cx.order, unicode) {
            bytes = utf8;
        }
        // Text rewritten as UTF-8 may have changed length.
        count = u32::try_from(bytes.len()).ok()?;
    }
    if tag == Tag::MAKER_NOTE
        && let Some(anchor) = maker_notes.of(kind).and_then(|plan| plan.anchor.as_ref())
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
    // stays valid. That includes a MakerNote under `Move`: with
    // the source's bytes kept in place, moving it would only grow
    // the block.
    let pinned = pinned_at(
        cx.layout_source(),
        entry.source(),
        &bytes,
        &maker_notes.anchors,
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
            false,
        )
    }

    /// Plans with `source` instead of [`ExifWriter::source`], which may be
    /// a stream. The plan keeps no reference to it: copies are ranges.
    ///
    /// A value kept at its source offset is read twice from the source:
    /// once here, to compare it with the value written, and again when the
    /// pieces copy it. For a stream the page cache usually absorbs the
    /// second read.
    ///
    /// A `file`, a TIFF file rather than a block in another container, may
    /// be a CR2 file, whose header extension is rewritten to name its raw
    /// IFD where it goes.
    fn with_source(
        exif: &'a Exif,
        options: &ExifWriter<'_>,
        source: Option<&dyn Source>,
        file: bool,
    ) -> Result<Self> {
        if let Some(kind) = exif.unlinked() {
            return Err(Error::UnlinkedIfd { kind });
        }
        let cx = Context::new(exif, options, source);
        let reserved = reserved_ranges(cx)?;
        let maker_notes = MakerNotes::new(cx, &reserved)?;

        let written = written_ifds(exif, maker_notes.schema_ifds());
        let mut pointers = pointer_tags(exif, &written);
        let nodes = written
            .iter()
            .map(|&kind| {
                let children = pointers.remove(&kind.write_rank()).unwrap_or_default();
                node(cx, kind, &maker_notes, children)
            })
            .collect::<Result<Vec<_>>>()?;
        let thumbnail = exif.thumbnail().map(|jpeg| {
            let at = cx.source_layout.and_then(|l| l.thumbnail);
            let pinned = pinned_at(cx.layout_source(), at, jpeg, &maker_notes.anchors);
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
        let cr2 = file.then(|| Cr2Header::of(cx)).flatten();
        let mut copies = merge_ranges(copies);
        if cr2.is_some() {
            copies = subtract(&copies, &[Header::CR2]);
        }
        let mut plan = Self {
            order: cx.order,
            nodes,
            tables: BTreeMap::new(),
            thumbnail: None,
            copies,
            len: 0,
            magic: Header::TIFF,
            cr2,
        };
        plan.place(&maker_notes, thumbnail)?;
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
        maker_notes: &MakerNotes,
        thumbnail: Option<(Option<u64>, &'a [u8])>,
    ) -> Result<()> {
        let mut reserved = self.copies.clone();
        reserved.extend(maker_notes.anchors.iter().cloned());
        if self.cr2.is_some() {
            reserved.push(Header::CR2);
        }
        let mut allocator = Allocator::new(reserved);
        let mut tables = BTreeMap::new();
        // Where each tracked MakerNote went, by its IFD.
        let mut maker_note_at = BTreeMap::new();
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
                    if entry.id == Tag::MAKER_NOTE.id() && maker_notes.of(node.kind).is_some() {
                        maker_note_at.insert(node.kind, entry.at);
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
                &Data::Schema {
                    base,
                    original,
                    maker_note,
                } => {
                    let new = *maker_note_at.get(&maker_note).ok_or(Error::internal())?;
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
            cr2,
        } = self;
        let ifd0 = tables.get(&IfdKind::Primary).copied();
        let header = Header {
            magic,
            ..Header::new(order, ifd0.unwrap_or(Header::LEN as u32))
        };
        let mut items = vec![(0, Piece::Bytes(header.to_bytes().to_vec()))];
        if let Some(cr2) = cr2 {
            items.push((Header::CR2.start, Piece::Bytes(cr2.bytes(order, &tables)?)));
        }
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
        Plan::with_source(self, options, Some(source), true)?
            .with_magic(magic)?
            .into_pieces()
    }
}
