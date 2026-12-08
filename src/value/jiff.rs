//! Conversions between [`DateTime`] and [`Offset`] and `jiff`'s types, with
//! the `jiff` feature.
//!
//! | exifkit | jiff | |
//! |---|---|---|
//! | [`Offset`] | [`tz::Offset`] | whole minutes within ±23:59 |
//! | [`DateTime`] | [`civil::DateTime`] | the wall-clock time; the offset is not used |
//! | [`DateTime`] | [`Timestamp`], [`ZonedDateTime`] | needs the offset |
//!
//! A conversion that would lose something fails instead, with four
//! exceptions. A [`civil::DateTime`] has no offset, so converting to one
//! leaves the offset out, and EXIF records an offset, not a time zone, so
//! converting from a [`ZonedDateTime`] keeps its offset but not the zone's
//! name. The other two are jiff's own conventions: a leap second (second
//! 60) becomes 59, and a [`Timestamp`] becomes a date and time in UTC.

use ::jiff::tz::{self, TimeZone};
use ::jiff::{Timestamp, ZonedDateTime, civil};

use super::{DateTime, Offset, SubSec, ValueError};

impl From<Offset> for tz::Offset {
    fn from(offset: Offset) -> Self {
        // ±23:59 is well inside jiff's range (±25:59:59): the fallback is
        // never taken.
        Self::from_seconds(i32::from(offset.minutes()) * 60).unwrap_or(Self::UTC)
    }
}

impl TryFrom<tz::Offset> for Offset {
    type Error = ValueError;

    /// Fails with [`ValueError::OutOfRange`] for an offset with seconds, or
    /// past ±23:59: the `OffsetTime*` tags record hours and minutes.
    fn try_from(offset: tz::Offset) -> Result<Self, ValueError> {
        let seconds = offset.seconds();
        if seconds % 60 != 0 {
            return Err(ValueError::OutOfRange);
        }
        let minutes = i16::try_from(seconds / 60).map_err(|_| ValueError::OutOfRange)?;
        Self::from_minutes(minutes).ok_or(ValueError::OutOfRange)
    }
}

impl TryFrom<DateTime> for civil::DateTime {
    type Error = ValueError;

    /// The wall-clock time, sub-seconds included; the offset is not used.
    /// A leap second (60) becomes second 59. Fails with
    /// [`ValueError::OutOfRange`] for a year past 9999, which jiff does not
    /// hold, and with [`ValueError::Invalid`] for a date or time that does
    /// not exist (February 30, hour 24, second 61).
    fn try_from(dt: DateTime) -> Result<Self, ValueError> {
        let field = |v: u8| i8::try_from(v).map_err(|_| ValueError::Invalid);
        let year = i16::try_from(dt.year)
            .ok()
            .filter(|&year| year <= 9999)
            .ok_or(ValueError::OutOfRange)?;
        let second = if dt.second == 60 { 59 } else { dt.second };
        let nanos = dt.subsec.map_or(0, SubSec::nanos);
        Self::new(
            year,
            field(dt.month)?,
            field(dt.day)?,
            field(dt.hour)?,
            field(dt.minute)?,
            field(second)?,
            i32::try_from(nanos).map_err(|_| ValueError::Invalid)?,
        )
        .map_err(|_| ValueError::Invalid)
    }
}

impl TryFrom<civil::DateTime> for DateTime {
    type Error = ValueError;

    /// A date and time with no offset, sub-seconds in the fewest digits.
    /// Fails with [`ValueError::OutOfRange`] for a year before 0: Exif
    /// writes four digits.
    fn try_from(dt: civil::DateTime) -> Result<Self, ValueError> {
        let year = u16::try_from(dt.year()).map_err(|_| ValueError::OutOfRange)?;
        let nanos = u32::try_from(dt.subsec_nanosecond()).unwrap_or(0);
        Ok(Self {
            year,
            month: dt.month().unsigned_abs(),
            day: dt.day().unsigned_abs(),
            hour: dt.hour().unsigned_abs(),
            minute: dt.minute().unsigned_abs(),
            second: dt.second().unsigned_abs(),
            subsec: if nanos == 0 {
                None
            } else {
                SubSec::from_nanos(nanos)
            },
            offset: None,
        })
    }
}

impl TryFrom<DateTime> for Timestamp {
    type Error = ValueError;

    /// The instant the date and time names at its offset. Fails with
    /// [`ValueError::NoOffset`] without one, and as for
    /// [`civil::DateTime`].
    fn try_from(dt: DateTime) -> Result<Self, ValueError> {
        let offset = tz::Offset::from(dt.offset.ok_or(ValueError::NoOffset)?);
        offset
            .to_timestamp(civil::DateTime::try_from(dt)?)
            .map_err(|_| ValueError::OutOfRange)
    }
}

impl TryFrom<Timestamp> for DateTime {
    type Error = ValueError;

    /// The instant in UTC, with the offset `+00:00`.
    fn try_from(timestamp: Timestamp) -> Result<Self, ValueError> {
        let mut dt = Self::try_from(tz::Offset::UTC.to_datetime(timestamp))?;
        dt.offset = Some(Offset::UTC);
        Ok(dt)
    }
}

impl TryFrom<DateTime> for ZonedDateTime {
    type Error = ValueError;

    /// The date and time in a time zone fixed at its offset. Fails with
    /// [`ValueError::NoOffset`] without one, and as for
    /// [`civil::DateTime`].
    fn try_from(dt: DateTime) -> Result<Self, ValueError> {
        let offset = tz::Offset::from(dt.offset.ok_or(ValueError::NoOffset)?);
        civil::DateTime::try_from(dt)?
            .to_zoned_datetime(TimeZone::fixed(offset))
            .map_err(|_| ValueError::OutOfRange)
    }
}

impl TryFrom<&ZonedDateTime> for DateTime {
    type Error = ValueError;

    /// The wall-clock time and its offset; the time zone's name is not
    /// recorded. Fails as for [`civil::DateTime`] and [`tz::Offset`].
    fn try_from(zoned: &ZonedDateTime) -> Result<Self, ValueError> {
        let mut dt = Self::try_from(zoned.datetime())?;
        dt.offset = Some(Offset::try_from(zoned.offset())?);
        Ok(dt)
    }
}

impl TryFrom<ZonedDateTime> for DateTime {
    type Error = ValueError;

    /// As for `&ZonedDateTime`.
    fn try_from(zoned: ZonedDateTime) -> Result<Self, ValueError> {
        Self::try_from(&zoned)
    }
}

#[cfg(test)]
mod tests {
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
}
