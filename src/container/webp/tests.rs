mod locate {
    use super::super::*;
    use crate::container::Slice;
    use crate::test_util::files::webp::{chunk, webp};
    use crate::test_util::files::{EMPTY_TIFF, ORIENTED_TIFF};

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
        let vp8x = chunk(b"VP8X", &[0; 10]);
        let at = 12 + vp8x.len() as u64;
        let mut data = webp(&[vp8x, chunk(b"EXIF", ORIENTED_TIFF)]);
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
            exif.get_tag::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
            Some(6)
        );
        assert_eq!(
            diagnostics.listed()[0],
            (DiagnosticKind::TruncatedContainer, Some(at))
        );
        // A chunk header the file ends inside, likewise.
        let mut data = webp(&[chunk(b"EXIF", ORIENTED_TIFF), chunk(b"XMP ", b"<x/>")]);
        let at = 12 + 8 + ORIENTED_TIFF.len() as u64;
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
        // Every form a JPEG accepts.
        for header in [&b"Exif\0\0"[..], b"Exif\0\x01", b"Exif"] {
            let data = webp(&[chunk(b"EXIF", &[header, EMPTY_TIFF].concat())]);
            let block = crate::container::exif(&data).unwrap().unwrap();
            assert_eq!(&*block, EMPTY_TIFF);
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
    fn a_chunk_header_past_the_riff_payload_is_no_chunk() {
        // The RIFF payload ends at 16, inside the `XMP ` header the file
        // goes on to hold.
        let data = b"RIFF\x08\0\0\0WEBPXMP \0\0\0\0";
        assert_eq!(crate::container::xmp(data).unwrap(), None);
        assert_eq!(crate::container::icc_profile(data).unwrap(), None);
        assert_eq!(
            find(data).1.listed(),
            [(DiagnosticKind::TruncatedContainer, Some(12))]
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
    use crate::container::splice;
    use crate::test_util::files::EMPTY_TIFF;
    use crate::test_util::files::webp::webp;

    fn raw(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let pieces = chunk(fourcc, data.to_vec()).unwrap();
        pieces.to_vec(&mut crate::container::Slice(&[])).unwrap()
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
        let out = splice(&webp(&[vp8(640, 480)]), Some(EMPTY_TIFF)).unwrap();
        assert_eq!(
            out,
            webp(&[
                vp8x(FLAG_EXIF, 640, 480),
                vp8(640, 480),
                raw(b"EXIF", EMPTY_TIFF)
            ])
        );
    }

    #[test]
    fn simple_lossless_keeps_its_alpha() {
        let out = splice(&webp(&[vp8l(3, 5, true)]), Some(EMPTY_TIFF)).unwrap();
        assert_eq!(
            out,
            webp(&[
                vp8x(FLAG_EXIF | FLAG_ALPHA, 3, 5),
                vp8l(3, 5, true),
                raw(b"EXIF", EMPTY_TIFF)
            ])
        );
    }

    #[test]
    fn exif_goes_before_xmp_and_flag_follows() {
        let xmp = raw(b"XMP ", b"<x/>");
        let original = webp(&[vp8x(0x04, 8, 8), vp8l(8, 8, false), xmp.clone()]);
        let out = splice(&original, Some(EMPTY_TIFF)).unwrap();
        assert_eq!(
            out,
            webp(&[
                vp8x(0x04 | FLAG_EXIF, 8, 8),
                vp8l(8, 8, false),
                raw(b"EXIF", EMPTY_TIFF),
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
        let odd = &EMPTY_TIFF[..13];
        let out = splice(&webp(&[vp8x(0, 8, 8), vp8l(8, 8, false)]), Some(odd)).unwrap();
        let size = u32::from_le_bytes(out[4..8].try_into().unwrap());
        assert_eq!(size as usize, out.len() - 8);
        assert_eq!(out.len() % 2, 0);
    }

    #[test]
    fn unknown_first_chunk_is_not_converted() {
        // Found by fuzzing: a corrupt `VP6X` header in front of the bitstream.
        let junk = raw(b"VP6X", &[0; 10]);
        let original = webp(&[junk, vp8(8, 8), raw(b"EXIF", EMPTY_TIFF)]);
        assert!(matches!(
            splice(&original, Some(EMPTY_TIFF)),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn exif_after_an_unpadded_last_chunk_starts_even() {
        // An odd-sized bitstream whose writer dropped the padding byte.
        let mut lossless = vp8l(8, 8, false);
        lossless.pop();
        let out = splice(&webp(&[vp8x(0, 8, 8), lossless]), Some(EMPTY_TIFF)).unwrap();
        let mut diagnostics = Diagnostics::default();
        let range = WebP::open(&mut crate::container::Slice(&out))
            .locate(&mut diagnostics, ImageDataScan::WhenMissing)
            .unwrap()
            .exif
            .unwrap();
        assert_eq!(&out[range.start as usize..range.end as usize], EMPTY_TIFF);
        assert_eq!(out.len() % 2, 0);
    }

    #[test]
    fn no_canvas_no_conversion() {
        let original = webp(&[raw(b"VP8 ", &[1; 10])]);
        assert!(matches!(
            splice(&original, Some(EMPTY_TIFF)),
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
        let written = splice(&data, Some(EMPTY_TIFF)).unwrap();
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

mod blocks {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::super::{FLAG_ALPHA, FLAG_EXIF, FLAG_ICC, FLAG_XMP};
    use crate::container::blocks::tests::*;
    use crate::container::{BlockKind, blocks, retain_blocks};
    use crate::test_util::files::webp::{chunk, webp};
    use crate::test_util::files::{EMPTY_TIFF, EMPTY_TIFF_BE};

    /// An extended WebP with every kind of block, odd-sized chunks among
    /// them, then bytes after the RIFF payload.
    fn sample() -> Vec<u8> {
        let flags = FLAG_ICC | FLAG_ALPHA | FLAG_EXIF | FLAG_XMP;
        let mut data = webp(&[
            chunk(b"VP8X", &[flags, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            chunk(b"ICCP", b"icc"),
            chunk(b"ALPH", &[0; 3]),
            chunk(b"VP8L", &[0x2F, 0, 0, 0, 0]),
            chunk(b"EXIF", EMPTY_TIFF),
            chunk(b"EXIF", EMPTY_TIFF_BE),
            chunk(b"XMP ", b"<x/>"),
            chunk(b"ZZZZ", b"odd"),
        ]);
        data.extend_from_slice(b"trailing");
        data
    }

    /// The `VP8X` flags of `data`.
    fn flags(data: &[u8]) -> u8 {
        assert_eq!(&data[12..16], b"VP8X");
        data[20]
    }

    /// The RIFF size of `data` is that of the chunks it holds.
    fn assert_riff_size(data: &[u8], trailing: usize) {
        let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        assert_eq!(size + 8 + trailing, data.len());
    }

    #[test]
    fn lists_every_chunk_but_the_image() {
        use BlockKind::*;
        let data = sample();
        let found = blocks(&data).unwrap();
        assert_eq!(
            kinds(&found),
            [Icc, Exif, DuplicateExif, Xmp, WebPChunk(*b"ZZZZ"), Trailer]
        );
        // A chunk with its header and padding byte.
        assert_eq!(&data[found[0].range.start as usize..][..4], b"ICCP");
        assert_eq!(found[0].range.end - found[0].range.start, 12);
        assert_eq!(found[5].range.end, data.len() as u64);
    }

    #[test]
    fn strips_all_but_what_renders() {
        use BlockKind::*;
        let data = sample();
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(
            kinds(&removed),
            [Exif, DuplicateExif, Xmp, WebPChunk(*b"ZZZZ"), Trailer]
        );
        assert_eq!(kinds(&blocks(&out).unwrap()), [Icc]);
        // The flags of what is left, and the size of what is.
        assert_eq!(flags(&out), FLAG_ICC | FLAG_ALPHA);
        assert_riff_size(&out, 0);
        assert!(matches!(
            crate::ExifReader::new().read(&out),
            Err(crate::Error::NoExif)
        ));
        assert_eq!(crate::container::xmp(&out).unwrap(), None);
        assert_eq!(
            crate::container::icc_profile(&out).unwrap().as_deref(),
            Some(&b"icc"[..])
        );
    }

    #[test]
    fn keeps_the_exif_flag_while_exif_is_left() {
        use BlockKind::*;
        let data = sample();
        let (out, removed) = retain_blocks(&data, with_exif).unwrap();
        assert_eq!(
            kinds(&removed),
            [DuplicateExif, Xmp, WebPChunk(*b"ZZZZ"), Trailer]
        );
        assert_eq!(kinds(&blocks(&out).unwrap()), [Icc, Exif]);
        assert_eq!(flags(&out), FLAG_ICC | FLAG_ALPHA | FLAG_EXIF);
        assert_riff_size(&out, 0);
        let (_, diagnostics) = crate::ExifReader::new().read(&out).unwrap();
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn strips_the_profile_and_its_flag() {
        use BlockKind::*;
        let data = sample();
        let (out, removed) = retain_blocks(&data, |b| b.kind != Icc).unwrap();
        assert_eq!(kinds(&removed), [Icc]);
        assert_eq!(flags(&out), FLAG_ALPHA | FLAG_EXIF | FLAG_XMP);
        assert_riff_size(&out, b"trailing".len());
        assert_eq!(crate::container::icc_profile(&out).unwrap(), None);
        // Only the trailer: the RIFF payload is as it was.
        let (out, removed) = retain_blocks(&data, |b| b.kind != Trailer).unwrap();
        assert_eq!(kinds(&removed), [Trailer]);
        assert_eq!(out, data[..data.len() - b"trailing".len()]);
    }

    #[test]
    fn an_empty_exif_chunk_read_first_is_the_exif() {
        use BlockKind::*;
        // The reader takes the first `EXIF` chunk, which holds no TIFF
        // bytes: it, not the chunk after it, is the Exif.
        let data = webp(&[
            chunk(b"VP8L", &[0x2F, 0, 0, 0, 0]),
            chunk(b"EXIF", b""),
            chunk(b"EXIF", EMPTY_TIFF),
        ]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [Exif, DuplicateExif]);
    }

    #[test]
    fn strips_many_chunks() {
        // 20 000 empty unknown chunks after the image; each is looked up
        // among the removed ones, which must not cost a scan of them all.
        let image = chunk(b"VP8L", &[0x2F, 0, 0, 0, 0]);
        let mut chunks = vec![image.clone()];
        chunks.extend((0..20_000).map(|_| chunk(b"ZZZZ", b"")));
        let data = webp(&chunks);
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(removed.len(), 20_000);
        assert_eq!(out, webp(&[image]));
    }

    #[test]
    fn a_simple_file_has_only_its_trailer() {
        let mut data = webp(&[chunk(b"VP8L", &[0x2F, 0, 0, 0, 0])]);
        assert!(blocks(&data).unwrap().is_empty());
        data.extend_from_slice(b"x");
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Trailer]);
        let (out, _) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(out, data[..data.len() - 1]);
    }

    #[cfg(feature = "std")]
    #[test]
    fn streams_as_in_memory() {
        let data = sample();
        let from = crate::container::blocks_from(std::io::Cursor::new(&data)).unwrap();
        assert_eq!(from, blocks(&data).unwrap());
        let mut out = Vec::new();
        let removed = crate::container::retain_blocks_stream(
            std::io::Cursor::new(&data),
            &mut out,
            rendering,
        )
        .unwrap();
        assert_eq!((out, removed), retain_blocks(&data, rendering).unwrap());
    }
}
