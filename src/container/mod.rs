//! Image containers: where the Exif and other metadata sit in each format.
//!
//! [`exif`] reads the Exif block of a JPEG, TIFF, PNG, WebP or JPEG XL file,
//! [`xmp`] and [`icc_profile`] the other metadata as stored, and
//! [`blocks`] and [`strip`] list and remove every metadata block.
//! [`remove_exif`] removes only the Exif data.
//!
//! Each format implements one internal trait, so every function treats every
//! format alike, and each format's walk works over an internal `Input`
//! trait, so the same code reads a byte slice in place or a `Read + Seek`
//! stream without loading the file.

mod blocks;
#[cfg(feature = "jxl")]
mod bmff;
pub(crate) mod dispatch;
mod extras;
mod input;
#[cfg(feature = "jpeg")]
pub(crate) mod jpeg;
#[cfg(feature = "jxl")]
pub(crate) mod jxl;
mod payload;
mod pieces;
mod splice;
#[cfg(feature = "tiff")]
pub(crate) mod tiff;

pub use self::blocks::{Block, BlockKind, blocks, strip};
#[cfg(feature = "std")]
pub use self::blocks::{blocks_from, strip_stream};
pub use self::extras::{icc_profile, xmp};
#[cfg(feature = "std")]
pub use self::extras::{icc_profile_from, xmp_from};
#[cfg(feature = "jxl")]
pub(crate) use self::payload::METADATA_LIMIT;
#[cfg(feature = "container")]
pub(crate) use self::payload::decodable;
#[cfg(feature = "jxl-brob")]
pub(crate) use self::payload::decode_brob;
pub(crate) use self::payload::{read_tiff, tiff_payload};
pub(crate) use self::pieces::{Pieces, read_range};
pub use self::splice::remove_exif;
#[cfg(feature = "std")]
pub use self::splice::remove_exif_stream;
#[cfg(all(
    test,
    any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl")
))]
pub(crate) use self::splice::splice;
#[cfg(feature = "png")]
pub(crate) mod png;
#[cfg(feature = "webp")]
pub(crate) mod webp;

use core::fmt;
use core::ops::Range;

use self::dispatch::dispatch;
pub(crate) use self::input::{Input, Slice};
#[cfg(feature = "std")]
pub(crate) use self::input::{Skip, Stream};
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};

/// An image file format: JPEG, TIFF, PNG, WebP, HEIF or JPEG XL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    /// JPEG (JFIF or Exif).
    Jpeg,
    /// TIFF, including TIFF-based raw files such as DNG.
    Tiff,
    /// PNG.
    Png,
    /// WebP.
    WebP,
    /// HEIF, HEIC or AVIF. Detected, not yet readable (milestone M3).
    Heif,
    /// JPEG XL. Detected, not yet readable (milestone M3).
    Jxl,
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Jpeg => "JPEG",
            Self::Tiff => "TIFF",
            Self::Png => "PNG",
            Self::WebP => "WebP",
            Self::Heif => "HEIF",
            Self::Jxl => "JPEG XL",
        })
    }
}

/// How many leading bytes [`detect`] looks at to tell the formats apart.
pub const DETECT_LEN: usize = 16;

/// Detects the format from the first bytes of a file (16 are enough).
#[must_use]
pub fn detect(prefix: &[u8]) -> Option<Format> {
    const HEIF_BRANDS: &[&[u8; 4]] = &[
        b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"msf1", b"avif", b"avis",
    ];
    match prefix {
        [0xFF, 0xD8, 0xFF, ..] => Some(Format::Jpeg),
        // TIFF, and raw formats with a TIFF structure under their own magic:
        // Olympus ORF (IIRO, MMOR, IIRS) and Panasonic RW2 (IIU\0).
        [b'I', b'I', 42, 0, ..]
        | [b'M', b'M', 0, 42, ..]
        | [b'I', b'I', b'R', b'O' | b'S', ..]
        | [b'M', b'M', b'O', b'R', ..]
        | [b'I', b'I', b'U', 0, ..] => Some(Format::Tiff),
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', ..] => Some(Format::Png),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some(Format::WebP),
        [
            0,
            0,
            0,
            0x0C,
            b'J',
            b'X',
            b'L',
            b' ',
            b'\r',
            b'\n',
            0x87,
            b'\n',
            ..,
        ]
        | [0xFF, 0x0A, ..] => Some(Format::Jxl),
        [_, _, _, _, b'f', b't', b'y', b'p', a, b, c, d, ..]
            if HEIF_BRANDS.contains(&&[*a, *b, *c, *d]) =>
        {
            Some(Format::Heif)
        }
        _ => None,
    }
}

/// How the Exif payload is stored in its container: raw, Brotli or hex text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Encoding {
    /// The bytes at [`Located::exif`] are the TIFF block itself.
    Raw,
    /// JPEG XL `brob` box wrapping an `Exif` box: Brotli-compressed.
    /// [`Located::exif`] is the compressed data (feature `jxl-brob`).
    #[cfg(feature = "jxl")]
    Brotli,
    /// PNG legacy text chunk ("Raw profile type exif"): hex text, and
    /// zlib-compressed when `compressed`. [`Located::exif`] is the chunk data.
    #[cfg(feature = "png")]
    PngRawProfile {
        /// Whether the text is zlib-compressed (`zTXt`, compressed `iTXt`).
        compressed: bool,
        /// Byte offset of the text within the chunk data (after keyword and flags).
        text_offset: u32,
    },
}

/// Where a file keeps its Exif data: its format, byte range and encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Located {
    /// The file format.
    pub(crate) format: Format,
    /// Byte range of the Exif payload in the file, if there is one.
    pub(crate) exif: Option<Range<u64>>,
    /// How the payload is stored.
    pub(crate) encoding: Encoding,
}

/// The Exif block of a JPEG, TIFF, PNG, WebP or JPEG XL file: its TIFF
/// structure.
///
/// These are the bytes [`ExifReader`](crate::ExifReader) decodes: as stored,
/// without the `Exif\0\0` some formats put before them, or decoded if the
/// file keeps them compressed (JPEG XL `brob`) or as hex text (legacy PNG
/// chunks). A TIFF file is its own Exif block, so it is all of the file.
/// Returns `None` if there is none.
///
/// # Errors
///
/// As [`xmp`], plus [`Error::Unsupported`] for a block this build cannot
/// decode, and [`Error::LimitExceeded`] for one that decodes to more than
/// [`Limits::max_metadata`](crate::Limits::max_metadata)'s default.
pub fn exif(data: &[u8]) -> Result<Option<alloc::borrow::Cow<'_, [u8]>>> {
    let mut diagnostics = Diagnostics::default();
    let located = locate_in(&mut Slice(data), &mut diagnostics, true)?;
    let Some(range) = located.exif else {
        return Ok(None);
    };
    let start = usize::try_from(range.start).unwrap_or(usize::MAX);
    let end = usize::try_from(range.end)
        .unwrap_or(usize::MAX)
        .min(data.len());
    let payload = alloc::borrow::Cow::Borrowed(data.get(start..end).unwrap_or_default());
    let limit = crate::Limits::DEFAULT.metadata_budget(data.len());
    let (tiff, _) = tiff_payload(payload, located.encoding, limit, &mut diagnostics)?;
    Ok(Some(tiff))
}

/// [`exif`], read from a stream: only the walk and the block are read.
///
/// # Errors
///
/// As [`exif`], plus [`Error::Io`], and [`Error::LimitExceeded`] for a
/// block stored over [`Limits::max_metadata`](crate::Limits::max_metadata)'s
/// default, which a TIFF file usually is.
#[cfg(feature = "std")]
pub fn exif_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    let mut input = Stream(reader);
    let mut diagnostics = Diagnostics::default();
    let located = locate_in(&mut input, &mut diagnostics, true)?;
    let limits = crate::Limits::DEFAULT;
    let limit = limits.metadata_budget(usize::MAX);
    let read = read_tiff(
        &mut input,
        &located,
        limit,
        limits.max_metadata,
        &mut diagnostics,
    )?;
    Ok(read.map(|(tiff, _)| tiff))
}

/// Finds the Exif data in any [`Input`]. `scan_image_data` lets a JPEG
/// walk go on past the scan (see [`ExifReader::scan_image_data`]); other
/// formats ignore it.
///
/// [`ExifReader::scan_image_data`]: crate::ExifReader::scan_image_data
pub(crate) fn locate_in(
    input: &mut impl Input,
    diagnostics: &mut Diagnostics,
    scan_image_data: bool,
) -> Result<Located> {
    Format::of(input)?.locate(input, diagnostics, scan_image_data)
}

impl Format {
    /// Detects the format of any [`Input`] from its first bytes.
    pub(crate) fn of(input: &mut impl Input) -> Result<Self> {
        let mut prefix = [0u8; DETECT_LEN];
        if input.read_at(0, &mut prefix)? {
            return detect(&prefix).ok_or(Error::UnknownFormat);
        }
        // Short file: detect from what there is.
        let len = input.len()?.map_or(0, |n| usize::try_from(n).unwrap_or(0));
        let mut short = alloc::vec![0u8; len.min(DETECT_LEN)];
        if !input.read_at(0, &mut short)? {
            return Err(Error::UnknownFormat);
        }
        detect(&short).ok_or(Error::UnknownFormat)
    }

    /// Finds the Exif data in an [`Input`] of this format.
    fn locate(
        self,
        input: &mut impl Input,
        diagnostics: &mut Diagnostics,
        scan_image_data: bool,
    ) -> Result<Located> {
        #[cfg(not(feature = "container"))]
        let _ = (input, diagnostics, scan_image_data);
        dispatch!(self, C => C::locate(input, diagnostics, scan_image_data))
    }
}

impl Located {
    /// A payload stored as the TIFF block itself.
    #[cfg(any(feature = "tiff", feature = "jpeg", feature = "webp"))]
    const fn raw(format: Format, exif: Option<Range<u64>>) -> Self {
        Self {
            format,
            exif,
            encoding: Encoding::Raw,
        }
    }
}

/// A structural error at `offset`: what the container walkers return when a
/// file is too broken to rewrite safely.
#[cfg(any(feature = "jpeg", feature = "png", feature = "webp", feature = "tiff"))]
pub(crate) const fn malformed(offset: u64, reason: &'static str) -> Error {
    Error::Malformed { offset, reason }
}

/// Reports that the container ends before a structure it declares.
#[cfg(any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl"))]
pub(crate) fn truncated(diagnostics: &mut Diagnostics, offset: u64) {
    use crate::diagnostic::{Diagnostic, DiagnosticKind};
    diagnostics.push(Diagnostic::new(DiagnosticKind::TruncatedContainer).at(offset));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_formats() {
        assert_eq!(detect(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(Format::Jpeg));
        assert_eq!(detect(b"II*\0\x08\0\0\0"), Some(Format::Tiff));
        assert_eq!(detect(b"MM\0*\0\0\0\x08"), Some(Format::Tiff));
        assert_eq!(detect(b"IIRO\x08\0\0\0"), Some(Format::Tiff));
        assert_eq!(detect(b"MMOR\0\0\0\x08"), Some(Format::Tiff));
        assert_eq!(detect(b"IIRS\x08\0\0\0"), Some(Format::Tiff));
        assert_eq!(detect(b"IIU\0\x18\0\0\0"), Some(Format::Tiff));
        assert_eq!(detect(b"\x89PNG\r\n\x1a\n\0\0"), Some(Format::Png));
        assert_eq!(detect(b"RIFF\0\0\0\0WEBPVP8X"), Some(Format::WebP));
        assert_eq!(detect(b"\0\0\0\x18ftypheic\0\0\0\0"), Some(Format::Heif));
        assert_eq!(detect(b"\0\0\0\x1cftypavif\0\0\0\0"), Some(Format::Heif));
        assert_eq!(detect(b"\0\0\0\x0cJXL \r\n\x87\n"), Some(Format::Jxl));
        assert_eq!(detect(b"GIF89a"), None);
        assert_eq!(detect(b""), None);
    }

    #[test]
    fn heif_and_jxl_are_reported_as_unsupported() {
        let heic = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";
        assert!(matches!(exif(heic), Err(Error::Unsupported { .. })));
        assert!(matches!(exif(b"GIF89a......."), Err(Error::UnknownFormat)));
    }
}
