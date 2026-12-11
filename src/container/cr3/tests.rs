use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::diagnostic::{DiagnosticKind, Limit};
use crate::tag;
use crate::tag::Tag;
use crate::test_util::files::{EMPTY_TIFF, ORIENTED_TIFF, bx};

/// A little-endian TIFF block with one IFD at offset 8 holding `entries`
/// (tag, type, count, value in place), then `data`.
fn tiff(entries: &[(u16, u16, u32, [u8; 4])], data: &[u8]) -> Vec<u8> {
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, ty, count, value) in entries {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(value);
    }
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(data);
    out
}

/// IFD0: Orientation 6.
fn cmt1() -> Vec<u8> {
    ORIENTED_TIFF.to_vec()
}

/// The Exif IFD: ISO 100.
fn cmt2() -> Vec<u8> {
    tiff(&[(0x8827, 3, 1, [100, 0, 0, 0])], &[])
}

/// A MakerNote IFD whose one value is out of line, at an offset that
/// counts from its block's header: 8 + 2 + 12 + 4 = 26.
fn cmt3() -> Vec<u8> {
    tiff(&[(0x0006, 2, 6, [26, 0, 0, 0])], b"EOS R\0")
}

/// The GPS IFD: version 2.3.
fn cmt4() -> Vec<u8> {
    tiff(&[(0x0000, 1, 4, [2, 3, 0, 0])], &[])
}

/// A `THMB` payload, version 0, holding `jpeg`.
fn thmb(jpeg: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, 0, 0, 0, 160, 0, 120];
    out.extend_from_slice(&(jpeg.len() as u32).to_be_bytes());
    out.extend_from_slice(&[0, 1, 0, 0]);
    out.extend_from_slice(jpeg);
    out
}

/// A CR3 file whose Canon box holds `boxes`, with an XMP box.
fn cr3(boxes: &[Vec<u8>]) -> Vec<u8> {
    let mut out = bx(b"ftyp", b"crx \0\0\0\x01crx isom");
    out.extend(bx(
        b"moov",
        &bx(b"uuid", &[&CANON[..], &boxes.concat()].concat()),
    ));
    // The XMP box holds the packet itself, after its extended type.
    out.extend(bx(b"uuid", &[&XMP[..], b"<x:xmpmeta/>"].concat()));
    out.extend(bx(b"mdat", b"raw data"));
    out
}

const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xD9];

fn all() -> Vec<u8> {
    cr3(&[
        bx(b"CNCV", b"CanonCR3_001"),
        bx(b"CMT1", &cmt1()),
        bx(b"CMT2", &cmt2()),
        bx(b"CMT3", &cmt3()),
        bx(b"CMT4", &cmt4()),
        bx(b"THMB", &thmb(JPEG)),
    ])
}

#[test]
fn detects_cr3() {
    assert_eq!(Format::detect(&all()), Some(Format::Cr3));
}

#[test]
fn reads_every_block_into_one_model() {
    let data = all();
    let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(exif.get_tag::<u16>(Tag::ORIENTATION).unwrap(), Some(6));
    assert_eq!(
        exif.ifd(IfdKind::EXIF)
            .unwrap()
            .entry(Tag::PHOTOGRAPHIC_SENSITIVITY)
            .map(|e| e.value().clone()),
        Some(crate::value::Value::Short(vec![100]))
    );
    assert!(
        exif.ifd(IfdKind::GPS)
            .unwrap()
            .entry(Tag::GPS_VERSION_ID)
            .is_some()
    );
    // The MakerNote past its block's header, its offsets counting from
    // there.
    let note = exif
        .ifd(IfdKind::EXIF)
        .unwrap()
        .entry(Tag::MAKER_NOTE)
        .unwrap();
    assert_eq!(
        note.value(),
        &crate::value::Value::Undefined(cmt3()[8..].to_vec())
    );
    assert_eq!(exif.maker_note_offset(), Some(8));
    assert_eq!(exif.thumbnail(), Some(JPEG));
    assert!(exif.layout.is_none());
    #[cfg(feature = "std")]
    assert_eq!(
        crate::ExifReader::new()
            .read_from(std::io::Cursor::new(&data))
            .unwrap()
            .0,
        exif
    );
    // Without the thumbnail, if asked.
    let (exif, _) = crate::ExifReader::new()
        .load_thumbnail(false)
        .read(&data)
        .unwrap();
    assert_eq!(exif.thumbnail(), None);
}

#[test]
fn the_maker_note_keeps_its_offset_in_a_new_block() {
    let (exif, _) = crate::ExifReader::new().read(&all()).unwrap();
    let block = crate::ExifWriter::new().encode(&exif).unwrap();
    let (back, _) = crate::ExifReader::new().read(&block).unwrap();
    assert_eq!(back.maker_note_offset(), Some(8));
    assert_eq!(back.offset_schema(), None);
    // So its out-of-line value is where its offset says.
    assert_eq!(&block[26..32], b"EOS R\0");
}

#[test]
fn a_maker_note_in_another_byte_order_is_left_out() {
    let mut big_endian = cmt3();
    big_endian[..8].copy_from_slice(b"MM\0*\0\0\0\x08");
    let data = cr3(&[bx(b"CMT1", EMPTY_TIFF), bx(b"CMT3", &big_endian)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert!(exif.ifd(IfdKind::EXIF).is_none());
    assert_eq!(exif.maker_note_offset(), None);
}

#[test]
fn broken_and_duplicate_blocks_are_reported() {
    let data = cr3(&[
        bx(b"CMT1", &cmt1()),
        bx(b"CMT2", b"not a TIFF block"),
        bx(b"CMT4", &cmt4()),
        bx(b"CMT4", &cmt4()),
    ]);
    let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
    let kinds: Vec<_> = diagnostics.iter().map(|d| d.kind).collect();
    assert_eq!(kinds, [DiagnosticKind::CorruptIfd]);
    assert!(exif.ifd(IfdKind::GPS).is_some());
    // Each part is read once: a second CMT4 is ignored, and a GPS IFD
    // IFD0 already points to is not replaced.
    let mut with_gps = cmt1();
    let gps_at = with_gps.len() as u32;
    with_gps.splice(8..10, [2u8, 0]);
    with_gps.splice(
        22..22,
        [
            &0x8825u16.to_le_bytes()[..],
            &4u16.to_le_bytes(),
            &1u32.to_le_bytes(),
            &(gps_at + 12).to_le_bytes(),
        ]
        .concat(),
    );
    with_gps.extend(cmt4()[8..].to_vec());
    let data = cr3(&[bx(b"CMT1", &with_gps), bx(b"CMT4", &cmt4())]);
    let (_, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
    assert!(
        diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::DuplicateIfd)
    );
}

#[test]
fn xmp_is_read_and_writing_is_unsupported() {
    let data = all();
    assert_eq!(
        crate::container::xmp(&data).unwrap().as_deref(),
        Some(&b"<x:xmpmeta/>"[..])
    );
    assert_eq!(crate::container::icc_profile(&data).unwrap(), None);
    assert!(matches!(
        crate::container::exif(&data),
        Err(Error::Unsupported { .. })
    ));
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert!(matches!(
        crate::ExifWriter::new().write(&exif, &data),
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        crate::container::remove_exif(&data),
        Err(Error::Unsupported { .. })
    ));
}

#[test]
fn a_cut_file_is_read_as_far_as_it_goes() {
    let data = all();
    let canon = data.windows(4).position(|w| w == b"CMT3").unwrap();
    let (exif, diagnostics) = crate::ExifReader::new().read(&data[..canon + 20]).unwrap();
    assert!(
        diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::TruncatedContainer)
    );
    assert!(
        exif.ifd(IfdKind::EXIF)
            .unwrap()
            .entry(Tag::PHOTOGRAPHIC_SENSITIVITY)
            .is_some()
    );
}

#[test]
fn a_canon_box_running_past_moov_is_reported() {
    // `moov` keeps its size; Canon's box inside it claims 10 bytes more.
    let mut data = all();
    let canon = data.windows(4).position(|w| w == b"uuid").unwrap() - 4;
    let size = u32::from_be_bytes(data[canon..canon + 4].try_into().unwrap());
    data[canon..canon + 4].copy_from_slice(&(size + 10).to_be_bytes());
    let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
    let cut: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.kind == DiagnosticKind::TruncatedContainer)
        .map(|d| d.offset)
        .collect();
    assert_eq!(cut, [Some(canon as u64)]);
    // Its blocks, all inside `moov`, are read.
    assert!(exif.ifd(IfdKind::EXIF).is_some());
    assert!(crate::ExifReader::new().strict(true).read(&data).is_err());
}

/// `tiff`, big-endian.
fn tiff_be(entries: &[(u16, u16, u32, [u8; 4])], data: &[u8]) -> Vec<u8> {
    let mut out = b"MM\0*\0\0\0\x08".to_vec();
    out.extend_from_slice(&(entries.len() as u16).to_be_bytes());
    for (tag, ty, count, value) in entries {
        out.extend_from_slice(&tag.to_be_bytes());
        out.extend_from_slice(&ty.to_be_bytes());
        out.extend_from_slice(&count.to_be_bytes());
        out.extend_from_slice(value);
    }
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(data);
    out
}

/// A little-endian TIFF block whose IFD holds `entry` and a `SubIFDs`
/// pointer to one SubIFD (ImageWidth 8) after it.
fn with_sub_ifd(entry: (u16, u16, u32, [u8; 4])) -> Vec<u8> {
    // Header, count, two entries and the next-IFD offset: 38 bytes.
    let pointer = (0x014A, 4, 1, [38, 0, 0, 0]);
    let mut entries = [entry, pointer];
    entries.sort_by_key(|e| e.0);
    let sub = [1, 0, 0x00, 0x01, 3, 0, 1, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0];
    tiff(&entries, &sub)
}

#[test]
fn a_disabled_thumbnail_is_not_read() {
    // A thumbnail past `max_metadata`: refused if loaded, skipped if not.
    let jpeg = [&[0xFF, 0xD8][..], &[0; 76], &[0xFF, 0xD9]].concat();
    let data = cr3(&[bx(b"CMT1", &cmt1()), bx(b"THMB", &thmb(&jpeg))]);
    let limits = crate::Limits::DEFAULT.max_metadata(64);
    let reader = crate::ExifReader::new().limits(limits);
    assert!(matches!(reader.read(&data), Err(Error::LimitExceeded(_))));
    let (exif, _) = reader.load_thumbnail(false).read(&data).unwrap();
    assert_eq!(exif.thumbnail(), None);
}

#[test]
fn the_ifd_blocks_are_joined_before_the_maker_note() {
    // CMT3 before CMT2: the MakerNote must not take the Exif IFD's place.
    let data = cr3(&[
        bx(b"CMT1", &cmt1()),
        bx(b"CMT3", &cmt3()),
        bx(b"CMT2", &cmt2()),
    ]);
    let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let ifd = exif.ifd(IfdKind::EXIF).unwrap();
    assert!(ifd.entry(Tag::PHOTOGRAPHIC_SENSITIVITY).is_some());
    assert!(ifd.entry(Tag::MAKER_NOTE).is_some());
}

#[test]
fn a_maker_note_in_the_exif_block_keeps_its_origin() {
    // No CMT3: the MakerNote is in CMT2, out of line at 8 + 2 + 24 + 4.
    let cmt2 = tiff(
        &[
            (0x8827, 3, 1, [100, 0, 0, 0]),
            (0x927C, 7, 6, [38, 0, 0, 0]),
        ],
        b"EOS R\0",
    );
    let data = cr3(&[bx(b"CMT1", &cmt1()), bx(b"CMT2", &cmt2)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(exif.maker_note_offset(), Some(38));
    // A CMT3 MakerNote replaces it.
    let data = cr3(&[
        bx(b"CMT1", &cmt1()),
        bx(b"CMT2", &cmt2),
        bx(b"CMT3", &cmt3()),
    ]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(exif.maker_note_offset(), Some(8));
}

#[test]
fn a_block_in_the_other_byte_order_is_converted() {
    // A big-endian CMT2 with a UCS-2 UserComment ("中", U+4E2D), out of
    // line at 26; the model is little-endian, as CMT1 is.
    let cmt2 = tiff_be(&[(0x9286, 7, 10, [0, 0, 0, 26])], b"UNICODE\0\x4e\x2d");
    let data = cr3(&[bx(b"CMT1", &cmt1()), bx(b"CMT2", &cmt2)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(exif.byte_order(), crate::tiff::ByteOrder::LittleEndian);
    let comment = exif
        .ifd(IfdKind::EXIF)
        .unwrap()
        .entry(Tag::USER_COMMENT)
        .unwrap();
    assert_eq!(
        comment.value(),
        &crate::value::Value::Undefined(b"UNICODE\0\x2d\x4e".to_vec())
    );
}

#[test]
fn duplicates_and_byte_text_are_converted_too() {
    // A big-endian CMT2 with the UserComment twice, out of line at 38,
    // then once as BYTE text at 26, which the text getter reads too.
    let ucs2 = b"UNICODE\0\x4e\x2d";
    let entry = |ty| (0x9286, ty, 10, [0, 0, 0, 38]);
    let twice = tiff_be(&[entry(7), entry(7)], ucs2);
    let converted = b"UNICODE\0\x2d\x4e".to_vec();
    let data = cr3(&[bx(b"CMT1", &cmt1()), bx(b"CMT2", &twice)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    let ifd = exif.ifd(IfdKind::EXIF).unwrap();
    let duplicate = ifd
        .duplicates()
        .iter()
        .find(|e| e.tag() == Tag::USER_COMMENT);
    assert_eq!(
        duplicate.unwrap().value(),
        &crate::value::Value::Undefined(converted.clone())
    );
    let byte = tiff_be(&[(0x9286, 1, 10, [0, 0, 0, 26])], ucs2);
    let data = cr3(&[bx(b"CMT1", &cmt1()), bx(b"CMT2", &byte)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        &crate::value::Value::Byte(converted)
    );
    let text = exif.get(tag::USER_COMMENT).unwrap().unwrap().text();
    assert_eq!(text.as_deref(), Some("中"));
}

#[test]
fn the_joined_models_version_decides_the_text_form() {
    // IFD0 declares 3.0 (misplaced there), but the Exif IFD a big-endian
    // CMT2 brings declares a version that does not parse: it is the one
    // the joined model takes, so its text is UTF-16, and swapped.
    let cmt1 = tiff(
        &[(0x0112, 3, 1, [6, 0, 0, 0]), (0x9000, 7, 4, *b"0300")],
        &[],
    );
    let cmt2 = tiff_be(
        &[(0x9000, 7, 4, *b"bad!"), (0x9286, 7, 10, [0, 0, 0, 38])],
        b"UNICODE\0AB",
    );
    let data = cr3(&[bx(b"CMT1", &cmt1), bx(b"CMT2", &cmt2)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(exif.exif_version(), None);
    assert_eq!(
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        &crate::value::Value::Undefined(b"UNICODE\0BA".to_vec())
    );
}

#[test]
fn a_maker_note_tag_in_the_other_byte_order_is_left_out() {
    // A MakerNote in CMT2 cannot be converted to IFD0's byte order: it is
    // left out, as one in CMT3 is. In the same order it stays.
    let entry = (0x927C, 7, 4, [1, 2, 3, 4]);
    for (cmt2, kept) in [(tiff_be(&[entry], &[]), false), (tiff(&[entry], &[]), true)] {
        let data = cr3(&[bx(b"CMT1", &cmt1()), bx(b"CMT2", &cmt2)]);
        let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
        let ifd = exif.ifd(IfdKind::EXIF).unwrap();
        assert_eq!(ifd.entry(Tag::MAKER_NOTE).is_some(), kept, "{kept}");
    }
}

#[test]
fn what_is_under_a_duplicate_ifd_is_left_out_with_it() {
    // CMT1's IFD0 points at an Exif IFD; CMT2's Exif IFD, a duplicate, has
    // an Interop IFD under it. That one is the duplicate's, not the kept
    // Exif IFD's, so it goes with it.
    let exif_ifd = [
        &[1u8, 0][..],
        &[0x27, 0x88, 3, 0, 1, 0, 0, 0, 100, 0, 0, 0],
        &[0; 4],
    ]
    .concat();
    let cmt1 = tiff(&[(0x8769, 4, 1, [26, 0, 0, 0])], &exif_ifd);
    let interop = [
        &[1u8, 0][..],
        &[1, 0, 2, 0, 4, 0, 0, 0, b'R', b'9', b'8', 0],
        &[0; 4],
    ]
    .concat();
    let cmt2 = tiff(&[(0xA005, 4, 1, [26, 0, 0, 0])], &interop);
    let data = cr3(&[bx(b"CMT1", &cmt1), bx(b"CMT2", &cmt2)]);
    let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
    assert!(exif.ifd(IfdKind::INTEROP).is_none());
    assert!(
        exif.ifd(IfdKind::EXIF)
            .unwrap()
            .entry(Tag::PHOTOGRAPHIC_SENSITIVITY)
            .is_some()
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::DuplicateIfd)
    );
}

#[test]
fn the_limits_hold_for_the_file_not_each_block() {
    // Two IFDs allowed: IFD0 and the Exif IFD, not the GPS IFD.
    let limits = crate::Limits::DEFAULT.max_ifds(2);
    let (exif, diagnostics) = crate::ExifReader::new()
        .limits(limits)
        .read(&all())
        .unwrap();
    assert!(exif.ifd(IfdKind::GPS).is_none());
    assert!(
        diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::LimitExceeded(Limit::Ifds))
    );
    // The MakerNote's copy counts against the allocation budget too.
    let big = tiff(&[(0x0006, 7, 2000, [26, 0, 0, 0])], &[0x41; 2000]);
    let data = cr3(&[bx(b"CMT1", &cmt1()), bx(b"CMT3", &big)]);
    let limits = crate::Limits::DEFAULT.max_alloc(Some(1000));
    let (exif, diagnostics) = crate::ExifReader::new().limits(limits).read(&data).unwrap();
    assert_eq!(exif.maker_note_offset(), None);
    assert!(
        diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::LimitExceeded(Limit::Alloc))
    );
    // Within the budget, it is kept.
    let limits = crate::Limits::DEFAULT.max_alloc(Some(4000));
    let (exif, _) = crate::ExifReader::new().limits(limits).read(&data).unwrap();
    assert_eq!(exif.maker_note_offset(), Some(8));
}

#[test]
fn two_blocks_sub_ifds_stay_apart() {
    let cmt1 = with_sub_ifd((0x0112, 3, 1, [6, 0, 0, 0]));
    let cmt2 = with_sub_ifd((0x8827, 3, 1, [100, 0, 0, 0]));
    let data = cr3(&[bx(b"CMT1", &cmt1), bx(b"CMT2", &cmt2)]);
    let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::DuplicateIfd),
        "{diagnostics:?}"
    );
    let parent = |n| exif.ifd(IfdKind::SubIfd(n)).map(crate::ifd::Ifd::parent);
    assert_eq!(parent(0), Some(Some(IfdKind::Primary)));
    assert_eq!(parent(1), Some(Some(IfdKind::EXIF)));
}

#[test]
fn a_blocks_diagnostics_name_its_sub_ifds_as_joined() {
    // CMT2's SubIFD 0 holds ISOSpeedRatings, which belongs in that
    // SubIFD's Exif IFD. Joined after CMT1's, it is SubIFD 1, and so it is
    // in the diagnostic.
    let cmt1 = with_sub_ifd((0x0112, 3, 1, [6, 0, 0, 0]));
    let sub = [1, 0, 0x27, 0x88, 3, 0, 1, 0, 0, 0, 100, 0, 0, 0, 0, 0, 0, 0];
    let cmt2 = tiff(&[(0x014A, 4, 1, [26, 0, 0, 0])], &sub);
    let data = cr3(&[bx(b"CMT1", &cmt1), bx(b"CMT2", &cmt2)]);
    let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
    assert!(exif.ifd(IfdKind::SubIfd(1)).is_some());
    let misplaced: Vec<_> = diagnostics
        .iter()
        .filter(|d| matches!(d.kind, DiagnosticKind::MisplacedTag { .. }))
        .map(|d| (d.ifd, d.kind))
        .collect();
    assert_eq!(
        misplaced,
        [(
            Some(IfdKind::SubIfd(1)),
            DiagnosticKind::MisplacedTag {
                expected: IfdKind::Exif(crate::ifd::Owner::SubIfd(1))
            }
        )]
    );
}

#[test]
fn gps_text_takes_the_files_unicode_form() {
    // Exif 3.0 (in CMT2), so `UNICODE` text is UTF-8: a big-endian GPS
    // block's must not be byte-swapped as UTF-16 would be.
    let cmt2 = tiff(&[(0x9000, 7, 4, *b"0300")], &[]);
    let cmt4 = tiff_be(&[(0x001B, 7, 10, [0, 0, 0, 26])], b"UNICODE\0AB");
    let method = |cmt1: &[u8]| {
        let data = cr3(&[bx(b"CMT1", cmt1), bx(b"CMT2", &cmt2), bx(b"CMT4", &cmt4)]);
        let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
        assert_eq!(exif.exif_version(), Some(crate::tag::Version::new(3, 0)));
        let gps = exif.ifd(IfdKind::GPS).unwrap();
        gps.entry(Tag::GPS_PROCESSING_METHOD)
            .unwrap()
            .value()
            .clone()
    };
    let text = crate::value::Value::Undefined(b"UNICODE\0AB".to_vec());
    assert_eq!(method(&cmt1()), text);
    // IFD0 says 2.3 and the Exif IFD 3.0: the model's version is the Exif
    // IFD's, and so is the form.
    assert_eq!(method(&tiff(&[(0x9000, 7, 4, *b"0230")], &[])), text);
}

#[test]
fn a_corrupt_ifd_counts_against_the_limit() {
    // CMT2's first entry has an unknown type: its IFD is dropped, but was
    // visited, so with two IFDs allowed CMT4 is not read.
    let corrupt = tiff(&[(0x8827, 99, 1, [100, 0, 0, 0])], &[]);
    let data = cr3(&[
        bx(b"CMT1", &cmt1()),
        bx(b"CMT2", &corrupt),
        bx(b"CMT4", &cmt4()),
    ]);
    let limits = crate::Limits::DEFAULT.max_ifds(2);
    let (exif, diagnostics) = crate::ExifReader::new().limits(limits).read(&data).unwrap();
    assert!(exif.ifd(IfdKind::GPS).is_none());
    let kinds: Vec<_> = diagnostics.iter().map(|d| d.kind).collect();
    assert!(kinds.contains(&DiagnosticKind::CorruptIfd), "{kinds:?}");
    assert!(
        kinds.contains(&DiagnosticKind::LimitExceeded(Limit::Ifds)),
        "{kinds:?}"
    );
}

#[test]
fn a_sub_ifds_own_exif_ifd_follows_it_when_renumbered() {
    use crate::ifd::{Entry, Owner};
    use crate::value::Value;
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::SubIfd(0));
    // Another block's SubIFD 0, with an Exif IFD of its own.
    let mut other = Exif::new();
    other.ifd_mut(IfdKind::SubIfd(0));
    other
        .ifd_mut(IfdKind::Exif(Owner::SubIfd(0)))
        .insert(Entry::new(
            Tag::EXPOSURE_TIME,
            Value::Rational(vec![crate::value::Rational::new(1, 60)]),
        ))
        .unwrap();
    let adopted = adopt(&mut exif, other, &mut Diagnostics::default(), || {
        panic!("nothing is a duplicate")
    });
    assert_eq!(
        adopted,
        [IfdKind::Exif(Owner::SubIfd(1)), IfdKind::SubIfd(1)]
    );
    // Its Exif IFD is SubIFD 1's, as the SubIFD is; SubIFD 0 has none.
    assert!(exif.ifd(IfdKind::Exif(Owner::SubIfd(0))).is_none());
    let own = exif.ifd(IfdKind::Exif(Owner::SubIfd(1))).unwrap();
    assert!(own.entry(Tag::EXPOSURE_TIME).is_some());
    assert_eq!(own.parent(), Some(IfdKind::SubIfd(1)));
}

#[test]
fn a_blocks_maker_note_in_another_set_is_tracked_too() {
    use crate::exif::MakerNoteOrigin;
    use crate::ifd::Owner;
    use crate::value::Value;
    let origin = |ifd, start| MakerNoteOrigin {
        ifd,
        range: start..start + 9,
        offset_schema: None,
    };
    let note = || Entry::new(Tag::MAKER_NOTE, Value::Undefined(vec![7; 9]));
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::SubIfd(0));
    exif.ifd_mut(IfdKind::EXIF).insert(note()).unwrap();
    exif.maker_notes
        .insert(Owner::Primary, origin(IfdKind::EXIF, 8));
    // Another block's SubIFD 0, whose MakerNote is its own set's.
    let mut other = Exif::new();
    other.ifd_mut(IfdKind::SubIfd(0)).insert(note()).unwrap();
    other
        .maker_notes
        .insert(Owner::SubIfd(0), origin(IfdKind::SubIfd(0), 40));
    adopt(&mut exif, other, &mut Diagnostics::default(), || {
        panic!("nothing is a duplicate")
    });
    let tracked: Vec<_> = exif
        .maker_notes
        .iter()
        .map(|(&owner, o)| (owner, o.ifd, o.range.start))
        .collect();
    assert_eq!(
        tracked,
        [
            (Owner::Primary, IfdKind::EXIF, 8),
            (Owner::SubIfd(1), IfdKind::SubIfd(1), 40)
        ]
    );
}
