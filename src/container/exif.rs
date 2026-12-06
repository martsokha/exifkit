//! A file's Exif block: reading its located payload and turning it into a
//! TIFF block, decoding compressed or hex-encoded payloads under a cap.

#[cfg(feature = "jxl-brob")]
use core::ops::Range;

#[cfg(feature = "std")]
use super::Stream;
use super::{Encoding, Input, Located, Slice, locate_in};
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::Result;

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
/// decode, and [`Error::LimitExceeded`](crate::Error::LimitExceeded) for one that decodes to more than
/// [`Limits::max_metadata`](field@crate::Limits::max_metadata)'s default.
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
/// As [`exif`], plus [`Error::Io`](crate::Error::Io), and [`Error::LimitExceeded`](crate::Error::LimitExceeded) for a
/// block stored over [`Limits::max_metadata`](field@crate::Limits::max_metadata)'s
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

/// Most bytes a decoded metadata block may inflate to where no
/// [`Limits`](crate::Limits) are passed in (`xmp`, `icc_profile`, sizing a
/// JPEG XL Exif box): [`Limits::max_metadata`](field@crate::Limits::max_metadata)'s default.
#[cfg(feature = "jxl")]
pub(crate) const METADATA_LIMIT: usize = crate::Limits::DEFAULT.max_metadata;

/// Decodes a Brotli-compressed JPEG XL Exif payload straight from `range` of
/// `input`: the compressed data is streamed into the decompressor, never held
/// whole. Returns the TIFF block.
#[cfg(feature = "jxl-brob")]
pub(crate) fn decode_brob(
    input: &mut impl Input,
    range: Range<u64>,
    limit: usize,
) -> Result<alloc::vec::Vec<u8>> {
    super::jxl::decode_brob(input, range, limit)
}

/// Reads the located Exif payload of `input` and turns it into a TIFF block.
/// Also returns where the block starts in the file, or `None` if it was
/// decoded and so has no position there. A payload cut short by the end of
/// the file is read as far as it goes.
///
/// Memory stays bounded by the metadata: a payload this build cannot decode
/// fails before it is read, a compressed one is decompressed as it is read,
/// its output capped by `limit`, and any other is refused if it is stored
/// over `max_stored` bytes.
pub(crate) fn read_tiff(
    input: &mut impl Input,
    located: &Located,
    limit: usize,
    max_stored: usize,
    diagnostics: &mut Diagnostics,
) -> Result<Option<(alloc::vec::Vec<u8>, Option<u64>)>> {
    let Some(range) = located.exif.clone() else {
        return Ok(None);
    };
    if !decodable(located.encoding) {
        // Fails with the reason (a disabled feature), before reading.
        tiff_payload(
            alloc::borrow::Cow::Borrowed(&[]),
            located.encoding,
            0,
            diagnostics,
        )?;
    }
    #[cfg(feature = "jxl-brob")]
    if located.encoding == Encoding::Brotli {
        return Ok(Some((decode_brob(input, range, limit)?, None)));
    }
    let end = input.len()?.map_or(range.end, |len| range.end.min(len));
    if usize::try_from(end.saturating_sub(range.start)).map_or(true, |len| len > max_stored) {
        return Err(crate::error::Error::LimitExceeded(
            crate::diagnostic::Limit::Metadata,
        ));
    }
    let payload = super::read_range(input, range.start..end)?;
    let (tiff, start) = tiff_payload(
        alloc::borrow::Cow::Owned(payload),
        located.encoding,
        limit,
        diagnostics,
    )?;
    let start = start.map(|start| range.start.saturating_add(start));
    Ok(Some((tiff.into_owned(), start)))
}

/// Whether this build can decode a payload stored this way.
pub(crate) const fn decodable(encoding: Encoding) -> bool {
    match encoding {
        Encoding::Raw => true,
        #[cfg(feature = "jxl")]
        Encoding::Brotli => cfg!(feature = "jxl-brob"),
        #[cfg(feature = "png")]
        Encoding::PngRawProfile { .. } => cfg!(feature = "png-legacy"),
    }
}

/// Turns a located payload into a TIFF block: decodes PNG raw profiles and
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
pub(crate) fn tiff_payload<'a>(
    payload: alloc::borrow::Cow<'a, [u8]>,
    encoding: Encoding,
    limit: usize,
    diagnostics: &mut Diagnostics,
) -> Result<(alloc::borrow::Cow<'a, [u8]>, Option<u64>)> {
    use alloc::borrow::Cow;

    let decoded = encoding != Encoding::Raw;
    let payload = match encoding {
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
