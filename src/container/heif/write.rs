//! Writing Exif into a HEIF file, and removing items from one, as a
//! minimal diff.
//!
//! The new payload takes the old one's place in the file (or in `idat`),
//! and every byte after it moves by the change in length. So every
//! absolute offset past a change moves with it: the `iloc` offsets of the
//! other items, the chunk offsets of a `moov` (an image sequence or an
//! animated AVIF), and the size of every box a change is inside. A file
//! without an Exif item gets a new one, linked to the primary item by a
//! `cdsc` reference, its payload in a new `mdat` at the end. Removing Exif
//! removes the item and its data, so no reader finds it and no byte of it
//! is left; so does removing any other item (XMP, say). The `meta`
//! children that change (`iinf`, `iloc`, `iref`, `ipma`) are rebuilt whole;
//! everything else is copied.

use alloc::vec::Vec;
use core::ops::Range;

use smallvec::{SmallVec, smallvec};

use super::meta::{Extent, Iinf, Iloc, Ipma, Location, Meta, Reference};
use crate::Limits;
use crate::container::bmff::write::{
    be16, be32, chunk_extents, full_box, len_of, relocate_chunk_offsets, resize, sample_tables,
    version_flags,
};
use crate::container::bmff::{self, BmffBox, BmffInput, Boxes};
use crate::container::pieces::Edits;
use crate::container::{Input, InputExt, Pieces};
use crate::error::{Error, Result};

/// The item that holds the new payload.
struct Target {
    id: u32,
    /// Whether the item is new.
    added: bool,
    /// The payload's length.
    len: u64,
    /// Where it goes: in place of the old payload's first extent (in `idat`
    /// for construction method 1), or `None` for a new `mdat` box at the
    /// end of the file.
    in_place: Option<Range<u64>>,
    method: u16,
}

impl Target {
    /// The item's location, `location` pointing at the payload where
    /// `moved` puts it, in a file of `file_len` bytes whose `idat` data
    /// starts at `idat`.
    fn locate(
        &self,
        location: &Location,
        moved: impl Fn(u64) -> u64,
        idat: Option<u64>,
        file_len: u64,
    ) -> Location {
        let (origin, at) = match &self.in_place {
            Some(range) if self.method == 1 => (moved(idat.unwrap_or(0)), moved(range.start)),
            Some(range) => (0, moved(range.start)),
            // The new `mdat` ends the file.
            None => (0, moved(file_len).saturating_sub(self.len)),
        };
        let mut method_field = location.method_field;
        if self.in_place.is_none() {
            method_field &= !0x0F;
        }
        Location {
            method_field,
            base_offset: 0,
            extents: smallvec![Extent {
                index: 0,
                offset: at.saturating_sub(origin),
                length: self.len,
            }],
            ..location.clone()
        }
    }
}

/// A HEIF file's top-level boxes and its `meta` box, parsed: what every
/// edit starts from.
struct File {
    len: u64,
    top: Vec<BmffBox>,
    meta: Meta,
}

impl File {
    /// Reads the file behind `input`, within `limits`.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] for a file whose boxes are cut or malformed, or
    /// which has no `meta` box; [`Error::Unsupported`] for a minimized or
    /// fragmented file; and [`Error::LimitExceeded`] for a `meta` box over
    /// `limits`.
    fn read(input: &mut impl Input, limits: &Limits) -> Result<Self> {
        let len = input.known_len()?;
        let (top, broken) = Boxes::new(0..len).collect(input)?;
        if let Some(at) = broken {
            return Err(Error::malformed(at, "truncated HEIF box"));
        }
        if top.iter().any(|b| &b.kind == b"mini") {
            return Err(Error::Unsupported {
                what: "a minimized HEIF file (mini box)",
            });
        }
        // A fragment says where its samples are itself (`tfhd`, `trun`), an
        // offset possibly absolute: moving data would leave it pointing at
        // other bytes.
        if top.iter().any(|b| &b.kind == b"moof") {
            return Err(Error::Unsupported {
                what: "a fragmented HEIF file (moof box)",
            });
        }
        let Some(meta_box) = top.iter().find(|b| &b.kind == b"meta") else {
            return Err(Error::malformed(0, "HEIF file without a meta box"));
        };
        let (meta, broken) = Meta::read(input, meta_box.clone(), limits)?;
        if let Some(at) = broken {
            return Err(Error::malformed(at, "truncated box in HEIF meta box"));
        }
        Ok(Self { len, top, meta })
    }
}

/// A new Exif payload: the TIFF block, the item it goes in (`None` for a
/// new one), and whether the bytes the old payload's TIFF header offset
/// skips are kept.
struct NewExif {
    rewritten: Option<u32>,
    tiff: Vec<u8>,
    keep_skipped: bool,
}

/// Plans the file behind `input`, read within `limits`, with its Exif item
/// holding `tiff`, or with no Exif item when `tiff` is `None`. Other Exif
/// items are removed. The bytes an old payload's TIFF header offset skips
/// (an Exif header, say) are kept if `keep_skipped`, else zeroed: they are
/// not the model's.
///
/// # Errors
///
/// As [`remove_items`], and [`Error::Malformed`] for a file without a
/// primary item to link a new Exif item to.
pub(super) fn splice(
    input: &mut impl Input,
    limits: &Limits,
    tiff: Option<Vec<u8>>,
    keep_skipped: bool,
) -> Result<Pieces> {
    let file = File::read(input, limits)?;
    let (chosen, others) = super::choose(&file.meta, |e| &e.kind == b"Exif");
    let mut removed: Vec<u32> = others.iter().map(|e| e.id).collect();
    let exif = match tiff {
        Some(tiff) => Some(NewExif {
            rewritten: chosen.map(|e| e.id),
            tiff,
            keep_skipped,
        }),
        None => {
            removed.extend(chosen.map(|e| e.id));
            None
        }
    };
    edit(input, limits, &file, removed, exif)
}

/// Plans the file behind `input`, read within `limits`, without the items
/// `ids`: their `iinf`, `iloc`, `iref` and `ipma` entries and their data
/// go, and everything after a change moves with it.
///
/// # Errors
///
/// [`Error::Malformed`] for a file whose boxes are cut or malformed, which
/// has no `meta` box, item information or item locations, or whose item
/// data overlaps its structure; [`Error::Unsupported`] for a minimized or
/// fragmented file, item data the file shares with another item or a
/// track, builds from other items or keeps in another file, or a last box
/// that runs to the end of the file when one must follow it;
/// [`Error::TooLarge`] for an offset or box size that no longer fits its
/// field; and [`Error::LimitExceeded`] for a `meta` box or sample table
/// over `limits`.
pub(super) fn remove_items(
    input: &mut impl Input,
    limits: &Limits,
    ids: Vec<u32>,
) -> Result<Pieces> {
    let file = File::read(input, limits)?;
    edit(input, limits, &file, ids, None)
}

/// Plans `file`, read from `input`, without the items `removed`, and with
/// the new Exif payload `exif`, if any, reading its sample tables within
/// `limits`.
fn edit(
    input: &mut impl Input,
    limits: &Limits,
    file: &File,
    mut removed: Vec<u32>,
    exif: Option<NewExif>,
) -> Result<Pieces> {
    let File { len, top, meta } = file;
    let (len, meta) = (*len, meta);
    if exif.is_none() && removed.is_empty() {
        return Ok(Edits::default().apply(len));
    }
    let rewritten = exif.as_ref().and_then(|e| e.rewritten);
    // Sorted, for lookups among many items.
    removed.sort_unstable();
    removed.dedup();
    let is_removed = |id: &u32| removed.binary_search(id).is_ok();
    let (Some(iinf), Some(iloc)) = (&meta.iinf, &meta.iloc) else {
        return Err(Error::malformed(
            meta.b.start,
            "HEIF meta box without item information or locations",
        ));
    };

    // The data of the removed items and of the item rewritten: item data
    // no other item shares.
    let data_of = |id: u32| match meta.location(id) {
        Some(location) => owned_extents(meta, location, len),
        None => Ok(Vec::new()),
    };
    let mut cut = Vec::new();
    for &id in &removed {
        match meta.location(id) {
            // Built from other items' data, or in another file: it has no
            // bytes of its own here, and goes with its entries alone.
            Some(l) if l.method() == 2 || l.data_reference_index != 0 => {}
            _ => cut.extend(data_of(id)?),
        }
    }
    let old = rewritten.map(data_of).transpose()?.unwrap_or_default();
    let mut owners = removed.clone();
    owners.extend(rewritten);
    owners.sort_unstable();
    // An item built from others' data (construction method 2) finds it
    // through its `iloc` references, by offset: a source removed or
    // rewritten would leave it pointing at other bytes, or none.
    let mut built: Vec<u32> = meta
        .iloc
        .iter()
        .flat_map(|iloc| &iloc.locations)
        .filter(|l| l.method() == 2 && owners.binary_search(&l.id).is_err())
        .map(|l| l.id)
        .collect();
    built.sort_unstable();
    let source_goes = meta.iref.iter().flat_map(|i| &i.refs).any(|r| {
        &r.kind == b"iloc"
            && built.binary_search(&r.from).is_ok()
            && r.to.iter().any(|id| owners.binary_search(id).is_ok())
    });
    if source_goes {
        return Err(Error::Unsupported {
            what: "HEIF item data another item is built from",
        });
    }
    // Top-level boxes are in file order, so these are sorted.
    let mdats: Vec<&BmffBox> = top.iter().filter(|b| &b.kind == b"mdat").collect();
    let tables = sample_tables(input, top)?;
    let freed = [&cut[..], &old[..]].concat();
    if !freed.is_empty() {
        let mut owned = chunk_extents(input, &tables, limits.max_metadata)?;
        let others = meta
            .iloc
            .iter()
            .flat_map(|iloc| &iloc.locations)
            .filter(|l| owners.binary_search(&l.id).is_err());
        for location in others {
            // Items in another file or built from other items own no bytes
            // here.
            if let Ok(extents) = meta.extents(location, len) {
                owned.extend(extents);
            }
        }
        check_freed(&mdats, meta, freed, &owned)?;
    }

    // The new payload: in place of the old one's first extent, the others
    // cut, or in a new `mdat` at the end.
    let mut edits = Edits::default();
    // The length of a new `mdat` at the end, if one is appended.
    let mut appended = 0;
    let target = match exif {
        None => None,
        Some(NewExif {
            tiff, keep_skipped, ..
        }) => {
            let payload = payload(input, old.first(), tiff, keep_skipped)?;
            let target = Target {
                id: match rewritten {
                    Some(id) => id,
                    None if meta.primary.is_some() => next_id(meta)?,
                    None => {
                        return Err(Error::malformed(
                            meta.b.start,
                            "HEIF file without a primary item",
                        ));
                    }
                },
                added: rewritten.is_none(),
                len: len_of(payload.len()),
                in_place: old.first().filter(|r| !r.is_empty()).cloned(),
                method: rewritten
                    .and_then(|id| meta.location(id))
                    .map_or(0, Location::method),
            };
            match &target.in_place {
                Some(range) => {
                    cut.extend(old.iter().skip(1).cloned());
                    edits.push(range.clone(), Pieces::from(payload));
                }
                None => {
                    cut.extend(old.iter().cloned());
                    check_appendable(input, top)?;
                    let mut mdat = bmff::header(*b"mdat", target.len);
                    mdat.extend(payload);
                    appended = len_of(mdat.len());
                    edits.push(len..len, Pieces::from(mdat));
                }
            }
            Some(target)
        }
    };
    // An `mdat` box the cut data fills goes whole, so none is left empty.
    for range in cut {
        let whole = mdats
            .binary_search_by_key(&range.start, |b| b.data.start)
            .ok()
            .and_then(|i| mdats.get(i))
            .filter(|b| b.data == range)
            .map_or(range, |b| b.start..b.end);
        edits.remove(whole);
    }
    let added = target.as_ref().filter(|t| t.added).map(|t| t.id);

    // `iinf`: the removed entries dropped, a new one added last.
    if !removed.is_empty() || added.is_some() {
        edits.push(
            iinf.b.start..iinf.b.end,
            rebuild_iinf(iinf, &removed, added),
        );
    }
    // `ipma`: the removed items' associations dropped.
    for ipma in meta.iprp.iter().flat_map(|iprp| &iprp.ipma) {
        if ipma.entries.iter().any(|entry| is_removed(&entry.item)) {
            edits.push(
                ipma.b.start..ipma.b.end,
                Pieces::from(rebuild_ipma(ipma, &removed)),
            );
        }
    }
    // `iref`: references from and to the removed items dropped, and the new
    // item's `cdsc` to the primary item added. A new `iref` follows `iloc`.
    let mut refs: Vec<Reference> = meta.iref.iter().flat_map(|r| r.refs.clone()).collect();
    refs.retain_mut(|r| {
        r.to.retain(|id| !is_removed(id));
        !is_removed(&r.from) && !r.to.is_empty()
    });
    if let (Some(id), Some(primary)) = (added, meta.primary) {
        refs.push(Reference {
            kind: *b"cdsc",
            from: id,
            to: smallvec![primary],
        });
    }
    let mut after_iloc = Vec::new();
    match &meta.iref {
        Some(iref) if !removed.is_empty() || added.is_some() => {
            let bytes = if refs.is_empty() {
                Vec::new()
            } else {
                encode_iref(iref.version, iref.flags, &refs)
            };
            edits.push(iref.b.start..iref.b.end, Pieces::from(bytes));
        }
        None if added.is_some() => after_iloc = encode_iref(0, 0, &refs),
        _ => {}
    }

    // `iloc`, last: its offsets depend on every other edit, and its length
    // on how wide they must be (not on their values). Widening a field only
    // grows it, so this ends.
    let mut locations: Vec<Location> = iloc
        .locations
        .iter()
        .filter(|l| !is_removed(&l.id))
        .cloned()
        .collect();
    // The new payload's location: a new item's, or one for an item the
    // file lists without any.
    if let Some(id) = target
        .as_ref()
        .map(|t| t.id)
        .filter(|&id| meta.location(id).is_none())
    {
        locations.push(Location {
            id,
            method_field: 0,
            data_reference_index: 0,
            base_offset: 0,
            extents: SmallVec::new(),
        });
    }
    let idat = meta.idat.as_ref().map(|b| b.data.start);
    let at = iloc.b.start..iloc.b.end;
    let index = edits.relocation();
    let mut layout = IlocLayout::of(iloc);
    let bytes = loop {
        let relocate = |moved: &dyn Fn(u64) -> u64| -> Vec<Location> {
            // Where the original data ends, when a new `mdat` follows it:
            // an extent to the end of the file must not take that in.
            let data_end = (appended > 0).then(|| moved(len).saturating_sub(appended));
            locations
                .iter()
                .map(|l| match &target {
                    Some(t) if t.id == l.id => t.locate(l, moved, idat, len),
                    _ => relocate(l, moved, idat, data_end),
                })
                .collect()
        };
        // The values are placeholders: only the length is wanted.
        let iloc_len = len_of(
            layout
                .encode(&relocate(&|at| at))
                .len()
                .saturating_add(after_iloc.len()),
        );
        let moved = |offset: u64| {
            let moved = index.moved(offset);
            if at.end <= offset {
                moved
                    .saturating_add(iloc_len)
                    .saturating_sub(at.end - at.start)
            } else {
                moved
            }
        };
        let relocated = relocate(&moved);
        match layout.widened(&relocated) {
            Some(wider) => layout = wider,
            None => break [layout.encode(&relocated), after_iloc].concat(),
        }
    };
    edits.push(at, Pieces::from(bytes));

    // The chunk offsets of every track, and the size of every box an edit
    // is inside: neither changes a length.
    let index = edits.relocation();
    let mut patches = Vec::new();
    for table in tables.iter().flat_map(|t| &t.offsets) {
        if let Some(bytes) =
            relocate_chunk_offsets(input, table, limits.max_metadata, |at| index.moved(at))?
        {
            patches.push((table.start..table.end, bytes));
        }
    }
    let sized = top
        .iter()
        .chain(&meta.idat)
        .chain(meta.iprp.iter().map(|iprp| &iprp.b));
    for b in sized {
        if let Some(patch) = resize(input, b, index.grown(&b.data))? {
            patches.push(patch);
        }
    }
    for (range, bytes) in patches {
        edits.push(range, Pieces::from(bytes));
    }
    Ok(edits.apply(len))
}

/// An item id, in 32 bits if `wide`, else 16.
fn push_id(out: &mut Vec<u8>, id: u32, wide: bool) {
    if wide {
        out.extend_from_slice(&id.to_be_bytes());
    } else {
        out.extend_from_slice(&be16(id));
    }
}

/// The file ranges of an item's data, from its `location`, in a file of
/// `len` bytes, for an item whose data the writer removes or replaces: an
/// extent of length 0 (the rest of its source) cannot be.
fn owned_extents(meta: &Meta, location: &Location, len: u64) -> Result<Vec<Range<u64>>> {
    if location.extents.iter().any(|e| e.length == 0) {
        return Err(Error::Unsupported {
            what: "a HEIF item that runs to the end of its data",
        });
    }
    meta.extents(location, len)
}

/// Refuses to free data that is not the writer's alone: each range must be
/// inside the data of one of the `mdats` (the top-level `mdat` boxes, in
/// order) or of `idat`, the boxes that only hold data (elsewhere, a nested
/// box's header or size could be cut), apart from the others, and overlap
/// none of the ranges `owned` by other items and by tracks.
///
/// # Errors
///
/// [`Error::Unsupported`] for a range outside `mdat` and `idat`, or one
/// that other data shares, and [`Error::Malformed`] for one that overlaps
/// another.
fn check_freed(
    mdats: &[&BmffBox],
    meta: &Meta,
    mut freed: Vec<Range<u64>>,
    owned: &[Range<u64>],
) -> Result<()> {
    let inside = |outer: &Range<u64>, r: &Range<u64>| outer.start <= r.start && r.end <= outer.end;
    let overlap = |a: &Range<u64>, b: &Range<u64>| a.start < b.end && b.start < a.end;
    freed.sort_by_key(|r| (r.start, r.end));
    let mut end = 0;
    for range in &freed {
        // The `mdat` it can be inside: the last that starts at or before it.
        let in_mdat = mdats
            .partition_point(|b| b.data.start <= range.start)
            .checked_sub(1)
            .and_then(|i| mdats.get(i))
            .is_some_and(|b| inside(&b.data, range));
        let in_data = in_mdat || meta.idat.iter().any(|idat| inside(&idat.data, range));
        if !in_data {
            return Err(Error::Unsupported {
                what: "HEIF item data outside mdat and idat",
            });
        }
        if range.start < end {
            return Err(Error::malformed(
                range.start,
                "HEIF item data overlapping other data",
            ));
        }
        end = range.end;
    }
    // `freed` is sorted and its ranges apart: the one an owned range could
    // overlap is the first that ends past its start.
    let shared = |e: &Range<u64>| {
        let first = freed.partition_point(|f| f.end <= e.start);
        freed.get(first).is_some_and(|f| overlap(e, f))
    };
    if owned.iter().any(shared) {
        return Err(Error::Unsupported {
            what: "HEIF item data shared with another item or a track",
        });
    }
    Ok(())
}

/// The payload of an Exif item holding `tiff`: the old one's TIFF header
/// offset and the bytes it skips (an Exif header, say), kept so the diff
/// stays small, or an offset of 0 for a new item. The skipped bytes are
/// zeroed unless `keep_skipped`.
fn payload(
    input: &mut impl Input,
    old: Option<&Range<u64>>,
    tiff: Vec<u8>,
    keep_skipped: bool,
) -> Result<Vec<u8>> {
    /// The most an old payload's header may skip to be kept.
    const MAX_KEPT: u64 = 64;
    let mut out = 0u32.to_be_bytes().to_vec();
    if let Some(old) = old
        && let Some(start) = input.exif_tiff(old.clone())?
        && start.start.saturating_sub(old.start) <= MAX_KEPT.saturating_add(4)
    {
        out = input.read_range(old.start..start.start)?;
        if !keep_skipped {
            out.get_mut(4..).unwrap_or_default().fill(0);
        }
    }
    out.extend(tiff);
    Ok(out)
}

/// The id for a new item: past every id the `meta` box uses, or the first
/// free one if the last is taken.
///
/// # Errors
///
/// [`Error::Unsupported`] if every id is taken.
pub(super) fn next_id(meta: &Meta) -> Result<u32> {
    let referenced = meta
        .iref
        .iter()
        .flat_map(|i| &i.refs)
        .flat_map(|r| r.to.iter().copied().chain([r.from]));
    let mut ids: Vec<u32> = meta
        .iinf
        .iter()
        .flat_map(|i| i.entries.iter().map(|e| e.id))
        .chain(
            meta.iloc
                .iter()
                .flat_map(|i| i.locations.iter().map(|l| l.id)),
        )
        .chain(referenced)
        .chain(meta.primary)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    match ids.last() {
        None => Ok(1),
        Some(&last) if last < u32::MAX => Ok(last.saturating_add(1)),
        // The first gap from 1 on (0 is not an item id).
        Some(_) => (1..=u32::MAX)
            .zip(ids.iter().skip_while(|&&id| id == 0))
            .find(|(want, have)| want != *have)
            .map(|(want, _)| want)
            .ok_or(Error::Unsupported {
                what: "a HEIF file whose item ids are all taken",
            }),
    }
}

/// Refuses to append a box after a last box that runs to the end of the
/// file (size 0): it would take the new box in.
fn check_appendable(input: &mut impl Input, top: &[BmffBox]) -> Result<()> {
    if let Some(last) = top.last()
        && input.array::<4>(last.start)? == Some([0; 4])
    {
        return Err(Error::Unsupported {
            what: "a HEIF file whose last box runs to the end of the file",
        });
    }
    Ok(())
}

/// `iinf` without the entries of the `removed` items (sorted), and with an
/// `Exif` entry for item `added` last: the kept entries copied as they are.
fn rebuild_iinf(iinf: &Iinf, removed: &[u32], added: Option<u32>) -> Pieces {
    let new_entry = added.map(|id| {
        let wide = id > u32::from(u16::MAX);
        let mut payload = Vec::new();
        push_id(&mut payload, id, wide);
        payload.extend_from_slice(&[0, 0]);
        payload.extend_from_slice(b"Exif\0");
        full_box(*b"infe", if wide { 3 } else { 2 }, 0, &payload)
    });
    // Where the removed entries start, sorted: `removed` is.
    let mut dropped: Vec<u64> = iinf
        .entries
        .iter()
        .filter(|e| removed.binary_search(&e.id).is_ok())
        .map(|e| e.b.start)
        .collect();
    dropped.sort_unstable();
    let kept: Vec<&BmffBox> = iinf
        .children
        .iter()
        .filter(|c| dropped.binary_search(&c.start).is_err())
        .collect();
    let count = kept.len().saturating_add(usize::from(new_entry.is_some()));
    let version = match iinf.version {
        0 if count > usize::from(u16::MAX) => 1,
        version => version,
    };
    let mut head = version_flags(version, iinf.flags).to_vec();
    match version {
        0 => head.extend_from_slice(&be16(count)),
        _ => head.extend_from_slice(&be32(count)),
    }
    let body_len = kept
        .iter()
        .map(|b| b.end.saturating_sub(b.start))
        .chain(new_entry.as_ref().map(|e| len_of(e.len())))
        .fold(len_of(head.len()), u64::saturating_add);
    let mut out = Pieces::from(bmff::header(*b"iinf", body_len));
    out.bytes(head);
    for child in kept {
        out.copy(child.start..child.end);
    }
    out.bytes(new_entry.unwrap_or_default());
    out
}

/// `ipma` without the associations of the `removed` items (sorted).
fn rebuild_ipma(ipma: &Ipma, removed: &[u32]) -> Vec<u8> {
    let entries: Vec<_> = ipma
        .entries
        .iter()
        .filter(|entry| removed.binary_search(&entry.item).is_err())
        .collect();
    let mut payload = be32(entries.len()).to_vec();
    for entry in entries {
        push_id(&mut payload, entry.item, ipma.version >= 1);
        payload.push(u8::try_from(entry.associations.len()).unwrap_or(u8::MAX));
        for &a in &entry.associations {
            if ipma.wide() {
                payload.extend_from_slice(&a.to_be_bytes());
            } else {
                payload.push(u8::try_from(a).unwrap_or(u8::MAX));
            }
        }
    }
    full_box(*b"ipma", ipma.version, ipma.flags, &payload)
}

/// An `iref` box holding `refs`, in version 1 (32-bit ids) if one needs
/// it.
fn encode_iref(version: u8, flags: u32, refs: &[Reference]) -> Vec<u8> {
    let wide = version >= 1
        || refs
            .iter()
            .flat_map(|r| r.to.iter().chain([&r.from]))
            .any(|&id| id > u32::from(u16::MAX));
    let mut payload = Vec::new();
    for r in refs {
        let mut body = Vec::new();
        push_id(&mut body, r.from, wide);
        body.extend_from_slice(&be16(r.to.len()));
        for &to in &r.to {
            push_id(&mut body, to, wide);
        }
        payload.extend(bmff::header(r.kind, len_of(body.len())));
        payload.extend(body);
    }
    full_box(*b"iref", u8::from(wide), flags, &payload)
}

/// `location` with every file offset moved as `moved` moves the bytes, in
/// a file whose `idat` data starts at `idat`. An item in another file or
/// built from other items has none. Each extent's offset counts from the
/// base, so the new base is the moved one, or an extent's if that comes
/// earlier (a base inside data a change removed moves differently from the
/// extents after it). An extent that runs to the end of the file (length
/// 0) gets its length when new data follows the original's end at
/// `data_end`.
fn relocate(
    location: &Location,
    moved: impl Fn(u64) -> u64,
    idat: Option<u64>,
    data_end: Option<u64>,
) -> Location {
    let mut l = location.clone();
    let origin = match (l.data_reference_index, l.method()) {
        (0, 0) => Some(0),
        (0, 1) => idat,
        _ => None,
    };
    let Some(origin) = origin else {
        return l;
    };
    let base = origin.saturating_add(l.base_offset);
    let starts: Vec<u64> = l
        .extents
        .iter()
        .map(|e| moved(base.saturating_add(e.offset)))
        .collect();
    let new_base = starts.iter().copied().fold(moved(base), u64::min);
    l.base_offset = new_base.saturating_sub(moved(origin));
    let in_file = l.method() == 0;
    for (e, start) in l.extents.iter_mut().zip(starts) {
        e.offset = start.saturating_sub(new_base);
        if e.length == 0
            && in_file
            && let Some(end) = data_end
        {
            e.length = end.saturating_sub(start);
        }
    }
    l
}

/// How `iloc` stores its fields: its version, and each field's width.
#[derive(Clone, PartialEq, Eq)]
struct IlocLayout {
    version: u8,
    flags: u32,
    offset_size: u8,
    length_size: u8,
    base_offset_size: u8,
    index_size: u8,
}

impl IlocLayout {
    fn of(iloc: &Iloc) -> Self {
        Self {
            version: iloc.version,
            flags: iloc.flags,
            offset_size: iloc.offset_size,
            length_size: iloc.length_size,
            base_offset_size: iloc.base_offset_size,
            index_size: iloc.index_size,
        }
    }

    /// Whether an extent index is stored.
    const fn indexed(&self) -> bool {
        self.version >= 1 && self.index_size > 0
    }

    /// A wider layout if `locations` need one: an id past 16 bits, or a
    /// value past its field (an absent one holds only 0).
    fn widened(&self, locations: &[Location]) -> Option<Self> {
        /// The width a field of `size` bytes must grow to for `value`.
        fn field_for(value: u64, size: u8) -> u8 {
            match size {
                8 => 8,
                _ if value > u64::from(u32::MAX) => 8,
                0 if value == 0 => 0,
                _ => 4,
            }
        }
        let mut wider = self.clone();
        if locations.iter().any(|l| l.id > u32::from(u16::MAX)) {
            wider.version = 2;
        }
        for l in locations {
            wider.base_offset_size = field_for(l.base_offset, wider.base_offset_size);
            for e in &l.extents {
                wider.offset_size = field_for(e.offset, wider.offset_size);
                wider.length_size = field_for(e.length, wider.length_size);
            }
        }
        (wider != *self).then_some(wider)
    }

    /// The `iloc` box holding `locations`, in this layout.
    fn encode(&self, locations: &[Location]) -> Vec<u8> {
        let sized = |out: &mut Vec<u8>, value: u64, size: u8| match size {
            4 => out.extend_from_slice(&be32(value)),
            8 => out.extend_from_slice(&value.to_be_bytes()),
            _ => {}
        };
        let mut payload = alloc::vec![
            (self.offset_size << 4) | self.length_size,
            (self.base_offset_size << 4) | self.index_size,
        ];
        if self.version < 2 {
            payload.extend_from_slice(&be16(locations.len()));
        } else {
            payload.extend_from_slice(&be32(locations.len()));
        }
        for l in locations {
            push_id(&mut payload, l.id, self.version == 2);
            if self.version >= 1 {
                payload.extend_from_slice(&l.method_field.to_be_bytes());
            }
            payload.extend_from_slice(&l.data_reference_index.to_be_bytes());
            sized(&mut payload, l.base_offset, self.base_offset_size);
            payload.extend_from_slice(&be16(l.extents.len()));
            for e in &l.extents {
                if self.indexed() {
                    sized(&mut payload, e.index, self.index_size);
                }
                sized(&mut payload, e.offset, self.offset_size);
                sized(&mut payload, e.length, self.length_size);
            }
        }
        full_box(*b"iloc", self.version, self.flags, &payload)
    }
}
