//! Reading Exif from image files held in memory or streamed from disk.

use alloc::borrow::Cow;

use crate::container::{self, Slice};
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::model::{Decoder, Exif, check_strict};

/// Reads the Exif data of JPEG, TIFF, PNG, WebP and JPEG XL files.
///
/// It finds the Exif block in the file, the format being detected, and
/// decodes it with its [`Decoder`]. Problems that do not stop it are
/// returned as [`Diagnostics`] beside a partial result.
///
/// ```no_run
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use exifkit::container::Reader;
/// use exifkit::tag::Tag;
///
/// let data = std::fs::read("photo.jpg")?;
/// let (exif, diagnostics) = Reader::new().read(&data)?;
/// let artist: Option<String> = exif.get(Tag::ARTIST)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reader {
    decoder: Decoder,
    scan_image_data: bool,
}

impl Reader {
    /// A reader with the default [`Decoder`], which searches a JPEG's image
    /// data for Exif too.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            decoder: Decoder::new(),
            scan_image_data: true,
        }
    }

    /// The decoder for the Exif block.
    #[must_use]
    pub const fn decoder(mut self, decoder: Decoder) -> Self {
        self.decoder = decoder;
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
    /// [`Reader::read_from`] fast on large files but misses such a segment.
    /// Other formats ignore it.
    #[must_use]
    pub const fn scan_image_data(mut self, scan: bool) -> Self {
        self.scan_image_data = scan;
        self
    }

    /// Reads the Exif data of an image file held in memory.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownFormat`] or [`Error::Unsupported`] for a file this
    /// build cannot read, [`Error::NoExif`] if it has no Exif data, or any
    /// error of [`Decoder::decode`], including in strict mode on the first
    /// container diagnostic of
    /// [`Severity::Error`](crate::diagnostic::Severity::Error).
    pub fn read(&self, data: &[u8]) -> Result<(Exif, Diagnostics)> {
        let options = &self.decoder;
        let mut diagnostics = Diagnostics::default();
        let located =
            container::locate_in(&mut Slice(data), &mut diagnostics, self.scan_image_data)?;
        let range = located.exif.clone().ok_or(Error::NoExif)?;
        // A compressed JPEG XL block is decoded from the file's range, as
        // `read_from` does, so both report the same (file) offsets.
        #[cfg(feature = "jxl-brob")]
        if located.encoding == container::Encoding::Brotli {
            let limit = options.limits.metadata_budget(data.len());
            let tiff = container::decode_brob(&mut Slice(data), range, limit)?;
            return finish(
                Cow::Owned(tiff),
                container::Encoding::Raw,
                None,
                data.len(),
                options,
                diagnostics,
            );
        }
        let start = usize::try_from(range.start).unwrap_or(usize::MAX);
        let end = usize::try_from(range.end)
            .unwrap_or(usize::MAX)
            .min(data.len());
        let payload = data.get(start..end).unwrap_or_default();
        finish(
            Cow::Borrowed(payload),
            located.encoding,
            Some(range.start),
            data.len(),
            options,
            diagnostics,
        )
    }

    /// Reads the Exif data of an image file from a stream, reading only
    /// the parts that hold metadata. A TIFF or TIFF-based raw file is walked
    /// in place: its IFDs, values and thumbnail are read on demand (through
    /// a small page cache), never its image data.
    ///
    /// A JPEG is read to its end by default, to find an Exif segment placed
    /// after the image data; [`Reader::scan_image_data`] turns that
    /// off, so only the marker headers before the scan are read.
    ///
    /// # Errors
    ///
    /// As [`Reader::read`], plus [`Error::Io`].
    #[cfg(feature = "std")]
    pub fn read_from<R: std::io::Read + std::io::Seek>(
        &self,
        reader: R,
    ) -> Result<(Exif, Diagnostics)> {
        let options = &self.decoder;
        use std::io::{Read, SeekFrom};

        let mut diagnostics = Diagnostics::default();
        let mut stream = container::Stream(reader);
        let located = container::locate_in(&mut stream, &mut diagnostics, self.scan_image_data)?;
        let range = located.exif.clone().ok_or(Error::NoExif)?;
        // Budget from the whole file, as `read_with` does, so both paths agree.
        let total = container::Input::len(&mut stream)?.unwrap_or(range.end);
        let file_len = usize::try_from(total).unwrap_or(usize::MAX);
        // A TIFF file is its own TIFF block: walk it in place, reading only
        // the IFDs, values and thumbnail, never the image data.
        if located.format == container::Format::Tiff {
            let paged = crate::tiff::Paged::new(&mut stream, total);
            let header = crate::tiff::Header::parse(&paged.header()?)?;
            let reader = crate::tiff::View::paged(&paged, header.byte_order);
            let (exif, more) = Exif::from_reader(reader, header.ifd0_offset, options);
            if let Some(err) = paged.take_error() {
                return Err(err);
            }
            diagnostics.extend(more);
            check_strict(&diagnostics, options)?;
            return Ok((exif, diagnostics));
        }
        // A payload this build cannot decode fails before any of it is read.
        if !container::decodable(located.encoding) {
            container::tiff_payload(Cow::Borrowed(&[]), located.encoding, 0, &mut diagnostics)?;
        }
        // A compressed JPEG XL block is decompressed straight from the
        // stream, so the compressed box is never held whole.
        #[cfg(feature = "jxl-brob")]
        if located.encoding == container::Encoding::Brotli {
            let limit = options.limits.metadata_budget(file_len);
            let tiff = container::decode_brob(&mut stream, range, limit)?;
            return finish(
                Cow::Owned(tiff),
                container::Encoding::Raw,
                None,
                file_len,
                options,
                diagnostics,
            );
        }
        let mut reader = stream.0;
        reader.seek(SeekFrom::Start(range.start))?;
        // `take` + `read_to_end` grows the buffer only as bytes arrive, so a
        // hostile length cannot force a large allocation.
        let mut payload = alloc::vec::Vec::new();
        reader
            .take(range.end.saturating_sub(range.start))
            .read_to_end(&mut payload)?;
        finish(
            Cow::Owned(payload),
            located.encoding,
            Some(range.start),
            file_len,
            options,
            diagnostics,
        )
    }
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

/// Decodes the payload and builds the model. `payload_start` is where the
/// payload sits in the file, or `None` if it was already decoded (and so has
/// no file position for diagnostics).
fn finish(
    payload: Cow<'_, [u8]>,
    encoding: container::Encoding,
    payload_start: Option<u64>,
    file_len: usize,
    options: &Decoder,
    mut diagnostics: Diagnostics,
) -> Result<(Exif, Diagnostics)> {
    let budget = options.limits.metadata_budget(file_len);
    let (tiff, tiff_start) = container::tiff_payload(payload, encoding, budget, &mut diagnostics)?;
    let (exif, mut more) = Exif::from_tiff_lenient(&tiff, options)?;
    // IFD offsets are relative to the TIFF block; report them relative to the
    // file, like container offsets (decoded PNG text has no file position).
    if let (Some(payload_start), Some(start)) = (payload_start, tiff_start) {
        more.rebase(payload_start.saturating_add(start));
    }
    diagnostics.extend(more);
    check_strict(&diagnostics, options)?;
    Ok((exif, diagnostics))
}

// The tests build JPEG files, and JPEG XL files read as streams.
#[cfg(test)]
#[cfg(any(feature = "jpeg", all(feature = "jxl", feature = "std")))]
mod tests {
    use alloc::vec::Vec;

    use super::*;
    #[cfg(feature = "jpeg")]
    use crate::diagnostic::DiagnosticKind;
    #[cfg(all(feature = "jpeg", feature = "png", feature = "webp", feature = "tiff"))]
    use crate::tag::Tag;

    /// A TIFF block with IFD0 = { Orientation = 6 }.
    #[cfg(feature = "jpeg")]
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
            let (exif, diagnostics) = Reader::new().read(data).unwrap();
            assert_eq!(exif.get::<u16>(Tag::ORIENTATION), Ok(Some(6)));
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            #[cfg(feature = "std")]
            assert_eq!(
                Reader::new().read_from(std::io::Cursor::new(data)).unwrap(),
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
        let (exif, diagnostics) = Reader::new().read(&data).unwrap();
        assert_eq!(exif.get::<u16>(crate::tag::Tag::ORIENTATION), Ok(Some(6)));
        assert!(diagnostics.contains(DiagnosticKind::ExifAfterImageData));
        let fast = Reader::new().scan_image_data(false);
        assert!(matches!(fast.read(&data), Err(Error::NoExif)));
        #[cfg(feature = "std")]
        {
            let cursor = || std::io::Cursor::new(&data);
            assert_eq!(
                Reader::new().read_from(cursor()).unwrap(),
                (exif, diagnostics)
            );
            assert!(matches!(fast.read_from(cursor()), Err(Error::NoExif)));
        }
        let stripped = crate::container::remove_exif(&data).unwrap();
        assert!(matches!(Reader::new().read(&stripped), Err(Error::NoExif)));
    }

    #[test]
    #[cfg(feature = "jpeg")]
    fn no_exif_and_unknown_format() {
        let jfif = [
            0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xDA, 0, 2, 0xFF, 0xD9,
        ];
        assert!(matches!(Reader::new().read(&jfif), Err(Error::NoExif)));
        assert!(matches!(
            Reader::new().read(b"GIF89a\0\0\0\0\0\0"),
            Err(Error::UnknownFormat)
        ));
        assert!(matches!(Reader::new().read(b""), Err(Error::UnknownFormat)));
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
        let (_, from_tiff) = Decoder::new().decode(&tiff).unwrap();
        let (_, from_file) = Reader::new().read(&jpeg).unwrap();
        let first = |d: &Diagnostics| d.iter().next().and_then(|d| d.offset);
        assert_eq!(first(&from_tiff), Some(10_000));
        assert_eq!(first(&from_file), Some(10_000 + tiff_start));
        let strict = Reader::new()
            .decoder(Decoder::new().strict(true))
            .read(&jpeg);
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
        let (_, diagnostics) = Reader::new().read(&data).unwrap();
        assert!(diagnostics.contains(DiagnosticKind::TruncatedContainer));
        let strict = Reader::new()
            .decoder(Decoder::new().strict(true))
            .read(&data);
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
        let (in_memory, _) = Reader::new().read(&data).unwrap();
        let (streamed, _) = Reader::new()
            .read_from(std::io::Cursor::new(&data))
            .unwrap();
        assert_eq!(streamed, in_memory);
        // `max_metadata` bounds the decompressed block on both paths.
        let tight = Decoder::new().limits(crate::codec::Limits {
            max_metadata: 8,
            ..crate::codec::Limits::DEFAULT
        });
        assert!(matches!(
            Reader::new().decoder(tight).read(&data),
            Err(Error::LimitExceeded(_))
        ));
        assert!(matches!(
            Reader::new()
                .decoder(tight)
                .read_from(std::io::Cursor::new(&data)),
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
        let in_memory = Reader::new().read(&data).unwrap_err().to_string();
        let streamed = Reader::new()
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
            Reader::new().read_from(std::io::Cursor::new(&data)),
            Err(Error::Unsupported { .. })
        ));
    }
}
