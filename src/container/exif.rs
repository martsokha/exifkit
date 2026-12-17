//! A file's Exif block: reading its located payload and turning it into a
//! TIFF block, decoding compressed or hex-encoded payloads under a cap.

use alloc::borrow::Cow;
use alloc::vec::Vec;
use core::ops::Range;

#[cfg(feature = "std")]
use super::Stream;
use super::{Encoding, Format, Input, Located, Slice, locate_in};
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::Result;
use crate::limits::Limits;
use crate::read::ImageDataScan;

/// The Exif block of an image file, as its TIFF structure.
///
/// A JPEG, TIFF, PNG, WebP, HEIF or JPEG XL file.
///
/// These are the bytes [`ExifReader::decode`] decodes: as stored, without the Exif
/// header (`Exif\0\0`) some formats put before them, or decoded if the file
/// keeps them compressed (JPEG XL `brob`), as hex text (legacy PNG chunks) or
/// in several pieces (a HEIF item's extents). A TIFF file is its own Exif
/// block, so it is all of the file. Returns `None` if there is none.
///
/// # Errors
///
/// As [`xmp`], plus [`Error::Unsupported`] for a block this build cannot decode
/// or a Canon CR3 file (its Exif data is in several blocks, which
/// [`ExifReader`] joins), and [`Error::LimitExceeded`] for one stored or
/// decoded over [`Limits::max_metadata`]'s default.
///
/// [`ExifReader`]: crate::ExifReader
/// [`ExifReader::decode`]: crate::ExifReader::decode
/// [`xmp`]: super::xmp
/// [`Error::Unsupported`]: crate::Error::Unsupported
/// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
/// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
pub fn exif(data: &[u8]) -> Result<Option<Cow<'_, [u8]>>> {
    let block = exif_block(&mut Slice(data))?;
    block.map(|block| block.in_slice(data)).transpose()
}

/// [`exif`], read from a stream: only the walk and the block are read.
///
/// # Errors
///
/// As [`exif`], plus [`Error::Io`]. A TIFF file is its own Exif block, so one
/// larger than [`Limits::max_metadata`]'s default, as most are, is
/// [`Error::LimitExceeded`].
///
/// [`Error::Io`]: crate::Error::Io
/// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
/// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
#[cfg(feature = "std")]
pub fn exif_from<R: std::io::Read + std::io::Seek>(reader: R) -> Result<Option<Vec<u8>>> {
    let mut input = Stream::new(reader);
    let block = exif_block(&mut input)?;
    block
        .map(|block| block.bytes(&mut input).map(Cow::into_owned))
        .transpose()
}

/// Finds the Exif block of the file behind `input`, within the default
/// [`Limits`]: what [`exif`] and [`exif_from`] return.
fn exif_block(input: &mut impl Input) -> Result<Option<TiffBlock>> {
    let mut diagnostics = Diagnostics::default();
    let format = Format::of(input)?;
    let located = locate_in(
        input,
        format,
        Limits::DEFAULT,
        &mut diagnostics,
        ImageDataScan::WhenMissing,
    )?;
    #[cfg(feature = "cr3")]
    if format == Format::Cr3 {
        return Err(crate::error::Error::Unsupported {
            what: "the Exif block of a Canon CR3 file: its Exif data is in several blocks",
        });
    }
    located.read_block(input, &Limits::DEFAULT, &mut diagnostics)
}

/// A file's Exif block: where it is in the file, or its bytes if they were
/// decoded. Neither borrows the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TiffBlock {
    /// Stored as is, in this range of the file.
    InFile(Range<u64>),
    /// Decoded, so with no position in the file, from the chunk or box that
    /// starts `at`.
    #[cfg_attr(
        not(any(feature = "jxl", feature = "png", feature = "heif")),
        allow(dead_code, reason = "only JPEG XL, PNG and HEIF payloads are decoded")
    )]
    Decoded { bytes: Vec<u8>, at: u64 },
}

impl TiffBlock {
    /// The block's bytes, read from `input` if they are in the file:
    /// borrowed where `input` is a slice.
    pub(crate) fn bytes(self, input: &mut impl Input) -> Result<Cow<'_, [u8]>> {
        match self {
            Self::InFile(range) => input.bytes(range),
            Self::Decoded { bytes, .. } => Ok(Cow::Owned(bytes)),
        }
    }

    /// The block stored as is in `range` of `input`, past an Exif header some
    /// writers keep before it (**quirk**, any form [`tiff_start`] accepts),
    /// reported at the start of `range` if it is there, as these payloads have
    /// no header.
    ///
    /// [`tiff_start`]: crate::tiff::tiff_start
    fn in_file(
        input: &mut impl Input,
        range: Range<u64>,
        diagnostics: &mut Diagnostics,
    ) -> Result<Self> {
        let mut head = [0u8; 8];
        let available = usize::try_from(range.end.saturating_sub(range.start)).unwrap_or(8);
        let head = head.get_mut(..available.min(8)).unwrap_or_default();
        let Some(skip) = input
            .read_at(range.start, head)?
            .then(|| crate::tiff::tiff_start(head))
            .flatten()
            .filter(|&skip| skip > 0)
        else {
            return Ok(Self::InFile(range));
        };
        diagnostics.push(Diagnostic::new(DiagnosticKind::NonStandardExifHeader).at(range.start));
        let skip = u64::try_from(skip).unwrap_or(u64::MAX);
        Ok(Self::InFile(range.start.saturating_add(skip)..range.end))
    }

    /// The block decoded as `decoded`, past an Exif header as
    /// [`TiffBlock::in_file`], reported with no offset.
    #[cfg(any(feature = "jxl", feature = "png", feature = "heif"))]
    fn decoded(mut decoded: Vec<u8>, at: u64, diagnostics: &mut Diagnostics) -> Self {
        if let Some(skip) = crate::tiff::tiff_start(&decoded).filter(|&skip| skip > 0) {
            diagnostics.push(Diagnostic::new(DiagnosticKind::NonStandardExifHeader));
            decoded.drain(..skip.min(decoded.len()));
        }
        Self::Decoded { bytes: decoded, at }
    }

    /// The block's bytes in `data`, the file it was read from: borrowed if
    /// they are in it.
    fn in_slice(self, data: &[u8]) -> Result<Cow<'_, [u8]>> {
        match self {
            Self::InFile(range) => Slice(data).get(range).map(Cow::Borrowed),
            Self::Decoded { bytes, .. } => Ok(Cow::Owned(bytes)),
        }
    }
}

impl Located {
    /// Reads this Exif payload of `input` and turns it into a TIFF block,
    /// within `limits`: the one read every entry point takes, so they agree.
    /// A payload cut short by the end of the file is read as far as it goes.
    /// Without a payload, nothing is read.
    ///
    /// Memory stays bounded by the metadata: a payload this build cannot decode
    /// fails before it is read, a compressed one is decompressed as it is read,
    /// its output capped by [`Limits::metadata_budget`] for the file's length,
    /// and any other is refused if it is stored in more bytes than a block of
    /// [`Limits::max_metadata`] takes (see [`Encoding::fits`]). A payload
    /// stored as is is not read at all, past an Exif header: the block is its
    /// range of the file.
    ///
    /// A payload that turns out malformed gives way to its [`fallback`], if it
    /// has one and that reads, within the same limits; the first error stands
    /// otherwise.
    ///
    /// [`Limits::metadata_budget`]: crate::Limits::metadata_budget
    /// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
    /// [`fallback`]: Located::fallback
    pub(crate) fn read_block(
        &self,
        input: &mut impl Input,
        limits: &Limits,
        diagnostics: &mut Diagnostics,
    ) -> Result<Option<TiffBlock>> {
        if self.exif.is_none() {
            return Ok(None);
        }
        let len = input.len()?;
        let file_len = len.and_then(|len| usize::try_from(len).ok());
        let limit = limits.metadata_budget(file_len.unwrap_or(usize::MAX));
        let max = limits.max_metadata;
        #[cfg(feature = "png")]
        if let Some(fallback) = self.fallback.as_deref() {
            return self.read_or_fallback(fallback, input, len, limit, max, diagnostics);
        }
        self.read_one(input, len, limit, max, diagnostics)
    }

    /// [`Located::read_block`] for a payload with a `fallback`, read in its
    /// place if this one is malformed and it reads as a TIFF block.
    #[cfg(feature = "png")]
    fn read_or_fallback(
        &self,
        fallback: &super::png::Fallback,
        input: &mut impl Input,
        len: Option<u64>,
        limit: usize,
        max: usize,
        diagnostics: &mut Diagnostics,
    ) -> Result<Option<TiffBlock>> {
        let mut first = Diagnostics::default();
        let error = match self.read_one(input, len, limit, max, &mut first) {
            Err(error @ crate::error::Error::Malformed { .. }) => error,
            read => {
                diagnostics.extend(first);
                return read;
            }
        };
        let mut second = Diagnostics::default();
        let block = match fallback
            .located
            .read_one(input, len, limit, max, &mut second)
        {
            // Only a TIFF block stands in: anything else, such as XMP a
            // profile not told apart holds, leaves the first error. A
            // fallback is a raw profile, so decoded.
            Ok(Some(TiffBlock::Decoded { bytes, at }))
                if crate::tiff::Header::parse(&bytes).is_ok() =>
            {
                TiffBlock::Decoded { bytes, at }
            }
            _ => return Err(error),
        };
        fallback.chunk.check_crc(fallback.crc, input, &mut second)?;
        // Two Exif sources, the first unreadable.
        diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(fallback.chosen_at));
        diagnostics.extend(second);
        Ok(Some(block))
    }

    /// [`Located::read_block`] for this payload alone, in a file of `len`
    /// bytes if that is known: decoded output capped at `limit`, stored
    /// size at what a block of `max` takes.
    #[cfg_attr(
        not(any(feature = "jxl", feature = "png")),
        allow(unused_variables, reason = "only compressed payloads take `limit`")
    )]
    fn read_one(
        &self,
        input: &mut impl Input,
        len: Option<u64>,
        limit: usize,
        max: usize,
        diagnostics: &mut Diagnostics,
    ) -> Result<Option<TiffBlock>> {
        let Some(range) = self.payload(len, max)? else {
            return Ok(None);
        };
        // Where a decoded block's problems are: its chunk or box.
        #[cfg(any(feature = "jxl", feature = "png", feature = "heif"))]
        let at = self.holder.unwrap_or(range.start);
        let block = match self.encoding {
            Encoding::Raw => TiffBlock::in_file(input, range, diagnostics)?,
            // Decompressed as it is read.
            #[cfg(feature = "jxl")]
            Encoding::Brotli => {
                let decoded = super::jxl::decode_brob(input, range, limit)?;
                TiffBlock::decoded(decoded, at, diagnostics)
            }
            #[cfg(feature = "png")]
            Encoding::PngRawProfile { compressed, .. } => {
                let text = input.bytes(range)?;
                let decoded = super::png::decode_raw_profile(&text, compressed, limit)?;
                TiffBlock::decoded(decoded, at, diagnostics)
            }
            // The block's pieces, joined in memory within what a block of
            // `max` takes, as one in one piece is.
            #[cfg(feature = "heif")]
            Encoding::Joined => {
                let joined = super::extras::payload::join(input, &self.extents, max)?;
                TiffBlock::decoded(joined, at, diagnostics)
            }
        };
        Ok(Some(block))
    }

    /// What of this Exif payload to read, in a file of `len` bytes if that
    /// is known: `None` if there is none. The range ends where the file
    /// does, and a raw profile's starts at its text.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a payload this build cannot decode, and
    /// [`Error::LimitExceeded`] for one stored in more bytes than a block of
    /// `max` takes (see [`Encoding::fits`]): both before anything is read.
    ///
    /// [`Error::Unsupported`]: crate::Error::Unsupported
    /// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
    fn payload(&self, len: Option<u64>, max: usize) -> Result<Option<Range<u64>>> {
        let Some(range) = self.exif.clone() else {
            return Ok(None);
        };
        if let Some(error) = self.encoding.unsupported() {
            return Err(error);
        }
        let end = len.map_or(range.end, |len| range.end.min(len));
        let skip = match self.encoding {
            #[cfg(feature = "png")]
            Encoding::PngRawProfile { text_offset, .. } => u64::from(text_offset),
            _ => 0,
        };
        let from = range.start.saturating_add(skip).min(end);
        if !self.encoding.fits(end.saturating_sub(from), max) {
            return Err(crate::error::Error::LimitExceeded(
                crate::diagnostic::Limit::Metadata,
            ));
        }
        Ok(Some(from..end))
    }
}

impl Encoding {
    /// Whether a payload stored this way in `stored` bytes is no more than a
    /// block of at most `max` bytes takes: the block itself when stored as is;
    /// as a raw profile, its text at two characters a byte, plus line breaks
    /// and the profile's header. A compressed payload is capped by its
    /// decoded output instead.
    const fn fits(self, stored: u64, max: usize) -> bool {
        match self {
            Encoding::Raw => stored <= max as u64,
            #[cfg(feature = "png")]
            Encoding::PngRawProfile { .. } => {
                stored <= super::png::raw_profile_text_cap(max) as u64
            }
            #[cfg(feature = "jxl")]
            Encoding::Brotli => true,
            // Checked as the extents are joined.
            #[cfg(feature = "heif")]
            Encoding::Joined => true,
        }
    }

    /// The error for a payload stored this way that this build cannot
    /// decode (its feature is disabled), or `None` if it can.
    const fn unsupported(self) -> Option<crate::error::Error> {
        match self {
            #[cfg(feature = "jxl")]
            Encoding::Brotli if !cfg!(feature = "jxl-brob") => {
                Some(super::jxl::brotli_unsupported())
            }
            #[cfg(feature = "png")]
            Encoding::PngRawProfile { .. } if !cfg!(feature = "png-legacy") => {
                Some(super::png::raw_profile_unsupported())
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports, reason = "which tests build depends on the features")]
    use super::*;
    #[cfg(any(feature = "jpeg", feature = "png"))]
    use crate::test_util::files::ORIENTED_TIFF;

    #[test]
    #[cfg(feature = "jpeg")]
    fn a_raw_jpeg_block_is_borrowed() {
        let data = crate::test_util::files::jpeg::jpeg_with(&[b"Exif\0\0", ORIENTED_TIFF].concat());
        let block = exif(&data).unwrap().unwrap();
        assert!(matches!(block, Cow::Borrowed(_)));
        assert_eq!(&*block, ORIENTED_TIFF);
        #[cfg(feature = "std")]
        assert_eq!(
            exif_from(std::io::Cursor::new(&data)).unwrap().as_deref(),
            Some(ORIENTED_TIFF)
        );
    }

    #[test]
    #[cfg(feature = "png")]
    fn a_raw_png_block_is_borrowed_past_the_exif_header() {
        use crate::test_util::files::png::{chunk, png};

        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(ORIENTED_TIFF);
        let data = png(&[chunk(b"IHDR", &[0; 13]), chunk(b"eXIf", &payload)]);
        let block = exif(&data).unwrap().unwrap();
        assert!(matches!(block, Cow::Borrowed(_)));
        assert_eq!(&*block, ORIENTED_TIFF);
        // The reader reports the header, and offsets past it from the file.
        let (_, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
        assert!(
            diagnostics
                .iter()
                .any(|d| d.kind == DiagnosticKind::NonStandardExifHeader)
        );
    }
}
