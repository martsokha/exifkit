//! Rewriting a JPEG's Exif: the APP1 segment holding the new TIFF block,
//! and the plan that puts it in place of the old one.

use alloc::vec::Vec;
use core::ops::Range;

use super::Jpeg;
use super::walk::{APP0, APP1, Segment};
use crate::container::pieces::Edits;
use crate::container::{Input, InputExt, Pieces};
use crate::error::{Error, Result};

/// Largest TIFF block an APP1 segment can hold: the u16 length counts
/// itself (2) and the `Exif\0\0` header (6).
pub(super) const MAX_TIFF: usize = u16::MAX as usize - 2 - 6;

/// A JPEG walked once for rewriting, to EOI ([`Jpeg::layout`]): its
/// segments and its MPF segment. Both the writer's source block
/// ([`Layout::exif`]) and the plan ([`Jpeg::rewrite`]) come from it, so the
/// file is walked only once.
pub(super) struct Layout {
    /// Every segment, in file order.
    segments: Vec<Segment>,
    /// Indices of the MPF segments: in a valid file one, before the scan.
    mpfs: Vec<usize>,
    /// The file's length.
    len: u64,
}

impl<I: Input> Jpeg<'_, I> {
    /// Walks the file to EOI.
    pub(super) fn layout(&mut self) -> Result<Layout> {
        let len = self.input.known_len()?;
        let (segments, _) = self.segments(len, true)?;
        let mut mpfs = Vec::new();
        for (index, segment) in segments.iter().enumerate() {
            if self.is_mpf(segment)? {
                mpfs.push(index);
            }
        }
        Ok(Layout {
            segments,
            mpfs,
            len,
        })
    }

    /// Plans replacing the Exif APP1 segment of the file `layout` describes
    /// with one holding `tiff`, inserting it after any JFIF/JFXX APP0
    /// segments if there is none, or removing every Exif APP1 segment when
    /// `tiff` is `None`, including those after the scan. An Exif block found
    /// only after the scan is replaced by one in the usual place, before it.
    /// Everything else is copied verbatim; MPF offsets are adjusted when the
    /// change sits behind them. Only the MPF segment is read, besides the
    /// bytes copied.
    pub(super) fn rewrite(&mut self, layout: &Layout, tiff: Option<Vec<u8>>) -> Result<Pieces> {
        let segments = &layout.segments;
        let mut edits = Edits::default();
        let target = segments.iter().position(|s| s.exif.is_some());
        // Writing replaces only the first Exif segment, and keeps the others
        // as they are.
        for (index, segment) in segments.iter().enumerate() {
            if segment.exif.is_some() && (tiff.is_none() || Some(index) == target) {
                edits.remove(segment.start..segment.end);
            }
        }
        if let Some(tiff) = tiff {
            // Where the old segment was, if before the scan; else before the
            // first segment that is not APP0, or after the last.
            let at = match target.and_then(|t| segments.get(t)) {
                Some(old) if !old.after_scan => old.start,
                _ => segments
                    .iter()
                    .find(|s| s.marker != APP0)
                    .map_or_else(|| segments.last().map_or(2, |s| s.end), |s| s.start),
            };
            edits.push(at..at, exif_segment(tiff)?);
        }
        let mpfs = layout.mpfs.iter().filter_map(|&m| segments.get(m));
        self.patch_mpfs(mpfs.map(|s| s.start..s.end), &mut edits)?;
        Ok(edits.apply(layout.len))
    }
}

impl Layout {
    /// The TIFF block of the first Exif APP1 segment, the one a write
    /// replaces: what
    /// [`Jpeg::locate`](crate::container::dispatch::Container::locate) finds.
    pub(super) fn exif(&self) -> Option<Range<u64>> {
        self.segments
            .iter()
            .find_map(|segment| Some(segment.exif?.tiff..segment.end))
    }
}

/// An APP1 segment holding `tiff`.
fn exif_segment(tiff: Vec<u8>) -> Result<Pieces> {
    if tiff.len() > MAX_TIFF {
        return Err(Error::too_large(tiff.len(), MAX_TIFF));
    }
    // Fits: `MAX_TIFF` leaves room for the 8 bytes.
    let len = u16::try_from(tiff.len().saturating_add(8)).unwrap_or(u16::MAX);
    let mut header = alloc::vec![0xFF, APP1];
    header.extend_from_slice(&len.to_be_bytes());
    header.extend_from_slice(b"Exif\0\0");
    let mut segment = Pieces::from(header);
    segment.bytes(tiff);
    Ok(segment)
}
