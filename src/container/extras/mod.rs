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
    dispatch!(format, &mut input, c => {
        let found = c.xmp()?;
        found.map(|payload| payload.read_slice(data)).transpose()
    })
}

/// [`xmp`], read from a stream: only the walk and the packet are read.
///
/// # Errors
///
/// As [`xmp`], plus [`Error::Io`](crate::Error::Io), and [`Error::LimitExceeded`](crate::Error::LimitExceeded) for a
/// packet over [`Limits::max_metadata`](field@crate::Limits::max_metadata)'s
/// default.
#[cfg(feature = "std")]
pub fn xmp_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    let mut input = super::Stream::new(reader);
    let format = Format::of(&mut input)?;
    dispatch!(format, &mut input, c => {
        let found = c.xmp()?;
        found.map(|payload| payload.decode(c.input())).transpose()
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
    dispatch!(format, &mut input, c => {
        let found = c.icc()?;
        found.map(|payload| payload.read_slice(data)).transpose()
    })
}

/// [`icc_profile`], read from a stream: only the walk and the profile are
/// read.
///
/// # Errors
///
/// As [`icc_profile`], plus [`Error::Io`](crate::Error::Io), and [`Error::LimitExceeded`](crate::Error::LimitExceeded) for
/// a profile over [`Limits::max_metadata`](field@crate::Limits::max_metadata)'s
/// default.
#[cfg(feature = "std")]
pub fn icc_profile_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    let mut input = super::Stream::new(reader);
    let format = Format::of(&mut input)?;
    dispatch!(format, &mut input, c => {
        let found = c.icc()?;
        found.map(|payload| payload.decode(c.input())).transpose()
    })
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports, reason = "which tests build depends on the features")]
    use super::*;
    #[allow(unused_imports, reason = "which tests build depends on the features")]
    use crate::error::Error;

    #[test]
    #[cfg(feature = "tiff")]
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

    /// A stream that counts the bytes read from it.
    #[cfg(all(feature = "png", feature = "std", not(feature = "inflate")))]
    struct Counted<'a> {
        inner: std::io::Cursor<&'a [u8]>,
        read: std::rc::Rc<core::cell::Cell<usize>>,
    }

    #[cfg(all(feature = "png", feature = "std", not(feature = "inflate")))]
    impl std::io::Read for Counted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read.set(self.read.get() + n);
            Ok(n)
        }
    }

    #[cfg(all(feature = "png", feature = "std", not(feature = "inflate")))]
    impl std::io::Seek for Counted<'_> {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(to)
        }
    }

    #[test]
    #[cfg(all(feature = "png", feature = "std", not(feature = "inflate")))]
    fn compressed_png_xmp_is_unsupported_before_it_is_read() {
        use crate::container::png::tests::locate::chunk;

        // A compressed XMP iTXt chunk of 1 MiB.
        let mut text = b"XML:com.adobe.xmp\0\x01\0\0\0".to_vec();
        text.resize(1 << 20, 0x55);
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.extend(chunk(b"IHDR", &[0; 13]));
        data.extend(chunk(b"iTXt", &text));
        data.extend(chunk(b"IEND", b""));
        let read = std::rc::Rc::new(core::cell::Cell::new(0));
        let stream = Counted {
            inner: std::io::Cursor::new(&data),
            read: read.clone(),
        };
        assert!(matches!(xmp_from(stream), Err(Error::Unsupported { .. })));
        // The walk reads chunk headers and the iTXt header; the payload is
        // never read.
        assert!(read.get() < text.len() / 4, "read {} bytes", read.get());
    }

    /// A stream whose reads fail after the first.
    #[cfg(all(feature = "tiff", feature = "std"))]
    struct Failing<'a> {
        inner: std::io::Cursor<&'a [u8]>,
        reads: usize,
    }

    #[cfg(all(feature = "tiff", feature = "std"))]
    impl std::io::Read for Failing<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            if self.reads > 1 {
                return Err(std::io::Error::other("disk gone"));
            }
            self.inner.read(buf)
        }
    }

    #[cfg(all(feature = "tiff", feature = "std"))]
    impl std::io::Seek for Failing<'_> {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(to)
        }
    }

    #[test]
    #[cfg(all(feature = "tiff", feature = "std"))]
    fn tiff_read_errors_are_not_absent_metadata() {
        // The format is detected from the first read; reading IFD0, far
        // past what that read holds, fails.
        let mut tiff = b"II*\0\0\0\x10\0".to_vec();
        tiff.resize((1 << 20) + 18, 0);
        let failing = || Failing {
            inner: std::io::Cursor::new(&tiff[..]),
            reads: 0,
        };
        assert!(matches!(xmp_from(failing()), Err(Error::Io(_))));
        assert!(matches!(icc_profile_from(failing()), Err(Error::Io(_))));
        // A malformed header is no tag, not an error.
        assert_eq!(xmp(b"II*\0\xFF\xFF\xFF\xFF").unwrap(), None);
    }
}
