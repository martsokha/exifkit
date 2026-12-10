//! MPF (CIPA DC-007) segments: the index of the images after a JPEG's EOI,
//! patched when a rewrite moves them or resizes the primary image.

use alloc::vec::Vec;
use core::ops::Range;

use super::Jpeg;
use crate::container::pieces::Edits;
use crate::container::{Input, InputExt, Piece, Pieces};
use crate::error::Result;
use crate::tiff::{Header as TiffHeader, RawIfd, View};

/// MP Entry tag of the MP Index IFD.
const MP_ENTRY: u16 = 0xB002;

impl<I: Input> Jpeg<'_, I> {
    /// Adds to `edits` a patch of every MPF segment in `mpfs` (whole segments,
    /// fill bytes included, in file order) for the other changes in `edits`,
    /// all before EOI. A rewrite never changes what an MPF segment means:
    /// each records its secondary images' offsets from itself, which move by
    /// what changes after it, and the primary image's size, which changes by
    /// everything before EOI. So every one is patched, a stray copy too; in
    /// a valid file there is one. Each patch replaces the segment from its
    /// marker with a [`Piece::Mpf`] of it. A segment whose `moved` and
    /// `grown` are both 0 is left as it is, unpatched; one that cannot be
    /// parsed is copied as it is when written.
    ///
    /// The changes after each segment come from running totals over the sorted
    /// changes, so many segments and changes cost one sort, not their product.
    /// Planning reads only what finds each marker (the fill bytes before it, in
    /// small steps); each segment is read and patched only as it is written,
    /// one at a time.
    pub(super) fn patch_mpfs(
        &mut self,
        mpfs: impl IntoIterator<Item = Range<u64>>,
        edits: &mut Edits,
    ) -> Result<()> {
        let mut changes: Vec<(u64, i64)> = edits.changes().collect();
        changes.sort_unstable_by_key(|&(at, _)| at);
        // `before[i]`: the total change of the first `i` changes.
        let mut before = Vec::with_capacity(changes.len().saturating_add(1));
        before.push(0i64);
        for &(_, delta) in &changes {
            let sum = before.last().copied().unwrap_or(0).saturating_add(delta);
            before.push(sum);
        }
        let grown = before.last().copied().unwrap_or(0);
        for mpf in mpfs {
            let first_after = changes.partition_point(|&(at, _)| at < mpf.end);
            let moved = grown.saturating_sub(before.get(first_after).copied().unwrap_or(0));
            if grown == 0 && moved == 0 {
                continue;
            }
            let Some(marker) = self.marker_in(&mpf)? else {
                continue;
            };
            let piece = Piece::Mpf {
                range: marker..mpf.end,
                moved,
                grown,
            };
            edits.push(marker..mpf.end, Pieces::from(piece));
        }
        Ok(())
    }

    /// Where the marker of the segment listed as `range` is: past the fill
    /// bytes (0xFF) that may precede it, read in small steps so a long run of
    /// them is never held. `None` if the range is all fill.
    pub(super) fn marker_in(&mut self, range: &Range<u64>) -> Result<Option<u64>> {
        // The marker is the last 0xFF before the first other byte.
        let code = self.input.find_in(range.clone(), |b| b != 0xFF)?;
        Ok(code
            .and_then(|code| code.checked_sub(1))
            .filter(|&m| m >= range.start))
    }
}

/// Rewrites the MP Entries of an MPF segment after a write: the offsets
/// of the secondary images move by `moved`, the bytes that changed between
/// the MPF segment and them (MPF offsets are relative to the MPF header),
/// and the primary image's size (its entry has offset 0) by `grown`, the
/// bytes that changed between its SOI and EOI. Returns `None` if the MPF
/// data cannot be parsed; the segment is then copied unchanged.
pub(in crate::container) fn patch_mpf(segment: &[u8], moved: i64, grown: i64) -> Option<Vec<u8>> {
    // FF E2 len(2) "MPF\0" then a TIFF structure.
    let mp_start = 8usize;
    let mp = segment.get(mp_start..)?;
    let header = TiffHeader::parse(mp).ok()?;
    let order = header.byte_order;
    let reader = View::new(mp, order);
    let ifd = RawIfd::parse(reader, header.ifd0_offset)?;
    let entry = ifd.entries().find(|e| e.tag == MP_ENTRY)?;
    let at = usize::try_from(entry.span().ok()?.start).ok()?;
    let len = usize::try_from(entry.byte_len().ok()?).ok()?;
    let mut out = segment.to_vec();
    // Adds `delta` to the u32 at `field`.
    let mut shift = |field: usize, delta: i64| -> Option<()> {
        let bytes = out.get_mut(field..field.checked_add(4)?)?;
        let value = order.u32(<[u8; 4]>::try_from(&*bytes).ok()?);
        let value = u32::try_from(i64::from(value).checked_add(delta)?).ok()?;
        bytes.copy_from_slice(&order.u32_bytes(value));
        Some(())
    };
    for index in 0..len / 16 {
        // Each 16-byte MP Entry: attributes, size, offset, two dependents.
        let size = mp_start
            .checked_add(at)?
            .checked_add(index.checked_mul(16)?)?
            .checked_add(4)?;
        let offset = size.checked_add(4)?;
        let primary = segment
            .get(offset..offset.checked_add(4)?)
            .is_some_and(|bytes| bytes == [0; 4]);
        if primary {
            // A size that would go out of range was wrong to begin with:
            // it stays as it was, and the offsets are still fixed.
            let _ = shift(size, grown);
        } else {
            shift(offset, moved)?;
        }
    }
    Some(out)
}
