#[cfg(any(feature = "jpeg", feature = "jxl"))]
use alloc::vec::Vec;

use super::*;
#[cfg(any(feature = "jpeg", feature = "tiff"))]
use crate::diagnostic::DiagnosticKind;
#[cfg(all(feature = "jpeg", feature = "png", feature = "webp", feature = "tiff"))]
use crate::tag::Tag;
#[cfg(any(feature = "jpeg", feature = "tiff", feature = "jxl-brob"))]
use crate::tiff::EXIF_HEADER;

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
    let fast = ExifReader::new().scan_image_data(crate::ImageDataScan::Never);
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
#[cfg(feature = "tiff")]
fn a_bare_block_takes_every_exif_header_a_jpeg_does() {
    let (exif, _) = ExifReader::new().read(TIFF).unwrap();
    // Standard: nothing to report.
    let (read, diagnostics) = ExifReader::new()
        .read(&[EXIF_HEADER, TIFF].concat())
        .unwrap();
    assert_eq!((&read, diagnostics.listed()), (&exif, alloc::vec![]));
    // Non-standard: reported, without an offset, as the block's offsets
    // start after the header.
    for header in [&b"Exif\0\x01"[..], b"Exif"] {
        let block = [header, TIFF].concat();
        let expected = (
            exif.clone(),
            alloc::vec![(DiagnosticKind::NonStandardExifHeader, None)],
        );
        let (read, diagnostics) = ExifReader::new().read(&block).unwrap();
        assert_eq!((read, diagnostics.listed()), expected, "{header:?}");
        #[cfg(feature = "std")]
        {
            let (read, diagnostics) = ExifReader::new()
                .read_from(std::io::Cursor::new(&block))
                .unwrap();
            assert_eq!((read, diagnostics.listed()), expected, "{header:?}");
        }
    }
}

#[test]
#[cfg(all(feature = "png-legacy", feature = "tiff"))]
fn a_decoded_block_has_no_offsets() {
    use core::fmt::Write;

    use crate::container::png::tests::locate::chunk;

    // An entry whose value lies outside the block.
    let mut broken = TIFF.to_vec();
    broken[10..22].copy_from_slice(&[0x0F, 0x01, 2, 0, 100, 0, 0, 0, 0x10, 0x27, 0, 0]);
    let png = |chunk: Vec<u8>| {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.extend(chunk);
        data
    };
    // Stored as is, the offset is in the file.
    let stored = png(chunk(b"eXIf", &broken));
    let (_, diagnostics) = ExifReader::new().read(&stored).unwrap();
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::OutOfBounds, Some(8 + 8 + 10_000))]
    );
    // Decoded from hex text, it has none.
    let mut text = alloc::format!("Raw profile type exif\0\nexif\n{:8}\n", broken.len());
    for byte in &broken {
        write!(text, "{byte:02x}").unwrap();
    }
    let decoded = png(chunk(b"tEXt", text.as_bytes()));
    let (_, diagnostics) = ExifReader::new().read(&decoded).unwrap();
    assert_eq!(diagnostics.listed(), [(DiagnosticKind::OutOfBounds, None)]);
    // A strict read fails at the chunk it was decoded from, not at 0.
    assert!(matches!(
        ExifReader::new().strict(true).read(&decoded),
        Err(Error::Malformed { offset: 8, .. })
    ));
    #[cfg(feature = "std")]
    assert!(matches!(
        ExifReader::new()
            .strict(true)
            .read_from(std::io::Cursor::new(&decoded)),
        Err(Error::Malformed { offset: 8, .. })
    ));
}

#[test]
#[cfg(all(feature = "jxl-brob", feature = "std", feature = "tiff"))]
fn a_strict_error_in_a_brob_block_is_at_its_box() {
    // An entry whose value lies outside the block.
    let mut broken = TIFF.to_vec();
    broken[10..22].copy_from_slice(&[0x0F, 0x01, 2, 0, 100, 0, 0, 0, 0x10, 0x27, 0, 0]);
    let (data, _) = jxl_with_prefixed_brob(&broken);
    // The signature and `ftyp` boxes come first.
    let at = 12 + 20;
    let (_, diagnostics) = ExifReader::new().read(&data).unwrap();
    assert_eq!(
        diagnostics.listed(),
        [
            (DiagnosticKind::NonStandardExifHeader, None),
            (DiagnosticKind::OutOfBounds, None)
        ]
    );
    assert!(matches!(
        ExifReader::new().strict(true).read(&data),
        Err(Error::Malformed { offset, .. }) if offset == at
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
        0xa1, 0x88, 0x00, 0xc0, 0x3f, 0x0d, 0x90, 0xa4, 0x82, 0x30, 0x0c, 0x0a, 0x04, 0x80, 0xba,
        0x01,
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

/// A Brotli stream holding `data` uncompressed: a 64 KiB window, one
/// uncompressed meta-block, then an empty last one (RFC 7932, 9.2).
#[cfg(all(feature = "jxl-brob", feature = "std"))]
fn brotli_stored(data: &[u8]) -> Vec<u8> {
    // WBITS = 16 (one 0 bit), ISLAST = 0, MNIBBLES = 4 (00), MLEN - 1 in 16
    // bits, ISUNCOMPRESSED = 1: 21 bits, padded with zeros to 3 bytes.
    let mlen = u32::try_from(data.len() - 1).unwrap();
    let bits = (mlen << 4) | (1 << 20);
    let mut out = bits.to_le_bytes()[..3].to_vec();
    out.extend_from_slice(data);
    // ISLAST = 1, ISLASTEMPTY = 1.
    out.push(0b11);
    out
}

/// A JPEG XL file whose `brob` Exif box decodes to a zero TIFF-header
/// offset, `Exif\0\0` and `tiff`; and that decoded payload.
#[cfg(all(feature = "jxl-brob", feature = "std"))]
fn jxl_with_prefixed_brob(tiff: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut payload = alloc::vec![0, 0, 0, 0];
    payload.extend_from_slice(EXIF_HEADER);
    payload.extend_from_slice(tiff);
    let compressed = brotli_stored(&payload);
    let mut data = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ".to_vec();
    data.extend_from_slice(&u32::try_from(12 + compressed.len()).unwrap().to_be_bytes());
    data.extend_from_slice(b"brobExif");
    data.extend_from_slice(&compressed);
    data.extend_from_slice(b"\0\0\0\x0Ajxlc\xFF\x0A");
    (data, payload)
}

#[test]
#[cfg(all(feature = "jxl-brob", feature = "std"))]
fn brotli_exif_with_a_jpeg_header_reads_on_every_path() {
    let (data, payload) = jxl_with_prefixed_brob(b"II*\0\x08\0\0\0\0\0\0\0\0\0");

    let (exif, diagnostics) = ExifReader::new().read(&data).unwrap();
    // Decoded, the header has no position in the file.
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::NonStandardExifHeader, None)]
    );
    let streamed = ExifReader::new()
        .read_from(std::io::Cursor::new(&data))
        .unwrap();
    assert_eq!(streamed, (exif, diagnostics));
    let block = container::exif(&data).unwrap().unwrap();
    assert_eq!(&*block, &payload[10..]);
    assert_eq!(
        container::exif_from(std::io::Cursor::new(&data))
            .unwrap()
            .as_deref(),
        Some(&*block)
    );
}

#[test]
#[cfg(feature = "std")]
fn short_streams_are_detected_from_what_they_hold() {
    use std::io::Cursor;

    // Shorter than the detection window: a bare block with a broken header,
    // and an empty TIFF block.
    let broken: &[u8] = b"Exif\0\0junk";
    assert!(matches!(
        ExifReader::new().read_from(Cursor::new(broken)),
        Err(Error::InvalidHeader)
    ));
    assert!(matches!(
        ExifReader::new().read(broken),
        Err(Error::InvalidHeader)
    ));
    let empty: &[u8] = b"II*\0\x08\0\0\0\0\0\0\0\0\0";
    assert_eq!(
        ExifReader::new().read_from(Cursor::new(empty)).unwrap(),
        ExifReader::new().read(empty).unwrap()
    );
    assert!(matches!(
        ExifReader::new().read_from(Cursor::new(b"nope")),
        Err(Error::UnknownFormat)
    ));
}

#[test]
#[cfg(feature = "jpeg")]
fn a_stored_block_over_max_metadata_is_refused_on_both_paths() {
    let mut app1 = EXIF_HEADER.to_vec();
    app1.extend_from_slice(TIFF);
    let jpeg = jpeg_with(&app1);
    let tight = ExifReader::new().limits(Limits::DEFAULT.max_metadata(TIFF.len() - 1));
    assert!(matches!(tight.read(&jpeg), Err(Error::LimitExceeded(_))));
    #[cfg(feature = "std")]
    assert!(matches!(
        tight.read_from(std::io::Cursor::new(&jpeg)),
        Err(Error::LimitExceeded(_))
    ));
    let fits = ExifReader::new().limits(Limits::DEFAULT.max_metadata(TIFF.len()));
    assert!(fits.read(&jpeg).is_ok());
}

#[test]
#[cfg(all(feature = "jxl-brob", feature = "std"))]
fn a_small_file_has_the_same_budget_in_memory_and_streamed() {
    // `brotli -q 11` of a zero offset, an empty TIFF block and 300,000 zero
    // bytes: 43 bytes that expand past what a file this small may decode to
    // (4 × its length + 64 KiB), but not past 64 MiB.
    let compressed: &[u8] = &[
        0xf4, 0xff, 0x1f, 0xf0, 0x4f, 0x03, 0x24, 0xa9, 0x20, 0x8c, 0x03, 0x03, 0x01, 0x60, 0xef,
        0x03, 0xa0, 0x6e, 0xf4, 0xff, 0x1f, 0xf0, 0x4f, 0x00, 0xc4, 0x61, 0x11, 0x80, 0xee, 0x7d,
        0x40, 0xc4, 0x4f, 0xe2, 0x9f, 0x00, 0x88, 0xc3, 0x02, 0x00, 0xd6, 0x45, 0x00,
    ];
    let mut data = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ".to_vec();
    data.extend_from_slice(&u32::try_from(12 + compressed.len()).unwrap().to_be_bytes());
    data.extend_from_slice(b"brobExif");
    data.extend_from_slice(compressed);
    data.extend_from_slice(b"\0\0\0\x0Ajxlc\xFF\x0A");
    let over = |result: Result<_>| matches!(result, Err(Error::LimitExceeded(_)));
    assert!(over(container::exif(&data).map(drop)));
    assert!(over(
        container::exif_from(std::io::Cursor::new(&data)).map(drop)
    ));
    assert!(over(ExifReader::new().read(&data).map(drop)));
    assert!(over(
        ExifReader::new()
            .read_from(std::io::Cursor::new(&data))
            .map(drop)
    ));
}

#[test]
#[cfg(all(feature = "jxl-brob", feature = "std"))]
fn brotli_exif_with_a_jpeg_header_is_its_own_source() {
    // IFD0 { Make = "Canon" }, out of line, then vendor bytes the model does
    // not account for, which a write with the source keeps in place. Written
    // against its own block, unchanged, the block comes back as it was.
    let mut tiff = b"II*\0\x08\0\0\0\x01\0".to_vec();
    tiff.extend_from_slice(&[0x0F, 0x01, 2, 0, 6, 0, 0, 0, 26, 0, 0, 0]);
    tiff.extend_from_slice(&[0, 0, 0, 0]);
    tiff.extend_from_slice(b"Canon\0vendor data");
    let (data, _) = jxl_with_prefixed_brob(&tiff);
    let (exif, _) = ExifReader::new().read(&data).unwrap();
    let out = crate::ExifWriter::new().write(&exif, &data).unwrap();
    assert_eq!(container::exif(&out).unwrap().as_deref(), Some(&tiff[..]));
}

#[test]
#[cfg(feature = "png-legacy")]
fn a_hex_profile_is_capped_by_the_block_it_holds() {
    use crate::container::png::tests::locate::chunk;

    // A 14-byte block as hex text: 68 bytes stored with its header, over a
    // 24-byte cap but under three times it, while the block itself fits.
    let text = b"Raw profile type exif\0\nexif\n      14\n49492a00080000000000000000\n00\n";
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    data.extend(chunk(b"IHDR", &[0; 13]));
    data.extend(chunk(b"tEXt", text));
    data.extend(chunk(b"IEND", b""));
    let fits = ExifReader::new().limits(Limits::DEFAULT.max_metadata(24));
    assert!(fits.read(&data).is_ok());
    // A cap of exactly the block: the profile's header and line breaks are
    // allowed for on top of its hex.
    let exact = ExifReader::new().limits(Limits::DEFAULT.max_metadata(14));
    assert!(exact.read(&data).is_ok());
    // A cap the block itself is over still refuses it.
    let tight = ExifReader::new().limits(Limits::DEFAULT.max_metadata(13));
    assert!(matches!(tight.read(&data), Err(Error::LimitExceeded(_))));
}

#[test]
#[cfg(all(feature = "webp", feature = "std"))]
fn container_exif_caps_a_stored_block_as_exif_from_does() {
    // A WebP `EXIF` chunk one byte over the default `max_metadata`.
    let size = Limits::DEFAULT.max_metadata + 1;
    let mut data = b"RIFF\0\0\0\0WEBPVP8L\x05\0\0\0\x2f\0\0\0\0\0EXIF".to_vec();
    data.extend_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
    data.extend_from_slice(b"II*\0\x08\0\0\0\0\0\0\0\0\0");
    data.resize(data.len() + size - 14, 0);
    data.push(0);
    let riff = u32::try_from(data.len() - 8).unwrap();
    data[4..8].copy_from_slice(&riff.to_le_bytes());
    let over = |result: Result<_>| matches!(result, Err(Error::LimitExceeded(_)));
    assert!(over(container::exif(&data).map(drop)));
    assert!(over(
        container::exif_from(std::io::Cursor::new(&data)).map(drop)
    ));
}

#[test]
#[cfg(all(feature = "png-legacy", feature = "std"))]
fn a_raw_profile_is_read_from_its_text_on() {
    use crate::container::png::tests::locate::chunk;

    /// A stream that counts the bytes read from it.
    struct Counted<'a> {
        inner: std::io::Cursor<&'a [u8]>,
        read: std::rc::Rc<core::cell::Cell<usize>>,
    }
    impl std::io::Read for Counted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read.set(self.read.get() + n);
            Ok(n)
        }
    }
    impl std::io::Seek for Counted<'_> {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(to)
        }
    }

    // An iTXt raw profile whose translated keyword is 1 MiB long.
    const KEYWORD: usize = 1 << 20;
    let mut text = b"Raw profile type exif\0\0\0en\0".to_vec();
    text.resize(text.len() + KEYWORD, b'k');
    text.extend_from_slice(b"\0\nexif\n      14\n49492a0008000000000000000000\n");
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    data.extend(chunk(b"IHDR", &[0; 13]));
    data.extend(chunk(b"iTXt", &text));
    data.extend(chunk(b"IEND", b""));
    let read = std::rc::Rc::new(core::cell::Cell::new(0));
    let stream = Counted {
        inner: std::io::Cursor::new(&data),
        read: read.clone(),
    };
    let (exif, _) = ExifReader::new().read_from(stream).unwrap();
    assert_eq!(exif, ExifReader::new().read(&data).unwrap().0);
    // The CRC check and the search for the text read the keyword; reading
    // the profile does not read it again.
    assert!(read.get() < KEYWORD * 5 / 2, "read {} bytes", read.get());
}

#[test]
#[cfg(any(feature = "jpeg", feature = "tiff"))]
fn a_prefixed_bare_block_is_capped_by_max_metadata() {
    let block = [EXIF_HEADER, TIFF].concat();
    let tight = ExifReader::new().limits(Limits::DEFAULT.max_metadata(TIFF.len() - 1));
    assert!(matches!(tight.read(&block), Err(Error::LimitExceeded(_))));
    #[cfg(feature = "std")]
    assert!(matches!(
        tight.read_from(std::io::Cursor::new(&block)),
        Err(Error::LimitExceeded(_))
    ));
    let fits = ExifReader::new().limits(Limits::DEFAULT.max_metadata(TIFF.len()));
    assert!(fits.read(&block).is_ok());
    #[cfg(feature = "std")]
    assert!(fits.read_from(std::io::Cursor::new(&block)).is_ok());
}

#[test]
#[cfg(all(feature = "jpeg", feature = "std"))]
fn a_stream_is_measured_once() {
    /// A stream that counts the seeks to its end, which measure it.
    struct Measured<'a> {
        inner: std::io::Cursor<&'a [u8]>,
        ends: usize,
    }
    impl std::io::Read for Measured<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.inner.read(buf)
        }
    }
    impl std::io::Seek for Measured<'_> {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            self.ends += usize::from(matches!(to, std::io::SeekFrom::End(_)));
            self.inner.seek(to)
        }
    }
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(TIFF);
    for data in [jpeg_with(&app1), jpeg_with(b"other")] {
        let mut stream = Measured {
            inner: std::io::Cursor::new(&data),
            ends: 0,
        };
        let _ = ExifReader::new().read_from(&mut stream);
        assert_eq!(stream.ends, 1);
    }
}
