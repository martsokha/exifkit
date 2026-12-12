//! Writing the model: as an Exif block, and into image files.
//!
//! [`ExifWriter`] encodes the model as an Exif block, choosing its layout,
//! and puts that block into an image file, copying the rest byte for byte,
//! in memory or between streams.

mod file;
#[cfg(feature = "container")]
mod own_block;
mod plan;
mod source;
#[cfg(test)]
mod tests;
mod value;

use alloc::vec::Vec;

use crate::error::Result;
use crate::exif::Exif;
use crate::tiff::ByteOrder;

/// What to do with the MakerNote, whose offsets assume it stays in place.
///
/// A MakerNote is a vendor's own block inside the Exif IFD. Most vendors
/// store offsets in it that count from the start of the TIFF block, so if
/// the writer moves it, those offsets point at the wrong bytes and vendor
/// tools can no longer read it. `OffsetSchema` (0xEA1D) records how far it
/// moved, which some readers apply.
///
/// The policy applies to each image's MakerNote: IFD0's, and a page's or a
/// SubIFD's in its own Exif IFD, whose move is recorded there. Of two whose
/// bytes overlap, IFD0's keeps its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum MakerNotePolicy {
    /// Keep the MakerNote at its original offset.
    ///
    /// If that is impossible, move it and record the move in `OffsetSchema`.
    #[default]
    Anchor,
    /// Keep the MakerNote at its original offset, or fail.
    RequireAnchored,
    /// Pack the MakerNote with everything else, for the smallest output.
    ///
    /// The move is recorded in `OffsetSchema`. Writing with the file it was
    /// read from as the source keeps that file's other bytes in place, so
    /// an unchanged MakerNote stays where it is, which gives the smallest
    /// block there, and its `OffsetSchema` records that it did not move.
    Move,
    /// Leave the MakerNote out of the output, with the vendor data it holds.
    Drop,
}

/// Writes Exif data into image files, or encodes it as a bare Exif block.
///
/// It writes into JPEG, TIFF, PNG, WebP, HEIF and JPEG XL files. Writing into a
/// file changes only its Exif data and the bookkeeping that keeps the file
/// consistent; the image data and every other segment, chunk or box are
/// copied byte for byte. The bookkeeping:
///
/// - JPEG: every other Exif segment (a copy a reader does not take) is
///   removed, and every MPF segment gets the new offsets of the images it
///   indexes and the primary image's new size.
/// - PNG: extra `eXIf` chunks and legacy raw-profile Exif text chunks are
///   dropped, so the new `eXIf` chunk is the only Exif.
/// - WebP: the `VP8X` chunk gets its Exif flag (a simple file gains one,
///   built from its bitstream header), and the RIFF size changes.
/// - HEIF: the new payload takes the Exif item's place, and every offset
///   past it moves with the data (the other items' `iloc` entries, a
///   track's chunk offsets) and every box around it gets its new size. A
///   file without an Exif item gets one, linked to the primary image, its
///   data in a new `mdat` box at the end. Other Exif items are removed. A
///   fragmented file (`moof`), whose offsets are outside `moov`, is
///   refused.
/// - JPEG XL: a bare codestream is wrapped in a container to carry the
///   `Exif` box, and with JPEG reconstruction data the `Exif` box keeps its
///   size, so the original JPEG can still be rebuilt.
///
/// The new block is a minimal diff of the file's own: unchanged values, the
/// MakerNote and data the model does not understand keep their offsets.
/// Removed values, and the data of removed references, are zeroed; see
/// [`ExifWriter::preserve_unreferenced`] to zero everything else the model
/// does not reference too.
/// Configure it once and write any number of files with it.
///
/// ```no_run
/// # fn main() -> exifkit::Result<()> {
/// use exifkit::{ExifReader, ExifWriter, tag};
///
/// let data = std::fs::read("photo.jpg")?;
/// let (mut exif, _) = ExifReader::new().read(&data)?;
/// exif.set(tag::ARTIST, "Jane Doe")?;
/// // A new file: overwriting the original in place could leave it broken
/// // if the write fails (see `write_stream` for a safe replace).
/// std::fs::write("photo-edited.jpg", ExifWriter::new().write(&exif, &data)?)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExifWriter<'a> {
    byte_order: Option<ByteOrder>,
    maker_note: MakerNotePolicy,
    pub(crate) source: Option<&'a [u8]>,
    pub(crate) limits: crate::Limits,
    pub(crate) preserve_unreferenced: bool,
}

impl<'a> ExifWriter<'a> {
    /// A writer that keeps the model's byte order and anchors the MakerNote.
    ///
    /// It preserves unreferenced bytes and has no source.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            byte_order: None,
            maker_note: MakerNotePolicy::Anchor,
            source: None,
            limits: crate::Limits::DEFAULT,
            preserve_unreferenced: true,
        }
    }

    /// The byte order of the output. Default: the model's
    /// ([`Exif::byte_order`]).
    #[must_use]
    pub const fn byte_order(mut self, order: ByteOrder) -> Self {
        self.byte_order = Some(order);
        self
    }

    /// What to do with the MakerNote. Default: [`MakerNotePolicy::Anchor`].
    #[must_use]
    pub const fn maker_note(mut self, policy: MakerNotePolicy) -> Self {
        self.maker_note = policy;
        self
    }

    /// Caps for reading the file's own Exif block when writing into a file.
    ///
    /// [`ExifWriter::write`] uses that block as the source:
    /// [`Limits::max_metadata`] bounds it, stored and decoded, as for
    /// [`ExifReader`]. Default: [`Limits::DEFAULT`].
    ///
    /// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
    /// [`ExifReader`]: crate::ExifReader
    /// [`Limits::DEFAULT`]: crate::Limits::DEFAULT
    #[must_use]
    pub const fn limits(mut self, limits: crate::Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Whether to keep bytes of the old Exif block the model does not
    /// reference.
    ///
    /// Those are data an earlier tool unlinked but left behind, stale padding,
    /// and vendor data only the MakerNote's own offsets reach. Default: `true`,
    /// so a rewrite is a minimal diff of the old block.
    ///
    /// Either way, the data of a reference removed from the model (an
    /// unextracted thumbnail, strips) is zeroed, and so are removed values.
    /// With `false`, only what the model holds is kept: its values, the
    /// MakerNote among them, and the image data it points at. Every other
    /// byte of the old block is zeroed, which is what a redaction wants.
    /// The price is vendor data outside the MakerNote that only the
    /// MakerNote's own offsets point at: vendor tools may no longer read
    /// the MakerNote, and some raw formats may no longer decode. Drop the
    /// MakerNote ([`MakerNotePolicy::Drop`]) when redacting.
    ///
    /// A model whose read ran out of its allocation budget ([`Limit::Alloc`])
    /// may not know what it referenced when read, so what was removed since: it
    /// is written as with `false`, so that removed data cannot stay.
    ///
    /// ```
    /// use exifkit::{ExifWriter, MakerNotePolicy};
    ///
    /// let redact = ExifWriter::new()
    ///     .preserve_unreferenced(false)
    ///     .maker_note(MakerNotePolicy::Drop);
    /// ```
    ///
    /// [`Limit::Alloc`]: crate::diagnostic::Limit::Alloc
    #[must_use]
    pub const fn preserve_unreferenced(mut self, preserve: bool) -> Self {
        self.preserve_unreferenced = preserve;
        self
    }

    /// The block the model was read from, for [`ExifWriter::encode`].
    ///
    /// With it, image data the model only references by offset (strips, tiles,
    /// an unextracted thumbnail) is kept at its original offsets and copied
    /// over; without it, such references cannot be written. A reference whose
    /// data runs past the end of the source is dropped; one without a length is
    /// kept as stored. Writing into a file uses the file's own block unless
    /// this is set. Default: none.
    #[must_use]
    pub const fn source(mut self, source: &'a [u8]) -> Self {
        self.source = Some(source);
        self
    }

    /// Encodes `exif` as a bare Exif block: its TIFF structure alone.
    ///
    /// The block comes without the `Exif\0\0` a JPEG puts before it.
    ///
    /// Reading the result back gives an equal model, less the entries the
    /// writer cannot write, which [`Exif::remove_unwritable`] removes:
    /// duplicates, entries of unknown type, and data references past the end
    /// of the source.
    ///
    /// [`Exif::remove_unwritable`]: crate::Exif::remove_unwritable
    ///
    /// # Errors
    ///
    /// - [`Error::Unsupported`] if the model references image data by offset
    ///   and no source is given.
    /// - [`Error::Malformed`] if offsets the model keeps point outside the
    ///   source.
    /// - [`Error::TooLarge`] above 4 GiB.
    /// - With [`MakerNotePolicy::RequireAnchored`], if a MakerNote cannot
    ///   stay where it was.
    ///
    /// [`Error::Unsupported`]: crate::Error::Unsupported
    /// [`Error::Malformed`]: crate::Error::Malformed
    /// [`Error::TooLarge`]: crate::Error::TooLarge
    pub fn encode(&self, exif: &Exif) -> Result<Vec<u8>> {
        plan::Plan::new(exif, self)?.serialize(self.source)
    }

    /// The exact size [`ExifWriter::encode`] would produce, without encoding.
    ///
    /// # Errors
    ///
    /// As [`ExifWriter::encode`].
    pub fn encoded_len(&self, exif: &Exif) -> Result<usize> {
        Ok(plan::Plan::new(exif, self)?.len())
    }
}

impl Default for ExifWriter<'_> {
    fn default() -> Self {
        Self::new()
    }
}
