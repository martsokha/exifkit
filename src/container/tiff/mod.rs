//! TIFF and TIFF-based raw files: the file is the TIFF structure the Exif
//! data lives in, so the Exif data is not a block but most of the tags.
//!
//! Reading, writing and stripping go through the model: the IFDs and values
//! of a stream are read on demand through a page cache ([`View::with`]), and
//! the image data (strips and tiles) is copied through by range, never held.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use super::dispatch::Container;
use super::extras::payload::Payload;
use super::{Block, BlockKind, Encoding, Format, Input, Located, Pieces, Slice};
use crate::ExifWriter;
use crate::container::InputExt;
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::ifd::IfdKind;
use crate::read::ImageDataScan;
use crate::tag::{Namespace, PhotometricInterpretation, Tag};
use crate::tiff::{Header, RawIfd, View};

mod blocks;
mod strip;

/// TIFF, including the raw formats built on it (DNG, NEF, CR2, ORF, RW2…).
pub(crate) struct Tiff<'a, I> {
    input: &'a mut I,
}

impl<'a, I: Input> Container<'a, I> for Tiff<'a, I> {
    fn open(input: &'a mut I, _: crate::Limits) -> Self {
        Self { input }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// The whole file is the TIFF block.
    fn locate(&mut self, _: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
        let len = self.input.known_len()?;
        Ok(Located::new(Format::Tiff, Some(0..len), Encoding::Raw))
    }

    /// Removes the Exif blocks, as [`retain_blocks`] does: the Exif and GPS
    /// IFDs. A TIFF block is not spliced in: Exif is written through the
    /// model ([`Tiff::write`]).
    ///
    /// [`retain_blocks`]: super::retain_blocks
    fn splice(&mut self, tiff: Option<Vec<u8>>) -> Result<Pieces> {
        if tiff.is_some() {
            return Err(Error::Unsupported {
                what: "splicing a TIFF block into a TIFF file",
            });
        }
        let not_exif = &mut |block: &Block| block.kind != BlockKind::Exif;
        super::blocks::strip(self, &crate::Limits::DEFAULT, not_exif).map(|(pieces, _)| pieces)
    }

    /// The file is rewritten through the model, with itself as the source:
    /// unchanged values keep their offsets and the strips and tiles are
    /// copied through. A caller's source replaces it, image data included:
    /// the pieces then copy from that source, not from the file.
    fn write(&mut self, exif: &Exif, options: &ExifWriter<'_>) -> Result<Pieces> {
        let magic = self.magic()?;
        // Checked on what the rewrite copies from: the caller's source, or
        // the file itself.
        let mut source = options.source.map(Slice);
        let input: &mut dyn Input = match &mut source {
            Some(source) => source,
            None => self.input,
        };
        // A model a limit cut short lacks IFDs, entries or values of the
        // file, a later page's or SubIFD's image data among them: rewriting
        // the file from it would lose them.
        if let Some(limit) = exif.layout.as_ref().and_then(|layout| layout.limit) {
            return Err(Error::LimitExceeded(limit));
        }
        let len = input.known_len()?;
        addressable(len)?;
        View::with(input, len, |view, header| {
            check_own_file(view, header.ifd0_offset, exif, &options.limits)?;
            exif.tiff_pieces(options, &view, magic)
        })
    }

    fn writes_from_source(&self) -> bool {
        true
    }

    fn blocks(&mut self) -> Result<Vec<Block>> {
        let len = self.input.known_len()?;
        self.metadata_blocks(len)
    }

    /// The blocks an Exif IFD that goes holds (its XMP, IPTC, Photoshop or
    /// ICC tag), but for those an IFD that stays holds too.
    fn dependents(&mut self, listed: &[Block], gone: &mut [bool]) -> Result<()> {
        let going: BTreeSet<u64> = listed
            .iter()
            .zip(&*gone)
            .filter(|&(block, &gone)| gone && block.kind == BlockKind::Exif)
            .map(|(block, _)| block.range.start)
            .collect();
        if going.is_empty() {
            return Ok(());
        }
        // Each block, and whether only IFDs that go hold it.
        let key = |block: &Block| (block.range.start, block.range.end, block.kind.sort_key());
        let len = self.input.known_len()?;
        let mut held_by_going_only = BTreeMap::new();
        for (block, ifd) in self.blocks_by_ifd(len)? {
            *held_by_going_only.entry(key(&block)).or_insert(true) &=
                going.contains(&u64::from(ifd));
        }
        for (block, gone) in listed.iter().zip(gone) {
            if !*gone && block.kind != BlockKind::Exif {
                *gone = held_by_going_only
                    .get(&key(block))
                    .copied()
                    .unwrap_or(false);
            }
        }
        Ok(())
    }

    /// The entries behind the removed blocks (XMP, IPTC, Photoshop, ICC) and
    /// the removed Exif and GPS IFDs are removed from the model, and the file
    /// is rewritten as [`Tiff::write`] does.
    fn remove_blocks(&mut self, listed: &[Block], removed: &[Block]) -> Result<Pieces> {
        let len = self.input.known_len()?;
        addressable(len)?;
        View::with(self.input, len, |view, header| {
            strip::stripped(view, header, listed, removed)?.tiff_pieces(
                &ExifWriter::new(),
                &view,
                header.magic,
            )
        })
    }

    fn xmp(&mut self) -> Result<Option<Payload>> {
        self.tag(Tag::XML_PACKET.id())
    }

    fn icc(&mut self) -> Result<Option<Payload>> {
        self.tag(Tag::INTER_COLOR_PROFILE.id())
    }
}

/// Refuses to rewrite a TIFF file of 4 GiB or more. A TIFF offset cannot
/// reach past 4 GiB, and the rewrite keeps the bytes it does not account
/// for (vendor data a private tag points at) only within that reach, so
/// such a file would lose them.
///
/// # Errors
///
/// [`Error::Unsupported`] for a file of `len` bytes over that.
fn addressable(len: u64) -> Result<()> {
    if len > u64::from(u32::MAX) {
        return Err(Error::Unsupported {
            what: "rewriting a TIFF file of 4 GiB or more",
        });
    }
    Ok(())
}

impl<I: Input> Tiff<'_, I> {
    /// The file's magic number: 42, or a raw format's.
    fn magic(&mut self) -> Result<u16> {
        let mut header = [0u8; 8];
        Ok(if self.input.read_at(0, &mut header)? {
            Header::parse(&header).map_or(Header::TIFF, |h| h.magic)
        } else {
            Header::TIFF
        })
    }

    /// Where the value of a tag in IFD0 is. `None` if the file has no such
    /// tag, or its header or IFD0 is malformed; an I/O error fails.
    fn tag(&mut self, tag: u16) -> Result<Option<Payload>> {
        let len = self.input.known_len()?;
        let found = View::with(self.input, len, |view, header| {
            Ok((|| {
                let entry = RawIfd::parse(view, header.ifd0_offset)?
                    .entries()
                    .find(|e| e.tag == tag)?;
                let span = entry.span().ok()?;
                (span.end <= len).then_some(Payload::plain(span))
            })())
        });
        match found {
            Err(Error::InvalidHeader) => Ok(None),
            found => found,
        }
    }
}

/// `DNGVersion`, which every DNG file's IFD0 holds.
const DNG_VERSION: Tag = Tag::new(Namespace::Main, 0xC612);

/// Whether the file `view` reads, with `header` and read into `exif`, is a
/// camera maker's own raw format, whose image can need its MakerNote to
/// decode (Nikon's linearization curve, Canon's colour data), as a DNG's or
/// a plain TIFF's never does: one with a raw format's own magic number
/// (ORF, RW2), a CR2 header extension ([`Exif::is_cr2_extension`]), or raw
/// sensor data (a colour filter array or linear raw image), and no
/// `DNGVersion`.
fn is_maker_raw(view: View<'_>, header: Header, exif: &Exif) -> bool {
    if exif
        .ifd(IfdKind::Primary)
        .is_some_and(|ifd| ifd.entry(DNG_VERSION).is_some())
    {
        return false;
    }
    let sensor_data = exif.ifds().iter().any(|ifd| {
        matches!(
            exif.get_in(ifd.kind(), crate::tag::PHOTOMETRIC_INTERPRETATION),
            Ok(Some(
                PhotometricInterpretation::ColorFilterArray | PhotometricInterpretation::LinearRaw
            ))
        )
    });
    let len = u32::try_from(view.len()).unwrap_or(u32::MAX);
    let cr2 = view
        .get(Header::CR2)
        .is_some_and(|extension| exif.is_cr2_extension(&extension, len));
    header.magic != Header::TIFF || cr2 || sensor_data
}

/// Whether `tag` is a pointer to an Exif or a GPS IFD.
const fn is_exif_or_gps_pointer(tag: Tag) -> bool {
    matches!(tag, Tag::EXIF_IFD_POINTER | Tag::GPS_INFO_IFD_POINTER)
}

/// Makes sure `exif` was read from the file it is written into: the rewrite
/// copies the image data by the model's strip and tile offsets, so a model
/// read from another file (or built from scratch) would fill the image with
/// unrelated bytes.
///
/// Checked against the raw IFDs, so the options the model was read with
/// (thumbnail extraction, limits) do not matter: IFD0 must sit at the file's
/// IFD0 offset with the same image data references, and every other IFD of
/// the model that holds references must find each one, equal, in the file's
/// IFD at the same offset (a thumbnail the reader extracted is no longer a
/// reference in the model). A reference whose data runs past the end of the
/// file counts on neither side: the writer drops it, so a model that holds
/// it and one that no longer does ([`Exif::remove_unwritable`]) write alike.
///
/// A reference array is read only within `limits`' metadata budget, as the
/// reader reads it: a model cannot hold a larger one.
///
/// # Errors
///
/// [`Error::Unsupported`] if it was not, or
/// [`Error::LimitExceeded`] for a reference array past the budget.
fn check_own_file(view: View<'_>, ifd0: u32, exif: &Exif, limits: &crate::Limits) -> Result<()> {
    use crate::diagnostic::Limit;
    use crate::ifd::{Ifd, IfdKind};
    use crate::value::Value;

    // An IFD's references the writer writes: those not dangling past the
    // end of the file, by the writer's own test.
    let file_len = u64::try_from(view.len()).unwrap_or(u64::MAX);
    let written = |ifd: &Ifd| -> Vec<(u16, Value)> {
        ifd.entries()
            .iter()
            .filter(|e| e.tag().is_data_reference() && !ifd.dangles(e.tag(), file_len))
            .map(|e| (e.tag().id(), e.value().clone()))
            .collect()
    };
    // The file's references in the IFD at `offset` that the writer writes;
    // the first of a repeated tag, as the reader keeps it. `None` if there
    // is no IFD.
    let file_refs = |offset: u32| -> Result<Option<Vec<(u16, Value)>>> {
        let Some(raw) = RawIfd::parse(view, offset) else {
            return Ok(None);
        };
        let mut refs: Vec<(u16, Value)> = Vec::new();
        for entry in raw.entries() {
            if !Tag::new(Namespace::Main, entry.tag).is_data_reference()
                || refs.iter().any(|(tag, _)| *tag == entry.tag)
            {
                continue;
            }
            if entry
                .byte_len()
                .is_ok_and(|len| usize::try_from(len).unwrap_or(usize::MAX) > limits.max_metadata)
            {
                return Err(Error::LimitExceeded(Limit::Metadata));
            }
            if let (Some(ty), Ok(span)) = (entry.ty(), entry.span())
                && let Some(data) = view.get(span)
            {
                refs.push((entry.tag, Value::decode(ty, data, view.byte_order())));
            }
        }
        refs.sort_by_key(|(tag, _)| *tag);
        // As an IFD, for the writer's test of which dangle; its kind does not
        // matter to it.
        let mut ifd = Ifd::new(IfdKind::Primary);
        ifd.entries = refs
            .into_iter()
            .map(|(tag, value)| crate::ifd::Entry::new(Tag::new(Namespace::Main, tag), value))
            .collect();
        Ok(Some(written(&ifd)))
    };
    let primary = match exif.ifd(IfdKind::Primary) {
        Some(ifd) if ifd.offset() == Some(ifd0) => {
            file_refs(ifd0)?.is_some_and(|theirs| theirs == written(ifd))
        }
        _ => false,
    };
    let mut others = true;
    for ifd in exif.ifds() {
        let mine = written(ifd);
        if mine.is_empty() {
            continue;
        }
        let theirs = match ifd.offset() {
            Some(offset) => file_refs(offset)?,
            None => None,
        };
        if !theirs.is_some_and(|theirs| mine.iter().all(|m| theirs.contains(m))) {
            others = false;
            break;
        }
    }
    if primary && others {
        Ok(())
    } else {
        Err(Error::Unsupported {
            what: "writing into a TIFF file metadata not read from it (read the file and \
                   `Exif::merge` the metadata into its own)",
        })
    }
}

#[cfg(test)]
mod tests;
