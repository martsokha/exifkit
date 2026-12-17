use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::diagnostic::{DiagnosticKind, Limit};
use crate::tag;
use crate::tag::Tag;
use crate::test_util::files::tiff::{ASCII, BYTE, Entry as RawEntry, LONG, SHORT, Tiff, UNDEFINED};
use crate::test_util::files::{EMPTY_TIFF, ORIENTED_TIFF, bx};

/// A TIFF block in `order` with one IFD holding `entries` (tag, type,
/// count, the four bytes in place).
fn block(order: ByteOrder, entries: &[(u16, u16, u32, [u8; 4])]) -> Vec<u8> {
    let mut t = Tiff::in_order(order);
    let entries: Vec<RawEntry> = entries
        .iter()
        .map(|&(tag, ty, count, bytes)| (tag, ty, count, t.inline(bytes)))
        .collect();
    let ifd = t.ifd(&entries, 0);
    t.root(ifd)
}

/// A TIFF block in `order` whose one IFD holds `entry` (tag, type), its
/// value `data` out of line after it.
fn out_of_line(order: ByteOrder, entry: (u16, u16), data: &[u8]) -> Vec<u8> {
    let mut t = Tiff::in_order(order);
    let at = t.blob(data);
    let count = u32::try_from(data.len()).unwrap();
    let ifd = t.ifd(&[(entry.0, entry.1, count, at)], 0);
    t.root(ifd)
}

/// A MakerNote block: a TIFF block whose IFD holds one entry, its value
/// out of line after the IFD, at an offset that counts from the block's
/// header.
struct Note {
    block: Vec<u8>,
    /// Where the IFD, and so the MakerNote, starts.
    ifd: u32,
    /// Where the out-of-line value is.
    value: u32,
}

/// A [`Note`] in `order` whose entry 0x0006 has type `ty` and `value`.
fn maker_note(order: ByteOrder, ty: u16, value: &[u8]) -> Note {
    let mut t = Tiff::in_order(order);
    let count = u32::try_from(value.len()).unwrap();
    // The IFD first, as the MakerNote is the block from its IFD on.
    let ifd = t.ifd(&[(0x0006, ty, count, 0)], 0);
    let at = t.blob(value);
    t.patch(Tiff::field(ifd, 0), at);
    Note {
        block: t.root(ifd),
        ifd,
        value: at,
    }
}

const NOTE_VALUE: &[u8] = b"EOS R\0";

/// The Exif IFD: ISO 100.
fn cmt2() -> Vec<u8> {
    block(
        ByteOrder::LittleEndian,
        &[(0x8827, SHORT, 1, [100, 0, 0, 0])],
    )
}

/// A MakerNote IFD whose one value is out of line, at an offset that
/// counts from its block's header.
fn cmt3() -> Note {
    maker_note(ByteOrder::LittleEndian, ASCII, NOTE_VALUE)
}

/// The GPS IFD: version 2.3.
fn cmt4() -> Vec<u8> {
    block(ByteOrder::LittleEndian, &[(0x0000, BYTE, 4, [2, 3, 0, 0])])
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
        bx(b"CMT1", ORIENTED_TIFF),
        bx(b"CMT2", &cmt2()),
        bx(b"CMT3", &cmt3().block),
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
        Some(crate::value::Value::Short([100].into()))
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
    let cmt3 = cmt3();
    assert_eq!(
        note.value(),
        &crate::value::Value::Undefined(cmt3.block[cmt3.ifd as usize..].into())
    );
    assert_eq!(exif.maker_note_offset(), Some(cmt3.ifd));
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
    let cmt3 = cmt3();
    assert_eq!(back.maker_note_offset(), Some(cmt3.ifd));
    assert_eq!(back.offset_schema(), None);
    // So its out-of-line value is where its offset says.
    let value = cmt3.value as usize;
    assert_eq!(&block[value..value + NOTE_VALUE.len()], NOTE_VALUE);
}

#[test]
fn a_maker_note_in_another_byte_order_is_left_out() {
    let big_endian = maker_note(ByteOrder::BigEndian, ASCII, NOTE_VALUE).block;
    let data = cr3(&[bx(b"CMT1", EMPTY_TIFF), bx(b"CMT3", &big_endian)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert!(exif.ifd(IfdKind::EXIF).is_none());
    assert_eq!(exif.maker_note_offset(), None);
}

#[test]
fn broken_and_duplicate_blocks_are_reported() {
    let data = cr3(&[
        bx(b"CMT1", ORIENTED_TIFF),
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
    // IFD0 is cmt1's, with a GPS pointer to cmt4's GPS IFD.
    let mut t = Tiff::new();
    let gps = t.ifd(&[(0x0000, BYTE, 4, t.inline([2, 3, 0, 0]))], 0);
    let ifd0 = t.ifd(&[(0x0112, SHORT, 1, 6), (0x8825, LONG, 1, gps)], 0);
    let with_gps = t.root(ifd0);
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

/// A little-endian TIFF block whose IFD holds `entry` and a `SubIFDs`
/// pointer to one SubIFD (ImageWidth 8).
fn with_sub_ifd(entry: RawEntry) -> Vec<u8> {
    let mut t = Tiff::new();
    let sub = t.ifd(&[(0x0100, SHORT, 1, 8)], 0);
    let mut entries = [entry, (0x014A, LONG, 1, sub)];
    entries.sort_by_key(|e| e.0);
    let ifd = t.ifd(&entries, 0);
    t.root(ifd)
}

#[test]
fn a_disabled_thumbnail_is_not_read() {
    // A thumbnail past `max_metadata`: refused if loaded, skipped if not.
    let jpeg = [&[0xFF, 0xD8][..], &[0; 76], &[0xFF, 0xD9]].concat();
    let data = cr3(&[bx(b"CMT1", ORIENTED_TIFF), bx(b"THMB", &thmb(&jpeg))]);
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
        bx(b"CMT1", ORIENTED_TIFF),
        bx(b"CMT3", &cmt3().block),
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
    // No CMT3: the MakerNote is in CMT2, out of line after its IFD.
    let mut t = Tiff::new();
    let ifd = t.ifd(&[(0x8827, SHORT, 1, 100), (0x927C, UNDEFINED, 6, 0)], 0);
    let in_cmt2 = t.blob(NOTE_VALUE);
    t.patch(Tiff::field(ifd, 1), in_cmt2);
    let cmt2 = t.root(ifd);
    let cmt3 = cmt3();
    let data = cr3(&[bx(b"CMT1", ORIENTED_TIFF), bx(b"CMT2", &cmt2)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(exif.maker_note_offset(), Some(in_cmt2));
    // A CMT3 MakerNote replaces it.
    let data = cr3(&[
        bx(b"CMT1", ORIENTED_TIFF),
        bx(b"CMT2", &cmt2),
        bx(b"CMT3", &cmt3.block),
    ]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(exif.maker_note_offset(), Some(cmt3.ifd));
}

#[test]
fn a_block_in_the_other_byte_order_is_converted() {
    // A big-endian CMT2 with a UCS-2 UserComment ("中", U+4E2D), out of
    // line; the model is little-endian, as CMT1 is.
    let cmt2 = out_of_line(
        ByteOrder::BigEndian,
        (0x9286, UNDEFINED),
        b"UNICODE\0\x4e\x2d",
    );
    let data = cr3(&[bx(b"CMT1", ORIENTED_TIFF), bx(b"CMT2", &cmt2)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(exif.byte_order(), crate::tiff::ByteOrder::LittleEndian);
    let comment = exif
        .ifd(IfdKind::EXIF)
        .unwrap()
        .entry(Tag::USER_COMMENT)
        .unwrap();
    assert_eq!(
        comment.value(),
        &crate::value::Value::Undefined(b"UNICODE\0\x2d\x4e".into())
    );
}

#[test]
fn duplicates_and_byte_text_are_converted_too() {
    // A big-endian CMT2 with the UserComment twice, both pointing at one
    // value out of line, then once as BYTE text, which the text getter
    // reads too.
    let ucs2 = b"UNICODE\0\x4e\x2d";
    let mut t = Tiff::big_endian();
    let at = t.blob(ucs2);
    let entry = (0x9286, UNDEFINED, 10, at);
    let ifd = t.ifd(&[entry, entry], 0);
    let twice = t.root(ifd);
    let converted = b"UNICODE\0\x2d\x4e".to_vec();
    let data = cr3(&[bx(b"CMT1", ORIENTED_TIFF), bx(b"CMT2", &twice)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    let ifd = exif.ifd(IfdKind::EXIF).unwrap();
    let duplicate = ifd
        .duplicates()
        .iter()
        .find(|e| e.tag() == Tag::USER_COMMENT);
    assert_eq!(
        duplicate.unwrap().value(),
        &crate::value::Value::Undefined(converted.clone().into())
    );
    let byte = out_of_line(ByteOrder::BigEndian, (0x9286, BYTE), ucs2);
    let data = cr3(&[bx(b"CMT1", ORIENTED_TIFF), bx(b"CMT2", &byte)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        &crate::value::Value::Byte(converted.into())
    );
    let text = exif.get(tag::USER_COMMENT).unwrap().unwrap().text();
    assert_eq!(text.as_deref(), Some("中"));
}

#[test]
fn the_joined_models_version_decides_the_text_form() {
    // IFD0 declares 3.0 (misplaced there), but the Exif IFD a big-endian
    // CMT2 brings declares a version that does not parse: it is the one
    // the joined model takes, so its text is UTF-16, and swapped.
    let cmt1 = block(
        ByteOrder::LittleEndian,
        &[
            (0x0112, SHORT, 1, [6, 0, 0, 0]),
            (0x9000, UNDEFINED, 4, *b"0300"),
        ],
    );
    let mut t = Tiff::big_endian();
    let comment = t.blob(b"UNICODE\0AB");
    let ifd = t.ifd(
        &[
            (0x9000, UNDEFINED, 4, t.inline(*b"bad!")),
            (0x9286, UNDEFINED, 10, comment),
        ],
        0,
    );
    let cmt2 = t.root(ifd);
    let data = cr3(&[bx(b"CMT1", &cmt1), bx(b"CMT2", &cmt2)]);
    let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
    assert_eq!(exif.exif_version(), None);
    assert_eq!(
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        &crate::value::Value::Undefined(b"UNICODE\0BA".into())
    );
}

#[test]
fn a_maker_note_tag_in_the_other_byte_order_is_left_out() {
    // A MakerNote in CMT2 cannot be converted to IFD0's byte order: it is
    // left out, as one in CMT3 is. In the same order it stays.
    let entry = (0x927C, UNDEFINED, 4, [1, 2, 3, 4]);
    for (cmt2, kept) in [
        (block(ByteOrder::BigEndian, &[entry]), false),
        (block(ByteOrder::LittleEndian, &[entry]), true),
    ] {
        let data = cr3(&[bx(b"CMT1", ORIENTED_TIFF), bx(b"CMT2", &cmt2)]);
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
    let mut t = Tiff::new();
    let exif_ifd = t.ifd(&[(0x8827, SHORT, 1, 100)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], 0);
    let cmt1 = t.root(ifd0);
    let mut t = Tiff::new();
    let interop = t.ifd(&[(0x0001, ASCII, 4, t.inline(*b"R98\0"))], 0);
    let exif_ifd = t.ifd(&[(0xA005, LONG, 1, interop)], 0);
    let cmt2 = t.root(exif_ifd);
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
    let big = maker_note(ByteOrder::LittleEndian, UNDEFINED, &[0x41; 2000]);
    let data = cr3(&[bx(b"CMT1", ORIENTED_TIFF), bx(b"CMT3", &big.block)]);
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
    assert_eq!(exif.maker_note_offset(), Some(big.ifd));
}

#[test]
fn two_blocks_sub_ifds_stay_apart() {
    let cmt1 = with_sub_ifd((0x0112, SHORT, 1, 6));
    let cmt2 = with_sub_ifd((0x8827, SHORT, 1, 100));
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
    let cmt1 = with_sub_ifd((0x0112, SHORT, 1, 6));
    let mut t = Tiff::new();
    let sub = t.ifd(&[(0x8827, SHORT, 1, 100)], 0);
    let ifd0 = t.ifd(&[(0x014A, LONG, 1, sub)], 0);
    let cmt2 = t.root(ifd0);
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
    let cmt2 = block(ByteOrder::LittleEndian, &[(0x9000, UNDEFINED, 4, *b"0300")]);
    let cmt4 = out_of_line(ByteOrder::BigEndian, (0x001B, UNDEFINED), b"UNICODE\0AB");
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
    let text = crate::value::Value::Undefined(b"UNICODE\0AB".into());
    assert_eq!(method(ORIENTED_TIFF), text);
    // IFD0 says 2.3 and the Exif IFD 3.0: the model's version is the Exif
    // IFD's, and so is the form.
    assert_eq!(
        method(&block(
            ByteOrder::LittleEndian,
            &[(0x9000, UNDEFINED, 4, *b"0230")]
        )),
        text
    );
}

#[test]
fn a_corrupt_ifd_counts_against_the_limit() {
    // CMT2's first entry has an unknown type: its IFD is dropped, but was
    // visited, so with two IFDs allowed CMT4 is not read.
    let corrupt = block(ByteOrder::LittleEndian, &[(0x8827, 99, 1, [100, 0, 0, 0])]);
    let data = cr3(&[
        bx(b"CMT1", ORIENTED_TIFF),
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
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::SubIfd(0));
    // Another block's SubIFD 0, with an Exif IFD of its own.
    let mut other = Exif::new();
    other.ifd_mut(IfdKind::SubIfd(0));
    other
        .ifd_mut(IfdKind::Exif(Owner::SubIfd(0)))
        .insert(Entry::new(
            Tag::EXPOSURE_TIME,
            Value::Rational([crate::value::Rational::new(1, 60)].into()),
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
    let origin = |ifd, start| MakerNoteOrigin {
        ifd,
        range: start..start + 9,
        offset_schema: None,
    };
    let note = || Entry::new(Tag::MAKER_NOTE, Value::Undefined(vec![7; 9].into()));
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
