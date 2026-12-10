//! Layout planning and serialization.
//!
//! Planning decides where every IFD table and value goes before anything is
//! written, so serialization is a single forward pass and the exact output
//! size is known up front. The allocator places blocks in write order and
//! steps over reserved ranges: the anchored MakerNote, and (with a source)
//! the image data the model references by offset, which is copied verbatim.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use super::source::Source;
use super::{ExifWriter, MakerNotePolicy};
use crate::container::Pieces;
use crate::error::{Error, Result};
use crate::exif::{Exif, SourceLayout};
use crate::ifd::{Entry, Ifd, IfdKind};
use crate::ranges::{merge_ranges, overlaps, subtract};
use crate::tag::{Role, Tag, TagInfo};
use crate::tiff::{ByteOrder, Header, Type};
use crate::value::UnicodeForm;

/// Where an entry's value comes from.
#[derive(Clone)]
enum Data {
    /// Encoded bytes.
    Bytes(Vec<u8>),
    /// Offsets of child IFD tables, known after layout.
    Tables(Vec<IfdKind>),
    /// Offset of the thumbnail blob, known after layout.
    ThumbnailOffset,
    /// `OffsetSchema` for a moved MakerNote: `base + (new - original)`.
    /// Resolved into bytes as soon as the layout places the MakerNote.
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
    /// Whether this is the anchored MakerNote.
    anchored: bool,
    /// The value's source offset, when it is unchanged and stays there.
    pin: Option<u64>,
}

impl Out {
    /// An entry of `count` values of `ty`, placed by the layout: not the
    /// anchored MakerNote, and not kept at a source offset.
    const fn new(id: u16, ty: Type, count: u32, data: Data) -> Self {
        Self {
            id,
            ty,
            count,
            data,
            at: 0,
            anchored: false,
            pin: None,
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
    thumbnail: Option<(&'a [u8], u64)>,
    /// Source ranges copied to the same offsets in the output.
    copies: Vec<Range<u64>>,
    len: u64,
    magic: u16,
}

/// A pointer tag to write in a parent IFD: its id and the IFDs it lists.
type PointerTag = (u16, Vec<IfdKind>);

/// `value` as the four bytes of a LONG in `order`.
fn long_bytes(order: ByteOrder, value: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4);
    order.put_u32(&mut bytes, value);
    bytes
}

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

/// The parts of `[Header::LEN, len)` not covered by `free` (sorted, merged)
/// or `also_free`: the source bytes the writer must keep in place.
fn kept_ranges(free: &[Range<u32>], also_free: Option<&Range<u32>>, len: u32) -> Vec<Range<u64>> {
    let mut covered: Vec<Range<u64>> = free
        .iter()
        .chain(also_free)
        .map(|r| u64::from(r.start)..u64::from(r.end))
        .collect();
    covered.sort_by_key(|r| r.start);
    let mut kept = Vec::new();
    let mut at = Header::LEN as u64;
    for range in covered {
        if range.start > at {
            kept.push(at..range.start);
        }
        at = at.max(range.end);
    }
    if at < u64::from(len) {
        kept.push(at..u64::from(len));
    }
    kept
}

/// `at` if the source holds exactly `bytes` there (past the header) and
/// they do not overlap `anchor`, the anchored MakerNote's range: the value
/// is unchanged and can stay where it was. Pinned values agree where they
/// overlap, as each matches the source; the anchored MakerNote need not,
/// so a value in its range moves instead.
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
    reserved: Vec<Range<u64>>,
}

impl Allocator {
    fn alloc(&mut self, len: u64) -> u64 {
        let mut at = self.pos.saturating_add(self.pos & 1);
        // Reserved ranges are sorted; one pass suffices because `at` only grows.
        for range in &self.reserved {
            if overlaps(&(at..at.saturating_add(len.max(1))), range) {
                at = range.end.saturating_add(range.end & 1);
            }
        }
        self.pos = at.saturating_add(len);
        at
    }

    fn end(&self) -> u64 {
        self.reserved.iter().map(|r| r.end).fold(self.pos, u64::max)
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
    /// The model's layout, when `source` is the block it was read from.
    layout: Option<&'s SourceLayout>,
}

impl<'s> Context<'s> {
    fn new(exif: &'s Exif, options: &'s ExifWriter<'s>, source: Option<&'s dyn Source>) -> Self {
        let layout = source.and_then(|source| {
            exif.layout
                .as_ref()
                .filter(|l| u64::from(l.len) == source.len())
        });
        Self {
            exif,
            options,
            order: options.byte_order.unwrap_or(exif.byte_order()),
            source,
            layout,
        }
    }

    /// The source, when the model was read from it: only there can a value
    /// stay at its source offset.
    fn layout_source(&self) -> Option<&'s dyn Source> {
        self.layout.and(self.source)
    }
}

/// The source ranges the output keeps in place, unsorted.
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
    Ok(match (cx.source, cx.layout) {
        // Data a removed reference pointed at is freed too, however the
        // reference was removed. Without the references read, what was
        // removed is unknown: only what the model references is kept.
        // Nothing the model still references is freed, even what the
        // layout freed (an extracted thumbnail whose bytes a strip shares).
        (Some(_), Some(layout))
            if let Some(referenced) = &layout.referenced
                && cx.options.preserve_unreferenced =>
        {
            let still = exif.referenced(layout.len);
            let mut free = layout.free.clone();
            free.extend(subtract(referenced, &still));
            let free = subtract(&merge_ranges(free), &still);
            kept_ranges(
                &free,
                layout.maker_note.as_ref().map(|(_, range)| range),
                layout.len,
            )
        }
        (Some(source), _) => exif.data_ranges(source.len())?,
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
/// can supply. An extracted thumbnail's IFD1 does not count: the writer
/// writes the thumbnail itself.
fn references_data(exif: &Exif) -> bool {
    exif.ifds().iter().any(|ifd| {
        !(exif.thumbnail().is_some() && ifd.kind() == IfdKind::Thumbnail)
            && ifd.entries().iter().any(|e| e.tag().is_data_reference())
    })
}

/// What is copied from the source as is: the `reserved` ranges within it,
/// merged, since references may overlap.
fn copied_ranges(source: Option<&dyn Source>, reserved: &[Range<u64>]) -> Vec<Range<u64>> {
    match source {
        Some(source) => merge_ranges(
            reserved
                .iter()
                .filter(|r| r.end <= source.len())
                .cloned()
                .collect(),
        ),
        None => Vec::new(),
    }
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
    /// header and clear of `reserved`.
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
            ..
        } = cx;
        // The MakerNote the reader tracked, in the IFD it came from. Other
        // MakerNote entries (duplicates elsewhere) are ordinary values.
        let tracked = exif
            .layout
            .as_ref()
            .and_then(|l| l.maker_note.as_ref())
            .map(|&(kind, _)| kind);
        let maker_note = tracked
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
            .and_then(|(_, e)| e.value().encode(order))
            .map_or(0, |(ty, count, _)| {
                u64::from(count).saturating_mul(u64::from(ty.size()))
            });
        let original = exif.maker_note_offset();
        let anchor_range =
            original.map(|m| u64::from(m)..u64::from(m).saturating_add(maker_note_len));
        let can_anchor = maker_note.is_some()
            && maker_note_len > 4
            && anchor_range.as_ref().is_some_and(|r| {
                r.start >= Header::LEN as u64
                    && r.end <= u64::from(u32::MAX)
                    && !reserved.iter().any(|res| overlaps(r, res))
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
            (Some(_), Some(_), true) => exif
                .offset_schema()
                .map(|value| Data::Bytes(long_bytes(order, value.cast_unsigned()))),
            (Some(_), Some(m), false) => Some(Data::Schema {
                base: exif.offset_schema().unwrap_or(0),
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
        let len = u32::try_from(jpeg.len()).map_err(|_| Error::TooLarge {
            size: jpeg.len(),
            max: u32::MAX as usize,
        })?;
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
            Data::Bytes(long_bytes(cx.order, len)),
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
    let managed_thumbnail = cx.exif.thumbnail().is_some()
        && kind == IfdKind::Thumbnail
        && (tag == Tag::JPEG_INTERCHANGE_FORMAT || tag == Tag::JPEG_INTERCHANGE_FORMAT_LENGTH);
    if matches!(role, Role::Pointer(_) | Role::Computed) || managed_thumbnail {
        return None;
    }
    // A data reference that already pointed outside the source
    // would point at unrelated bytes in the output: drop it.
    if let Some(source) = cx.source
        && tag.is_data_reference()
        && ifd.dangles(tag, source.len())
    {
        return None;
    }
    let is_maker_note = maker_note.ifd == Some(kind) && tag == Tag::MAKER_NOTE;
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
    // An unchanged value keeps its source offset, so anything
    // that points into it (an embedded MakerNote, vendor data)
    // stays valid.
    let pin = pinned_at(
        cx.layout_source(),
        entry.source(),
        &bytes,
        maker_note.anchor.as_ref(),
    );
    Some(Out {
        anchored: is_maker_note && maker_note.anchor.is_some(),
        pin,
        ..Out::new(tag.id(), ty, count, Data::Bytes(bytes))
    })
}

/// The ranges written at their source offsets, merged: pinned values, and
/// an unchanged thumbnail, whose offset is returned too. They are written,
/// so they are not copied too.
fn held_ranges(
    cx: Context<'_>,
    nodes: &[Node],
    anchor: Option<&Range<u64>>,
) -> (Vec<Range<u64>>, Option<u64>) {
    let mut held = Vec::new();
    for node in nodes {
        for entry in &node.entries {
            if let Some(at) = entry.pin {
                held.push(at..at.saturating_add(entry.byte_len()));
            }
        }
    }
    let thumbnail = cx.exif.thumbnail();
    let thumbnail_pin = thumbnail.and_then(|jpeg| {
        let at = cx.layout.and_then(|l| l.thumbnail)?;
        pinned_at(cx.layout_source(), Some(at), jpeg, anchor)
    });
    if let (Some(at), Some(jpeg)) = (thumbnail_pin, thumbnail) {
        held.push(at..at.saturating_add(u64::try_from(jpeg.len()).unwrap_or(u64::MAX)));
    }
    (merge_ranges(held), thumbnail_pin)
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
    fn with_source(
        exif: &'a Exif,
        options: &ExifWriter<'_>,
        source: Option<&dyn Source>,
    ) -> Result<Self> {
        let cx = Context::new(exif, options, source);
        let mut reserved = reserved_ranges(cx)?;
        let copies = copied_ranges(source, &reserved);
        let maker_note = MakerNotePlan::new(cx, &reserved)?;
        reserved.extend(maker_note.anchor.clone());
        reserved.sort_by_key(|r| r.start);

        let written = written_ifds(exif, maker_note.schema.is_some());
        let mut pointers = pointer_tags(exif, &written);
        let nodes = written
            .iter()
            .map(|&kind| {
                let children = pointers.remove(&kind.write_rank()).unwrap_or_default();
                node(cx, kind, &maker_note, children)
            })
            .collect::<Result<Vec<_>>>()?;

        // Pinned values and an unchanged thumbnail keep their offsets.
        let (held, thumbnail_pin) = held_ranges(cx, &nodes, maker_note.anchor.as_ref());
        let copies = subtract(&copies, &held);
        reserved.extend(held);
        reserved.sort_by_key(|r| r.start);

        let mut plan = Self {
            order: cx.order,
            nodes,
            thumbnail: None,
            copies,
            len: 0,
            magic: Header::TIFF,
        };
        let thumbnail = exif.thumbnail().map(|jpeg| (jpeg, thumbnail_pin));
        plan.place(reserved, &maker_note, thumbnail)?;
        Ok(plan)
    }

    /// Lays out the tables, their out-of-line values and the thumbnail
    /// (kept at its source offset when given one), stepping over
    /// `reserved`; then gives a moved MakerNote's `OffsetSchema` its value.
    ///
    /// # Errors
    ///
    /// [`Error::TooLarge`] if the block, or `OffsetSchema`, does not fit.
    fn place(
        &mut self,
        reserved: Vec<Range<u64>>,
        maker_note: &MakerNotePlan,
        thumbnail: Option<(&'a [u8], Option<u64>)>,
    ) -> Result<()> {
        let mut allocator = Allocator {
            pos: Header::LEN as u64,
            reserved,
        };
        let mut maker_note_at = None;
        for node in &mut self.nodes {
            let count = u64::try_from(node.entries.len()).unwrap_or(u64::MAX);
            node.at = allocator.alloc(count.saturating_mul(12).saturating_add(6));
            let holds_maker_note = maker_note.ifd == Some(node.kind);
            for (index, entry) in node.entries.iter_mut().enumerate() {
                let len = entry.byte_len();
                if len > 4 {
                    entry.at = match (entry.anchored, &maker_note.anchor, entry.pin) {
                        (true, Some(range), _) => range.start,
                        (_, _, Some(at)) => at,
                        _ => allocator.alloc(len),
                    };
                }
                if holds_maker_note && entry.id == Tag::MAKER_NOTE.id() {
                    // A MakerNote of 4 bytes or less sits in its entry's field.
                    let field = node
                        .at
                        .saturating_add(2)
                        .saturating_add(12u64.saturating_mul(index as u64))
                        .saturating_add(8);
                    maker_note_at = Some(if len > 4 { entry.at } else { field });
                }
            }
        }
        self.thumbnail = thumbnail.map(|(jpeg, pin)| {
            let at = pin
                .unwrap_or_else(|| allocator.alloc(u64::try_from(jpeg.len()).unwrap_or(u64::MAX)));
            (jpeg, at)
        });
        // The moved MakerNote's place is known now: `OffsetSchema` gets its
        // value here, so a value that does not fit fails `encoded_len` as
        // it fails `encode`.
        for entry in self.nodes.iter_mut().flat_map(|node| &mut node.entries) {
            if let Data::Schema { base, original } = entry.data {
                let new = maker_note_at.ok_or(layout_error())?;
                let value = schema_value(base, original, new)?;
                entry.data = Data::Bytes(long_bytes(self.order, value.cast_unsigned()));
            }
        }
        let len = allocator.end();
        if len > u64::from(u32::MAX) {
            return Err(Error::TooLarge {
                size: usize::try_from(len).unwrap_or(usize::MAX),
                max: u32::MAX as usize,
            });
        }
        self.len = len;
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
    pub(crate) fn into_pieces(mut self) -> Result<Pieces> {
        let order = self.order;
        let mut items: Vec<(u64, Item)> = Vec::new();
        let header = Header {
            magic: self.magic,
            ..Header::new(
                order,
                self.table(IfdKind::Primary).unwrap_or(Header::LEN as u32),
            )
        };
        items.push((0, Item::Bytes(header.to_bytes().to_vec())));
        for range in &self.copies {
            items.push((range.start, Item::Copy(range.clone())));
        }
        for index in 0..self.nodes.len() {
            // Take the entries out, leaving the node's kind and offset for
            // the table lookups below.
            let Some(node) = self.nodes.get_mut(index) else {
                break;
            };
            let (kind, node_at) = (node.kind, node.at);
            let entries = core::mem::take(&mut node.entries);
            let mut table = Vec::with_capacity(entries.len().saturating_mul(12).saturating_add(6));
            let count = u16::try_from(entries.len()).map_err(|_| Error::TooLarge {
                size: entries.len(),
                max: usize::from(u16::MAX),
            })?;
            order.put_u16(&mut table, count);
            for entry in entries {
                let bytes = self.bytes(entry.data)?;
                order.put_u16(&mut table, entry.id);
                order.put_u16(&mut table, entry.ty.to_u16());
                order.put_u32(&mut table, entry.count);
                if bytes.len() <= 4 {
                    let mut field = [0u8; 4];
                    field
                        .get_mut(..bytes.len())
                        .ok_or(layout_error())?
                        .copy_from_slice(&bytes);
                    table.extend_from_slice(&field);
                } else {
                    order.put_u32(
                        &mut table,
                        u32::try_from(entry.at).map_err(|_| layout_error())?,
                    );
                    items.push((entry.at, Item::Bytes(bytes)));
                }
            }
            order.put_u32(&mut table, self.next_of(kind).unwrap_or(0));
            items.push((node_at, Item::Bytes(table)));
        }
        if let Some((jpeg, at)) = self.thumbnail {
            items.push((at, Item::Bytes(jpeg.to_vec())));
        }
        // Lay the items out in order, with zeros in the gaps. New blocks never
        // overlap (the allocator steps over reserved ranges), but values kept
        // at their source offsets may: two tags can share one value, or one
        // can start inside another. They were kept because they equal the
        // source bytes there, so they agree where they overlap; merge them,
        // and treat any disagreement as the layout error it would be.
        items.sort_by_key(|(at, _)| *at);
        let mut merged: Vec<(u64, Item)> = Vec::with_capacity(items.len());
        for (at, item) in items {
            if let (Some((last_at, Item::Bytes(last))), Item::Bytes(bytes)) =
                (merged.last_mut(), &item)
            {
                let last_end =
                    last_at.saturating_add(u64::try_from(last.len()).unwrap_or(u64::MAX));
                if at < last_end {
                    let offset = usize::try_from(at - *last_at).map_err(|_| layout_error())?;
                    let shared = last.len().saturating_sub(offset).min(bytes.len());
                    let end = offset.checked_add(shared).ok_or(layout_error())?;
                    if last.get(offset..end) != bytes.get(..shared) {
                        return Err(layout_error());
                    }
                    last.extend_from_slice(bytes.get(shared..).unwrap_or_default());
                    continue;
                }
            }
            merged.push((at, item));
        }
        let items = merged;
        let mut out = Pieces::default();
        let mut pos = 0u64;
        for (at, item) in items {
            let len = match &item {
                Item::Bytes(bytes) => u64::try_from(bytes.len()).map_err(|_| layout_error())?,
                Item::Copy(range) => range.end.saturating_sub(range.start),
            };
            if len == 0 {
                continue;
            }
            if at < pos {
                return Err(layout_error());
            }
            out.zeros(at - pos);
            match item {
                Item::Bytes(bytes) => out.bytes(bytes),
                Item::Copy(range) => out.copy(range),
            }
            pos = at.saturating_add(len);
        }
        if pos > self.len {
            return Err(layout_error());
        }
        out.zeros(self.len - pos);
        Ok(out)
    }

    fn table(&self, kind: IfdKind) -> Option<u32> {
        let node = self.nodes.iter().find(|n| n.kind == kind)?;
        u32::try_from(node.at).ok()
    }

    /// The next IFD in the IFD0 chain.
    fn next_of(&self, kind: IfdKind) -> Option<u32> {
        self.table(kind.next_in_chain()?)
    }

    /// An entry's encoded value. Encoded bytes are moved, not copied.
    fn bytes(&self, data: Data) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        match data {
            Data::Bytes(raw) => return Ok(raw),
            Data::Tables(children) => {
                for child in children {
                    self.order
                        .put_u32(&mut bytes, self.table(child).ok_or(layout_error())?);
                }
            }
            Data::ThumbnailOffset => {
                let at = self.thumbnail.map_or(0, |(_, at)| at);
                self.order
                    .put_u32(&mut bytes, u32::try_from(at).map_err(|_| layout_error())?);
            }
            // Resolved into bytes by the layout.
            Data::Schema { .. } => return Err(layout_error()),
        }
        Ok(bytes)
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
    i32::try_from(value).map_err(|_| Error::TooLarge {
        size: usize::try_from(new).unwrap_or(usize::MAX),
        max: i32::MAX as usize,
    })
}

const fn layout_error() -> Error {
    Error::Malformed {
        offset: 0,
        reason: "internal layout error",
    }
}

/// One placed item of the output.
enum Item {
    Bytes(Vec<u8>),
    Copy(Range<u64>),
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
