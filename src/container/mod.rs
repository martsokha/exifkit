//! Image containers: where the Exif and other metadata sit in each format.
//!
//! [`locate`] finds the Exif data of a JPEG, TIFF, PNG, WebP or JPEG XL file.
//! [`xmp`] and [`icc_profile`] read the other metadata as stored, and
//! [`blocks`] and [`strip`] list and remove every metadata block.
//! [`remove_exif`] removes only the Exif data.
//!
//! Each format's scanner works over an internal `Input` trait, so the same
//! code reads a byte slice in place or a `Read + Seek` stream without
//! loading the file.

mod blocks;
#[cfg(feature = "jxl")]
mod bmff;
mod extras;
mod input;
#[cfg(feature = "jpeg")]
mod jpeg;
#[cfg(feature = "jxl")]
mod jxl;
mod payload;
mod pieces;
mod splice;

pub use self::blocks::{Block, BlockKind, blocks, strip};
#[cfg(feature = "std")]
pub use self::blocks::{blocks_from, strip_stream};
pub use self::extras::{icc_profile, xmp};
#[cfg(feature = "std")]
pub use self::extras::{icc_profile_from, xmp_from};
#[cfg(feature = "jxl")]
pub(crate) use self::payload::METADATA_LIMIT;
#[cfg(feature = "jxl-brob")]
pub(crate) use self::payload::decode_brob;
pub(crate) use self::payload::{decodable, tiff_payload};
pub(crate) use self::pieces::{Pieces, read_range};
pub(crate) use self::splice::Prepared;
pub use self::splice::remove_exif;
#[cfg(feature = "std")]
pub use self::splice::remove_exif_stream;
#[cfg(all(
    test,
    any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl")
))]
pub(crate) use self::splice::splice;
#[cfg(feature = "png")]
mod png;
#[cfg(feature = "webp")]
mod webp;

use core::fmt;
use core::ops::Range;

#[cfg(feature = "std")]
pub(crate) use self::input::Stream;
pub(crate) use self::input::{Input, Slice};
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
#[non_exhaustive]
pub enum Encoding {
    /// The bytes at [`Located::exif`] are the TIFF block itself.
    Raw,
    /// JPEG XL `brob` box wrapping an `Exif` box: Brotli-compressed.
    /// [`Located::exif`] is the compressed data (feature `jxl-brob`).
    Brotli,
    /// PNG legacy text chunk ("Raw profile type exif"): hex text, and
    /// zlib-compressed when `compressed`. [`Located::exif`] is the chunk data.
    PngRawProfile {
        /// Whether the text is zlib-compressed (`zTXt`, compressed `iTXt`).
        compressed: bool,
        /// Byte offset of the text within the chunk data (after keyword and flags).
        text_offset: u32,
    },
}

/// Where a file keeps its Exif data: its format, byte range and encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Located {
    /// The file format.
    pub format: Format,
    /// Byte range of the Exif payload in the file, if there is one.
    pub exif: Option<Range<u64>>,
    /// How the payload is stored.
    pub encoding: Encoding,
}

/// Finds where a file held in memory keeps its Exif data, and how it is
/// stored.
///
/// Non-fatal problems (a second Exif block, a CRC mismatch, …) are returned
/// as [`Diagnostics`].
///
/// # Errors
///
/// [`Error::UnknownFormat`] if the format is not recognized, or
/// [`Error::Unsupported`] for a recognized format this build cannot read.
pub fn locate(data: &[u8]) -> Result<(Located, Diagnostics)> {
    let mut diagnostics = Diagnostics::default();
    let located = locate_in(&mut Slice(data), &mut diagnostics, true)?;
    Ok((located, diagnostics))
}

/// Finds the Exif data in any [`Input`]. `scan_image_data` lets a JPEG
/// walk go on past the scan (see [`ReadOptions::scan_image_data`]); other
/// formats ignore it.
///
/// [`ReadOptions::scan_image_data`]: crate::options::ReadOptions::scan_image_data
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
        #[cfg(not(feature = "jpeg"))]
        let _ = scan_image_data;
        match self {
            Self::Tiff => {
                #[cfg(feature = "tiff")]
                {
                    let len = input.len()?.ok_or(Error::Unsupported {
                        what: "TIFF stream of unknown length",
                    })?;
                    Ok(Located::raw(self, Some(0..len)))
                }
                #[cfg(not(feature = "tiff"))]
                {
                    let _ = input;
                    Err(Error::Unsupported {
                        what: "TIFF (enable the `tiff` feature)",
                    })
                }
            }
            Self::Jpeg => {
                #[cfg(feature = "jpeg")]
                return jpeg::locate(input, diagnostics, scan_image_data)
                    .map(|exif| Located::raw(self, exif));
                #[cfg(not(feature = "jpeg"))]
                return Err(Error::Unsupported {
                    what: "JPEG (enable the `jpeg` feature)",
                });
            }
            Self::Png => {
                #[cfg(feature = "png")]
                return png::locate(input, diagnostics);
                #[cfg(not(feature = "png"))]
                return Err(Error::Unsupported {
                    what: "PNG (enable the `png` feature)",
                });
            }
            Self::WebP => {
                #[cfg(feature = "webp")]
                return webp::locate(input, diagnostics).map(|exif| Located::raw(self, exif));
                #[cfg(not(feature = "webp"))]
                return Err(Error::Unsupported {
                    what: "WebP (enable the `webp` feature)",
                });
            }
            Self::Jxl => {
                #[cfg(feature = "jxl")]
                return jxl::locate(input, diagnostics);
                #[cfg(not(feature = "jxl"))]
                return Err(Error::Unsupported {
                    what: "JPEG XL (enable the `jxl` feature)",
                });
            }
            Self::Heif => {
                let _ = diagnostics;
                Err(Error::Unsupported {
                    what: "HEIF is not readable yet",
                })
            }
        }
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
        assert!(matches!(locate(heic), Err(Error::Unsupported { .. })));
        assert!(matches!(
            locate(b"GIF89a......."),
            Err(Error::UnknownFormat)
        ));
    }
}
