//! TIFF and TIFF-based raw files: the file is the TIFF structure the Exif
//! data lives in, so the Exif data is not a block but most of the tags.
//!
//! Reading, writing and stripping go through the model: the IFDs and values
//! are read on demand through a page cache ([`Paged`]), and the image data
//! (strips and tiles) is copied through by range, never held.

use alloc::vec::Vec;

use super::dispatch::Container;
use super::extras::payload::Payload;
use super::{Block, Encoding, Format, Input, Located, Pieces};
use crate::ExifWriter;
use crate::container::InputExt;
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::read::ImageDataScan;
use crate::tag::Tag;
use crate::tiff::{Header, Paged, RawIfd, View};

mod blocks;
mod strip;

/// TIFF, including the raw formats built on it (DNG, NEF, CR2, ORF, RW2…).
pub(crate) struct Tiff<'a, I> {
    input: &'a mut I,
}

impl<'a, I: Input> Container<'a, I> for Tiff<'a, I> {
    fn open(input: &'a mut I) -> Self {
        Self { input }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// The whole file is the TIFF block.
    fn locate(&mut self, _: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
        let len = self.input.len()?.ok_or(Error::Unsupported {
            what: "TIFF stream of unknown length",
        })?;
        Ok(Located::new(Format::Tiff, Some(0..len), Encoding::Raw))
    }

    /// Removing a TIFF file's Exif would remove its structure.
    fn plan(&mut self, _: Option<&[u8]>) -> Result<Pieces> {
        Err(Error::Unsupported {
            what: "removing Exif from a TIFF file (its metadata is the file's structure)",
        })
    }

    /// The file is rewritten through the model, with itself as the source:
    /// unchanged values keep their offsets and the strips and tiles are
    /// copied through. A caller's source replaces it, image data included:
    /// the pieces then copy from that source, not from the file.
    fn write(&mut self, exif: &Exif, options: &ExifWriter<'_>) -> Result<Pieces> {
        let magic = self.magic()?;
        // Checked on what the rewrite copies from: the caller's source, or
        // the file itself.
        if let Some(source) = options.source {
            addressable(u64::try_from(source.len()).unwrap_or(u64::MAX))?;
            let header = Header::parse(source.get(..8).unwrap_or_default())?;
            check_own_file(
                View::new(source, header.byte_order),
                header.ifd0_offset,
                exif,
                &options.limits,
            )?;
            return exif
                .tiff_pieces(options, &source, magic)
                .map(Pieces::reading_source);
        }
        let len = self.input.known_len()?;
        addressable(len)?;
        Paged::with(self.input, len, |paged| {
            let header = Header::parse(&paged.header()?)?;
            let view = View::paged(paged, header.byte_order);
            check_own_file(view, header.ifd0_offset, exif, &options.limits)?;
            exif.tiff_pieces(options, paged, magic)
        })
    }

    fn blocks(&mut self) -> Result<Vec<Block>> {
        let len = self.input.known_len()?;
        self.metadata_blocks(len)
    }

    /// The entries behind the removed blocks (XMP, IPTC, Photoshop, ICC) are
    /// removed from the model, and the file is rewritten as [`Tiff::write`]
    /// does.
    fn remove_blocks(&mut self, listed: &[Block], removed: &[Block]) -> Result<Pieces> {
        let len = self.input.known_len()?;
        addressable(len)?;
        Paged::with(self.input, len, |paged| {
            let header = Header::parse(&paged.header()?)?;
            let reader = View::paged(paged, header.byte_order);
            strip::stripped(reader, header.ifd0_offset, listed, removed)?.tiff_pieces(
                &ExifWriter::new(),
                paged,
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
        Paged::with(self.input, len, |paged| {
            let header = match paged.header() {
                Ok(header) => header,
                Err(Error::InvalidHeader) => return Ok(None),
                Err(err) => return Err(err),
            };
            Ok((|| {
                let header = Header::parse(&header).ok()?;
                let reader = View::paged(paged, header.byte_order);
                let entry = RawIfd::parse(reader, header.ifd0_offset)?
                    .entries()
                    .find(|e| e.tag == tag)?;
                let start = u64::from(entry.data_offset().ok()?);
                let end = start.checked_add(u64::from(entry.byte_len().ok()?))?;
                (end <= len).then_some(Payload::plain(start..end))
            })())
        })
    }
}

/// Photoshop image resources in IFD0, which the tag table does not list.
const PHOTOSHOP: u16 = 0x8649;

/// Whether `tag` is IFD0's pointer to the Exif or the GPS IFD.
const fn is_exif_or_gps_pointer(tag: u16) -> bool {
    tag == Tag::EXIF_IFD_POINTER.id() || tag == Tag::GPS_INFO_IFD_POINTER.id()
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
/// reference in the model).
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
    use crate::tag::Namespace;
    use crate::value::Value;

    // The file's references in the IFD at `offset`, sorted by tag; the first
    // of a repeated tag, as the reader keeps it. `None` if there is no IFD.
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
            if let (Some(ty), Ok(data)) = (entry.ty(), entry.data()) {
                refs.push((entry.tag, Value::decode(ty, &data, view.byte_order())));
            }
        }
        refs.sort_by_key(|(tag, _)| *tag);
        Ok(Some(refs))
    };
    let model_refs = |ifd: &Ifd| -> Vec<(u16, Value)> {
        ifd.entries()
            .iter()
            .filter(|e| e.tag().is_data_reference())
            .map(|e| (e.tag().id(), e.value().clone()))
            .collect()
    };
    let primary = match exif.ifd(IfdKind::Primary) {
        Some(ifd) if ifd.offset() == Some(ifd0) => {
            file_refs(ifd0)?.is_some_and(|theirs| theirs == model_refs(ifd))
        }
        _ => false,
    };
    let mut others = true;
    for ifd in exif.ifds() {
        let mine = model_refs(ifd);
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
