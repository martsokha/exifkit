//! JPEG: Exif lives in an APP1 segment, after an `Exif\0\0` header.

use alloc::vec::Vec;
use core::ops::Range;

use self::walk::{End, Walk};
use super::blocks::{Block, BlockKind};
use super::dispatch::Container;
use super::extras::payload::Payload;
use super::pieces::{Edits, Pieces};
use super::{Encoding, Format, Input, Located};
use crate::container::InputExt;
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::read::ImageDataScan;

mod mpf;
mod walk;
mod write;

pub(super) use self::mpf::patch_mpf;

/// Length of a JFIF APP0 payload without a thumbnail: `JFIF\0`, version,
/// units, X and Y density, thumbnail width and height.
const JFIF_HEADER: u64 = 14;

/// The length field of a JFIF segment without a thumbnail: the header and
/// the 2 bytes of the field itself.
const JFIF_SEGMENT_LEN: u16 = 16;

/// The signature of an APP1 segment holding the standard XMP packet.
const XMP_SIGNATURE: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
/// The signature of an APP1 segment holding part of an Extended XMP packet.
const XMP_EXTENSION: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
/// The signature of an APP2 segment holding part of the ICC profile.
const ICC_SIGNATURE: &[u8] = b"ICC_PROFILE\0";

/// Cuts `thumbnail` out of its JFIF segment, which stays as its bare
/// header: its length field is set to that of the header alone, and the
/// thumbnail width and height before the thumbnail to 0×0.
fn bare_jfif(thumbnail: &Range<u64>, edits: &mut Edits) {
    // The length field is 16 bytes before the thumbnail, and the thumbnail
    // width and height the 2 bytes before it.
    let length_at = thumbnail
        .start
        .saturating_sub(JFIF_HEADER)
        .saturating_sub(2);
    let size_at = thumbnail.start.saturating_sub(2);
    edits.push(
        length_at..length_at.saturating_add(2),
        Pieces::from(JFIF_SEGMENT_LEN.to_be_bytes().to_vec()),
    );
    edits.push(size_at..thumbnail.end, Pieces::from(alloc::vec![0, 0]));
}

/// One APP2 `ICC_PROFILE` segment: its part of the profile.
struct IccChunk {
    /// Its 1-based sequence number.
    seq: u8,
    /// How many segments the profile says it is in.
    count: u8,
    /// The bytes of the profile it holds.
    body: Range<u64>,
    /// Where the segment starts.
    at: u64,
}

/// JPEG: Exif in an APP1 segment.
pub(crate) struct Jpeg<'a, I> {
    input: &'a mut I,
}

impl<'a, I: Input> Container<'a, I> for Jpeg<'a, I> {
    fn open(input: &'a mut I, _: crate::Limits) -> Self {
        Self { input }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// Finds the TIFF block in the first Exif APP1 segment.
    ///
    /// As `scan` says (see [`ImageDataScan`]), the walk goes on past the scan
    /// (see [`Walk`]): an Exif APP1 there is reported as
    /// [`DiagnosticKind::ExifAfterImageData`] and used only if there is no Exif
    /// before the scan. Every Exif APP1 after the first is reported as
    /// [`DiagnosticKind::DuplicateExif`].
    ///
    /// A segment the file ends inside is reported as truncated, once: one
    /// before the scan, or an Exif one after it (past the scan, the walk is
    /// lenient and other segments are not checked).
    fn locate(&mut self, diagnostics: &mut Diagnostics, scan: ImageDataScan) -> Result<Located> {
        let file_len = self.input.len()?;
        let mut found: Option<Range<u64>> = None;
        let mut walk = Walk::new(self.input, scan != ImageDataScan::Never);
        while let Some(segment) = walk.next().transpose()? {
            let cut = file_len.is_some_and(|len| segment.end > len);
            if cut && (!segment.after_scan || segment.exif.is_some()) {
                diagnostics.truncated(segment.start);
            }
            let Some(exif) = segment.exif else {
                continue;
            };
            if exif.non_standard {
                let at = segment.payload();
                diagnostics.push(Diagnostic::new(DiagnosticKind::NonStandardExifHeader).at(at));
            }
            if segment.after_scan {
                let at = segment.start;
                diagnostics.push(Diagnostic::new(DiagnosticKind::ExifAfterImageData).at(at));
            }
            let mut range = exif.tiff..segment.end;
            if let Some(file_len) = file_len
                && cut
            {
                range.end = file_len.max(range.start);
            }
            if found.is_none() {
                // Found before the scan: the image data need not be read.
                if scan == ImageDataScan::WhenMissing && !segment.after_scan {
                    walk.stop_at_scan();
                }
                found = Some(range);
            } else {
                diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(segment.start));
            }
        }
        match walk.end() {
            // Past the end of the file, the last segment ran past it, and
            // was reported.
            Some(End::Eof {
                at,
                after_scan: false,
            }) if file_len.is_none_or(|len| at <= len) => diagnostics.truncated(at),
            Some(
                End::Broken {
                    at,
                    truncated: true,
                    ..
                }
                | End::Scan {
                    at,
                    truncated: true,
                },
            ) => diagnostics.truncated(at),
            _ => {}
        }
        Ok(Located::new(Format::Jpeg, found, Encoding::Raw))
    }

    /// [`Jpeg::rewrite`] of the file's [`Jpeg::layout`].
    fn splice(&mut self, tiff: Option<Vec<u8>>) -> Result<Pieces> {
        let layout = self.layout()?;
        self.rewrite(&layout, tiff)
    }

    /// The file is walked once, to EOI: the same walk gives the old Exif
    /// block (the writer's source) and the plan.
    fn write(&mut self, exif: &crate::Exif, options: &crate::ExifWriter<'_>) -> Result<Pieces> {
        let layout = self.layout()?;
        let located = Located::new(Format::Jpeg, layout.exif(), Encoding::Raw);
        let tiff = options.block_for(exif, self.input, &located)?;
        self.rewrite(&layout, Some(tiff))
    }

    /// The metadata blocks of a JPEG: its application and comment segments
    /// up to EOI, then the bytes after EOI. A thumbnail inside a JFIF
    /// segment is a block of its own, within the segment's range.
    fn blocks(&mut self) -> Result<Vec<Block>> {
        let len = self.input.known_len()?;
        let (segments, end) = self.segments(len, true)?;
        let mut blocks = Vec::new();
        for segment in &segments {
            let Some(kind) = self.segment_kind(segment)? else {
                continue;
            };
            blocks.push(Block {
                kind,
                range: segment.start..segment.end,
            });
            // Anything after the JFIF header is the thumbnail: width × height
            // RGB pixels (and, in a malformed file, whatever follows them).
            let thumbnail = segment.payload().saturating_add(JFIF_HEADER);
            if kind == BlockKind::Jfif && thumbnail < segment.end {
                blocks.push(Block {
                    kind: BlockKind::JfifThumbnail,
                    range: thumbnail..segment.end,
                });
            }
        }
        if let End::Eoi { end } = end
            && end < len
        {
            blocks.push(Block {
                kind: BlockKind::Trailer,
                range: end..len,
            });
        }
        Ok(blocks)
    }

    /// A JFIF thumbnail goes with its JFIF segment: it lies inside it, the
    /// only block that is part of another. The MPF segments go with the
    /// trailer holding the images they index, so none points past the end
    /// of the file.
    fn dependents(&mut self, listed: &[Block], gone: &mut [bool]) -> Result<()> {
        let mut jfif_gone: Option<&Range<u64>> = None;
        let mut trailer_gone = false;
        for (block, gone) in listed.iter().zip(gone.iter_mut()) {
            match block.kind {
                BlockKind::Jfif => jfif_gone = gone.then_some(&block.range),
                BlockKind::JfifThumbnail => {
                    *gone |= jfif_gone.is_some_and(|jfif| block.range.end <= jfif.end);
                }
                BlockKind::Trailer => trailer_gone |= *gone,
                _ => {}
            }
        }
        if trailer_gone {
            for (block, gone) in listed.iter().zip(gone.iter_mut()) {
                *gone |= block.kind == BlockKind::Mpf;
            }
        }
        Ok(())
    }

    /// The blocks are cut out byte for byte, and every kept MPF segment is
    /// patched for what the cut moves, as a write patches them. They are
    /// found among the listed blocks, so only they are read; the file is
    /// not walked again.
    fn remove_blocks(&mut self, listed: &[Block], removed: &[Block]) -> Result<Pieces> {
        let len = self.input.known_len()?;
        let mut edits = Edits::default();
        // A JFIF thumbnail whose segment stays is cut by keeping the
        // segment's bare header; one inside a removed segment is cut with it.
        // The trailer, after EOI, is cut after the MPF segments are patched:
        // they are patched for what changes before EOI.
        let mut cut_to = 0u64;
        let mut trailer = None;
        for block in removed {
            if block.range.end <= cut_to {
                continue;
            }
            cut_to = block.range.end;
            match block.kind {
                BlockKind::Trailer => trailer = Some(block.range.clone()),
                BlockKind::JfifThumbnail => bare_jfif(&block.range, &mut edits),
                _ => edits.remove(block.range.clone()),
            }
        }
        // The kept MPF segments: `removed` is a subsequence of `listed`, both
        // in file order, so one pass finds them.
        let mut gone = removed.iter().peekable();
        let mpfs: Vec<Range<u64>> = listed
            .iter()
            .filter(|block| gone.next_if(|r| r == block).is_none())
            .filter(|block| block.kind == BlockKind::Mpf)
            .map(|block| block.range.clone())
            .collect();
        self.patch_mpfs(mpfs, &mut edits)?;
        if let Some(trailer) = trailer {
            edits.remove(trailer);
        }
        Ok(edits.apply(len))
    }

    /// Where the standard XMP packet is: the first APP1 segment with the XMP
    /// signature. Extended XMP (`http://ns.adobe.com/xmp/extension/`) is not
    /// merged in. As for Exif, a truncated file is read as far as it goes.
    fn xmp(&mut self) -> Result<Option<Payload>> {
        let len = self.input.known_len()?;
        let segments = self.readable_segments(len)?;
        for segment in &segments {
            if self.segment_kind(segment)? == Some(BlockKind::Xmp) {
                let start = segment.payload().saturating_add(XMP_SIGNATURE.len() as u64);
                return Ok(Some(Payload::plain(start..segment.end)));
            }
        }
        Ok(None)
    }

    /// Where the ICC profile is: APP2 `ICC_PROFILE` segments, each with a
    /// 1-based sequence number and the total count, joined in sequence order.
    /// As for Exif, a truncated file is read as far as it goes.
    fn icc(&mut self) -> Result<Option<Payload>> {
        let len = self.input.known_len()?;
        let segments = self.readable_segments(len)?;
        let mut chunks: Vec<IccChunk> = Vec::new();
        for segment in &segments {
            if self.segment_kind(segment)? != Some(BlockKind::Icc) {
                continue;
            }
            let at = segment.payload().saturating_add(ICC_SIGNATURE.len() as u64);
            let header = if at.saturating_add(2) <= segment.end {
                self.input.array::<2>(at)?
            } else {
                None
            };
            let Some([seq, count]) = header else {
                return Err(Error::malformed(
                    segment.start,
                    "truncated ICC_PROFILE segment",
                ));
            };
            chunks.push(IccChunk {
                seq,
                count,
                body: at.saturating_add(2)..segment.end,
                at: segment.start,
            });
        }
        let Some(&IccChunk {
            count, at: first, ..
        }) = chunks.first()
        else {
            return Ok(None);
        };
        chunks.sort_by_key(|chunk| chunk.seq);
        // Every segment must agree on the count, and the sequence must run 1..=count.
        let complete = usize::from(count) == chunks.len()
            && chunks.iter().enumerate().all(|(i, chunk)| {
                usize::from(chunk.seq) == i.saturating_add(1) && chunk.count == count
            });
        if !complete {
            return Err(Error::malformed(
                first,
                "ICC_PROFILE segments are missing or inconsistent",
            ));
        }
        Ok(Some(Payload::Plain(
            chunks.into_iter().map(|chunk| chunk.body).collect(),
        )))
    }
}

#[cfg(test)]
mod tests;
