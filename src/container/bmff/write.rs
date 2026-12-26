//! Writing ISOBMFF files: encoding boxes and fields, and keeping the
//! offsets and sizes a change moves in step. Shared by the formats that
//! edit a box file in place (HEIF; Canon CR3 next).

use alloc::vec::Vec;
use core::ops::Range;

use super::{BmffBox, Boxes, header};
use crate::container::{Input, InputExt};
use crate::error::{Error, Result};

/// `n` as a `u64`.
pub(in crate::container) fn len_of(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// `n` as a big-endian u16, saturated.
pub(in crate::container) fn be16(n: impl TryInto<u16>) -> [u8; 2] {
    n.try_into().unwrap_or(u16::MAX).to_be_bytes()
}

/// `n` as a big-endian u32, saturated.
pub(in crate::container) fn be32(n: impl TryInto<u32>) -> [u8; 4] {
    n.try_into().unwrap_or(u32::MAX).to_be_bytes()
}

/// `n` as a 32-bit field.
///
/// # Errors
///
/// [`Error::TooLarge`] if it does not fit.
fn u32_field(n: u64) -> Result<u32> {
    u32::try_from(n)
        .map_err(|_| Error::too_large(usize::try_from(n).unwrap_or(usize::MAX), u32::MAX as usize))
}

/// The version and flags that start a full box.
pub(in crate::container) fn version_flags(version: u8, flags: u32) -> [u8; 4] {
    ((u32::from(version) << 24) | (flags & 0x00FF_FFFF)).to_be_bytes()
}

/// A full box of `kind` holding `payload`.
pub(in crate::container) fn full_box(
    kind: [u8; 4],
    version: u8,
    flags: u32,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = header(kind, len_of(payload.len()).saturating_add(4));
    out.extend_from_slice(&version_flags(version, flags));
    out.extend_from_slice(payload);
    out
}

/// One track's sample tables: where its chunks are (`stco` or `co64`; a
/// track should have one, and every one is kept in step), how many samples
/// each holds (`stsc`) and their sizes (`stsz` or `stz2`).
pub(in crate::container) struct SampleTables {
    pub(in crate::container) offsets: Vec<BmffBox>,
    pub(in crate::container) per_chunk: Option<BmffBox>,
    pub(in crate::container) sizes: Option<BmffBox>,
}

/// The sample tables of every track of the file's `moov` box, if it has
/// one, that has chunk offsets.
pub(in crate::container) fn sample_tables(
    input: &mut impl Input,
    top: &[BmffBox],
) -> Result<Vec<SampleTables>> {
    let mut tables = Vec::new();
    for moov in top.iter().filter(|b| &b.kind == b"moov") {
        let mut traks = Boxes::new(moov.data.clone());
        while let Some(trak) = traks.find(input, b"trak")? {
            let mut stbl = Some(trak);
            for kind in [b"mdia", b"minf", b"stbl"] {
                stbl = match stbl {
                    Some(b) => Boxes::new(b.data).find(input, kind)?,
                    None => break,
                };
            }
            let Some(stbl) = stbl else {
                continue;
            };
            let (mut offsets, mut per_chunk, mut sizes) = (Vec::new(), None, None);
            let mut children = Boxes::new(stbl.data);
            while let Some(child) = children.next(input)? {
                match &child.kind {
                    b"stco" | b"co64" => offsets.push(child),
                    b"stsc" => per_chunk = per_chunk.or(Some(child)),
                    b"stsz" | b"stz2" => sizes = sizes.or(Some(child)),
                    _ => {}
                }
            }
            if !offsets.is_empty() {
                tables.push(SampleTables {
                    offsets,
                    per_chunk,
                    sizes,
                });
            }
        }
    }
    Ok(tables)
}

/// The fields of the full box `b` past its version and flags, if it is no
/// longer than `max` bytes, and its entry count, the 32 bits after the
/// `fixed` bytes they start with: its entries follow.
fn read_table(
    input: &mut impl Input,
    b: &BmffBox,
    fixed: usize,
    max: usize,
) -> Result<(Vec<u8>, usize)> {
    crate::limits::check_metadata_len(b.len(), max)?;
    let mut fields = input.read_range(b.data.clone())?;
    fields.drain(..fields.len().min(4));
    let count = field(&fields, fixed, 4).ok_or_else(|| Error::malformed_sample_table(b))?;
    Ok((fields, usize::try_from(count).unwrap_or(usize::MAX)))
}

impl Error {
    /// For a sample table `b` whose fields do not hold its entries.
    fn malformed_sample_table(b: &BmffBox) -> Self {
        Self::malformed(b.start, "malformed sample table")
    }
}

/// The big-endian number of `width` bytes at `at` in `fields`.
fn field(fields: &[u8], at: usize, width: usize) -> Option<u64> {
    fields.get(at..at.checked_add(width)?).map(be_uint)
}

/// The big-endian number `bytes` hold, up to 8 of them.
fn be_uint(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0u64, |value, &b| (value << 8) | u64::from(b))
}

/// Where entry `index` of a table whose entries are `size` bytes and
/// start at `first` is, `into` bytes into it.
fn entry(first: usize, size: usize, index: usize, into: usize) -> usize {
    index
        .saturating_mul(size)
        .saturating_add(first)
        .saturating_add(into)
}

/// The file range of every chunk of every track in `tables`: from its
/// offset, as long as the samples it holds. Each table is read whole, if
/// it is no longer than `max` bytes.
///
/// # Errors
///
/// [`Error::Unsupported`] for a track without the tables that say how long
/// its chunks are, so what of the file it owns is unknown,
/// [`Error::Malformed`] for tables that do not hold their entries, and
/// [`Error::LimitExceeded`] for one longer than `max`.
pub(in crate::container) fn chunk_extents(
    input: &mut impl Input,
    tables: &[SampleTables],
    max: usize,
) -> Result<Vec<Range<u64>>> {
    let mut extents = Vec::new();
    for track in tables {
        let (Some(per_chunk), Some(sizes)) = (&track.per_chunk, &track.sizes) else {
            return Err(Error::Unsupported {
                what: "a HEIF track whose sample sizes are not known",
            });
        };
        // Each table's entries follow its count.
        let (runs, run_count) = read_table(input, per_chunk, 0, max)?;
        // `stsz`: one size for every sample (then no entries), or 0 and a
        // size each; `stz2`: 3 reserved bytes and the size's width in bits.
        let (size_fields, samples) = read_table(input, sizes, 4, max)?;
        let (constant, size_bits) = match &sizes.kind {
            b"stsz" => (
                field(&size_fields, 0, 4).ok_or_else(|| Error::malformed_sample_table(sizes))?,
                32,
            ),
            _ => (
                0,
                field(&size_fields, 3, 1).ok_or_else(|| Error::malformed_sample_table(sizes))?,
            ),
        };
        let size_of = |sample: usize| -> Option<u64> {
            if sample >= samples {
                return None;
            }
            if constant != 0 {
                return Some(constant);
            }
            match size_bits {
                4 => field(&size_fields, entry(8, 1, sample / 2, 0), 1).map(|byte| {
                    if sample.is_multiple_of(2) {
                        byte >> 4
                    } else {
                        byte & 0x0F
                    }
                }),
                8 => field(&size_fields, entry(8, 1, sample, 0), 1),
                16 => field(&size_fields, entry(8, 2, sample, 0), 2),
                32 => field(&size_fields, entry(8, 4, sample, 0), 4),
                _ => None,
            }
        };
        // Every chunk offset table's offsets, as many as it says it holds.
        let mut offset_tables = Vec::with_capacity(track.offsets.len());
        for table in &track.offsets {
            let (fields, chunks) = read_table(input, table, 0, max)?;
            let width = if &table.kind == b"co64" { 8 } else { 4 };
            let offsets = (0..chunks)
                .map(|chunk| {
                    field(&fields, entry(4, width, chunk, 0), width)
                        .ok_or_else(|| Error::malformed_sample_table(table))
                })
                .collect::<Result<Vec<u64>>>()?;
            offset_tables.push(offsets);
        }
        // Each chunk's length, once for every table: the sizes of the
        // samples its run puts in it.
        let chunks = offset_tables.iter().map(Vec::len).max().unwrap_or(0);
        let mut lengths = Vec::with_capacity(chunks);
        let mut run = 0usize;
        let mut sample = 0usize;
        for chunk in 0..chunks {
            // The run (first chunk, counting from 1, samples per chunk,
            // description) this chunk is in: the last that starts at or
            // before it.
            let number = u64::try_from(chunk).unwrap_or(u64::MAX).saturating_add(1);
            while run.saturating_add(1) < run_count
                && field(&runs, entry(4, 12, run.saturating_add(1), 0), 4)
                    .is_some_and(|first| first <= number)
            {
                run = run.saturating_add(1);
            }
            let starts = field(&runs, entry(4, 12, run, 0), 4)
                .ok_or_else(|| Error::malformed_sample_table(per_chunk))?;
            let per = if starts <= number {
                field(&runs, entry(4, 12, run, 4), 4)
                    .ok_or_else(|| Error::malformed_sample_table(per_chunk))?
            } else {
                0
            };
            let per = usize::try_from(per).unwrap_or(usize::MAX);
            let len = if constant != 0 {
                constant.saturating_mul(u64::try_from(per).unwrap_or(u64::MAX))
            } else {
                let mut len = 0u64;
                for i in 0..per {
                    let size = size_of(sample.saturating_add(i))
                        .ok_or_else(|| Error::malformed_sample_table(sizes))?;
                    len = len.saturating_add(size);
                }
                len
            };
            sample = sample.saturating_add(per);
            lengths.push(len);
        }
        for offsets in offset_tables {
            for (offset, len) in offsets.into_iter().zip(&lengths) {
                extents.push(offset..offset.saturating_add(*len));
            }
        }
    }
    Ok(extents)
}

/// The chunk offset table `table`, if it is no longer than `max` bytes,
/// with every offset moved as `moved` moves the bytes, or `None` if none
/// moves.
///
/// # Errors
///
/// [`Error::TooLarge`] for a 32-bit offset (`stco`) moved past 4 GiB,
/// [`Error::Malformed`] for a table that does not hold its entries, and
/// [`Error::LimitExceeded`] for one longer than `max`.
pub(in crate::container) fn relocate_chunk_offsets(
    input: &mut impl Input,
    table: &BmffBox,
    max: usize,
    moved: impl Fn(u64) -> u64,
) -> Result<Option<Vec<u8>>> {
    crate::limits::check_metadata_len(table.len(), max)?;
    let mut bytes = input.read_range(table.start..table.end)?;
    let malformed = || Error::malformed(table.start, "malformed chunk offset table");
    // The header, version and flags, and entry count.
    let entries = usize::try_from(table.data.start.saturating_sub(table.start))
        .unwrap_or(usize::MAX)
        .saturating_add(8);
    let count = field(&bytes, entries.saturating_sub(4), 4).ok_or_else(malformed)?;
    let width = if &table.kind == b"co64" { 8 } else { 4 };
    let count = usize::try_from(count).unwrap_or(usize::MAX);
    let fields = bytes.get_mut(entries..).unwrap_or_default();
    if fields.len() / width < count {
        return Err(malformed());
    }
    let mut changed = false;
    for field in fields.chunks_exact_mut(width).take(count) {
        let old = be_uint(field);
        let new = moved(old);
        if new != old {
            changed = true;
            if width == 8 {
                field.copy_from_slice(&new.to_be_bytes());
            } else {
                field.copy_from_slice(&u32_field(new)?.to_be_bytes());
            }
        }
    }
    Ok(changed.then_some(bytes))
}

/// The size field of box `b` for a length of `size` bytes, as an edit (its
/// range and bytes), or `None` if it does not change: its size is the
/// same, or 0 (it runs to the end of the file, and keeps doing so).
///
/// # Errors
///
/// [`Error::TooLarge`] for a 32-bit size that no longer fits.
pub(in crate::container) fn resize(
    input: &mut impl Input,
    b: &BmffBox,
    data_len: u64,
) -> Result<Option<(Range<u64>, Vec<u8>)>> {
    if data_len == b.len() {
        return Ok(None);
    }
    let size = b
        .data
        .start
        .saturating_sub(b.start)
        .saturating_add(data_len);
    Ok(match input.array::<4>(b.start)?.map(u32::from_be_bytes) {
        Some(0) | None => None,
        // A 64-bit size follows the type.
        Some(1) => {
            let at = b.start.saturating_add(8);
            Some((at..at.saturating_add(8), size.to_be_bytes().to_vec()))
        }
        Some(_) => Some((
            b.start..b.start.saturating_add(4),
            u32_field(size)?.to_be_bytes().to_vec(),
        )),
    })
}
