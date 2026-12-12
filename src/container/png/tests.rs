mod locate {
    #[cfg(feature = "png-legacy")]
    use alloc::vec::Vec;

    use super::super::*;
    use crate::container::Slice;
    #[cfg(feature = "png-legacy")]
    use crate::test_util::files::EMPTY_TIFF_BE;
    use crate::test_util::files::png::{chunk, png};
    use crate::test_util::files::{EMPTY_TIFF, ORIENTED_TIFF};
    #[cfg(feature = "png-legacy")]
    use crate::test_util::internal::{CountedInput, FailingInput};
    #[cfg(feature = "png-legacy")]
    use crate::test_util::read_both;

    fn find(data: &[u8]) -> (Located, Diagnostics) {
        let mut diagnostics = Diagnostics::default();
        let located = Png::open(&mut Slice(data))
            .locate(&mut diagnostics, ImageDataScan::WhenMissing)
            .unwrap();
        (located, diagnostics)
    }

    const TIFF: &[u8] = b"II*\0\x08\0\0\0";

    #[test]
    fn crc_matches_the_png_spec() {
        // The CRC of an empty IEND chunk is fixed by the spec.
        assert_eq!(crc32(&[b"IEND"]), 0xAE42_6082);
    }

    #[test]
    fn finds_exif_chunk() {
        let data = png(&[
            chunk(b"IHDR", &[0; 13]),
            chunk(b"eXIf", TIFF),
            chunk(b"IDAT", b"x"),
        ]);
        let (located, diagnostics) = find(&data);
        let range = located.exif.unwrap();
        assert_eq!(&data[range.start as usize..range.end as usize], TIFF);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[test]
    fn exif_after_idat_and_bad_crc_are_reported() {
        let mut exif = chunk(b"eXIf", TIFF);
        let last = exif.len() - 1;
        exif[last] ^= 0xFF;
        let idat = chunk(b"IDAT", b"x");
        let at = (SIGNATURE.len() + idat.len()) as u64;
        let data = png(&[idat, exif]);
        let (located, diagnostics) = find(&data);
        assert!(located.exif.is_some());
        // Both at the chunk's start.
        assert_eq!(
            diagnostics.listed(),
            [
                (DiagnosticKind::CrcMismatch, Some(at)),
                (DiagnosticKind::ExifAfterImageData, Some(at)),
            ]
        );
    }

    #[test]
    fn duplicates_are_reported_at_their_chunk() {
        let first = chunk(b"eXIf", TIFF);
        let at = (SIGNATURE.len() + first.len()) as u64;
        let data = png(&[first, chunk(b"eXIf", TIFF)]);
        assert_eq!(
            find(&data).1.listed(),
            [(DiagnosticKind::DuplicateExif, Some(at))]
        );
    }

    #[test]
    fn a_truncated_file_is_reported_once_and_read_as_far_as_it_goes() {
        // IFD0 with one SHORT entry, then the next-IFD offset.
        let ihdr = chunk(b"IHDR", &[0; 13]);
        let at = (SIGNATURE.len() + ihdr.len()) as u64;
        let mut data = png(&[ihdr, chunk(b"eXIf", ORIENTED_TIFF)]);
        // Cut inside the TIFF block's next-IFD offset.
        data.truncate(at as usize + 8 + ORIENTED_TIFF.len() - 2);
        let (located, diagnostics) = find(&data);
        assert_eq!(located.exif, Some(at + 8..data.len() as u64));
        assert_eq!(
            diagnostics.listed(),
            [(DiagnosticKind::TruncatedContainer, Some(at))]
        );
        let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
        assert_eq!(
            exif.get_tag::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
            Some(6)
        );
        // A chunk header the file ends inside, likewise.
        let mut data = png(&[chunk(b"eXIf", TIFF)]);
        let iend = data.len() - 12;
        data.truncate(iend + 5);
        assert_eq!(
            find(&data).1.listed(),
            [(DiagnosticKind::TruncatedContainer, Some(iend as u64))]
        );
    }

    #[test]
    fn exif_headers_are_skipped_and_reported_at_the_payload() {
        // An empty IFD0.
        // Every form a JPEG accepts.
        for header in [&b"Exif\0\0"[..], b"Exif\0\x01", b"Exif"] {
            let ihdr = chunk(b"IHDR", &[0; 13]);
            let at = (SIGNATURE.len() + ihdr.len() + 8) as u64;
            let data = png(&[ihdr, chunk(b"eXIf", &[header, EMPTY_TIFF].concat())]);
            let block = crate::container::exif(&data).unwrap().unwrap();
            assert_eq!(&*block, EMPTY_TIFF);
            let (_, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
            assert_eq!(
                diagnostics.listed(),
                [(DiagnosticKind::NonStandardExifHeader, Some(at))],
                "{header:?}"
            );
        }
    }

    #[test]
    fn xmp_and_icc_are_read_from_a_truncated_file() {
        let xmp = chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x:xmpmeta/>");
        let mut data = SIGNATURE.to_vec();
        data.extend(chunk(b"IHDR", &[0; 13]));
        data.extend(xmp);
        // Cut inside the CRC and the last byte of the packet.
        data.truncate(data.len() - 5);
        assert_eq!(
            crate::container::xmp(&data).unwrap().as_deref(),
            Some(&b"<x:xmpmeta/"[..])
        );
        assert_eq!(crate::container::icc_profile(&data).unwrap(), None);
    }

    #[test]
    fn a_large_chunk_is_checked_in_steps() {
        // Over two 64 KiB steps: the CRC covers every step, and a change in
        // the last one is found.
        let mut tiff = TIFF.to_vec();
        tiff.resize(150_000, 0xAB);
        let good = png(&[chunk(b"eXIf", &tiff)]);
        let (_, diagnostics) = find(&good);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let mut bad = good.clone();
        let in_last_step = SIGNATURE.len() + 8 + 140_000;
        bad[in_last_step] ^= 0xFF;
        let (_, diagnostics) = find(&bad);
        assert_eq!(
            diagnostics.listed(),
            [(DiagnosticKind::CrcMismatch, Some(SIGNATURE.len() as u64))]
        );
    }

    #[test]
    fn finds_raw_profiles() {
        let text = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   8\n49492a0008000000\n",
        );
        let (located, _) = find(&png(&[text]));
        assert_eq!(
            located.encoding,
            Encoding::PngRawProfile {
                compressed: false,
                text_offset: 22
            }
        );
        let itxt = chunk(b"iTXt", b"Raw profile type exif\0\x01\0en\0\0compressed...");
        let (located, _) = find(&png(&[itxt]));
        assert_eq!(
            located.encoding,
            Encoding::PngRawProfile {
                compressed: true,
                text_offset: 28
            }
        );
    }

    #[test]
    fn a_long_itxt_header_is_read_to_its_end() {
        // A raw profile whose translated keyword is 100,000 bytes long.
        let mut text = b"Raw profile type exif\0\x01\0en\0".to_vec();
        text.resize(text.len() + 100_000, b'k');
        text.extend_from_slice(b"\0compressed...");
        let offset = text.len() - b"compressed...".len();
        let (located, _) = find(&png(&[chunk(b"iTXt", &text)]));
        assert_eq!(
            located.encoding,
            Encoding::PngRawProfile {
                compressed: true,
                text_offset: u32::try_from(offset).unwrap()
            }
        );
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn an_xmp_app1_profile_does_not_hide_the_exif_one() {
        // An APP1 profile holding XMP, then the Exif profile: the XMP is no
        // Exif candidate, so the Exif one is read and is no duplicate.
        let xmp = chunk(
            b"tEXt",
            b"Raw profile type APP1\0\nAPP1\n      4\n3c782f3e\n",
        );
        let exif = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n      14\n49492a00080000000000000000\n00\n",
        );
        let data = png(&[xmp.clone(), exif]);
        let (located, diagnostics) = find(&data);
        // The Exif chunk's data follows the signature, the XMP chunk and its
        // own length and type.
        let start = (8 + xmp.len() + 8) as u64;
        assert_eq!(located.exif.map(|range| range.start), Some(start));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let (_, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn an_exif_profile_takes_the_place_of_an_exif_app1_one() {
        // Two Exif candidates: the one named Exif is read. The APP1 one is
        // not decoded to tell whether it is a duplicate, so none is reported.
        let app1 = chunk(
            b"tEXt",
            b"Raw profile type APP1\0\nAPP1\n   8\n49492a0008000000\n",
        );
        let exif = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   8\n49492a0008000000\n",
        );
        let (located, diagnostics) = find(&png(&[app1.clone(), exif]));
        let start = (8 + app1.len() + 8) as u64;
        assert_eq!(located.exif.map(|range| range.start), Some(start));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn an_exif_profile_with_a_malformed_header_does_not_hide_an_app1_one() {
        let app1 = chunk(
            b"tEXt",
            b"Raw profile type APP1\0\nAPP1\n   8\n49492a0008000000\n",
        );
        let bad = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   eight\n49492a0008000000\n",
        );
        let data = png(&[app1, bad.clone()]);
        let (located, _) = find(&data);
        assert_eq!(located.exif.map(|range| range.start), Some(8 + 8));
        let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
        assert_eq!(exif.byte_order(), crate::tiff::ByteOrder::LittleEndian);
        // Alone, it is still what the file has, and its error stands.
        assert!(crate::ExifReader::new().read(&png(&[bad])).is_err());
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn an_app1_profile_is_read_when_the_chosen_exif_one_is_malformed() {
        let app1 = chunk(
            b"tEXt",
            b"Raw profile type APP1\0\nAPP1\n   8\n4d4d002a00000008\n",
        );
        // A good header, but its hex is not.
        let bad = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   8\nzz492a0008000000\n",
        );
        let data = png(&[app1.clone(), bad.clone()]);
        // `Raw profile type exif` comes first, its header alone checked.
        let (located, _) = find(&data);
        let bad_at = (8 + app1.len()) as u64;
        assert_eq!(
            located.exif.as_ref().map(|range| range.start),
            Some(bad_at + 8)
        );
        let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
        assert_eq!(exif.byte_order(), crate::tiff::ByteOrder::BigEndian);
        // Reported at its chunk.
        assert!(
            diagnostics
                .iter()
                .any(|d| d.kind == DiagnosticKind::DuplicateExif && d.offset == Some(bad_at))
        );
        // Extracting the block from a slice gives way too, as from a stream.
        let block = crate::container::exif(&data).unwrap().unwrap();
        assert_eq!(&block[..], b"MM\0*\0\0\0\x08");
        #[cfg(feature = "std")]
        assert_eq!(
            crate::container::exif_from(std::io::Cursor::new(&data))
                .unwrap()
                .as_deref(),
            Some(&b"MM\0*\0\0\0\x08"[..])
        );
        // A good one keeps its place before the APP1 one.
        let good = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   8\n49492a0008000000\n",
        );
        let (exif, _) = crate::ExifReader::new().read(&png(&[app1, good])).unwrap();
        assert_eq!(exif.byte_order(), crate::tiff::ByteOrder::LittleEndian);
        // Alone, its error stands.
        assert!(crate::ExifReader::new().read(&png(&[bad])).is_err());
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn a_fallback_that_cannot_be_told_does_not_fail_the_read() {
        // A good named profile, then an APP1 one whose text cannot be read:
        // it is only the fallback, so the named one is still read.
        let good = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   8\n49492a0008000000\n",
        );
        let app1 = chunk(
            b"tEXt",
            b"Raw profile type APP1\0\nAPP1\n   8\n4d4d002a00000008\n",
        );
        let data = png(&[good.clone(), app1.clone()]);
        // Past the first 32 bytes, which the walk reads for the keyword.
        let text = (8 + good.len() + 8 + 32) as u64;
        let end = (8 + good.len() + app1.len() - 4) as u64;
        let mut input = FailingInput {
            data: &data,
            failing: text..end,
        };
        let mut diagnostics = Diagnostics::default();
        let located = Png::open(&mut input)
            .locate(&mut diagnostics, ImageDataScan::WhenMissing)
            .unwrap();
        assert_eq!(located.exif.map(|range| range.start), Some(8 + 8));
        assert!(located.fallback.is_none());
        // Alone, its error is the read's.
        let data = png(core::slice::from_ref(&app1));
        let mut input = FailingInput {
            data: &data,
            failing: (8 + 8 + 32)..(8 + app1.len() - 4) as u64,
        };
        assert!(
            Png::open(&mut input)
                .locate(&mut Diagnostics::default(), ImageDataScan::WhenMissing)
                .is_err()
        );
    }

    /// A `Raw profile type APP1` chunk holding `payload`, after `space`
    /// spaces.
    #[cfg(feature = "png-legacy")]
    fn app1_profile(payload: &[u8], space: usize) -> Vec<u8> {
        let mut text =
            alloc::format!("Raw profile type APP1\0\nAPP1\n{}\n", payload.len()).into_bytes();
        text.resize(text.len() + space, b' ');
        for b in payload {
            text.extend_from_slice(alloc::format!("{b:02x}").as_bytes());
        }
        text.push(b'\n');
        chunk(b"tEXt", &text)
    }

    /// A `Raw profile type exif` chunk with a good header and bad hex.
    #[cfg(feature = "png-legacy")]
    fn bad_exif_profile() -> Vec<u8> {
        chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   8\nzz492a0008000000\n",
        )
    }

    #[cfg(feature = "png-legacy")]
    const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>";

    #[cfg(feature = "png-legacy")]
    #[test]
    fn the_fallback_is_the_first_app1_profile_told_exif() {
        // XMP first, then Exif: the Exif one stands in.
        let data = png(&[
            app1_profile(XMP, 0),
            app1_profile(b"Exif\0\0MM\0*\0\0\0\x08", 0),
            bad_exif_profile(),
        ]);
        let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
        assert_eq!(exif.byte_order(), crate::tiff::ByteOrder::BigEndian);
        // XMP alone: the named profile's error stands.
        let data = png(&[app1_profile(XMP, 0), bad_exif_profile()]);
        assert!(matches!(
            crate::ExifReader::new().read(&data),
            Err(crate::Error::Malformed { .. })
        ));
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn a_fallback_read_is_the_exif_block() {
        // The named profile is malformed, so the APP1 one is read: it is
        // the Exif block, the named one the duplicate.
        let data = png(&[app1_profile(EMPTY_TIFF_BE, 0), bad_exif_profile()]);
        let kinds: Vec<_> = crate::container::blocks(&data)
            .unwrap()
            .into_iter()
            .map(|b| b.kind)
            .collect();
        assert_eq!(kinds, [BlockKind::Exif, BlockKind::DuplicateExif]);
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn every_entry_point_reads_the_fallback_alike() {
        let app1 = app1_profile(EMPTY_TIFF_BE, 0);
        let data = png(&[app1.clone(), bad_exif_profile()]);
        // The malformed profile, reported as a second Exif source at its
        // chunk.
        let primary = Some((8 + app1.len()) as u64);
        let duplicate = |diagnostics: &Diagnostics| {
            diagnostics
                .iter()
                .filter(|d| d.kind == DiagnosticKind::DuplicateExif)
                .map(|d| d.offset)
                .collect::<Vec<_>>()
        };
        let block = crate::container::exif(&data).unwrap().unwrap();
        assert_eq!(&*block, EMPTY_TIFF_BE);
        let reader = crate::ExifReader::new();
        let (exif, diagnostics) = read_both(&reader, &data).unwrap();
        assert_eq!(exif.byte_order(), crate::tiff::ByteOrder::BigEndian);
        assert_eq!(duplicate(&diagnostics), [primary]);
        #[cfg(feature = "std")]
        {
            let from = crate::container::exif_from(std::io::Cursor::new(&data)).unwrap();
            assert_eq!(from.as_deref(), Some(EMPTY_TIFF_BE));
        }
        // The writer builds against the same block.
        let written = crate::ExifWriter::new().write(&exif, &data).unwrap();
        let (again, _) = reader.read(&written).unwrap();
        assert_eq!(again.byte_order(), crate::tiff::ByteOrder::BigEndian);
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn a_fallback_not_told_apart_stands_in_only_as_tiff() {
        // Past a small budget, the APP1 profile is not told apart: it is
        // the fallback, but its XMP is not TIFF, so the first error stands.
        let data = png(&[app1_profile(XMP, 200), bad_exif_profile()]);
        let mut diagnostics = Diagnostics::default();
        let located = Png::open(&mut Slice(&data))
            .locate_with_cap(&mut diagnostics, 100)
            .unwrap();
        assert!(located.fallback.is_some());
        let mut input = Slice(&data);
        let read = located.read_block(&mut input, &crate::Limits::DEFAULT, &mut diagnostics);
        assert!(matches!(read, Err(crate::Error::Malformed { .. })));
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn a_fallbacks_crc_is_checked_when_it_is_read() {
        let mut app1 = app1_profile(b"MM\0*\0\0\0\x08", 0);
        let end = app1.len();
        app1[end - 1] ^= 0xFF;
        let data = png(&[app1, bad_exif_profile()]);
        let (_, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
        assert!(
            diagnostics
                .iter()
                .any(|d| d.kind == DiagnosticKind::CrcMismatch && d.offset == Some(8))
        );
        // Not read, it is not checked.
        let good = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   8\n49492a0008000000\n",
        );
        let mut app1 = app1_profile(b"MM\0*\0\0\0\x08", 0);
        let end = app1.len();
        app1[end - 1] ^= 0xFF;
        let (_, diagnostics) = crate::ExifReader::new().read(&png(&[app1, good])).unwrap();
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.kind == DiagnosticKind::CrcMismatch)
        );
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn a_spent_budget_reads_no_more_text() {
        // Ten APP1 profiles of 3,000 bytes of text each: once the first has
        // spent a budget of 1,000, the others' text is not read.
        let mut text = b"Raw profile type APP1\0\nAPP1\n   8\n".to_vec();
        text.resize(text.len() + 3000, b' ');
        text.extend_from_slice(b"49492a0008000000\n");
        let data = png(&alloc::vec![chunk(b"tEXt", &text); 10]);
        let mut input = CountedInput::new(&data);
        let _ = Png::open(&mut input).blocks_with_cap(1000).unwrap();
        assert!(input.read < 8 * 1024, "read {} bytes", input.read);
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn an_app1_profile_past_the_probe_cap_is_taken() {
        // Whitespace before the hex runs past the cap telling the kind
        // reads: not known to be Exif, it is still the candidate, as a
        // reader allowing more metadata could read it.
        let mut text = b"Raw profile type APP1\0\nAPP1\n   8\n".to_vec();
        text.resize(text.len() + 200, b' ');
        text.extend_from_slice(b"49492a0008000000\n");
        let data = png(&[chunk(b"tEXt", &text)]);
        let mut diagnostics = Diagnostics::default();
        let located = Png::open(&mut Slice(&data))
            .locate_with_cap(&mut diagnostics, 100)
            .unwrap();
        assert_eq!(located.exif.map(|range| range.start), Some(8 + 8));
        // Within the cap, it is known.
        let located = Png::open(&mut Slice(&data))
            .locate_with_cap(&mut diagnostics, 1000)
            .unwrap();
        assert_eq!(located.exif.map(|range| range.start), Some(8 + 8));
    }

    /// A `Raw profile type exif` text chunk whose length line holds
    /// `space` spaces, then `rest`.
    #[cfg(feature = "png-legacy")]
    fn spaced_profile(space: usize, rest: &[u8]) -> Vec<u8> {
        let mut text = b"Raw profile type exif\0\nexif\n".to_vec();
        text.resize(text.len() + space, b' ');
        text.extend_from_slice(rest);
        chunk(b"tEXt", &text)
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn raw_profiles_beside_an_exif_chunk_are_not_decoded() {
        // Fifty profiles whose headers go bad only after 10,000 spaces: with
        // an `eXIf` chunk, none is decoded, and each is a duplicate.
        let mut chunks = alloc::vec![chunk(b"eXIf", TIFF)];
        chunks.extend((0..50).map(|_| spaced_profile(10_000, b"x\n")));
        let data = png(&chunks);
        let mut input = CountedInput::new(&data);
        let mut diagnostics = Diagnostics::default();
        let located = Png::open(&mut input)
            .locate(&mut diagnostics, ImageDataScan::WhenMissing)
            .unwrap();
        assert_eq!(located.encoding, Encoding::Raw);
        assert!(input.read < 16 * 1024, "read {} bytes", input.read);
        let duplicates = diagnostics
            .iter()
            .filter(|d| d.kind == DiagnosticKind::DuplicateExif)
            .count();
        assert_eq!(duplicates, 50);
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn raw_profiles_share_one_budget() {
        // Three profiles found malformed after 400 spaces each, then a good
        // one: with 1,000 bytes for all, the third runs out of the budget
        // before it is found malformed, so it is taken, and the rest is not
        // decoded.
        let bad = spaced_profile(400, b"x\n");
        let good = spaced_profile(3, b"8\n49492a0008000000\n");
        let data = png(&[bad.clone(), bad.clone(), bad.clone(), good]);
        let mut diagnostics = Diagnostics::default();
        let located = Png::open(&mut Slice(&data))
            .locate_with_cap(&mut diagnostics, 1000)
            .unwrap();
        let third = (8 + 2 * bad.len() + 8) as u64;
        assert_eq!(located.exif.map(|range| range.start), Some(third));
        // With a budget for all, the good one is.
        let located = Png::open(&mut Slice(&data))
            .locate_with_cap(&mut diagnostics, 2000)
            .unwrap();
        let fourth = (8 + 3 * bad.len() + 8) as u64;
        assert_eq!(located.exif.map(|range| range.start), Some(fourth));
    }

    /// A PNG of ten `Raw profile type APP1` chunks holding Exif, each with
    /// 300 spaces before its hex: some 330 bytes of text to tell each.
    #[cfg(feature = "png-legacy")]
    fn spaced_app1_profiles() -> Vec<u8> {
        let mut text = b"Raw profile type APP1\0\nAPP1\n   8\n".to_vec();
        text.resize(text.len() + 300, b' ');
        text.extend_from_slice(b"49492a0008000000\n");
        png(&alloc::vec![chunk(b"tEXt", &text); 10])
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn listing_blocks_shares_one_budget() {
        // 1,000 bytes tell three; the rest, past the budget, are text.
        let data = spaced_app1_profiles();
        let kinds: Vec<_> = Png::open(&mut Slice(&data))
            .blocks_with_cap(1000)
            .unwrap()
            .iter()
            .map(|b| b.kind)
            .collect();
        let mut expected = alloc::vec![BlockKind::Exif; 3];
        expected.extend([BlockKind::Text; 7]);
        assert_eq!(kinds, expected);
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn planning_shares_one_budget() {
        // 1,000 bytes tell three; the fourth spends the budget, and the plan
        // fails rather than keep a profile that may be Exif.
        let data = spaced_app1_profiles();
        assert!(matches!(
            Png::open(&mut Slice(&data)).plan_with_cap(None, 1000),
            Err(crate::Error::LimitExceeded(_))
        ));
        // A budget that tells all ten removes all ten.
        let mut input = Slice(&data);
        let out = Png::open(&mut input)
            .plan_with_cap(None, 100_000)
            .unwrap()
            .to_vec(&mut input)
            .unwrap();
        let left = out
            .windows(b"Raw profile type APP1".len())
            .filter(|w| w == b"Raw profile type APP1")
            .count();
        assert_eq!(left, 0);
    }

    #[test]
    fn exif_chunk_wins_over_raw_profile() {
        let text = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   8\n49492a0008000000\n",
        );
        let at = SIGNATURE.len() as u64;
        let (located, diagnostics) = find(&png(&[text, chunk(b"eXIf", TIFF)]));
        assert_eq!(located.encoding, Encoding::Raw);
        // At the profile's chunk.
        assert_eq!(
            diagnostics.listed(),
            [(DiagnosticKind::DuplicateExif, Some(at))]
        );
    }

    #[test]
    fn hostile_chunk_lengths() {
        let mut data = SIGNATURE.to_vec();
        data.extend_from_slice(&u32::MAX.to_be_bytes());
        data.extend_from_slice(b"eXIf");
        let (located, diagnostics) = find(&data);
        assert!(located.exif.is_none());
        assert_eq!(
            diagnostics.listed(),
            [(
                DiagnosticKind::TruncatedContainer,
                Some(SIGNATURE.len() as u64)
            )]
        );
    }

    #[cfg(feature = "png-legacy")]
    #[test]
    fn decodes_raw_profiles() {
        let plain =
            decode_raw_profile(b"\nexif\n   8\n49492a00\n08000000\n", false, 1 << 20).unwrap();
        assert_eq!(plain, TIFF);
        let compressed =
            miniz_oxide::deflate::compress_to_vec_zlib(b"\nexif\n   8\n49492a0008000000\n", 6);
        assert_eq!(
            decode_raw_profile(&compressed, true, 1 << 20).unwrap(),
            TIFF
        );
        assert!(decode_raw_profile(b"\nexif\n   99\n4949\n", false, 1 << 20).is_err());
        assert!(decode_raw_profile(b"\nexif\n   8\n49492a0008000000\n", false, 4).is_err());
    }
}

mod splice {
    use super::super::*;
    use crate::container::{Slice, splice};
    use crate::test_util::files::png::{chunk, png};
    use crate::test_util::files::{EMPTY_TIFF, EMPTY_TIFF_BE};

    fn crcs_valid(data: &[u8]) -> bool {
        let (spans, _) = Png::open(&mut Slice(data))
            .spans(data.len() as u64)
            .unwrap();
        spans.iter().all(|s| {
            let (start, end) = (s.start as usize, s.end as usize);
            let body = &data[start + 4..end - 4];
            let crc = u32::from_be_bytes(data[end - 4..end].try_into().unwrap());
            crc32(&[body]) == crc
        })
    }

    #[test]
    fn replaces_in_place_and_inserts_before_idat() {
        let ihdr = chunk(b"IHDR", &[0; 13]);
        let idat = chunk(b"IDAT", b"pixels");
        let original = png(&[ihdr.clone(), chunk(b"eXIf", EMPTY_TIFF), idat.clone()]);
        let out = splice(&original, Some(EMPTY_TIFF_BE)).unwrap();
        assert_eq!(
            out,
            png(&[ihdr.clone(), chunk(b"eXIf", EMPTY_TIFF_BE), idat.clone()])
        );
        assert!(crcs_valid(&out));
        let out = splice(&png(&[ihdr.clone(), idat.clone()]), Some(EMPTY_TIFF)).unwrap();
        assert_eq!(out, png(&[ihdr, chunk(b"eXIf", EMPTY_TIFF), idat]));
    }

    #[test]
    fn legacy_profiles_and_duplicates_go() {
        let legacy = chunk(
            b"tEXt",
            b"Raw profile type exif\0\nexif\n   8\n49492a0008000000\n",
        );
        let comment = chunk(b"tEXt", b"Comment\0hello");
        let idat = chunk(b"IDAT", b"pixels");
        let original = png(&[
            legacy,
            comment.clone(),
            chunk(b"eXIf", EMPTY_TIFF),
            idat.clone(),
            chunk(b"eXIf", EMPTY_TIFF),
        ]);
        let out = splice(&original, Some(EMPTY_TIFF_BE)).unwrap();
        assert_eq!(
            out,
            png(&[comment.clone(), chunk(b"eXIf", EMPTY_TIFF_BE), idat.clone()])
        );
        assert_eq!(splice(&original, None).unwrap(), png(&[comment, idat]));
        let mut diagnostics = Diagnostics::default();
        assert!(
            Png::open(&mut Slice(&splice(&original, None).unwrap()))
                .locate(&mut diagnostics, ImageDataScan::WhenMissing)
                .unwrap()
                .exif
                .is_none()
        );
    }

    #[test]
    #[cfg(feature = "png-legacy")]
    fn non_exif_app1_profiles_are_kept() {
        let hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|b| alloc::format!("{b:02x}"))
                .collect::<alloc::string::String>()
        };
        let profile = |payload: &[u8]| {
            let mut text = b"Raw profile type APP1\0\nAPP1\n".to_vec();
            text.extend_from_slice(
                alloc::format!("{}\n{}\n", payload.len(), hex(payload)).as_bytes(),
            );
            chunk(b"tEXt", &text)
        };
        let xmp = profile(b"http://ns.adobe.com/xap/1.0/\0<x/>");
        let exif = profile(&[b"Exif\0\0", EMPTY_TIFF].concat());
        let idat = chunk(b"IDAT", b"pixels");
        let original = png(&[xmp.clone(), exif, idat.clone()]);
        assert_eq!(splice(&original, None).unwrap(), png(&[xmp, idat]));
    }

    #[test]
    fn broken_files_are_refused() {
        let mut cut = png(&[chunk(b"IDAT", b"pixels")]);
        cut.truncate(cut.len() - 14);
        assert!(matches!(
            splice(&cut, Some(EMPTY_TIFF)),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    fn extracts_xmp_from_itxt() {
        let itxt = chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x:xmpmeta/>");
        let other = chunk(b"iTXt", b"Comment\0\0\0\0\0hello");
        let data = png(&[
            chunk(b"IHDR", &[0; 13]),
            other,
            itxt,
            chunk(b"IDAT", b"pixels"),
        ]);
        assert_eq!(
            crate::container::xmp(&data).unwrap().as_deref(),
            Some(&b"<x:xmpmeta/>"[..])
        );
        assert_eq!(
            crate::container::xmp(&png(&[chunk(b"IDAT", b"pixels")])).unwrap(),
            None
        );
        assert_eq!(
            crate::container::icc_profile(&png(&[chunk(b"IDAT", b"pixels")])).unwrap(),
            None
        );
    }

    #[test]
    fn xmp_with_a_long_translated_keyword_is_found() {
        let mut text = b"XML:com.adobe.xmp\0\0\0en\0".to_vec();
        text.resize(text.len() + 100_000, b'k');
        text.extend_from_slice(b"\0<x:xmpmeta/>");
        let data = png(&[chunk(b"IHDR", &[0; 13]), chunk(b"iTXt", &text)]);
        assert_eq!(
            crate::container::xmp(&data).unwrap().as_deref(),
            Some(&b"<x:xmpmeta/>"[..])
        );
    }

    #[test]
    #[cfg(feature = "inflate")]
    fn compressed_payloads_cut_short_are_none() {
        let profile = &[7u8; 3000][..];
        let mut iccp = b"sRGB\0\0".to_vec();
        iccp.extend(miniz_oxide::deflate::compress_to_vec_zlib(profile, 6));
        let mut itxt = b"XML:com.adobe.xmp\0\x01\0\0\0".to_vec();
        itxt.extend(miniz_oxide::deflate::compress_to_vec_zlib(
            b"<x:xmpmeta/>",
            6,
        ));
        type Read = fn(&[u8]) -> crate::Result<Option<alloc::borrow::Cow<'_, [u8]>>>;
        let cases: [(Vec<u8>, Read, &[u8]); 2] = [
            (
                chunk(b"iCCP", &iccp),
                crate::container::icc_profile,
                profile,
            ),
            (
                chunk(b"iTXt", &itxt),
                crate::container::xmp,
                b"<x:xmpmeta/>",
            ),
        ];
        for (last, read, expected) in cases {
            let mut data = SIGNATURE.to_vec();
            data.extend(chunk(b"IHDR", &[0; 13]));
            data.extend(last);
            // Only the CRC missing: the whole stream is there, and inflates.
            let whole = &data[..data.len() - 4];
            assert_eq!(read(whole).unwrap().as_deref(), Some(expected));
            // One byte of the stream missing too: it cannot be inflated.
            let cut = &data[..data.len() - 5];
            assert_eq!(read(cut).unwrap(), None);
        }
    }

    #[test]
    #[cfg(not(feature = "inflate"))]
    fn without_inflate_a_whole_compressed_payload_is_refused_and_a_cut_one_is_none() {
        let iccp = chunk(b"iCCP", b"sRGB\0\0zlib data");
        let itxt = chunk(b"iTXt", b"XML:com.adobe.xmp\0\x01\0\0\0zlib data");
        type Read = fn(&[u8]) -> crate::Result<Option<alloc::borrow::Cow<'_, [u8]>>>;
        let cases: [(Vec<u8>, Read); 2] = [
            (iccp, crate::container::icc_profile),
            (itxt, crate::container::xmp),
        ];
        for (last, read) in cases {
            let mut data = SIGNATURE.to_vec();
            data.extend(chunk(b"IHDR", &[0; 13]));
            data.extend(last);
            // Whole, `inflate` would read it; cut, no build could.
            assert!(matches!(read(&data), Err(crate::Error::Unsupported { .. })));
            assert_eq!(read(&data[..data.len() - 5]).unwrap(), None);
        }
    }

    #[test]
    #[cfg(feature = "inflate")]
    fn inflates_iccp_and_compressed_xmp() {
        // Highly compressible, as ICC lookup tables are: far beyond 4:1.
        let profile = &[7u8; 300_000][..];
        let mut iccp = b"sRGB\0\0".to_vec();
        iccp.extend(miniz_oxide::deflate::compress_to_vec_zlib(profile, 6));
        let mut itxt = b"XML:com.adobe.xmp\0\x01\0\0\0".to_vec();
        itxt.extend(miniz_oxide::deflate::compress_to_vec_zlib(
            b"<x:xmpmeta/>",
            6,
        ));
        let data = png(&[
            chunk(b"iCCP", &iccp),
            chunk(b"iTXt", &itxt),
            chunk(b"IDAT", b"pixels"),
        ]);
        assert_eq!(
            crate::container::icc_profile(&data).unwrap().as_deref(),
            Some(profile)
        );
        assert_eq!(
            crate::container::xmp(&data).unwrap().as_deref(),
            Some(&b"<x:xmpmeta/>"[..])
        );
        // Writing Exif leaves both alone.
        let written = splice(&data, Some(EMPTY_TIFF)).unwrap();
        assert_eq!(
            crate::container::icc_profile(&written).unwrap().as_deref(),
            Some(profile)
        );
        // A non-zlib method is refused.
        let data = png(&[chunk(b"iCCP", b"sRGB\0\x01junk"), chunk(b"IDAT", b"pixels")]);
        assert!(matches!(
            crate::container::icc_profile(&data),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    #[cfg(feature = "png-legacy")]
    fn a_compressed_raw_profile_xmp_cut_short_is_none() {
        let mut ztxt = b"Raw profile type xmp\0\0".to_vec();
        ztxt.extend(miniz_oxide::deflate::compress_to_vec_zlib(
            b"\nxmp\n   4\n3c782f3e\n",
            6,
        ));
        let mut data = SIGNATURE.to_vec();
        data.extend(chunk(b"IHDR", &[0; 13]));
        data.extend(chunk(b"zTXt", &ztxt));
        // Only the CRC missing: the whole stream is there.
        #[cfg(feature = "inflate")]
        assert_eq!(
            crate::container::xmp(&data[..data.len() - 4])
                .unwrap()
                .as_deref(),
            Some(&b"<x/>"[..])
        );
        // One byte of the stream missing too: no build can inflate it.
        assert_eq!(
            crate::container::xmp(&data[..data.len() - 5]).unwrap(),
            None
        );
    }

    #[test]
    #[cfg(feature = "png-legacy")]
    fn reads_legacy_raw_profile_xmp() {
        let text = b"Raw profile type xmp\0\nxmp\n   4\n3c782f3e\n";
        let data = png(&[chunk(b"tEXt", text), chunk(b"IDAT", b"pixels")]);
        assert_eq!(
            crate::container::xmp(&data).unwrap().as_deref(),
            Some(&b"<x/>"[..])
        );
    }
}

mod blocks {
    use alloc::vec::Vec;

    use crate::container::blocks::tests::*;
    use crate::container::{BlockKind, blocks, retain_blocks};
    use crate::test_util::files::png::chunk;
    use crate::test_util::files::{EMPTY_TIFF, EMPTY_TIFF_BE};

    fn sample() -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, data) in [
            (b"IHDR", &[0u8; 13][..]),
            (b"gAMA", &[0, 0, 0xB1, 0x8F]),
            (b"eXIf", b"II*\0\x08\0\0\0"),
            (b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x/>"),
            (b"tEXt", b"Comment\0hello"),
            (
                b"tEXt",
                b"Raw profile type APP1\0\nAPP1\n      4\n3c782f3e\n",
            ),
            (b"tIME", &[7, 0xE9, 1, 1, 0, 0, 0]),
            (b"vpAg", &[0; 9]),
            (b"IDAT", &[1, 2, 3]),
            (b"IEND", &[]),
        ] {
            out.extend(chunk(kind, data));
        }
        out.extend_from_slice(b"trailing");
        out
    }

    #[test]
    fn only_the_exif_a_reader_takes_is_exif() {
        use BlockKind::*;
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, payload) in [
            (b"IHDR", &[0u8; 13][..]),
            (b"eXIf", EMPTY_TIFF),
            (b"eXIf", EMPTY_TIFF_BE),
            (b"IDAT", &[1, 2, 3]),
            (b"IEND", &[]),
        ] {
            data.extend(chunk(kind, payload));
        }
        assert_eq!(kinds(&blocks(&data).unwrap()), [Exif, DuplicateExif]);
        let (out, removed) = retain_blocks(&data, with_exif).unwrap();
        assert_eq!(kinds(&removed), [DuplicateExif]);
        assert_eq!(kinds(&blocks(&out).unwrap()), [Exif]);
    }

    #[test]
    fn lists_and_strips_ancillary_chunks() {
        use BlockKind::*;
        let data = sample();
        // `Raw profile type APP1` is XMP once decoded; without
        // `png-legacy` it cannot be, and is just text.
        let app1 = if cfg!(feature = "png-legacy") {
            Xmp
        } else {
            Text
        };
        assert_eq!(
            kinds(&blocks(&data).unwrap()),
            [
                PngChunk(*b"gAMA"),
                Exif,
                Xmp,
                Text,
                app1,
                Time,
                PngChunk(*b"vpAg"),
                Trailer
            ]
        );
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(
            kinds(&removed),
            [Exif, Xmp, Text, app1, Time, PngChunk(*b"vpAg"), Trailer]
        );
        assert_clean(&out, rendering);
        assert!(out.ends_with(&chunk(b"IEND", &[])));
        let (out, _) = retain_blocks(&data, with_exif).unwrap();
        assert_eq!(kinds(&blocks(&out).unwrap()), [PngChunk(*b"gAMA"), Exif]);
    }
}

/// A PNG with one text chunk `kind` holding `keyword` and `text`.
#[cfg(feature = "png-legacy")]
fn text_png(kind: &[u8; 4], keyword: &[u8], text: &[u8]) -> alloc::vec::Vec<u8> {
    use crate::test_util::files::png::{chunk, png};

    let mut data = keyword.to_vec();
    data.push(0);
    if kind == b"zTXt" {
        data.push(0);
        data.extend(miniz_oxide::deflate::compress_to_vec_zlib(text, 6));
    } else {
        data.extend_from_slice(text);
    }
    png(&[chunk(b"IHDR", &[0; 13]), chunk(kind, &data)])
}

#[cfg(all(feature = "png-legacy", feature = "std"))]
mod peek {
    use alloc::vec::Vec;

    use crate::container::blocks::tests::kinds;
    use crate::container::{BlockKind, blocks_from};
    use crate::test_util::files::png::{chunk, png};
    use crate::test_util::streams::CountedStream;

    /// A PNG with one `Raw profile type APP1` chunk holding `payload`.
    fn profile_png(payload: &[u8], compressed: bool) -> Vec<u8> {
        let mut text: Vec<u8> = alloc::format!("\nAPP1\n{}\n", payload.len()).into_bytes();
        for line in payload.chunks(36) {
            for b in line {
                text.extend_from_slice(alloc::format!("{b:02x}").as_bytes());
            }
            text.push(b'\n');
        }
        let kind = if compressed { b"zTXt" } else { b"tEXt" };
        super::text_png(kind, b"Raw profile type APP1", &text)
    }

    #[test]
    fn a_large_profile_is_classified_from_its_start() {
        // A 1 MB Exif block as hex (over 2 MB of text): telling the chunk
        // is Exif reads only its start.
        let mut payload = b"Exif\0\0II*\0\x08\0\0\0".to_vec();
        payload.resize(1 << 20, 0);
        for compressed in [false, true] {
            let data = profile_png(&payload, compressed);
            let mut stream = CountedStream::new(&data);
            let kinds = kinds(&blocks_from(&mut stream).unwrap());
            assert_eq!(kinds, [BlockKind::Exif], "compressed: {compressed}");
            let read = stream.bytes_read();
            assert!(read < 256 * 1024, "read {read} bytes");
        }
        // XMP in the same chunk is told apart the same way.
        let data = profile_png(b"http://ns.adobe.com/xap/1.0/\0<x/>", true);
        let kinds = kinds(&blocks_from(std::io::Cursor::new(&data)).unwrap());
        assert_eq!(kinds, [BlockKind::Xmp]);
    }

    #[test]
    fn a_malformed_profile_is_text_without_reading_it_all() {
        // An APP1 profile whose hex goes bad at once, then 1 MB more: it is
        // text, known from its start.
        let mut text = b"Raw profile type APP1\0\nAPP1\n      14\nzz".to_vec();
        text.resize(text.len() + (1 << 20), b'0');
        let data = png(&[chunk(b"IHDR", &[0; 13]), chunk(b"tEXt", &text)]);
        let mut stream = CountedStream::new(&data);
        let kinds = kinds(&blocks_from(&mut stream).unwrap());
        assert_eq!(kinds, [BlockKind::Text]);
        let read = stream.bytes_read();
        assert!(read < 64 * 1024, "read {read} bytes");
    }

    #[test]
    fn a_cut_short_stream_gives_its_first_bytes() {
        // A profile of 64 KiB of varied bytes, compressed, cut to its first
        // 4 KiB: the start inflates to the profile's first bytes.
        let mut payload = b"Exif\0\0II*\0\x08\0\0\0".to_vec();
        let mut x = 1u32;
        payload.extend((0..65_536).map(|_| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (x >> 16) as u8
        }));
        let mut text: Vec<u8> = alloc::format!("\nAPP1\n{}\n", payload.len()).into_bytes();
        for b in &payload {
            text.extend_from_slice(alloc::format!("{b:02x}").as_bytes());
        }
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&text, 6);
        assert!(compressed.len() > 8192);
        let first = |stored: &[u8], compressed: bool| {
            let mut input = crate::container::Slice(stored);
            let len = stored.len() as u64;
            let mut probe = super::super::Probe::new(&mut input, 1 << 20);
            let mut profile = probe.profile(0..len, compressed).unwrap();
            (0..10)
                .map(|_| profile.next().unwrap().unwrap())
                .collect::<Vec<u8>>()
        };
        assert_eq!(first(&compressed[..4096], true), b"Exif\0\0II*\0");
        assert_eq!(first(&text[..64], false), b"Exif\0\0II*\0");
    }
}

#[cfg(feature = "png-legacy")]
mod raw_text {
    use alloc::vec::Vec;

    use super::text_png as png;
    use crate::container::blocks::tests::kinds;
    use crate::container::{BlockKind, blocks};
    use crate::{ExifReader, Limits};

    #[test]
    fn a_compressed_profile_inflates_past_its_block_size() {
        // A 14-byte block whose hex text is over twice that: with a cap of
        // exactly the block, it still reads.
        let text = b"\nexif\n      14\n49492a00080000000000000000\n0000\n";
        let data = png(b"zTXt", b"Raw profile type exif", text);
        let exact = ExifReader::new().limits(Limits::DEFAULT.max_metadata(14));
        assert!(exact.read(&data).is_ok());
    }

    #[test]
    fn a_profile_is_probed_only_up_to_its_declared_length() {
        // An APP1 profile declaring 4 bytes, with an Exif signature in the
        // hex past them: it is not Exif.
        let text = b"\nAPP1\n4\n45786966000049492a00\n";
        let data = png(b"tEXt", b"Raw profile type APP1", text);
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Xmp]);
    }

    #[test]
    fn a_large_xmp_profile_is_allowed_its_hex() {
        // A packet of half the default cap and one byte: its hex is over
        // the cap, which it may be.
        let packet = Limits::DEFAULT.max_metadata / 2 + 1;
        let mut text: Vec<u8> = alloc::format!("\nxmp\n{packet}\n").into_bytes();
        text.reserve(packet * 2);
        for _ in 0..packet {
            text.extend_from_slice(b"20");
        }
        let data = png(b"tEXt", b"Raw profile type xmp", &text);
        let xmp = crate::container::xmp(&data).unwrap().unwrap();
        assert_eq!(xmp.len(), packet);
    }
}

#[cfg(feature = "png-legacy")]
mod inconclusive {
    use alloc::vec::Vec;

    use super::text_png;
    use crate::container::blocks::tests::kinds;
    use crate::container::{BlockKind, blocks, remove_exif};

    /// A PNG with one `Raw profile type APP1` chunk whose hex follows
    /// `space` whitespace bytes.
    fn png(space: usize, compressed: bool) -> Vec<u8> {
        let mut text = b"\nAPP1\n      14\n".to_vec();
        text.resize(text.len() + space, b' ');
        text.extend_from_slice(b"45786966000049492a0008000000\n");
        let kind = if compressed { b"zTXt" } else { b"tEXt" };
        text_png(kind, b"Raw profile type APP1", &text)
    }

    #[test]
    fn whitespace_before_the_hex_does_not_hide_exif() {
        // Past what the start covers (64 KiB stored, 4 KiB inflated): the
        // whole profile is decoded, it is Exif, and removing Exif removes it.
        for (space, compressed) in [(70 * 1024, false), (8192, true)] {
            let data = png(space, compressed);
            let kinds = kinds(&blocks(&data).unwrap());
            assert_eq!(kinds, [BlockKind::Exif], "{space} {compressed}");
            let removed = remove_exif(&data).unwrap();
            assert!(blocks(&removed).unwrap().is_empty());
        }
    }
}

#[cfg(feature = "png-legacy")]
mod profile_text {
    use alloc::vec::Vec;

    use super::super::decode_raw_profile;

    #[test]
    fn the_length_line_takes_any_whitespace_and_nothing_else() {
        let mut text = b"\nexif\n".to_vec();
        text.resize(text.len() + 100_000, b' ');
        text.extend_from_slice(b"4 \n49492a00\n");
        assert_eq!(decode_raw_profile(&text, false, 1 << 20).unwrap(), b"II*\0");
        for bad in [
            &b"\nexif\n1 4\n49492a00\n"[..],
            b"\nexif\n\n",
            b"\nexif\n4x\n",
        ] {
            assert!(decode_raw_profile(bad, false, 1 << 20).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_compressed_profile_must_end_its_stream() {
        // Over 4 KiB of text, so the declared bytes come before the end.
        let mut text = b"\nexif\n4\n49492a00\n".to_vec();
        text.resize(text.len() + 8192, b' ');
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&text, 6);
        assert_eq!(
            decode_raw_profile(&compressed, true, 1 << 20).unwrap(),
            b"II*\0"
        );
        // Its checksum damaged, or cut before it: refused.
        let mut damaged = compressed.clone();
        let last = damaged.len() - 1;
        damaged[last] ^= 0xFF;
        let cut: Vec<u8> = compressed[..compressed.len() - 4].to_vec();
        for bad in [damaged, cut] {
            assert!(decode_raw_profile(&bad, true, 1 << 20).is_err());
        }
    }
}
