//! Writing Exif into image files, in memory or streamed.

use alloc::vec::Vec;

use super::Encoder;
use crate::container::dispatch::dispatch;
use crate::container::{Format, Pieces, Slice};
use crate::error::Result;
use crate::model::Exif;

/// Writes Exif data into JPEG, TIFF, PNG, WebP and JPEG XL files.
///
/// Only the Exif data changes: the image data and every other segment,
/// chunk or box are copied byte for byte. The file's own Exif block is
/// the [`Encoder`]'s source unless it has one, so the new block is a
/// minimal diff of the old one.
///
/// ```no_run
/// # fn main() -> exifkit::Result<()> {
/// use exifkit::container::{Reader, Writer};
/// use exifkit::tag::Tag;
///
/// let data = std::fs::read("photo.jpg")?;
/// let (mut exif, _) = Reader::new().read(&data)?;
/// exif.set(Tag::ARTIST, "Jane Doe")?;
/// std::fs::write("photo.jpg", Writer::new().write(&exif, &data)?)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Writer<'a> {
    encoder: Encoder<'a>,
}

impl<'a> Writer<'a> {
    /// A writer with the default [`Encoder`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            encoder: Encoder::new(),
        }
    }

    /// The encoder for the new Exif block. If it has no
    /// [`source`](Encoder::source), the file's own Exif block is used.
    #[must_use]
    pub const fn encoder(mut self, encoder: Encoder<'a>) -> Self {
        self.encoder = encoder;
        self
    }

    /// Writes `exif` into `original` and returns the new file.
    ///
    /// # Errors
    ///
    /// - [`Error::UnknownFormat`](crate::Error::UnknownFormat), or
    ///   [`Error::Unsupported`](crate::Error::Unsupported) for HEIF and formats
    ///   whose feature is disabled.
    /// - [`Error::TooLarge`](crate::Error::TooLarge) if the block does not
    ///   fit, notably over 65,527 bytes in a JPEG APP1 segment.
    /// - [`Error::Malformed`](crate::Error::Malformed) if the file is too
    ///   broken to rewrite safely (for example a truncated segment).
    /// - If the file's own Exif block cannot serve as the source:
    ///   [`Error::LimitExceeded`](crate::Error::LimitExceeded) when it is
    ///   over [`Limits::max_metadata`](crate::codec::Limits::max_metadata)
    ///   (outside TIFF), or [`Error::Unsupported`](crate::Error::Unsupported)
    ///   when this build cannot decode it. Writing without it would silently
    ///   give a different file.
    /// - Any error of [`Encoder::encode`].
    #[cfg_attr(
        not(feature = "container"),
        allow(
            unused_variables,
            reason = "without a container every format is unsupported"
        )
    )]
    pub fn write(&self, exif: &Exif, original: &[u8]) -> Result<Vec<u8>> {
        let mut input = Slice(original);
        let format = Format::of(&mut input)?;
        let pieces: Pieces = dispatch!(format, C => C::write(exif, &mut input, &self.encoder))?;
        pieces.to_vec(&mut input)
    }

    /// Writes `exif` into the file read from `src`, writing the new file to
    /// `dst`.
    ///
    /// The result is the same as [`Writer::write`], but streamed: only
    /// headers, small metadata chunks and the Exif block are read into
    /// memory, and the image data is copied through in 64 KiB blocks.
    ///
    /// Memory use is bounded by the metadata, not the image: the file's own
    /// Exif block (the encoder's source) is read only if this build can
    /// decode it, and at most
    /// [`Limits::max_metadata`](crate::codec::Limits::max_metadata) of it
    /// (64 MiB by default; see [`Encoder::limits`]); a Brotli-compressed JPEG
    /// XL block is decompressed as it is read, with its output capped the
    /// same way. A TIFF or TIFF-based raw file is its own Exif block: the
    /// writer reads its IFDs and values on demand and copies the strips and
    /// tiles through from `src`, never holding them.
    ///
    /// `dst` must not be the file `src` reads from. Write to a temporary
    /// file and rename it over the original, so a failure leaves the
    /// original intact:
    ///
    /// ```no_run
    /// # fn main() -> exifkit::Result<()> {
    /// use std::fs::File;
    /// use std::io::BufWriter;
    ///
    /// use exifkit::container::{Reader, Writer};
    ///
    /// let (exif, _) = Reader::new().read_from(File::open("photo.jpg")?)?;
    /// let tmp = "photo.jpg.tmp";
    /// let mut dst = BufWriter::new(File::create(tmp)?);
    /// Writer::new().write_stream(&exif, File::open("photo.jpg")?, &mut dst)?;
    /// dst.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    /// std::fs::rename(tmp, "photo.jpg")?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Writer::write`], plus [`Error::Io`](crate::Error::Io) from either
    /// stream. On an error, `dst` may hold a partial file.
    #[cfg(feature = "std")]
    #[cfg_attr(
        not(feature = "container"),
        allow(
            unused_variables,
            reason = "without a container every format is unsupported"
        )
    )]
    pub fn write_stream<R, W>(&self, exif: &Exif, src: R, mut dst: W) -> Result<()>
    where
        R: std::io::Read + std::io::Seek,
        W: std::io::Write,
    {
        let mut input = crate::container::Stream(src);
        let format = Format::of(&mut input)?;
        let pieces: Pieces = dispatch!(format, C => C::write(exif, &mut input, &self.encoder))?;
        pieces.emit(&mut input, &mut |bytes| Ok(dst.write_all(bytes)?))
    }
}
