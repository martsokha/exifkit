//! Rewriting a JPEG's Exif: the APP1 segment holding the new TIFF block,
//! and the plan that puts it in place of the old one.

use alloc::vec::Vec;
use core::ops::Range;

use super::Jpeg;
use super::walk::{APP0, APP1, SOI, Segment};
use crate::container::pieces::Splice;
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

/// What a write does with one segment.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Copied as it is (an MPF segment patched).
    Keep,
    /// Replaced, where it is, by the new Exif segment.
    Replace,
    /// Left out.
    Drop,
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
    pub(super) fn rewrite(&mut self, layout: &Layout, tiff: Option<&[u8]>) -> Result<Pieces> {
        let new_segment = tiff.map(exif_segment).transpose()?;
        let fates = layout.fates(new_segment.is_some());
        let insert_at = match new_segment {
            Some(_) => layout.insert_at(&fates),
            None => None,
        };
        let new_len = new_segment
            .as_ref()
            .map_or(0, |s| u64::try_from(s.len()).unwrap_or(u64::MAX));
        let resized = layout.resized(&fates, insert_at, new_len);
        let patched = self.patch_mpfs(
            layout
                .mpfs
                .iter()
                .filter_map(|&m| layout.segments.get(m))
                .map(|s| s.start..s.end),
            &resized,
        )?;

        // The new segment goes where the replaced one was, or where it is
        // inserted.
        let replaced = fates.iter().position(|&fate| fate == Fate::Replace);
        let mut splice = Splice::new(replaced.or(insert_at), new_segment);
        let mut out = Pieces::default();
        out.bytes(SOI);
        // Where the last segment ended: the bytes up to the next one are
        // scan data, copied as they are.
        let mut copied_to = 2u64;
        // In file order, as the segments are: each is taken by its own.
        let mut patched = patched.into_iter().peekable();
        for (index, (segment, fate)) in layout.segments.iter().zip(&fates).enumerate() {
            out.copy(copied_to..segment.start);
            copied_to = segment.end;
            splice.at(index, &mut out);
            if *fate != Fate::Keep {
                continue;
            }
            match patched.next_if(|(range, _)| range.end == segment.end) {
                Some((range, piece)) => {
                    out.copy(segment.start..range.start);
                    out.extend(piece);
                }
                None => out.copy(segment.start..segment.end),
            }
        }
        splice.rest(&mut out);
        out.copy(copied_to..layout.len);
        Ok(out)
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

    /// What a write does with each segment: with `writing`, the first Exif
    /// segment is replaced where it is if it comes before the scan, and
    /// dropped if not, and the other Exif segments are kept as they are;
    /// without, every Exif segment is dropped.
    fn fates(&self, writing: bool) -> Vec<Fate> {
        let target = self.segments.iter().position(|s| s.exif.is_some());
        self.segments
            .iter()
            .enumerate()
            .map(|(index, segment)| match (segment.exif, writing) {
                (None, _) => Fate::Keep,
                (Some(_), false) => Fate::Drop,
                // The target is rewritten where it is only before the scan.
                (Some(_), true) if Some(index) == target => {
                    if segment.after_scan {
                        Fate::Drop
                    } else {
                        Fate::Replace
                    }
                }
                // Writing keeps the other Exif segments as they are.
                (Some(_), true) => Fate::Keep,
            })
            .collect()
    }

    /// Where a new Exif segment is inserted, if none is replaced: before
    /// the first segment that is not APP0, or after the last.
    fn insert_at(&self, fates: &[Fate]) -> Option<usize> {
        (!fates.contains(&Fate::Replace)).then(|| {
            self.segments
                .iter()
                .position(|s| s.marker != APP0)
                .unwrap_or(self.segments.len())
        })
    }

    /// Where the file changes size, all before EOI, and by how much: each
    /// segment that is replaced (by `new_len` bytes) or dropped, and the
    /// new segment where it is inserted, at `insert_at`.
    fn resized(&self, fates: &[Fate], insert_at: Option<usize>, new_len: u64) -> Vec<(u64, i64)> {
        let segments = &self.segments;
        let size = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let mut resized: Vec<(u64, i64)> = segments
            .iter()
            .zip(fates)
            .map(|(segment, fate)| {
                let original = segment.end.saturating_sub(segment.start);
                let now = match fate {
                    Fate::Keep => original,
                    Fate::Replace => new_len,
                    Fate::Drop => 0,
                };
                (segment.start, size(now).saturating_sub(size(original)))
            })
            .filter(|&(_, change)| change != 0)
            .collect();
        if let Some(at) = insert_at {
            let position = segments
                .get(at)
                .map_or_else(|| segments.last().map_or(2, |s| s.end), |s| s.start);
            resized.push((position, size(new_len)));
        }
        resized
    }
}

/// An APP1 segment holding `tiff`.
fn exif_segment(tiff: &[u8]) -> Result<Vec<u8>> {
    let too_large = Error::TooLarge {
        size: tiff.len(),
        max: MAX_TIFF,
    };
    if tiff.len() > MAX_TIFF {
        return Err(too_large);
    }
    let len = u16::try_from(tiff.len().saturating_add(8)).map_err(|_| too_large)?;
    let mut segment = Vec::with_capacity(tiff.len().saturating_add(10));
    segment.extend_from_slice(&[0xFF, APP1]);
    segment.extend_from_slice(&len.to_be_bytes());
    segment.extend_from_slice(b"Exif\0\0");
    segment.extend_from_slice(tiff);
    Ok(segment)
}
