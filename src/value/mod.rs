//! Tag values: exactly as stored, typed, and converted to and from Rust.
//!
//! A [`Value`] holds an entry's data with its field type. [`FromValue`] reads
//! it as a Rust type, and [`IntoValue`] builds one for
//! [`Exif::set`](crate::Exif::set), which checks it against the tag table.
//!
//! Some values span several tags or need decoding, and have a type of their
//! own: [`DateTime`] joins a date with its sub-seconds and UTC offset,
//! [`Gps`] reads coordinates and altitude from the GPS IFD, and
//! [`EncodedText`] decodes `UserComment` and the other character-coded tags.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::tiff::{ByteOrder, Type};

pub mod apex;
mod datetime;
mod development;
#[cfg(feature = "serde")]
mod floats;
mod gps;
mod into;
#[cfg(feature = "jiff")]
mod jiff;
mod learning;
mod reorder;
mod text;
mod units;

pub use self::datetime::{DateTime, Offset, SubSec};
pub use self::development::DevelopmentType;
pub use self::gps::{Altitude, AltitudeDatum, Gps};
pub use self::into::IntoValue;
pub use self::learning::LearningPolicy;
pub use self::text::{Copyright, EncodedText, TextEncoding, UnicodeForm};
pub(crate) use self::text::{utf16_fallback_as_utf8, utf16_text_as_utf8};

/// A rational of numerator and denominator type `$int`: the struct, `new`,
/// `to_f64` and `Display` as `num/den`.
macro_rules! rational {
    ($(#[$doc:meta])* $name:ident($int:ty)) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        pub struct $name {
            /// Numerator.
            pub num: $int,
            /// Denominator.
            pub den: $int,
        }

        impl $name {
            /// Creates a rational. It is not normalized.
            #[must_use]
            pub const fn new(num: $int, den: $int) -> Self {
                Self { num, den }
            }

            /// Returns the value as `f64`, or `None` if the denominator is zero.
            #[must_use]
            pub fn to_f64(self) -> Option<f64> {
                (self.den != 0).then(|| f64::from(self.num) / f64::from(self.den))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}/{}", self.num, self.den)
            }
        }
    };
}

rational! {
    /// An unsigned rational: numerator over denominator, stored exactly.
    Rational(u32)
}

rational! {
    /// A signed rational: numerator over denominator, stored exactly.
    SRational(i32)
}

/// The value of an IFD entry, exactly as stored: one variant per field type.
///
/// Text values (`Ascii`, `Utf8`) hold the stored bytes including any NUL
/// terminator, so they round-trip byte for byte. Use [`Value::text`] for the
/// string itself.
///
/// Equality means "the same stored value": floats compare bit for bit, so a
/// NaN equals itself and `0.0` differs from `-0.0`. That keeps `==` an
/// equivalence ([`Eq`]), which round-trip checks rely on.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Value {
    /// BYTE values.
    Byte(Vec<u8>),
    /// ASCII text, as stored.
    Ascii(Vec<u8>),
    /// SHORT values.
    Short(Vec<u16>),
    /// LONG values.
    Long(Vec<u32>),
    /// RATIONAL values.
    Rational(Vec<Rational>),
    /// SBYTE values.
    SByte(Vec<i8>),
    /// UNDEFINED bytes, interpreted by the tag.
    Undefined(Vec<u8>),
    /// SSHORT values.
    SShort(Vec<i16>),
    /// SLONG values.
    SLong(Vec<i32>),
    /// SRATIONAL values.
    SRational(Vec<SRational>),
    /// FLOAT values.
    Float(#[cfg_attr(feature = "serde", serde(with = "floats::many"))] Vec<f32>),
    /// DOUBLE values.
    Double(#[cfg_attr(feature = "serde", serde(with = "floats::many"))] Vec<f64>),
    /// IFD offsets (type 13) on a tag that is not a known pointer.
    Ifd(Vec<u32>),
    /// UTF-8 text (Exif 3.0), as stored.
    Utf8(Vec<u8>),
    /// An entry of a type this crate does not know. Its size, and so its
    /// data, cannot be determined; the raw 4-byte value field is kept.
    Unknown {
        /// Field-type id.
        type_id: u16,
        /// Number of values.
        count: u32,
        /// The entry's 4-byte value-or-offset field.
        field: [u8; 4],
    },
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        fn bits32(v: &[f32]) -> impl Iterator<Item = u32> + '_ {
            v.iter().map(|f| f.to_bits())
        }
        fn bits64(v: &[f64]) -> impl Iterator<Item = u64> + '_ {
            v.iter().map(|f| f.to_bits())
        }
        match (self, other) {
            (Self::Byte(a), Self::Byte(b))
            | (Self::Ascii(a), Self::Ascii(b))
            | (Self::Undefined(a), Self::Undefined(b))
            | (Self::Utf8(a), Self::Utf8(b)) => a == b,
            (Self::Short(a), Self::Short(b)) => a == b,
            (Self::Long(a), Self::Long(b)) | (Self::Ifd(a), Self::Ifd(b)) => a == b,
            (Self::Rational(a), Self::Rational(b)) => a == b,
            (Self::SByte(a), Self::SByte(b)) => a == b,
            (Self::SShort(a), Self::SShort(b)) => a == b,
            (Self::SLong(a), Self::SLong(b)) => a == b,
            (Self::SRational(a), Self::SRational(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => bits32(a).eq(bits32(b)),
            (Self::Double(a), Self::Double(b)) => bits64(a).eq(bits64(b)),
            (
                Self::Unknown {
                    type_id: t1,
                    count: c1,
                    field: f1,
                },
                Self::Unknown {
                    type_id: t2,
                    count: c2,
                    field: f2,
                },
            ) => t1 == t2 && c1 == c2 && f1 == f2,
            _ => false,
        }
    }
}

impl Eq for Value {}

/// The bytes of `text` followed by a NUL terminator, as text values store
/// them.
fn nul_terminated(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len().saturating_add(1));
    bytes.extend_from_slice(text.as_bytes());
    bytes.push(0);
    bytes
}

impl Value {
    /// Creates an ASCII value from text, adding the NUL terminator.
    #[must_use]
    pub fn ascii(text: &str) -> Self {
        Self::Ascii(nul_terminated(text))
    }

    /// Creates a UTF-8 value from text, adding the NUL terminator.
    #[must_use]
    pub fn utf8(text: &str) -> Self {
        Self::Utf8(nul_terminated(text))
    }

    /// Returns the field type, or `None` for [`Value::Unknown`].
    #[must_use]
    pub fn ty(&self) -> Option<Type> {
        Some(match self {
            Self::Byte(_) => Type::Byte,
            Self::Ascii(_) => Type::Ascii,
            Self::Short(_) => Type::Short,
            Self::Long(_) => Type::Long,
            Self::Rational(_) => Type::Rational,
            Self::SByte(_) => Type::SByte,
            Self::Undefined(_) => Type::Undefined,
            Self::SShort(_) => Type::SShort,
            Self::SLong(_) => Type::SLong,
            Self::SRational(_) => Type::SRational,
            Self::Float(_) => Type::Float,
            Self::Double(_) => Type::Double,
            Self::Ifd(_) => Type::Ifd,
            Self::Utf8(_) => Type::Utf8,
            Self::Unknown { .. } => return None,
        })
    }

    /// Returns the number of values, as written in the entry's count field.
    #[must_use]
    pub fn count(&self) -> usize {
        match self {
            Self::Byte(v) | Self::Ascii(v) | Self::Undefined(v) | Self::Utf8(v) => v.len(),
            Self::Short(v) => v.len(),
            Self::Long(v) | Self::Ifd(v) => v.len(),
            Self::Rational(v) => v.len(),
            Self::SByte(v) => v.len(),
            Self::SShort(v) => v.len(),
            Self::SLong(v) => v.len(),
            Self::SRational(v) => v.len(),
            Self::Float(v) => v.len(),
            Self::Double(v) => v.len(),
            Self::Unknown { count, .. } => usize::try_from(*count).unwrap_or(usize::MAX),
        }
    }

    /// For text values, returns the bytes before the first NUL.
    #[must_use]
    pub fn text_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Ascii(bytes) | Self::Utf8(bytes) => {
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                bytes.get(..end)
            }
            _ => None,
        }
    }

    /// For text values, returns the text before the first NUL, if it is
    /// valid UTF-8 (which all ASCII is).
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        self.text_bytes()
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
    }

    /// Decodes `data` as `count` values of type `ty`. `data` must be exactly
    /// `ty.size() * count` bytes; trailing partial values are ignored. Bytes
    /// already owned become a byte value as they are, without a copy.
    pub(crate) fn decode(ty: Type, data: Cow<'_, [u8]>, order: ByteOrder) -> Self {
        fn chunks<const N: usize>(data: &[u8]) -> &[[u8; N]] {
            data.as_chunks::<N>().0
        }
        match ty {
            Type::Byte => Self::Byte(data.into_owned()),
            Type::Ascii => Self::Ascii(data.into_owned()),
            Type::Undefined => Self::Undefined(data.into_owned()),
            Type::Utf8 => Self::Utf8(data.into_owned()),
            Type::SByte => Self::SByte(data.iter().map(|&b| b.cast_signed()).collect()),
            Type::Short => Self::Short(chunks(&data).iter().map(|&c| order.u16(c)).collect()),
            Type::SShort => Self::SShort(
                chunks(&data)
                    .iter()
                    .map(|&c| order.u16(c).cast_signed())
                    .collect(),
            ),
            Type::Long => Self::Long(chunks(&data).iter().map(|&c| order.u32(c)).collect()),
            Type::Ifd => Self::Ifd(chunks(&data).iter().map(|&c| order.u32(c)).collect()),
            Type::SLong => Self::SLong(
                chunks(&data)
                    .iter()
                    .map(|&c| order.u32(c).cast_signed())
                    .collect(),
            ),
            Type::Float => Self::Float(
                chunks(&data)
                    .iter()
                    .map(|&c| f32::from_bits(order.u32(c)))
                    .collect(),
            ),
            Type::Double => Self::Double(
                chunks(&data)
                    .iter()
                    .map(|&c| f64::from_bits(order.u64(c)))
                    .collect(),
            ),
            Type::Rational => Self::Rational(
                chunks::<8>(&data)
                    .iter()
                    .map(|&[a, b, c, d, e, f, g, h]| {
                        Rational::new(order.u32([a, b, c, d]), order.u32([e, f, g, h]))
                    })
                    .collect(),
            ),
            Type::SRational => Self::SRational(
                chunks::<8>(&data)
                    .iter()
                    .map(|&[a, b, c, d, e, f, g, h]| {
                        SRational::new(
                            order.u32([a, b, c, d]).cast_signed(),
                            order.u32([e, f, g, h]).cast_signed(),
                        )
                    })
                    .collect(),
            ),
        }
    }
}

/// How many values [`Value`]'s `Display` prints before eliding the rest.
const DISPLAY_LIMIT: usize = 16;

fn write_list<T: fmt::Display>(f: &mut fmt::Formatter<'_>, items: &[T]) -> fmt::Result {
    for (i, item) in items.iter().take(DISPLAY_LIMIT).enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{item}")?;
    }
    if items.len() > DISPLAY_LIMIT {
        write!(f, ", … ({} values)", items.len())?;
    }
    Ok(())
}

fn write_bytes(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    let printable = !bytes.is_empty() && bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ');
    if printable && bytes.len() <= 64 {
        // Covers version tags like ExifVersion ("0300").
        return f.write_str(&String::from_utf8_lossy(bytes));
    }
    for (i, b) in bytes.iter().take(DISPLAY_LIMIT).enumerate() {
        if i > 0 {
            f.write_str(" ")?;
        }
        write!(f, "{b:02X}")?;
    }
    if bytes.len() > DISPLAY_LIMIT {
        write!(f, " … ({} bytes)", bytes.len())?;
    }
    Ok(())
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ascii(_) | Self::Utf8(_) => {
                let bytes = self.text_bytes().unwrap_or_default();
                f.write_str(&String::from_utf8_lossy(bytes))
            }
            Self::Undefined(bytes) => write_bytes(f, bytes),
            Self::Byte(v) => write_list(f, v),
            Self::Short(v) => write_list(f, v),
            Self::Long(v) | Self::Ifd(v) => write_list(f, v),
            Self::Rational(v) => write_list(f, v),
            Self::SByte(v) => write_list(f, v),
            Self::SShort(v) => write_list(f, v),
            Self::SLong(v) => write_list(f, v),
            Self::SRational(v) => write_list(f, v),
            Self::Float(v) => write_list(f, v),
            Self::Double(v) => write_list(f, v),
            Self::Unknown { type_id, count, .. } => {
                write!(f, "(unknown type {type_id}, {count} values)")
            }
        }
    }
}

/// Why a [`Value`] could not be converted to the requested Rust type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ValueError {
    /// The value's type cannot be converted to the requested type.
    WrongType {
        /// The stored type, or `None` if it is unknown.
        found: Option<Type>,
    },
    /// The requested type needs exactly one value.
    WrongCount {
        /// The number of stored values.
        found: usize,
    },
    /// The value does not fit in the requested type, or is not one the
    /// tag defines.
    OutOfRange,
    /// The tag does not allow this number of values.
    CountNotAllowed {
        /// The number of values given.
        found: usize,
    },
    /// The text is not valid UTF-8.
    InvalidText,
    /// The date and time has no UTC offset, so it names no instant.
    NoOffset,
    /// The value does not follow the format the tag defines (for example a
    /// malformed date, or a rational with a zero denominator).
    Invalid,
}

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongType { found: Some(ty) } => write!(f, "unexpected type {ty}"),
            Self::WrongType { found: None } => f.write_str("unknown type"),
            Self::WrongCount { found } => write!(f, "expected 1 value, found {found}"),
            Self::CountNotAllowed { found } => write!(f, "the tag does not allow {found} values"),
            Self::OutOfRange => f.write_str("value out of range"),
            Self::InvalidText => f.write_str("text is not valid UTF-8"),
            Self::NoOffset => f.write_str("the date and time has no UTC offset"),
            Self::Invalid => f.write_str("value does not follow the tag's format"),
        }
    }
}

impl core::error::Error for ValueError {}

/// Lossless conversion from a [`Value`] to a Rust type, failing on a mismatch.
///
/// Conversions never lose information: a LONG converts to `u16` only if it
/// fits, and a RATIONAL never converts to a float implicitly.
pub trait FromValue: Sized {
    /// Converts the value.
    ///
    /// # Errors
    ///
    /// Returns a [`ValueError`] if the type, count or range does not fit.
    fn from_value(value: &Value) -> Result<Self, ValueError>;
}

fn single<T: Copy>(values: &[T]) -> Result<T, ValueError> {
    match values {
        [v] => Ok(*v),
        _ => Err(ValueError::WrongCount {
            found: values.len(),
        }),
    }
}

/// The one item of a value's iterator, read without collecting; `found` is
/// the value's count.
fn single_of<T>(found: usize, mut values: impl Iterator<Item = T>) -> Result<T, ValueError> {
    match (found, values.next()) {
        (1, Some(v)) => Ok(v),
        _ => Err(ValueError::WrongCount { found }),
    }
}

impl Value {
    /// A single rational or signed rational as `f64`.
    ///
    /// Fails with [`ValueError::Invalid`] for a zero denominator.
    pub(crate) fn real(&self) -> Result<f64, ValueError> {
        match self {
            Self::Rational(_) => Rational::from_value(self)?.to_f64(),
            Self::SRational(_) => SRational::from_value(self)?.to_f64(),
            _ => return Err(self.wrong_type()),
        }
        .ok_or(ValueError::Invalid)
    }

    /// The text before the first NUL, for a conversion that needs text:
    /// [`ValueError::WrongType`] for a value that is not text, and
    /// [`ValueError::InvalidText`] for text that is not valid UTF-8.
    pub(crate) fn expect_text(&self) -> Result<&str, ValueError> {
        let bytes = self.text_bytes().ok_or_else(|| self.wrong_type())?;
        core::str::from_utf8(bytes).map_err(|_| ValueError::InvalidText)
    }

    /// The error for a value of a type a conversion does not take.
    fn wrong_type(&self) -> ValueError {
        ValueError::WrongType { found: self.ty() }
    }

    /// All unsigned integer values widened to `u32`, read in place; `None`
    /// for a value of another type. The one rule for which types are
    /// unsigned: [`FromValue`] and the writer's planner both use it.
    pub(crate) fn unsigned_iter(&self) -> Option<impl Iterator<Item = u32> + '_> {
        let (bytes, shorts, longs): (&[u8], &[u16], &[u32]) = match self {
            Self::Byte(v) | Self::Undefined(v) => (v, &[], &[]),
            Self::Short(v) => (&[], v, &[]),
            Self::Long(v) | Self::Ifd(v) => (&[], &[], v),
            _ => return None,
        };
        Some(
            bytes
                .iter()
                .map(|&v| u32::from(v))
                .chain(shorts.iter().map(|&v| u32::from(v)))
                .chain(longs.iter().copied()),
        )
    }

    /// All unsigned integer values widened to `u32`, read in place; nothing
    /// for a value of another type.
    pub(crate) fn u32s(&self) -> impl Iterator<Item = u32> + '_ {
        self.unsigned_iter().into_iter().flatten()
    }

    /// All unsigned integer values widened to `u32`.
    fn unsigned(&self) -> Result<Vec<u32>, ValueError> {
        self.unsigned_iter()
            .map(Iterator::collect)
            .ok_or_else(|| self.wrong_type())
    }

    /// All signed integer values widened to `i32`, read in place; `None` for
    /// a value of another type.
    fn signed_iter(&self) -> Option<impl Iterator<Item = i32> + '_> {
        let (bytes, shorts, longs): (&[i8], &[i16], &[i32]) = match self {
            Self::SByte(v) => (v, &[], &[]),
            Self::SShort(v) => (&[], v, &[]),
            Self::SLong(v) => (&[], &[], v),
            _ => return None,
        };
        Some(
            bytes
                .iter()
                .map(|&v| i32::from(v))
                .chain(shorts.iter().map(|&v| i32::from(v)))
                .chain(longs.iter().copied()),
        )
    }
}

impl FromValue for u32 {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        let values = value.unsigned_iter().ok_or_else(|| value.wrong_type())?;
        single_of(value.count(), values)
    }
}

impl FromValue for u16 {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        Self::try_from(u32::from_value(value)?).map_err(|_| ValueError::OutOfRange)
    }
}

impl FromValue for u8 {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        Self::try_from(u32::from_value(value)?).map_err(|_| ValueError::OutOfRange)
    }
}

impl FromValue for i32 {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        let values = value.signed_iter().ok_or_else(|| value.wrong_type())?;
        single_of(value.count(), values)
    }
}

impl FromValue for Vec<u32> {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        value.unsigned()
    }
}

impl FromValue for Vec<u16> {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        value
            .unsigned()?
            .into_iter()
            .map(|v| u16::try_from(v).map_err(|_| ValueError::OutOfRange))
            .collect()
    }
}

impl FromValue for Rational {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        match value {
            Value::Rational(v) => single(v),
            _ => Err(value.wrong_type()),
        }
    }
}

impl FromValue for Vec<Rational> {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        match value {
            Value::Rational(v) => Ok(v.clone()),
            _ => Err(value.wrong_type()),
        }
    }
}

impl FromValue for SRational {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        match value {
            Value::SRational(v) => single(v),
            _ => Err(value.wrong_type()),
        }
    }
}

impl FromValue for String {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        value.expect_text().map(Into::into)
    }
}

impl FromValue for Value {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        Ok(value.clone())
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use alloc::vec;

    use super::*;

    #[test]
    fn decodes_both_byte_orders() {
        let le = Value::decode(
            Type::Short,
            Cow::Borrowed(&[1, 0, 0, 1]),
            ByteOrder::LittleEndian,
        );
        let be = Value::decode(
            Type::Short,
            Cow::Borrowed(&[0, 1, 1, 0]),
            ByteOrder::BigEndian,
        );
        assert_eq!(le, Value::Short(vec![1, 256]));
        assert_eq!(le, be);
        let r = Value::decode(
            Type::SRational,
            Cow::Borrowed(&[0xFF, 0xFF, 0xFF, 0xFF, 3, 0, 0, 0]),
            ByteOrder::LittleEndian,
        );
        assert_eq!(r, Value::SRational(vec![SRational::new(-1, 3)]));
    }

    #[test]
    fn conversions_are_lossless() {
        assert_eq!(u32::from_value(&Value::Short(vec![7])), Ok(7));
        assert_eq!(
            u16::from_value(&Value::Long(vec![70_000])),
            Err(ValueError::OutOfRange)
        );
        assert_eq!(
            u16::from_value(&Value::Short(vec![1, 2])),
            Err(ValueError::WrongCount { found: 2 })
        );
        assert_eq!(
            u32::from_value(&Value::Rational(vec![Rational::new(1, 2)])),
            Err(ValueError::WrongType {
                found: Some(Type::Rational)
            })
        );
    }

    #[test]
    fn scalars_read_one_value_of_any_width() {
        assert_eq!(u8::from_value(&Value::Long(vec![200])), Ok(200));
        assert_eq!(u16::from_value(&Value::Byte(vec![7])), Ok(7));
        assert_eq!(
            u8::from_value(&Value::Short(vec![256])),
            Err(ValueError::OutOfRange)
        );
        assert_eq!(
            u32::from_value(&Value::Long(vec![])),
            Err(ValueError::WrongCount { found: 0 })
        );
        assert_eq!(i32::from_value(&Value::SByte(vec![-3])), Ok(-3));
        assert_eq!(i32::from_value(&Value::SShort(vec![-300])), Ok(-300));
        assert_eq!(i32::from_value(&Value::SLong(vec![i32::MIN])), Ok(i32::MIN));
        assert_eq!(
            i32::from_value(&Value::SLong(vec![1, 2, 3])),
            Err(ValueError::WrongCount { found: 3 })
        );
        assert_eq!(
            i32::from_value(&Value::Long(vec![1])),
            Err(ValueError::WrongType {
                found: Some(Type::Long)
            })
        );
    }

    #[test]
    fn text_stops_at_nul() {
        let v = Value::Ascii(b"Canon\0\0\0".to_vec());
        assert_eq!(v.text(), Some("Canon"));
        assert_eq!(v.to_string(), "Canon");
        assert_eq!(Value::ascii("x"), Value::Ascii(b"x\0".to_vec()));
        assert_eq!(Value::Ascii(b"\xFF\0".to_vec()).text(), None);
    }

    #[test]
    fn equality_is_bitwise_for_floats() {
        // Found by fuzzing: a NaN made a model unequal to itself.
        let nan = Value::Float(vec![f32::NAN]);
        assert_eq!(nan, nan.clone());
        assert_eq!(Value::Double(vec![f64::NAN]), Value::Double(vec![f64::NAN]));
        assert_ne!(Value::Float(vec![0.0]), Value::Float(vec![-0.0]));
        assert_ne!(Value::Long(vec![1]), Value::Ifd(vec![1]));
    }

    #[test]
    fn display() {
        assert_eq!(Value::Undefined(b"0300".to_vec()).to_string(), "0300");
        assert_eq!(Value::Undefined(vec![1, 2, 3]).to_string(), "01 02 03");
        assert_eq!(
            Value::Rational(vec![Rational::new(1, 250)]).to_string(),
            "1/250"
        );
        assert_eq!(Value::Short(vec![1, 2]).to_string(), "1, 2");
    }
}
