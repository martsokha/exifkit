//! Layout planning and serialization.
//!
//! Planning decides where every IFD table and value goes before anything is
//! written, so serialization is a single forward pass and the exact output
//! size is known up front. The allocator places blocks in write order and
//! steps over reserved ranges: the anchored MakerNote, and (with a source)
//! the image data the model references by offset, which is copied verbatim.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use super::{ExifWriter, MakerNotePolicy};
use crate::container::Pieces;
use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::ifd::{Entry, IfdKind};
use crate::tag::{Role, Tag};
use crate::tiff::{ByteOrder, Header, Type};
use crate::value::{FromValue, Value, reorder_undefined};

/// Where an entry's value comes from.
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

/// What happens to `OffsetSchema`.
#[derive(Clone, Copy)]
enum Schema {
    /// The MakerNote stays put: keep the source's value.
    Keep(i32),
    /// The MakerNote moves from `original`: add the distance to `base`.
    Moved { base: i32, original: u32 },
}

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
    fn byte_len(&self) -> u64 {
        u64::from(self.count).saturating_mul(u64::from(self.ty.size()))
    }
}

struct Node {
    kind: IfdKind,
    entries: Vec<Out>,
    at: u64,
}

pub(super) struct Plan<'a> {
    order: ByteOrder,
    nodes: Vec<Node>,
    thumbnail: Option<(&'a [u8], u64)>,
    /// Source ranges copied to the same offsets in the output.
    copies: Vec<Range<u64>>,
    len: u64,
    magic: u16,
}

/// The TIFF block the model was read from, as the writer reads it: a slice
/// in memory, or a stream read on demand ([`Paged`](crate::tiff::Paged)).
/// The writer only needs its length and a few small reads; image data is
/// copied by range, never read into the plan.
pub(crate) trait Source {
    /// The length of the block.
    fn len(&self) -> u64;
    /// The bytes in `range`, or `None` past the end.
    fn get(&self, range: Range<u64>) -> Option<alloc::borrow::Cow<'_, [u8]>>;
}

impl Source for &[u8] {
    fn len(&self) -> u64 {
        u64::try_from(<[u8]>::len(self)).unwrap_or(u64::MAX)
    }

    fn get(&self, range: Range<u64>) -> Option<alloc::borrow::Cow<'_, [u8]>> {
        let start = usize::try_from(range.start).ok()?;
        let end = usize::try_from(range.end).ok()?;
        <[u8]>::get(self, start..end).map(alloc::borrow::Cow::Borrowed)
    }
}

#[cfg(any(feature = "std", feature = "tiff"))]
impl Source for crate::tiff::Paged<'_> {
    fn len(&self) -> u64 {
        crate::tiff::Paged::len(self)
    }

    fn get(&self, range: Range<u64>) -> Option<alloc::borrow::Cow<'_, [u8]>> {
        crate::tiff::Paged::get(self, range.start, range.end.saturating_sub(range.start))
            .map(alloc::borrow::Cow::Owned)
    }
}

/// A pointer tag to write in a parent IFD: its id and the IFDs it lists.
type PointerTag = (u16, Vec<IfdKind>);

/// Tag pairs that reference data by offset and length.
const DATA_PAIRS: [(Tag, Tag); 3] = [
    (Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS),
    (Tag::TILE_OFFSETS, Tag::TILE_BYTE_COUNTS),
    (
        Tag::JPEG_INTERCHANGE_FORMAT,
        Tag::JPEG_INTERCHANGE_FORMAT_LENGTH,
    ),
];

impl crate::ifd::Ifd {
    /// Whether the offset/length pair `tag` belongs to references data outside
    /// `source` (or, for an offset without its length, starts outside it).
    fn dangles(&self, tag: Tag, source_len: u64) -> bool {
        let Some((offsets_tag, lengths_tag)) =
            DATA_PAIRS.into_iter().find(|(o, l)| *o == tag || *l == tag)
        else {
            return false;
        };
        let Some(offsets) = self
            .entry(offsets_tag)
            .and_then(|e| Vec::<u32>::from_value(e.value()).ok())
        else {
            return false;
        };
        let lengths = self
            .entry(lengths_tag)
            .and_then(|e| Vec::<u32>::from_value(e.value()).ok());
        offsets.iter().enumerate().any(|(i, &offset)| {
            let length = lengths
                .as_ref()
                .and_then(|l| l.get(i))
                .copied()
                .unwrap_or(0);
            u64::from(offset).saturating_add(u64::from(length)) > source_len
                || u64::from(offset) >= source_len
        })
    }
}

impl Exif {
    /// The IFD whose pointer tag leads to `kind` in the written block.
    fn written_parent(&self, kind: IfdKind) -> Option<IfdKind> {
        match kind {
            IfdKind::Primary => None,
            IfdKind::Exif | IfdKind::Gps => Some(IfdKind::Primary),
            IfdKind::Interop => Some(IfdKind::Exif),
            IfdKind::Thumbnail => Some(IfdKind::Primary),
            IfdKind::Chain(2) => Some(IfdKind::Thumbnail),
            IfdKind::Chain(n) => Some(IfdKind::Chain(n.saturating_sub(1))),
            IfdKind::SubIfd(_) => Some(
                self.ifd(kind)
                    .and_then(crate::ifd::Ifd::parent)
                    .unwrap_or(IfdKind::Primary),
            ),
        }
    }

    /// The ranges of `source` the model's offset/length pairs reference.
    pub(crate) fn data_ranges(
        &self,
        source_len: u64,
        skip_thumbnail_refs: bool,
    ) -> Result<Vec<Range<u64>>> {
        let mut ranges = Vec::new();
        for ifd in self.ifds() {
            for (offsets_tag, lengths_tag) in DATA_PAIRS {
                if skip_thumbnail_refs
                    && ifd.kind() == IfdKind::Thumbnail
                    && offsets_tag == Tag::JPEG_INTERCHANGE_FORMAT
                {
                    continue;
                }
                let (Some(offsets), Some(lengths)) =
                    (ifd.entry(offsets_tag), ifd.entry(lengths_tag))
                else {
                    continue;
                };
                let (Ok(offsets), Ok(lengths)) = (
                    Vec::<u32>::from_value(offsets.value()),
                    Vec::<u32>::from_value(lengths.value()),
                ) else {
                    continue;
                };
                for (offset, length) in offsets.into_iter().zip(lengths) {
                    let range =
                        u64::from(offset)..u64::from(offset).saturating_add(u64::from(length));
                    if range.is_empty() || range.end > source_len {
                        // Dangling in the source too: keep the entry, nothing to copy.
                        continue;
                    }
                    if range.start < Header::LEN as u64 {
                        return Err(Error::Malformed {
                            offset: range.start,
                            reason: "image data overlaps the TIFF header",
                        });
                    }
                    ranges.push(range);
                }
            }
        }
        Ok(ranges)
    }

    /// The source ranges the model's offset/length pairs reference,
    /// duplicate tags included, cut to `[Header::LEN, source_len)` (a range
    /// overlapping the header or running past the end keeps the part
    /// within); sorted and merged. Copies of a
    /// pair match up in file order when they are as many, else only the
    /// first copies, the pair readers use, do: an unpaired offset has no
    /// known extent.
    pub(crate) fn referenced(&self, source_len: u32) -> Vec<Range<u32>> {
        let mut ranges = Vec::new();
        for ifd in self.ifds() {
            for (offsets_tag, lengths_tag) in DATA_PAIRS {
                let offsets: Vec<&Entry> = copies(ifd, offsets_tag).collect();
                let lengths: Vec<&Entry> = copies(ifd, lengths_tag).collect();
                let pairs = if offsets.len() == lengths.len() {
                    offsets.len()
                } else {
                    1
                };
                for (offsets, lengths) in offsets.iter().zip(&lengths).take(pairs) {
                    for (at, len) in u32s(offsets.value()).zip(u32s(lengths.value())) {
                        let start = at.max(Header::LEN as u32);
                        let end = at.saturating_add(len).min(source_len);
                        if start < end {
                            ranges.push(start..end);
                        }
                    }
                }
            }
        }
        crate::exif::merge_ranges(ranges)
    }
}

/// How many ranges [`Exif::referenced`] can collect from `ifds`, at most:
/// what reading charges before collecting them.
pub(crate) fn reference_count<'a>(ifds: impl Iterator<Item = &'a crate::ifd::Ifd>) -> usize {
    ifds.map(|ifd| {
        DATA_PAIRS
            .iter()
            .flat_map(|&(offsets_tag, _)| copies(ifd, offsets_tag))
            .map(|entry| u32s(entry.value()).count())
            .sum::<usize>()
    })
    .sum()
}

/// Every copy of `tag` in `ifd`: the kept entry, then its duplicates in
/// file order.
fn copies(ifd: &crate::ifd::Ifd, tag: Tag) -> impl Iterator<Item = &Entry> {
    ifd.entry(tag)
        .into_iter()
        .chain(ifd.duplicates.iter().filter(move |e| e.tag == tag))
}

/// The values of an unsigned entry, as `u32`s; nothing for another type.
fn u32s(value: &Value) -> impl Iterator<Item = u32> + '_ {
    value.unsigned_iter().into_iter().flatten()
}

/// The parts of `from` not in `minus`; both sorted and merged.
fn subtract<T: Copy + Ord>(from: &[Range<T>], minus: &[Range<T>]) -> Vec<Range<T>> {
    let mut out = Vec::new();
    let mut cut = minus.iter().peekable();
    for range in from {
        let mut start = range.start;
        while let Some(m) = cut.peek() {
            if m.end <= start {
                cut.next();
                continue;
            }
            if m.start >= range.end {
                break;
            }
            if m.start > start {
                out.push(start..m.start);
            }
            start = start.max(m.end);
            if m.end >= range.end {
                break;
            }
            cut.next();
        }
        if start < range.end {
            out.push(start..range.end);
        }
    }
    out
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

fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < b.end && b.start < a.end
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
    pub(crate) fn with_source(
        exif: &'a Exif,
        options: &ExifWriter<'_>,
        source: Option<&dyn Source>,
    ) -> Result<Self> {
        let order = options.byte_order.unwrap_or(exif.byte_order());
        let thumbnail = exif.thumbnail();

        // Which IFDs to write: the model's, plus every parent they need.
        let mut kinds: BTreeSet<(u8, u16)> = BTreeSet::new();
        let mut by_rank: BTreeMap<(u8, u16), IfdKind> = BTreeMap::new();
        let mut add = |kind: IfdKind, kinds: &mut BTreeSet<(u8, u16)>| {
            let mut next = Some(kind);
            while let Some(k) = next {
                if !kinds.insert(k.write_rank()) {
                    break;
                }
                by_rank.insert(k.write_rank(), k);
                next = exif.written_parent(k);
            }
        };
        add(IfdKind::Primary, &mut kinds);
        for ifd in exif.ifds() {
            add(ifd.kind(), &mut kinds);
        }
        if thumbnail.is_some() {
            add(IfdKind::Thumbnail, &mut kinds);
        }

        // With the source this model was read from, every byte the model
        // does not account for (MakerNote data, image strips, vendor data
        // referenced by offset, padding) stays in place, unless the writer
        // is told not to preserve unreferenced bytes. A source the model
        // was not read from only keeps the image data it references.
        let layout = source.and_then(|source| {
            exif.layout
                .as_ref()
                .filter(|l| u64::from(l.len) == source.len())
        });
        let layout_source = layout.and(source);
        let has_data_refs = exif.ifds().iter().any(|ifd| {
            ifd.entries().iter().any(|e| {
                e.tag().info().is_some_and(|i| i.role().is_data_reference())
                    && !(thumbnail.is_some() && ifd.kind() == IfdKind::Thumbnail)
            })
        });
        let mut reserved = match (source, layout) {
            // Data a removed reference pointed at is freed too, however the
            // reference was removed. Without the references read, what was
            // removed is unknown: only what the model references is kept.
            (Some(_), Some(layout))
                if let Some(referenced) = &layout.referenced
                    && options.preserve_unreferenced =>
            {
                let mut free = layout.free.clone();
                free.extend(subtract(referenced, &exif.referenced(layout.len)));
                kept_ranges(&free, layout.maker_note.as_ref(), layout.len)
            }
            (Some(source), _) => exif.data_ranges(source.len(), thumbnail.is_some())?,
            (None, _) if has_data_refs => {
                return Err(Error::Unsupported {
                    what: "image data referenced by offset (strips, tiles or an unextracted \
                           thumbnail) needs ExifWriter::source",
                });
            }
            (None, _) => Vec::new(),
        };
        // What is copied from the source as is: merged, since references
        // may overlap. Bytes written at their source offset (an unchanged
        // value or thumbnail) are taken out below, once known.
        let copies: Vec<Range<u64>> = match source {
            Some(source) => crate::exif::merge_ranges(
                reserved
                    .iter()
                    .filter(|r| r.end <= source.len())
                    .cloned()
                    .collect(),
            ),
            None => Vec::new(),
        };

        // The MakerNote the reader tracked, in the IFD it came from. Other
        // MakerNote entries (duplicates elsewhere) are ordinary values.
        let tracked = exif.layout.as_ref().and_then(|l| l.maker_note_ifd);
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
        let original = exif.maker_note_offset().filter(|_| tracked.is_some());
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
        let anchor = anchor_range.as_ref().filter(|_| anchored);
        if let Some(range) = anchor {
            reserved.push(range.clone());
        }
        reserved.sort_by_key(|r| r.start);

        // OffsetSchema: unchanged when anchored, updated when moved, and
        // dropped when there is no MakerNote it could describe.
        let schema = match (maker_note, original, anchored) {
            _ if maker_note_len <= 4 => None,
            (Some(_), Some(_), true) => exif.offset_schema().map(Schema::Keep),
            (Some(_), Some(m), false) => Some(Schema::Moved {
                base: exif.offset_schema().unwrap_or(0),
                original: m,
            }),
            _ => None,
        };
        if schema.is_some() {
            add(IfdKind::Exif, &mut kinds);
        }

        // Pointer entries: parent -> (tag, children).
        let written: Vec<IfdKind> = kinds
            .iter()
            .filter_map(|r| by_rank.get(r).copied())
            .collect();
        let mut pointers: BTreeMap<(u8, u16), Vec<PointerTag>> = BTreeMap::new();
        for &kind in &written {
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

        // Build each node's entries.
        let mut nodes = Vec::with_capacity(written.len());
        for &kind in &written {
            let mut entries = Vec::new();
            if let Some(ifd) = exif.ifd(kind) {
                for entry in ifd.entries() {
                    let tag = entry.tag();
                    let role = tag.info().map_or(Role::Value, |i| i.role());
                    let managed_thumbnail = thumbnail.is_some()
                        && kind == IfdKind::Thumbnail
                        && (tag == Tag::JPEG_INTERCHANGE_FORMAT
                            || tag == Tag::JPEG_INTERCHANGE_FORMAT_LENGTH);
                    if matches!(role, Role::Pointer(_) | Role::Computed) || managed_thumbnail {
                        continue;
                    }
                    // A data reference that already pointed outside the source
                    // would point at unrelated bytes in the output: drop it.
                    if let Some(source) = source
                        && role.is_data_reference()
                        && ifd.dangles(tag, source.len())
                    {
                        continue;
                    }
                    let is_maker_note =
                        maker_note.is_some_and(|(k, _)| k == kind) && tag == Tag::MAKER_NOTE;
                    if tag == Tag::MAKER_NOTE && options.maker_note == MakerNotePolicy::Drop {
                        continue;
                    }
                    // Unknown types cannot be written: their size is unknown.
                    let Some((ty, count, mut bytes)) = entry.value().encode(order) else {
                        continue;
                    };
                    if ty == Type::Undefined {
                        reorder_undefined(tag, &mut bytes, exif.byte_order(), order);
                    }
                    // An unchanged value keeps its source offset, so anything
                    // that points into it (an embedded MakerNote, vendor data)
                    // stays valid.
                    let pin = pinned_at(layout_source, entry.source, &bytes, anchor);
                    entries.push(Out {
                        id: tag.id(),
                        ty,
                        count,
                        data: Data::Bytes(bytes),
                        at: 0,
                        anchored: is_maker_note && anchored,
                        pin,
                    });
                }
            }
            for (id, children) in pointers.remove(&kind.write_rank()).unwrap_or_default() {
                entries.push(Out {
                    id,
                    ty: Type::Long,
                    count: u32::try_from(children.len()).unwrap_or(u32::MAX),
                    data: Data::Tables(children),
                    at: 0,
                    anchored: false,
                    pin: None,
                });
            }
            if kind == IfdKind::Thumbnail
                && let Some(jpeg) = thumbnail
            {
                let len = u32::try_from(jpeg.len()).map_err(|_| Error::TooLarge {
                    size: jpeg.len(),
                    max: u32::MAX as usize,
                })?;
                entries.push(Out {
                    id: Tag::JPEG_INTERCHANGE_FORMAT.id(),
                    ty: Type::Long,
                    count: 1,
                    data: Data::ThumbnailOffset,
                    at: 0,
                    anchored: false,
                    pin: None,
                });
                let mut bytes = Vec::with_capacity(4);
                order.put_u32(&mut bytes, len);
                entries.push(Out {
                    id: Tag::JPEG_INTERCHANGE_FORMAT_LENGTH.id(),
                    ty: Type::Long,
                    count: 1,
                    data: Data::Bytes(bytes),
                    at: 0,
                    anchored: false,
                    pin: None,
                });
            }
            if kind == IfdKind::Exif
                && let Some(schema) = schema
            {
                let data = match schema {
                    Schema::Moved { base, original } => Data::Schema { base, original },
                    Schema::Keep(value) => {
                        let mut bytes = Vec::with_capacity(4);
                        order.put_u32(&mut bytes, value.cast_unsigned());
                        Data::Bytes(bytes)
                    }
                };
                entries.push(Out {
                    id: Tag::OFFSET_SCHEMA.id(),
                    ty: Type::SLong,
                    count: 1,
                    data,
                    at: 0,
                    anchored: false,
                    pin: None,
                });
            }
            entries.sort_by_key(|e| e.id);
            nodes.push(Node {
                kind,
                entries,
                at: 0,
            });
        }

        // Pinned values and an unchanged thumbnail keep their offsets. They
        // are written, so they are not copied too.
        let mut held = Vec::new();
        for node in &nodes {
            for entry in &node.entries {
                if let Some(at) = entry.pin {
                    held.push(at..at.saturating_add(entry.byte_len()));
                }
            }
        }
        let thumbnail_pin = thumbnail.and_then(|jpeg| {
            let at = layout.and_then(|l| l.thumbnail)?;
            pinned_at(layout_source, Some(at), jpeg, anchor)
        });
        if let (Some(at), Some(jpeg)) = (thumbnail_pin, thumbnail) {
            held.push(at..at.saturating_add(u64::try_from(jpeg.len()).unwrap_or(u64::MAX)));
        }
        let held = crate::exif::merge_ranges(held);
        let copies = subtract(&copies, &held);
        reserved.extend(held);
        reserved.sort_by_key(|r| r.start);

        // Layout.
        let mut allocator = Allocator {
            pos: Header::LEN as u64,
            reserved,
        };
        let mut maker_note_at = None;
        for node in &mut nodes {
            let count = u64::try_from(node.entries.len()).unwrap_or(u64::MAX);
            node.at = allocator.alloc(count.saturating_mul(12).saturating_add(6));
            let holds_maker_note = maker_note.is_some_and(|(k, _)| k == node.kind);
            for (index, entry) in node.entries.iter_mut().enumerate() {
                let len = entry.byte_len();
                if len > 4 {
                    entry.at = match (entry.anchored, &anchor_range, entry.pin) {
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
        let thumbnail = thumbnail.map(|jpeg| {
            let at = thumbnail_pin
                .unwrap_or_else(|| allocator.alloc(u64::try_from(jpeg.len()).unwrap_or(u64::MAX)));
            (jpeg, at)
        });
        // The moved MakerNote's place is known now: `OffsetSchema` gets its
        // value here, so a value that does not fit fails `encoded_len` as
        // it fails `encode`.
        for entry in nodes.iter_mut().flat_map(|node| &mut node.entries) {
            if let Data::Schema { base, original } = entry.data {
                let new = maker_note_at.ok_or(layout_error())?;
                let mut bytes = Vec::with_capacity(4);
                order.put_u32(
                    &mut bytes,
                    schema_value(base, original, new)?.cast_unsigned(),
                );
                entry.data = Data::Bytes(bytes);
            }
        }
        let len = allocator.end();
        if len > u64::from(u32::MAX) {
            return Err(Error::TooLarge {
                size: usize::try_from(len).unwrap_or(usize::MAX),
                max: u32::MAX as usize,
            });
        }
        Ok(Self {
            order,
            nodes,
            thumbnail,
            copies,
            len,
            magic: Header::TIFF,
        })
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
    pub(super) fn serialize(&self, source: Option<&[u8]>) -> Result<Vec<u8>> {
        self.pieces()?
            .to_vec(&mut crate::container::Slice(source.unwrap_or_default()))
    }

    /// The block as pieces: copies are ranges of the source (at the same
    /// offsets), everything else new bytes, and the gaps zeros. So a stream
    /// can be rewritten without holding its image data, and the slice and
    /// stream writers share one path.
    pub(crate) fn pieces(&self) -> Result<Pieces> {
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
        for node in &self.nodes {
            let mut table =
                Vec::with_capacity(node.entries.len().saturating_mul(12).saturating_add(6));
            let count = u16::try_from(node.entries.len()).map_err(|_| Error::TooLarge {
                size: node.entries.len(),
                max: usize::from(u16::MAX),
            })?;
            table.extend_from_slice(&match order {
                ByteOrder::LittleEndian => count.to_le_bytes(),
                ByteOrder::BigEndian => count.to_be_bytes(),
            });
            for entry in &node.entries {
                let bytes = self.bytes(entry)?;
                let id = entry.id;
                let ty = entry.ty.to_u16();
                table.extend_from_slice(&match order {
                    ByteOrder::LittleEndian => [id.to_le_bytes(), ty.to_le_bytes()].concat(),
                    ByteOrder::BigEndian => [id.to_be_bytes(), ty.to_be_bytes()].concat(),
                });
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
            order.put_u32(&mut table, self.next_of(node.kind).unwrap_or(0));
            items.push((node.at, Item::Bytes(table)));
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
        let next = match kind {
            IfdKind::Primary => IfdKind::Thumbnail,
            IfdKind::Thumbnail => IfdKind::Chain(2),
            IfdKind::Chain(n) => IfdKind::Chain(n.checked_add(1)?),
            _ => return None,
        };
        self.table(next)
    }

    fn bytes(&self, entry: &Out) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        match &entry.data {
            Data::Bytes(raw) => bytes.clone_from(raw),
            Data::Tables(children) => {
                for child in children {
                    self.order
                        .put_u32(&mut bytes, self.table(*child).ok_or(layout_error())?);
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
        options: &super::ExifWriter<'_>,
        source: &dyn Source,
        magic: u16,
    ) -> Result<crate::container::Pieces> {
        Plan::with_source(self, options, Some(source))?
            .with_magic(magic)?
            .pieces()
    }
}

#[cfg(test)]
mod subtract_tests {
    use alloc::vec::Vec;
    use core::ops::Range;

    use super::subtract;

    /// `subtract`, with ranges written as `(start, end)`.
    fn cut(from: &[(u32, u32)], minus: &[(u32, u32)]) -> Vec<(u32, u32)> {
        let ranges = |pairs: &[(u32, u32)]| -> Vec<Range<u32>> {
            pairs.iter().map(|&(start, end)| start..end).collect()
        };
        subtract(&ranges(from), &ranges(minus))
            .into_iter()
            .map(|r| (r.start, r.end))
            .collect()
    }

    #[test]
    fn subtract_cuts_what_overlaps() {
        // No overlap, and nothing to cut.
        assert_eq!(cut(&[(10, 20)], &[(0, 5), (30, 40)]), [(10, 20)]);
        assert_eq!(cut(&[(10, 20)], &[]), [(10, 20)]);
        // Touching ends are not an overlap.
        assert_eq!(cut(&[(10, 20)], &[(5, 10), (20, 25)]), [(10, 20)]);
        // Partial overlap at either end, and a cut in the middle.
        assert_eq!(cut(&[(10, 20)], &[(5, 12)]), [(12, 20)]);
        assert_eq!(cut(&[(10, 20)], &[(18, 25)]), [(10, 18)]);
        assert_eq!(cut(&[(10, 20)], &[(13, 15)]), [(10, 13), (15, 20)]);
        // Covered whole.
        assert!(cut(&[(10, 20)], &[(10, 20)]).is_empty());
        assert!(cut(&[(10, 20)], &[(0, 30)]).is_empty());
        // One cut across several ranges, and several cuts in one.
        assert_eq!(
            cut(&[(0, 10), (20, 30), (40, 50)], &[(5, 45)]),
            [(0, 5), (45, 50)]
        );
        assert_eq!(
            cut(&[(0, 30)], &[(2, 4), (10, 12), (28, 40)]),
            [(0, 2), (4, 10), (12, 28)]
        );
    }
}
