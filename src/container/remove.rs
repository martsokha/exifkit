//! Removing the Exif data from a file, and the test helper that writes a raw
//! TIFF block into one: each format's plan, run over a slice or a stream.

use super::dispatch::dispatch;
use super::{Format, Slice};
use crate::error::Result;

/// Removes the Exif data from a JPEG, PNG, WebP or JPEG XL file.
///
/// What goes: the Exif APP1 segments, the `eXIf` chunk (and legacy
/// raw-profile text chunks), the `EXIF` chunk, or the `Exif` and Exif
/// `brob` boxes. Everything else is copied byte for byte, but for the
/// bookkeeping that keeps the file consistent: every MPF segment of a JPEG
/// gets the new offsets of the images it indexes, and a WebP file's `VP8X` Exif flag
/// and RIFF size are updated. A file without Exif is returned unchanged.
///
/// With `png-legacy`, a PNG `Raw profile type APP1` chunk goes only if it
/// is told Exif, within one budget of text read for all such chunks; a file
/// whose profiles spend it before they are told apart fails with
/// [`Error::LimitExceeded`](crate::Error::LimitExceeded) rather than keep
/// one that may be Exif.
///
/// # Errors
///
/// [`Error::UnknownFormat`](crate::Error::UnknownFormat), [`Error::Unsupported`](crate::Error::Unsupported) for TIFF (its metadata is
/// the file's structure) and HEIF, or [`Error::Malformed`](crate::Error::Malformed) if the
/// file is too broken to rewrite safely.
pub fn remove_exif(original: &[u8]) -> Result<alloc::vec::Vec<u8>> {
    let mut input = Slice(original);
    let format = Format::of(&mut input)?;
    let pieces: super::Pieces = dispatch!(format, &mut input, c => c.remove_exif())?;
    pieces.to_vec(&mut input)
}

/// Removes the Exif data from a file read from a stream, as [`remove_exif`].
///
/// The file read from `src` is written to `dst` without it. Only what
/// planning the cut needs is read: segment, chunk and box headers (in a
/// JPEG, the scan data too, searched for markers), a JPEG's MPF segments, a
/// JPEG XL file's JPEG reconstruction box, and with `png-legacy` a PNG
/// `Raw profile type APP1` chunk, decoded to tell Exif from XMP. The rest is
/// copied through in 64 KiB blocks. `dst` must not be the file `src` reads
/// from.
///
/// # Errors
///
/// As [`remove_exif`], plus [`Error::Io`](crate::Error::Io) from either stream. On an error,
/// `dst` may hold a partial file.
#[cfg(feature = "std")]
pub fn remove_exif_stream<R, W>(src: R, mut dst: W) -> Result<()>
where
    R: std::io::Read + std::io::Seek,
    W: std::io::Write,
{
    let mut input = super::Stream::new(src);
    let format = Format::of(&mut input)?;
    let pieces: super::Pieces = dispatch!(format, &mut input, c => c.remove_exif())?;
    pieces.emit(&mut input, &mut |bytes| Ok(dst.write_all(bytes)?))
}

/// Writes the raw TIFF block `tiff` into a file held in memory, or removes
/// its Exif data when `tiff` is `None`: the format's plan, without building
/// the block against the old one.
#[cfg(all(
    test,
    any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl")
))]
pub(crate) fn splice(data: &[u8], tiff: Option<&[u8]>) -> Result<alloc::vec::Vec<u8>> {
    let mut input = Slice(data);
    let format = Format::of(&mut input)?;
    let pieces: super::Pieces = dispatch!(format, &mut input, c => c.plan(tiff))?;
    pieces.to_vec(&mut input)
}
