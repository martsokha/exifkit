use alloc::string::ToString;

use ::jiff::tz::{self, TimeZone};
use ::jiff::{Timestamp, ZonedDateTime, civil};

use super::super::{DateTime, Offset, SubSec, ValueError};

fn taken(offset: Option<Offset>) -> DateTime {
    DateTime {
        year: 2024,
        month: 5,
        day: 1,
        hour: 12,
        minute: 30,
        second: 15,
        subsec: SubSec::parse("05").unwrap(),
        offset,
    }
}

#[test]
fn offsets_convert_in_whole_minutes() {
    let offset = Offset::from_minutes(9 * 60 + 30).unwrap();
    let jiff = tz::Offset::from(offset);
    assert_eq!(jiff.seconds(), (9 * 60 + 30) * 60);
    assert_eq!(Offset::try_from(jiff), Ok(offset));
    assert_eq!(
        Offset::try_from(tz::Offset::from_seconds(61).unwrap()),
        Err(ValueError::OutOfRange)
    );
    assert_eq!(
        Offset::try_from(tz::Offset::from_seconds(25 * 3600).unwrap()),
        Err(ValueError::OutOfRange)
    );
}

#[test]
fn a_civil_date_time_keeps_the_wall_clock() {
    let dt = taken(Offset::parse("+09:00").unwrap());
    let civil = civil::DateTime::try_from(dt).unwrap();
    assert_eq!(
        civil,
        civil::DateTime::new(2024, 5, 1, 12, 30, 15, 50_000_000).unwrap()
    );
    // Back: no offset, and the sub-seconds in the fewest digits.
    let back = DateTime::try_from(civil).unwrap();
    assert_eq!(back, taken(None));
    assert_eq!(back.subsec.unwrap().to_string(), "05");
}

#[test]
fn an_instant_needs_the_offset() {
    assert_eq!(Timestamp::try_from(taken(None)), Err(ValueError::NoOffset));
    assert_eq!(
        ZonedDateTime::try_from(taken(None)),
        Err(ValueError::NoOffset)
    );

    let dt = taken(Offset::parse("+09:00").unwrap());
    let instant = Timestamp::try_from(dt).unwrap();
    assert_eq!(instant.to_string(), "2024-05-01T03:30:15.05Z");
    // Back in UTC.
    let utc = DateTime::try_from(instant).unwrap();
    assert_eq!((utc.hour, utc.offset), (3, Some(Offset::UTC)));

    let zoned = ZonedDateTime::try_from(dt).unwrap();
    assert_eq!(zoned.offset(), tz::Offset::from_seconds(9 * 3600).unwrap());
    assert_eq!(DateTime::try_from(&zoned), Ok(dt));
}

#[test]
fn a_zone_with_seconds_in_its_offset_fails() {
    let tz = TimeZone::fixed(tz::Offset::from_seconds(3600 + 1).unwrap());
    let zoned = civil::DateTime::new(2024, 5, 1, 12, 0, 0, 0)
        .unwrap()
        .to_zoned_datetime(tz)
        .unwrap();
    assert_eq!(DateTime::try_from(zoned), Err(ValueError::OutOfRange));
}

#[test]
fn what_cannot_convert_fails() {
    let mut feb30 = taken(None);
    feb30.month = 2;
    feb30.day = 30;
    assert_eq!(civil::DateTime::try_from(feb30), Err(ValueError::Invalid));

    let mut leap = taken(None);
    leap.second = 60;
    assert_eq!(civil::DateTime::try_from(leap).unwrap().second(), 59);
    // Only a leap second: second 61 does not exist.
    leap.second = 61;
    assert_eq!(civil::DateTime::try_from(leap), Err(ValueError::Invalid));

    let mut far = taken(None);
    far.year = 10_000;
    assert_eq!(civil::DateTime::try_from(far), Err(ValueError::OutOfRange));
    far.year = 40_000;
    assert_eq!(civil::DateTime::try_from(far), Err(ValueError::OutOfRange));

    let bc = civil::DateTime::new(-1, 1, 1, 0, 0, 0, 0).unwrap();
    assert_eq!(DateTime::try_from(bc), Err(ValueError::OutOfRange));
}

#[test]
fn subsec_from_nanos_uses_the_fewest_digits() {
    let text = |n| SubSec::from_nanos(n).map(|s| s.to_string());
    assert_eq!(text(500_000_000).as_deref(), Some("5"));
    assert_eq!(text(50_000_000).as_deref(), Some("05"));
    assert_eq!(text(123_456_789).as_deref(), Some("123456789"));
    assert_eq!(text(0).as_deref(), Some("0"));
    assert_eq!(text(1_000_000_000), None);
}
