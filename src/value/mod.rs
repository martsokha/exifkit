//! Tag values: exactly as stored, typed, and converted to and from Rust.
//!
//! A [`Value`] holds an entry's data with its field type. [`FromValue`] reads
//! it as a Rust type, and [`IntoValue`] builds one for [`Exif::set`], which
//! checks it against the tag table.
//!
//! Some values span several tags or need decoding, and have a type of their
//! own: [`DateTime`] joins a date with its sub-seconds and UTC offset,
//! [`Gps`] reads coordinates, altitude, speed and directions from the GPS
//! IFD with their references, [`EncodedText`] decodes `UserComment` and the
//! other character-coded tags, and [`Flash`], [`ComponentsConfiguration`],
//! [`YCbCrSubSampling`] and [`CfaPattern`] split values packed into bits,
//! bytes or SHORTs.
//!
//! [`Exif::set`]: crate::Exif::set

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::tiff::{ByteOrder, Type};

pub mod apex;
mod cfa;
mod components;
mod datetime;
mod decode;
mod development;
mod flash;
#[cfg(feature = "serde")]
mod floats;
mod gps;
mod into;
#[cfg(feature = "jiff")]
mod jiff;
mod learning;
mod reorder;
mod strings;
mod text;
mod units;
mod values;

pub use self::cfa::CfaPattern;
pub use self::components::{ComponentsConfiguration, YCbCrSubSampling};
pub use self::datetime::{DateTime, Offset, SubSec};
pub use self::decode::{Context, Decode, Encode, IntoKeyValue};
pub use self::development::DevelopmentType;
pub use self::flash::{Flash, FlashMode, FlashReturn};
pub use self::gps::{
    Altitude, AltitudeDatum, Direction, Distance, DistanceUnit, Gps, GpsMeasureMode, GpsMut,
    GpsStatus, NorthReference, Speed, SpeedUnit,
};
pub use self::into::IntoValue;
pub use self::learning::LearningPolicy;
pub use self::strings::Strings;
pub use self::text::{Copyright, EncodedText, TextEncoding, UnicodeForm};
pub(crate) use self::text::{RawCopyright, utf16_fallback_as_utf8, utf16_text_as_utf8};
pub use self::values::{Element, IntoIter, Values};

/// A rational of numerator and denominator type `$int`: the struct, `new`,
/// `to_f64` and `Display` as `num/den`.
macro_rules! rational {
    ($(#[$doc:meta])* $name:ident($int:ty)) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        pub struct $name {
            /// The numerator: the value is `num` divided by `den`.
            pub num: $int,
            /// The denominator, as stored: it may be zero.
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

            /// The value as `f64`, for a conversion that needs a number:
            /// [`ValueError::Invalid`] if the denominator is zero.
            pub(crate) fn try_to_f64(self) -> Result<f64, ValueError> {
                self.to_f64().ok_or(ValueError::Invalid)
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
/// string itself, or [`Value::strings`] for every string when a value holds
/// several.
///
/// Equality means "the same stored value": floats compare bit for bit, so a
/// NaN equals itself and `0.0` differs from `-0.0`. That keeps `==` an
/// equivalence ([`Eq`]), which round-trip checks rely on.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Value {
    /// BYTE values: 8-bit unsigned integers.
    Byte(Values<u8>),
    /// ASCII text, as stored: the bytes with any NUL terminator.
    Ascii(Values<u8>),
    /// SHORT values: 16-bit unsigned integers.
    Short(Values<u16>),
    /// LONG values: 32-bit unsigned integers.
    Long(Values<u32>),
    /// RATIONAL values: unsigned 32-bit numerator over denominator.
    Rational(Values<Rational>),
    /// SBYTE values: 8-bit signed integers.
    SByte(Values<i8>),
    /// UNDEFINED bytes, interpreted by the tag.
    Undefined(Values<u8>),
    /// SSHORT values: 16-bit signed integers.
    SShort(Values<i16>),
    /// SLONG values: 32-bit signed integers.
    SLong(Values<i32>),
    /// SRATIONAL values: signed 32-bit numerator over denominator.
    SRational(Values<SRational>),
    /// FLOAT values: 32-bit IEEE 754 floating point.
    Float(#[cfg_attr(feature = "serde", serde(with = "floats::many"))] Values<f32>),
    /// DOUBLE values: 64-bit IEEE 754 floating point.
    Double(#[cfg_attr(feature = "serde", serde(with = "floats::many"))] Values<f64>),
    /// IFD offsets (type 13) on a tag that is not a known pointer.
    Ifd(Values<u32>),
    /// UTF-8 text (Exif 3.0), as stored.
    Utf8(Values<u8>),
    /// An entry of a field type this crate does not know.
    ///
    /// Its size, and so its data, cannot be determined; the raw 4-byte value
    /// field is kept.
    Unknown {
        /// The entry's field-type id, which this crate does not know.
        type_id: u16,
        /// The number of values the entry declares.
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

/// `units` without their trailing zeros: text without its NUL padding.
pub(crate) fn trim_trailing_nuls<T: Copy + Default + PartialEq>(units: &[T]) -> &[T] {
    let end = units
        .iter()
        .rposition(|&unit| unit != T::default())
        .map_or(0, |at| at + 1);
    units.get(..end).unwrap_or_default()
}

/// `bytes` up to their first NUL, or all of them without one: the first of
/// the strings a text value holds.
pub(crate) fn until_nul(bytes: &[u8]) -> &[u8] {
    bytes.split(|&b| b == 0).next().unwrap_or_default()
}

/// The bytes of `text` followed by a NUL terminator, as text values store
/// them.
fn nul_terminated(text: &str) -> Values<u8> {
    let mut bytes = Values::with_capacity(text.len().saturating_add(1));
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

    /// Whether this is a value of a field type this crate does not know
    /// ([`Value::Unknown`]): one the writer cannot write.
    pub(crate) const fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown { .. })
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
    ///
    /// A value can hold several NUL-separated strings; this is the first.
    /// See [`Value::strings`] for all of them.
    #[must_use]
    pub fn text_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Ascii(bytes) | Self::Utf8(bytes) => Some(until_nul(bytes)),
            _ => None,
        }
    }

    /// For text values, returns the text before the first NUL, if valid UTF-8.
    ///
    /// All ASCII is valid UTF-8.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        self.text_bytes()
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
    }

    /// For text values, returns every string the value holds.
    ///
    /// TIFF lets an ASCII value hold several NUL-terminated strings, and
    /// [`Value::text`] returns only the first. This returns them all, as
    /// stored and in order. Empty strings are skipped: the terminator, the
    /// padding after it, and empty strings between NULs. Bytes that are not
    /// UTF-8 are replaced with U+FFFD, so no string is dropped.
    ///
    /// Bytes after the first NUL are often junk left in a fixed-size buffer
    /// rather than a second string; they are returned all the same, since
    /// they are in the file.
    ///
    /// ```
    /// use exifkit::value::Value;
    ///
    /// let artist = Value::Ascii(b"Jane Roe\0Ann Lee\0".into());
    /// assert_eq!(artist.text(), Some("Jane Roe"));
    /// let names: Vec<_> = artist.strings().unwrap().collect();
    /// assert_eq!(names, ["Jane Roe", "Ann Lee"]);
    /// assert_eq!(artist.to_string(), "Jane Roe, Ann Lee");
    ///
    /// assert!(Value::Short([1].into()).strings().is_none());
    /// ```
    #[must_use]
    pub fn strings(&self) -> Option<Strings<'_>> {
        match self {
            Self::Ascii(bytes) | Self::Utf8(bytes) => Some(Strings::new(bytes)),
            _ => None,
        }
    }

    /// Decodes `data` as `count` values of type `ty`. `data` must be exactly
    /// `ty.size() * count` bytes; trailing partial values are ignored. Bytes
    /// already owned become a byte value as they are, without a copy.
    pub(crate) fn decode(ty: Type, data: Cow<'_, [u8]>, order: ByteOrder) -> Self {
        fn chunks<const N: usize>(data: &[u8]) -> &[[u8; N]] {
            data.as_chunks::<N>().0
        }
        match ty {
            Type::Byte => Self::Byte(data.into()),
            Type::Ascii => Self::Ascii(data.into()),
            Type::Undefined => Self::Undefined(data.into()),
            Type::Utf8 => Self::Utf8(data.into()),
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

/// Writes `text` with control characters escaped (`\n`, `\u{1b}`), so
/// junk bytes in a text value cannot drive the terminal it is printed to.
pub(crate) fn write_text(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    let mut rest = text;
    while let Some(at) = rest.find(char::is_control) {
        let (plain, tail) = rest.split_at(at);
        f.write_str(plain)?;
        let mut chars = tail.chars();
        if let Some(c) = chars.next() {
            write!(f, "{}", c.escape_debug())?;
        }
        rest = chars.as_str();
    }
    f.write_str(rest)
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
    /// Formats the value for display: text, bytes as hex, or a list.
    ///
    /// Formats text as every string it holds, separated by `, `, as
    /// [`Value::strings`] returns them, with control characters escaped
    /// (`\n`, `\u{1b}`). UNDEFINED bytes show as hex, or as
    /// text when short and printable; other values as a list separated by
    /// `, `, eliding all but the first 16.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ascii(_) | Self::Utf8(_) => {
                for (i, string) in self.strings().into_iter().flatten().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write_text(f, &string)?;
                }
                Ok(())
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
    /// The requested type needs another number of values.
    ///
    /// One for a scalar, `N` for an array `[T; N]`.
    WrongCount {
        /// The number of values stored, which the requested type does not take.
        found: usize,
    },
    /// The value does not fit in the requested type, or is not one the
    /// tag defines.
    OutOfRange,
    /// The tag does not allow this number of values.
    CountNotAllowed {
        /// The number of values given, which the tag does not allow.
        found: usize,
    },
    /// The text is not valid UTF-8, so it cannot be read as a string.
    InvalidText,
    /// The date and time has no UTC offset, so it names no instant.
    NoOffset,
    /// The value does not follow the format the tag defines.
    ///
    /// For example a malformed date, or a rational with a zero denominator.
    Invalid,
}

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongType { found: Some(ty) } => write!(f, "unexpected type {ty}"),
            Self::WrongType { found: None } => f.write_str("unknown type"),
            Self::WrongCount { found } => write!(f, "wrong number of values: {found}"),
            Self::CountNotAllowed { found } => write!(f, "the tag does not allow {found} values"),
            Self::OutOfRange => f.write_str("value out of range"),
            Self::InvalidText => f.write_str("text is not valid UTF-8"),
            Self::NoOffset => f.write_str("the date and time has no UTC offset"),
            Self::Invalid => f.write_str("value does not follow the tag's format"),
        }
    }
}

impl ValueError {
    /// Wraps this error as [`Error::InvalidValue`] for `tag`.
    ///
    /// Use it to report a value that does not fit with the tag it was read or
    /// written for.
    ///
    /// ```
    /// use exifkit::tag::{self, Tag};
    /// use exifkit::{Error, Exif};
    ///
    /// let exif = Exif::new();
    /// let make = exif
    ///     .get(tag::MAKE)
    ///     .map_err(|e| e.with_tag(Tag::MAKE))?;
    /// # Ok::<(), Error>(())
    /// ```
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    #[must_use]
    pub const fn with_tag(self, tag: crate::tag::Tag) -> crate::Error {
        crate::Error::InvalidValue { tag, error: self }
    }
}

impl core::error::Error for ValueError {}

/// Lossless conversion from a [`Value`] to a Rust type, failing on a mismatch.
///
/// Conversions never lose information: a LONG converts to `u16` only if it
/// fits, and a RATIONAL never converts to a float implicitly.
pub trait FromValue: Sized {
    /// Converts the value to `Self` without loss, or fails on a mismatch.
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
            Self::Rational(_) => Rational::from_value(self)?.try_to_f64(),
            Self::SRational(_) => SRational::from_value(self)?.try_to_f64(),
            _ => Err(self.wrong_type()),
        }
    }

    /// The text before the first NUL, for a conversion that needs text:
    /// [`ValueError::WrongType`] for a value that is not text, and
    /// [`ValueError::InvalidText`] for text that is not valid UTF-8.
    pub(crate) fn expect_text(&self) -> Result<&str, ValueError> {
        let bytes = self.text_bytes().ok_or_else(|| self.wrong_type())?;
        core::str::from_utf8(bytes).map_err(|_| ValueError::InvalidText)
    }

    /// The error for a value of a type a conversion does not take.
    pub(crate) fn wrong_type(&self) -> ValueError {
        ValueError::WrongType { found: self.ty() }
    }

    /// The bytes of an UNDEFINED value, or of a BYTE one, as some writers store
    /// opaque data; [`ValueError::WrongType`] for another type.
    pub(crate) fn opaque_bytes(&self) -> Result<&[u8], ValueError> {
        match self {
            Self::Undefined(bytes) | Self::Byte(bytes) => Ok(bytes),
            _ => Err(self.wrong_type()),
        }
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

impl FromValue for Vec<u8> {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        if let Ok(bytes) = value.opaque_bytes() {
            return Ok(bytes.to_vec());
        }
        value
            .unsigned_iter()
            .ok_or_else(|| value.wrong_type())?
            .map(|v| u8::try_from(v).map_err(|_| ValueError::OutOfRange))
            .collect()
    }
}

/// Exactly `N` values, as the `Vec` of them converts; another count is refused
/// before anything is converted.
impl<T, const N: usize> FromValue for [T; N]
where
    Vec<T>: FromValue,
{
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        let found = value.count();
        if found != N {
            return Err(ValueError::WrongCount { found });
        }
        Vec::<T>::from_value(value)?
            .try_into()
            .map_err(|_| ValueError::WrongCount { found })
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
            Value::Rational(v) => Ok(v.to_vec()),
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
mod tests;
