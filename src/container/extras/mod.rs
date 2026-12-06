//! The other metadata a file carries beside Exif: the raw XMP packet and the
//! ICC profile. Read only; writing Exif never touches them.
//!
//! Each format's walk finds where the payload is stored (a [`Payload`]),
//! through [`Input`], so the same walk serves a byte slice (which can then
//! borrow the payload) and a stream (which reads only the payload).
//!
//! [`Payload`]: payload::Payload
//! [`Input`]: super::Input

#[cfg(feature = "container")]
pub(crate) mod payload;

use alloc::borrow::Cow;

use super::dispatch::dispatch;
use super::{Format, Slice};
use crate::error::Result;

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
/// [`Error::UnknownFormat`](crate::Error::UnknownFormat), [`Error::Unsupported`](crate::Error::Unsupported) (HEIF, a disabled
/// feature, or compressed PNG XMP without `inflate`), or
/// [`Error::Malformed`](crate::Error::Malformed) if the container cannot be walked.
pub fn xmp(data: &[u8]) -> Result<Option<Cow<'_, [u8]>>> {
    let mut input = Slice(data);
    let format = Format::of(&mut input)?;
    dispatch!(format, C => {
        let found = C::xmp(&mut input)?;
        payload::from_slice(data, found)
    })
}

/// [`xmp`], read from a stream: only the walk and the packet are read.
///
/// # Errors
///
/// As [`xmp`], plus [`Error::Io`](crate::Error::Io), and [`Error::LimitExceeded`](crate::Error::LimitExceeded) for a
/// packet over [`Limits::max_metadata`](crate::codec::Limits::max_metadata)'s
/// default.
#[cfg(feature = "std")]
pub fn xmp_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    let mut input = super::Stream(reader);
    let format = Format::of(&mut input)?;
    dispatch!(format, C => {
        let found = C::xmp(&mut input)?;
        payload::from_input(&mut input, found)
    })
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
/// As [`xmp`], plus [`Error::Malformed`](crate::Error::Malformed) for JPEG profile segments that
/// are missing or inconsistent, and [`Error::Unsupported`](crate::Error::Unsupported) for a JPEG XL
/// file (its color encoding is in the codestream) or a PNG profile without
/// the `inflate` feature.
pub fn icc_profile(data: &[u8]) -> Result<Option<Cow<'_, [u8]>>> {
    let mut input = Slice(data);
    let format = Format::of(&mut input)?;
    dispatch!(format, C => {
        let found = C::icc(&mut input)?;
        payload::from_slice(data, found)
    })
}

/// [`icc_profile`], read from a stream: only the walk and the profile are
/// read.
///
/// # Errors
///
/// As [`icc_profile`], plus [`Error::Io`](crate::Error::Io), and [`Error::LimitExceeded`](crate::Error::LimitExceeded) for
/// a profile over [`Limits::max_metadata`](crate::codec::Limits::max_metadata)'s
/// default.
#[cfg(feature = "std")]
pub fn icc_profile_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    let mut input = super::Stream(reader);
    let format = Format::of(&mut input)?;
    dispatch!(format, C => {
        let found = C::icc(&mut input)?;
        payload::from_input(&mut input, found)
    })
}

#[cfg(test)]
#[cfg(feature = "tiff")]
mod tests {
    use super::*;
    use crate::error::Error;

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
