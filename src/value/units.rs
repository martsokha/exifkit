//! Values shown with their units: what [`Entry`](crate::ifd::Entry)'s
//! `Display` writes for a tag the table gives a [`Unit`].

use alloc::format;
use core::fmt;

use super::apex;
use crate::tag::{Tag, Unit};
use crate::value::{FromValue, Rational, Value};

impl Unit {
    /// Writes `tag`'s `value` in this unit, or `None` if the value is not
    /// one the unit can show (another count or type, a zero denominator):
    /// the caller writes it plainly instead.
    pub(crate) fn write(
        self,
        tag: Tag,
        value: &Value,
        f: &mut fmt::Formatter<'_>,
    ) -> Option<fmt::Result> {
        // How each unit shows a number; `LensSpecification` is four of them.
        let show: fn(f64, &mut fmt::Formatter<'_>) -> fmt::Result = match self {
            Self::Lens => return lens(value, f),
            Self::Seconds => seconds,
            Self::FNumber => |x, f| write!(f, "f/{}", Decimal(x, 1)),
            Self::ApexShutterSpeed => |x, f| seconds(apex::exposure_time(x), f),
            Self::ApexAperture => |x, f| write!(f, "f/{}", Decimal(apex::f_number(x), 1)),
            Self::Millimeters => |x, f| write!(f, "{} mm", Decimal(x, 1)),
            Self::Meters => |x, f| write!(f, "{} m", Decimal(x, 2)),
            Self::Ev => |x, f| {
                if x > 0.0 {
                    write!(f, "+{} EV", Decimal(x, 2))
                } else {
                    write!(f, "{} EV", Decimal(x, 2))
                }
            },
            Self::Degrees => |x, f| write!(f, "{}°", Decimal(x, 2)),
            Self::Celsius => |x, f| write!(f, "{} °C", Decimal(x, 1)),
            Self::Percent => |x, f| write!(f, "{} %", Decimal(x, 1)),
            Self::Hectopascals => |x, f| write!(f, "{} hPa", Decimal(x, 1)),
            Self::Milligals => |x, f| write!(f, "{} mGal", Decimal(x, 1)),
        };
        if let Some(sentinel) = sentinel(tag, value) {
            return Some(f.write_str(sentinel));
        }
        let x = number(value)?;
        Some(show(x, f))
    }
}

/// The conditions of the shot whose denominator 0xFFFFFFFF means unknown
/// (section 4.6.6.8); for the signed ones, that is a denominator of -1.
const UNKNOWN_BY_DENOMINATOR: [Tag; 6] = [
    Tag::TEMPERATURE,
    Tag::HUMIDITY,
    Tag::PRESSURE,
    Tag::WATER_DEPTH,
    Tag::ACCELERATION,
    Tag::CAMERA_ELEVATION_ANGLE,
];

/// What a value the spec gives a special meaning stands for, rather than a
/// number: `SubjectDistance` 0xFFFFFFFF is infinity and 0 unknown (section
/// 4.6.6.7.19), a `BrightnessValue` numerator of 0xFFFFFFFF and a
/// `FocalLengthIn35mmFilm` of 0 are unknown, and the conditions of the shot
/// have an unknown denominator.
fn sentinel(tag: Tag, value: &Value) -> Option<&'static str> {
    match value {
        Value::SRational(v) if tag == Tag::BRIGHTNESS_VALUE => {
            matches!(v.as_slice(), [r] if r.num == -1).then_some("unknown")
        }
        Value::Rational(v) if tag == Tag::BRIGHTNESS_VALUE => {
            matches!(v.as_slice(), [r] if r.num == u32::MAX).then_some("unknown")
        }
        _ if tag == Tag::FOCAL_LENGTH_IN_35MM_FILM => {
            (u32::from_value(value) == Ok(0)).then_some("unknown")
        }
        Value::Rational(v) if tag == Tag::SUBJECT_DISTANCE => match v.as_slice() {
            [Rational { num: u32::MAX, .. }] => Some("infinity"),
            [Rational { num: 0, .. }] => Some("unknown"),
            _ => None,
        },
        Value::Rational(v) if UNKNOWN_BY_DENOMINATOR.contains(&tag) => {
            matches!(v.as_slice(), [r] if r.den == u32::MAX).then_some("unknown")
        }
        Value::SRational(v) if UNKNOWN_BY_DENOMINATOR.contains(&tag) => {
            matches!(v.as_slice(), [r] if r.den == -1).then_some("unknown")
        }
        _ => None,
    }
}

/// A single rational, signed rational or unsigned integer, as `f64`.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Rational(_) | Value::SRational(_) => value.real().ok(),
        _ => u32::from_value(value).ok().map(f64::from),
    }
    .filter(|x| x.is_finite())
}

/// `1/250 s` below a quarter second (as ExifTool shows it), else `0.3 s`.
fn seconds(x: f64, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    if x > 0.0 && x < 0.250_01 {
        write!(f, "1/{} s", Decimal(1.0 / x, 0))
    } else {
        write!(f, "{} s", Decimal(x, 2))
    }
}

/// `LensSpecification`: `24-70 mm f/2.8-4`, `50 mm f/1.8`; a 0/0 field is
/// unknown, shown as `?` (or left out, for both f-numbers).
fn lens(value: &Value, f: &mut fmt::Formatter<'_>) -> Option<fmt::Result> {
    let Value::Rational(v) = value else {
        return None;
    };
    let [short, long, wide, tele] = v.as_slice() else {
        return None;
    };
    let range = |f: &mut fmt::Formatter<'_>, a: &Rational, b: &Rational| {
        let part = |f: &mut fmt::Formatter<'_>, r: &Rational| match r.to_f64() {
            Some(x) => write!(f, "{}", Decimal(x, 1)),
            None => f.write_str("?"),
        };
        part(f, a)?;
        if a != b {
            f.write_str("-")?;
            part(f, b)?;
        }
        Ok(())
    };
    let write = |f: &mut fmt::Formatter<'_>| {
        range(f, short, long)?;
        f.write_str(" mm")?;
        if wide.den != 0 || tele.den != 0 {
            f.write_str(" f/")?;
            range(f, wide, tele)?;
        }
        Ok(())
    };
    Some(write(f))
}

/// A number with at most the given decimals, trailing zeros dropped: `7.1`,
/// `8`.
struct Decimal(f64, usize);

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(x, places) = *self;
        let mut buf = Buffer::default();
        if fmt::write(&mut buf, format_args!("{x:.places$}")).is_ok() {
            return f.write_str(trim(buf.as_str()));
        }
        // Too long for the buffer (a huge number or many places).
        f.write_str(trim(&format!("{x:.places$}")))
    }
}

/// Drops trailing zeros after the decimal point, and the point if nothing
/// is left after it; `-0` becomes `0`.
fn trim(text: &str) -> &str {
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        text
    };
    if text == "-0" { "0" } else { text }
}

/// A fixed buffer for formatting a number without allocating; writing past
/// its end fails.
struct Buffer {
    bytes: [u8; 64],
    len: usize,
}

impl Default for Buffer {
    fn default() -> Self {
        Self {
            bytes: [0; 64],
            len: 0,
        }
    }
}

impl Buffer {
    fn as_str(&self) -> &str {
        // Only whole `str`s are written, so the bytes are UTF-8.
        self.bytes
            .get(..self.len)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .unwrap_or_default()
    }
}

impl fmt::Write for Buffer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len.checked_add(s.len()).ok_or(fmt::Error)?;
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::{String, ToString};
    use alloc::{format, vec};

    use crate::ifd::Entry;
    use crate::tag::Tag;
    use crate::value::{Rational, SRational, Value};

    fn shown(tag: Tag, value: Value) -> String {
        Entry::new(tag, value).to_string()
    }

    #[test]
    fn values_are_shown_in_their_units() {
        let r = |n, d| Value::Rational(vec![Rational::new(n, d)]);
        let s = |n, d| Value::SRational(vec![SRational::new(n, d)]);
        for (tag, value, expected) in [
            (Tag::EXPOSURE_TIME, r(1, 250), "ExposureTime: 1/250 s"),
            (Tag::EXPOSURE_TIME, r(10, 2500), "ExposureTime: 1/250 s"),
            (Tag::EXPOSURE_TIME, r(1, 4), "ExposureTime: 1/4 s"),
            (Tag::EXPOSURE_TIME, r(3, 10), "ExposureTime: 0.3 s"),
            (Tag::EXPOSURE_TIME, r(30, 1), "ExposureTime: 30 s"),
            (Tag::F_NUMBER, r(71, 10), "FNumber: f/7.1"),
            (Tag::F_NUMBER, r(8, 1), "FNumber: f/8"),
            (
                Tag::SHUTTER_SPEED_VALUE,
                s(7_965_784, 1_000_000),
                "ShutterSpeedValue: 1/250 s",
            ),
            (
                Tag::APERTURE_VALUE,
                r(5_655_638, 1_000_000),
                "ApertureValue: f/7.1",
            ),
            (Tag::MAX_APERTURE_VALUE, r(3, 1), "MaxApertureValue: f/2.8"),
            (
                Tag::EXPOSURE_BIAS_VALUE,
                s(2, 3),
                "ExposureBiasValue: +0.67 EV",
            ),
            (
                Tag::EXPOSURE_BIAS_VALUE,
                s(-1, 1),
                "ExposureBiasValue: -1 EV",
            ),
            (Tag::EXPOSURE_BIAS_VALUE, s(0, 1), "ExposureBiasValue: 0 EV"),
            (Tag::FOCAL_LENGTH, r(43, 10), "FocalLength: 4.3 mm"),
            (
                Tag::FOCAL_LENGTH_IN_35MM_FILM,
                Value::Short(vec![50]),
                "FocalLengthIn35mmFilm: 50 mm",
            ),
            (
                Tag::SUBJECT_DISTANCE,
                r(u32::MAX, 1),
                "SubjectDistance: infinity",
            ),
            (
                Tag::SUBJECT_DISTANCE,
                r(125, 100),
                "SubjectDistance: 1.25 m",
            ),
            (Tag::GPS_ALTITUDE, r(1234, 10), "GPSAltitude: 123.4 m"),
            (Tag::SUBJECT_DISTANCE, r(0, 1), "SubjectDistance: unknown"),
            (Tag::HUMIDITY, r(1, u32::MAX), "Humidity: unknown"),
            (Tag::PRESSURE, r(0, u32::MAX), "Pressure: unknown"),
            (Tag::TEMPERATURE, s(1, -1), "Temperature: unknown"),
            (
                Tag::CAMERA_ELEVATION_ANGLE,
                s(5, -1),
                "CameraElevationAngle: unknown",
            ),
            (Tag::BRIGHTNESS_VALUE, s(-1, 1), "BrightnessValue: unknown"),
            (
                Tag::BRIGHTNESS_VALUE,
                s(-1, 100),
                "BrightnessValue: unknown",
            ),
            (Tag::BRIGHTNESS_VALUE, s(-2, 1), "BrightnessValue: -2 EV"),
            (
                Tag::FOCAL_LENGTH_IN_35MM_FILM,
                Value::Short(vec![0]),
                "FocalLengthIn35mmFilm: unknown",
            ),
            // A measurement that happens to be negative is still one.
            (Tag::TEMPERATURE, s(-3, 1), "Temperature: -3 °C"),
            // Only SubjectDistance gives 0xFFFFFFFF a meaning.
            (
                Tag::GPS_ALTITUDE,
                r(u32::MAX, 1),
                "GPSAltitude: 4294967295 m",
            ),
            (
                Tag::GPS_IMG_DIRECTION,
                r(9025, 100),
                "GPSImgDirection: 90.25°",
            ),
            (Tag::TEMPERATURE, s(-55, 10), "Temperature: -5.5 °C"),
            (Tag::HUMIDITY, r(40, 1), "Humidity: 40 %"),
            (Tag::PRESSURE, r(10132, 10), "Pressure: 1013.2 hPa"),
            (Tag::ACCELERATION, r(980, 1), "Acceleration: 980 mGal"),
        ] {
            assert_eq!(shown(tag, value), expected);
        }
    }

    #[test]
    fn a_lens_specification_reads_as_a_lens() {
        let lens = |v: [(u32, u32); 4]| {
            Value::Rational(v.iter().map(|&(n, d)| Rational::new(n, d)).collect())
        };
        for (value, expected) in [
            (
                lens([(24, 1), (70, 1), (28, 10), (28, 10)]),
                "24-70 mm f/2.8",
            ),
            (
                lens([(18, 1), (55, 1), (35, 10), (56, 10)]),
                "18-55 mm f/3.5-5.6",
            ),
            (lens([(50, 1), (50, 1), (18, 10), (18, 10)]), "50 mm f/1.8"),
            (lens([(50, 1), (50, 1), (0, 0), (0, 0)]), "50 mm"),
            (lens([(0, 0), (200, 1), (4, 1), (0, 0)]), "?-200 mm f/4-?"),
        ] {
            assert_eq!(
                shown(Tag::LENS_SPECIFICATION, value),
                format!("LensSpecification: {expected}")
            );
        }
    }

    #[test]
    fn values_a_unit_cannot_show_are_shown_plainly() {
        for (tag, value, expected) in [
            (
                Tag::EXPOSURE_TIME,
                Value::Rational(vec![Rational::new(1, 0)]),
                "ExposureTime: 1/0",
            ),
            (
                Tag::FOCAL_LENGTH,
                Value::Rational(vec![Rational::new(1, 1), Rational::new(2, 1)]),
                "FocalLength: 1/1, 2/1",
            ),
            (
                Tag::LENS_SPECIFICATION,
                Value::Rational(vec![Rational::new(1, 1)]),
                "LensSpecification: 1/1",
            ),
        ] {
            assert_eq!(shown(tag, value), expected);
        }
    }

    #[test]
    fn long_numbers_still_display() {
        // Past the stack buffer: formatted through the allocating path.
        let shown = super::Decimal(1e100, 2).to_string();
        assert_eq!(shown.len(), 101);
        assert!(shown.starts_with("1000000000000000015902891"));
        assert_eq!(super::Decimal(-0.001, 2).to_string(), "0");
        assert_eq!(super::Decimal(2.50, 2).to_string(), "2.5");
    }
}
