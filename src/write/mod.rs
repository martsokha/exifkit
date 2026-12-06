//! Writing Exif back into image files, or removing it, and its options.
//!
//! [`Exif::write_into`](crate::Exif::write_into) rewrites a file's Exif data
//! and copies the rest byte for byte,
//! [`Exif::write_stream`](crate::Exif::write_stream) does the same between
//! streams, and [`remove_exif`] deletes it. [`WriteOptions`] controls the
//! layout.

mod file;
mod plan;
#[cfg(test)]
mod tests;
mod value;

use alloc::vec::Vec;

use crate::error::Result;
use crate::model::Exif;
use crate::tiff::ByteOrder;

/// What to do with the MakerNote, whose offsets assume it stays in place.
///
/// A MakerNote is a vendor's own block inside the Exif IFD. Most vendors
/// store offsets in it that count from the start of the TIFF block, so if
/// the writer moves it, those offsets point at the wrong bytes and vendor
/// tools can no longer read it. `OffsetSchema` (0xEA1D) records how far it
/// moved, which some readers apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum MakerNotePolicy {
    /// Keep the MakerNote at its original offset. If that is impossible, move
    /// it and record the move in `OffsetSchema`.
    #[default]
    Anchor,
    /// Keep the MakerNote at its original offset, or fail.
    RequireAnchored,
    /// Pack the MakerNote with everything else and record the move in
    /// `OffsetSchema`. Gives the smallest output.
    Move,
    /// Leave the MakerNote out.
    Drop,
}

/// Options for writing: byte order, MakerNote policy, source and limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WriteOptions<'a> {
    /// Byte order of the output. `None` keeps [`Exif::byte_order`].
    pub byte_order: Option<ByteOrder>,
    /// What to do with the MakerNote.
    pub maker_note: MakerNotePolicy,
    /// The TIFF block the model was read from. With it, image data the model
    /// only references by offset (strips, tiles, an unextracted thumbnail) is
    /// kept at its original offsets and copied over. Without it, such
    /// references cannot be written.
    pub source: Option<&'a [u8]>,
    /// Caps for decoding the file's own Exif block, which
    /// [`Exif::write_into`] and [`Exif::write_stream`] use as the source:
    /// [`Limits::max_metadata`](crate::options::Limits::max_metadata) bounds how much
    /// of it is read and decoded.
    pub limits: crate::options::Limits,
}

impl<'a> WriteOptions<'a> {
    /// The default options: keep the byte order, anchor the MakerNote, no source.
    pub const DEFAULT: Self = Self {
        byte_order: None,
        maker_note: MakerNotePolicy::Anchor,
        source: None,
        limits: crate::options::Limits::DEFAULT,
    };

    /// Sets [`WriteOptions::byte_order`].
    #[must_use]
    pub const fn byte_order(mut self, order: ByteOrder) -> Self {
        self.byte_order = Some(order);
        self
    }

    /// Sets [`WriteOptions::maker_note`].
    #[must_use]
    pub const fn maker_note(mut self, policy: MakerNotePolicy) -> Self {
        self.maker_note = policy;
        self
    }

    /// Sets [`WriteOptions::limits`].
    #[must_use]
    pub const fn limits(mut self, limits: crate::options::Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Sets [`WriteOptions::source`].
    #[must_use]
    pub const fn source(mut self, source: &'a [u8]) -> Self {
        self.source = Some(source);
        self
    }
}

impl Default for WriteOptions<'_> {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Exif {
    /// Writes the metadata as a TIFF block (what goes after `Exif\0\0` in a
    /// JPEG), with the default [`WriteOptions`].
    ///
    /// Reading the result back gives an equal model, except for what cannot
    /// be written: entries of unknown type (their size is unknown) and
    /// duplicate tags (a TIFF IFD holds each tag once).
    ///
    /// # Errors
    ///
    /// - [`Error::Unsupported`](crate::Error::Unsupported) if the model
    ///   references image data by offset and no source is given.
    /// - [`Error::TooLarge`](crate::Error::TooLarge) above 4 GiB.
    /// - With [`MakerNotePolicy::RequireAnchored`], if the MakerNote cannot
    ///   stay where it was.
    pub fn to_tiff(&self) -> Result<Vec<u8>> {
        self.to_tiff_with(&WriteOptions::DEFAULT)
    }

    /// Writes the metadata as a TIFF block.
    ///
    /// # Errors
    ///
    /// As [`Exif::to_tiff`], plus
    /// [`Error::Malformed`](crate::Error::Malformed) if offsets the model
    /// keeps point outside `options.source`.
    pub(crate) fn to_tiff_with(&self, options: &WriteOptions<'_>) -> Result<Vec<u8>> {
        plan::Plan::new(self, options)?.serialize(options.source)
    }

    /// The exact size [`Exif::to_tiff`] would produce, without writing.
    ///
    /// # Errors
    ///
    /// As [`Exif::to_tiff`].
    pub fn encoded_len(&self) -> Result<usize> {
        self.encoded_len_with(&WriteOptions::DEFAULT)
    }

    /// [`Exif::encoded_len`] with `options`.
    pub(crate) fn encoded_len_with(&self, options: &WriteOptions<'_>) -> Result<usize> {
        Ok(plan::Plan::new(self, options)?.len())
    }
}

impl WriteOptions<'_> {
    /// Writes `exif` into `original` with these options: [`Exif::write_into`]
    /// with options.
    ///
    /// If [`source`](Self::source) is unset, the file's own Exif block is
    /// used, so the new block is a minimal diff of the old one.
    ///
    /// # Errors
    ///
    /// As [`Exif::write_into`].
    pub fn write_into(&self, exif: &Exif, original: &[u8]) -> Result<Vec<u8>> {
        exif.write_into_with(original, self)
    }

    /// Writes `exif` into the file read from `src`, writing the new file to
    /// `dst`, with these options: [`Exif::write_stream`] with options.
    ///
    /// # Errors
    ///
    /// As [`Exif::write_stream`].
    #[cfg(feature = "std")]
    pub fn write_stream<R, W>(&self, exif: &Exif, src: R, dst: W) -> Result<()>
    where
        R: std::io::Read + std::io::Seek,
        W: std::io::Write,
    {
        exif.write_stream_with(src, dst, self)
    }

    /// Writes `exif` as a TIFF block with these options: [`Exif::to_tiff`]
    /// with options.
    ///
    /// # Errors
    ///
    /// As [`Exif::to_tiff`], plus
    /// [`Error::Malformed`](crate::Error::Malformed) if offsets the model
    /// keeps point outside [`source`](Self::source).
    pub fn to_tiff(&self, exif: &Exif) -> Result<Vec<u8>> {
        exif.to_tiff_with(self)
    }

    /// The exact size [`WriteOptions::to_tiff`] would produce, without
    /// writing.
    ///
    /// # Errors
    ///
    /// As [`WriteOptions::to_tiff`].
    pub fn encoded_len(&self, exif: &Exif) -> Result<usize> {
        exif.encoded_len_with(self)
    }
}
