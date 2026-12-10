//! A file's Exif block: reading its located payload and turning it into a
//! TIFF block, decoding compressed or hex-encoded payloads under a cap.

use core::ops::Range;

#[cfg(feature = "std")]
use super::Stream;
use super::{Encoding, Input, Located, Slice, locate_in};
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::Result;
use crate::read::ImageDataScan;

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
/// As [`xmp`](super::xmp), plus [`Error::Unsupported`](crate::Error::Unsupported) for a block this build cannot
/// decode, and [`Error::LimitExceeded`](crate::Error::LimitExceeded) for one stored or decoded over
/// [`Limits::max_metadata`](field@crate::Limits::max_metadata)'s default.
pub fn exif(data: &[u8]) -> Result<Option<alloc::borrow::Cow<'_, [u8]>>> {
    let mut diagnostics = Diagnostics::default();
    let located = locate_in(
        &mut Slice(data),
        &mut diagnostics,
        ImageDataScan::WhenMissing,
    )?;
    let len = u64::try_from(data.len()).unwrap_or(u64::MAX);
    let max = crate::Limits::DEFAULT.max_metadata;
    // A payload with a fallback is a raw profile, decoded and so owned
    // anyway: read as streams are, so a malformed one gives way.
    #[cfg(feature = "png")]
    if located.fallback.is_some() {
        let limit = crate::Limits::DEFAULT.metadata_budget(data.len());
        let mut input = Slice(data);
        let block = located.read_tiff(&mut input, Some(len), limit, max, &mut diagnostics)?;
        return Ok(block.map(|block| alloc::borrow::Cow::Owned(block.bytes.into_owned())));
    }
    let Some((range, encoding)) = located.payload(Some(len), max, &mut diagnostics)? else {
        return Ok(None);
    };
    let start = usize::try_from(range.start).unwrap_or(usize::MAX);
    let end = usize::try_from(range.end).unwrap_or(usize::MAX);
    let payload = alloc::borrow::Cow::Borrowed(data.get(start..end).unwrap_or_default());
    let limit = crate::Limits::DEFAULT.metadata_budget(data.len());
    let (tiff, _) = encoding.decode(payload, limit, &mut diagnostics)?;
    Ok(Some(tiff))
}

/// [`exif`], read from a stream: only the walk and the block are read.
///
/// # Errors
///
/// As [`exif`], plus [`Error::Io`](crate::Error::Io). A TIFF file is its
/// own Exif block, so one larger than
/// [`Limits::max_metadata`](field@crate::Limits::max_metadata)'s default,
/// as most are, is [`Error::LimitExceeded`](crate::Error::LimitExceeded).
#[cfg(feature = "std")]
pub fn exif_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    let mut input = Stream(reader);
    let mut diagnostics = Diagnostics::default();
    let located = locate_in(&mut input, &mut diagnostics, ImageDataScan::WhenMissing)?;
    if located.exif.is_none() {
        return Ok(None);
    }
    let limits = crate::Limits::DEFAULT;
    // Budget from the file's length, as `exif` does, so both agree.
    let len = input.len()?;
    let limit = limits.metadata_budget(
        len.and_then(|len| usize::try_from(len).ok())
            .unwrap_or(usize::MAX),
    );
    let read = located.read_tiff(
        &mut input,
        len,
        limit,
        limits.max_metadata,
        &mut diagnostics,
    )?;
    Ok(read.map(|block| block.bytes.into_owned()))
}

/// Most bytes a decoded metadata block may inflate to where no
/// [`Limits`](crate::Limits) are passed in (`xmp`, `icc_profile`, sizing a
/// JPEG XL Exif box): [`Limits::max_metadata`](field@crate::Limits::max_metadata)'s default.
#[cfg(feature = "jxl")]
pub(crate) const METADATA_LIMIT: usize = crate::Limits::DEFAULT.max_metadata;

/// A file's Exif block, read from its payload.
pub(crate) struct TiffBlock<'a> {
    /// The TIFF structure: borrowed from a slice, or read or decoded.
    pub(crate) bytes: alloc::borrow::Cow<'a, [u8]>,
    /// Where it starts in the file, or `None` if it was decoded and so has
    /// no position there.
    pub(crate) start: Option<u64>,
}

#[cfg(feature = "png")]
impl TiffBlock<'_> {
    /// The block, owning its bytes.
    fn into_owned(self) -> TiffBlock<'static> {
        TiffBlock {
            bytes: alloc::borrow::Cow::Owned(self.bytes.into_owned()),
            start: self.start,
        }
    }
}

impl Located {
    /// Reads this Exif payload of `input`, whose length is `len` (if
    /// known), and turns it into a TIFF block. A payload cut short by the
    /// end of the file is read as far as it goes. Without a payload,
    /// nothing is read.
    ///
    /// Memory stays bounded by the metadata: a payload this build cannot decode
    /// fails before it is read, a compressed one is decompressed as it is read,
    /// its output capped by `limit`, and any other is refused if it is stored
    /// in more bytes than a block of `max` takes (see [`Encoding::fits`]).
    ///
    /// A payload that turns out malformed gives way to its
    /// [`fallback`](Located::fallback), if it has one and that reads, within
    /// the same limits; the first error stands otherwise.
    pub(crate) fn read_tiff<'a>(
        &self,
        input: &'a mut impl Input,
        len: Option<u64>,
        limit: usize,
        max: usize,
        diagnostics: &mut Diagnostics,
    ) -> Result<Option<TiffBlock<'a>>> {
        #[cfg(feature = "png")]
        if let Some(fallback) = self.fallback.as_deref() {
            return self.read_or_fallback(fallback, input, len, limit, max, diagnostics);
        }
        self.read_one(input, len, limit, max, diagnostics)
    }

    /// [`Located::read_tiff`] for a payload with a `fallback`: read if this
    /// one is malformed and the fallback reads as a TIFF block, its CRC
    /// then checked; the first error stands otherwise.
    #[cfg(feature = "png")]
    fn read_or_fallback<'a>(
        &self,
        fallback: &super::png::Fallback,
        input: &'a mut impl Input,
        len: Option<u64>,
        limit: usize,
        max: usize,
        diagnostics: &mut Diagnostics,
    ) -> Result<Option<TiffBlock<'a>>> {
        // A raw profile is decoded, so owned: the block borrows nothing,
        // and the input is free for the fallback.
        let mut first = Diagnostics::default();
        let error = match self
            .read_one(&mut *input, len, limit, max, &mut first)
            .map(|block| block.map(TiffBlock::into_owned))
        {
            Err(error @ crate::error::Error::Malformed { .. }) => error,
            read => {
                diagnostics.extend(first);
                return read;
            }
        };
        let mut second = Diagnostics::default();
        let block = match fallback
            .located
            .read_one(&mut *input, len, limit, max, &mut second)
            .map(|block| block.map(TiffBlock::into_owned))
        {
            // Only a TIFF block stands in: anything else, such as XMP a
            // profile not told apart holds, leaves the first error.
            Ok(Some(block)) if crate::tiff::Header::parse(&block.bytes).is_ok() => block,
            _ => return Err(error),
        };
        if let Some(crc) = &fallback.crc {
            crc.check(input, &mut second)?;
        }
        // Two Exif sources, the first unreadable.
        if let Some(at) = self.exif.as_ref().map(|range| range.start) {
            diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(at));
        }
        diagnostics.extend(second);
        Ok(Some(block))
    }

    /// [`Located::read_tiff`] for this payload alone.
    fn read_one<'a>(
        &self,
        input: &'a mut impl Input,
        len: Option<u64>,
        limit: usize,
        max: usize,
        diagnostics: &mut Diagnostics,
    ) -> Result<Option<TiffBlock<'a>>> {
        let Some((range, encoding)) = self.payload(len, max, diagnostics)? else {
            return Ok(None);
        };
        // Decompressed as it is read, then treated as a raw payload, which may
        // still carry the `Exif\0\0` quirk. A decoded block has no position.
        #[cfg(feature = "jxl-brob")]
        if encoding == Encoding::Brotli {
            let decoded = super::jxl::decode_brob(input, range, limit)?;
            let (bytes, _) =
                Encoding::Raw.decode(alloc::borrow::Cow::Owned(decoded), limit, diagnostics)?;
            return Ok(Some(TiffBlock { bytes, start: None }));
        }
        let from = range.start;
        let payload = input.bytes(range)?;
        let (bytes, start) = encoding.decode(payload, limit, diagnostics)?;
        let start = start.map(|start| from.saturating_add(start));
        Ok(Some(TiffBlock { bytes, start }))
    }

    /// What of this Exif payload to read, in a file of `len` bytes if that
    /// is known, and how those bytes are stored: `None` if there is none.
    /// The range ends where the file does, and a raw profile's starts at its
    /// text, past the chunk's keyword and an `iTXt` chunk's language and
    /// translated keyword, of any length (the encoding then says the text
    /// starts at once).
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`](crate::Error::Unsupported) for a payload this
    /// build cannot decode, and
    /// [`Error::LimitExceeded`](crate::Error::LimitExceeded) for one stored
    /// in more bytes than a block of `max` takes (see [`Encoding::fits`]):
    /// both before anything is read.
    fn payload(
        &self,
        len: Option<u64>,
        max: usize,
        diagnostics: &mut Diagnostics,
    ) -> Result<Option<(Range<u64>, Encoding)>> {
        let Some(range) = self.exif.clone() else {
            return Ok(None);
        };
        if !self.encoding.decodable() {
            // Fails with the reason (a disabled feature), before reading.
            self.encoding
                .decode(alloc::borrow::Cow::Borrowed(&[]), 0, diagnostics)?;
        }
        let end = len.map_or(range.end, |len| range.end.min(len));
        let (skip, encoding) = match self.encoding {
            #[cfg(feature = "png")]
            Encoding::PngRawProfile {
                compressed,
                text_offset,
            } => (
                u64::from(text_offset),
                Encoding::PngRawProfile {
                    compressed,
                    text_offset: 0,
                },
            ),
            encoding => (0, encoding),
        };
        let from = range.start.saturating_add(skip).min(end);
        if !encoding.fits(end.saturating_sub(from), max) {
            return Err(crate::error::Error::LimitExceeded(
                crate::diagnostic::Limit::Metadata,
            ));
        }
        Ok(Some((from..end, encoding)))
    }
}

impl Encoding {
    /// Whether a payload stored this way in `stored` bytes is no more than a
    /// block of at most `max` bytes takes: the block itself when stored as is;
    /// as a raw profile, its text (past the chunk's keyword) at two characters
    /// a byte, plus line breaks and the profile's header. A compressed payload
    /// is capped by its decoded output instead.
    const fn fits(self, stored: u64, max: usize) -> bool {
        let max = max as u64;
        match self {
            Encoding::Raw => stored <= max,
            #[cfg(feature = "png")]
            Encoding::PngRawProfile { text_offset, .. } => {
                let text = stored.saturating_sub(text_offset as u64);
                text <= super::png::raw_profile_text_cap(max as usize) as u64
            }
            #[cfg(feature = "jxl")]
            Encoding::Brotli => true,
        }
    }

    /// Whether this build can decode a payload stored this way.
    const fn decodable(self) -> bool {
        match self {
            Encoding::Raw => true,
            #[cfg(feature = "jxl")]
            Encoding::Brotli => cfg!(feature = "jxl-brob"),
            #[cfg(feature = "png")]
            Encoding::PngRawProfile { .. } => cfg!(feature = "png-legacy"),
        }
    }

    /// Turns a payload stored this way into a TIFF block: decodes PNG raw profiles and
    /// strips an `Exif\0\0` header that some writers add. Also returns where
    /// the TIFF block starts within the payload, or `None` if the block was
    /// decoded and so has no position in the file.
    #[cfg_attr(
        not(any(feature = "jxl", feature = "png-legacy")),
        allow(
            unused_variables,
            reason = "only compressed or hex-encoded payloads are decoded under a limit"
        )
    )]
    fn decode<'a>(
        self,
        payload: alloc::borrow::Cow<'a, [u8]>,
        limit: usize,
        diagnostics: &mut Diagnostics,
    ) -> Result<(alloc::borrow::Cow<'a, [u8]>, Option<u64>)> {
        use alloc::borrow::Cow;

        let decoded = self != Encoding::Raw;
        let payload = match self {
            Encoding::Raw => payload,
            #[cfg(feature = "jxl")]
            Encoding::Brotli => {
                let len = u64::try_from(payload.len()).unwrap_or(u64::MAX);
                Cow::Owned(super::jxl::decode_brob(
                    &mut super::Slice(&payload),
                    0..len,
                    limit,
                )?)
            }
            #[cfg(feature = "png")]
            Encoding::PngRawProfile {
                compressed,
                text_offset,
            } => {
                #[cfg(feature = "png-legacy")]
                {
                    let text = payload
                        .get(usize::try_from(text_offset).unwrap_or(usize::MAX)..)
                        .unwrap_or_default();
                    Cow::Owned(super::png::decode_raw_profile(text, compressed, limit)?)
                }
                #[cfg(not(feature = "png-legacy"))]
                {
                    let _ = (compressed, text_offset);
                    return Err(crate::error::Error::Unsupported {
                        what: "legacy PNG Exif text chunk (enable the `png-legacy` feature)",
                    });
                }
            }
        };
        // **quirk:** some PNG and WebP writers keep JPEG's `Exif\0\0` header.
        let position = |skipped: u64| (!decoded).then_some(skipped);
        if let Some(rest) = payload.strip_prefix(b"Exif\0\0") {
            diagnostics.push(Diagnostic::new(DiagnosticKind::NonStandardExifHeader));
            let stripped = match payload {
                Cow::Borrowed(all) => Cow::Borrowed(all.get(6..).unwrap_or_default()),
                Cow::Owned(_) => Cow::Owned(rest.to_vec()),
            };
            return Ok((stripped, position(6)));
        }
        Ok((payload, position(0)))
    }
}
