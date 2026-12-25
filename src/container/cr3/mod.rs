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
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics, Limit};
use crate::error::{Error, Result};
use crate::exif::{Exif, MakerNoteOrigin};
use crate::ifd::{Entry, IfdKind, Owner};
use crate::read::{Budget, ExifReader, ImageDataScan};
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
    /// the walk stopped at a broken box, if it did: before it, or at it,
    /// running past `range` (it is then cut at its end).
    fn find_uuid(
        &mut self,
        range: Range<u64>,
        uuid: &[u8; 16],
    ) -> Result<(Option<BmffBox>, Option<u64>)> {
        let mut walk = Boxes::new(range);
        while let Some(b) = walk.next(self.input)? {
            if self.is_uuid(&b, uuid)? {
                return Ok((Some(b), walk.broken()));
            }
        }
        Ok((None, walk.broken()))
    }
}

impl<'a, I: Input> Container<'a, I> for Cr3<'a, I> {
    fn open(input: &'a mut I, _: crate::Limits) -> Self {
        Self { input }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// Finds the metadata blocks in Canon's `uuid` box: IFD0 (`CMT1`) is the
    /// block read first, and the Exif IFD, MakerNote, GPS IFD and thumbnail its
    /// [`parts`]. A box the file ends inside is reported as truncated, and read
    /// as far as it goes.
    ///
    /// [`parts`]: Located::parts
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
                boxes = found;
                // The first break: Canon's box cut short, or one inside it.
                cut = [cut, broken].into_iter().flatten().min();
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
                b"CMT2" => Part::Ifd(IfdKind::EXIF),
                b"CMT3" => Part::MakerNote,
                b"CMT4" => Part::Ifd(IfdKind::GPS),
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
/// Exif data kept apart from it, as `reader` reads, within the `budget` the
/// IFD0 block's walk left: the IFD blocks first (the Exif and GPS IFDs),
/// then the MakerNote and the thumbnail, whatever their order in the file.
///
/// An IFD the model already has is reported as
/// [`DiagnosticKind::DuplicateIfd`], and a block that is not one as
/// [`DiagnosticKind::CorruptIfd`]; neither is joined. A block's SubIFDs
/// are numbered after those already joined, and its values whose bytes
/// depend on the byte order are converted to the model's. The model is not
/// one block, so it keeps no layout: it writes like one built in code, but
/// for the MakerNote, whose offsets count from its block's header, as its
/// [`MakerNoteOrigin`] says. One in another byte order than the model's
/// cannot be kept: a MakerNote is in the Exif data's. The MakerNote and
/// thumbnail are copied within the budget, or reported as
/// [`Limit::Alloc`] and left out.
///
/// # Errors
///
/// [`Error::LimitExceeded`] for a part over [`Limits::max_metadata`].
///
/// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
pub(crate) fn join(
    reader: &ExifReader,
    input: &mut impl Input,
    exif: &mut Exif,
    parts: &[(Part, Range<u64>)],
    budget: &mut Budget,
    diagnostics: &mut Diagnostics,
) -> Result<()> {
    exif.layout = None;
    // Every IFD block is joined first, then converted: the file's Exif
    // version, which says what form its `UNICODE` text takes, may be in any
    // of them, and a GPS block has none of its own.
    let mut adopted = Vec::new();
    for (part, range) in parts {
        let Part::Ifd(kind) = *part else {
            continue;
        };
        reader.check_block_len(range.end.saturating_sub(range.start))?;
        let bytes = input.bytes(range.clone())?;
        let Ok((other, mut more)) = reader.walk_within(&mut Slice(&bytes), kind, budget) else {
            diagnostics.push(Diagnostic::new(DiagnosticKind::CorruptIfd).at(range.start));
            continue;
        };
        let from = other.byte_order();
        let mut duplicates = 0;
        let kinds = adopt(exif, other, &mut more, || duplicates += 1);
        more.rebase(Some(range.start));
        diagnostics.extend(more);
        for _ in 0..duplicates {
            diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateIfd).at(range.start));
        }
        adopted.extend(kinds.into_iter().map(|kind| (kind, from)));
    }
    let to = exif.byte_order();
    for (kind, from) in adopted {
        let unicode = exif.context_in(kind).unicode;
        let ifd = exif.ifd_mut(kind);
        for entry in ifd.entries.iter_mut().chain(&mut ifd.duplicates) {
            entry.value.reorder(entry.tag, from, to, unicode);
        }
    }
    for (part, range) in parts {
        // The IFD blocks are joined; a thumbnail not wanted is not read.
        match part {
            Part::Ifd(_) => continue,
            Part::Thumbnail if !reader.load_thumbnail => continue,
            Part::MakerNote | Part::Thumbnail => {}
        }
        reader.check_block_len(range.end.saturating_sub(range.start))?;
        let bytes = input.bytes(range.clone())?;
        let at = |kind| Diagnostic::new(kind).at(range.start);
        let over_budget = at(DiagnosticKind::LimitExceeded(Limit::Alloc));
        match *part {
            // Skipped above.
            Part::Ifd(_) => {}
            Part::MakerNote => match maker_note(&bytes) {
                None => diagnostics.push(at(DiagnosticKind::CorruptIfd)),
                Some(cmt3) if cmt3.order != exif.byte_order() => {}
                Some(cmt3) if !budget.take(cmt3.note.len()) => diagnostics.push(over_budget),
                Some(Cmt3 { note, range, .. }) => {
                    let entry = Entry::new(Tag::MAKER_NOTE, Value::Undefined(note.into()));
                    if exif.ifd_mut(IfdKind::EXIF).insert(entry).is_ok() {
                        let origin = MakerNoteOrigin {
                            ifd: IfdKind::EXIF,
                            range,
                            offset_schema: None,
                        };
                        exif.maker_notes.insert(Owner::Primary, origin);
                    }
                }
            },
            Part::Thumbnail => match thumbnail(&bytes) {
                Some(jpeg) if !budget.take(jpeg.len()) => diagnostics.push(over_budget),
                Some(jpeg) => exif.set_thumbnail(Some(jpeg.to_vec())),
                None => {}
            },
        }
    }
    Ok(())
}

/// Moves the IFDs of `other`, read from a block of its own, into `exif`, and
/// returns the kinds moved. One of a kind `exif` already has is left out, with
/// every IFD under it (they are its own, not the one kept's), and `duplicate`
/// called for it. Its SubIFDs are numbered after those `exif` has, and their
/// Exif, GPS and Interoperability IFDs, the parent links, the tracked
/// MakerNotes' IFDs and the IFDs `diagnostics` (the block's) name with them, so
/// two blocks' `SubIFD 0`s stay apart. Values whose bytes depend on the byte
/// order are left in `other`'s, for [`join`] to convert; a MakerNote in another
/// byte order than `exif`'s, whose IFD cannot be, is left out, as a `CMT3` one
/// is. A MakerNote kept keeps its origin, unless `exif` already tracks one in
/// its set.
fn adopt(
    exif: &mut Exif,
    other: Exif,
    diagnostics: &mut Diagnostics,
    mut duplicate: impl FnMut(),
) -> Vec<IfdKind> {
    let first_free = exif
        .ifds
        .iter()
        .filter_map(|ifd| match ifd.kind() {
            IfdKind::SubIfd(n) => Some(n.saturating_add(1)),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    // A SubIFD's set follows it.
    let renumber = |kind: IfdKind| kind.map_sub_ifd(|n| n.saturating_add(first_free));
    diagnostics.remap(renumber);
    let same_order = other.byte_order() == exif.byte_order();
    let origins: Vec<MakerNoteOrigin> = other
        .maker_notes
        .into_values()
        .filter(|_| same_order)
        .map(|origin| MakerNoteOrigin {
            ifd: renumber(origin.ifd),
            ..origin
        })
        .collect();
    // Each IFD's parent, to find what is under one left out.
    let parents: Vec<(IfdKind, Option<IfdKind>)> = other
        .ifds
        .iter()
        .map(|ifd| (renumber(ifd.kind), ifd.parent.map(renumber)))
        .collect();
    let parent_of = |kind: IfdKind| {
        parents
            .iter()
            .find(|(k, _)| *k == kind)
            .and_then(|(_, p)| *p)
    };
    let mut left_out: Vec<IfdKind> = Vec::new();
    for ifd in &other.ifds {
        let kind = renumber(ifd.kind);
        if exif.ifd(kind).is_some() {
            duplicate();
            left_out.push(kind);
        }
    }
    // Under one left out: an ancestor is (a chain no longer than the IFDs,
    // so a loop ends).
    let under_left_out = |kind: IfdKind| {
        let mut at = parent_of(kind);
        for _ in 0..parents.len() {
            match at {
                Some(parent) if left_out.contains(&parent) => return true,
                Some(parent) => at = parent_of(parent),
                None => return false,
            }
        }
        false
    };
    let mut adopted = Vec::new();
    for mut ifd in other.ifds {
        ifd.kind = renumber(ifd.kind);
        ifd.parent = ifd.parent.map(renumber);
        if left_out.contains(&ifd.kind) || under_left_out(ifd.kind) {
            continue;
        }
        if !same_order {
            ifd.entries.retain(|e| e.tag != Tag::MAKER_NOTE);
            ifd.duplicates.retain(|e| e.tag != Tag::MAKER_NOTE);
        }
        adopted.push(ifd.kind);
        let kind = ifd.kind;
        *exif.ifd_mut(kind) = ifd;
    }
    for origin in origins.into_iter().filter(|o| adopted.contains(&o.ifd)) {
        exif.maker_notes.entry(origin.ifd.owner()).or_insert(origin);
    }
    adopted
}

/// The MakerNote a `CMT3` block holds.
struct Cmt3<'a> {
    /// The block's byte order, which the MakerNote's is.
    order: ByteOrder,
    /// Its bytes, from its IFD on.
    note: &'a [u8],
    /// Their range in the block, from whose header its offsets count.
    range: Range<u32>,
}

/// The MakerNote a `CMT3` block holds; `None` for a block that is not a
/// TIFF block.
fn maker_note(block: &[u8]) -> Option<Cmt3<'_>> {
    let header = Header::parse(block).ok()?;
    let note = block.get(usize::try_from(header.ifd0_offset).ok()?..)?;
    let end = u32::try_from(block.len()).ok()?;
    Some(Cmt3 {
        order: header.byte_order,
        note,
        range: header.ifd0_offset..end,
    })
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
