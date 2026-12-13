//! Typed writing: [`IntoValue`], which [`Exif::set`] checks against the
//! tag table, and its impls for integers, floats, rationals and text.
//!
//! [`Exif::set`]: crate::Exif::set

use alloc::string::String;
use alloc::vec::Vec;

use crate::tag::{Layout, StringKind, Tag, TagInfo};
use crate::tiff::Type;
use crate::value::{Element, EncodedText, Rational, SRational, Value, ValueError, Values};

/// Converts a Rust value into the [`Value`] a tag expects, picking its type.
///
/// The tag's table entry picks the field type: an integer becomes the tag's
/// preferred integer type (or a RATIONAL `n/1` for rational-only tags), and
/// text becomes ASCII when it is ASCII and the tag allows it, else UTF-8.
/// [`Exif::set`] then checks the result against the table.
///
/// [`Exif::set`]: crate::Exif::set
pub trait IntoValue {
    /// Converts the value into a `Value` of a type the `tag` allows.
    ///
    /// # Errors
    ///
    /// Returns a [`ValueError`] if the value cannot be represented in any
    /// type the tag allows.
    fn into_value(self, tag: Tag) -> Result<Value, ValueError>;
}

/// The types to try for `tag`: the table's, preferred first, or `unknown`
/// for a tag the table does not list.
fn candidates(tag: Tag, unknown: &'static [Type]) -> &'static [Type] {
    match tag.info().map_or(&[][..], |info| info.types()) {
        [] => unknown,
        allowed => allowed,
    }
}

/// Every value converted to `T`, or `None` if one does not fit.
fn narrow<T: TryFrom<i64> + Element>(values: impl Iterator<Item = i64>) -> Option<Values<T>> {
    values.map(|v| T::try_from(v).ok()).collect()
}

/// The values as the first of `candidates`' unsigned types (RATIONAL
/// included) they all fit in.
fn as_unsigned(candidates: &[Type], values: impl Iterator<Item = i64> + Clone) -> Option<Value> {
    candidates.iter().find_map(|&ty| {
        let values = values.clone();
        Some(match ty {
            Type::Byte => Value::Byte(narrow(values)?),
            // Single-byte UNDEFINED enums (FileSource, SceneType).
            Type::Undefined => Value::Undefined(narrow(values)?),
            Type::Short => Value::Short(narrow(values)?),
            Type::Long => Value::Long(narrow(values)?),
            Type::Rational => Value::Rational(
                narrow::<u32>(values)?
                    .into_iter()
                    .map(|v| Rational::new(v, 1))
                    .collect(),
            ),
            _ => return None,
        })
    })
}

/// The values as the first of `candidates`' signed types (SRATIONAL
/// included) they all fit in.
fn as_signed(candidates: &[Type], values: impl Iterator<Item = i64> + Clone) -> Option<Value> {
    candidates.iter().find_map(|&ty| {
        let values = values.clone();
        Some(match ty {
            Type::SByte => Value::SByte(narrow(values)?),
            Type::SShort => Value::SShort(narrow(values)?),
            Type::SLong => Value::SLong(narrow(values)?),
            Type::SRational => Value::SRational(
                narrow::<i32>(values)?
                    .into_iter()
                    .map(|v| SRational::new(v, 1))
                    .collect(),
            ),
            _ => return None,
        })
    })
}

/// Unsigned integers: the first allowed unsigned type they all fit in, or,
/// for a tag that allows none (`Temperature`, say), the first allowed
/// signed type.
fn unsigned(tag: Tag, values: impl Iterator<Item = i64> + Clone) -> Result<Value, ValueError> {
    // An unknown tag gets the smallest of SHORT and LONG.
    let candidates = candidates(tag, &[Type::Short, Type::Long]);
    if let Some(value) = as_unsigned(candidates, values.clone()) {
        return Ok(value);
    }
    let allows = |types: &[Type]| candidates.iter().any(|t| types.contains(t));
    if allows(&[
        Type::Byte,
        Type::Undefined,
        Type::Short,
        Type::Long,
        Type::Rational,
    ]) {
        return Err(ValueError::OutOfRange);
    }
    if let Some(value) = as_signed(candidates, values) {
        return Ok(value);
    }
    Err(
        if allows(&[Type::SByte, Type::SShort, Type::SLong, Type::SRational]) {
            ValueError::OutOfRange
        } else {
            ValueError::WrongType {
                found: Some(Type::Long),
            }
        },
    )
}

/// Signed integers: the first allowed signed type they all fit in, else,
/// when none is negative, as [`unsigned`].
fn signed(tag: Tag, values: impl Iterator<Item = i64> + Clone) -> Result<Value, ValueError> {
    let candidates = candidates(tag, &[Type::SShort, Type::SLong]);
    if let Some(value) = as_signed(candidates, values.clone()) {
        return Ok(value);
    }
    // Non-negative values may still fit an unsigned tag.
    if values.clone().all(|v| v >= 0) {
        return unsigned(tag, values);
    }
    Err(ValueError::WrongType {
        found: Some(Type::SLong),
    })
}

/// [`IntoValue`] for an integer type, its slices, vectors and arrays, by
/// widening to `i64` and converting with `$convert` ([`unsigned`] or
/// [`signed`]).
macro_rules! integer_impls {
    ($convert:ident: $($t:ty),*) => {$(
        impl IntoValue for $t {
            fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
                $convert(tag, core::iter::once(i64::from(self)))
            }
        }
        impl IntoValue for &[$t] {
            fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
                $convert(tag, self.iter().map(|&v| i64::from(v)))
            }
        }
        impl IntoValue for Vec<$t> {
            fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
                self.as_slice().into_value(tag)
            }
        }
        impl<const N: usize> IntoValue for [$t; N] {
            fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
                self.as_slice().into_value(tag)
            }
        }
    )*};
}

integer_impls!(unsigned: u8, u16, u32);
integer_impls!(signed: i8, i16, i32);

macro_rules! direct_impls {
    ($($t:ty => $variant:ident),*) => {$(
        impl IntoValue for $t {
            fn into_value(self, _: Tag) -> Result<Value, ValueError> {
                Ok(Value::$variant([self].into()))
            }
        }
        impl IntoValue for &[$t] {
            fn into_value(self, _: Tag) -> Result<Value, ValueError> {
                Ok(Value::$variant(self.into()))
            }
        }
        impl IntoValue for Vec<$t> {
            fn into_value(self, _: Tag) -> Result<Value, ValueError> {
                Ok(Value::$variant(self.into()))
            }
        }
        impl<const N: usize> IntoValue for [$t; N] {
            fn into_value(self, _: Tag) -> Result<Value, ValueError> {
                Ok(Value::$variant(self.into()))
            }
        }
    )*};
}

// FLOAT and DOUBLE only: a float never becomes a RATIONAL implicitly, since
// that would round. Use `Rational::new` for that.
direct_impls!(Rational => Rational, SRational => SRational, f32 => Float, f64 => Double);

/// Text: ASCII when it is ASCII and the tag allows ASCII, else UTF-8. An
/// UNDEFINED-only tag (such as `ExifVersion`) gets the bytes as they are,
/// except the encoded-text tags (`UserComment`, `GPSProcessingMethod`,
/// `GPSAreaInformation`), which get [`EncodedText::new`]: the `ASCII` prefix
/// for ASCII text, else the `UNICODE` prefix and UTF-8, as Exif 3.0 defines it
/// ([`Exif::set`] then raises the model to 3.0). Text holding a NUL, trailing
/// ones included, is refused with [`ValueError::Invalid`], but for an
/// UNDEFINED-only tag that is not encoded text, whose bytes are taken as they
/// are.
///
/// [`Exif::set`]: crate::Exif::set
impl IntoValue for &str {
    fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
        let info = tag.info();
        let kind = info.and_then(TagInfo::string_kind);
        if kind.is_none() && info.is_some_and(|i| i.types().contains(&Type::Undefined)) {
            // These need the 8-byte character-code prefix. A NUL ends
            // the text, so a string cannot hold one, padding included.
            if info.and_then(TagInfo::layout) == Some(Layout::Text) {
                if self.contains('\0') {
                    return Err(ValueError::Invalid);
                }
                return EncodedText::new(self).into_value(tag);
            }
            return Ok(Value::Undefined(self.as_bytes().into()));
        }
        // NUL terminates an ASCII value; text cannot contain it.
        if self.contains('\0') {
            return Err(ValueError::Invalid);
        }
        // A known tag that is not text.
        if info.is_some() && kind.is_none() {
            let found = if self.is_ascii() {
                Type::Ascii
            } else {
                Type::Utf8
            };
            return Err(ValueError::WrongType { found: Some(found) });
        }
        match (kind, self.is_ascii()) {
            (Some(StringKind::Ascii | StringKind::AsciiOrUtf8) | None, true) => {
                Ok(Value::ascii(self))
            }
            (Some(StringKind::AsciiOrUtf8 | StringKind::Utf8) | None, _) => Ok(Value::utf8(self)),
            // Non-ASCII text for an ASCII-only tag (a serial number, say).
            (Some(StringKind::Ascii), false) => Err(ValueError::WrongType {
                found: Some(Type::Utf8),
            }),
        }
    }
}

impl IntoValue for String {
    fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
        self.as_str().into_value(tag)
    }
}

impl IntoValue for &String {
    fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
        self.as_str().into_value(tag)
    }
}

/// A [`Value`] passes through unchanged; [`Exif::set`] still checks it.
///
/// [`Exif::set`]: crate::Exif::set
impl IntoValue for Value {
    fn into_value(self, _: Tag) -> Result<Value, ValueError> {
        Ok(self)
    }
}

#[cfg(test)]
mod tests;
