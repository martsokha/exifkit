use alloc::string::ToString;

use super::*;

#[test]
fn parses_spec_format() {
    let dt = DateTime::parse("2026:01:30 12:34:56\0").unwrap().unwrap();
    assert_eq!((dt.year, dt.month, dt.day), (2026, 1, 30));
    assert_eq!((dt.hour, dt.minute, dt.second), (12, 34, 56));
    assert_eq!(dt.to_string(), "2026-01-30 12:34:56");
}

#[test]
fn unknown_values_are_none() {
    assert_eq!(DateTime::parse("                   "), Ok(None));
    assert_eq!(DateTime::parse("    :  :     :  :  "), Ok(None));
    assert_eq!(DateTime::parse("0000:00:00 00:00:00"), Ok(None));
    assert_eq!(Offset::parse("      "), Ok(None));
    assert_eq!(SubSec::parse(""), Ok(None));
}

#[test]
fn quirks() {
    let iso = DateTime::parse("2026-01-30T12:34:56").unwrap().unwrap();
    let no_seconds = DateTime::parse("2026/01/30 12:34").unwrap().unwrap();
    assert_eq!((iso.day, iso.second), (30, 56));
    assert_eq!(no_seconds.second, 0);
    assert_eq!(
        DateTime::parse("2026:01-30 12:34:56"),
        Err(ValueError::Invalid)
    );
}

#[test]
fn rejects_garbage() {
    for bad in [
        "2026:13:01 00:00:00",
        "2026:01:30 24:00:00",
        "yesterday",
        "2026:01:30",
    ] {
        assert_eq!(DateTime::parse(bad), Err(ValueError::Invalid), "{bad}");
    }
    assert_eq!(Offset::parse("+24:00"), Err(ValueError::Invalid));
    assert_eq!(SubSec::parse("12a"), Err(ValueError::Invalid));
}

#[test]
fn merges_subsec_and_offset() {
    use crate::test_util::internal::exif_with;
    let exif = exif_with(&[
        (Tag::DATE_TIME_ORIGINAL, Value::ascii("2026:01:30 12:34:56")),
        (Tag::SUB_SEC_TIME_ORIGINAL, Value::ascii("12")),
        (Tag::OFFSET_TIME_ORIGINAL, Value::ascii("+09:00")),
    ]);
    let dt = exif.date_time_original().unwrap().unwrap();
    assert_eq!(dt.to_string(), "2026-01-30 12:34:56.12+09:00");
    assert_eq!(dt.subsec.map(SubSec::nanos), Some(120_000_000));
    assert_eq!(exif.date_time(), Ok(None));
    assert_eq!(
        exif.get_tag::<DateTime>(Tag::DATE_TIME_ORIGINAL)
            .unwrap()
            .unwrap()
            .offset,
        None
    );
}

#[test]
fn values_that_are_not_text_are_the_wrong_type() {
    use alloc::vec;

    use crate::test_util::internal::exif_with;
    use crate::tiff::Type;
    let long = Value::Long(vec![1]);
    let wrong = ValueError::WrongType {
        found: Some(Type::Long),
    };
    assert_eq!(DateTime::from_value(&long), Err(wrong));
    let exif = exif_with(&[(Tag::DATE_TIME_ORIGINAL, long)]);
    assert_eq!(exif.date_time_original(), Err(wrong));
    // Text that is not UTF-8 is still invalid text.
    let bad = Value::Ascii(b"\xFF\0".to_vec());
    assert_eq!(DateTime::from_value(&bad), Err(ValueError::InvalidText));
    let exif = exif_with(&[(Tag::DATE_TIME_ORIGINAL, bad)]);
    assert_eq!(exif.date_time_original(), Err(ValueError::InvalidText));
}

#[test]
fn offsets_and_subsec() {
    assert_eq!(Offset::parse("+09:00").unwrap().unwrap().minutes(), 540);
    assert_eq!(
        Offset::parse("-03:30").unwrap().unwrap().to_string(),
        "-03:30"
    );
    let short = SubSec::parse("5").unwrap().unwrap();
    let padded = SubSec::parse("05").unwrap().unwrap();
    assert_eq!(short.nanos(), 500_000_000);
    assert_eq!(padded.nanos(), 50_000_000);
    assert_eq!(padded.to_string(), "05");
}

#[test]
fn a_date_time_is_built_in_two_checked_steps() {
    let date = DateTime::date(2026, 12, 12).unwrap();
    assert_eq!(date.to_string(), "2026-12-12 00:00:00");
    let at = date.at(23, 59, 60).unwrap();
    assert_eq!(at.to_string(), "2026-12-12 23:59:60");
    // Out of range, at each edge.
    for (y, m, d) in [
        (10_000, 1, 1),
        (2026, 0, 1),
        (2026, 13, 1),
        (2026, 1, 0),
        (2026, 1, 32),
    ] {
        assert_eq!(DateTime::date(y, m, d), None, "{y}-{m}-{d}");
    }
    for (h, m, s) in [(24, 0, 0), (0, 60, 0), (0, 0, 61)] {
        assert_eq!(date.at(h, m, s), None, "{h}:{m}:{s}");
    }
    // The optional parts.
    let full = at
        .with_subsec(SubSec::from_nanos(120_000_000).unwrap())
        .with_offset(Offset::from_minutes(-90).unwrap());
    assert_eq!(full.to_string(), "2026-12-12 23:59:60.12-01:30");
    // And it is what a setter writes and a getter reads back.
    let mut exif = crate::Exif::new();
    exif.set_date_time_original(full).unwrap();
    assert_eq!(exif.date_time_original(), Ok(Some(full)));
}
