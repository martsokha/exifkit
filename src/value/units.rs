//! Values shown with their units: what [`Entry`]'s `Display` writes for a tag
//! the table gives a [`Unit`].
//!
//! [`Entry`]: crate::ifd::Entry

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
mod tests;
