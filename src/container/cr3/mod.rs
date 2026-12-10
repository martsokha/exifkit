//! Canon CR3 raw files, read only. CR3 is an ISOBMFF file whose metadata
//! is in a Canon `uuid` box inside `moov`: IFD0 (`CMT1`), the Exif IFD
//! (`CMT2`), the MakerNote (`CMT3`) and the GPS IFD (`CMT4`), each a TIFF
//! block of its own, and a JPEG thumbnail (`THMB`). XMP is in a top-level
//! `uuid` box.

use alloc::vec::Vec;
use core::ops::Range;

use super::bmff::{BmffBox, Boxes};
use super::dispatch::Container;
use super::extras::payload::Payload;
use super::pieces::Pieces;
use super::{Encoding, Format, Input, Located, Slice};
use crate::container::InputExt;
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::exif::{Exif, MakerNoteOrigin};
use crate::ifd::{Entry, IfdKind};
use crate::read::{ExifReader, ImageDataScan};
use crate::tag::Tag;
use crate::tiff::{ByteOrder, Header};
use crate::value::Value;

/// The extended type of the `uuid` box Canon keeps the metadata in.
const CANON: [u8; 16] = [
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
];

/// The extended type of the `uuid` box XMP is in.
const XMP: [u8; 16] = [
    0xbe, 0x7a, 0xcf, 0xcb, 0x97, 0xa9, 0x42, 0xe8, 0x9c, 0x71, 0x99, 0x94, 0x91, 0xe3, 0xaf, 0xac,
];

/// What a part of a CR3 file's Exif data holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    /// A TIFF block whose first IFD is of this kind.
    Ifd(IfdKind),
    /// A TIFF block whose first IFD is the MakerNote: its offsets count
    /// from the block's header.
    MakerNote,
    /// The JPEG thumbnail.
    Thumbnail,
}

/// Canon CR3: Exif in four TIFF blocks.
pub(crate) struct Cr3<'a, I> {
    input: &'a mut I,
}

impl<I: Input> Cr3<'_, I> {
    /// Whether `b` is a `uuid` box of extended type `uuid`.
    fn is_uuid(&mut self, b: &BmffBox, uuid: &[u8; 16]) -> Result<bool> {
        if &b.kind != b"uuid" {
            return Ok(false);
        }
        let at = b.data.start.saturating_sub(16);
        Ok(self.input.array::<16>(at)?.as_ref() == Some(uuid))
    }

    /// The first `uuid` box of extended type `uuid` in `range`, and where
    /// the walk stopped at a broken box before it, if it did.
    fn find_uuid(
        &mut self,
        range: Range<u64>,
        uuid: &[u8; 16],
    ) -> Result<(Option<BmffBox>, Option<u64>)> {
        let mut walk = Boxes::new(range);
        while let Some(b) = walk.next(self.input)? {
            if self.is_uuid(&b, uuid)? {
                return Ok((Some(b), None));
            }
        }
        Ok((None, walk.broken()))
    }
}

impl<'a, I: Input> Container<'a, I> for Cr3<'a, I> {
    fn open(input: &'a mut I) -> Self {
        Self { input }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// Finds the metadata blocks in Canon's `uuid` box: IFD0 (`CMT1`) is
    /// the block read first, and the Exif IFD, MakerNote, GPS IFD and
    /// thumbnail its [`parts`](Located::parts). A box the file ends inside
    /// is reported as truncated, and read as far as it goes.
    fn locate(&mut self, diagnostics: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
        let mut located = Located::new(Format::Cr3, None, Encoding::Raw);
        let len = self.input.len()?.unwrap_or(u64::MAX);
        // Where a walk stopped at a broken box: the file's, `moov`'s or
        // Canon's.
        let mut walk = Boxes::new(0..len);
        let mut cut = None;
        let mut boxes = Vec::new();
        if let Some(moov) = walk.find(self.input, b"moov")? {
            let (canon, broken) = self.find_uuid(moov.data, &CANON)?;
            cut = broken;
            if let Some(canon) = canon {
                let (found, broken) = Boxes::new(canon.data).collect(self.input)?;
                (boxes, cut) = (found, broken);
            }
        }
        if let Some(at) = cut.or(walk.broken()) {
            diagnostics.truncated(at);
        }
        for b in boxes {
            let part = match &b.kind {
                b"CMT1" => {
                    located.exif.get_or_insert(b.data);
                    continue;
                }
                b"CMT2" => Part::Ifd(IfdKind::Exif),
                b"CMT3" => Part::MakerNote,
                b"CMT4" => Part::Ifd(IfdKind::Gps),
                b"THMB" => Part::Thumbnail,
                _ => continue,
            };
            if !located.parts.iter().any(|(p, _)| *p == part) {
                located.parts.push((part, b.data));
            }
        }
        Ok(located)
    }

    /// Writing raw files is not supported.
    fn splice(&mut self, _: Option<Vec<u8>>) -> Result<Pieces> {
        Err(Error::Unsupported {
            what: "writing Canon CR3",
        })
    }

    /// Where the XMP packet is: the XMP `uuid` box.
    fn xmp(&mut self) -> Result<Option<Payload>> {
        let len = self.input.len()?.unwrap_or(u64::MAX);
        let (found, _) = self.find_uuid(0..len, &XMP)?;
        Ok(found.map(|b| Payload::plain(b.data)))
    }

    /// A CR3 file has no ICC profile.
    fn icc(&mut self) -> Result<Option<Payload>> {
        Ok(None)
    }
}

/// Joins to `exif`, read from a CR3 file's IFD0 block, the `parts` of its
/// Exif data kept apart from it, as `reader` reads: the Exif and GPS IFDs,
/// the MakerNote and the thumbnail. An IFD the model already has is
/// reported as [`DiagnosticKind::DuplicateIfd`], and a block that is not
/// one as [`DiagnosticKind::CorruptIfd`]; neither is joined. The model is
/// not one block, so it keeps no layout: it writes like one built in code,
/// but for the MakerNote, whose offsets count from its block's header, as
/// its [`MakerNoteOrigin`] says. One in another byte order than the model
/// cannot be kept: a MakerNote is in the Exif data's.
///
/// # Errors
///
/// [`Error::LimitExceeded`] for a part over
/// [`Limits::max_metadata`](field@crate::Limits::max_metadata).
pub(crate) fn join(
    reader: &ExifReader,
    input: &mut impl Input,
    exif: &mut Exif,
    parts: &[(Part, Range<u64>)],
    diagnostics: &mut Diagnostics,
) -> Result<()> {
    exif.layout = None;
    for (part, range) in parts {
        reader.check_block_len(range.end.saturating_sub(range.start))?;
        let bytes = input.bytes(range.clone())?;
        let corrupt = Diagnostic::new(DiagnosticKind::CorruptIfd).at(range.start);
        match *part {
            Part::Ifd(kind) => {
                let Ok((other, mut more)) = reader.walk_input(&mut Slice(&bytes), kind) else {
                    diagnostics.push(corrupt);
                    continue;
                };
                more.rebase(Some(range.start));
                diagnostics.extend(more);
                for ifd in other.ifds {
                    let kind = ifd.kind();
                    if exif.ifd(kind).is_some() {
                        diagnostics
                            .push(Diagnostic::new(DiagnosticKind::DuplicateIfd).at(range.start));
                    } else {
                        *exif.ifd_mut(kind) = ifd;
                    }
                }
            }
            Part::MakerNote => match maker_note(&bytes) {
                None => diagnostics.push(corrupt),
                Some((order, ..)) if order != exif.byte_order() => {}
                Some((_, note, range)) => {
                    let entry = Entry::new(Tag::MAKER_NOTE, Value::Undefined(note.to_vec()));
                    if exif.ifd_mut(IfdKind::Exif).insert(entry).is_ok() {
                        exif.maker_note_origin = Some(MakerNoteOrigin {
                            ifd: IfdKind::Exif,
                            range,
                            offset_schema: None,
                        });
                    }
                }
            },
            Part::Thumbnail if reader.load_thumbnail => {
                if let Some(jpeg) = thumbnail(&bytes) {
                    exif.set_thumbnail(Some(jpeg.to_vec()));
                }
            }
            Part::Thumbnail => {}
        }
    }
    Ok(())
}

/// The MakerNote a `CMT3` block holds: its byte order, its bytes from its
/// IFD on, and their range in the block, from which its offsets count.
/// `None` for a block that is not a TIFF block.
fn maker_note(block: &[u8]) -> Option<(ByteOrder, &[u8], Range<u32>)> {
    let header = Header::parse(block).ok()?;
    let note = block.get(usize::try_from(header.ifd0_offset).ok()?..)?;
    let end = u32::try_from(block.len()).ok()?;
    Some((header.byte_order, note, header.ifd0_offset..end))
}

/// The JPEG a `THMB` box payload holds: in version 0, after the version
/// and flags, the width and height (16 bits each), the JPEG's length (32
/// bits) and 4 bytes more. `None` for another version, or data that is not
/// a JPEG.
fn thumbnail(thmb: &[u8]) -> Option<&[u8]> {
    if thmb.first() != Some(&0) {
        return None;
    }
    let len = u32::from_be_bytes(thmb.get(8..12)?.try_into().ok()?);
    let jpeg = thmb.get(16..16usize.checked_add(usize::try_from(len).ok()?)?)?;
    jpeg.starts_with(&[0xFF, 0xD8]).then_some(jpeg)
}

#[cfg(test)]
mod tests;
