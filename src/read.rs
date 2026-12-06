//! Reading Exif from image files held in memory or streamed from disk.

use crate::container::{self, Slice};
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::model::{Exif, check_strict};

/// What precedes the TIFF structure of an Exif block in a JPEG APP1 segment.
const EXIF_HEADER: &[u8; 6] = b"Exif\0\0";

/// Reads Exif data from image files, or from bare Exif blocks.
///
/// It reads JPEG, TIFF, PNG, WebP and JPEG XL files, detecting the format,
/// and bare Exif blocks. It finds the Exif block in the file and
/// decodes it into an [`Exif`]. Problems that do not stop it are returned as
/// [`Diagnostics`] beside a partial result. Configure it once and read any
/// number of files with it.
///
/// ```no_run
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use exifkit::ExifReader;
/// use exifkit::tag::Tag;
///
/// let reader = ExifReader::new().strict(true);
/// let (exif, diagnostics) = reader.read(&std::fs::read("photo.jpg")?)?;
/// let artist: Option<String> = exif.get(Tag::ARTIST)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExifReader {
    pub(crate) strict: bool,
    pub(crate) limits: Limits,
    pub(crate) load_thumbnail: bool,
    pub(crate) scan_image_data: bool,
}

impl ExifReader {
    /// A lenient reader with the default limits, which loads the thumbnail
    /// and searches a JPEG's image data for Exif too.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            strict: false,
            limits: Limits::DEFAULT,
            load_thumbnail: true,
            scan_image_data: true,
        }
    }

    /// Fail on the first diagnostic of
    /// [`Severity::Error`](crate::diagnostic::Severity::Error) instead of
    /// returning a partial result. Default: `false`.
    #[must_use]
    pub const fn strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    /// The resource caps. Default: [`Limits::DEFAULT`].
    #[must_use]
    pub const fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Extract the IFD1 JPEG thumbnail. Default: `true`.
    #[must_use]
    pub const fn load_thumbnail(mut self, load: bool) -> Self {
        self.load_thumbnail = load;
        self
    }

    /// Look for a JPEG's Exif segment past the start of the image data, up
    /// to EOI. Default: `true`.
    ///
    /// Metadata usually comes before the scan, but an Exif APP1 segment may
    /// also follow it (or sit between the scans of a progressive JPEG), and
    /// other readers find it there. Such a segment is reported as
    /// [`DiagnosticKind::ExifAfterImageData`](crate::diagnostic::DiagnosticKind::ExifAfterImageData),
    /// and read if the file has no Exif before the scan.
    ///
    /// Finding it means reading the whole file. Set this to `false` to read
    /// only the marker headers before the scan, which keeps
    /// [`ExifReader::read_from`] fast on large files but misses such a
    /// segment. Other formats ignore it.
    #[must_use]
    pub const fn scan_image_data(mut self, scan: bool) -> Self {
        self.scan_image_data = scan;
        self
    }

    /// Reads the Exif data of an image file held in memory, or of a bare
    /// Exif block: the TIFF structure, with or without the `Exif\0\0` it
    /// starts with in a JPEG.
    ///
    /// Offsets in diagnostics are relative to the start of `data`, or of
    /// the block after `Exif\0\0`.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownFormat`] or [`Error::Unsupported`] for a file this
    /// build cannot read, [`Error::NoExif`] if it has no Exif data,
    /// [`Error::InvalidHeader`] for a block whose TIFF header is invalid, or
    /// in strict mode the first diagnostic of
    /// [`Severity::Error`](crate::diagnostic::Severity::Error).
    pub fn read(&self, data: &[u8]) -> Result<(Exif, Diagnostics)> {
        // A bare Exif block, or a TIFF file, which is one: decoded as it is.
        if let Some(block) = data.strip_prefix(EXIF_HEADER) {
            return self.decode(block);
        }
        if container::detect(data) == Some(container::Format::Tiff) {
            return self.decode(data);
        }
        self.read_file(&mut Slice(data))
    }

    /// Reads the Exif data of an image file from a stream, reading only
    /// the parts that hold metadata. A TIFF or TIFF-based raw file is walked
    /// in place: its IFDs, values and thumbnail are read on demand (through
    /// a small page cache), never its image data.
    ///
    /// A JPEG is read to its end by default, to find an Exif segment placed
    /// after the image data; [`ExifReader::scan_image_data`] turns that
    /// off, so only the marker headers before the scan are read.
    ///
    /// # Errors
    ///
    /// As [`ExifReader::read`], plus [`Error::Io`].
    #[cfg(feature = "std")]
    pub fn read_from<R: std::io::Read + std::io::Seek>(
        &self,
        reader: R,
    ) -> Result<(Exif, Diagnostics)> {
        let mut stream = container::Stream(reader);
        // A bare Exif block, or a TIFF file, which is one: walked in place,
        // reading only the IFDs, values and thumbnail, never the image data.
        let mut head = [0u8; container::DETECT_LEN];
        let read = container::Input::read_at(&mut stream, 0, &mut head)?;
        if read && head.starts_with(EXIF_HEADER) {
            return self.read_block(&mut container::Skip::new(stream, 6));
        }
        if read && container::detect(&head) == Some(container::Format::Tiff) {
            return self.read_block(&mut stream);
        }
        self.read_file(&mut stream)
    }
}

impl ExifReader {
    /// Reads the Exif data of a file that keeps it in a container: finds
    /// the payload, reads only it, and decodes it. Both entry points take
    /// this path, so they agree.
    fn read_file(&self, input: &mut impl container::Input) -> Result<(Exif, Diagnostics)> {
        let mut diagnostics = Diagnostics::default();
        let located = container::locate_in(input, &mut diagnostics, self.scan_image_data)?;
        let file_len = input.len()?.and_then(|len| usize::try_from(len).ok());
        let limit = self.limits.metadata_budget(file_len.unwrap_or(usize::MAX));
        let (tiff, start) =
            container::read_tiff(input, &located, limit, usize::MAX, &mut diagnostics)?
                .ok_or(Error::NoExif)?;
        let (exif, mut more) = Exif::from_tiff_lenient(&tiff, self)?;
        // IFD offsets are relative to the TIFF block; report them relative to
        // the file, like container offsets (a decoded block has no position).
        if let Some(start) = start {
            more.rebase(start);
        }
        diagnostics.extend(more);
        check_strict(&diagnostics, self)?;
        Ok((exif, diagnostics))
    }

    /// Decodes a TIFF structure held in memory.
    fn decode(&self, block: &[u8]) -> Result<(Exif, Diagnostics)> {
        let (exif, diagnostics) = Exif::from_tiff_lenient(block, self)?;
        check_strict(&diagnostics, self)?;
        Ok((exif, diagnostics))
    }

    /// Reads a TIFF structure in place, through a page cache: its IFDs,
    /// values and thumbnail are read on demand, never its image data.
    #[cfg(feature = "std")]
    fn read_block(&self, input: &mut impl container::Input) -> Result<(Exif, Diagnostics)> {
        let len = input.len()?.unwrap_or(0);
        let paged = crate::tiff::Paged::new(input, len);
        let header = crate::tiff::Header::parse(&paged.header()?)?;
        let view = crate::tiff::View::paged(&paged, header.byte_order);
        let (exif, diagnostics) = Exif::from_reader(view, header.ifd0_offset, self);
        if let Some(err) = paged.take_error() {
            return Err(err);
        }
        check_strict(&diagnostics, self)?;
        Ok((exif, diagnostics))
    }
}

impl Default for ExifReader {
    fn default() -> Self {
        Self::new()
    }
}

// The tests build JPEG files, and JPEG XL files read as streams.
#[cfg(test)]
#[cfg(any(
    feature = "jpeg",
    feature = "tiff",
    all(feature = "jxl", feature = "std")
))]
mod tests {
    #[cfg(any(feature = "jpeg", feature = "jxl"))]
    use alloc::vec::Vec;

    use super::*;
    #[cfg(feature = "jpeg")]
    use crate::diagnostic::DiagnosticKind;
    #[cfg(all(feature = "jpeg", feature = "png", feature = "webp", feature = "tiff"))]
    use crate::tag::Tag;

    /// A TIFF block with IFD0 = { Orientation = 6 }.
    #[cfg(any(feature = "jpeg", feature = "tiff"))]
    const TIFF: &[u8] = &[
        b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
    ];

    #[cfg(feature = "jpeg")]
    fn jpeg_with(app1: &[u8]) -> Vec<u8> {
        let mut out = alloc::vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
        out.extend_from_slice(app1);
        out.extend_from_slice(&[0xFF, 0xDA, 0, 2, 0xFF, 0xD9]);
        out
    }

    #[test]
    #[cfg(all(feature = "jpeg", feature = "png", feature = "webp", feature = "tiff"))]
    fn reads_every_container() {
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(TIFF);
        let jpeg = jpeg_with(&app1);

        let mut webp = b"RIFF\0\0\0\0WEBPEXIF".to_vec();
        webp.extend_from_slice(&u32::try_from(TIFF.len()).unwrap().to_le_bytes());
        webp.extend_from_slice(TIFF);
        let riff_len = u32::try_from(webp.len() - 8).unwrap();
        webp[4..8].copy_from_slice(&riff_len.to_le_bytes());

        for data in [&jpeg[..], TIFF, &webp] {
            let (exif, diagnostics) = ExifReader::new().read(data).unwrap();
            assert_eq!(exif.get::<u16>(Tag::ORIENTATION), Ok(Some(6)));
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            #[cfg(feature = "std")]
            assert_eq!(
                ExifReader::new()
                    .read_from(std::io::Cursor::new(data))
                    .unwrap(),
                (exif, diagnostics)
            );
        }
    }

    #[test]
    #[cfg(feature = "jpeg")]
    fn exif_after_the_scan_is_read_and_removed() {
        // SOI, a scan with entropy data, then the Exif APP1, then EOI.
        let mut data = alloc::vec![0xFF, 0xD8, 0xFF, 0xDA, 0, 2, 0x12, 0xFF, 0x00, 0x34];
        data.extend_from_slice(&jpeg_with(&[b"Exif\0\0", TIFF].concat())[2..]);
        let (exif, diagnostics) = ExifReader::new().read(&data).unwrap();
        assert_eq!(exif.get::<u16>(crate::tag::Tag::ORIENTATION), Ok(Some(6)));
        assert!(diagnostics.contains(DiagnosticKind::ExifAfterImageData));
        let fast = ExifReader::new().scan_image_data(false);
        assert!(matches!(fast.read(&data), Err(Error::NoExif)));
        #[cfg(feature = "std")]
        {
            let cursor = || std::io::Cursor::new(&data);
            assert_eq!(
                ExifReader::new().read_from(cursor()).unwrap(),
                (exif, diagnostics)
            );
            assert!(matches!(fast.read_from(cursor()), Err(Error::NoExif)));
        }
        let stripped = crate::container::remove_exif(&data).unwrap();
        assert!(matches!(
            ExifReader::new().read(&stripped),
            Err(Error::NoExif)
        ));
    }

    #[test]
    #[cfg(feature = "tiff")]
    fn reads_a_bare_block_with_or_without_its_jpeg_header() {
        let prefixed = [b"Exif\0\0", TIFF].concat();
        let (exif, diagnostics) = ExifReader::new().read(TIFF).unwrap();
        assert_eq!(exif.get::<u16>(crate::tag::Tag::ORIENTATION), Ok(Some(6)));
        assert!(diagnostics.is_empty());
        assert_eq!(
            ExifReader::new().read(&prefixed).unwrap(),
            (exif.clone(), diagnostics.clone())
        );
        #[cfg(feature = "std")]
        for block in [TIFF, &prefixed[..]] {
            assert_eq!(
                ExifReader::new()
                    .read_from(std::io::Cursor::new(block))
                    .unwrap(),
                (exif.clone(), diagnostics.clone())
            );
        }
        // Offsets are relative to the block, after its header.
        let mut broken = TIFF.to_vec();
        broken[10..22].copy_from_slice(&[0x0F, 0x01, 2, 0, 100, 0, 0, 0, 0x10, 0x27, 0, 0]);
        let offset = |data: &[u8]| {
            let (_, d) = ExifReader::new().read(data).unwrap();
            d.iter().next().and_then(|d| d.offset)
        };
        assert_eq!(offset(&broken), Some(10_000));
        assert_eq!(offset(&[b"Exif\0\0", &broken[..]].concat()), Some(10_000));
        assert!(matches!(
            ExifReader::new().read(b"Exif\0\0junk"),
            Err(Error::InvalidHeader)
        ));
    }

    #[test]
    #[cfg(feature = "jpeg")]
    fn container_exif_is_the_block_the_reader_decodes() {
        let mut app1 = EXIF_HEADER.to_vec();
        app1.extend_from_slice(TIFF);
        let jpeg = jpeg_with(&app1);
        let block = container::exif(&jpeg).unwrap().unwrap();
        assert!(matches!(block, alloc::borrow::Cow::Borrowed(_)));
        assert_eq!(&*block, TIFF);
        assert_eq!(
            ExifReader::new().read(&block).unwrap().0,
            ExifReader::new().read(&jpeg).unwrap().0
        );
        #[cfg(feature = "std")]
        assert_eq!(
            container::exif_from(std::io::Cursor::new(&jpeg))
                .unwrap()
                .as_deref(),
            Some(TIFF)
        );
        assert_eq!(container::exif(&jpeg_with(b"")).ok().flatten(), None);
    }

    #[test]
    #[cfg(feature = "jpeg")]
    fn no_exif_and_unknown_format() {
        let jfif = [
            0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xDA, 0, 2, 0xFF, 0xD9,
        ];
        assert!(matches!(ExifReader::new().read(&jfif), Err(Error::NoExif)));
        assert!(matches!(
            ExifReader::new().read(b"GIF89a\0\0\0\0\0\0"),
            Err(Error::UnknownFormat)
        ));
        assert!(matches!(
            ExifReader::new().read(b""),
            Err(Error::UnknownFormat)
        ));
    }

    #[test]
    #[cfg(feature = "jpeg")]
    fn ifd_offsets_are_file_relative() {
        // Replace Orientation with a Make (ASCII) whose 100 bytes would sit
        // at TIFF offset 10_000, far out of bounds.
        let mut tiff = TIFF.to_vec();
        tiff[10..22].copy_from_slice(&[0x0F, 0x01, 2, 0, 100, 0, 0, 0, 0x10, 0x27, 0, 0]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let jpeg = jpeg_with(&app1);
        let tiff_start: u64 = 2 + 4 + 6; // SOI, APP1 marker and length, "Exif\0\0"
        let (_, from_tiff) = ExifReader::new().read(&tiff).unwrap();
        let (_, from_file) = ExifReader::new().read(&jpeg).unwrap();
        let first = |d: &Diagnostics| d.iter().next().and_then(|d| d.offset);
        assert_eq!(first(&from_tiff), Some(10_000));
        assert_eq!(first(&from_file), Some(10_000 + tiff_start));
        let strict = ExifReader::new().strict(true).read(&jpeg);
        assert!(
            matches!(strict, Err(Error::Malformed { offset, .. }) if offset == 10_000 + tiff_start)
        );
    }

    #[test]
    #[cfg(feature = "jpeg")]
    fn container_diagnostics_reach_strict_mode() {
        // APP1 declares more bytes than the file has.
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(TIFF);
        let mut data = jpeg_with(&app1);
        data.truncate(4 + 2 + app1.len() - 1);
        let (_, diagnostics) = ExifReader::new().read(&data).unwrap();
        assert!(diagnostics.contains(DiagnosticKind::TruncatedContainer));
        let strict = ExifReader::new().strict(true).read(&data);
        assert!(matches!(strict, Err(Error::Malformed { .. })));
    }

    /// A JPEG XL container whose Exif is a `brob` box: `brotli -q 11` of a
    /// zero offset and an empty little-endian TIFF block.
    #[cfg(all(feature = "jxl", feature = "std"))]
    fn jxl_with_brob() -> Vec<u8> {
        let mut out = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ".to_vec();
        let compressed: &[u8] = &[
            0xa1, 0x88, 0x00, 0xc0, 0x3f, 0x0d, 0x90, 0xa4, 0x82, 0x30, 0x0c, 0x0a, 0x04, 0x80,
            0xba, 0x01,
        ];
        out.extend_from_slice(&u32::try_from(12 + compressed.len()).unwrap().to_be_bytes());
        out.extend_from_slice(b"brobExif");
        out.extend_from_slice(compressed);
        out.extend_from_slice(b"\0\0\0\x0Ajxlc\xFF\x0A");
        out
    }

    #[test]
    #[cfg(all(feature = "jxl-brob", feature = "std"))]
    fn streamed_brotli_exif_reads_as_in_memory() {
        let data = jxl_with_brob();
        let (in_memory, _) = ExifReader::new().read(&data).unwrap();
        let (streamed, _) = ExifReader::new()
            .read_from(std::io::Cursor::new(&data))
            .unwrap();
        assert_eq!(streamed, in_memory);
        // `max_metadata` bounds the decompressed block on both paths.
        let tight = ExifReader::new().limits(crate::Limits {
            max_metadata: 8,
            ..crate::Limits::DEFAULT
        });
        assert!(matches!(tight.read(&data), Err(Error::LimitExceeded(_))));
        assert!(matches!(
            tight.read_from(std::io::Cursor::new(&data)),
            Err(Error::LimitExceeded(_))
        ));
    }

    #[test]
    #[cfg(all(feature = "jxl-brob", feature = "std"))]
    fn corrupt_brotli_errors_agree_on_both_paths() {
        use alloc::string::ToString;

        // Found by fuzzing: both paths must report the same file offset.
        let mut data = jxl_with_brob();
        let at = data.windows(8).position(|w| w == b"brobExif").unwrap() + 8;
        data[at..at + 4].copy_from_slice(b"junk");
        let in_memory = ExifReader::new().read(&data).unwrap_err().to_string();
        let streamed = ExifReader::new()
            .read_from(std::io::Cursor::new(&data))
            .unwrap_err()
            .to_string();
        assert_eq!(in_memory, streamed);
        assert!(
            in_memory.contains(&alloc::format!("offset {at}")),
            "{in_memory}"
        );
    }

    #[test]
    #[cfg(all(feature = "jxl", feature = "std", not(feature = "jxl-brob")))]
    fn undecodable_exif_fails_before_reading_it() {
        let data = jxl_with_brob();
        assert!(matches!(
            ExifReader::new().read_from(std::io::Cursor::new(&data)),
            Err(Error::Unsupported { .. })
        ));
    }
}
