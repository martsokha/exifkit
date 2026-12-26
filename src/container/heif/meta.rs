//! A HEIF file's `meta` box (ISO/IEC 14496-12 §8.11, ISO/IEC 23008-12 §9):
//! its items, where their data is, how they refer to each other and which
//! properties they have. The box is read once, as a whole: it holds no
//! image data, and is capped like any metadata.
//!
//! Every box keeps its position in the file, so a writer can rebuild the
//! ones it changes and copy the rest.

use alloc::vec::Vec;
use core::ops::Range;

use smallvec::SmallVec;

use crate::Limits;
use crate::container::bmff::{BmffBox, Boxes};
use crate::container::{Input, InputExt, Slice};
use crate::diagnostic::Limit;
use crate::error::{Error, Result};
use crate::limits::check_metadata_len;

/// The `meta` box, parsed.
pub(super) struct Meta {
    /// The box itself.
    pub(super) b: BmffBox,
    /// The primary item (`pitm`), if there is one.
    pub(super) primary: Option<u32>,
    /// The items (`iinf`).
    pub(super) iinf: Option<Iinf>,
    /// Where their data is (`iloc`).
    pub(super) iloc: Option<Iloc>,
    /// How they refer to each other (`iref`).
    pub(super) iref: Option<Iref>,
    /// The data stored in the box itself (`idat`).
    pub(super) idat: Option<BmffBox>,
    /// Their properties (`iprp`).
    pub(super) iprp: Option<Iprp>,
}

/// The item information box: one `infe` per item.
pub(super) struct Iinf {
    pub(super) b: BmffBox,
    pub(super) version: u8,
    pub(super) flags: u32,
    /// The entries that parse.
    pub(super) entries: Vec<Infe>,
    /// Every child box, parsed or not, in order.
    pub(super) children: Vec<BmffBox>,
}

/// One item: its id, type and, for a `mime` item, its content type. An
/// entry of version 0 or 1 has no type: its `kind` is zero.
pub(super) struct Infe {
    pub(super) b: BmffBox,
    pub(super) id: u32,
    pub(super) kind: [u8; 4],
    pub(super) content_type: Vec<u8>,
    pub(super) content_encoding: Vec<u8>,
}

/// The item location box: where each item's data is.
pub(super) struct Iloc {
    pub(super) b: BmffBox,
    pub(super) version: u8,
    pub(super) flags: u32,
    pub(super) offset_size: u8,
    pub(super) length_size: u8,
    pub(super) base_offset_size: u8,
    /// The index size in versions 1 and 2, reserved bits in version 0.
    pub(super) index_size: u8,
    /// The locations, in the order stored, which a rewrite keeps.
    pub(super) locations: Vec<Location>,
    /// Each location's item id and its index in `items`, sorted: a
    /// lookup by id is a binary search however many items there are.
    by_id: Vec<(u32, usize)>,
}

/// Where one item's data is: extents of the file (construction method
/// 0), of the `idat` box (1), or of other items (2).
#[derive(Clone)]
pub(super) struct Location {
    pub(super) id: u32,
    /// The 16 bits that hold the construction method (versions 1 and 2):
    /// 12 reserved, then the method.
    pub(super) method_field: u16,
    pub(super) data_reference_index: u16,
    pub(super) base_offset: u64,
    /// Its extents: nearly always one.
    pub(super) extents: SmallVec<[Extent; 1]>,
}

/// One extent of an item's data.
#[derive(Clone)]
pub(super) struct Extent {
    pub(super) index: u64,
    pub(super) offset: u64,
    /// 0 means the rest of the data source.
    pub(super) length: u64,
}

/// The item reference box: typed references from one item to others.
pub(super) struct Iref {
    pub(super) b: BmffBox,
    pub(super) version: u8,
    pub(super) flags: u32,
    pub(super) refs: Vec<Reference>,
}

/// One reference: from an item to others, of a type such as `cdsc`
/// (content describes) or `thmb` (thumbnail of).
#[derive(Clone)]
pub(super) struct Reference {
    pub(super) kind: [u8; 4],
    pub(super) from: u32,
    /// The items referred to: one or a few, but every tile of a grid.
    pub(super) to: SmallVec<[u32; 4]>,
}

/// The item properties box: the properties (`ipco`) and which items have
/// them (`ipma`).
pub(super) struct Iprp {
    pub(super) b: BmffBox,
    /// The properties, in order: an association's index counts from 1.
    pub(super) properties: Vec<BmffBox>,
    pub(super) ipma: Vec<Ipma>,
}

/// An item property association box.
pub(super) struct Ipma {
    pub(super) b: BmffBox,
    pub(super) version: u8,
    pub(super) flags: u32,
    /// Each item and its associations, as stored.
    pub(super) entries: Vec<IpmaEntry>,
}

/// An item's property associations, in an `ipma` box.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct IpmaEntry {
    /// The item's id.
    pub(super) item: u32,
    /// Its associations, as stored: an essential bit, then the property
    /// index, in 8 bits or (flag 1) 16; a few, so held inline.
    pub(super) associations: SmallVec<[u16; 8]>,
}

impl Ipma {
    /// Whether an association takes 16 bits.
    pub(super) const fn wide(&self) -> bool {
        self.flags & 1 != 0
    }
}

impl Iprp {
    /// The indices in `properties` of item `item`'s properties, sorted. An
    /// association's index counts from 1, under its top bit, which says
    /// whether the property is essential.
    pub(super) fn associations(&self, item: u32) -> Vec<usize> {
        let mut indices: Vec<usize> = self
            .ipma
            .iter()
            .flat_map(|ipma| {
                let mask = if ipma.wide() { 0x7FFF } else { 0x7F };
                ipma.entries
                    .iter()
                    .filter(move |entry| entry.item == item)
                    .flat_map(move |entry| entry.associations.iter().map(move |&a| a & mask))
            })
            .filter_map(|index| usize::from(index).checked_sub(1))
            .collect();
        indices.sort_unstable();
        indices.dedup();
        indices
    }
}

impl Location {
    /// How the item's data is built: 0 from the file, 1 from `idat`, 2
    /// from other items.
    pub(super) const fn method(&self) -> u16 {
        self.method_field & 0x0F
    }

    /// Where extent `e` starts in `source`, the range the data is read in,
    /// before it is cut to it.
    const fn extent_start(&self, source: &Range<u64>, e: &Extent) -> u64 {
        source
            .start
            .saturating_add(self.base_offset)
            .saturating_add(e.offset)
    }
}

impl Meta {
    /// Reads and parses the `meta` box `b` of `input`, and where a walk stopped
    /// at a broken box, if one did: of its children, or of theirs. What comes
    /// before is read. Only the children parsed are read, within
    /// [`Limits::max_metadata`] of `limits` together; `idat`, which may hold
    /// image data, is not.
    ///
    /// # Errors
    ///
    /// [`Error::LimitExceeded`] for children larger than that, or a table of
    /// more than [`Limits::max_items`] items, and [`Error::Malformed`] for a
    /// child whose fields cannot be read.
    ///
    /// [`Limits::max_metadata`]: field@Limits::max_metadata
    /// [`Limits::max_items`]: field@Limits::max_items
    pub(super) fn read(
        input: &mut impl Input,
        b: BmffBox,
        limits: &Limits,
    ) -> Result<(Self, Option<u64>)> {
        // A full box (version and flags first), but for QuickTime's form,
        // which starts with its children.
        let quicktime = input.array::<4>(b.data.start.saturating_add(4))? == Some(*b"hdlr");
        let children = b.data.start.saturating_add(if quicktime { 0 } else { 4 });
        let mut walk = Boxes::new(children..b.data.end);
        let mut meta = Self {
            b,
            primary: None,
            iinf: None,
            iloc: None,
            iref: None,
            idat: None,
            iprp: None,
        };
        let mut nested = None;
        let mut items = Items::new(limits.max_items);
        let mut read = 0u64;
        while let Some(child) = walk.next(input)? {
            match &child.kind {
                b"idat" => {
                    meta.idat.get_or_insert(child);
                    continue;
                }
                b"pitm" | b"iinf" | b"iloc" | b"iref" | b"iprp" => {}
                _ => continue,
            }
            read = read.saturating_add(child.len());
            check_metadata_len(read, limits.max_metadata)?;
            let body = input.read_range(child.data.clone())?;
            // A box the walk cut at the end of `meta` (the file ends inside
            // it) may not parse: it is left out, its cut already reported.
            // One that does not parse whole is malformed.
            let cut = walk.broken() == Some(child.start);
            match &child.kind {
                b"pitm" => {
                    let id = Fields::full(&body).and_then(|mut f| f.id(f.version >= 1));
                    meta.primary = parsed(id, &items, cut, child.start, "malformed pitm box")?;
                }
                b"iinf" if meta.iinf.is_none() => {
                    let iinf = parse_iinf(&body, child.clone(), &mut nested, &mut items);
                    meta.iinf = parsed(iinf, &items, cut, child.start, "malformed iinf box")?;
                }
                b"iloc" if meta.iloc.is_none() => {
                    let iloc = parse_iloc(&body, child.clone(), &mut items);
                    meta.iloc = parsed(iloc, &items, cut, child.start, "malformed iloc box")?;
                }
                b"iref" if meta.iref.is_none() => {
                    let iref = parse_iref(&body, child.clone(), &mut nested, &mut items);
                    meta.iref = parsed(iref, &items, cut, child.start, "malformed iref box")?;
                }
                b"iprp" if meta.iprp.is_none() => {
                    let iprp = parse_iprp(&body, child.clone(), &mut nested, &mut items);
                    meta.iprp = parsed(iprp, &items, cut, child.start, "malformed iprp box")?;
                }
                _ => {}
            }
        }
        let broken = [walk.broken(), nested].into_iter().flatten().min();
        Ok((meta, broken))
    }

    /// Where the item `id`'s data is: its first location, if it has more.
    pub(super) fn location(&self, id: u32) -> Option<&Location> {
        let iloc = self.iloc.as_ref()?;
        let first = iloc.by_id.partition_point(|&(item, _)| item < id);
        match iloc.by_id.get(first) {
            Some(&(item, index)) if item == id => iloc.locations.get(index),
            _ => None,
        }
    }

    /// The items that have a `cdsc` (content describes) reference to the
    /// primary item, sorted.
    pub(super) fn describing_primary(&self) -> Vec<u32> {
        let Some(primary) = self.primary else {
            return Vec::new();
        };
        let mut items: Vec<u32> = self
            .iref
            .iter()
            .flat_map(|iref| &iref.refs)
            .filter(|r| &r.kind == b"cdsc" && r.to.contains(&primary))
            .map(|r| r.from)
            .collect();
        items.sort_unstable();
        items.dedup();
        items
    }

    /// The file ranges of item `id`'s data, from its location, in a file
    /// of `len` bytes: each extent cut at the end of its source.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for data built from other items
    /// (construction method 2) or kept in another file (a data reference
    /// other than 0), and [`Error::Malformed`] for data in an `idat` box
    /// the file lacks.
    pub(super) fn extents(&self, location: &Location, len: u64) -> Result<Vec<Range<u64>>> {
        if location.data_reference_index != 0 {
            return Err(Error::Unsupported {
                what: "a HEIF item whose data is in another file",
            });
        }
        if location.method() > 1 {
            return Err(Error::Unsupported {
                what: "a HEIF item built from other items (iloc construction method 2)",
            });
        }
        let source = self.source(location, len).ok_or(Error::malformed(
            self.b.start,
            "HEIF item data in a missing idat box",
        ))?;
        Ok(location
            .extents
            .iter()
            .map(|e| {
                let start = location.extent_start(&source, e).min(source.end);
                let end = match e.length {
                    0 => source.end,
                    n => start.saturating_add(n).min(source.end),
                };
                start..end
            })
            .collect())
    }

    /// Where an extent of `location` was meant to end past the end of its
    /// source (the file of `len` bytes, or `idat`), if one was: where its
    /// source ends inside it.
    pub(super) fn cut_at(&self, location: &Location, len: u64) -> Option<u64> {
        let source = self.source(location, len)?;
        location.extents.iter().find_map(|e| {
            let at = location.extent_start(&source, e);
            (at.saturating_add(e.length) > source.end).then_some(at.min(source.end))
        })
    }

    /// The range `location`'s data is read in, in a file of `len` bytes:
    /// the file (construction method 0) or `idat` (1). `None` for data
    /// built from other items (2), or in an `idat` the file lacks.
    fn source(&self, location: &Location, len: u64) -> Option<Range<u64>> {
        match location.method() {
            0 => Some(0..len),
            1 => self.idat.as_ref().map(|idat| idat.data.clone()),
            _ => None,
        }
    }
}

/// A child of `meta`, `parsed` or not: refused if a table declared more
/// `items` than allowed, left out if the walk `cut` it (the file ends
/// inside it), else malformed, at `at`.
fn parsed<T>(
    parsed: Option<T>,
    items: &Items,
    cut: bool,
    at: u64,
    reason: &'static str,
) -> Result<Option<T>> {
    items.check()?;
    match parsed {
        Some(parsed) => Ok(Some(parsed)),
        None if cut => Ok(None),
        None => Err(Error::malformed(at, reason)),
    }
}

/// `b`, `by` bytes further on.
fn shifted(b: &BmffBox, by: u64) -> BmffBox {
    BmffBox {
        kind: b.kind,
        start: b.start.saturating_add(by),
        data: b.data.start.saturating_add(by)..b.data.end.saturating_add(by),
        end: b.end.saturating_add(by),
    }
}

/// Big-endian fields read in order from a box payload.
struct Fields<'a> {
    data: &'a [u8],
    at: usize,
    version: u8,
    flags: u32,
}

impl<'a> Fields<'a> {
    /// The fields of a plain box.
    const fn plain(data: &'a [u8]) -> Self {
        Self {
            data,
            at: 0,
            version: 0,
            flags: 0,
        }
    }

    /// The fields of a full box, past its version and flags.
    fn full(data: &'a [u8]) -> Option<Self> {
        let mut f = Self::plain(data);
        let word = f.u32()?;
        f.version = u8::try_from(word >> 24).ok()?;
        f.flags = word & 0x00FF_FFFF;
        Some(f)
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let out = self.data.get(self.at..end)?;
        self.at = end;
        Some(out)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    /// A field of `size` bytes: 0 (absent, so 0), 4 or 8.
    fn sized(&mut self, size: u8) -> Option<u64> {
        match size {
            0 => Some(0),
            4 => self.u32().map(u64::from),
            8 => Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?)),
            _ => None,
        }
    }

    /// An item id: 32 bits if `wide`, else 16.
    fn id(&mut self, wide: bool) -> Option<u32> {
        if wide {
            self.u32()
        } else {
            self.u16().map(u32::from)
        }
    }

    /// A NUL-terminated string, without its NUL; the rest of the data if
    /// it has none (**quirk**: some writers leave the last one out).
    fn string(&mut self) -> &'a [u8] {
        let rest = self.data.get(self.at..).unwrap_or_default();
        let len = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        self.at = self
            .at
            .saturating_add(len)
            .saturating_add(usize::from(len < rest.len()));
        rest.get(..len).unwrap_or_default()
    }

    /// Where the next field starts, as an offset in the payload.
    fn offset(&self) -> u64 {
        u64::try_from(self.at).unwrap_or(u64::MAX)
    }
}

/// The most items one table may declare ([`Limits::max_items`]), and
/// whether one declared more: a parser that finds it so stops, as for a
/// malformed box, and [`Items::check`] tells the two apart.
///
/// [`Limits::max_items`]: field@Limits::max_items
struct Items {
    max: u32,
    exceeded: bool,
}

impl Items {
    const fn new(max: u32) -> Self {
        Self {
            max,
            exceeded: false,
        }
    }

    /// Whether a table of `count` items is within the limit; one that is
    /// not is noted.
    fn admit(&mut self, count: impl TryInto<u32>) -> bool {
        let within = count.try_into().is_ok_and(|count| count <= self.max);
        self.exceeded |= !within;
        within
    }

    /// [`Error::LimitExceeded`] if a table declared more items than allowed.
    fn check(&self) -> Result<()> {
        if self.exceeded {
            return Err(Error::LimitExceeded(Limit::Items));
        }
        Ok(())
    }
}

/// Records, in `nested`, where `walk` (of a payload that starts at `base`)
/// stopped at a broken box, if it did and nothing earlier has.
fn note_broken(walk: &Boxes, base: u64, nested: &mut Option<u64>) {
    if let Some(at) = walk.broken() {
        let at = base.saturating_add(at);
        *nested = Some(nested.map_or(at, |first| first.min(at)));
    }
}

/// Parses the payload `body` of the `iinf` box `b`, noting a broken `infe`
/// in `nested`, and more `infe` boxes than `items` allows. Its entry count
/// is not needed: the `infe` boxes are what there is.
fn parse_iinf(
    body: &[u8],
    b: BmffBox,
    nested: &mut Option<u64>,
    items: &mut Items,
) -> Option<Iinf> {
    let mut f = Fields::full(body)?;
    let _count = if f.version == 0 {
        u32::from(f.u16()?)
    } else {
        f.u32()?
    };
    let start = f.offset();
    let mut walk = Boxes::new(start..u64::try_from(body.len()).ok()?);
    let slice = &mut Slice(body);
    let mut entries = Vec::new();
    let mut children = Vec::new();
    let mut infes = 0usize;
    while let Some(child) = walk.next(slice).ok()? {
        let child_at = shifted(&child, b.data.start);
        if &child.kind == b"infe" {
            // Every `infe` counts, a broken one kept as a child too.
            infes = infes.saturating_add(1);
            if !items.admit(infes) {
                return None;
            }
            if let Some(infe) = parse_infe(slice.get(child.data.clone()).ok()?, child_at.clone()) {
                entries.push(infe);
            }
        }
        children.push(child_at);
    }
    note_broken(&walk, b.data.start, nested);
    Some(Iinf {
        b,
        version: f.version,
        flags: f.flags,
        entries,
        children,
    })
}

/// Parses the payload `body` of the `infe` box `b`. Versions 0 and 1 have
/// no item type, so no item they describe is one this crate reads: only
/// their id is kept.
fn parse_infe(body: &[u8], b: BmffBox) -> Option<Infe> {
    let mut f = Fields::full(body)?;
    let id = f.id(f.version >= 3)?;
    if f.version < 2 {
        return Some(Infe {
            b,
            id,
            kind: [0; 4],
            content_type: Vec::new(),
            content_encoding: Vec::new(),
        });
    }
    let _protection = f.u16()?;
    let kind: [u8; 4] = f.take(4)?.try_into().ok()?;
    let _name = f.string();
    let (content_type, content_encoding) = if &kind == b"mime" {
        (f.string().to_vec(), f.string().to_vec())
    } else {
        (Vec::new(), Vec::new())
    };
    Some(Infe {
        b,
        id,
        kind,
        content_type,
        content_encoding,
    })
}

/// Parses the payload `body` of the `iloc` box `b`, if it declares no more
/// items than `items` allows. It may hold no more extents than bytes: with
/// every field 0 bytes wide an extent takes none, and a small box could
/// declare millions.
fn parse_iloc(body: &[u8], b: BmffBox, items: &mut Items) -> Option<Iloc> {
    let mut f = Fields::full(body)?;
    let version = f.version;
    if version > 2 {
        return None;
    }
    let sizes = f.u8()?;
    let more = f.u8()?;
    let (offset_size, length_size) = (sizes >> 4, sizes & 0x0F);
    let (base_offset_size, index_size) = (more >> 4, more & 0x0F);
    let count = if version < 2 {
        u32::from(f.u16()?)
    } else {
        f.u32()?
    };
    if !items.admit(count) {
        return None;
    }
    let indexed = version >= 1 && index_size > 0;
    let mut extents_left = body.len();
    // An item takes at least 6 bytes: room for as many as the box holds.
    let mut locations = Vec::with_capacity(usize::try_from(count).unwrap_or(0).min(body.len() / 6));
    for _ in 0..count {
        let id = f.id(version == 2)?;
        let method_field = if version >= 1 { f.u16()? } else { 0 };
        let data_reference_index = f.u16()?;
        let base_offset = f.sized(base_offset_size)?;
        let extent_count = f.u16()?;
        extents_left = extents_left.checked_sub(usize::from(extent_count))?;
        let mut extents = SmallVec::new();
        for _ in 0..extent_count {
            let index = if indexed { f.sized(index_size)? } else { 0 };
            extents.push(Extent {
                index,
                offset: f.sized(offset_size)?,
                length: f.sized(length_size)?,
            });
        }
        locations.push(Location {
            id,
            method_field,
            data_reference_index,
            base_offset,
            extents,
        });
    }
    // Sorted by id, then by position: the first of an id's locations
    // comes first.
    let mut by_id: Vec<(u32, usize)> = locations
        .iter()
        .enumerate()
        .map(|(i, l)| (l.id, i))
        .collect();
    by_id.sort_unstable();
    Some(Iloc {
        b,
        version,
        flags: f.flags,
        offset_size,
        length_size,
        base_offset_size,
        index_size,
        locations,
        by_id,
    })
}

/// Parses the payload `body` of the `iref` box `b`, noting a broken
/// reference box in `nested`, and more references, or items referred to by
/// one, than `items` allows.
fn parse_iref(
    body: &[u8],
    b: BmffBox,
    nested: &mut Option<u64>,
    items: &mut Items,
) -> Option<Iref> {
    let f = Fields::full(body)?;
    let wide = f.version >= 1;
    let mut walk = Boxes::new(f.offset()..u64::try_from(body.len()).ok()?);
    let slice = &mut Slice(body);
    let mut refs = Vec::new();
    while let Some(reference) = walk.next(slice).ok()? {
        let mut r = Fields::plain(slice.get(reference.data.clone()).ok()?);
        let from = r.id(wide)?;
        let count = r.u16()?;
        if !items.admit(refs.len().saturating_add(1)) || !items.admit(count) {
            return None;
        }
        let mut to = SmallVec::new();
        for _ in 0..count {
            to.push(r.id(wide)?);
        }
        refs.push(Reference {
            kind: reference.kind,
            from,
            to,
        });
    }
    note_broken(&walk, b.data.start, nested);
    Some(Iref {
        b,
        version: f.version,
        flags: f.flags,
        refs,
    })
}

/// Parses the payload `body` of the `iprp` box `b`, noting a broken box
/// in it, or in `ipco`, in `nested`, and an `ipma` box of more items than
/// `items` allows.
fn parse_iprp(
    body: &[u8],
    b: BmffBox,
    nested: &mut Option<u64>,
    items: &mut Items,
) -> Option<Iprp> {
    let at = |child: &BmffBox| shifted(child, b.data.start);
    let slice = &mut Slice(body);
    let mut properties = Vec::new();
    let mut ipma = Vec::new();
    let mut walk = Boxes::new(0..u64::try_from(body.len()).ok()?);
    while let Some(child) = walk.next(slice).ok()? {
        match &child.kind {
            b"ipco" if properties.is_empty() => {
                let mut props = Boxes::new(child.data.clone());
                while let Some(property) = props.next(slice).ok()? {
                    properties.push(at(&property));
                }
                note_broken(&props, b.data.start, nested);
            }
            b"ipma" => {
                let mut f = Fields::full(slice.get(child.data.clone()).ok()?)?;
                let mut associations = Ipma {
                    b: at(&child),
                    version: f.version,
                    flags: f.flags,
                    entries: Vec::new(),
                };
                let count = f.u32()?;
                if !items.admit(count) {
                    return None;
                }
                for _ in 0..count {
                    let item = f.id(f.version >= 1)?;
                    let mut indexes = SmallVec::new();
                    for _ in 0..f.u8()? {
                        indexes.push(if associations.wide() {
                            f.u16()?
                        } else {
                            u16::from(f.u8()?)
                        });
                    }
                    associations.entries.push(IpmaEntry {
                        item,
                        associations: indexes,
                    });
                }
                ipma.push(associations);
            }
            _ => {}
        }
    }
    note_broken(&walk, b.data.start, nested);
    Some(Iprp {
        b,
        properties,
        ipma,
    })
}
