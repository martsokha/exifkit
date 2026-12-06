//! The other metadata a file carries beside Exif: the raw XMP packet and the
//! ICC profile. Read only; writing Exif never touches them.
//!
//! Each format finds where the payload sits ([`Payload`]) by walking the
//! file through [`Input`], so the same code serves a byte slice (which can
//! then borrow the payload) and a stream (which reads only the payload).

use alloc::borrow::Cow;
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
use alloc::vec::Vec;
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
use core::ops::Range;

use super::{Format, Input, Slice};
use crate::error::{Error, Result};

/// Most bytes a metadata payload may decode to: [`Limits::max_metadata`]'s
/// default.
///
/// [`Limits::max_metadata`]: crate::options::Limits::max_metadata
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
const LIMIT: usize = crate::options::Limits::DEFAULT.max_metadata;

/// Where a metadata payload sits in a file, and how it is stored.
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
pub(super) enum Payload {
    /// One range, stored as is.
    Raw(Range<u64>),
    /// Ranges to join in order: the JPEG ICC profile's segments.
    #[cfg(feature = "jpeg")]
    Joined(Vec<Range<u64>>),
    /// One zlib-compressed range. `what` names it for the error when this
    /// build cannot inflate it.
    #[cfg(feature = "png")]
    Zlib {
        range: Range<u64>,
        what: &'static str,
    },
    /// One Brotli-compressed range: a JPEG XL `brob` box.
    #[cfg(feature = "jxl")]
    Brotli(Range<u64>),
    /// A PNG legacy hex raw profile, zlib-compressed or not.
    #[cfg(feature = "png-legacy")]
    RawProfile { range: Range<u64>, compressed: bool },
}

/// The XMP packet of a JPEG, TIFF, PNG or WebP file, as stored.
///
/// These are the bytes of the XML, which exifkit does not parse. Returns
/// `None` if there is none.
///
/// Where it is read from: the JPEG APP1 XMP segment (the standard packet;
/// Extended XMP segments are not merged in), TIFF tag 0x02BC in IFD0, the
/// PNG `iTXt` chunk `XML:com.adobe.xmp`, or the WebP `XMP ` chunk. Writing
/// Exif never touches it.
///
/// XMP often repeats Exif fields (`exif:` and `tiff:` properties). After
/// editing Exif, the two may disagree; which one wins is up to the reader.
///
/// # Errors
///
/// [`Error::UnknownFormat`], [`Error::Unsupported`] (HEIF, a disabled
/// feature, or compressed PNG XMP without `inflate`), or
/// [`Error::Malformed`] if the container cannot be walked.
pub fn xmp(data: &[u8]) -> Result<Option<Cow<'_, [u8]>>> {
    let payload = find_xmp(&mut Slice(data))?;
    from_slice(data, payload)
}

/// [`xmp`], read from a stream: only the walk and the packet are read.
///
/// # Errors
///
/// As [`xmp`], plus [`Error::Io`], and [`Error::LimitExceeded`] for a
/// packet over [`Limits::max_metadata`](crate::options::Limits::max_metadata)'s
/// default.
#[cfg(feature = "std")]
pub fn xmp_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    let mut input = super::Stream(reader);
    let payload = find_xmp(&mut input)?;
    from_input(&mut input, payload)
}

/// The ICC color profile of a JPEG, TIFF, PNG or WebP file, as stored.
///
/// Returns `None` if there is none.
///
/// Where it is read from: the JPEG APP2 `ICC_PROFILE` segments (joined in
/// sequence order), TIFF tag 0x8773 in IFD0, the PNG `iCCP` chunk
/// (inflated, so it needs the `inflate` feature), or the WebP `ICCP` chunk.
/// Writing Exif never touches it.
///
/// # Errors
///
/// As [`xmp`], plus [`Error::Malformed`] for JPEG profile segments that
/// are missing or inconsistent, and [`Error::Unsupported`] for a JPEG XL
/// file (its color encoding is in the codestream) or a PNG profile without
/// the `inflate` feature.
pub fn icc_profile(data: &[u8]) -> Result<Option<Cow<'_, [u8]>>> {
    let payload = find_icc(&mut Slice(data))?;
    from_slice(data, payload)
}

/// [`icc_profile`], read from a stream: only the walk and the profile are
/// read.
///
/// # Errors
///
/// As [`icc_profile`], plus [`Error::Io`], and [`Error::LimitExceeded`] for
/// a profile over [`Limits::max_metadata`](crate::options::Limits::max_metadata)'s
/// default.
#[cfg(feature = "std")]
pub fn icc_profile_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    let mut input = super::Stream(reader);
    let payload = find_icc(&mut input)?;
    from_input(&mut input, payload)
}

/// Where the XMP packet of any [`Input`] is.
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
fn find_xmp(input: &mut impl Input) -> Result<Option<Payload>> {
    let format = Format::of(input)?;
    match format {
        #[cfg(feature = "jpeg")]
        Format::Jpeg => with_len(input, super::jpeg::xmp),
        #[cfg(feature = "tiff")]
        Format::Tiff => tiff_tag(input, crate::tag::Tag::XML_PACKET.id()),
        #[cfg(feature = "png")]
        Format::Png => with_len(input, super::png::xmp),
        #[cfg(feature = "webp")]
        Format::WebP => with_len(input, |input, len| {
            Ok(super::webp::chunk_range(input, len, b"XMP ")?.map(Payload::Raw))
        }),
        #[cfg(feature = "jxl")]
        Format::Jxl => with_len(input, super::jxl::xmp),
        format => Err(unreadable(format)),
    }
}

/// Where the ICC profile of any [`Input`] is.
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
fn find_icc(input: &mut impl Input) -> Result<Option<Payload>> {
    let format = Format::of(input)?;
    match format {
        #[cfg(feature = "jpeg")]
        Format::Jpeg => with_len(input, super::jpeg::icc),
        #[cfg(feature = "tiff")]
        Format::Tiff => tiff_tag(input, crate::tag::Tag::INTER_COLOR_PROFILE.id()),
        #[cfg(feature = "png")]
        Format::Png => with_len(input, super::png::icc),
        #[cfg(feature = "webp")]
        Format::WebP => with_len(input, |input, len| {
            Ok(super::webp::chunk_range(input, len, b"ICCP")?.map(Payload::Raw))
        }),
        // JPEG XL keeps its color encoding in the codestream header, which
        // would need a codestream decoder to reach.
        Format::Jxl => Err(Error::Unsupported {
            what: "the ICC profile of a JPEG XL file (it is in the codestream)",
        }),
        format => Err(unreadable(format)),
    }
}

/// With no container feature, nothing can be found.
#[cfg(not(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
)))]
fn find_xmp(input: &mut impl Input) -> Result<Option<core::convert::Infallible>> {
    Err(unreadable(Format::of(input)?))
}

/// With no container feature, nothing can be found.
#[cfg(not(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
)))]
fn find_icc(input: &mut impl Input) -> Result<Option<core::convert::Infallible>> {
    Err(unreadable(Format::of(input)?))
}

/// A found payload, borrowed from `data` when it is stored as is.
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
fn from_slice(data: &[u8], payload: Option<Payload>) -> Result<Option<Cow<'_, [u8]>>> {
    let index = |o: u64| usize::try_from(o).unwrap_or(usize::MAX);
    match payload {
        None => Ok(None),
        Some(Payload::Raw(range)) => Ok(data
            .get(index(range.start)..index(range.end))
            .map(Cow::Borrowed)),
        #[allow(unreachable_patterns, reason = "only Raw exists with some features")]
        Some(payload) => decode(&mut Slice(data), payload).map(|bytes| Some(Cow::Owned(bytes))),
    }
}

#[cfg(not(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
)))]
fn from_slice(
    _: &[u8],
    payload: Option<core::convert::Infallible>,
) -> Result<Option<Cow<'_, [u8]>>> {
    Ok(payload.map(|never| match never {}))
}

/// A found payload, read from any [`Input`].
#[cfg(all(
    feature = "std",
    any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "jxl",
        feature = "tiff"
    )
))]
fn from_input(input: &mut impl Input, payload: Option<Payload>) -> Result<Option<Vec<u8>>> {
    payload.map(|payload| decode(input, payload)).transpose()
}

#[cfg(all(
    feature = "std",
    not(any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "jxl",
        feature = "tiff"
    ))
))]
fn from_input(
    _: &mut impl Input,
    payload: Option<core::convert::Infallible>,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    Ok(payload.map(|never| match never {}))
}

/// Reads and decodes a payload, up to [`LIMIT`] bytes.
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
fn decode(input: &mut impl Input, payload: Payload) -> Result<Vec<u8>> {
    match payload {
        Payload::Raw(range) => read(input, range),
        #[cfg(feature = "jpeg")]
        Payload::Joined(ranges) => {
            let total = ranges.iter().fold(0u64, |sum, r| {
                sum.saturating_add(r.end.saturating_sub(r.start))
            });
            check(total)?;
            let mut out = Vec::new();
            for range in ranges {
                out.extend(read(input, range)?);
            }
            Ok(out)
        }
        #[cfg(feature = "png")]
        Payload::Zlib { range, what } => {
            let compressed = read(input, range)?;
            #[cfg(feature = "inflate")]
            {
                let _ = what;
                super::png::inflate(&compressed, LIMIT)
            }
            #[cfg(not(feature = "inflate"))]
            {
                let _ = compressed;
                Err(Error::Unsupported { what })
            }
        }
        #[cfg(feature = "jxl")]
        Payload::Brotli(range) => super::jxl::decompress(input, range, LIMIT),
        #[cfg(feature = "png-legacy")]
        Payload::RawProfile { range, compressed } => {
            let text = read(input, range)?;
            super::png::decode_raw_profile(&text, compressed, LIMIT)
        }
    }
}

/// Reads `range`, refusing more than [`LIMIT`] bytes.
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
fn read(input: &mut impl Input, range: Range<u64>) -> Result<Vec<u8>> {
    check(range.end.saturating_sub(range.start))?;
    super::read_range(input, range)
}

/// Refuses a payload over [`LIMIT`] bytes.
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "jxl",
    feature = "tiff"
))]
fn check(len: u64) -> Result<()> {
    if usize::try_from(len).map_or(true, |len| len > LIMIT) {
        return Err(Error::LimitExceeded(crate::options::Limit::Metadata));
    }
    Ok(())
}

/// Calls `walk` with the input and its length, which every walk needs.
#[cfg(any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl"))]
fn with_len<I: Input, T>(input: &mut I, walk: impl FnOnce(&mut I, u64) -> Result<T>) -> Result<T> {
    let len = input.len()?.ok_or(Error::Unsupported {
        what: "stream of unknown length",
    })?;
    walk(input, len)
}

/// The error for a format whose extras cannot be read.
fn unreadable(format: Format) -> Error {
    Error::Unsupported {
        what: match format {
            Format::Heif => "HEIF is not readable yet",
            _ => "this format (its feature is disabled)",
        },
    }
}

/// Where the value of a tag in IFD0 of a TIFF file is. `None` if the file
/// has no such tag, or its header or IFD0 cannot be read.
#[cfg(feature = "tiff")]
fn tiff_tag(input: &mut impl Input, tag: u16) -> Result<Option<Payload>> {
    use crate::tiff::{Header, Paged, RawIfd, Reader};

    let len = input.len()?.unwrap_or(0);
    let paged = Paged::new(input, len);
    let found = (|| {
        let header = Header::parse(&paged.header().ok()?).ok()?;
        let reader = Reader::paged(&paged, header.byte_order);
        let entry = RawIfd::parse(reader, header.ifd0_offset)?
            .entries()
            .find(|e| e.tag == tag)?;
        let start = u64::from(entry.data_offset().ok()?);
        let end = start.checked_add(u64::from(entry.byte_len().ok()?))?;
        (end <= len).then_some(Payload::Raw(start..end))
    })();
    if let Some(err) = paged.take_error() {
        return Err(err);
    }
    Ok(found)
}

#[cfg(test)]
#[cfg(feature = "tiff")]
mod tests {
    use super::*;

    #[test]
    fn tiff_extras_come_from_ifd0() {
        // IFD0 with XMLPacket (BYTE) and InterColorProfile (UNDEFINED).
        let mut tiff = b"II*\0\x08\0\0\0\x02\0".to_vec();
        tiff.extend_from_slice(&[0xBC, 0x02, 1, 0, 6, 0, 0, 0, 38, 0, 0, 0]);
        tiff.extend_from_slice(&[0x73, 0x87, 7, 0, 5, 0, 0, 0, 44, 0, 0, 0]);
        tiff.extend_from_slice(&[0; 4]);
        tiff.extend_from_slice(b"<x:x/>icc!!");
        assert_eq!(xmp(&tiff).unwrap().as_deref(), Some(&b"<x:x/>"[..]));
        assert_eq!(icc_profile(&tiff).unwrap().as_deref(), Some(&b"icc!!"[..]));
        #[cfg(feature = "std")]
        {
            let stream = || std::io::Cursor::new(&tiff);
            assert_eq!(xmp_from(stream()).unwrap().as_deref(), Some(&b"<x:x/>"[..]));
            assert_eq!(
                icc_profile_from(stream()).unwrap().as_deref(),
                Some(&b"icc!!"[..])
            );
        }
        assert!(matches!(xmp(b"GIF89a"), Err(Error::UnknownFormat)));
    }
}
