//! ExifWriter tests.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};

use super::*;
use crate::error::Error;
use crate::ifd::{Entry, IfdKind};
use crate::tag::{Namespace, Tag};
use crate::test_util::files::contains;
use crate::test_util::files::tiff::{Entry as RawEntry, LONG, SHORT, Tiff};
use crate::test_util::internal::exif_with;
use crate::tiff::{Header, RawIfd, View};
use crate::value::{Rational, Value};
use crate::{ExifReader, ExifWriter, Strip, tag};

fn read(data: &[u8]) -> Exif {
    let (exif, diagnostics) = ExifReader::new()
        .read(data)
        .expect("writer output is a valid TIFF block");
    assert!(
        diagnostics.is_empty(),
        "writer output has diagnostics: {diagnostics:?}"
    );
    exif
}

fn camera() -> Exif {
    let mut exif = exif_with(&[
        (Tag::MAKE, Value::ascii("Canon")),
        (Tag::ORIENTATION, Value::Short([6].into())),
        (
            Tag::X_RESOLUTION,
            Value::Rational([Rational::new(72, 1)].into()),
        ),
        (
            Tag::EXPOSURE_TIME,
            Value::Rational([Rational::new(1, 250)].into()),
        ),
        (Tag::EXIF_VERSION, Value::Undefined(b"0300".into())),
        (Tag::GPS_LATITUDE_REF, Value::ascii("N")),
        (Tag::INTEROPERABILITY_INDEX, Value::ascii("R98")),
    ]);
    exif.set_thumbnail(Some(vec![0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9]));
    exif
}

#[test]
fn empty_model_is_a_valid_block() {
    let bytes = ExifWriter::new().encode(&Exif::new()).unwrap();
    assert_eq!(bytes.len(), Header::LEN + 6);
    let exif = read(&bytes);
    assert_eq!(exif.ifds().len(), 1);
    assert_eq!(exif.ifds()[0].kind(), IfdKind::Primary);
}

#[test]
fn round_trips_in_both_byte_orders() {
    for order in [ByteOrder::LittleEndian, ByteOrder::BigEndian] {
        let exif = camera();
        let encoder = ExifWriter::new().byte_order(order);
        let bytes = encoder.encode(&exif).unwrap();
        assert_eq!(encoder.encoded_len(&exif).unwrap(), bytes.len());
        let back = read(&bytes);
        assert_eq!(back.byte_order(), order);
        assert_eq!(back.ifds(), exif.ifds());
        // Writing what was read gives the same bytes again: the model keeps
        // the order it was read in.
        assert_eq!(ExifWriter::new().encode(&back).unwrap(), bytes);
    }
}

#[test]
fn byte_order_can_be_changed_on_write() {
    let exif = camera();
    let options = ExifWriter::new().byte_order(ByteOrder::BigEndian);
    let back = read(&options.encode(&exif).unwrap());
    assert_eq!(back.byte_order(), ByteOrder::BigEndian);
    assert_eq!(back.get_tag::<u16>(Tag::ORIENTATION), Ok(Some(6)));
}

#[test]
fn byte_text_follows_a_change_of_byte_order() {
    // UTF-16 BYTE text, as some writers store it and `get` reads
    // it, written big-endian from a little-endian model.
    let exif = exif_with(&[(Tag::USER_COMMENT, Value::Byte(b"UNICODE\0\x2D\x4E".into()))]);
    let options = ExifWriter::new().byte_order(ByteOrder::BigEndian);
    // Read back with its type reported as not the spec's.
    let (back, _) = ExifReader::new()
        .read(&options.encode(&exif).unwrap())
        .unwrap();
    assert_eq!(back.byte_order(), ByteOrder::BigEndian);
    let text = back.get(tag::USER_COMMENT).unwrap().unwrap().text();
    assert_eq!(text.as_deref(), Some("中"));
}

#[test]
fn missing_parents_are_created() {
    let exif = exif_with(&[(Tag::INTEROPERABILITY_INDEX, Value::ascii("R98"))]);
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    let kinds: Vec<IfdKind> = back.ifds().iter().map(|i| i.kind()).collect();
    assert_eq!(kinds, [IfdKind::Primary, IfdKind::EXIF, IfdKind::INTEROP]);
}

#[test]
fn an_ifd_hanging_off_one_the_model_lacks_is_refused() {
    use crate::ifd::Owner;
    let refused = |exif: &Exif, kind: IfdKind| {
        let writer = ExifWriter::new();
        for err in [
            writer.encode(exif).unwrap_err(),
            writer.encoded_len(exif).unwrap_err(),
        ] {
            assert!(
                matches!(err, Error::UnlinkedIfd { kind: k } if k == kind),
                "{err:?}"
            );
        }
    };
    // A page with no pages before it: IFD1 and IFD2 would be empty pages.
    let mut exif = camera();
    exif.ifd_mut(IfdKind::Chain(3));
    refused(&exif, IfdKind::Chain(3));
    assert_eq!(
        ExifWriter::new().encode(&exif).unwrap_err().to_string(),
        "IFD3 is not linked from IFD0"
    );
    // A page's Exif IFD, on a file of one page.
    let mut exif = camera();
    exif.ifd_mut(IfdKind::Exif(Owner::Chain(2)))
        .insert(Entry::new(
            Tag::EXPOSURE_TIME,
            Value::Rational([Rational::new(1, 60)].into()),
        ))
        .unwrap();
    refused(&exif, IfdKind::Exif(Owner::Chain(2)));
    // And its Interoperability IFD, whose Exif IFD alone could be made up.
    let mut exif = camera();
    exif.ifd_mut(IfdKind::Interop(Owner::Chain(2)))
        .insert(Entry::new(Tag::INTEROPERABILITY_INDEX, Value::ascii("R98")))
        .unwrap();
    refused(&exif, IfdKind::Interop(Owner::Chain(2)));
    // A SubIFD whose parent SubIFD was removed.
    let mut exif = camera();
    exif.ifd_mut(IfdKind::SubIfd(0));
    exif.insert_ifd(crate::ifd::Ifd::sub_ifd(1, IfdKind::SubIfd(0)).unwrap());
    assert!(ExifWriter::new().encode(&exif).is_ok());
    exif.remove_ifd(IfdKind::SubIfd(0));
    refused(&exif, IfdKind::SubIfd(1));
    // SubIFDs that hang off each other.
    exif.insert_ifd(crate::ifd::Ifd::sub_ifd(0, IfdKind::SubIfd(1)).unwrap());
    refused(&exif, IfdKind::SubIfd(0));
    // With the pages before it, a page and its Exif IFD are written. IFD1
    // is written for the thumbnail even when the model lacks it, as
    // `remove_ifd` can leave it.
    let mut exif = camera();
    assert!(exif.thumbnail().is_some());
    exif.remove_ifd(IfdKind::Thumbnail);
    exif.ifd_mut(IfdKind::Chain(2))
        .insert(Entry::new(Tag::IMAGE_WIDTH, Value::Long([16].into())))
        .unwrap();
    exif.ifd_mut(IfdKind::Exif(Owner::Chain(2)))
        .insert(Entry::new(
            Tag::EXPOSURE_TIME,
            Value::Rational([Rational::new(1, 60)].into()),
        ))
        .unwrap();
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert_eq!(back.thumbnail(), exif.thumbnail());
    assert_eq!(
        back.get_in(IfdKind::Exif(Owner::Chain(2)), tag::EXPOSURE_TIME),
        Ok(Some(Rational::new(1, 60)))
    );
}

#[test]
fn an_ifd_built_by_hand_is_inserted_and_written() {
    use crate::ifd::{Ifd, Owner};
    // A SubIFD under IFD0's Exif IFD, as a DNG may nest one, and a SubIFD
    // under it.
    let mut exif = camera();
    let mut sub = Ifd::sub_ifd(0, IfdKind::EXIF).unwrap();
    sub.insert(Entry::new(Tag::IMAGE_WIDTH, Value::Long([16].into())))
        .unwrap();
    assert!(exif.insert_ifd(sub).is_none());
    exif.insert_ifd(Ifd::sub_ifd(1, IfdKind::SubIfd(0)).unwrap());
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    let parent = |kind| back.ifd(kind).and_then(Ifd::parent);
    assert_eq!(parent(IfdKind::SubIfd(0)), Some(IfdKind::EXIF));
    assert_eq!(parent(IfdKind::SubIfd(1)), Some(IfdKind::SubIfd(0)));
    // One of a kind the model holds is replaced and handed back.
    let old = exif.insert_ifd(Ifd::new(IfdKind::SubIfd(0))).unwrap();
    assert!(old.entry(Tag::IMAGE_WIDTH).is_some());
    // A GPS or Interop IFD cannot hold SubIFDs, nor a SubIFD itself.
    for parent in [
        IfdKind::GPS,
        IfdKind::Interop(Owner::Primary),
        IfdKind::SubIfd(2),
    ] {
        assert!(Ifd::sub_ifd(2, parent).is_none(), "{parent}");
    }
}

#[test]
fn a_model_built_in_big_endian_is_written_so() {
    let mut exif = Exif::with_byte_order(ByteOrder::BigEndian);
    assert_eq!(exif.context().order, ByteOrder::BigEndian);
    exif.set(tag::MAKE, "Canon").unwrap();
    let bytes = ExifWriter::new().encode(&exif).unwrap();
    assert_eq!(&bytes[..2], b"MM");
    assert_eq!(read(&bytes).byte_order(), ByteOrder::BigEndian);
}

#[test]
fn tables_are_sorted_aligned_and_padded() {
    let bytes = ExifWriter::new().encode(&camera()).unwrap();
    let reader = View::new(&bytes, ByteOrder::LittleEndian);
    let ifd0 = RawIfd::parse(reader, Header::parse(&bytes).unwrap().ifd0_offset).unwrap();
    let ids: Vec<u16> = ifd0.entries().map(|e| e.tag).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);
    assert_eq!(ifd0.offset() % 2, 0);
    for entry in ifd0.entries() {
        let len = entry.byte_len().unwrap();
        if len > 4 {
            assert_eq!(entry.span().unwrap().start % 2, 0, "tag {:#06x}", entry.tag);
        } else {
            let padding = &entry.field[usize::try_from(len).unwrap()..];
            assert!(padding.iter().all(|&b| b == 0), "tag {:#06x}", entry.tag);
        }
    }
}

fn with_maker_note() -> (Exif, u32) {
    let mut exif = camera();
    exif.insert(Entry::new(
        Tag::MAKER_NOTE,
        Value::Undefined((0..40).collect()),
    ))
    .unwrap();
    let options = ExifWriter::new().maker_note(MakerNotePolicy::Move);
    let back = read(&options.encode(&exif).unwrap());
    let original = back.maker_note_offset().expect("MakerNote is out of line");
    (back, original)
}

#[test]
fn maker_note_keeps_its_offset_when_tags_are_added() {
    let (mut exif, original) = with_maker_note();
    // Lots of new data before the MakerNote in write order.
    exif.insert(Entry::new(
        Tag::IMAGE_DESCRIPTION,
        Value::ascii(&"x".repeat(300)),
    ))
    .unwrap();
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert_eq!(back.maker_note_offset(), Some(original));
    assert_eq!(back.offset_schema(), None);
    assert_eq!(
        back.get_tag::<String>(Tag::IMAGE_DESCRIPTION)
            .unwrap()
            .unwrap()
            .len(),
        300
    );
    assert_eq!(back, exif);
}

#[test]
fn moved_maker_note_records_offset_schema() {
    let (mut exif, original) = with_maker_note();
    exif.insert(Entry::new(
        Tag::IMAGE_DESCRIPTION,
        Value::ascii(&"x".repeat(300)),
    ))
    .unwrap();
    let options = ExifWriter::new().maker_note(MakerNotePolicy::Move);
    let back = read(&options.encode(&exif).unwrap());
    let moved = back.maker_note_offset().unwrap();
    assert_ne!(moved, original);
    let distance = i64::from(moved) - i64::from(original);
    assert_eq!(back.offset_schema().map(i64::from), Some(distance));

    // Moving it again accumulates the schema.
    let again = read(
        &ExifWriter::new()
            .maker_note(MakerNotePolicy::Move)
            .encode(&back)
            .unwrap(),
    );
    let total = i64::from(again.maker_note_offset().unwrap()) - i64::from(original);
    assert_eq!(again.offset_schema().map(i64::from), Some(total));
}

#[test]
fn an_offset_schema_that_overflows_fails_encoded_len_too() {
    let (mut exif, _) = with_maker_note();
    exif.maker_notes.values_mut().next().unwrap().offset_schema = Some(i32::MAX);
    // New data before the MakerNote moves it forward, past what the schema
    // can record.
    exif.insert(Entry::new(
        Tag::IMAGE_DESCRIPTION,
        Value::ascii(&"x".repeat(300)),
    ))
    .unwrap();
    let options = ExifWriter::new().maker_note(MakerNotePolicy::Move);
    assert!(matches!(options.encode(&exif), Err(Error::TooLarge { .. })));
    assert!(matches!(
        options.encoded_len(&exif),
        Err(Error::TooLarge { .. })
    ));
}

#[test]
fn anchoring_falls_back_or_fails() {
    let (mut exif, _) = with_maker_note();
    // Inside the header: cannot anchor there.
    exif.maker_notes.values_mut().next().unwrap().range.start = 4;
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert!(
        back.offset_schema().is_some(),
        "Anchor falls back to moving"
    );
    let required = ExifWriter::new().maker_note(MakerNotePolicy::RequireAnchored);
    assert!(matches!(
        required.encode(&exif),
        Err(Error::Unsupported { .. })
    ));
    let dropped = ExifWriter::new().maker_note(MakerNotePolicy::Drop);
    let back = read(&dropped.encode(&exif).unwrap());
    assert!(back.entry(Tag::MAKER_NOTE).is_none());
    assert_eq!(back.offset_schema(), None);
}

#[test]
fn an_enlarged_anchored_maker_note_moves_the_value_it_runs_into() {
    let mut exif = camera();
    exif.insert(Entry::new(
        Tag::MAKER_NOTE,
        Value::Undefined(b"0123456789".into()),
    ))
    .unwrap();
    // Written right after the MakerNote, and unchanged: pinned.
    exif.insert(Entry::new(
        Tag::CAMERA_OWNER_NAME,
        Value::ascii("ABCDEFGHI"),
    ))
    .unwrap();
    let options = ExifWriter::new().maker_note(MakerNotePolicy::Move);
    let source = options.encode(&exif).unwrap();
    let mut exif = read(&source);
    let original = exif.maker_note_offset().unwrap();
    exif.insert(Entry::new(
        Tag::MAKER_NOTE,
        Value::Undefined(b"0123456789zzzzzzzzzz".into()),
    ))
    .unwrap();
    for policy in [MakerNotePolicy::Anchor, MakerNotePolicy::RequireAnchored] {
        let options = ExifWriter::new().maker_note(policy).source(&source);
        let back = read(&options.encode(&exif).unwrap());
        assert_eq!(back.maker_note_offset(), Some(original), "{policy:?}");
        assert_eq!(back, exif, "{policy:?}");
    }
}

/// A TIFF with IFD0 at 8 and, after it, one 16-byte strip, as a TIFF
/// file has. Returns the file and where the strip is.
fn tiff_with_strip() -> (Vec<u8>, u32) {
    let mut t = Tiff::new();
    let ifd0 = t.ifd(
        &[
            (0x0100, SHORT, 1, 4),
            (0x0111, LONG, 1, 0),
            (0x0117, LONG, 1, 16),
        ],
        0,
    );
    let strip: Vec<u8> = (0..16).map(|i| 0xA0 + i).collect();
    let at = t.blob(&strip);
    t.patch(Tiff::field(ifd0, 1), at);
    (t.root(ifd0), at)
}

#[test]
fn image_data_needs_the_source_and_stays_in_place() {
    let (source, strip) = tiff_with_strip();
    let mut exif = read(&source);
    let range = usize::try_from(strip).unwrap()..usize::try_from(strip).unwrap() + 16;
    assert!(matches!(
        ExifWriter::new().encode(&exif),
        Err(Error::Unsupported { .. })
    ));

    exif.insert(Entry::new(Tag::ARTIST, Value::ascii(&"y".repeat(200))))
        .unwrap();
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    assert_eq!(out[range.clone()], source[range], "strip copied in place");
    let back = read(&out);
    assert_eq!(back, exif);
    assert_eq!(back.get_tag::<u32>(Tag::STRIP_OFFSETS), Ok(Some(strip)));
}

#[test]
fn unwritable_entries_are_dropped() {
    let mut exif = camera();
    exif.ifd_mut(IfdKind::Primary).entries.push(Entry::new(
        Tag::new(Namespace::Main, 0xC000),
        Value::Unknown {
            type_id: 99,
            count: 1,
            field: [0; 4],
        },
    ));
    exif.ifd_mut(IfdKind::Primary).normalize();
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert!(back.entry(Tag::new(Namespace::Main, 0xC000)).is_none());
    assert_eq!(back.get_tag::<u16>(Tag::ORIENTATION), Ok(Some(6)));
}

#[test]
fn thumbnail_round_trips_and_can_be_removed() {
    let mut exif = camera();
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert_eq!(back.thumbnail(), exif.thumbnail());
    exif.set_thumbnail(None);
    exif.remove_ifd(IfdKind::Thumbnail);
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert!(back.thumbnail().is_none());
    assert!(back.ifd(IfdKind::Thumbnail).is_none());
}

#[test]
fn editing_rejects_managed_and_misplaced_tags() {
    let mut exif = camera();
    let pointer = Entry::new(Tag::EXIF_IFD_POINTER, Value::Long([8].into()));
    assert!(matches!(
        exif.insert(pointer),
        Err(Error::InvalidEntry { .. })
    ));
    let gps_in_ifd0 = Entry::new(Tag::GPS_LATITUDE_REF, Value::ascii("S"));
    assert!(matches!(
        exif.ifd_mut(IfdKind::Primary).insert(gps_in_ifd0),
        Err(Error::InvalidEntry { .. })
    ));
    let replaced = exif
        .insert(Entry::new(Tag::MAKE, Value::ascii("Nikon")))
        .unwrap();
    assert_eq!(
        replaced.map(|e| e.into_value()),
        Some(Value::ascii("Canon"))
    );
    assert!(exif.remove(Tag::MAKE).is_some());
    assert!(exif.entry(Tag::MAKE).is_none());
}

#[test]
fn offset_schema_is_kept_when_anchored() {
    let (mut exif, _) = with_maker_note();
    exif.maker_notes.values_mut().next().unwrap().offset_schema = Some(-12);
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert_eq!(back.offset_schema(), Some(-12));
}

/// A block written once, so its values have known source offsets.
fn written_camera() -> (Vec<u8>, Exif) {
    let mut exif = camera();
    exif.insert(Entry::new(
        Tag::IMAGE_DESCRIPTION,
        Value::ascii("SECRET-DESCRIPTION-0123456789"),
    ))
    .unwrap();
    exif.insert(Entry::new(
        Tag::GPS_LATITUDE,
        Value::Rational(
            [
                Rational::new(51, 1),
                Rational::new(30, 1),
                Rational::new(1234, 100),
            ]
            .into(),
        ),
    ))
    .unwrap();
    let bytes = ExifWriter::new().encode(&exif).unwrap();
    let back = read(&bytes);
    (bytes, back)
}

#[test]
fn unchanged_values_keep_their_offsets() {
    let (source, mut exif) = written_camera();
    let before: Vec<(Tag, Option<u32>)> =
        exif.entries().map(|(_, e)| (e.tag(), e.source())).collect();
    // Change one out-of-line value and add another, forcing new allocations.
    exif.insert(Entry::new(
        Tag::MAKE,
        Value::ascii("A much longer make than before"),
    ))
    .unwrap();
    exif.insert(Entry::new(Tag::ARTIST, Value::ascii(&"z".repeat(64))))
        .unwrap();
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    let after = read(&out);
    for (tag, offset) in before {
        if tag == Tag::MAKE || offset.is_none() {
            continue;
        }
        let moved = after.entry(tag).and_then(|e| e.source());
        assert_eq!(moved, offset, "{tag} moved");
    }
    assert_eq!(after, exif);
}

#[test]
fn removed_values_do_not_leak_into_the_output() {
    let (source, mut exif) = written_camera();
    assert!(contains(&source, b"SECRET"));
    exif.remove(Tag::IMAGE_DESCRIPTION);
    exif.remove_ifd(IfdKind::GPS);
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    assert!(!contains(&out, b"SECRET"), "removed text survived");
    let latitude = 1234u32.to_le_bytes();
    assert!(!contains(&out, &latitude), "removed GPS survived");
    assert_eq!(read(&out), exif);
}

#[test]
fn dangling_data_references_are_dropped_with_the_source() {
    // A strip offset past the end of the source (found by fuzzing: written
    // back unchanged it pointed at unrelated bytes of a larger output).
    let (mut source, strip) = tiff_with_strip();
    source.truncate(usize::try_from(strip).unwrap());
    let (exif, _) = ExifReader::new().read(&source).unwrap();
    assert!(exif.entry(Tag::STRIP_OFFSETS).is_some());
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    let back = read(&out);
    assert!(back.entry(Tag::STRIP_OFFSETS).is_none());
    assert!(back.entry(Tag::STRIP_BYTE_COUNTS).is_none());
    assert_eq!(back.get_tag::<u16>(Tag::IMAGE_WIDTH), Ok(Some(4)));
}

/// An Exif block: `tail` right after the header, then IFD1, of the LONG
/// entries `ifd1` makes for where the tail is, then IFD0, with one inline
/// Orientation, chained to IFD1. Returns the block and where the tail is.
fn block_with_ifd1(tail: &[u8], ifd1: impl FnOnce(u32) -> Vec<(u16, u32)>) -> (Vec<u8>, u32) {
    block_with_ifd1_in(ByteOrder::LittleEndian, tail, ifd1)
}

/// [`block_with_ifd1`] in `order`.
fn block_with_ifd1_in(
    order: ByteOrder,
    tail: &[u8],
    ifd1: impl FnOnce(u32) -> Vec<(u16, u32)>,
) -> (Vec<u8>, u32) {
    let mut t = Tiff::in_order(order);
    let at = t.blob(tail);
    let entries: Vec<_> = ifd1(at)
        .into_iter()
        .map(|(tag, value)| (tag, LONG, 1, value))
        .collect();
    let ifd1 = t.ifd(&entries, 0);
    let ifd0 = t.ifd(&[(0x0112, SHORT, 1, t.short(1))], ifd1);
    (t.root(ifd0), at)
}

const THUMB: &[u8] = b"\xFF\xD8THUMB\xFF\xD9";
const ORPHAN: &[u8] = b"ORPHANSECRET";

/// IFD1 referencing [`THUMB`] by offset and length, then [`ORPHAN`], which
/// nothing references.
fn unextracted_thumbnail() -> (Vec<u8>, Exif) {
    let len = u32::try_from(THUMB.len()).unwrap();
    let mut tail = THUMB.to_vec();
    tail.extend_from_slice(ORPHAN);
    let (source, _) = block_with_ifd1(&tail, |at| vec![(0x0201, at), (0x0202, len)]);
    let (exif, _) = ExifReader::new()
        .load_thumbnail(false)
        .read(&source)
        .unwrap();
    assert!(exif.thumbnail().is_none());
    (source, exif)
}

#[test]
fn the_data_of_a_removed_reference_is_freed_however_it_was_removed() {
    let removals: [fn(&mut Exif); 3] = [
        |exif| {
            exif.remove_ifd(IfdKind::Thumbnail);
        },
        |exif| {
            exif.ifd_mut(IfdKind::Thumbnail)
                .remove(Tag::JPEG_INTERCHANGE_FORMAT);
        },
        |exif| {
            exif.ifd_mut(IfdKind::Thumbnail).retain(|_| false);
        },
    ];
    for (i, remove) in removals.into_iter().enumerate() {
        let (source, mut exif) = unextracted_thumbnail();
        // Unchanged, the thumbnail stays.
        let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
        assert!(
            contains(&out, THUMB),
            "{i}: an unchanged reference lost its data"
        );
        remove(&mut exif);
        let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
        assert!(!contains(&out, THUMB), "{i}: the thumbnail survived");
        // Bytes nothing referenced stay, by default, and reading reports
        // them.
        assert!(contains(&out, ORPHAN), "{i}: unreferenced bytes went");
        let (read, diagnostics) = ExifReader::new().read(&out).unwrap();
        assert_eq!(read, exif);
        assert_eq!(
            diagnostics.unreferenced(),
            Some(ORPHAN.len() as u64),
            "{i}: {diagnostics:?}"
        );
        assert!(diagnostics.iter().all(|d| matches!(
            d.kind,
            crate::diagnostic::DiagnosticKind::UnreferencedData { .. }
        )));
    }
}

#[test]
fn removed_strips_are_freed() {
    // IFD1 holds its image as a strip, not as a JPEG.
    let (source, _) = block_with_ifd1(b"PIXELS", |at| vec![(0x0111, at), (0x0117, 6)]);
    let (mut exif, _) = ExifReader::new().read(&source).unwrap();
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    assert!(contains(&out, b"PIXELS"));
    exif.remove_ifd(IfdKind::Thumbnail);
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    assert!(!contains(&out, b"PIXELS"), "the removed strip survived");
}

#[test]
fn removed_data_goes_when_the_references_were_not_recorded() {
    let (source, _) = unextracted_thumbnail();
    // The smallest budget the read fits in without recording the
    // references: their charge is the read's last.
    let read = |max_alloc: usize| {
        let limits = crate::Limits::DEFAULT.max_alloc(Some(max_alloc));
        ExifReader::new()
            .load_thumbnail(false)
            .limits(limits)
            .read(&source)
            .unwrap()
            .0
    };
    let mut exif = (0..4096)
        .map(read)
        .find(|exif| {
            exif.ifd(IfdKind::Thumbnail)
                .is_some_and(|ifd| ifd.entries().len() == 2)
        })
        .unwrap();
    assert!(exif.layout.as_ref().unwrap().referenced.is_none());
    exif.strip(Strip::THUMBNAIL);
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    assert!(!contains(&out, THUMB), "a removed thumbnail stayed");
}

#[test]
fn data_another_reference_shares_stays() {
    // IFD0's strip and IFD1's thumbnail point at the same bytes, the strip
    // in any unsigned type the writer takes.
    let len = u32::try_from(THUMB.len()).unwrap();
    let (source, at) = block_with_ifd1(THUMB, |at| vec![(0x0201, at), (0x0202, len)]);
    let byte = |v: u32| vec![u8::try_from(v).unwrap()];
    let strips: [(Value, Value); 3] = [
        (Value::Long([at].into()), Value::Long([len].into())),
        (Value::Byte(byte(at).into()), Value::Byte(byte(len).into())),
        (
            Value::Undefined(byte(at).into()),
            Value::Undefined(byte(len).into()),
        ),
    ];
    for (offsets, lengths) in strips {
        let what = format!("{offsets:?}");
        let (mut exif, _) = ExifReader::new()
            .load_thumbnail(false)
            .read(&source)
            .unwrap();
        let ifd0 = exif.ifd_mut(IfdKind::Primary);
        ifd0.entries.push(Entry::new(Tag::STRIP_OFFSETS, offsets));
        ifd0.entries
            .push(Entry::new(Tag::STRIP_BYTE_COUNTS, lengths));
        ifd0.normalize();
        // As if read so: the layout records both references.
        let len_of_source = u32::try_from(source.len()).unwrap();
        let referenced = exif.referenced(len_of_source);
        exif.layout.as_mut().unwrap().referenced = Some(referenced);
        exif.remove_ifd(IfdKind::Thumbnail);
        let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
        assert!(
            contains(&out, THUMB),
            "data the {what} strip still references went"
        );
    }
}

/// A block whose IFD1 holds `ifd1`, read with the thumbnail extracted, and
/// given an IFD0 strip at the offset and of the length `strip` makes for
/// where the tail is.
fn with_ifd0_strip(
    tail: &[u8],
    ifd1: impl FnOnce(u32) -> Vec<(u16, u32)>,
    strip: impl FnOnce(u32) -> (u32, u32),
) -> (Vec<u8>, Exif) {
    let (source, tail_at) = block_with_ifd1(tail, ifd1);
    let (at, len) = strip(tail_at);
    let (mut exif, _) = ExifReader::new().read(&source).unwrap();
    let ifd0 = exif.ifd_mut(IfdKind::Primary);
    ifd0.entries
        .push(Entry::new(Tag::STRIP_OFFSETS, Value::Long([at].into())));
    ifd0.entries.push(Entry::new(
        Tag::STRIP_BYTE_COUNTS,
        Value::Long([len].into()),
    ));
    ifd0.normalize();
    (source, exif)
}

#[test]
fn a_clean_write_copies_overlapping_data_once() {
    // IFD1's strip and IFD0's overlap.
    let (source, exif) = with_ifd0_strip(
        b"PIXELSXY",
        |at| vec![(0x0111, at), (0x0117, 8)],
        |at| (at + 2, 4),
    );
    let clean = ExifWriter::new().preserve_unreferenced(false);
    let out = clean.source(&source).encode(&exif).unwrap();
    assert!(contains(&out, b"PIXELSXY"));
}

#[test]
fn a_clean_write_does_not_copy_what_it_writes() {
    // The extracted thumbnail stays at its offset, which IFD0's strip
    // references too.
    let len = u32::try_from(THUMB.len()).unwrap();
    let (source, exif) = with_ifd0_strip(
        THUMB,
        |at| vec![(0x0201, at), (0x0202, len)],
        |at| (at, len),
    );
    assert!(exif.thumbnail().is_some());
    let clean = ExifWriter::new().preserve_unreferenced(false);
    let out = clean.source(&source).encode(&exif).unwrap();
    assert!(contains(&out, THUMB));
}

#[test]
fn a_thumbnail_overlapping_the_header_is_freed_past_it() {
    // IFD1 references from inside the header to the thumbnail's end: the
    // thumbnail's bytes are its last part.
    let thumb = u32::try_from(THUMB.len()).unwrap();
    let (source, _) = block_with_ifd1(THUMB, |at| vec![(0x0201, 4), (0x0202, at + thumb - 4)]);
    let (mut exif, _) = ExifReader::new()
        .load_thumbnail(false)
        .read(&source)
        .unwrap();
    exif.strip(Strip::THUMBNAIL);
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    assert!(!contains(&out, THUMB), "a removed thumbnail stayed");
}

#[test]
fn a_clean_write_refuses_a_thumbnail_overlapping_the_header() {
    // IFD1 references from inside the header to the thumbnail's end. The
    // header is written anew, so the entry would point into it.
    let thumb = u32::try_from(THUMB.len()).unwrap();
    for order in [ByteOrder::LittleEndian, ByteOrder::BigEndian] {
        let (source, _) = block_with_ifd1_in(order, THUMB, |at| {
            vec![(0x0201, 4), (0x0202, at + thumb - 4)]
        });
        let (exif, _) = ExifReader::new()
            .load_thumbnail(false)
            .read(&source)
            .unwrap();
        let clean = ExifWriter::new().preserve_unreferenced(false);
        assert!(
            matches!(
                clean.source(&source).encode(&exif),
                Err(Error::Malformed { offset: 4, .. })
            ),
            "{order:?}"
        );
    }
}

#[test]
fn a_thumbnail_past_the_end_is_freed_up_to_it() {
    // IFD1 says the thumbnail runs 11 bytes past the end of the block.
    // The thumbnail is the block's last bytes, so it must come after the
    // tables: IFD1 points forward at it.
    let len = u32::try_from(THUMB.len()).unwrap() + 11;
    let mut t = Tiff::new();
    let ifd1 = t.ifd(&[(0x0201, LONG, 1, 0), (0x0202, LONG, 1, len)], 0);
    let ifd0 = t.ifd(&[(0x0112, SHORT, 1, 1)], ifd1);
    let at = t.raw(THUMB);
    t.patch(Tiff::field(ifd1, 0), at);
    let source = t.root(ifd0);
    let (mut exif, _) = ExifReader::new().read(&source).unwrap();
    assert!(exif.thumbnail().is_none());
    assert!(
        exif.ifd(IfdKind::Thumbnail)
            .unwrap()
            .entry(Tag::JPEG_INTERCHANGE_FORMAT)
            .is_some()
    );
    exif.remove_ifd(IfdKind::Thumbnail);
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    assert!(!contains(&out, THUMB), "the thumbnail's bytes survived");
}

#[test]
fn unreferenced_bytes_can_be_left_out() {
    let (source, exif) = unextracted_thumbnail();
    let clean = ExifWriter::new().preserve_unreferenced(false);
    let out = clean.source(&source).encode(&exif).unwrap();
    assert!(!contains(&out, ORPHAN), "unreferenced bytes survived");
    // What the model references stays, and reads back the same.
    assert!(contains(&out, THUMB));
    let (back, diagnostics) = ExifReader::new().load_thumbnail(false).read(&out).unwrap();
    assert_eq!(back, exif);
    // Nothing unreferenced is left to report, in the output; the source
    // reports the orphan, but for its first byte: it follows the
    // odd-length thumbnail, where alignment padding goes.
    assert_eq!(diagnostics.unreferenced(), Some(0), "{diagnostics:?}");
    let (_, diagnostics) = ExifReader::new().read(&source).unwrap();
    assert_eq!(diagnostics.unreferenced(), Some(ORPHAN.len() as u64 - 1));
}

/// Writing into image files: TIFF, and JPEG and PNG streams.
#[cfg(any(
    feature = "tiff",
    all(feature = "std", any(feature = "jpeg", feature = "png"))
))]
mod files {
    use super::*;
    #[cfg(all(feature = "std", any(feature = "tiff", feature = "jpeg")))]
    use crate::test_util::streams::CountedStream;
    use crate::{ExifReader, ExifWriter};

    #[test]
    #[cfg(all(feature = "png", feature = "std"))]
    fn an_oversized_source_block_fails_on_both_paths() {
        use crate::test_util::files::EMPTY_TIFF;
        use crate::test_util::files::png::{chunk, png};

        // A PNG whose eXIf chunk holds a TIFF block bigger than `max_metadata`.
        let mut tiff = EMPTY_TIFF.to_vec();
        tiff.resize(4096, 0);
        let png = png(&[
            chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0]),
            chunk(b"eXIf", &tiff),
            chunk(b"IDAT", b"x"),
        ]);
        let (exif, _) = ExifReader::new().read(&png).unwrap();
        let tight = ExifWriter::new().limits(crate::Limits {
            max_metadata: 1024,
            ..crate::Limits::DEFAULT
        });
        let limit = |r: crate::Result<()>| {
            matches!(
                r,
                Err(crate::Error::LimitExceeded(
                    crate::diagnostic::Limit::Metadata
                ))
            )
        };
        assert!(limit(tight.write(&exif, &png).map(drop)));
        assert!(limit(tight.write_stream(
            &exif,
            std::io::Cursor::new(&png),
            &mut Vec::new()
        )));
        // Within the limit, both paths agree.
        let mut streamed = Vec::new();
        ExifWriter::new()
            .write_stream(&exif, std::io::Cursor::new(&png), &mut streamed)
            .unwrap();
        assert_eq!(streamed, ExifWriter::new().write(&exif, &png).unwrap());
    }

    #[test]
    #[cfg(all(feature = "jpeg", feature = "std"))]
    fn jpeg_streams_walk_the_scan_once() {
        // An Exif APP1, then a 4 MB scan with no `FF` bytes in it.
        const SCAN: usize = 4 << 20;
        let tiff = ExifWriter::new().encode(&camera()).unwrap();
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&u16::try_from(tiff.len() + 8).unwrap().to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0, 2]);
        jpeg.resize(jpeg.len() + SCAN, 0x5A);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let counter = std::rc::Rc::new(core::cell::Cell::new(0));
        let stream = || CountedStream::sharing(&jpeg, &counter);

        let (mut exif, _) = ExifReader::new().read_from(stream()).unwrap();
        assert!(
            counter.get() < SCAN + 64 * 1024,
            "read_from read {} bytes",
            counter.get()
        );
        counter.set(0);
        let fast = ExifReader::new().scan_image_data(crate::ImageDataScan::Never);
        fast.read_from(stream()).unwrap();
        assert!(counter.get() < 64 * 1024, "read {} bytes", counter.get());

        exif.set_tag(Tag::ARTIST, "exifkit").unwrap();
        counter.set(0);
        let mut streamed = Vec::new();
        ExifWriter::new()
            .write_stream(&exif, stream(), &mut streamed)
            .unwrap();
        // The scan is read twice: once for the walk (source block and plan
        // together), once to copy it through.
        assert!(
            counter.get() < 2 * SCAN + 128 * 1024,
            "write_stream read {} bytes",
            counter.get()
        );
        assert_eq!(streamed, ExifWriter::new().write(&exif, &jpeg).unwrap());
    }

    #[test]
    #[cfg(all(feature = "tiff", feature = "std"))]
    fn tiff_streams_read_metadata_not_image_data() {
        // IFD0 { ImageWidth, StripOffsets, StripByteCounts, Make } with an 8 MB
        // strip after it.
        use crate::test_util::files::tiff::ASCII;
        const STRIP: u32 = 8 << 20;
        let mut t = Tiff::new();
        let ifd0 = t.ifd(
            &[
                (0x0100, LONG, 1, 64),
                (0x010F, ASCII, 6, 0),
                (0x0111, LONG, 1, 0),
                (0x0117, LONG, 1, STRIP),
            ],
            0,
        );
        let make = t.blob(b"Canon\0\0\0");
        t.patch(Tiff::field(ifd0, 1), make);
        let strip: Vec<u8> = (0..STRIP).map(|i| i as u8).collect();
        let strip_at = t.blob(&strip);
        t.patch(Tiff::field(ifd0, 2), strip_at);
        let tiff = t.root(ifd0);
        let counter = std::rc::Rc::new(core::cell::Cell::new(0));
        let stream = || CountedStream::sharing(&tiff, &counter);

        let (exif, _) = ExifReader::new().read_from(stream()).unwrap();
        assert!(
            counter.get() < 64 * 1024,
            "read_from read {} bytes",
            counter.get()
        );
        assert_eq!(exif, ExifReader::new().read(&tiff).unwrap().0);

        let mut edited = exif.clone();
        edited.set_tag(Tag::ARTIST, "exifkit").unwrap();
        counter.set(0);
        let mut streamed = Vec::new();
        ExifWriter::new()
            .write_stream(&edited, stream(), &mut streamed)
            .unwrap();
        // The strip is read once, to copy it through; the plan reads only
        // metadata.
        assert!(
            counter.get() < STRIP as usize + 128 * 1024,
            "write_stream read {} bytes",
            counter.get()
        );
        assert_eq!(streamed, ExifWriter::new().write(&edited, &tiff).unwrap());

        // With the file as an explicit source, the image data comes from the
        // source: the same output, and `src` read only for its header.
        let with_source = ExifWriter::new().source(&tiff);
        assert_eq!(with_source.write(&edited, &tiff).unwrap(), streamed);
        counter.set(0);
        let mut from_source = Vec::new();
        with_source
            .write_stream(&edited, stream(), &mut from_source)
            .unwrap();
        assert!(counter.get() < 64 * 1024, "read {} bytes", counter.get());
        assert_eq!(from_source, streamed);
    }

    #[test]
    #[cfg(feature = "tiff")]
    fn raw_magic_needs_a_byte_order_that_can_carry_it() {
        // Found in review: RW2 and ORF `IIRS` exist only little-endian, so
        // writing them big-endian would give a header no reader recognizes.
        let mut tiff = b"IIU\0\x08\0\0\0\x01\0".to_vec();
        tiff.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
        tiff.extend_from_slice(&[0; 4]);
        let (exif, _) = ExifReader::new().read(&tiff).unwrap();
        let out = ExifWriter::new().write(&exif, &tiff).unwrap();
        assert_eq!(&out[..4], b"IIU\0");
        let big_endian = ExifWriter::new().byte_order(crate::tiff::ByteOrder::BigEndian);
        assert!(matches!(
            big_endian.write(&exif, &tiff),
            Err(Error::Unsupported { .. })
        ));
        // ORF has a big-endian form, so it converts.
        let mut orf = tiff.clone();
        orf[2..4].copy_from_slice(b"RO");
        let (exif, _) = ExifReader::new().read(&orf).unwrap();
        let out = big_endian.write(&exif, &orf).unwrap();
        assert_eq!(&out[..4], b"MMOR");
        assert_eq!(ExifReader::new().read(&out).unwrap().0.entries().count(), 1);
    }

    #[test]
    #[cfg(feature = "tiff")]
    fn values_sharing_source_bytes_are_written_once() {
        // Found in review: Make and Model pointing at the same bytes, and
        // Software at a suffix of them, all kept in place by the writer.
        use crate::test_util::files::tiff::ASCII;
        // IFD0 first, so the block written back unchanged is the same.
        let mut t = Tiff::new();
        let ifd0 = t.ifd(
            &[
                (0x010F, ASCII, 8, 0),
                (0x0110, ASCII, 8, 0),
                (0x0131, ASCII, 5, 0),
            ],
            0,
        );
        let text = t.blob(b"ACME Co\0");
        for (index, at) in [(0, text), (1, text), (2, text + 3)] {
            t.patch(Tiff::field(ifd0, index), at);
        }
        let tiff = t.root(ifd0);
        let (exif, _) = ExifReader::new().read(&tiff).unwrap();
        let out = ExifWriter::new().source(&tiff).encode(&exif).unwrap();
        assert_eq!(ExifReader::new().read(&out).unwrap().0, exif);
        // Unchanged, they all stay where they were: the block is the same.
        assert_eq!(out, tiff);
        // An edit to one of them still moves only that one.
        let mut edited = exif.clone();
        edited.set_tag(Tag::MODEL, "Widget 3000").unwrap();
        let out = ExifWriter::new().source(&tiff).encode(&edited).unwrap();
        assert_eq!(ExifReader::new().read(&out).unwrap().0, edited);
    }
}

#[test]
fn numbers_in_undefined_values_survive_a_change_of_byte_order() {
    use crate::tag::{LearningIntention, LearningUsage};
    use crate::value::LearningPolicy;

    let policy = LearningPolicy::new(LearningIntention::OptOut)
        .with(LearningUsage::DataMining, LearningIntention::OptIn)
        .unwrap();
    let mut exif = camera();
    exif.set(tag::LEARNING_OPT_OUT_IN, policy.clone()).unwrap();
    let ucs2 = |order: ByteOrder| {
        let mut bytes = b"UNICODE\0".to_vec();
        for unit in [u16::from(b'h'), u16::from(b'i')] {
            order.put_u16(&mut bytes, unit);
        }
        Value::Undefined(bytes.into())
    };
    exif.set_tag(Tag::USER_COMMENT, ucs2(exif.byte_order()))
        .unwrap();
    let swapped = exif.byte_order().opposite();
    // Written in the other byte order, its SHORTs are converted (`read`
    // also checks the reader finds the value valid).
    let out = ExifWriter::new().byte_order(swapped).encode(&exif).unwrap();
    let back = read(&out);
    assert_eq!(back.byte_order(), swapped);
    assert_eq!(back.get(tag::LEARNING_OPT_OUT_IN), Ok(Some(policy.clone())));
    // The policy is Exif 3.1, where UTF-16 text left over is rewritten,
    // here as ASCII, rather than swapped.
    assert_eq!(
        back.entry(Tag::USER_COMMENT).unwrap().value(),
        &Value::Undefined(b"ASCII\0\0\0hi".into())
    );
    // Merged into a model of the other byte order, too.
    let mut target = Exif::new();
    assert_ne!(target.byte_order(), back.byte_order());
    target.merge(&back, |_, _| true);
    assert_eq!(target.get(tag::LEARNING_OPT_OUT_IN), Ok(Some(policy)));
}

#[test]
fn unicode_text_is_converted_only_when_it_is_utf16() {
    let comment = |exif: &Exif| exif.entry(Tag::USER_COMMENT).unwrap().value().clone();
    let text = |exif: &Exif| {
        exif.get(tag::USER_COMMENT)
            .unwrap()
            .unwrap()
            .text()
            .unwrap()
    };
    // Exif 3.0's UTF-8 "é" has no byte order; Exif 2.32's UTF-16 has.
    let utf8 = Value::Undefined(b"UNICODE\0\xC3\xA9".into());
    let utf16 = |order: ByteOrder| {
        let mut bytes = b"UNICODE\0".to_vec();
        order.put_u16(&mut bytes, 0xE9);
        Value::Undefined(bytes.into())
    };
    for (version, stored, swapped) in [
        (&b"0300"[..], utf8.clone(), utf8),
        (
            b"0232",
            utf16(ByteOrder::LittleEndian),
            utf16(ByteOrder::BigEndian),
        ),
    ] {
        let exif = exif_with(&[
            (Tag::EXIF_VERSION, Value::Undefined(version.into())),
            (Tag::USER_COMMENT, stored.clone()),
        ]);
        assert_eq!(exif.byte_order(), ByteOrder::LittleEndian);
        assert_eq!(text(&exif), "é");
        // Written in the other byte order.
        let out = ExifWriter::new()
            .byte_order(ByteOrder::BigEndian)
            .encode(&exif)
            .unwrap();
        let back = read(&out);
        assert_eq!(comment(&back), swapped, "{version:?}");
        assert_eq!(text(&back), "é", "{version:?}");
        // Merged into a model of the other byte order.
        let mut target = Exif::new();
        assert_eq!(target.byte_order(), ByteOrder::LittleEndian);
        target.merge(&back, |_, _| true);
        assert_eq!(comment(&target), stored, "{version:?}");
        assert_eq!(text(&target), "é", "{version:?}");
    }
}

#[test]
fn utf16_text_left_in_a_3_0_model_is_written_as_utf8_in_the_other_order() {
    // U+C3A9 as UTF-16 LE, left in a 3.0 model: swapped, its bytes would
    // be UTF-8 "é".
    let stored = Value::Undefined(b"UNICODE\0\xA9\xC3".into());
    let exif = exif_with(&[
        (Tag::EXIF_VERSION, Value::Undefined(b"0300".into())),
        (Tag::USER_COMMENT, stored.clone()),
    ]);
    assert_eq!(exif.byte_order(), ByteOrder::LittleEndian);
    let comment = |exif: &Exif| exif.entry(Tag::USER_COMMENT).unwrap().value().clone();
    let text = |exif: &Exif| {
        exif.get(tag::USER_COMMENT)
            .unwrap()
            .unwrap()
            .text()
            .unwrap()
    };
    assert_eq!(text(&exif), "\u{C3A9}");
    // In the same order, it is written as it is.
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert_eq!(comment(&back), stored);
    // In the other, as the UTF-8 it reads as.
    let out = ExifWriter::new()
        .byte_order(ByteOrder::BigEndian)
        .encode(&exif)
        .unwrap();
    let back = read(&out);
    assert_eq!(
        comment(&back),
        Value::Undefined("UNICODE\0\u{C3A9}".as_bytes().into())
    );
    assert_eq!(text(&back), "\u{C3A9}");
    // UTF-16 that does not decode whole (an odd byte left over) is written
    // as it is, rather than lose that byte.
    let odd = Value::Undefined(b"UNICODE\0\xFF\xFEA\0\xFF".into());
    let exif = exif_with(&[
        (Tag::EXIF_VERSION, Value::Undefined(b"0300".into())),
        (Tag::USER_COMMENT, odd.clone()),
    ]);
    let out = ExifWriter::new()
        .byte_order(ByteOrder::BigEndian)
        .encode(&exif)
        .unwrap();
    assert_eq!(comment(&read(&out)), odd);
}

#[test]
fn an_old_style_jpeg_page_keeps_its_jpeg() {
    // An old-style TIFF page: IFD1's strip and its JPEG are the same bytes,
    // the page's image data. The reader does not take it for a thumbnail.
    let len = u32::try_from(THUMB.len()).unwrap();
    let (source, _) = block_with_ifd1(THUMB, |at| {
        vec![(0x0111, at), (0x0117, len), (0x0201, at), (0x0202, len)]
    });
    let drops: [fn(&mut Exif); 2] = [
        |exif| {
            exif.strip(Strip::THUMBNAIL);
        },
        |exif| exif.set_thumbnail(None),
    ];
    for (i, drop) in drops.into_iter().enumerate() {
        let (mut exif, diagnostics) = ExifReader::new().read(&source).unwrap();
        assert!(diagnostics.is_empty(), "{i}: {diagnostics:?}");
        assert_eq!(exif.thumbnail(), None, "{i}");
        let has_jpeg = |exif: &Exif| {
            let ifd1 = exif.ifd(IfdKind::Thumbnail).unwrap();
            ifd1.entry(Tag::JPEG_INTERCHANGE_FORMAT).is_some()
                && ifd1.entry(Tag::JPEG_INTERCHANGE_FORMAT_LENGTH).is_some()
        };
        assert!(has_jpeg(&exif), "{i}");
        // Dropping the thumbnail keeps the page's data and what points at it.
        drop(&mut exif);
        assert!(has_jpeg(&exif), "{i}");
        let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
        let back = read(&out);
        let ifd1 = back.ifd(IfdKind::Thumbnail).unwrap();
        let first = |tag| ifd1.entry(tag).unwrap().value().u32s().next().unwrap();
        let start = first(Tag::STRIP_OFFSETS);
        assert_eq!(first(Tag::JPEG_INTERCHANGE_FORMAT), start, "{i}");
        let start = usize::try_from(start).unwrap();
        assert_eq!(out.get(start..start + THUMB.len()), Some(THUMB), "{i}");
    }
    // A JPEG apart from the strip is a thumbnail, still extracted.
    let mut tail = THUMB.to_vec();
    tail.extend_from_slice(b"PAGE");
    let (source, _) = block_with_ifd1(&tail, |at| {
        vec![(0x0111, at + len), (0x0117, 4), (0x0201, at), (0x0202, len)]
    });
    let (exif, _) = ExifReader::new().read(&source).unwrap();
    assert_eq!(exif.thumbnail(), Some(THUMB));
}

#[test]
fn a_reference_without_a_length_is_kept_however_long_the_source() {
    // StripOffsets at 200, with no StripByteCounts, then with a count of 0:
    // nothing to copy. Written against a 256-byte source without its
    // unreferenced bytes, the output is shorter than 200 bytes, so if
    // keeping the entry depended on where the offset falls, writing the
    // output again would drop it.
    for counts in [None, Some(0u32)] {
        let mut t = Tiff::new();
        let mut entries = vec![(0x0111, LONG, 1, 200)];
        entries.extend(counts.map(|count| (0x0117, LONG, 1, count)));
        let ifd0 = t.ifd(&entries, 0);
        let mut block = t.root(ifd0);
        block.resize(256, 0);
        let (exif, _) = ExifReader::new().read(&block).unwrap();
        let writer = |source| {
            ExifWriter::new()
                .preserve_unreferenced(false)
                .source(source)
        };
        let out = writer(&block).encode(&exif).unwrap();
        assert!(out.len() < 200);
        let (back, _) = ExifReader::new().read(&out).unwrap();
        assert_eq!(
            back.entry(Tag::STRIP_OFFSETS).map(|e| e.value().clone()),
            Some(Value::Long([200].into()))
        );
        let again = writer(&out).encode(&back).unwrap();
        assert_eq!(again, out, "{counts:?}");
    }
}

#[test]
fn ifd1_strips_beside_an_extracted_thumbnail_need_the_source() {
    // IFD1 holds a thumbnail, extracted, and a strip of its own apart from
    // it: the writer writes the thumbnail, but only a source has the strip.
    let len = u32::try_from(THUMB.len()).unwrap();
    let mut tail = THUMB.to_vec();
    tail.extend_from_slice(b"PAGE");
    let (source, _) = block_with_ifd1(&tail, |at| {
        vec![(0x0111, at + len), (0x0117, 4), (0x0201, at), (0x0202, len)]
    });
    let (exif, _) = ExifReader::new().read(&source).unwrap();
    assert_eq!(exif.thumbnail(), Some(THUMB));
    assert!(matches!(
        ExifWriter::new().encode(&exif),
        Err(Error::Unsupported { .. })
    ));
    // With the source, the strip is copied and still found.
    let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
    let back = read(&out);
    let ifd1 = back.ifd(IfdKind::Thumbnail).unwrap();
    let strip = ifd1
        .entry(Tag::STRIP_OFFSETS)
        .unwrap()
        .value()
        .u32s()
        .next();
    let strip = usize::try_from(strip.unwrap()).unwrap();
    assert_eq!(out.get(strip..strip + 4), Some(&b"PAGE"[..]));
    assert_eq!(back.thumbnail(), Some(THUMB));
}

#[test]
fn removed_previews_take_their_bytes() {
    // A JPEG's Exif holding a preview strip in IFD0 and a thumbnail in
    // IFD1, each after the tables that point at it.
    const PREVIEW: &[u8] = b"PREVIEWSTRIP";
    let len = |data: &[u8]| u32::try_from(data.len()).unwrap();
    let mut t = Tiff::new();
    let ifd1 = t.ifd(&[(0x0201, LONG, 1, 0), (0x0202, LONG, 1, len(THUMB))], 0);
    let ifd0 = t.ifd(
        &[
            (0x0112, SHORT, 1, 1),
            (0x0111, LONG, 1, 0),
            (0x0117, LONG, 1, len(PREVIEW)),
        ],
        ifd1,
    );
    let preview = t.blob(PREVIEW);
    t.patch(Tiff::field(ifd0, 1), preview);
    let thumb = t.blob(THUMB);
    t.patch(Tiff::field(ifd1, 0), thumb);
    let source = t.root(ifd0);
    for load_thumbnail in [true, false] {
        // A block, as a JPEG holds it: decoded, its pixels are elsewhere.
        let (mut exif, _) = ExifReader::new()
            .load_thumbnail(load_thumbnail)
            .decode(&source)
            .unwrap();
        assert!(exif.has_previews());
        // IFD0's preview strip and the thumbnail, however it was held.
        assert_eq!(exif.remove_previews().image_count(), 2, "{load_thumbnail}");
        let out = ExifWriter::new().source(&source).encode(&exif).unwrap();
        assert!(
            !contains(&out, PREVIEW),
            "{load_thumbnail}: the preview stayed"
        );
        assert!(
            !contains(&out, THUMB),
            "{load_thumbnail}: the thumbnail stayed"
        );
        let (back, _) = ExifReader::new().decode(&out).unwrap();
        assert!(!back.has_previews(), "{load_thumbnail}");
        assert_eq!(
            back.get(crate::tag::ORIENTATION).unwrap(),
            Some(crate::tag::Orientation::Normal)
        );
    }
}

const IMAGE: &[u8] = b"MAINPIXL";
const SMALL: &[u8] = b"PREVIEW!";
const FULL: &[u8] = b"FULLRES!";

/// A TIFF file: IFD0, its image marked full-resolution, with two SubIFDs,
/// a reduced-resolution preview (marked) and a full-resolution image
/// (unmarked), chained to IFD1 holding a JPEG thumbnail and `ifd1`'s other
/// entries. `pages` more pages follow IFD1, each with an image.
fn tiff_with_previews(ifd1: &[RawEntry], pages: usize) -> Vec<u8> {
    let mut t = Tiff::new();
    let strip = |t: &mut Tiff, data: &[u8], subfile: u32| -> Vec<RawEntry> {
        let at = t.blob(data);
        vec![
            (0x00FE, LONG, 1, subfile),
            (0x0111, LONG, 1, at),
            (0x0117, LONG, 1, 8),
        ]
    };
    let mut next = 0;
    for _ in 0..pages {
        let entries = strip(&mut t, FULL, 0);
        next = t.ifd(&entries, next);
    }
    let thumb = t.blob(THUMB);
    let mut entries = vec![
        (0x0201, LONG, 1, thumb),
        (0x0202, LONG, 1, u32::try_from(THUMB.len()).unwrap()),
    ];
    entries.extend_from_slice(ifd1);
    entries.sort_by_key(|entry| entry.0);
    let ifd1 = t.ifd(&entries, next);
    let small = strip(&mut t, SMALL, 1);
    let small = t.ifd(&small, 0);
    let full = strip(&mut t, FULL, 0);
    let full = t.ifd(&full, 0);
    let tables = t.blob(&[small, full].map(u32::to_le_bytes).concat());
    let mut ifd0 = strip(&mut t, IMAGE, 0);
    ifd0.push((0x014A, LONG, 2, tables));
    let ifd0 = t.ifd(&ifd0, ifd1);
    t.root(ifd0)
}

#[test]
fn a_tiffs_previews_go_and_its_images_stay() {
    let file = tiff_with_previews(&[], 0);
    for load_thumbnail in [true, false] {
        let reader = ExifReader::new().load_thumbnail(load_thumbnail);
        let (mut exif, _) = reader.read(&file).unwrap();
        assert!(exif.has_previews());
        let removed = exif.remove_previews();
        // IFD1 held nothing but the thumbnail, and no page follows it: it
        // goes whole, rather than stay a page without image data.
        let kinds: Vec<_> = removed.ifds.iter().map(|ifd| ifd.kind()).collect();
        assert_eq!(
            kinds,
            [IfdKind::Thumbnail, IfdKind::SubIfd(0)],
            "{load_thumbnail}"
        );
        assert_eq!(removed.image_count(), 2, "{load_thumbnail}");
        assert_eq!(removed.thumbnail.is_some(), load_thumbnail);
        // Extracted, the thumbnail's references are the model's; else they
        // are IFD1's entries, and go as its JPEG.
        assert_eq!(
            removed.data_references.len(),
            if load_thumbnail { 0 } else { 2 }
        );
        assert!(!exif.has_previews(), "{load_thumbnail}");
        // IFD0's image and the full-resolution SubIFD stay.
        assert!(exif.ifd(IfdKind::SubIfd(1)).is_some());
        assert!(exif.ifd(IfdKind::Thumbnail).is_none());
        assert!(
            exif.ifd(IfdKind::Primary)
                .unwrap()
                .entry(Tag::STRIP_OFFSETS)
                .is_some()
        );
        // Written back into the file, which takes the `tiff` feature.
        #[cfg(feature = "tiff")]
        {
            let out = ExifWriter::new().write(&exif, &file).unwrap();
            assert!(
                contains(&out, IMAGE) && contains(&out, FULL),
                "{load_thumbnail}"
            );
            assert!(
                !contains(&out, SMALL),
                "{load_thumbnail}: the preview stayed"
            );
            assert!(
                !contains(&out, THUMB),
                "{load_thumbnail}: the thumbnail stayed"
            );
            let (back, _) = ExifReader::new().read(&out).unwrap();
            assert!(!back.has_previews(), "{load_thumbnail}");
        }
    }
}

#[test]
fn a_thumbnail_ifd_with_pages_after_it_keeps_its_place() {
    // As in a CR2: pages follow IFD1, and raw decoders find them by their
    // place in the chain. The thumbnail goes; IFD1 stays where it is.
    let file = tiff_with_previews(&[], 2);
    let (mut exif, _) = ExifReader::new().read(&file).unwrap();
    let removed = exif.remove_previews();
    let kinds: Vec<_> = removed.ifds.iter().map(|ifd| ifd.kind()).collect();
    assert_eq!(kinds, [IfdKind::SubIfd(0)]);
    assert!(removed.thumbnail.is_some());
    assert_eq!(removed.image_count(), 2);
    assert!(exif.ifd(IfdKind::Thumbnail).is_some());
    assert!(exif.ifd(IfdKind::Chain(2)).is_some());
    assert!(exif.ifd(IfdKind::Chain(3)).is_some());
    assert!(!exif.has_previews());
}

#[test]
fn an_old_style_jpeg_page_marked_full_resolution_keeps_its_jpeg() {
    // IFD1 marked full-resolution, by `NewSubfileType` or the old
    // `SubfileType`, its JPEG its only data: the page's image, not a
    // thumbnail, whether the reader took it out as one or not.
    for marker in [(0x00FE, LONG, 1, 0), (0x00FF, SHORT, 1, 1)] {
        let file = tiff_with_previews(&[marker], 0);
        for load_thumbnail in [true, false] {
            let (mut exif, _) = ExifReader::new()
                .load_thumbnail(load_thumbnail)
                .read(&file)
                .unwrap();
            let removed = exif.remove_previews();
            let context = format!("{marker:?}, {load_thumbnail}");
            assert!(removed.data_references.is_empty(), "{context}");
            assert!(removed.thumbnail.is_none(), "{context}");
            // SubIFD 0's preview only: the page's JPEG is not one.
            assert_eq!(removed.image_count(), 1, "{context}");
            assert!(exif.ifd(IfdKind::Thumbnail).is_some(), "{context}");
            assert!(!exif.has_previews(), "{context}");
            #[cfg(feature = "tiff")]
            {
                let out = ExifWriter::new().write(&exif, &file).unwrap();
                assert!(contains(&out, THUMB), "{context}: the page's image went");
            }
        }
    }
    // Marked reduced-resolution, IFD1 is a preview, and goes whole.
    let file = tiff_with_previews(&[(0x00FE, LONG, 1, 1)], 0);
    let (mut exif, _) = ExifReader::new().read(&file).unwrap();
    let removed = exif.remove_previews();
    assert!(
        removed
            .ifds
            .iter()
            .any(|ifd| ifd.kind() == IfdKind::Thumbnail)
    );
}

#[test]
fn a_page_moved_into_ifd1_keeps_its_full_resolution_image() {
    // IFD1, a reduced-resolution page with a thumbnail, then IFD2, a page
    // whose pixels are all in its full-resolution SubIFD: IFD1 goes, and
    // IFD2, moved into its place, stays with its SubIFD.
    let mut t = Tiff::new();
    let full = t.blob(FULL);
    let sub = t.ifd(
        &[
            (0x00FE, LONG, 1, 0),
            (0x0111, LONG, 1, full),
            (0x0117, LONG, 1, 8),
        ],
        0,
    );
    let ifd2 = t.ifd(&[(0x00FE, LONG, 1, 0), (0x014A, LONG, 1, sub)], 0);
    let thumb = t.blob(THUMB);
    let ifd1 = t.ifd(
        &[
            (0x00FE, LONG, 1, 1),
            (0x0201, LONG, 1, thumb),
            (0x0202, LONG, 1, u32::try_from(THUMB.len()).unwrap()),
        ],
        ifd2,
    );
    let image = t.blob(IMAGE);
    let ifd0 = t.ifd(
        &[
            (0x00FE, LONG, 1, 0),
            (0x0111, LONG, 1, image),
            (0x0117, LONG, 1, 8),
        ],
        ifd1,
    );
    let file = t.root(ifd0);
    let (mut exif, _) = ExifReader::new().read(&file).unwrap();
    let before = exif.ifds().len();
    let removed = exif.remove_previews();
    let kinds: Vec<_> = removed.ifds.iter().map(|ifd| ifd.kind()).collect();
    assert_eq!(kinds, [IfdKind::Thumbnail]);
    assert!(removed.thumbnail.is_some());
    assert_eq!(exif.ifds().len(), before - 1);
    assert!(!exif.has_previews());
    #[cfg(feature = "tiff")]
    {
        let out = ExifWriter::new().write(&exif, &file).unwrap();
        assert!(contains(&out, IMAGE) && contains(&out, FULL));
        assert!(!contains(&out, THUMB));
    }
}

#[test]
fn a_page_moved_into_ifd1_stays_a_page() {
    // IFD1, a reduced-resolution page, then IFD2, an unmarked old-style
    // JPEG page. Moved into IFD1, the page is marked full-resolution, so
    // it is not taken for a thumbnail by the next removal.
    const PAGE: &[u8] = b"JPEGPAGE";
    let mut t = Tiff::new();
    let page = t.blob(PAGE);
    let ifd2 = t.ifd(&[(0x0201, LONG, 1, page), (0x0202, LONG, 1, 8)], 0);
    let small = t.blob(SMALL);
    let ifd1 = t.ifd(
        &[
            (0x00FE, LONG, 1, 1),
            (0x0111, LONG, 1, small),
            (0x0117, LONG, 1, 8),
        ],
        ifd2,
    );
    let image = t.blob(IMAGE);
    let ifd0 = t.ifd(&[(0x0111, LONG, 1, image), (0x0117, LONG, 1, 8)], ifd1);
    let file = t.root(ifd0);
    let (mut exif, _) = ExifReader::new().read(&file).unwrap();
    let removed = exif.remove_previews();
    let kinds: Vec<_> = removed.ifds.iter().map(|ifd| ifd.kind()).collect();
    assert_eq!(kinds, [IfdKind::Thumbnail]);
    assert_eq!(
        exif.get_in(IfdKind::Thumbnail, tag::NEW_SUBFILE_TYPE),
        Ok(Some(0))
    );
    assert!(!exif.has_previews());
    assert!(exif.remove_previews().is_empty());
    assert!(
        exif.ifd(IfdKind::Thumbnail)
            .unwrap()
            .entry(Tag::JPEG_INTERCHANGE_FORMAT)
            .is_some()
    );
    // Written and read again, the reader takes the page's JPEG out as a
    // thumbnail; it is still the page's, and stays.
    #[cfg(feature = "tiff")]
    {
        let out = ExifWriter::new().write(&exif, &file).unwrap();
        assert!(contains(&out, PAGE) && !contains(&out, SMALL));
        let (mut back, _) = ExifReader::new().read(&out).unwrap();
        assert!(!back.has_previews());
        assert!(back.remove_previews().is_empty());
        let again = ExifWriter::new().write(&back, &out).unwrap();
        assert!(contains(&again, PAGE));
    }
}

#[test]
fn a_thumbnail_ifd_with_a_full_resolution_sub_ifd_keeps_it() {
    // The last IFD1, unmarked, holds a thumbnail and a full-resolution
    // SubIFD: the thumbnail goes, and IFD1 stays for its SubIFD.
    let mut t = Tiff::new();
    let full = t.blob(FULL);
    let sub = t.ifd(
        &[
            (0x00FE, LONG, 1, 0),
            (0x0111, LONG, 1, full),
            (0x0117, LONG, 1, 8),
        ],
        0,
    );
    let thumb = t.blob(THUMB);
    let ifd1 = t.ifd(
        &[
            (0x014A, LONG, 1, sub),
            (0x0201, LONG, 1, thumb),
            (0x0202, LONG, 1, u32::try_from(THUMB.len()).unwrap()),
        ],
        0,
    );
    let image = t.blob(IMAGE);
    let ifd0 = t.ifd(&[(0x0111, LONG, 1, image), (0x0117, LONG, 1, 8)], ifd1);
    let file = t.root(ifd0);
    for load_thumbnail in [true, false] {
        let (mut exif, _) = ExifReader::new()
            .load_thumbnail(load_thumbnail)
            .read(&file)
            .unwrap();
        let removed = exif.remove_previews();
        assert!(removed.ifds.is_empty(), "{load_thumbnail}");
        assert!(exif.ifd(IfdKind::Thumbnail).is_some(), "{load_thumbnail}");
        assert!(exif.ifd(IfdKind::SubIfd(0)).is_some(), "{load_thumbnail}");
        assert!(!exif.has_previews(), "{load_thumbnail}");
        #[cfg(feature = "tiff")]
        {
            let out = ExifWriter::new().write(&exif, &file).unwrap();
            assert!(contains(&out, FULL), "{load_thumbnail}: the image went");
            assert!(!contains(&out, THUMB), "{load_thumbnail}");
        }
    }
}

#[test]
fn a_duplicate_thumbnail_pair_goes_too() {
    // IFD1 holds two JPEG pairs; the reader takes out the first, the
    // second stays a duplicate. A page follows, so IFD1 stays, and both
    // thumbnails go.
    const OTHER: &[u8] = b"2NDTHUMB";
    let mut t = Tiff::new();
    let page = t.blob(FULL);
    let ifd2 = t.ifd(&[(0x0111, LONG, 1, page), (0x0117, LONG, 1, 8)], 0);
    let thumb = t.blob(THUMB);
    let other = t.blob(OTHER);
    let ifd1 = t.ifd(
        &[
            (0x0201, LONG, 1, thumb),
            (0x0201, LONG, 1, other),
            (0x0202, LONG, 1, u32::try_from(THUMB.len()).unwrap()),
            (0x0202, LONG, 1, 8),
        ],
        ifd2,
    );
    let image = t.blob(IMAGE);
    let ifd0 = t.ifd(&[(0x0111, LONG, 1, image), (0x0117, LONG, 1, 8)], ifd1);
    let file = t.root(ifd0);
    for load_thumbnail in [true, false] {
        let (mut exif, _) = ExifReader::new()
            .load_thumbnail(load_thumbnail)
            .read(&file)
            .unwrap();
        assert!(exif.has_previews(), "{load_thumbnail}");
        // The thumbnail, held or as IFD1's references, is one image.
        assert_eq!(exif.remove_previews().image_count(), 1, "{load_thumbnail}");
        assert!(!exif.has_previews(), "{load_thumbnail}");
        #[cfg(feature = "tiff")]
        {
            let out = ExifWriter::new().write(&exif, &file).unwrap();
            assert!(contains(&out, FULL), "{load_thumbnail}");
            assert!(!contains(&out, THUMB), "{load_thumbnail}");
            assert!(
                !contains(&out, OTHER),
                "{load_thumbnail}: the duplicate stayed"
            );
        }
    }
}

#[test]
fn the_same_bytes_decoded_as_a_block_lose_every_image() {
    // Decoded, the TIFF's bytes are a block whose pixels are elsewhere:
    // every image in it, IFD0's own data included, is a copy.
    let file = tiff_with_previews(&[], 0);
    let (mut exif, _) = ExifReader::new().decode(&file).unwrap();
    let removed = exif.remove_previews();
    let kinds: Vec<_> = removed.ifds.iter().map(|ifd| ifd.kind()).collect();
    assert_eq!(
        kinds,
        [IfdKind::Thumbnail, IfdKind::SubIfd(0), IfdKind::SubIfd(1)]
    );
    let tags: Vec<_> = removed.data_references.iter().map(|e| e.tag()).collect();
    assert_eq!(tags, [Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS]);
    assert_eq!(removed.image_count(), 4);
    // IFD0's data counts while its references are there.
    let mut taken = removed.clone();
    taken.data_references.clear();
    assert_eq!(taken.image_count(), 3);
    assert!(!exif.has_previews());
    // A JPEG file whose APP1 holds the block reads the same way.
    #[cfg(feature = "jpeg")]
    {
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&file);
        let jpeg = crate::test_util::files::jpeg::jpeg_with(&app1);
        let (mut from_jpeg, _) = ExifReader::new().read(&jpeg).unwrap();
        let removed = from_jpeg.remove_previews();
        assert_eq!(removed.ifds.len(), 3);
        assert_eq!(removed.data_references.len(), 2);
    }
}

#[test]
fn decode_takes_a_block_with_or_without_its_header() {
    let file = tiff_with_previews(&[], 0);
    let mut with_header = b"Exif\0\0".to_vec();
    with_header.extend_from_slice(&file);
    let (plain, _) = ExifReader::new().decode(&file).unwrap();
    let (headed, _) = ExifReader::new().decode(&with_header).unwrap();
    assert_eq!(plain, headed);
    // `read` takes a block with its header as a block too.
    let (mut read, _) = ExifReader::new().read(&with_header).unwrap();
    assert_eq!(read.remove_previews().ifds.len(), 3);
    // Not a block: refused, never guessed.
    assert!(matches!(
        ExifReader::new().decode(b"\xFF\xD8\xFF\xE0 not exif"),
        Err(Error::InvalidHeader)
    ));
}

#[test]
fn remove_unwritable_leaves_what_the_writer_writes() {
    use crate::diagnostic::DiagnosticKind;
    use crate::test_util::files::tiff::ASCII;
    const KEPT: &[u8] = b"Alice Kept Name\0";
    const PII: &[u8] = b"SECRET PII NAME\0";
    // IFD0 repeats `Artist`, holds a `Copyright` of an unknown type and a
    // JPEG preview cut off with the file, as in a truncated raw file; IFD1's
    // strip lies past the end of the file.
    let mut t = Tiff::new();
    let kept = t.blob(KEPT);
    let pii = t.blob(PII);
    let image = t.blob(IMAGE);
    let ifd1 = t.ifd(&[(0x0111, LONG, 1, 0x00FF_FF00), (0x0117, LONG, 1, 8)], 0);
    let ifd0 = t.ifd(
        &[
            (0x0111, LONG, 1, image),
            (0x0117, LONG, 1, 8),
            (0x013B, ASCII, 16, kept),
            (0x013B, ASCII, 16, pii),
            (0x0201, LONG, 1, 0x00FF_FF00),
            (0x0202, LONG, 1, 64),
            (0x8298, 99, 1, 0),
        ],
        ifd1,
    );
    let file = t.root(ifd0);
    let (read, diagnostics) = ExifReader::new().read(&file).unwrap();
    let kinds: Vec<_> = diagnostics.iter().map(|d| d.kind).collect();
    assert!(kinds.contains(&DiagnosticKind::DuplicateTag));
    assert!(kinds.contains(&DiagnosticKind::UnknownType(99)));

    let mut exif = read.clone();
    assert!(exif.has_unwritable());
    // The second `Artist`, the `Copyright`, IFD0's JPEG pair and IFD1's
    // strip pair.
    assert_eq!(exif.remove_unwritable(), 6);
    assert!(!exif.has_unwritable());
    assert_eq!(exif.remove_unwritable(), 0);
    let ifd0 = exif.ifd(IfdKind::Primary).unwrap();
    assert!(ifd0.duplicates().is_empty());
    assert!(ifd0.entry(Tag::COPYRIGHT).is_none());
    assert!(ifd0.entry(Tag::STRIP_OFFSETS).is_some());
    assert!(ifd0.entry(Tag::JPEG_INTERCHANGE_FORMAT).is_none());
    assert_eq!(
        exif.get(tag::ARTIST).unwrap().as_deref(),
        Some("Alice Kept Name")
    );
    let ifd1 = exif.ifd(IfdKind::Thumbnail).unwrap();
    assert!(ifd1.entry(Tag::STRIP_OFFSETS).is_none());
    assert!(ifd1.entry(Tag::STRIP_BYTE_COUNTS).is_none());
    // `retain` asks about every copy: the duplicate `Artist` passes, and
    // stays.
    let mut retained = read.clone();
    assert_eq!(retained.retain(|_, entry| entry.tag() == Tag::ARTIST), 1);
    let duplicates = retained.ifd(IfdKind::Primary).unwrap().duplicates();
    assert_eq!(duplicates.len(), 1);
    assert_eq!(duplicates[0].tag(), Tag::ARTIST);

    // The model is now what the writer writes, from it or from the one read:
    // the writer takes it as read from the file, the dangling references it
    // no longer holds included.
    #[cfg(feature = "tiff")]
    for model in [&exif, &read] {
        let out = ExifWriter::new().write(model, &file).unwrap();
        let (back, _) = ExifReader::new().read(&out).unwrap();
        assert_eq!(back, exif);
        assert!(!back.has_unwritable());
        assert!(!contains(&out, b"SECRET"));
    }
}
