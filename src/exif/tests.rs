use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::Exif;
use crate::ifd::{Entry, IfdKind};
use crate::tag;
use crate::tag::{Namespace, Tag, Version};
use crate::value::{AltitudeDatum, Value};

fn short(tag: Tag, v: u16) -> Entry {
    Entry::new(tag, Value::Short(vec![v]))
}

/// IFD0 with strips, an unknown tag and a duplicate, and IFD1.
fn model() -> Exif {
    let mut exif = Exif::new();
    let ifd0 = exif.ifd_mut(IfdKind::Primary);
    ifd0.entries = vec![
        short(Tag::IMAGE_WIDTH, 2),
        Entry::new(Tag::MAKE, Value::Ascii(b"Canon".to_vec())),
        Entry::new(Tag::STRIP_OFFSETS, Value::Long(vec![8])),
        Entry::new(Tag::STRIP_BYTE_COUNTS, Value::Long(vec![2])),
        short(Tag::new(Namespace::Main, 0xC000), 1),
    ];
    ifd0.duplicates = vec![Entry::new(Tag::MAKE, Value::Ascii(b"Nikon".to_vec()))];
    exif.ifd_mut(IfdKind::Thumbnail)
        .insert(short(Tag::COMPRESSION, 6))
        .unwrap();
    exif
}

#[test]
fn retain_counts_duplicates_and_keeps_image_data_references() {
    let mut exif = model();
    let mut asked = Vec::new();
    let removed = exif.retain(|kind, entry| {
        asked.push((kind, entry.tag()));
        false
    });
    // Width, Make and its duplicate, the unknown tag, IFD1's Compression.
    assert_eq!(removed, 5);
    assert!(!asked.iter().any(|(_, tag)| tag.is_data_reference()));
    assert!(asked.contains(&(IfdKind::Thumbnail, Tag::COMPRESSION)));
    let left: Vec<Tag> = exif.entries().map(|(_, e)| e.tag()).collect();
    assert_eq!(left, [Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS]);
    assert!(exif.ifd(IfdKind::Primary).unwrap().duplicates().is_empty());
}

#[test]
fn merge_copies_what_is_not_the_files() {
    let mut other = model();
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(short(Tag::new(Namespace::Main, 0xC001), 7))
        .unwrap();
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(Tag::MAKER_NOTE, Value::Undefined(b"x".to_vec())))
        .unwrap();
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::Primary)
        .insert(Entry::new(Tag::MAKE, Value::Ascii(b"Sony".to_vec())))
        .unwrap();

    // Make (replacing Sony), the Exif IFD's unknown tag. Not the width,
    // strips or unknown IFD0 tag (the file's), the MakerNote, IFD1, or
    // Make's duplicate.
    assert_eq!(exif.merge(&other, |_, _| true), 2);
    let tags: Vec<(IfdKind, Tag)> = exif.entries().map(|(k, e)| (k, e.tag())).collect();
    assert_eq!(
        tags,
        [
            (IfdKind::Primary, Tag::MAKE),
            (IfdKind::EXIF, Tag::new(Namespace::Main, 0xC001))
        ]
    );
    assert_eq!(
        exif.get_tag::<String>(Tag::MAKE).unwrap().as_deref(),
        Some("Canon")
    );
}

#[test]
fn merge_asks_keep() {
    let mut exif = Exif::new();
    assert_eq!(exif.merge(&model(), |_, entry| entry.tag() != Tag::MAKE), 0);
    assert!(exif.entry(Tag::MAKE).is_none());
}

#[test]
fn ifd_retain_offers_every_entry() {
    let mut exif = model();
    let ifd0 = exif.ifd_mut(IfdKind::Primary);
    assert_eq!(ifd0.retain(|e| e.tag() != Tag::STRIP_OFFSETS), 1);
    assert!(ifd0.entry(Tag::STRIP_OFFSETS).is_none());
}

#[test]
fn strip_keeps_a_pages_image_data_in_ifd1() {
    // An old-style JPEG page: IFD1's JPEGInterchangeFormat is its image.
    let mut exif = Exif::new();
    let ifd1 = exif.ifd_mut(IfdKind::Thumbnail);
    ifd1.entries = vec![
        Entry::new(Tag::STRIP_OFFSETS, Value::Long(vec![100])),
        Entry::new(Tag::STRIP_BYTE_COUNTS, Value::Long(vec![10])),
        Entry::new(Tag::JPEG_INTERCHANGE_FORMAT, Value::Long(vec![100])),
        Entry::new(Tag::JPEG_INTERCHANGE_FORMAT_LENGTH, Value::Long(vec![10])),
    ];
    ifd1.normalize();
    assert_eq!(exif.strip(crate::Strip::THUMBNAIL), 0);
    assert_eq!(exif.ifd(IfdKind::Thumbnail).unwrap().len(), 4);
}

#[test]
fn merge_fills_gaps_in_how_to_show_the_image() {
    let mut other = Exif::new();
    other.set_tag(Tag::ORIENTATION, 6u16).unwrap();
    other
        .set_tag(Tag::X_RESOLUTION, crate::value::Rational::new(300, 1))
        .unwrap();
    other.set_tag(Tag::MAKE, "Canon").unwrap();
    let mut exif = Exif::new();
    // The re-encoder rotated the pixels and said so.
    exif.set_tag(Tag::ORIENTATION, 1u16).unwrap();
    exif.set_tag(Tag::MAKE, "Encoder").unwrap();

    // The resolution and Make; not the orientation.
    assert_eq!(exif.merge(&other, |_, _| true), 2);
    assert_eq!(exif.get_tag::<u16>(Tag::ORIENTATION).unwrap(), Some(1));
    assert!(exif.entry(Tag::X_RESOLUTION).is_some());
    assert_eq!(
        exif.get_tag::<String>(Tag::MAKE).unwrap().as_deref(),
        Some("Canon")
    );
}

#[test]
fn merge_replaces_a_misplaced_image_tag() {
    let mut other = Exif::new();
    other.set_tag(Tag::ORIENTATION, 6u16).unwrap();
    let mut exif = Exif::new();
    // Misplaced in the Exif IFD, where `get` does not read it: a gap, which
    // the donor's value fills where the spec places it.
    exif.ifd_mut(IfdKind::EXIF)
        .insert(short(Tag::ORIENTATION, 1))
        .unwrap();
    assert_eq!(exif.merge(&other, |_, _| true), 1);
    assert_eq!(
        exif.get(tag::ORIENTATION),
        Ok(Some(crate::tag::Orientation::Rotate90))
    );
    let copies: Vec<_> = exif.copies(Tag::ORIENTATION).map(|(k, _)| k).collect();
    assert_eq!(copies, [IfdKind::Primary]);
    // One where the spec places it stays the target's.
    let mut exif = Exif::new();
    exif.set_tag(Tag::ORIENTATION, 1u16).unwrap();
    assert_eq!(exif.merge(&other, |_, _| true), 0);
    assert_eq!(
        exif.get(tag::ORIENTATION),
        Ok(Some(crate::tag::Orientation::Normal))
    );
}

#[test]
fn merge_replaces_the_targets_value_where_it_is() {
    let mut other = Exif::new();
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(Tag::MAKE, Value::Ascii(b"Canon".to_vec())))
        .unwrap();
    let mut exif = Exif::new();
    exif.set_tag(Tag::MAKE, "Sony").unwrap();
    assert_eq!(exif.merge(&other, |_, _| true), 1);
    assert_eq!(
        exif.get_tag::<String>(Tag::MAKE).unwrap().as_deref(),
        Some("Canon")
    );
    assert!(
        exif.ifd(IfdKind::EXIF)
            .is_none_or(|ifd| ifd.entry(Tag::MAKE).is_none())
    );

    // A target holding it twice keeps one.
    let mut exif = Exif::new();
    exif.set_tag(Tag::MAKE, "Sony").unwrap();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(Tag::MAKE, Value::Ascii(b"Nikon".to_vec())))
        .unwrap();
    assert_eq!(exif.merge(&other, |_, _| true), 1);
    let makes: Vec<(IfdKind, Tag)> = exif
        .entries()
        .map(|(k, e)| (k, e.tag()))
        .filter(|&(_, tag)| tag == Tag::MAKE)
        .collect();
    assert_eq!(makes, [(IfdKind::Primary, Tag::MAKE)]);
    assert_eq!(
        exif.get_tag::<String>(Tag::MAKE).unwrap().as_deref(),
        Some("Canon")
    );
}

#[test]
fn merge_keeps_exif_version_where_the_guard_reads_it() {
    let version = |v: &[u8]| Entry::new(Tag::EXIF_VERSION, Value::Undefined(v.to_vec()));
    let from = |kind, v: &[u8]| {
        let mut other = Exif::new();
        other.ifd_mut(kind).insert(version(v)).unwrap();
        other
    };
    // In both IFDs, the 0230 lands in the Exif IFD, so 0220 cannot
    // lower it afterwards.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::Primary)
        .insert(version(b"0220"))
        .unwrap();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0220"))
        .unwrap();
    assert_eq!(exif.merge(&from(IfdKind::EXIF, b"0230"), |_, _| true), 1);
    assert_eq!(exif.merge(&from(IfdKind::EXIF, b"0220"), |_, _| true), 0);
    assert_eq!(exif.exif_version(), Some(Version::new(2, 30)));
    assert!(
        exif.ifd(IfdKind::Primary)
            .unwrap()
            .entry(Tag::EXIF_VERSION)
            .is_none()
    );

    // Misplaced in the donor, it lands in the target's Exif IFD.
    let mut exif = Exif::new();
    assert_eq!(exif.merge(&from(IfdKind::Primary, b"0232"), |_, _| true), 1);
    assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
    assert!(
        exif.ifd(IfdKind::Primary)
            .is_none_or(|ifd| ifd.entry(Tag::EXIF_VERSION).is_none())
    );
}

#[test]
fn merge_keeps_one_copy_in_the_spec_ifd() {
    let date = |v: &str| Entry::new(Tag::DATE_TIME_ORIGINAL, Value::Ascii(v.as_bytes().to_vec()));
    let mut other = Exif::new();
    other
        .ifd_mut(IfdKind::Primary)
        .insert(date("2024:05:01 12:00:00"))
        .unwrap();
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::Primary)
        .insert(date("2020:01:01 00:00:00"))
        .unwrap();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(date("2020:01:01 00:00:00"))
        .unwrap();
    assert_eq!(exif.merge(&other, |_, _| true), 1);
    let dates: Vec<IfdKind> = exif
        .entries()
        .filter(|(_, e)| e.tag() == Tag::DATE_TIME_ORIGINAL)
        .map(|(k, _)| k)
        .collect();
    assert_eq!(dates, [IfdKind::EXIF]);
    assert_eq!(
        exif.get_tag::<String>(Tag::DATE_TIME_ORIGINAL)
            .unwrap()
            .as_deref(),
        Some("2024:05:01 12:00:00")
    );
}

#[test]
fn merge_drops_the_donors_offsets() {
    let mut other = Exif::new();
    let mut entry = Entry::new(Tag::ARTIST, Value::Ascii(b"Alice\0".to_vec()));
    entry.at = Some(128..134);
    other.ifd_mut(IfdKind::Primary).insert(entry).unwrap();
    let mut exif = Exif::new();
    assert_eq!(exif.merge(&other, |_, _| true), 1);
    let copy = exif.entry(Tag::ARTIST).unwrap();
    assert_eq!((copy.source(), copy.at.clone()), (None, None));
}

#[test]
fn a_misplaced_exif_version_does_not_count_for_writing() {
    // 3.0 declared in IFD0, where readers do not look for it.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::Primary)
        .insert(Entry::new(
            Tag::EXIF_VERSION,
            Value::Undefined(b"0300".to_vec()),
        ))
        .unwrap();
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    let declared = exif
        .ifd(IfdKind::EXIF)
        .and_then(|ifd| ifd.entry(Tag::EXIF_VERSION))
        .map(Entry::value);
    assert_eq!(declared, Some(&Value::Undefined(b"0300".to_vec())));
}

#[test]
fn merge_never_lowers_exif_version() {
    let version = |exif: &Exif| exif.exif_version();
    // The target has UTF-8 text, so it declares 3.0.
    let mut exif = Exif::new();
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(version(&exif), Some(Version::new(3, 0)));
    let mut other = Exif::new();
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::EXIF_VERSION,
            Value::Undefined(b"0230".to_vec()),
        ))
        .unwrap();
    exif.merge(&other, |_, _| true);
    assert_eq!(version(&exif), Some(Version::new(3, 0)));

    // A copied UTF-8 value raises it, as `set` would.
    let mut other = Exif::new();
    other
        .ifd_mut(IfdKind::Primary)
        .insert(Entry::new(
            Tag::ARTIST,
            Value::Utf8("Zoë".as_bytes().to_vec()),
        ))
        .unwrap();
    let mut exif = Exif::new();
    exif.merge(&other, |_, _| true);
    assert_eq!(version(&exif), Some(Version::new(3, 0)));

    // A higher source version is taken.
    let mut other = Exif::new();
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::EXIF_VERSION,
            Value::Undefined(b"0310".to_vec()),
        ))
        .unwrap();
    exif.merge(&other, |_, _| true);
    assert_eq!(version(&exif), Some(Version::new(3, 10)));
}

fn version(v: &[u8]) -> Entry {
    Entry::new(Tag::EXIF_VERSION, Value::Undefined(v.to_vec()))
}

/// The Exif IFD's declared `ExifVersion` value.
fn declared(exif: &Exif) -> Option<&Value> {
    exif.ifd(IfdKind::EXIF)?
        .entry(Tag::EXIF_VERSION)
        .map(Entry::value)
}

#[test]
fn exif_version_is_the_main_images() {
    // Only IFD1 or a SubIFD declares one: the main image does not.
    for kind in [IfdKind::Thumbnail, IfdKind::SubIfd(0), IfdKind::Chain(2)] {
        let mut exif = Exif::new();
        exif.ifd_mut(kind).insert(version(b"0300")).unwrap();
        assert_eq!(exif.exif_version(), None, "{kind}");
    }
    // IFD0's counts without the Exif IFD's, and the Exif IFD's first.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::Primary)
        .insert(version(b"0300"))
        .unwrap();
    assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0232"))
        .unwrap();
    assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
}

#[test]
fn a_copied_altitude_without_a_reference_keeps_its_datum() {
    let altitude = || {
        Entry::new(
            Tag::GPS_ALTITUDE,
            Value::Rational(alloc::vec![crate::value::Rational::new(100, 1)]),
        )
    };
    let altitude_ref = |r: u8| Entry::new(Tag::GPS_ALTITUDE_REF, Value::Byte(alloc::vec![r]));
    let datum = |exif: &Exif| exif.gps().altitude().unwrap().unwrap().datum;
    // A 2.32 donor's altitude, sea level by default, into a 3.0 target
    // whose own reference (below sea level) belonged to its own altitude.
    let mut other = Exif::new();
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(version(b"0232"))
        .unwrap();
    other.ifd_mut(IfdKind::GPS).insert(altitude()).unwrap();
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0300"))
        .unwrap();
    exif.ifd_mut(IfdKind::GPS).insert(altitude()).unwrap();
    exif.ifd_mut(IfdKind::GPS).insert(altitude_ref(3)).unwrap();
    assert_eq!(datum(&other), AltitudeDatum::SeaLevel);
    exif.merge(&other, |_, _| true);
    assert_eq!(datum(&exif), AltitudeDatum::SeaLevel);
    assert_eq!(exif.gps().altitude().unwrap().unwrap().meters, 100.0);
    // A 3.0 donor's, ellipsoidal by default, stays ellipsoidal.
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(version(b"0300"))
        .unwrap();
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0300"))
        .unwrap();
    exif.ifd_mut(IfdKind::GPS).insert(altitude_ref(3)).unwrap();
    exif.merge(&other, |_, _| true);
    assert_eq!(datum(&exif), AltitudeDatum::Ellipsoid);
    assert_eq!(exif.gps().altitude().unwrap().unwrap().meters, 100.0);
}

#[test]
fn a_copied_ellipsoidal_altitude_raises_the_version() {
    // A 3.0 donor's altitude without a reference is ellipsoidal; the
    // donor's version is not taken, so the altitude raises it.
    let mut other = Exif::new();
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(version(b"0300"))
        .unwrap();
    other
        .ifd_mut(IfdKind::GPS)
        .insert(Entry::new(
            Tag::GPS_ALTITUDE,
            Value::Rational(vec![crate::value::Rational::new(100, 1)]),
        ))
        .unwrap();
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0232"))
        .unwrap();
    exif.merge(&other, |_, e| e.tag() != Tag::EXIF_VERSION);
    assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
    let altitude = exif.gps().altitude().unwrap().unwrap();
    assert_eq!(
        (altitude.meters, altitude.datum),
        (100.0, AltitudeDatum::Ellipsoid)
    );
}

#[test]
fn a_replaced_tag_takes_its_duplicates_with_it() {
    let mut exif = with_altitude(b"0300", 1);
    exif.ifd_mut(IfdKind::GPS)
        .duplicates
        .push(Entry::new(Tag::GPS_ALTITUDE_REF, Value::Byte(vec![1])));
    exif.merge(&with_altitude(b"0232", 0), |_, _| true);
    let gps = exif.ifd(IfdKind::GPS).unwrap();
    assert!(gps.duplicates().is_empty(), "{:?}", gps.duplicates());
    assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![2])));
}

#[test]
fn copied_unicode_text_follows_the_donors_version() {
    let with_comment = |v: &[u8], comment: &[u8]| {
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::EXIF).insert(version(v)).unwrap();
        exif.ifd_mut(IfdKind::EXIF)
            .insert(Entry::new(
                Tag::USER_COMMENT,
                Value::Undefined(comment.to_vec()),
            ))
            .unwrap();
        exif
    };
    let not_version = |_: IfdKind, e: &Entry| e.tag() != Tag::EXIF_VERSION;
    // A 3.0 donor's UTF-8 "é" raises a 2.32 target.
    let mut exif = with_altitude(b"0232", 0);
    exif.merge(&with_comment(b"0300", b"UNICODE\0\xC3\xA9"), not_version);
    assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
    let comment = exif.get(tag::USER_COMMENT).unwrap().unwrap();
    assert_eq!(comment.text().as_deref(), Some("é"));
    // A 2.32 donor's UTF-16 "中" (bytes that are also UTF-8 "-N")
    // does not.
    let mut exif = with_altitude(b"0232", 0);
    exif.merge(&with_comment(b"0232", b"UNICODE\0\x2D\x4E"), not_version);
    assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
    let comment = exif.get(tag::USER_COMMENT).unwrap().unwrap();
    assert_eq!(comment.text().as_deref(), Some("中"));
}

/// A model declaring `v`, with `UserComment` `comment`, as UNDEFINED.
fn with_comment(v: &[u8], comment: &[u8]) -> Exif {
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF).insert(version(v)).unwrap();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::USER_COMMENT,
            Value::Undefined(comment.to_vec()),
        ))
        .unwrap();
    exif
}

/// UTF-16 LE "中", whose bytes are also UTF-8 "-N", and it in UTF-8.
const LEGACY_ZHONG: &[u8] = b"UNICODE\0\x2D\x4E";
const UTF8_ZHONG: &[u8] = b"UNICODE\0\xE4\xB8\xAD";

fn comment(exif: &Exif) -> (&Value, Option<String>) {
    (
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        exif.get(tag::USER_COMMENT).unwrap().unwrap().text(),
    )
}

#[test]
fn raising_the_version_across_3_0_makes_unicode_text_utf8() {
    let mut exif = with_comment(b"0232", LEGACY_ZHONG);
    exif.ifd_mut(IfdKind::EXIF).duplicates.push(Entry::new(
        Tag::USER_COMMENT,
        Value::Undefined(b"UNICODE\0H\0i\0".to_vec()),
    ));
    exif.ifd_mut(IfdKind::GPS)
        .insert(Entry::new(
            Tag::GPS_AREA_INFORMATION,
            Value::Undefined(b"UNICODE\0\xFE\xFF\0O\0K".to_vec()),
        ))
        .unwrap();
    assert_eq!(comment(&exif).1.as_deref(), Some("中"));
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
    let utf8 = Value::Undefined(UTF8_ZHONG.to_vec());
    assert_eq!(comment(&exif), (&utf8, Some("中".into())));
    let duplicate = &exif.ifd(IfdKind::EXIF).unwrap().duplicates()[0];
    assert_eq!(
        duplicate.value(),
        &Value::Undefined(b"ASCII\0\0\0Hi".to_vec())
    );
    assert_eq!(
        exif.entry(Tag::GPS_AREA_INFORMATION).unwrap().value(),
        &Value::Undefined(b"ASCII\0\0\0OK".to_vec())
    );
    // The value set is the caller's: bytes that are UTF-8 raise the
    // version and stay as they are.
    let mut exif = with_comment(b"0232", b"ASCII\0\0\0x");
    exif.set_tag(Tag::USER_COMMENT, Value::Undefined(LEGACY_ZHONG.to_vec()))
        .unwrap();
    assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
    assert_eq!(
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        &Value::Undefined(LEGACY_ZHONG.to_vec())
    );
    // Text that does not decode whole stays.
    let mut cut = with_comment(b"0232", b"UNICODE\0H\0\0\0i\0");
    cut.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(
        cut.entry(Tag::USER_COMMENT).unwrap().value(),
        &Value::Undefined(b"UNICODE\0H\0\0\0i\0".to_vec())
    );
}

#[test]
fn merge_makes_legacy_unicode_text_utf8_in_a_3_0_result() {
    let utf8 = Value::Undefined(UTF8_ZHONG.to_vec());
    let all = |_: IfdKind, _: &Entry| true;
    // The target's own, retained into a 3.0 result.
    let mut exif = with_comment(b"0232", LEGACY_ZHONG);
    let mut donor = Exif::new();
    donor.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    exif.merge(&donor, all);
    assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
    assert_eq!(comment(&exif), (&utf8, Some("中".into())));
    // A legacy donor's, copied into a 3.0 target.
    let mut exif = with_comment(b"0300", b"ASCII\0\0\0old");
    exif.merge(&with_comment(b"0232", LEGACY_ZHONG), all);
    assert_eq!(comment(&exif), (&utf8, Some("中".into())));
    // A 3.0 donor's UTF-8, into a 3.0 target, as it is: "-N".
    let mut exif = with_comment(b"0300", b"ASCII\0\0\0old");
    exif.merge(&with_comment(b"0310", LEGACY_ZHONG), all);
    assert_eq!(
        comment(&exif),
        (&Value::Undefined(LEGACY_ZHONG.to_vec()), Some("-N".into()))
    );
    // A 3.0 donor's UTF-8 over a legacy target's: the target's goes.
    let mut exif = with_comment(b"0232", LEGACY_ZHONG);
    exif.merge(&with_comment(b"0300", b"UNICODE\0-N"), all);
    assert_eq!(comment(&exif).1.as_deref(), Some("-N"));
}

#[test]
fn setting_exif_version_across_3_0_migrates_the_model() {
    let utf8 = Value::Undefined(UTF8_ZHONG.to_vec());
    let mut exif = with_altitude(b"0232", 1);
    exif.ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::USER_COMMENT,
            Value::Undefined(LEGACY_ZHONG.to_vec()),
        ))
        .unwrap();
    exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0300".to_vec()))
        .unwrap();
    assert_eq!(comment(&exif), (&utf8, Some("中".into())));
    assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![3])));
    // Within a form, nothing changes.
    for (from, to) in [(&b"0300"[..], &b"0310"[..]), (b"0220", b"0232")] {
        let mut exif = with_comment(from, LEGACY_ZHONG);
        exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(to.to_vec()))
            .unwrap();
        assert_eq!(comment(&exif).0, &Value::Undefined(LEGACY_ZHONG.to_vec()));
    }
}

#[test]
fn byte_text_is_made_utf8_keeping_its_type() {
    // **quirk:** a `UserComment` stored as BYTE, which the getter reads.
    let mut exif = with_comment(b"0232", b"ASCII\0\0\0x");
    exif.ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::USER_COMMENT,
            Value::Byte(LEGACY_ZHONG.to_vec()),
        ))
        .unwrap();
    assert_eq!(comment(&exif).1.as_deref(), Some("中"));
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(
        comment(&exif),
        (&Value::Byte(UTF8_ZHONG.to_vec()), Some("中".into()))
    );
}

#[test]
fn merge_makes_a_3_0_donors_utf16_text_utf8_across_byte_orders() {
    // U+C3A9 as UTF-16 LE, left in a 3.0 model: swapped, its bytes
    // would be UTF-8 "é".
    let donor = with_comment(b"0300", b"UNICODE\0\xA9\xC3");
    assert_eq!(comment(&donor).1.as_deref(), Some("\u{C3A9}"));
    let utf8 = Value::Undefined("UNICODE\0\u{C3A9}".as_bytes().to_vec());
    let all = |_: IfdKind, _: &Entry| true;
    let not_version = |_: IfdKind, e: &Entry| e.tag() != Tag::EXIF_VERSION;
    for (v, keep) in [
        (&b"0300"[..], &all as &dyn Fn(IfdKind, &Entry) -> bool),
        // A 2.32 target, the version not taken: the UTF-8 raises it.
        (b"0232", &not_version),
    ] {
        let mut exif = with_altitude(v, 2);
        exif.byte_order = crate::tiff::ByteOrder::BigEndian;
        exif.merge(&donor, keep);
        assert_eq!(exif.exif_version(), Some(Version::new(3, 0)), "{v:?}");
        assert_eq!(comment(&exif), (&utf8, Some("\u{C3A9}".into())), "{v:?}");
    }
}

#[test]
fn merge_converts_byte_text_across_byte_orders() {
    // BYTE text, as some writers store it and `get` reads it,
    // from a big-endian donor into a little-endian model.
    let mut donor = Exif::new();
    donor.byte_order = crate::tiff::ByteOrder::BigEndian;
    donor
        .ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::USER_COMMENT,
            Value::Byte(b"UNICODE\0\x4E\x2D".to_vec()),
        ))
        .unwrap();
    let mut exif = Exif::new();
    exif.merge(&donor, |_, _| true);
    assert_eq!(
        comment(&exif),
        (&Value::Byte(LEGACY_ZHONG.to_vec()), Some("中".into()))
    );
    // From a 3.0 donor, the comment alone: its text becomes UTF-8, which
    // raises the result to 3.0, as for UNDEFINED text.
    let mut donor = with_comment(b"0300", b"");
    donor.byte_order = crate::tiff::ByteOrder::BigEndian;
    donor
        .ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::USER_COMMENT,
            Value::Byte(b"UNICODE\0\x00\xE9".to_vec()),
        ))
        .unwrap();
    let mut exif = Exif::new();
    exif.merge(&donor, |_, e| e.tag() == Tag::USER_COMMENT);
    assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
    let utf8 = Value::Byte("UNICODE\0é".as_bytes().to_vec());
    assert_eq!(comment(&exif), (&utf8, Some("é".into())));
}

#[test]
fn merge_ignores_a_version_another_image_declares() {
    // The target's 3.0 is IFD1's: the donor's 2.32 is still higher than
    // the main image's none.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::Thumbnail)
        .insert(version(b"0300"))
        .unwrap();
    let mut other = Exif::new();
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(version(b"0232"))
        .unwrap();
    assert_eq!(exif.merge(&other, |_, _| true), 1);
    assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
}

#[test]
fn merge_writes_a_winning_version_as_undefined_digits() {
    for donor in [
        Value::Ascii(b"0310\0".to_vec()),
        Value::Byte(b"0310".to_vec()),
    ] {
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::EXIF)
            .insert(Entry::new(Tag::EXIF_VERSION, donor))
            .unwrap();
        let mut exif = Exif::new();
        assert_eq!(exif.merge(&other, |_, _| true), 1);
        assert_eq!(declared(&exif), Some(&Value::Undefined(b"0310".to_vec())));
    }
}

#[test]
fn requiring_3_0_rewrites_a_nonconforming_declaration() {
    // ASCII 3.1 becomes UNDEFINED 3.1, not 3.0.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::EXIF_VERSION,
            Value::Ascii(b"0310\0".to_vec()),
        ))
        .unwrap();
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(declared(&exif), Some(&Value::Undefined(b"0310".to_vec())));

    // A conforming one stays.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0310"))
        .unwrap();
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(declared(&exif), Some(&Value::Undefined(b"0310".to_vec())));
}

/// A model declaring `v`, with `GPSAltitudeRef` `reference` and an
/// altitude of 10 m.
fn with_altitude(v: &[u8], reference: u8) -> Exif {
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF).insert(version(v)).unwrap();
    let gps = exif.ifd_mut(IfdKind::GPS);
    gps.insert(Entry::new(
        Tag::GPS_ALTITUDE_REF,
        Value::Byte(vec![reference]),
    ))
    .unwrap();
    gps.insert(Entry::new(
        Tag::GPS_ALTITUDE,
        Value::Rational(vec![crate::value::Rational::new(10, 1)]),
    ))
    .unwrap();
    exif
}

fn altitude_ref(exif: &Exif) -> Option<&Value> {
    exif.entry(Tag::GPS_ALTITUDE_REF).map(Entry::value)
}

fn sea_level(exif: &Exif) -> (f64, AltitudeDatum) {
    let altitude = exif.gps().altitude().unwrap().unwrap();
    (altitude.meters, altitude.datum)
}

#[test]
fn raising_the_version_across_3_0_remaps_the_altitude_ref() {
    let mut exif = with_altitude(b"0232", 1);
    assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
    assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![3])));
    assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));

    // **quirk:** an ASCII reference stays ASCII.
    let mut exif = with_altitude(b"0232", 0);
    exif.ifd_mut(IfdKind::GPS)
        .insert(Entry::new(Tag::GPS_ALTITUDE_REF, Value::ascii("1")))
        .unwrap();
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(altitude_ref(&exif), Some(&Value::ascii("3")));
    assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));

    // Already 3.0: 1 is below the ellipsoid, and stays.
    let mut exif = with_altitude(b"0300", 1);
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![1])));
}

#[test]
fn merge_remaps_an_altitude_ref_written_before_3_0() {
    let title = || {
        let mut exif = Exif::new();
        exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        exif
    };
    let all = |_: IfdKind, _: &Entry| true;

    // The target's legacy reference, raised by a donor at 3.0.
    let mut exif = with_altitude(b"0232", 0);
    exif.merge(&title(), all);
    assert_eq!(altitude_ref(&exif), Some(&Value::Byte(alloc::vec![2])));
    assert_eq!(sea_level(&exif), (10.0, AltitudeDatum::SeaLevel));

    // The donor's legacy reference, into a target at 3.0.
    let mut exif = title();
    exif.merge(&with_altitude(b"0232", 1), all);
    assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
    assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![3])));
    assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));

    // Both at 3.0: the donor's 1 means the ellipsoid already.
    let mut exif = with_altitude(b"0300", 0);
    exif.merge(&with_altitude(b"0310", 1), all);
    assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![1])));
    assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::Ellipsoid));

    // The target's own reference under 3.0 stays when the donor's is
    // not taken.
    let mut exif = with_altitude(b"0300", 1);
    exif.merge(&with_altitude(b"0232", 0), |_, e| {
        e.tag() != Tag::GPS_ALTITUDE_REF
    });
    assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![1])));
}

#[test]
fn requiring_3_0_keeps_a_higher_version_ifd0_declares() {
    for misplaced in [
        Value::Ascii(b"0310\0".to_vec()),
        Value::Undefined(b"0310".to_vec()),
    ] {
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Primary)
            .insert(Entry::new(Tag::EXIF_VERSION, misplaced))
            .unwrap();
        exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(declared(&exif), Some(&Value::Undefined(b"0310".to_vec())));
        assert_eq!(exif.exif_version(), Some(Version::new(3, 10)));
    }
}

#[test]
fn raising_the_version_across_3_0_keeps_an_altitude_without_a_reference_at_sea_level() {
    let mut exif = with_altitude(b"0232", 0);
    exif.ifd_mut(IfdKind::GPS).remove(Tag::GPS_ALTITUDE_REF);
    assert_eq!(sea_level(&exif), (10.0, AltitudeDatum::SeaLevel));
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![2])));
    assert_eq!(sea_level(&exif), (10.0, AltitudeDatum::SeaLevel));

    // No altitude, no reference.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0232"))
        .unwrap();
    exif.ifd_mut(IfdKind::GPS)
        .insert(Entry::new(Tag::GPS_LATITUDE_REF, Value::ascii("N")))
        .unwrap();
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(altitude_ref(&exif), None);
}

#[test]
fn a_padded_ascii_altitude_ref_is_remapped() {
    let mut exif = with_altitude(b"0232", 0);
    exif.ifd_mut(IfdKind::GPS)
        .insert(Entry::new(
            Tag::GPS_ALTITUDE_REF,
            Value::Ascii(b"1\0\0".to_vec()),
        ))
        .unwrap();
    assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert_eq!(altitude_ref(&exif), Some(&Value::Ascii(b"3\0\0".to_vec())));
    assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));
}

#[test]
fn merge_takes_the_donors_main_image_version() {
    // The donor's IFD0 misplaces 3.1, but its Exif IFD declares 2.32:
    // that is its version.
    let mut other = Exif::new();
    other
        .ifd_mut(IfdKind::Primary)
        .insert(Entry::new(
            Tag::EXIF_VERSION,
            Value::Ascii(b"0310\0".to_vec()),
        ))
        .unwrap();
    other
        .ifd_mut(IfdKind::EXIF)
        .insert(version(b"0232"))
        .unwrap();
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0220"))
        .unwrap();
    assert_eq!(exif.merge(&other, |_, _| true), 1);
    assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
    assert_eq!(declared(&exif), Some(&Value::Undefined(b"0232".to_vec())));
    assert!(
        exif.ifd(IfdKind::Primary)
            .is_none_or(|ifd| ifd.entry(Tag::EXIF_VERSION).is_none())
    );

    // A target declaring its version in IFD0 only gets it in the Exif IFD,
    // where the spec places it, and its misplaced copy goes.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::Primary)
        .insert(version(b"0220"))
        .unwrap();
    assert_eq!(exif.merge(&other, |_, _| true), 1);
    assert_eq!(declared(&exif), Some(&Value::Undefined(b"0232".to_vec())));
    assert_eq!(exif.copies(Tag::EXIF_VERSION).count(), 1);
    assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));

    // `keep` is asked about it.
    let mut exif = Exif::new();
    assert_eq!(exif.merge(&other, |_, e| e.tag() != Tag::EXIF_VERSION), 0);
    assert_eq!(exif.exif_version(), None);
}

#[test]
fn the_altitude_ref_follows_the_main_images_version() {
    // IFD1's 3.0 does not make the main image's reference modern.
    let mut exif = with_altitude(b"0232", 1);
    exif.ifd_mut(IfdKind::EXIF).remove(Tag::EXIF_VERSION);
    exif.ifd_mut(IfdKind::Thumbnail)
        .insert(version(b"0300"))
        .unwrap();
    assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));
}

mod typed {
    use alloc::string::{String, ToString};
    use alloc::vec;

    use super::*;
    use crate::tag::{Orientation, TagOf};
    use crate::tiff::ByteOrder;
    use crate::value::{Copyright, Rational, TextEncoding, ValueError};

    /// A comment misplaced in IFD0, as some writers leave one.
    fn misplaced_comment() -> Exif {
        let mut exif = Exif::new();
        let comment = Value::Undefined(b"ASCII\0\0\0Jane Roe".to_vec());
        exif.ifd_mut(IfdKind::Primary)
            .insert(Entry::new(Tag::USER_COMMENT, comment))
            .unwrap();
        exif
    }

    #[test]
    fn reads_the_home_ifd_only() {
        let exif = misplaced_comment();
        assert_eq!(exif.get(tag::USER_COMMENT), Ok(None));
        assert!(exif.entry(Tag::USER_COMMENT).is_none());
        let found = exif
            .get_in(IfdKind::Primary, tag::USER_COMMENT)
            .unwrap()
            .unwrap();
        assert_eq!(found.text().as_deref(), Some("Jane Roe"));
        let copies: Vec<_> = exif.copies(Tag::USER_COMMENT).map(|(k, _)| k).collect();
        assert_eq!(copies, [IfdKind::Primary]);
    }

    #[test]
    fn another_images_value_is_not_the_main_images() {
        // Only the thumbnail (IFD1) has an orientation.
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Thumbnail)
            .insert(short(Tag::ORIENTATION, 6))
            .unwrap();
        assert_eq!(exif.get(tag::ORIENTATION), Ok(None));
        assert_eq!(
            exif.get_in(IfdKind::Thumbnail, tag::ORIENTATION),
            Ok(Some(Orientation::Rotate90))
        );
    }

    #[test]
    fn a_walk_decodes_what_it_will_edit() {
        let mut exif = misplaced_comment();
        let scanned: Vec<(IfdKind, String)> = exif
            .entries()
            .filter_map(|(ifd, entry)| {
                let text = exif.decode(entry, tag::USER_COMMENT).unwrap()?;
                Some((ifd, text.text()?))
            })
            .collect();
        assert_eq!(scanned, [(IfdKind::Primary, "Jane Roe".into())]);
        // Another tag's entry decodes as nothing.
        exif.set(tag::ARTIST, "Ann").unwrap();
        let artist = exif.entry(Tag::ARTIST).unwrap();
        assert_eq!(exif.decode(artist, tag::USER_COMMENT), Ok(None));
        for (ifd, _) in &scanned {
            exif.ifd_mut(*ifd).remove(Tag::USER_COMMENT);
        }
        assert_eq!(exif.copies(Tag::USER_COMMENT).count(), 0);
    }

    #[test]
    fn decoding_takes_the_models_context() {
        // UTF-16 text in a big-endian model: the byte order is the model's.
        let mut exif = Exif::new();
        exif.byte_order = ByteOrder::BigEndian;
        exif.ifd_mut(IfdKind::EXIF)
            .insert(Entry::new(
                Tag::USER_COMMENT,
                Value::Undefined(b"UNICODE\0\0O\0K".to_vec()),
            ))
            .unwrap();
        let text = exif.get(tag::USER_COMMENT).unwrap().unwrap();
        assert_eq!(text.encoding(), TextEncoding::Unicode);
        assert_eq!(text.text().as_deref(), Some("OK"));
    }

    #[test]
    fn set_takes_what_stands_for_a_value() {
        let mut exif = Exif::new();
        exif.set(tag::ARTIST, "Jane Roe").unwrap();
        exif.set(tag::X_RESOLUTION, 300).unwrap();
        exif.set(tag::IMAGE_WIDTH, 640).unwrap();
        exif.set(tag::COPYRIGHT, "Jane Roe").unwrap();
        exif.set(tag::USER_COMMENT, "hello").unwrap();
        exif.set(tag::LENS_SPECIFICATION, [Rational::new(24, 1); 4])
            .unwrap();
        assert_eq!(exif.get(tag::ARTIST), Ok(Some("Jane Roe".into())));
        assert_eq!(exif.get(tag::X_RESOLUTION), Ok(Some(Rational::new(300, 1))));
        assert_eq!(exif.get(tag::IMAGE_WIDTH), Ok(Some(640)));
        assert_eq!(
            exif.get(tag::COPYRIGHT),
            Ok(Some(Copyright {
                photographer: Some("Jane Roe".into()),
                editor: None,
            }))
        );
        assert_eq!(
            exif.get(tag::USER_COMMENT).unwrap().map(|t| t.text()),
            Some(Some("hello".into()))
        );
        assert_eq!(
            exif.get(tag::LENS_SPECIFICATION),
            Ok(Some([Rational::new(24, 1); 4]))
        );
    }

    #[test]
    fn a_fixed_count_reads_as_an_array() {
        let mut exif = Exif::new();
        // Three values where the spec gives four.
        exif.insert(Entry::new(
            Tag::LENS_SPECIFICATION,
            Value::Rational(vec![Rational::new(1, 1); 3]),
        ))
        .unwrap();
        assert_eq!(
            exif.get(tag::LENS_SPECIFICATION),
            Err(ValueError::WrongCount { found: 3 })
        );
        // The raw value is still there.
        assert_eq!(
            exif.get(TagOf::<Value>::new(Tag::LENS_SPECIFICATION))
                .unwrap()
                .unwrap()
                .count(),
            3
        );
        exif.set(tag::EXIF_VERSION, *b"0232").unwrap();
        assert_eq!(exif.get(tag::EXIF_VERSION), Ok(Some(*b"0232")));
    }

    #[test]
    fn copyright_reads_as_stored_and_writes_back_the_same() {
        let stored = |bytes: &[u8]| {
            let mut exif = Exif::new();
            exif.insert(Entry::new(Tag::COPYRIGHT, Value::Ascii(bytes.to_vec())))
                .unwrap();
            exif
        };
        // Not trimmed, so setting it back writes the same bytes.
        let mut exif = stored(b"Jane Roe \0 Ann\0");
        let copyright = exif.get(tag::COPYRIGHT).unwrap().unwrap();
        assert_eq!(copyright.photographer.as_deref(), Some("Jane Roe "));
        assert_eq!(copyright.editor.as_deref(), Some(" Ann"));
        exif.set(tag::COPYRIGHT, copyright).unwrap();
        assert_eq!(
            exif.entry(Tag::COPYRIGHT).unwrap().value(),
            &Value::Ascii(b"Jane Roe \0 Ann\0".to_vec())
        );
        // The spec's single space is no photographer.
        let editor_only = stored(b" \0Ann\0").get(tag::COPYRIGHT).unwrap().unwrap();
        assert_eq!(editor_only.photographer, None);
        // A Latin-1 sign is refused rather than replaced; the raw value
        // still has it.
        let latin = stored(b"\xA9 Jane\0");
        assert_eq!(latin.get(tag::COPYRIGHT), Err(ValueError::InvalidText));
        assert!(
            latin
                .get(TagOf::<Value>::new(Tag::COPYRIGHT))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn lookups_and_removals_take_a_key_or_a_tag() {
        let mut exif = misplaced_comment();
        exif.set(tag::USER_COMMENT, "home").unwrap();
        assert_eq!(exif.entry(tag::USER_COMMENT), exif.entry(Tag::USER_COMMENT));
        assert_eq!(exif.copies(tag::USER_COMMENT).count(), 2);
        let ifd0 = exif.ifd(IfdKind::Primary).unwrap();
        assert!(ifd0.entry(tag::USER_COMMENT).is_some());
        // One IFD's copy goes; the other stays.
        assert!(
            exif.remove_in(IfdKind::Primary, tag::USER_COMMENT)
                .is_some()
        );
        let left: Vec<_> = exif.copies(Tag::USER_COMMENT).map(|(k, _)| k).collect();
        assert_eq!(left, [IfdKind::EXIF]);
        // Every copy goes.
        assert!(exif.remove(tag::USER_COMMENT).is_some());
        assert_eq!(exif.copies(Tag::USER_COMMENT).count(), 0);
    }

    #[test]
    fn a_pages_own_set_is_read_by_name_and_removed_with_the_rest() {
        use crate::ifd::Owner;
        let page = IfdKind::Exif(Owner::Chain(2));
        let mut exif = Exif::new();
        exif.set(tag::DATE_TIME_ORIGINAL, "2024:05:01 12:00:00")
            .unwrap();
        exif.ifd_mut(page)
            .insert(Entry::new(
                Tag::DATE_TIME_ORIGINAL,
                Value::ascii("2025:06:02 08:00:00"),
            ))
            .unwrap();
        // `get` reads IFD0's set; `get_in` the page's.
        assert_eq!(
            exif.get(tag::DATE_TIME_ORIGINAL).unwrap().as_deref(),
            Some("2024:05:01 12:00:00")
        );
        assert_eq!(
            exif.get_in(page, tag::DATE_TIME_ORIGINAL)
                .unwrap()
                .as_deref(),
            Some("2025:06:02 08:00:00")
        );
        let sets: Vec<_> = exif
            .copies(Tag::DATE_TIME_ORIGINAL)
            .map(|(k, _)| k)
            .collect();
        assert_eq!(sets, [IfdKind::EXIF, page]);
        // A redaction reaches every set.
        assert!(exif.remove(tag::DATE_TIME_ORIGINAL).is_some());
        assert_eq!(exif.copies(Tag::DATE_TIME_ORIGINAL).count(), 0);
    }

    #[test]
    fn remove_in_does_not_create_an_ifd() {
        let mut exif = Exif::new();
        assert_eq!(exif.remove_in(IfdKind::GPS, Tag::GPS_LATITUDE), None);
        assert!(exif.ifd(IfdKind::GPS).is_none());
        // Duplicates in that IFD go with it.
        exif.ifd_mut(IfdKind::Primary)
            .duplicates
            .push(Entry::new(Tag::MAKE, Value::ascii("old")));
        exif.set(tag::MAKE, "Canon").unwrap();
        assert!(exif.remove_in(IfdKind::Primary, tag::MAKE).is_some());
        assert!(exif.ifd(IfdKind::Primary).unwrap().duplicates().is_empty());
    }

    #[test]
    fn keys_compare_with_tags() {
        assert_eq!(tag::ORIENTATION, Tag::ORIENTATION);
        assert_eq!(Tag::from(tag::ORIENTATION), Tag::ORIENTATION);
        assert_eq!(tag::ORIENTATION.to_string(), "Orientation");
    }
}

#[test]
fn a_pages_unicode_text_takes_its_own_sets_version() {
    use crate::ifd::Owner;
    use crate::tiff::ByteOrder;
    // IFD0 declares 2.32 (UTF-16 text); the page's Exif IFD declares 3.0,
    // so its `UNICODE` text is UTF-8.
    let page = IfdKind::Exif(Owner::Chain(2));
    let comment = || Entry::new(Tag::USER_COMMENT, Value::Undefined(b"UNICODE\0AB".to_vec()));
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0232"))
        .unwrap();
    exif.ifd_mut(IfdKind::Thumbnail);
    exif.ifd_mut(IfdKind::Chain(2))
        .insert(short(Tag::IMAGE_WIDTH, 8))
        .unwrap();
    exif.ifd_mut(page).insert(version(b"0300")).unwrap();
    exif.ifd_mut(page).insert(comment()).unwrap();
    let text = |exif: &Exif| {
        exif.get_in(page, tag::USER_COMMENT)
            .unwrap()
            .and_then(|c| c.text())
    };
    assert_eq!(text(&exif).as_deref(), Some("AB"));
    // Written in the other byte order, it is not swapped as UTF-16 would be.
    let bytes = crate::ExifWriter::new()
        .byte_order(ByteOrder::BigEndian)
        .encode(&exif)
        .unwrap();
    let (back, _) = crate::ExifReader::new().read(&bytes).unwrap();
    assert_eq!(text(&back).as_deref(), Some("AB"));
    // A set that declares no version takes the main image's.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0300"))
        .unwrap();
    exif.ifd_mut(page).insert(comment()).unwrap();
    assert_eq!(text(&exif).as_deref(), Some("AB"));
}

#[test]
fn raising_ifd0_across_3_0_rewrites_the_sets_that_follow_its_version() {
    use crate::ifd::Owner;
    // IFD0 declares 2.32. Page 2 declares nothing, so it follows: its
    // UTF-16 `中` and its altitude above sea level (0) must read the same
    // once IFD0 is 3.0. Page 3 declares 2.32 itself, and keeps it.
    let comment = || {
        Entry::new(
            Tag::USER_COMMENT,
            Value::Undefined(b"UNICODE\0\x2D\x4E".to_vec()),
        )
    };
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::EXIF)
        .insert(version(b"0232"))
        .unwrap();
    for page in [2, 3] {
        let owner = Owner::Chain(page);
        exif.ifd_mut(IfdKind::Exif(owner))
            .insert(comment())
            .unwrap();
        let gps = exif.ifd_mut(IfdKind::Gps(owner));
        gps.insert(Entry::new(Tag::GPS_ALTITUDE_REF, Value::Byte(vec![0])))
            .unwrap();
        gps.insert(Entry::new(
            Tag::GPS_ALTITUDE,
            Value::Rational(vec![crate::value::Rational::new(10, 1)]),
        ))
        .unwrap();
    }
    exif.ifd_mut(IfdKind::Exif(Owner::Chain(3)))
        .insert(version(b"0232"))
        .unwrap();
    let text = |exif: &Exif, page| {
        exif.get_in(IfdKind::Exif(Owner::Chain(page)), tag::USER_COMMENT)
            .unwrap()
            .and_then(|c| c.text())
    };
    let altitude_ref = |exif: &Exif, page| {
        exif.ifd(IfdKind::Gps(Owner::Chain(page)))
            .and_then(|ifd| ifd.entry(Tag::GPS_ALTITUDE_REF))
            .map(Entry::value)
            .cloned()
    };
    assert_eq!(text(&exif, 2).as_deref(), Some("中"));
    exif.set_tag(Tag::IMAGE_TITLE, "Café ☕").unwrap();
    assert!(super::is_v3(exif.exif_version()));
    // Page 2 follows: same text, same height, in 3.0's terms.
    assert_eq!(text(&exif, 2).as_deref(), Some("中"));
    assert_eq!(altitude_ref(&exif, 2), Some(Value::Byte(vec![2])));
    // Page 3 has its own version: untouched.
    assert_eq!(text(&exif, 3).as_deref(), Some("中"));
    assert_eq!(altitude_ref(&exif, 3), Some(Value::Byte(vec![0])));
}

#[test]
fn merge_remaps_each_sets_altitude_by_the_version_it_was_written_under() {
    use crate::ifd::Owner;
    use crate::value::Rational;
    let page = Owner::Chain(2);
    // A model declaring `version`, with an altitude of reference 0 in the
    // GPS IFD of IFD0 or of a page that declares no version of its own.
    let with = |declared: &[u8], owner: Owner| {
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::EXIF)
            .insert(version(declared))
            .unwrap();
        let gps = exif.ifd_mut(IfdKind::Gps(owner));
        gps.insert(Entry::new(Tag::GPS_ALTITUDE_REF, Value::Byte(vec![0])))
            .unwrap();
        gps.insert(Entry::new(
            Tag::GPS_ALTITUDE,
            Value::Rational(vec![Rational::new(10, 1)]),
        ))
        .unwrap();
        exif
    };
    let reference = |exif: &Exif, owner| {
        exif.ifd(IfdKind::Gps(owner))
            .and_then(|ifd| ifd.entry(Tag::GPS_ALTITUDE_REF))
            .map(Entry::value)
            .cloned()
    };
    // A 3.0 target's page means ellipsoidal height by 0; a 2.32 donor's
    // copied 0 means sea level. Only the copy is remapped.
    let mut exif = with(b"0300", page);
    exif.merge(&with(b"0232", Owner::Primary), |_, _| true);
    assert_eq!(reference(&exif, Owner::Primary), Some(Value::Byte(vec![2])));
    assert_eq!(reference(&exif, page), Some(Value::Byte(vec![0])));
    // A 2.32 target raised by a 3.0 donor's ellipsoidal 0: the copy keeps
    // its meaning, and the page, written under 2.32, is remapped.
    let mut exif = with(b"0232", page);
    exif.merge(&with(b"0300", Owner::Primary), |_, _| true);
    assert!(super::is_v3(exif.exif_version()));
    assert_eq!(reference(&exif, Owner::Primary), Some(Value::Byte(vec![0])));
    assert_eq!(reference(&exif, page), Some(Value::Byte(vec![2])));
}

/// IFD0 with an Exif IFD, IFD1 with a thumbnail, and pages 2 to 4, each
/// page with an Exif IFD and a GPS IFD. Page 3 has SubIFD 0 with an Exif
/// IFD and SubIFD 1 under it, page 4 SubIFD 2 under its Exif IFD. Each IFD
/// holds an `ImageWidth` (or, in a GPS IFD, a `GPSVersionID`) naming it.
fn pages() -> Exif {
    use crate::ifd::{Ifd, Owner};
    let mut exif = Exif::new();
    let mut add = |ifd: Ifd, n: u16| {
        let kind = ifd.kind();
        exif.insert_ifd(ifd);
        let entry = if kind.namespace() == Namespace::Gps {
            Entry::new(Tag::GPS_VERSION_ID, Value::Byte(vec![2, 2, 0, n as u8]))
        } else {
            short(Tag::IMAGE_WIDTH, n)
        };
        exif.ifd_mut(kind).insert(entry).unwrap();
    };
    add(Ifd::new(IfdKind::Primary), 0);
    add(Ifd::new(IfdKind::EXIF), 0);
    add(Ifd::new(IfdKind::Thumbnail), 1);
    for n in 2..=4 {
        add(Ifd::new(IfdKind::Chain(n)), n);
        add(Ifd::new(IfdKind::Exif(Owner::Chain(n))), n);
        add(Ifd::new(IfdKind::Gps(Owner::Chain(n))), n);
    }
    add(Ifd::sub_ifd(0, IfdKind::Chain(3)).unwrap(), 30);
    add(Ifd::new(IfdKind::Exif(Owner::SubIfd(0))), 30);
    add(Ifd::sub_ifd(1, IfdKind::SubIfd(0)).unwrap(), 31);
    add(Ifd::sub_ifd(2, IfdKind::Exif(Owner::Chain(4))).unwrap(), 40);
    exif.set_thumbnail(Some(b"\xFF\xD8\xFF\xD9".to_vec()));
    exif
}

/// Each IFD's kind, parent and the number its first entry names.
fn layout(exif: &Exif) -> Vec<(IfdKind, Option<IfdKind>, u8)> {
    exif.ifds()
        .iter()
        .map(|ifd| {
            let n = match ifd.entries().first().map(Entry::value) {
                Some(Value::Short(v)) => v[0] as u8,
                Some(Value::Byte(v)) => v[3],
                _ => 0xFF,
            };
            (ifd.kind(), ifd.parent(), n)
        })
        .collect()
}

#[test]
fn removing_a_page_moves_the_later_ones_down() {
    use crate::ifd::Owner;
    let mut exif = pages();
    let removed = exif.remove_image(Owner::Chain(3)).unwrap();
    let kinds: Vec<_> = removed.ifds.iter().map(|ifd| ifd.kind()).collect();
    assert_eq!(
        kinds,
        [
            IfdKind::Chain(3),
            IfdKind::Exif(Owner::Chain(3)),
            IfdKind::Exif(Owner::SubIfd(0)),
            IfdKind::Gps(Owner::Chain(3)),
            IfdKind::SubIfd(0),
            IfdKind::SubIfd(1),
        ]
    );
    let c = IfdKind::Chain;
    let exif_of = |n| IfdKind::Exif(Owner::Chain(n));
    let gps_of = |n| IfdKind::Gps(Owner::Chain(n));
    assert_eq!(
        layout(&exif),
        [
            (IfdKind::Primary, None, 0),
            (IfdKind::Thumbnail, None, 1),
            (c(2), None, 2),
            (c(3), None, 4),
            (IfdKind::EXIF, Some(IfdKind::Primary), 0),
            (exif_of(2), Some(c(2)), 2),
            (exif_of(3), Some(c(3)), 4),
            (gps_of(2), Some(c(2)), 2),
            (gps_of(3), Some(c(3)), 4),
            // Page 4's SubIFD keeps its number, under the moved Exif IFD.
            (IfdKind::SubIfd(2), Some(exif_of(3)), 40),
        ]
    );
    assert!(exif.thumbnail().is_some());
    assert_eq!(exif.unlinked(), None);
    let bytes = crate::ExifWriter::new().encode(&exif).unwrap();
    let (back, _) = crate::ExifReader::new().read(&bytes).unwrap();
    assert_eq!(
        back.ifd(c(3)).unwrap().entry(Tag::IMAGE_WIDTH),
        Some(&short(Tag::IMAGE_WIDTH, 4))
    );
    assert!(back.ifd(c(4)).is_none());
}

#[test]
fn removing_ifd1_drops_the_thumbnail_and_makes_page_2_ifd1() {
    use crate::ifd::Owner;
    let mut exif = pages();
    let removed = exif.remove_image(Owner::Thumbnail).unwrap();
    // The thumbnail is reported with IFD1, so a caller can tell it went.
    assert_eq!(removed.thumbnail.as_deref(), Some(&b"\xFF\xD8\xFF\xD9"[..]));
    assert!(removed.data_references.is_empty());
    assert_eq!(removed.entry_count(), 1);
    assert_eq!(
        layout(&Exif {
            ifds: removed.ifds,
            ..Exif::new()
        }),
        [(IfdKind::Thumbnail, None, 1)]
    );
    assert_eq!(exif.thumbnail(), None);
    let found = |kind| {
        exif.ifd(kind).map(|ifd| {
            layout(&Exif {
                ifds: vec![ifd.clone()],
                ..Exif::new()
            })[0]
                .2
        })
    };
    assert_eq!(found(IfdKind::Thumbnail), Some(2));
    assert_eq!(found(IfdKind::Exif(Owner::Thumbnail)), Some(2));
    assert_eq!(found(IfdKind::Chain(2)), Some(3));
    assert_eq!(found(IfdKind::Chain(3)), Some(4));
    assert_eq!(found(IfdKind::Chain(4)), None);
    assert_eq!(
        exif.ifd(IfdKind::SubIfd(0)).and_then(|ifd| ifd.parent()),
        Some(IfdKind::Chain(2))
    );
    assert_eq!(exif.unlinked(), None);
}

#[test]
fn removing_the_last_page_or_a_sub_ifd_moves_nothing() {
    use crate::ifd::Owner;
    let mut exif = pages();
    let before = layout(&exif);
    let removed = exif.remove_image(Owner::Chain(4)).unwrap();
    assert_eq!(
        removed.ifds.len(),
        4,
        "page 4, its Exif and GPS IFDs, SubIFD 2"
    );
    assert_eq!(exif.ifds().len(), before.len() - 4);
    assert!(exif.ifd(IfdKind::Chain(3)).is_some());
    // A SubIFD takes the SubIFDs under it, and frees its number only.
    let removed = exif.remove_image(Owner::SubIfd(0)).unwrap();
    let kinds: Vec<_> = removed.ifds.iter().map(|ifd| ifd.kind()).collect();
    assert_eq!(
        kinds,
        [
            IfdKind::Exif(Owner::SubIfd(0)),
            IfdKind::SubIfd(0),
            IfdKind::SubIfd(1)
        ]
    );
    assert!(exif.ifd(IfdKind::Chain(3)).is_some());
    assert_eq!(exif.unlinked(), None);
    // An image the model does not hold removes nothing, and moves nothing.
    let before = exif.clone();
    assert!(exif.remove_image(Owner::Chain(9)).unwrap().is_empty());
    assert!(exif.remove_image(Owner::SubIfd(0)).unwrap().is_empty());
    assert_eq!(exif, before);
}

#[test]
fn removing_a_thumbnail_without_its_ifd_still_moves_the_pages() {
    use crate::ifd::Owner;
    // The writer makes up IFD1 for the thumbnail, so page 2 is linked.
    let mut exif = Exif::new();
    exif.set_thumbnail(Some(b"\xFF\xD8\xFF\xD9".to_vec()));
    exif.remove_ifd(IfdKind::Thumbnail);
    exif.ifd_mut(IfdKind::Chain(2))
        .insert(short(Tag::IMAGE_WIDTH, 2))
        .unwrap();
    assert_eq!(exif.unlinked(), None);
    let removed = exif.remove_image(Owner::Thumbnail).unwrap();
    assert!(removed.ifds.is_empty());
    assert!(removed.thumbnail.is_some());
    assert_eq!(exif.thumbnail(), None);
    assert!(exif.ifd(IfdKind::Chain(2)).is_none());
    assert!(exif.ifd(IfdKind::Thumbnail).is_some());
    assert_eq!(exif.unlinked(), None);
}

#[test]
fn removing_a_page_already_gone_closes_its_gap() {
    use crate::ifd::Owner;
    // Page 3 removed alone leaves page 4 unlinked; removing page 3 as an
    // image then takes its set and moves page 4 down into its place.
    let mut exif = pages();
    exif.remove_ifd(IfdKind::Chain(3));
    assert_eq!(exif.unlinked(), Some(IfdKind::Chain(4)));
    let removed = exif.remove_image(Owner::Chain(3)).unwrap();
    assert!(
        removed
            .ifds
            .iter()
            .all(|ifd| ifd.kind() != IfdKind::Chain(3))
    );
    assert!(
        removed
            .ifds
            .iter()
            .any(|ifd| ifd.kind() == IfdKind::Exif(Owner::Chain(3)))
    );
    assert_eq!(exif.unlinked(), None);
    let width = exif
        .ifd(IfdKind::Chain(3))
        .and_then(|ifd| ifd.entry(Tag::IMAGE_WIDTH))
        .cloned();
    assert_eq!(width, Some(short(Tag::IMAGE_WIDTH, 4)));
    assert!(exif.ifd(IfdKind::Chain(4)).is_none());
}

#[test]
fn ifd0_is_not_removed_as_an_image() {
    use crate::ifd::Owner;
    let mut exif = pages();
    let before = exif.clone();
    assert!(matches!(
        exif.remove_image(Owner::Primary),
        Err(crate::Error::Unsupported { .. })
    ));
    assert_eq!(exif, before);
}

#[test]
fn removing_a_page_moves_its_followers_maker_notes() {
    use crate::exif::MakerNoteOrigin;
    use crate::ifd::Owner;
    let origin = |ifd, start| MakerNoteOrigin {
        ifd,
        range: start..start + 9,
        offset_schema: None,
    };
    let mut exif = pages();
    for (n, at) in [(2, 100), (3, 200), (4, 300)] {
        let kind = IfdKind::Exif(Owner::Chain(n));
        exif.ifd_mut(kind)
            .insert(Entry::new(Tag::MAKER_NOTE, Value::Undefined(vec![7; 9])))
            .unwrap();
        exif.maker_notes.insert(Owner::Chain(n), origin(kind, at));
    }
    exif.remove_image(Owner::Chain(3)).unwrap();
    let tracked: Vec<_> = exif
        .maker_notes
        .iter()
        .map(|(&owner, o)| (owner, o.ifd, o.range.start))
        .collect();
    assert_eq!(
        tracked,
        [
            (Owner::Chain(2), IfdKind::Exif(Owner::Chain(2)), 100),
            (Owner::Chain(3), IfdKind::Exif(Owner::Chain(3)), 300),
        ]
    );
}
