//! Writing Exif into image files, in memory or streamed.

use alloc::vec::Vec;

use super::ExifWriter;
use crate::container::dispatch::{Op, rewrite};
use crate::error::Result;
use crate::exif::Exif;

impl ExifWriter<'_> {
    /// Writes `exif` into `original` and returns the new file.
    ///
    /// # Errors
    ///
    /// - [`Error::UnknownFormat`], or [`Error::Unsupported`] for Canon CR3,
    ///   formats whose feature is disabled, a TIFF file of 4 GiB or more (past
    ///   what a TIFF offset reaches), and a TIFF file `exif` was not read from:
    ///   its image data is copied by the model's offsets, so carry metadata
    ///   onto another TIFF file with [`Exif::merge`]. A HEIF layout the writer
    ///   cannot change safely is unsupported too, with the feature enabled: a
    ///   minimized file (`mini`) or a fragmented one (`moof`); an Exif item
    ///   built from other items, kept in another file, running to the end of
    ///   its data, or with data outside `mdat` and `idat`, or shared with
    ///   another item or a track; a track whose sample sizes are not known
    ///   while Exif data is freed; a file whose last box runs to the end of it
    ///   when a new `mdat` must follow; and one with no item id left.
    /// - [`Error::TooLarge`] if the block does not fit, notably over 65,527
    ///   bytes in a JPEG APP1 segment.
    /// - [`Error::Malformed`] if the file is too broken to rewrite safely (for
    ///   example a truncated segment).
    /// - If the file's own Exif block cannot serve as the source:
    ///   [`Error::LimitExceeded`] when it is over [`Limits::max_metadata`],
    ///   stored or decoded (outside TIFF), as for [`ExifReader::read`], or
    ///   [`Error::Unsupported`] when this build cannot decode it. Writing
    ///   without it would silently give a different file.
    /// - [`Error::LimitExceeded`] for a TIFF file whose read stopped at a
    ///   limit: the model lacks what lay past it (a later page, a SubIFD's
    ///   image), which the rewrite would lose. Read it with higher
    ///   [`Limits`].
    /// - With `png-legacy`, as [`container::blocks`] for a PNG raw profile that
    ///   cannot be told Exif or not.
    /// - Any error of [`ExifWriter::encode`].
    ///
    /// [`Error::UnknownFormat`]: crate::Error::UnknownFormat
    /// [`Error::Unsupported`]: crate::Error::Unsupported
    /// [`Error::TooLarge`]: crate::Error::TooLarge
    /// [`Error::Malformed`]: crate::Error::Malformed
    /// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
    /// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
    /// [`Limits`]: crate::Limits
    /// [`ExifReader::read`]: crate::ExifReader::read
    /// [`container::blocks`]: crate::container::blocks()
    pub fn write(&self, exif: &Exif, original: &[u8]) -> Result<Vec<u8>> {
        rewrite(original, Op::Write(exif, self)).map(|(out, _)| out)
    }

    /// Writes `exif` into the file read from `src`, writing the new file to
    /// `dst`.
    ///
    /// The result is the same as [`ExifWriter::write`], but streamed: only
    /// headers, small metadata chunks and the Exif block are read into
    /// memory, and the image data is copied through in 64 KiB blocks.
    ///
    /// Memory use is bounded by the metadata, not the image: the file's own
    /// Exif block (the writer's source) is read only if this build can decode
    /// it, and only if it is within [`Limits::max_metadata`] (64 MiB by
    /// default; see [`ExifWriter::limits`]), as the reader requires; a
    /// Brotli-compressed JPEG XL block is decompressed as it is read, with its
    /// output capped the same way. A TIFF or TIFF-based raw file is its own
    /// Exif block: the writer reads its IFDs and values on demand and copies
    /// the strips and tiles through from `src`, never holding them. With a
    /// caller's [`ExifWriter::source`], a TIFF file is rewritten against that
    /// source instead, image data included: it is copied from the source,
    /// already in memory, and `src` is read only for its header.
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
    /// As [`ExifWriter::write`], plus [`Error::Io`] from either stream. On an
    /// error, `dst` may hold a partial file.
    ///
    /// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
    /// [`Error::Io`]: crate::Error::Io
    #[cfg(feature = "std")]
    pub fn write_stream<R, W>(&self, exif: &Exif, src: R, dst: W) -> Result<()>
    where
        R: std::io::Read + std::io::Seek,
        W: std::io::Write,
    {
        crate::container::dispatch::rewrite_stream(src, dst, Op::Write(exif, self)).map(drop)
    }
}
