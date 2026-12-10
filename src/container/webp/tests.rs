mod locate {
    use alloc::vec::Vec;

    use super::super::*;
    use crate::container::Slice;

    fn chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = fourcc.to_vec();
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn webp(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.iter().flatten().copied().collect();
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&u32::try_from(body.len() + 4).unwrap().to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend(body);
        out
    }

    fn find(data: &[u8]) -> (Option<Range<u64>>, Diagnostics) {
        let mut diagnostics = Diagnostics::default();
        let found = WebP::open(&mut Slice(data))
            .locate(&mut diagnostics, ImageDataScan::WhenMissing)
            .unwrap()
            .exif;
        (found, diagnostics)
    }

    #[test]
    fn finds_exif_after_odd_sized_chunks() {
        let data = webp(&[
            chunk(b"VP8X", &[0; 10]),
            chunk(b"VP8L", &[1, 2, 3]),
            chunk(b"EXIF", b"II*\0\x08\0\0\0"),
        ]);
        let (found, diagnostics) = find(&data);
        let range = found.unwrap();
        assert_eq!(
            &data[range.start as usize..range.end as usize],
            b"II*\0\x08\0\0\0"
        );
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn riff_size_beyond_file_is_truncation() {
        let mut data = webp(&[chunk(b"EXIF", b"II*\0\x08\0\0\0")]);
        data[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        let (found, diagnostics) = find(&data);
        assert!(found.is_some());
        // Between two chunks: where the file ends.
        assert_eq!(
            diagnostics.listed(),
            [(DiagnosticKind::TruncatedContainer, Some(data.len() as u64))]
        );
    }

    #[test]
    fn a_cut_chunk_is_reported_once_and_read_as_far_as_it_goes() {
        // IFD0 with one SHORT entry, then the next-IFD offset.
        const FULL: &[u8] = &[
            b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0,
            0,
        ];
        let vp8x = chunk(b"VP8X", &[0; 10]);
        let at = 12 + vp8x.len() as u64;
        let mut data = webp(&[vp8x, chunk(b"EXIF", FULL)]);
        data.truncate(data.len() - 2);
        let (found, diagnostics) = find(&data);
        assert_eq!(found, Some(at + 8..data.len() as u64));
        // Once, at the chunk the file ends inside, not also for the RIFF size.
        assert_eq!(
            diagnostics.listed(),
            [(DiagnosticKind::TruncatedContainer, Some(at))]
        );
        let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
        assert_eq!(
            exif.get::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
            Some(6)
        );
        assert_eq!(
            diagnostics.listed()[0],
            (DiagnosticKind::TruncatedContainer, Some(at))
        );
        // A chunk header the file ends inside, likewise.
        let mut data = webp(&[chunk(b"EXIF", FULL), chunk(b"XMP ", b"<x/>")]);
        let at = 12 + 8 + FULL.len() as u64;
        data.truncate(at as usize + 5);
        assert_eq!(
            find(&data).1.listed(),
            [(DiagnosticKind::TruncatedContainer, Some(at))]
        );
    }

    #[test]
    fn duplicates_are_reported_at_their_chunk() {
        let first = chunk(b"EXIF", b"II*\0\x08\0\0\0");
        let at = 12 + first.len() as u64;
        let data = webp(&[first, chunk(b"EXIF", b"II*\0\x08\0\0\0")]);
        assert_eq!(
            find(&data).1.listed(),
            [(DiagnosticKind::DuplicateExif, Some(at))]
        );
    }

    #[test]
    fn exif_headers_are_skipped_and_reported_at_the_payload() {
        // An empty IFD0.
        const EMPTY: &[u8] = b"II*\0\x08\0\0\0\0\0\0\0\0\0";
        // Every form a JPEG accepts.
        for header in [&b"Exif\0\0"[..], b"Exif\0\x01", b"Exif"] {
            let data = webp(&[chunk(b"EXIF", &[header, EMPTY].concat())]);
            let block = crate::container::exif(&data).unwrap().unwrap();
            assert_eq!(&*block, EMPTY);
            let (_, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
            assert_eq!(
                diagnostics.listed(),
                [(DiagnosticKind::NonStandardExifHeader, Some(20))],
                "{header:?}"
            );
        }
    }

    #[test]
    fn xmp_and_icc_are_read_from_a_truncated_file() {
        let mut data = webp(&[chunk(b"ICCP", b"icc!"), chunk(b"XMP ", b"<x:xmpmeta/>")]);
        data.truncate(data.len() - 1);
        assert_eq!(
            crate::container::xmp(&data).unwrap().as_deref(),
            Some(&b"<x:xmpmeta/"[..])
        );
        assert_eq!(
            crate::container::icc_profile(&data).unwrap().as_deref(),
            Some(&b"icc!"[..])
        );
    }

    #[test]
    fn huge_chunk_length_terminates() {
        let mut data = webp(&[chunk(b"VP8 ", &[0; 4])]);
        data[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(find(&data).0, None);
    }
}

mod splice {
    use alloc::vec::Vec;

    use super::super::*;

    /// The write plan, run over a file held in memory.
    fn splice(data: &[u8], tiff: Option<&[u8]>) -> Result<Vec<u8>> {
        crate::container::splice(data, tiff)
    }

    const TIFF: &[u8] = b"II*\0\x08\0\0\0\0\0\0\0\0\0";

    fn raw(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let pieces = chunk(fourcc, data.to_vec()).unwrap();
        pieces.to_vec(&mut crate::container::Slice(&[])).unwrap()
    }

    fn webp(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.iter().flatten().copied().collect();
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&u32::try_from(body.len() + 4).unwrap().to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend(body);
        out
    }

    /// A lossy key frame header for a `w`×`h` image.
    fn vp8(w: u16, h: u16) -> Vec<u8> {
        let mut data = vec![0x10, 0, 0, 0x9D, 0x01, 0x2A];
        data.extend_from_slice(&w.to_le_bytes());
        data.extend_from_slice(&h.to_le_bytes());
        data.extend_from_slice(&[0; 5]);
        raw(b"VP8 ", &data)
    }

    /// A lossless header for a `w`×`h` image, with the alpha hint.
    fn vp8l(w: u32, h: u32, alpha: bool) -> Vec<u8> {
        let packed = (w - 1) | ((h - 1) << 14) | (u32::from(alpha) << 28);
        let mut data = vec![0x2F];
        data.extend_from_slice(&packed.to_le_bytes());
        raw(b"VP8L", &data)
    }

    fn vp8x(flags: u8, w: u32, h: u32) -> Vec<u8> {
        let w = (w - 1).to_le_bytes();
        let h = (h - 1).to_le_bytes();
        raw(
            b"VP8X",
            &[flags, 0, 0, 0, w[0], w[1], w[2], h[0], h[1], h[2]],
        )
    }

    use alloc::vec;

    #[test]
    fn simple_lossy_becomes_extended() {
        let out = splice(&webp(&[vp8(640, 480)]), Some(TIFF)).unwrap();
        assert_eq!(
            out,
            webp(&[vp8x(FLAG_EXIF, 640, 480), vp8(640, 480), raw(b"EXIF", TIFF)])
        );
    }

    #[test]
    fn simple_lossless_keeps_its_alpha() {
        let out = splice(&webp(&[vp8l(3, 5, true)]), Some(TIFF)).unwrap();
        assert_eq!(
            out,
            webp(&[
                vp8x(FLAG_EXIF | FLAG_ALPHA, 3, 5),
                vp8l(3, 5, true),
                raw(b"EXIF", TIFF)
            ])
        );
    }

    #[test]
    fn exif_goes_before_xmp_and_flag_follows() {
        let xmp = raw(b"XMP ", b"<x/>");
        let original = webp(&[vp8x(0x04, 8, 8), vp8l(8, 8, false), xmp.clone()]);
        let out = splice(&original, Some(TIFF)).unwrap();
        assert_eq!(
            out,
            webp(&[
                vp8x(0x04 | FLAG_EXIF, 8, 8),
                vp8l(8, 8, false),
                raw(b"EXIF", TIFF),
                xmp.clone()
            ])
        );
        // Removing clears the flag and keeps the extended format.
        assert_eq!(
            splice(&out, None).unwrap(),
            webp(&[vp8x(0x04, 8, 8), vp8l(8, 8, false), xmp])
        );
    }

    #[test]
    fn odd_sized_exif_is_padded_and_riff_size_is_right() {
        let odd = &TIFF[..13];
        let out = splice(&webp(&[vp8x(0, 8, 8), vp8l(8, 8, false)]), Some(odd)).unwrap();
        let size = u32::from_le_bytes(out[4..8].try_into().unwrap());
        assert_eq!(size as usize, out.len() - 8);
        assert_eq!(out.len() % 2, 0);
    }

    #[test]
    fn unknown_first_chunk_is_not_converted() {
        // Found by fuzzing: a corrupt `VP6X` header in front of the bitstream.
        let junk = raw(b"VP6X", &[0; 10]);
        let original = webp(&[junk, vp8(8, 8), raw(b"EXIF", TIFF)]);
        assert!(matches!(
            splice(&original, Some(TIFF)),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn exif_after_an_unpadded_last_chunk_starts_even() {
        // An odd-sized bitstream whose writer dropped the padding byte.
        let mut lossless = vp8l(8, 8, false);
        lossless.pop();
        let out = splice(&webp(&[vp8x(0, 8, 8), lossless]), Some(TIFF)).unwrap();
        let mut diagnostics = Diagnostics::default();
        let range = WebP::open(&mut crate::container::Slice(&out))
            .locate(&mut diagnostics, ImageDataScan::WhenMissing)
            .unwrap()
            .exif
            .unwrap();
        assert_eq!(&out[range.start as usize..range.end as usize], TIFF);
        assert_eq!(out.len() % 2, 0);
    }

    #[test]
    fn no_canvas_no_conversion() {
        let original = webp(&[raw(b"VP8 ", &[1; 10])]);
        assert!(matches!(
            splice(&original, Some(TIFF)),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn extracts_xmp_and_icc_chunks() {
        let data = webp(&[
            vp8x(0x2C, 8, 8),
            raw(b"ICCP", b"profile"),
            vp8l(8, 8, false),
            raw(b"XMP ", b"<x/>"),
        ]);
        assert_eq!(
            crate::container::icc_profile(&data).unwrap().as_deref(),
            Some(&b"profile"[..])
        );
        assert_eq!(
            crate::container::xmp(&data).unwrap().as_deref(),
            Some(&b"<x/>"[..])
        );
        let written = splice(&data, Some(TIFF)).unwrap();
        assert_eq!(
            crate::container::icc_profile(&written).unwrap().as_deref(),
            Some(&b"profile"[..])
        );
        assert_eq!(
            crate::container::xmp(&written).unwrap().as_deref(),
            Some(&b"<x/>"[..])
        );
        assert_eq!(
            crate::container::xmp(&webp(&[vp8(8, 8)]))
                .unwrap()
                .as_deref(),
            None
        );
    }
}
