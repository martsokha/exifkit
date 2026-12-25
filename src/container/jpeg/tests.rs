mod locate {
    use alloc::vec::Vec;

    use super::super::walk::*;
    use super::super::*;
    use crate::container::Slice;
    use crate::test_util::files::jpeg::segment;
    use crate::test_util::internal::CountedInput;

    fn jpeg(segments: &[Vec<u8>]) -> Vec<u8> {
        let mut out = SOI.to_vec();
        for s in segments {
            out.extend_from_slice(s);
        }
        out.extend_from_slice(&[0xFF, SOS, 0, 2, 0xAB, 0xFF, EOI]);
        out
    }

    fn find(data: &[u8]) -> (Option<Range<u64>>, Diagnostics) {
        find_with(data, ImageDataScan::Always)
    }

    fn find_with(data: &[u8], scan: ImageDataScan) -> (Option<Range<u64>>, Diagnostics) {
        let mut diagnostics = Diagnostics::default();
        let found = Jpeg::open(&mut Slice(data), crate::Limits::DEFAULT)
            .locate(&mut diagnostics, scan)
            .unwrap()
            .exif;
        (found, diagnostics)
    }

    use alloc::vec;

    #[test]
    fn finds_exif_after_jfif_and_skips_xmp() {
        let data = jpeg(&[
            segment(0xE0, b"JFIF\0\x01\x02"),
            segment(APP1, b"http://ns.adobe.com/xap/1.0/\0<x/>"),
            segment(APP1, b"Exif\0\0II*\0\x08\0\0\0"),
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
    fn second_exif_is_reported() {
        let data = jpeg(&[
            segment(APP1, b"Exif\0\0II*\0\x08\0\0\0"),
            segment(APP1, b"Exif\0\0MM\0*\0\0\0\x08"),
        ]);
        let (found, diagnostics) = find(&data);
        assert_eq!(found.map(|r| r.start), Some(12));
        // At the second segment's start.
        assert_eq!(
            diagnostics.listed(),
            [(DiagnosticKind::DuplicateExif, Some(20))]
        );
    }

    #[test]
    fn quirky_headers() {
        // Reported at the header, the payload's start.
        let (found, d) = find(&jpeg(&[segment(APP1, b"ExifII*\0\x08\0\0\0")]));
        assert_eq!(found.map(|r| r.start), Some(10));
        assert_eq!(
            d.listed(),
            [(DiagnosticKind::NonStandardExifHeader, Some(6))]
        );
        let (found, d) = find(&jpeg(&[segment(APP1, b"Exif\0\xFFII*\0\x08\0\0\0")]));
        assert_eq!(found.map(|r| r.start), Some(12));
        assert_eq!(
            d.listed(),
            [(DiagnosticKind::NonStandardExifHeader, Some(6))]
        );
        // No Exif header at all: the TIFF block starts the payload (#35).
        for tiff in [&b"II*\0\x08\0\0\0"[..], b"MM\0*\0\0\0\x08"] {
            let (found, d) = find(&jpeg(&[segment(APP1, tiff)]));
            assert_eq!(found.map(|r| r.start), Some(6));
            assert_eq!(
                d.listed(),
                [(DiagnosticKind::NonStandardExifHeader, Some(6))]
            );
        }
        // Not a TIFF header: IFD0 would overlap it.
        let (found, d) = find(&jpeg(&[segment(APP1, b"II*\0\x04\0\0\0")]));
        assert_eq!(found, None);
        assert!(d.is_empty());
    }

    #[test]
    fn fill_bytes_and_restart_markers() {
        let mut data = SOI.to_vec();
        data.extend_from_slice(&[0xFF, 0xFF, 0xFF]);
        data.extend_from_slice(&[0xD0]); // RST0 after fill bytes
        data.extend(segment(APP1, b"Exif\0\0II*\0\x08\0\0\0"));
        let (found, diagnostics) = find(&data);
        assert!(found.is_some(), "{diagnostics:?}");
    }

    /// SOS, entropy data with stuffed bytes, a restart marker and fill
    /// bytes, then `between` (segments between scans), a second scan, and
    /// `after` before EOI.
    fn progressive(before: &[Vec<u8>], between: &[Vec<u8>], after: &[Vec<u8>]) -> Vec<u8> {
        let scan = [0xFF, SOS, 0, 3, 1, 0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD3, 0x56];
        let mut out = SOI.to_vec();
        before.iter().for_each(|s| out.extend_from_slice(s));
        out.extend_from_slice(&scan);
        between.iter().for_each(|s| out.extend_from_slice(s));
        out.extend_from_slice(&scan);
        out.extend_from_slice(&[0xFF, 0xFF]); // fill bytes before the next marker
        after.iter().for_each(|s| out.extend_from_slice(s));
        out.extend_from_slice(&[0xFF, EOI]);
        out
    }

    const EXIF: &[u8] = b"Exif\0\0II*\0\x08\0\0\0";

    #[test]
    fn finds_exif_after_the_scan_unless_told_not_to() {
        // The APP1 segment starts after one scan, or after a DHT segment and
        // two scans (with the fill bytes before its marker).
        for (data, at) in [
            (progressive(&[], &[segment(APP1, EXIF)], &[]), 14),
            (
                progressive(&[], &[segment(0xC4, &[0; 3])], &[segment(APP1, EXIF)]),
                33,
            ),
        ] {
            let (found, diagnostics) = find(&data);
            let range = found.unwrap();
            assert_eq!(&data[range.start as usize..range.end as usize], &EXIF[6..]);
            assert_eq!(
                diagnostics.listed(),
                [(DiagnosticKind::ExifAfterImageData, Some(at))]
            );
            // With nothing before the scan, the default looks past it too.
            assert_eq!(find_with(&data, ImageDataScan::WhenMissing).0, Some(range));
            let (found, diagnostics) = find_with(&data, ImageDataScan::Never);
            assert_eq!(found, None);
            assert!(diagnostics.is_empty());
        }
    }

    #[test]
    fn exif_before_the_scan_wins() {
        let data = progressive(
            &[segment(APP1, b"Exif\0\0MM\0*\0\0\0\x08")],
            &[],
            &[segment(APP1, EXIF)],
        );
        let (found, diagnostics) = find(&data);
        assert_eq!(found.map(|r| r.start), Some(12));
        // Both at the later APP1, from the fill bytes before its marker.
        assert_eq!(
            diagnostics.listed(),
            [
                (DiagnosticKind::ExifAfterImageData, Some(44)),
                (DiagnosticKind::DuplicateExif, Some(44))
            ]
        );
        // The default stops at the scan once it has Exif: the same block,
        // the later one unreported.
        let (found, diagnostics) = find_with(&data, ImageDataScan::WhenMissing);
        assert_eq!(found.map(|r| r.start), Some(12));
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn the_default_does_not_read_the_image_data_of_a_file_with_exif() {
        let mut data = SOI.to_vec();
        data.extend(segment(APP1, EXIF));
        data.extend_from_slice(&[0xFF, SOS, 0, 2]);
        data.resize(data.len() + (1 << 20), 0x11);
        data.extend_from_slice(&[0xFF, EOI]);
        let read = |scan| {
            let mut input = CountedInput::new(&data);
            let found = Jpeg::open(&mut input, crate::Limits::DEFAULT)
                .locate(&mut Diagnostics::default(), scan)
                .unwrap();
            assert!(found.exif.is_some());
            input.read
        };
        assert!(read(ImageDataScan::WhenMissing) < 1024);
        assert!(read(ImageDataScan::Always) > 1 << 20);
    }

    #[test]
    #[cfg(feature = "std")]
    fn the_default_reader_does_not_read_the_image_data_of_a_file_with_exif() {
        use crate::test_util::streams::CountedStream;
        use crate::{ExifReader, ImageDataScan};

        // Valid Exif (an empty IFD0) before 1 MiB of scan data.
        let mut data = SOI.to_vec();
        data.extend(segment(APP1, &[EXIF, &[0, 0, 0, 0, 0, 0]].concat()));
        data.extend_from_slice(&[0xFF, SOS, 0, 2]);
        data.resize(data.len() + (1 << 20), 0x11);
        data.extend_from_slice(&[0xFF, EOI]);
        let read = |reader: ExifReader| {
            let mut input = CountedStream::new(&data);
            reader.read_from(&mut input).unwrap();
            input.bytes_read()
        };
        // Past the segments, only what the stream reads ahead.
        let default = read(ExifReader::new());
        assert!(default < 64 * 1024, "{default} bytes read");
        let always = read(ExifReader::new().scan_image_data(ImageDataScan::Always));
        assert!(always > 1 << 20, "{always} bytes read");
    }

    /// [`Walk::next_marker`] over `data` from `from`.
    fn search(data: &[u8], from: usize) -> Option<u64> {
        Walk::new(&mut Slice(data), true)
            .next_marker(from as u64, data.len() as u64)
            .unwrap()
    }

    #[test]
    fn segments_between_scans_do_not_reread_the_scan() {
        // 16,384 empty COM segments between two scans, then a step of scan
        // data: each search for a marker must read little past it.
        let com = [0xFF, 0xFE, 0, 2];
        let mut data = SOI.to_vec();
        data.extend_from_slice(&[0xFF, SOS, 0, 2, 0x11]);
        for _ in 0..16_384 {
            data.extend_from_slice(&com);
        }
        data.extend_from_slice(&[0xFF, SOS, 0, 2]);
        data.resize(data.len() + SCAN_STEP, 0x11);
        data.extend(segment(APP1, EXIF));
        data.extend_from_slice(&[0xFF, EOI]);
        let mut input = CountedInput::new(&data);
        let mut diagnostics = Diagnostics::default();
        assert!(
            Jpeg::open(&mut input, crate::Limits::DEFAULT)
                .locate(&mut diagnostics, ImageDataScan::Always)
                .unwrap()
                .exif
                .is_some()
        );
        // The scan steps cover the file about once; marker and length
        // headers add a few bytes per segment.
        assert!(
            input.read < 2 * data.len() + 16 * 16_384,
            "read {} bytes of {}",
            input.read,
            data.len()
        );
    }

    #[test]
    fn markers_are_found_across_scan_steps() {
        // Entropy data longer than a step, with an `FF 00` and a run of fill
        // bytes straddling each step boundary: the small first steps, and
        // the full ones.
        let full = [SCAN_STEP - 1, SCAN_STEP, SCAN_STEP + 1, 3 * SCAN_STEP + 7];
        for split in (1..300).chain(full) {
            let mut data = SOI.to_vec();
            data.extend_from_slice(&[0xFF, SOS, 0, 2]);
            let start = data.len();
            data.resize(start + split - 1, 0x11);
            data.extend_from_slice(&[0xFF, 0x00, 0x22, 0xFF, 0xFF, 0xFF]);
            data.extend(segment(APP1, EXIF));
            data.extend_from_slice(&[0xFF, EOI]);
            let marker = data.len() - 2 - segment(APP1, EXIF).len() - 3;
            assert_eq!(
                search(&data, start),
                Some(marker as u64),
                "split at {split}"
            );
            assert!(find(&data).0.is_some(), "split at {split}");
        }
        // A file ending in entropy data or `FF` bytes has no next marker.
        assert_eq!(search(&[1, 2, 0xFF], 0), None);
        assert_eq!(search(&[0xFF; 3], 0), None);
        assert_eq!(search(&[0xFF, 0x00], 0), None);
        let all_ff = vec![0xFF; 2 * SCAN_STEP + 3];
        assert_eq!(search(&all_ff, 0), None);
    }

    #[test]
    fn stops_at_eoi_and_handles_truncation() {
        // Data after EOI (a secondary MPF image, say) is not this image's.
        let mut data = jpeg(&[]);
        data.extend(segment(APP1, EXIF));
        assert_eq!(find(&data).0, None);
        // A scan that runs to the end of the file.
        let mut open = SOI.to_vec();
        open.extend_from_slice(&[0xFF, SOS, 0, 2, 1, 2, 0xFF]);
        assert_eq!(find(&open).0, None);

        let mut cut = SOI.to_vec();
        cut.extend(segment(APP1, b"Exif\0\0II*\0\x08\0\0\0\x01\x02\x03"));
        cut.truncate(cut.len() - 2);
        let (found, diagnostics) = find(&cut);
        let found = found.unwrap();
        assert_eq!(found.end, cut.len() as u64);
        // Once, at the segment the file ends inside.
        assert_eq!(
            diagnostics.listed(),
            [(DiagnosticKind::TruncatedContainer, Some(2))]
        );

        // Any segment before the scan, not only an Exif one.
        let mut cut = SOI.to_vec();
        cut.extend(segment(APP1, b"Exif\0\0II*\0\x08\0\0\0"));
        let at = cut.len() as u64;
        cut.extend(segment(APP2, b"ICC_PROFILE\0\x01\x01abc"));
        cut.truncate(cut.len() - 2);
        assert_eq!(
            find(&cut).1.listed(),
            [(DiagnosticKind::TruncatedContainer, Some(at))]
        );
        // A file that ends between two segments, before the scan: where it
        // ends.
        let mut cut = SOI.to_vec();
        cut.extend(segment(APP1, b"Exif\0\0II*\0\x08\0\0\0"));
        let len = cut.len() as u64;
        assert_eq!(
            find(&cut).1.listed(),
            [(DiagnosticKind::TruncatedContainer, Some(len))]
        );
    }

    #[test]
    fn a_cut_scan_header_is_truncation_however_far_the_walk_goes() {
        let exif = segment(APP1, b"Exif\0\0II*\0\x08\0\0\0\0\0\0\0");
        let with = |tail: &[u8]| {
            let mut data = SOI.to_vec();
            data.extend(&exif);
            data.extend_from_slice(tail);
            data
        };
        let scans = [
            ImageDataScan::Always,
            ImageDataScan::WhenMissing,
            ImageDataScan::Never,
        ];
        // No length, half of one, one too short, one past the end.
        for tail in [
            &[0xFF, SOS][..],
            &[0xFF, SOS, 0],
            &[0xFF, SOS, 0, 1],
            &[0xFF, SOS, 0, 12, 1, 2],
        ] {
            let data = with(tail);
            let at = (SOI.len() + exif.len()) as u64;
            for scan in scans {
                let (found, diagnostics) = find_with(&data, scan);
                assert!(found.is_some(), "{tail:?} {scan:?}");
                assert_eq!(
                    diagnostics.listed(),
                    [(DiagnosticKind::TruncatedContainer, Some(at))],
                    "{tail:?} {scan:?}"
                );
            }
            // The default reader reports it, and a strict one fails.
            let (_, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
            assert_eq!(
                diagnostics.listed(),
                [(DiagnosticKind::TruncatedContainer, Some(at))]
            );
            assert!(crate::ExifReader::new().strict(true).read(&data).is_err());
        }
        // A whole header is not, whether the scan after it is read or not.
        let data = with(&[0xFF, SOS, 0, 3, 1, 0xAB]);
        for scan in scans {
            let (_, diagnostics) = find_with(&data, scan);
            assert!(diagnostics.is_empty(), "{scan:?}: {diagnostics:?}");
        }
    }

    #[test]
    fn garbage_never_loops() {
        assert_eq!(find(&[0xFF, 0xD8, 0xFF, 0xE1, 0, 0]).0, None);
        assert_eq!(find(&[0xFF, 0xD8, 0x00, 0x00]).0, None);
        assert_eq!(find(&[0xFF, 0xD8, 0xFF, 0xFF, 0xFF]).0, None);
    }
}

mod splice {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::super::walk::*;
    use super::super::write::MAX_TIFF;
    use super::super::*;
    use crate::container::{Slice, splice};
    use crate::test_util::files::jpeg::segment;
    use crate::test_util::files::tiff::{Tiff, UNDEFINED};
    use crate::test_util::files::{EMPTY_TIFF, EMPTY_TIFF_BE};

    fn exif(tiff: &[u8]) -> Vec<u8> {
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(tiff);
        segment(APP1, &payload)
    }

    /// SOI, the given segments, then a scan with entropy data and EOI.
    fn jpeg(segments: &[Vec<u8>]) -> Vec<u8> {
        let mut out = SOI.to_vec();
        for s in segments {
            out.extend_from_slice(s);
        }
        out.extend_from_slice(&[0xFF, SOS, 0, 4, 1, 2, 0xAB, 0xFF, 0x00, 0xCD, 0xFF, EOI]);
        out
    }

    fn jfif() -> Vec<u8> {
        segment(APP0, b"JFIF\0\x01\x02")
    }

    #[test]
    fn replaces_exif_in_place() {
        let dqt = segment(0xDB, &[0; 5]);
        let original = jpeg(&[jfif(), exif(EMPTY_TIFF), dqt.clone()]);
        let out = splice(&original, Some(EMPTY_TIFF_BE)).unwrap();
        assert_eq!(out, jpeg(&[jfif(), exif(EMPTY_TIFF_BE), dqt]));
    }

    #[test]
    fn inserts_after_jfif() {
        let dqt = segment(0xDB, &[0; 5]);
        let out = splice(&jpeg(&[jfif(), dqt.clone()]), Some(EMPTY_TIFF)).unwrap();
        assert_eq!(out, jpeg(&[jfif(), exif(EMPTY_TIFF), dqt.clone()]));
        // Without JFIF it goes right after SOI.
        let out = splice(&jpeg(core::slice::from_ref(&dqt)), Some(EMPTY_TIFF)).unwrap();
        assert_eq!(out, jpeg(&[exif(EMPTY_TIFF), dqt]));
    }

    #[test]
    fn removes_every_exif_segment_and_keeps_xmp() {
        let xmp = segment(APP1, b"http://ns.adobe.com/xap/1.0/\0<x/>");
        let original = jpeg(&[jfif(), exif(EMPTY_TIFF), xmp.clone(), exif(EMPTY_TIFF_BE)]);
        assert_eq!(
            splice(&original, None).unwrap(),
            jpeg(&[jfif(), xmp.clone()])
        );
        // Writing replaces the first and removes the duplicate: a reader
        // does not take it, so it would keep what the model no longer holds.
        let out = splice(&original, Some(EMPTY_TIFF_BE)).unwrap();
        assert_eq!(out, jpeg(&[jfif(), exif(EMPTY_TIFF_BE), xmp]));
    }

    /// SOI, `before`, a scan, `between`, a second scan, `after`, EOI and a
    /// trailing secondary image.
    fn progressive(before: &[Vec<u8>], between: &[Vec<u8>], after: &[Vec<u8>]) -> Vec<u8> {
        let scan = [0xFF, SOS, 0, 3, 1, 0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD3, 0x56];
        let mut out = SOI.to_vec();
        before.iter().for_each(|s| out.extend_from_slice(s));
        out.extend_from_slice(&scan);
        between.iter().for_each(|s| out.extend_from_slice(s));
        out.extend_from_slice(&scan);
        after.iter().for_each(|s| out.extend_from_slice(s));
        out.extend_from_slice(&[0xFF, EOI, 0xFF, 0xD8, 0xAA]);
        out
    }

    #[test]
    fn removes_exif_after_and_between_scans() {
        let dht = segment(0xC4, &[0; 3]);
        let original = progressive(
            &[jfif(), exif(EMPTY_TIFF)],
            &[exif(EMPTY_TIFF_BE), dht.clone()],
            &[exif(EMPTY_TIFF)],
        );
        assert_eq!(
            splice(&original, None).unwrap(),
            progressive(&[jfif()], core::slice::from_ref(&dht), &[])
        );
        // Writing replaces the first and removes the later ones.
        assert_eq!(
            splice(&original, Some(EMPTY_TIFF_BE)).unwrap(),
            progressive(&[jfif(), exif(EMPTY_TIFF_BE)], &[dht], &[])
        );
    }

    #[test]
    fn a_bad_length_after_the_scan_does_not_hide_later_exif() {
        // `FF C4 00 01`: a marker with an impossible length, then Exif.
        let mut original = progressive(&[jfif()], &[], &[]);
        let eoi = original.len() - 5;
        let mut tail = vec![0xFF, 0xC4, 0, 1];
        tail.extend(exif(EMPTY_TIFF));
        original.splice(eoi..eoi, tail);
        let out = splice(&original, None).unwrap();
        assert_eq!(out.len(), original.len() - exif(EMPTY_TIFF).len());
        assert!(matches!(
            crate::ExifReader::new().read(&out),
            Err(Error::NoExif)
        ));
        assert!(crate::ExifReader::new().read(&original).is_ok());
    }

    #[test]
    fn exif_only_after_the_scan_moves_before_it() {
        let original = progressive(&[jfif()], &[], &[exif(EMPTY_TIFF)]);
        assert_eq!(
            splice(&original, Some(EMPTY_TIFF_BE)).unwrap(),
            progressive(&[jfif(), exif(EMPTY_TIFF_BE)], &[], &[])
        );
    }

    #[test]
    fn mpf_follows_removal_after_the_scan() {
        let exif_len = exif(EMPTY_TIFF).len() as u32;
        let original = progressive(&[mpf(1000)], &[], &[exif(EMPTY_TIFF)]);
        assert_eq!(
            mpf_fields(&splice(&original, None).unwrap()),
            (PRIMARY - exif_len, 1000 - exif_len)
        );
        // Moved to the front, ahead of the MPF segment: only the removal
        // behind it moves the offset, and the primary image keeps its size.
        assert_eq!(
            mpf_fields(&splice(&original, Some(EMPTY_TIFF)).unwrap()),
            (PRIMARY, 1000 - exif_len)
        );
    }

    #[test]
    fn too_large_is_an_error_not_a_corrupt_file() {
        let original = jpeg(&[jfif()]);
        let big = vec![0u8; MAX_TIFF + 1];
        assert!(matches!(
            splice(&original, Some(&big)),
            Err(Error::TooLarge { max: MAX_TIFF, .. })
        ));
        assert!(splice(&original, Some(&big[..MAX_TIFF])).is_ok());
    }

    /// The primary image size an [`mpf`] segment records.
    pub(super) const PRIMARY: u32 = 5000;

    /// An MPF segment whose MP Index lists the primary image (offset 0,
    /// [`PRIMARY`] bytes) and one secondary image at `offset`.
    pub(super) fn mpf(offset: u32) -> Vec<u8> {
        // Each MP entry: attributes, size, offset, two dependent images.
        let mut entries = Vec::new();
        for (size, entry_offset) in [(PRIMARY, 0u32), (0, offset)] {
            entries.extend_from_slice(&[0; 4]);
            entries.extend_from_slice(&size.to_be_bytes());
            entries.extend_from_slice(&entry_offset.to_be_bytes());
            entries.extend_from_slice(&[0; 4]);
        }
        let mut t = Tiff::big_endian();
        let at = t.blob(&entries);
        let count = u32::try_from(entries.len()).unwrap();
        let index = t.ifd(&[(0xB002, UNDEFINED, count, at)], 0);
        let mut payload = b"MPF\0".to_vec();
        payload.extend_from_slice(&t.root(index));
        segment(APP2, &payload)
    }

    /// The primary image size and the secondary image offset the MPF
    /// segment of `data` records.
    pub(super) fn mpf_fields(data: &[u8]) -> (u32, u32) {
        all_mpf_fields(data)[0]
    }

    /// [`mpf_fields`] of every MPF segment of `data`, in file order.
    pub(super) fn all_mpf_fields(data: &[u8]) -> Vec<(u32, u32)> {
        let mut input = Slice(data);
        let mut jpeg = Jpeg::open(&mut input, crate::Limits::DEFAULT);
        let (segments, _) = jpeg.segments(data.len() as u64, true).unwrap();
        segments
            .iter()
            .filter(|s| jpeg.is_mpf(s).unwrap())
            .map(|s| {
                let mp = &data[s.marker_at as usize + 8..s.end as usize];
                let u32_at = |at: u32| {
                    let at = at as usize;
                    u32::from_be_bytes(mp[at..at + 4].try_into().unwrap())
                };
                // The MP Index IFD, then where its MPEntry values are.
                let entries = u32_at(Tiff::field(u32_at(4), 0));
                (u32_at(entries + 4), u32_at(entries + 16 + 8))
            })
            .collect()
    }

    #[test]
    fn mpf_follows_exif_changes() {
        let exif_len = exif(EMPTY_TIFF).len() as u32;
        // Exif after MPF: the secondary image moves, so its offset changes,
        // and the primary image grows or shrinks with it.
        let original = jpeg(&[mpf(1000), exif(EMPTY_TIFF)]);
        let bigger = [EMPTY_TIFF, &[0u8; 10]].concat();
        let out = splice(&original, Some(&bigger)).unwrap();
        assert_eq!(mpf_fields(&out), (PRIMARY + 10, 1010));
        assert_eq!(
            mpf_fields(&splice(&original, None).unwrap()),
            (PRIMARY - exif_len, 1000 - exif_len)
        );
        // Exif before MPF: both move together, so the offset stays, but the
        // primary image still grows.
        let original = jpeg(&[exif(EMPTY_TIFF), mpf(1000)]);
        let out = splice(&original, Some(&bigger)).unwrap();
        assert_eq!(mpf_fields(&out), (PRIMARY + 10, 1000));
        // Inserted where there was none.
        let original = jpeg(&[mpf(1000)]);
        let out = splice(&original, Some(EMPTY_TIFF)).unwrap();
        assert_eq!(mpf_fields(&out), (PRIMARY + exif_len, 1000));
        // A primary size that cannot shrink that far is left alone; the
        // offset is still fixed.
        let mut tiny = jpeg(&[mpf(1000), exif(EMPTY_TIFF)]);
        let size_at = tiny
            .windows(4)
            .position(|w| w == PRIMARY.to_be_bytes())
            .unwrap();
        tiny[size_at..size_at + 4].copy_from_slice(&1u32.to_be_bytes());
        assert_eq!(
            mpf_fields(&splice(&tiny, None).unwrap()),
            (1, 1000 - exif_len)
        );
    }

    #[test]
    fn xmp_and_icc_are_read_from_a_truncated_file() {
        let xmp_segment = segment(APP1, &[XMP_SIGNATURE, b"<x:xmpmeta/>"].concat());
        let mut data = SOI.to_vec();
        data.extend(icc(1, 1, b"icc!"));
        data.extend(xmp_segment);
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
    fn scan_data_is_copied_verbatim_and_broken_files_refused() {
        let original = jpeg(&[jfif()]);
        let out = splice(&original, Some(EMPTY_TIFF)).unwrap();
        let scan = original.iter().position(|&b| b == SOS).unwrap() - 1;
        assert!(out.ends_with(&original[scan..]));
        let mut cut = jpeg(&[jfif(), exif(EMPTY_TIFF)]);
        cut.truncate(8);
        assert!(matches!(
            splice(&cut, Some(EMPTY_TIFF_BE)),
            Err(Error::Malformed { .. })
        ));
    }

    fn icc(seq: u8, count: u8, body: &[u8]) -> Vec<u8> {
        let mut payload = ICC_SIGNATURE.to_vec();
        payload.extend_from_slice(&[seq, count]);
        payload.extend_from_slice(body);
        segment(APP2, &payload)
    }

    #[test]
    fn extracts_xmp_and_joins_icc_in_sequence_order() {
        let xmp_segment = segment(APP1, &[XMP_SIGNATURE, b"<x:xmpmeta/>"].concat());
        let data = jpeg(&[
            jfif(),
            exif(EMPTY_TIFF),
            xmp_segment,
            icc(2, 2, b"world"),
            icc(1, 2, b"hello "),
        ]);
        assert_eq!(
            crate::container::xmp(&data).unwrap().as_deref(),
            Some(&b"<x:xmpmeta/>"[..])
        );
        assert_eq!(
            crate::container::icc_profile(&data).unwrap().as_deref(),
            Some(&b"hello world"[..])
        );
        assert_eq!(crate::container::xmp(&jpeg(&[jfif()])).unwrap(), None);
        assert_eq!(
            crate::container::icc_profile(&jpeg(&[jfif()])).unwrap(),
            None
        );
        // A missing or repeated segment is an error, not a corrupt profile.
        // 255 segments (the most a count byte allows) must not overflow.
        let all: Vec<_> = (1..=255).map(|seq| icc(seq, 255, b"x")).collect();
        assert_eq!(
            crate::container::icc_profile(&jpeg(&all))
                .unwrap()
                .map(|p| p.len()),
            Some(255)
        );
        for broken in [
            vec![icc(1, 2, b"a")],
            vec![icc(1, 2, b"a"), icc(1, 2, b"b")],
            vec![icc(1, 1, b"a"), icc(2, 2, b"b")],
        ] {
            assert!(matches!(
                crate::container::icc_profile(&jpeg(&broken)),
                Err(Error::Malformed { .. })
            ));
        }
        // Writing Exif leaves both alone.
        let written = splice(&data, Some(EMPTY_TIFF_BE)).unwrap();
        assert_eq!(
            crate::container::xmp(&written).unwrap().as_deref(),
            Some(&b"<x:xmpmeta/>"[..])
        );
        assert_eq!(
            crate::container::icc_profile(&written).unwrap().as_deref(),
            Some(&b"hello world"[..])
        );
    }
}

mod blocks {
    use alloc::vec;
    use alloc::vec::Vec;

    use crate::container::blocks::tests::*;
    use crate::container::{Block, BlockKind, blocks, retain_blocks};
    use crate::test_util::files::jpeg::segment;

    pub(super) const SCAN: &[u8] = &[0xFF, 0xDA, 0, 3, 1, 0x12, 0xFF, 0x00, 0x34];

    /// Every kind of block, before the scan, between two scans, and
    /// after EOI.
    fn sample() -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        for (marker, payload) in [
            (0xE0, &b"JFIF\0\x01\x02"[..]),
            (0xE1, b"Exif\0\0II*\0\x08\0\0\0"),
            (0xE1, b"http://ns.adobe.com/xap/1.0/\0<x/>"),
            (0xE1, b"http://ns.adobe.com/xmp/extension/\0part"),
            (0xE2, b"ICC_PROFILE\0\x01\x01icc"),
            (0xE2, b"MPF\0MM\0*"),
            (0xEC, b"Ducky\0\0"),
            (0xED, b"Photoshop 3.0\08BIM"),
            (0xEE, b"Adobe\0\x64\0\0\0\0\x01"),
            (0xFE, b"a comment"),
            (0xDB, &[0; 5]),
        ] {
            out.extend(segment(marker, payload));
        }
        out.extend_from_slice(SCAN);
        out.extend(segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<y/>"));
        out.extend_from_slice(SCAN);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xD9]); // a secondary image
        out
    }

    #[test]
    fn lists_every_block_in_order() {
        use BlockKind::*;
        let data = sample();
        let found = blocks(&data).unwrap();
        assert_eq!(
            kinds(&found),
            [
                Jfif,
                Exif,
                Xmp,
                ExtendedXmp,
                Icc,
                Mpf,
                JpegApp(12),
                Photoshop,
                Adobe,
                Comment,
                Xmp,
                Trailer
            ]
        );
        assert_eq!(found[0].range.start, 2);
        assert_eq!(found.last().unwrap().range.end, data.len() as u64);
    }

    #[test]
    fn jfif_thumbnails_and_jfxx_go_but_jfif_stays() {
        use BlockKind::*;
        // JFIF 1.02, 72×72 dpi, a 2×1 RGB thumbnail; then a JFXX segment.
        let header = b"JFIF\0\x01\x02\x01\0\x48\0\x48";
        let mut jfif = header.to_vec();
        jfif.extend_from_slice(&[2, 1, 10, 20, 30, 40, 50, 60]);
        let mut data = vec![0xFF, 0xD8];
        data.extend(segment(0xE0, &jfif));
        data.extend(segment(0xE0, b"JFXX\0\x13\xFF\xD8\xFF\xD9"));
        data.extend_from_slice(SCAN);
        data.extend_from_slice(&[0xFF, 0xD9]);
        let found = blocks(&data).unwrap();
        assert_eq!(kinds(&found), [Jfif, JfifThumbnail, Jfxx]);
        // The thumbnail is its 2×1 pixels, inside the JFIF segment.
        assert_eq!(found[1].range.end - found[1].range.start, 6);
        assert!(found[0].range.start < found[1].range.start);
        assert_eq!(found[0].range.end, found[1].range.end);

        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(kinds(&removed), [JfifThumbnail, Jfxx]);
        let mut bare = header.to_vec();
        bare.extend_from_slice(&[0, 0]);
        let mut expected = vec![0xFF, 0xD8];
        expected.extend(segment(0xE0, &bare));
        expected.extend_from_slice(SCAN);
        expected.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(out, expected);
        assert_eq!(kinds(&blocks(&out).unwrap()), [Jfif]);

        // Dropping the JFIF segment takes its thumbnail with it, even if
        // `keep` keeps the thumbnail; the segment is cut once.
        let mut without = vec![0xFF, 0xD8];
        without.extend_from_slice(SCAN);
        without.extend_from_slice(&[0xFF, 0xD9]);
        for keep_thumbnail in [true, false] {
            let (out, removed) =
                retain_blocks(&data, |block| block.kind == JfifThumbnail && keep_thumbnail)
                    .unwrap();
            assert_eq!(kinds(&removed), [Jfif, JfifThumbnail, Jfxx]);
            assert_eq!(out, without);
        }
    }

    #[test]
    fn strips_all_but_rendering_blocks() {
        let data = sample();
        for (keep, keeps_exif) in [(rendering as fn(&Block) -> bool, false), (with_exif, true)] {
            let (out, removed) = retain_blocks(&data, keep).unwrap();
            assert_clean(&out, keep);
            assert!(removed.iter().all(|block| !keep(block)));
            let removed_len: u64 = removed.iter().map(|b| b.range.end - b.range.start).sum();
            assert_eq!(out.len() as u64, data.len() as u64 - removed_len);
            // The scans and the structure are untouched.
            assert_eq!(out.windows(SCAN.len()).filter(|w| *w == SCAN).count(), 2);
            assert!(out.ends_with(&[0xFF, 0xD9]));
            assert_eq!(
                blocks(&out)
                    .unwrap()
                    .iter()
                    .any(|b| b.kind == BlockKind::Exif),
                keeps_exif
            );
        }
        // Nothing left to remove: the file comes back as it was.
        let (out, _) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(retain_blocks(&out, rendering).unwrap(), (out, vec![]));
    }

    #[test]
    fn keep_sees_every_block_in_order() {
        use BlockKind::*;
        // JFIF with a thumbnail, then Exif. The answers, in order: reject
        // JFIF, keep its thumbnail (it goes with JFIF anyway), reject Exif.
        let mut jfif = b"JFIF\0\x01\x02\x01\0\x48\0\x48".to_vec();
        jfif.extend_from_slice(&[1, 1, 10, 20, 30]);
        let mut data = vec![0xFF, 0xD8];
        data.extend(segment(0xE0, &jfif));
        data.extend(segment(0xE1, b"Exif\0\0II*\0\x08\0\0\0"));
        data.extend_from_slice(SCAN);
        data.extend_from_slice(&[0xFF, 0xD9]);
        let mut answers = [false, true, false].into_iter();
        let mut seen = Vec::new();
        let (_, removed) = retain_blocks(&data, |block| {
            seen.push(block.kind);
            answers.next().unwrap()
        })
        .unwrap();
        assert_eq!(seen, [Jfif, JfifThumbnail, Exif]);
        assert_eq!(kinds(&removed), [Jfif, JfifThumbnail, Exif]);
    }

    /// SOI, `segments`, a scan, EOI, and a 4-byte secondary image.
    fn with_secondary(segments: &[Vec<u8>]) -> Vec<u8> {
        let mut data = vec![0xFF, 0xD8];
        for s in segments {
            data.extend_from_slice(s);
        }
        data.extend_from_slice(SCAN);
        data.extend_from_slice(&[0xFF, 0xD9]);
        data.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xD9]);
        data
    }

    #[test]
    fn mpf_goes_with_the_trailer_it_indexes() {
        use BlockKind::*;
        let data = with_secondary(&[super::splice::mpf(1000)]);
        // Keeping MPF but not the images it indexes: MPF goes too.
        let (out, removed) = retain_blocks(&data, |block| block.kind != Trailer).unwrap();
        assert_eq!(kinds(&removed), [Mpf, Trailer]);
        assert!(blocks(&out).unwrap().is_empty());
    }

    #[test]
    fn a_kept_mpf_index_follows_the_cut() {
        use BlockKind::*;

        use super::splice::{PRIMARY, mpf, mpf_fields};
        let comment = segment(0xFE, b"a comment");
        let cut = comment.len() as u32;
        // A comment after MPF: the secondary image moves closer, and the
        // primary image shrinks.
        let data = with_secondary(&[mpf(1000), comment.clone()]);
        let (out, removed) = retain_blocks(&data, |block| block.kind != Comment).unwrap();
        assert_eq!(kinds(&removed), [Comment]);
        assert_eq!(mpf_fields(&out), (PRIMARY - cut, 1000 - cut));
        assert_eq!(out.len(), data.len() - cut as usize);
        // A comment before MPF: the offset stays, the primary image shrinks.
        let data = with_secondary(&[comment.clone(), mpf(1000)]);
        let (out, _) = retain_blocks(&data, |block| block.kind != Comment).unwrap();
        assert_eq!(mpf_fields(&out), (PRIMARY - cut, 1000));
        // Fill bytes before the MPF marker: it is still found and patched.
        let data = with_secondary(&[[&[0xFF, 0xFF][..], &mpf(1000)].concat(), comment.clone()]);
        let (out, _) = retain_blocks(&data, |block| block.kind != Comment).unwrap();
        assert_eq!(mpf_fields(&out), (PRIMARY - cut, 1000 - cut));
        // Nothing cut before EOI: copied as it is.
        let data = with_secondary(&[mpf(1000)]);
        let (out, removed) = retain_blocks(&data, |_| true).unwrap();
        assert!(removed.is_empty());
        assert_eq!(out, data);
    }

    #[test]
    #[cfg(feature = "std")]
    fn a_streamed_strip_walks_the_file_once() {
        // A comment, then 1 MB of scan data: the walk reads the scan once,
        // searching it for markers, and the copy once.
        let mut data = vec![0xFF, 0xD8];
        data.extend(segment(0xFE, b"a comment"));
        data.extend_from_slice(&[0xFF, 0xDA, 0, 3, 1]);
        data.resize(data.len() + (1 << 20), 0x12);
        data.extend_from_slice(&[0xFF, 0xD9]);
        let mut src = crate::test_util::streams::CountedStream::new(&data);
        let mut out = Vec::new();
        crate::container::retain_blocks_stream(&mut src, &mut out, |b| {
            b.kind != BlockKind::Comment
        })
        .unwrap();
        assert_eq!(out.len(), data.len() - segment(0xFE, b"a comment").len());
        let read = src.bytes_read();
        assert!(read < data.len() * 5 / 2, "read {read} bytes");
    }

    #[test]
    fn the_first_kept_mpf_index_is_patched() {
        use BlockKind::*;

        use super::splice::{PRIMARY, mpf, mpf_fields};
        // Two MPF segments; the first is removed, so the second is the one
        // readers use and is patched, for a comment after it cut too.
        let comment = segment(0xFE, b"a comment");
        let data = with_secondary(&[mpf(1000), mpf(1000), comment.clone()]);
        let listed = blocks(&data).unwrap();
        let first = listed[0].range.clone();
        let (out, removed) =
            retain_blocks(&data, |b| b.range != first && b.kind != Comment).unwrap();
        assert_eq!(kinds(&removed), [Mpf, Comment]);
        let (first, cut) = ((first.end - first.start) as u32, comment.len() as u32);
        assert_eq!(mpf_fields(&out), (PRIMARY - first - cut, 1000 - cut));
    }

    #[test]
    fn every_mpf_segment_is_patched_by_strip_and_write() {
        use super::splice::{PRIMARY, all_mpf_fields, mpf};
        let comment = segment(0xFE, b"a comment");
        let cut = comment.len() as u32;
        // A comment between two MPF segments: the first's secondary image
        // moves closer, the second's does not; both see the primary shrink.
        let data = with_secondary(&[mpf(1000), comment.clone(), mpf(1000)]);
        let (out, _) = retain_blocks(&data, |b| b.kind != BlockKind::Comment).unwrap();
        assert_eq!(
            all_mpf_fields(&out),
            [(PRIMARY - cut, 1000 - cut), (PRIMARY - cut, 1000)]
        );
        // A write growing the Exif segment between them patches both the
        // same way.
        let small = crate::test_util::files::EMPTY_TIFF;
        let exif = segment(0xE1, &[&b"Exif\0\0"[..], small].concat());
        let data = with_secondary(&[mpf(1000), exif, mpf(1000)]);
        let bigger = [small, &[0u8; 10]].concat();
        let out = crate::container::splice(&data, Some(&bigger)).unwrap();
        assert_eq!(
            all_mpf_fields(&out),
            [(PRIMARY + 10, 1000 + 10), (PRIMARY + 10, 1000)]
        );
    }

    #[test]
    fn the_marker_is_found_past_any_fill() {
        use super::super::Jpeg;
        use crate::container::Slice;
        use crate::container::dispatch::Container;

        // 1,000 fill bytes, then the marker: found across read steps.
        let mut data = vec![0xFF; 1000];
        data.extend_from_slice(&[0xE2, 0, 2]);
        let range = 0..data.len() as u64;
        assert_eq!(
            Jpeg::open(&mut Slice(&data), crate::Limits::DEFAULT)
                .marker_in(&range)
                .unwrap(),
            Some(999)
        );
        // Nothing but fill, or no 0xFF before the marker byte: none.
        assert_eq!(
            Jpeg::open(&mut Slice(&[0xFF; 8]), crate::Limits::DEFAULT)
                .marker_in(&(0..8))
                .unwrap(),
            None
        );
        assert_eq!(
            Jpeg::open(&mut Slice(&[0xE2, 0]), crate::Limits::DEFAULT)
                .marker_in(&(0..2))
                .unwrap(),
            None
        );
        // A strip patches an MPF segment behind such a run.
        use super::splice::{PRIMARY, mpf, mpf_fields};
        let comment = segment(0xFE, b"a comment");
        let filled = [vec![0xFF; 1000], mpf(1000)].concat();
        let data = with_secondary(&[filled, comment.clone()]);
        let (out, _) = retain_blocks(&data, |b| b.kind != BlockKind::Comment).unwrap();
        let cut = comment.len() as u32;
        assert_eq!(mpf_fields(&out), (PRIMARY - cut, 1000 - cut));
    }

    #[test]
    fn many_mpf_copies_and_cuts_are_patched_in_one_pass() {
        use super::splice::{all_mpf_fields, mpf};
        // 20,000 MPF segments, each followed by a comment: stripping the
        // comments patches every segment by the comments after it.
        const COUNT: u32 = 20_000;
        let comment = segment(0xFE, b"c");
        let cut = comment.len() as u32;
        let segments: Vec<Vec<u8>> = (0..COUNT)
            .flat_map(|_| [mpf(u32::MAX / 2), comment.clone()])
            .collect();
        let data = with_secondary(&segments);
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Comment).unwrap();
        assert_eq!(removed.len(), COUNT as usize);
        // The secondary-image offsets: the first segment's moves by every
        // comment, the last one's by the one after it. (The builder's
        // primary size is too small for 20,000 cuts, so it stays.)
        let offsets: Vec<u32> = all_mpf_fields(&out).iter().map(|&(_, o)| o).collect();
        assert_eq!(offsets.len(), COUNT as usize);
        assert_eq!(offsets[0], u32::MAX / 2 - COUNT * cut);
        assert_eq!(offsets[COUNT as usize - 1], u32::MAX / 2 - cut);
    }

    #[test]
    fn a_plan_holds_no_mpf_segment() {
        use super::splice::mpf;
        use crate::container::dispatch::Container;
        use crate::container::{InputExt, Slice};
        // 64 MPF segments padded near 64 KiB each, and a comment after them:
        // the strip's plan patches every one, but holds none of their bytes.
        let big = |n: u32| {
            let mut segment = mpf(n);
            let len = u16::from_be_bytes([segment[2], segment[3]]);
            let pad = 60_000 - usize::from(len);
            segment.resize(segment.len() + pad, 0);
            let len = u16::try_from(segment.len() - 2).unwrap().to_be_bytes();
            segment[2..4].copy_from_slice(&len);
            segment
        };
        let mut segments: Vec<Vec<u8>> = (0..64).map(|_| big(1000)).collect();
        segments.push(segment(0xFE, b"a comment"));
        let data = with_secondary(&segments);
        let listed = blocks(&data).unwrap();
        let removed: Vec<Block> = listed
            .iter()
            .filter(|b| b.kind == BlockKind::Comment)
            .cloned()
            .collect();
        let mut input = Slice(&data);
        let len = input.known_len().unwrap();
        let pieces = super::super::Jpeg::open(&mut input, crate::Limits::DEFAULT)
            .remove_blocks(&listed, &removed)
            .unwrap();
        assert_eq!(pieces.held(), 0);
        // Written out, each segment is patched.
        let out = pieces.to_vec(&mut Slice(&data)).unwrap();
        assert_eq!(
            out.len() as u64,
            len - segment(0xFE, b"a comment").len() as u64
        );
        let fields = super::splice::all_mpf_fields(&out);
        assert_eq!(fields.len(), 64);
        let cut = segment(0xFE, b"a comment").len() as u32;
        assert!(fields.iter().all(|&(_, o)| o == 1000 - cut));
    }

    /// A JPEG with three Exif segments, each with its own Artist: two
    /// before the scan, one after it.
    fn three_exif() -> Vec<u8> {
        let tiff = |artist: &str| {
            let mut exif = crate::Exif::new();
            exif.insert(crate::ifd::Entry::new(
                crate::tag::Tag::ARTIST,
                crate::value::Value::ascii(artist),
            ))
            .unwrap();
            [
                &b"Exif\0\0"[..],
                &crate::ExifWriter::new().encode(&exif).unwrap(),
            ]
            .concat()
        };
        let mut data = vec![0xFF, 0xD8];
        data.extend(segment(0xE1, &tiff("FIRSTARTIST")));
        data.extend(segment(0xE1, &tiff("SECONDARTIST")));
        data.extend_from_slice(SCAN);
        data.extend(segment(0xE1, &tiff("AFTERSCAN")));
        data.extend_from_slice(SCAN);
        data.extend_from_slice(&[0xFF, 0xD9]);
        data
    }

    #[test]
    fn only_the_exif_a_reader_takes_is_exif() {
        use BlockKind::*;
        let data = three_exif();
        let found = blocks(&data).unwrap();
        assert_eq!(kinds(&found), [Exif, DuplicateExif, DuplicateExif]);
        // Keeping Exif keeps only what a reader reads.
        let (out, removed) = retain_blocks(&data, with_exif).unwrap();
        assert_eq!(kinds(&removed), [DuplicateExif, DuplicateExif]);
        assert_eq!(kinds(&blocks(&out).unwrap()), [Exif]);
        assert!(crate::test_util::files::contains(&out, b"FIRSTARTIST"));
        // A segment with an Exif header and no TIFF block is not Exif, to
        // a reader or here: the next is the one read.
        let mut empty = vec![0xFF, 0xD8];
        empty.extend(segment(0xE1, b"Exif\0\0"));
        empty.extend_from_slice(&data[2..]);
        assert_eq!(
            kinds(&blocks(&empty).unwrap()),
            [JpegApp(1), Exif, DuplicateExif, DuplicateExif]
        );
        // One whose Exif header is all past another has no TIFF block
        // left, but a reader takes it, so it is the one that is Exif.
        let mut doubled = vec![0xFF, 0xD8];
        doubled.extend(segment(0xE1, b"Exif\0\0Exif\0\0"));
        doubled.extend_from_slice(&data[2..]);
        assert_eq!(
            kinds(&blocks(&doubled).unwrap()),
            [Exif, DuplicateExif, DuplicateExif, DuplicateExif]
        );
    }

    #[test]
    fn writing_leaves_no_exif_the_model_never_held() {
        // The repro of #33: removing a tag left it in the later segments.
        let data = three_exif();
        let (mut exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
        assert!(
            diagnostics
                .iter()
                .any(|d| d.kind == crate::diagnostic::DiagnosticKind::DuplicateExif)
        );
        exif.remove(crate::tag::Tag::ARTIST);
        for preserve in [true, false] {
            let out = crate::ExifWriter::new()
                .preserve_unreferenced(preserve)
                .write(&exif, &data)
                .unwrap();
            for artist in [&b"FIRSTARTIST"[..], b"SECONDARTIST", b"AFTERSCAN"] {
                assert!(!crate::test_util::files::contains(&out, artist));
            }
            assert_eq!(kinds(&blocks(&out).unwrap()), [BlockKind::Exif]);
            let (_, diagnostics) = crate::ExifReader::new().read(&out).unwrap();
            assert!(diagnostics.is_empty());
        }
    }
}

/// An APP1 segment holding a TIFF block with no Exif header before it (#35).
mod bare_tiff {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::blocks::SCAN;
    use crate::container::blocks::tests::*;
    use crate::container::{BlockKind, blocks, remove_exif, retain_blocks};
    use crate::diagnostic::DiagnosticKind;
    use crate::tag::Tag;
    use crate::test_util::files::jpeg::segment;
    use crate::tiff::{ByteOrder, EXIF_HEADER};
    use crate::{Exif, ExifReader, ExifWriter};

    /// A TIFF block of IFD0 with Orientation 6, in `order`.
    fn oriented(order: ByteOrder) -> Vec<u8> {
        let mut exif = Exif::new();
        exif.set_tag(Tag::ORIENTATION, 6u16).unwrap();
        ExifWriter::new().byte_order(order).encode(&exif).unwrap()
    }

    /// A JPEG whose APP1 segments hold `payloads`.
    fn with_app1(payloads: &[Vec<u8>]) -> Vec<u8> {
        let mut data = vec![0xFF, 0xD8];
        for payload in payloads {
            data.extend(segment(0xE1, payload));
        }
        data.extend_from_slice(SCAN);
        data.extend_from_slice(&[0xFF, 0xD9]);
        data
    }

    #[test]
    fn is_read_as_exif() {
        for order in [ByteOrder::LittleEndian, ByteOrder::BigEndian] {
            let (exif, diagnostics) = ExifReader::new()
                .read(&with_app1(&[oriented(order)]))
                .unwrap();
            assert_eq!(exif.get_tag::<u16>(Tag::ORIENTATION).unwrap(), Some(6));
            assert_eq!(exif.byte_order(), order);
            // At the payload, after the marker and length.
            assert_eq!(
                diagnostics.listed(),
                [(DiagnosticKind::NonStandardExifHeader, Some(6))]
            );
        }
    }

    #[test]
    fn is_listed_as_exif() {
        let tiff = oriented(ByteOrder::LittleEndian);
        let standard = [&EXIF_HEADER[..], &tiff].concat();
        assert_eq!(
            kinds(&blocks(&with_app1(core::slice::from_ref(&tiff))).unwrap()),
            [BlockKind::Exif]
        );
        // After a standard segment, it is the one a reader does not take.
        assert_eq!(
            kinds(&blocks(&with_app1(&[standard, tiff])).unwrap()),
            [BlockKind::Exif, BlockKind::DuplicateExif]
        );
    }

    #[test]
    fn writing_replaces_it_with_a_standard_segment() {
        let data = with_app1(&[oriented(ByteOrder::LittleEndian)]);
        let (mut exif, _) = ExifReader::new().read(&data).unwrap();
        exif.set_tag(Tag::ORIENTATION, 8u16).unwrap();
        let out = ExifWriter::new().write(&exif, &data).unwrap();
        let found = blocks(&out).unwrap();
        assert_eq!(kinds(&found), [BlockKind::Exif]);
        let payload = found[0].range.start + 4;
        assert!(out[payload as usize..].starts_with(EXIF_HEADER));
        let (back, diagnostics) = ExifReader::new().read(&out).unwrap();
        assert_eq!(back.get_tag::<u16>(Tag::ORIENTATION).unwrap(), Some(8));
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn removing_and_stripping_take_it_out() {
        let data = with_app1(&[oriented(ByteOrder::LittleEndian)]);
        let out = remove_exif(&data).unwrap();
        assert!(blocks(&out).unwrap().is_empty());
        assert_eq!(out, with_app1(&[]));
        // A strip keeps it if it keeps Exif, as it does a standard segment.
        let (kept, removed) = retain_blocks(&data, with_exif).unwrap();
        assert_eq!((kept, removed), (data.clone(), vec![]));
        let (stripped, removed) = retain_blocks(&data, |b| b.kind.is_rendering()).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Exif]);
        assert_eq!(stripped, with_app1(&[]));
    }
}
