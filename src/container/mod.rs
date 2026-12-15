//! Image containers: where the Exif and other metadata sit in each format.
//!
//! [`exif()`] reads the Exif block of a JPEG, TIFF, PNG, WebP, HEIF or JPEG
//! XL file, [`xmp`] and [`icc_profile`] the other metadata as stored (of a
//! Canon CR3 too). [`blocks()`] and [`retain_blocks`] list and remove every
//! metadata block of a JPEG, PNG or TIFF file; for other formats they
//! return [`Error::Unsupported`]. [`remove_exif`] removes only the Exif
//! data.
//!
//! Each format implements one internal trait, so every function treats every
//! format alike, and each format's walk works over an internal `Input`
//! trait, so the same code reads a byte slice in place or a `Read + Seek`
//! stream without loading the file.

mod blocks;
#[cfg(any(feature = "jxl", feature = "heif", feature = "cr3"))]
mod bmff;
#[cfg(feature = "cr3")]
pub(crate) mod cr3;
pub(crate) mod dispatch;
mod exif;
mod extras;
#[cfg(feature = "heif")]
pub(crate) mod heif;
mod input;
#[cfg(feature = "jpeg")]
pub(crate) mod jpeg;
#[cfg(feature = "jxl")]
pub(crate) mod jxl;
mod pieces;
#[cfg(feature = "png")]
pub(crate) mod png;
mod remove;
#[cfg(feature = "tiff")]
pub(crate) mod tiff;
#[cfg(feature = "webp")]
pub(crate) mod webp;

use core::fmt;
use core::ops::Range;

pub use self::blocks::{Block, BlockKind, blocks, retain_blocks};
#[cfg(feature = "std")]
pub use self::blocks::{blocks_from, retain_blocks_stream};
use self::dispatch::dispatch;
pub(crate) use self::exif::TiffBlock;
pub use self::exif::exif;
#[cfg(feature = "std")]
pub use self::exif::exif_from;
pub use self::extras::{icc_profile, xmp};
#[cfg(feature = "std")]
pub use self::extras::{icc_profile_from, xmp_from};
#[cfg(feature = "container")]
pub(crate) use self::input::InputExt;
#[cfg(feature = "std")]
pub(crate) use self::input::Stream;
pub(crate) use self::input::{Input, Skip, Slice};
pub(crate) use self::pieces::{Piece, Pieces};
pub use self::remove::remove_exif;
#[cfg(feature = "std")]
pub use self::remove::remove_exif_stream;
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
pub(crate) use self::remove::splice;
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::read::ImageDataScan;

/// An image file format: JPEG, TIFF, PNG, WebP, HEIF, JPEG XL or Canon CR3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Format {
    /// JPEG (JFIF or Exif), with Exif in an APP1 segment.
    Jpeg,
    /// TIFF, including TIFF-based raw files such as DNG.
    Tiff,
    /// PNG, with Exif in an `eXIf` chunk or a legacy raw-profile text chunk.
    Png,
    /// WebP, a RIFF file with Exif in an `EXIF` chunk.
    WebP,
    /// HEIF, HEIC or AVIF: ISOBMFF files with Exif in an `Exif` item.
    Heif,
    /// JPEG XL, a bare codestream or the container.
    Jxl,
    /// Canon CR3 raw, which this crate reads but does not write.
    ///
    /// Its Exif data is in four TIFF blocks, which [`ExifReader`] joins.
    ///
    /// [`ExifReader`]: crate::ExifReader
    Cr3,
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
            Self::Cr3 => "Canon CR3",
        })
    }
}

/// How many leading bytes [`Format::detect`] looks at to tell the formats apart.
pub const DETECT_LEN: usize = 16;

/// How the Exif payload is stored in its container: raw, Brotli or hex text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Encoding {
    /// The bytes at [`Located::exif`] are the TIFF block itself.
    #[cfg_attr(
        not(feature = "container"),
        allow(dead_code, reason = "no format locates a payload")
    )]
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
    /// A HEIF Exif item's TIFF block stored in several extents:
    /// [`Located::extents`], joined in order, hold it (the item's TIFF
    /// header offset and the bytes it skips left out). [`Located::exif`]
    /// spans them.
    #[cfg(feature = "heif")]
    Joined,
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
    /// Where the chunk or box of a decoded payload starts: where problems
    /// inside the decoded block are reported. `None` for one stored as is.
    pub(crate) holder: Option<u64>,
    /// Where else Exif may be, read if this payload turns out malformed: a
    /// PNG's first Exif `Raw profile type APP1` beside the chosen
    /// `Raw profile type exif`, whose header alone was checked.
    #[cfg(feature = "png")]
    pub(crate) fallback: Option<alloc::boxed::Box<png::Fallback>>,
    /// The extents of a TIFF block stored in several ([`Encoding::Joined`]).
    #[cfg(feature = "heif")]
    pub(crate) extents: alloc::vec::Vec<Range<u64>>,
    /// Where the rest of a Canon CR3 file's Exif data is: each part read on
    /// its own, then joined to the model the block at [`Located::exif`]
    /// gives.
    #[cfg(feature = "cr3")]
    pub(crate) parts: alloc::vec::Vec<(cr3::Part, Range<u64>)>,
}

/// Finds the Exif data in any [`Input`] holding a file of `format`, within
/// `limits`. `scan` says whether a JPEG walk goes on past the scan (see
/// [`ImageDataScan`]); other formats ignore it.
pub(crate) fn locate_in(
    input: &mut impl Input,
    format: Format,
    limits: crate::Limits,
    diagnostics: &mut Diagnostics,
    scan: ImageDataScan,
) -> Result<Located> {
    #[cfg(not(feature = "container"))]
    let _ = (diagnostics, scan);
    dispatch!(format, input, limits, c => c.locate(diagnostics, scan))
}

/// The first [`DETECT_LEN`] bytes of any [`Input`] (fewer if it is
/// shorter), and how many were read.
pub(crate) fn head(input: &mut impl Input) -> Result<([u8; DETECT_LEN], usize)> {
    let mut head = [0u8; DETECT_LEN];
    if input.read_at(0, &mut head)? {
        return Ok((head, DETECT_LEN));
    }
    // Short input: what there is.
    let len = input
        .len()?
        .map_or(0, |n| usize::try_from(n).unwrap_or(0))
        .min(DETECT_LEN);
    let read = input.read_at(0, head.get_mut(..len).unwrap_or_default())?;
    Ok((head, if read { len } else { 0 }))
}

impl Format {
    /// Detects the format from the first bytes of a file (16 are enough).
    #[must_use]
    pub fn detect(prefix: &[u8]) -> Option<Self> {
        const HEIF_BRANDS: &[&[u8; 4]] = &[
            b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"mif2", b"mif3",
            b"msf1", b"avif", b"avis",
        ];
        match prefix {
            [0xFF, 0xD8, 0xFF, ..] => Some(Self::Jpeg),
            // TIFF, and raw formats with a TIFF structure under their own magic:
            // Olympus ORF (IIRO, MMOR, IIRS) and Panasonic RW2 (IIU\0).
            [b0, b1, m0, m1, ..] if crate::tiff::Header::sniff([*b0, *b1, *m0, *m1]).is_some() => {
                Some(Self::Tiff)
            }
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', ..] => Some(Self::Png),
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
            ] => Some(Self::WebP),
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
            | [0xFF, 0x0A, ..] => Some(Self::Jxl),
            // ISOBMFF, by its major brand.
            [_, _, _, _, b'f', b't', b'y', b'p', a, b, c, d, ..] => match [*a, *b, *c, *d] {
                [b'c', b'r', b'x', b' '] => Some(Self::Cr3),
                brand if HEIF_BRANDS.contains(&&brand) => Some(Self::Heif),
                _ => None,
            },
            _ => None,
        }
    }

    /// Detects the format of any [`Input`] from its [`head`].
    pub(crate) fn of(input: &mut impl Input) -> Result<Self> {
        let (head, len) = head(input)?;
        Self::detect(head.get(..len).unwrap_or_default()).ok_or(Error::UnknownFormat)
    }
}

impl Located {
    /// A file of `format` whose Exif payload, if it has one, is at `exif`,
    /// stored as `encoding` says.
    #[cfg(feature = "container")]
    const fn new(format: Format, exif: Option<Range<u64>>, encoding: Encoding) -> Self {
        Self {
            format,
            exif,
            encoding,
            holder: None,
            #[cfg(feature = "png")]
            fallback: None,
            #[cfg(feature = "heif")]
            extents: alloc::vec::Vec::new(),
            #[cfg(feature = "cr3")]
            parts: alloc::vec::Vec::new(),
        }
    }

    /// This payload, decoded from the structure (chunk or box) that starts
    /// at `at`.
    #[cfg(any(feature = "jxl", feature = "png", feature = "heif"))]
    const fn held_by(mut self, at: u64) -> Self {
        self.holder = Some(at);
        self
    }
}

impl Error {
    /// A structural error at `offset`: what the container walkers return
    /// when a file is too broken to rewrite safely.
    #[cfg(any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "tiff",
        feature = "jxl",
        feature = "heif"
    ))]
    pub(crate) const fn malformed(offset: u64, reason: &'static str) -> Self {
        Self::Malformed { offset, reason }
    }
}

impl Diagnostics {
    /// Reports that the container ends at `offset`, before a structure it
    /// declares.
    #[cfg(any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "jxl",
        feature = "heif",
        feature = "cr3"
    ))]
    pub(crate) fn truncated(&mut self, offset: u64) {
        use crate::diagnostic::{Diagnostic, DiagnosticKind};
        self.push(Diagnostic::new(DiagnosticKind::TruncatedContainer).at(offset));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_formats() {
        assert_eq!(
            Format::detect(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(Format::Jpeg)
        );
        assert_eq!(Format::detect(b"II*\0\x08\0\0\0"), Some(Format::Tiff));
        assert_eq!(Format::detect(b"MM\0*\0\0\0\x08"), Some(Format::Tiff));
        assert_eq!(Format::detect(b"IIRO\x08\0\0\0"), Some(Format::Tiff));
        assert_eq!(Format::detect(b"MMOR\0\0\0\x08"), Some(Format::Tiff));
        assert_eq!(Format::detect(b"IIRS\x08\0\0\0"), Some(Format::Tiff));
        assert_eq!(Format::detect(b"IIU\0\x18\0\0\0"), Some(Format::Tiff));
        // ORF `IIRS` and RW2 exist only little-endian, and BigTIFF is not read.
        assert_eq!(Format::detect(b"MMRS\0\0\0\x08"), None);
        assert_eq!(Format::detect(b"MM\0U\0\0\0\x18"), None);
        assert_eq!(Format::detect(b"II+\0\x08\0\0\0"), None);
        assert_eq!(Format::detect(b"\x89PNG\r\n\x1a\n\0\0"), Some(Format::Png));
        assert_eq!(Format::detect(b"RIFF\0\0\0\0WEBPVP8X"), Some(Format::WebP));
        assert_eq!(
            Format::detect(b"\0\0\0\x18ftypheic\0\0\0\0"),
            Some(Format::Heif)
        );
        assert_eq!(
            Format::detect(b"\0\0\0\x1cftypavif\0\0\0\0"),
            Some(Format::Heif)
        );
        assert_eq!(
            Format::detect(b"\0\0\0\x10ftypmif3avif"),
            Some(Format::Heif)
        );
        assert_eq!(
            Format::detect(b"\0\0\0\x18ftypcrx \0\0\0\x01"),
            Some(Format::Cr3)
        );
        assert_eq!(
            Format::detect(b"\0\0\0\x0cJXL \r\n\x87\n"),
            Some(Format::Jxl)
        );
        assert_eq!(Format::detect(b"GIF89a"), None);
        assert_eq!(Format::detect(b""), None);
    }

    #[test]
    fn a_disabled_format_is_unsupported_and_an_unknown_one_refused() {
        let heic = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";
        if cfg!(feature = "heif") {
            assert_eq!(exif(heic).unwrap(), None);
        } else {
            assert!(matches!(exif(heic), Err(Error::Unsupported { .. })));
        }
        assert!(matches!(exif(b"GIF89a......."), Err(Error::UnknownFormat)));
    }
}
