//! Removing the Exif data from a file, and the test helper that writes a raw
//! TIFF block into one: each format's plan, run over a slice or a stream.

#[cfg(feature = "std")]
use super::dispatch::rewrite_stream;
use super::dispatch::{Op, rewrite};
use crate::error::Result;

/// Removes the Exif data from a JPEG, PNG, WebP, HEIF, JPEG XL or TIFF file.
///
/// What goes: the Exif APP1 segments, the `eXIf` chunk (and legacy raw-profile
/// text chunks), the `EXIF` chunk, the Exif items and their data, the `Exif`
/// and Exif `brob` boxes, or a TIFF file's Exif and GPS IFDs. Everything else
/// is copied byte for byte, but for the bookkeeping that keeps the file
/// consistent: every MPF segment of a JPEG gets the new offsets of the images
/// it indexes, a WebP file's `VP8X` Exif flag and RIFF size are updated, and a
/// HEIF file's offsets past the removed data move with it (see
/// [`ExifWriter`]). A file without Exif is returned unchanged.
///
/// A TIFF file is stripped as [`retain_blocks`] strips its Exif blocks: its
/// Exif IFD goes with its Interop IFD and MakerNote, and the file is
/// rewritten from its model. IFD0 is the image's structure and stays, with
/// its own tags (such as `Make`, `Artist` or `Copyright`); to remove those,
/// edit the model with [`Exif::strip`] and write it back. A camera maker's
/// raw file (NEF, CR2, ARW, ORF, RW2…) is refused: decoding its image can
/// need its MakerNote.
///
/// With `png-legacy`, a PNG `Raw profile type APP1` chunk goes only if it is
/// told Exif, within one budget of text read for all such chunks; a file whose
/// profiles spend it before they are told apart fails with
/// [`Error::LimitExceeded`] rather than keep one that may be Exif.
///
/// # Errors
///
/// [`Error::UnknownFormat`], [`Error::Unsupported`] for a camera maker's raw
/// file with an Exif IFD, a TIFF file the rewrite cannot keep whole (as [`retain_blocks`]
/// lists), Canon CR3, and a HEIF layout the writer cannot change safely (as
/// [`ExifWriter::write`] lists), or [`Error::Malformed`] if the file is too
/// broken to rewrite safely.
///
/// [`retain_blocks`]: crate::container::retain_blocks
/// [`Exif::strip`]: crate::Exif::strip
/// [`ExifWriter`]: crate::ExifWriter
/// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
/// [`Error::UnknownFormat`]: crate::Error::UnknownFormat
/// [`Error::Unsupported`]: crate::Error::Unsupported
/// [`ExifWriter::write`]: crate::ExifWriter::write
/// [`Error::Malformed`]: crate::Error::Malformed
pub fn remove_exif(original: &[u8]) -> Result<alloc::vec::Vec<u8>> {
    rewrite(original, Op::RemoveExif).map(|(out, _)| out)
}

/// Removes the Exif data from a file read from a stream, as [`remove_exif`].
///
/// The file read from `src` is written to `dst` without it. Only what
/// planning the cut needs is read: segment, chunk and box headers (in a
/// JPEG, the scan data too, searched for markers), a JPEG's MPF segments, a
/// JPEG XL file's JPEG reconstruction box, and with `png-legacy` a PNG
/// `Raw profile type APP1` chunk, decoded to tell Exif from XMP. The rest is
/// copied through in 64 KiB blocks. A TIFF file is read and rewritten as
/// [`ExifReader::read_from`] and [`ExifWriter::write_stream`] do. `dst` must
/// not be the file `src` reads from.
///
/// # Errors
///
/// As [`remove_exif`], plus [`Error::Io`] from either stream. On an error,
/// `dst` may hold a partial file.
///
/// [`ExifReader::read_from`]: crate::ExifReader::read_from
/// [`ExifWriter::write_stream`]: crate::ExifWriter::write_stream
/// [`Error::Io`]: crate::Error::Io
#[cfg(feature = "std")]
pub fn remove_exif_stream<R, W>(src: R, dst: W) -> Result<()>
where
    R: std::io::Read + std::io::Seek,
    W: std::io::Write,
{
    rewrite_stream(src, dst, Op::RemoveExif).map(drop)
}

/// Writes the raw TIFF block `tiff` into a file held in memory, or removes
/// its Exif data when `tiff` is `None`: the format's plan, without building
/// the block against the old one.
#[cfg(all(
    test,
    any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "jxl",
        feature = "heif"
    )
))]
pub(crate) fn splice(data: &[u8], tiff: Option<&[u8]>) -> Result<alloc::vec::Vec<u8>> {
    let op = match tiff {
        Some(tiff) => Op::Splice(tiff.to_vec()),
        None => Op::RemoveExif,
    };
    rewrite(data, op).map(|(out, _)| out)
}
