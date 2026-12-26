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
use crate::Limits;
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
/// [`Error::UnknownFormat`], [`Error::Unsupported`] (a disabled feature,
/// compressed PNG XMP without `inflate`, a content-encoded HEIF XMP item, or a
/// minimized HEIF file), or [`Error::Malformed`] if the container cannot be
/// walked.
///
/// [`Error::UnknownFormat`]: crate::Error::UnknownFormat
/// [`Error::Unsupported`]: crate::Error::Unsupported
/// [`Error::Malformed`]: crate::Error::Malformed
pub fn xmp(data: &[u8]) -> Result<Option<Cow<'_, [u8]>>> {
    in_slice(data, Extra::Xmp)
}

/// [`xmp`], read from a stream: only the walk and the packet are read.
///
/// # Errors
///
/// As [`xmp`], plus [`Error::Io`], and [`Error::LimitExceeded`] for a packet
/// over [`Limits::max_metadata`]'s default.
///
/// [`Error::Io`]: crate::Error::Io
/// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
/// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
#[cfg(feature = "std")]
pub fn xmp_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    from_stream(reader, Extra::Xmp)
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
/// As [`xmp`], plus [`Error::Malformed`] for JPEG profile segments that are
/// missing or inconsistent, and [`Error::Unsupported`] for a JPEG XL file (its
/// color encoding is in the codestream) or a PNG profile without the `inflate`
/// feature.
///
/// [`Error::Malformed`]: crate::Error::Malformed
/// [`Error::Unsupported`]: crate::Error::Unsupported
pub fn icc_profile(data: &[u8]) -> Result<Option<Cow<'_, [u8]>>> {
    in_slice(data, Extra::Icc)
}

/// [`icc_profile`], read from a stream: only the walk and the profile are
/// read.
///
/// # Errors
///
/// As [`icc_profile`], plus [`Error::Io`], and [`Error::LimitExceeded`] for a
/// profile over [`Limits::max_metadata`]'s default.
///
/// [`Error::Io`]: crate::Error::Io
/// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
/// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
#[cfg(feature = "std")]
pub fn icc_profile_from<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    from_stream(reader, Extra::Icc)
}

/// Which of a file's other metadata to read.
#[derive(Clone, Copy)]
enum Extra {
    Xmp,
    Icc,
}

impl Extra {
    /// Where `container`'s file stores it, if it has one.
    #[cfg(feature = "container")]
    fn find<'a, I: super::Input + 'a>(
        self,
        container: &mut impl super::dispatch::Container<'a, I>,
    ) -> Result<Option<payload::Payload>> {
        match self {
            Self::Xmp => container.xmp(),
            Self::Icc => container.icc(),
        }
    }
}

/// The `extra` payload of the file `data` holds, borrowed where it is
/// stored as is, within the default [`Limits::max_metadata`].
///
/// [`Limits::max_metadata`]: field@Limits::max_metadata
fn in_slice(data: &[u8], extra: Extra) -> Result<Option<Cow<'_, [u8]>>> {
    #[cfg(not(feature = "container"))]
    let _ = extra;
    let mut input = Slice(data);
    let format = Format::of(&mut input)?;
    dispatch!(format, &mut input, Limits::DEFAULT, c => {
        extra.find(&mut c)?.map(|payload| payload.read_slice(data, Limits::DEFAULT.max_metadata)).transpose()
    })
}

/// The `extra` payload of the file `reader` reads, within the default
/// [`Limits::max_metadata`]: only the walk and the payload are read.
///
/// [`Limits::max_metadata`]: field@Limits::max_metadata
#[cfg(feature = "std")]
fn from_stream<R: std::io::Read + std::io::Seek>(
    reader: R,
    extra: Extra,
) -> Result<Option<alloc::vec::Vec<u8>>> {
    #[cfg(not(feature = "container"))]
    let _ = extra;
    let mut input = super::Stream::new(reader);
    let format = Format::of(&mut input)?;
    dispatch!(format, &mut input, Limits::DEFAULT, c => {
        extra.find(&mut c)?.map(|payload| payload.decode(c.input(), Limits::DEFAULT.max_metadata)).transpose()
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
        use crate::test_util::files::tiff::{BYTE, Tiff, UNDEFINED};

        let mut t = Tiff::new();
        let xmp_at = t.blob(b"<x:x/>");
        let icc_at = t.blob(b"icc!!");
        let ifd0 = t.ifd(
            &[(0x02BC, BYTE, 6, xmp_at), (0x8773, UNDEFINED, 5, icc_at)],
            0,
        );
        let tiff = t.root(ifd0);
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

    #[test]
    #[cfg(all(feature = "png", feature = "std", not(feature = "inflate")))]
    fn compressed_png_xmp_is_unsupported_before_it_is_read() {
        use crate::test_util::files::png::{chunk, png};
        use crate::test_util::streams::CountedStream;

        // A compressed XMP iTXt chunk of 1 MiB.
        let mut text = b"XML:com.adobe.xmp\0\x01\0\0\0".to_vec();
        text.resize(1 << 20, 0x55);
        let data = png(&[chunk(b"IHDR", &[0; 13]), chunk(b"iTXt", &text)]);
        let read = std::rc::Rc::new(core::cell::Cell::new(0));
        let stream = CountedStream::sharing(&data, &read);
        assert!(matches!(xmp_from(stream), Err(Error::Unsupported { .. })));
        // The walk reads chunk headers and the iTXt header; the payload is
        // never read.
        assert!(read.get() < text.len() / 4, "read {} bytes", read.get());
    }

    #[test]
    #[cfg(all(feature = "tiff", feature = "std"))]
    fn tiff_read_errors_are_not_absent_metadata() {
        use crate::test_util::streams::FailingStream;

        // The format is detected from the first page; reading IFD0, far
        // past where the stream fails, fails.
        let mut tiff = b"II*\0\0\0\x10\0".to_vec();
        tiff.resize((1 << 20) + 18, 0);
        let failing = || FailingStream::new(&tiff, 4096);
        assert!(matches!(xmp_from(failing()), Err(Error::Io(_))));
        assert!(matches!(icc_profile_from(failing()), Err(Error::Io(_))));
        // A malformed header is no tag, not an error.
        assert_eq!(xmp(b"II*\0\xFF\xFF\xFF\xFF").unwrap(), None);
    }
}
