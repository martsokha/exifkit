//! Writing Exif into image files, in memory or streamed.

use alloc::vec::Vec;

use super::ExifWriter;
use crate::container::dispatch::dispatch;
use crate::container::{Format, Pieces, Slice};
use crate::error::Result;
use crate::exif::Exif;

impl ExifWriter<'_> {
    /// Writes `exif` into `original` and returns the new file.
    ///
    /// # Errors
    ///
    /// - [`Error::UnknownFormat`](crate::Error::UnknownFormat), or
    ///   [`Error::Unsupported`](crate::Error::Unsupported) for HEIF, formats
    ///   whose feature is disabled, a TIFF file of 4 GiB or more (past
    ///   what a TIFF offset reaches), and a TIFF file `exif` was not read
    ///   from: its image data is copied by the model's offsets, so carry
    ///   metadata onto another TIFF file with [`Exif::merge`].
    /// - [`Error::TooLarge`](crate::Error::TooLarge) if the block does not
    ///   fit, notably over 65,527 bytes in a JPEG APP1 segment.
    /// - [`Error::Malformed`](crate::Error::Malformed) if the file is too
    ///   broken to rewrite safely (for example a truncated segment).
    /// - If the file's own Exif block cannot serve as the source:
    ///   [`Error::LimitExceeded`](crate::Error::LimitExceeded) when it is
    ///   over [`Limits::max_metadata`](field@crate::Limits::max_metadata),
    ///   stored or decoded (outside TIFF), as for
    ///   [`ExifReader::read`](crate::ExifReader::read), or
    ///   [`Error::Unsupported`](crate::Error::Unsupported) when this build
    ///   cannot decode it. Writing without it would silently give a
    ///   different file.
    /// - With `png-legacy`, as
    ///   [`container::blocks`](crate::container::blocks()) for a PNG raw
    ///   profile that cannot be told Exif or not.
    /// - Any error of [`ExifWriter::encode`].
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
        let pieces: Pieces = dispatch!(format, &mut input, c => c.write(exif, self))?;
        #[cfg(feature = "tiff")]
        if pieces.reads_source() {
            return pieces.to_vec(&mut Slice(self.source.unwrap_or_default()));
        }
        pieces.to_vec(&mut input)
    }

    /// Writes `exif` into the file read from `src`, writing the new file to
    /// `dst`.
    ///
    /// The result is the same as [`ExifWriter::write`], but streamed: only
    /// headers, small metadata chunks and the Exif block are read into
    /// memory, and the image data is copied through in 64 KiB blocks.
    ///
    /// Memory use is bounded by the metadata, not the image: the file's own
    /// Exif block (the writer's source) is read only if this build can
    /// decode it, and only if it is within
    /// [`Limits::max_metadata`](field@crate::Limits::max_metadata) (64 MiB
    /// by default; see [`ExifWriter::limits`]), as the reader requires; a
    /// Brotli-compressed JPEG XL block is decompressed as it is read, with
    /// its output capped the same way. A TIFF or TIFF-based raw file is its own Exif block: the
    /// writer reads its IFDs and values on demand and copies the strips and
    /// tiles through from `src`, never holding them. With a caller's
    /// [`ExifWriter::source`], a TIFF file is rewritten against that source
    /// instead, image data included: it is copied from the source, already
    /// in memory, and `src` is read only for its header.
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
    /// use exifkit::{ExifReader, ExifWriter};
    ///
    /// let (exif, _) = ExifReader::new().read_from(File::open("photo.jpg")?)?;
    /// let tmp = "photo.jpg.tmp";
    /// let mut dst = BufWriter::new(File::create(tmp)?);
    /// ExifWriter::new().write_stream(&exif, File::open("photo.jpg")?, &mut dst)?;
    /// dst.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    /// std::fs::rename(tmp, "photo.jpg")?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`ExifWriter::write`], plus [`Error::Io`](crate::Error::Io) from either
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
        let mut input = crate::container::Stream::new(src);
        let format = Format::of(&mut input)?;
        let pieces: Pieces = dispatch!(format, &mut input, c => c.write(exif, self))?;
        let mut sink = |bytes: &[u8]| Ok(dst.write_all(bytes)?);
        #[cfg(feature = "tiff")]
        if pieces.reads_source() {
            return pieces.emit(&mut Slice(self.source.unwrap_or_default()), &mut sink);
        }
        pieces.emit(&mut input, &mut sink)
    }
}
