//! Reading and writing values in the context of the model they are in:
//! [`Decode`] and [`Encode`], with the [`Context`] they get.
//!
//! [`FromValue`] and [`IntoValue`] convert a value on its own, and every type
//! that does gets [`Decode`] and [`Encode`] too. Types whose bytes depend on
//! the model implement these instead: encoded text, whose `UNICODE` form
//! follows the Exif version, and the CFA pattern and learning policy, which
//! hold numbers in the block's byte order.

use super::{
    CfaPattern, Copyright, EncodedText, FromValue, IntoValue, LearningPolicy, UnicodeForm, Value,
    ValueError,
};
use crate::tag::Tag;
use crate::tiff::ByteOrder;

/// What reading or writing a value needs from the model it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Context {
    /// The model's byte order, for values whose bytes depend on it.
    pub order: ByteOrder,
    /// The form `UNICODE` text takes, from the model's Exif version.
    pub unicode: UnicodeForm,
}

impl Context {
    /// The context of a model in byte order `order`.
    ///
    /// Its `UNICODE` text is in form `unicode`.
    #[must_use]
    pub const fn new(order: ByteOrder, unicode: UnicodeForm) -> Self {
        Self { order, unicode }
    }
}

/// Decodes a [`Value`] read from a model as a Rust type, failing on a mismatch.
///
/// Every [`FromValue`] type implements it.
pub trait Decode: Sized {
    /// Decodes `value`, read from a model of context `cx`.
    ///
    /// # Errors
    ///
    /// A [`ValueError`] if the value's type, count, range or layout does not
    /// fit.
    fn decode(value: &Value, cx: Context) -> Result<Self, ValueError>;
}

/// Encodes a Rust type as the [`Value`] a tag stores.
///
/// The value is encoded in a model of a given context. Every [`IntoValue`] type
/// implements it.
pub trait Encode {
    /// Encodes the value for `tag`, in a model of context `cx`.
    ///
    /// # Errors
    ///
    /// A [`ValueError`] if the value cannot be represented in any type the tag
    /// allows.
    fn encode(self, tag: Tag, cx: Context) -> Result<Value, ValueError>;
}

impl<T: FromValue> Decode for T {
    fn decode(value: &Value, _: Context) -> Result<Self, ValueError> {
        T::from_value(value)
    }
}

impl<T: IntoValue> Encode for T {
    fn encode(self, tag: Tag, _: Context) -> Result<Value, ValueError> {
        self.into_value(tag)
    }
}

/// Its `UNICODE` text in the model's form: UTF-8 from Exif 3.0, UTF-16 before.
impl Decode for EncodedText {
    fn decode(value: &Value, cx: Context) -> Result<Self, ValueError> {
        Self::parse(value.opaque_bytes()?, cx.order, cx.unicode)
    }
}

/// Its repeat sizes in the model's byte order. UNDEFINED, as the spec stores
/// it, or BYTE, as some writers do.
impl Decode for CfaPattern {
    fn decode(value: &Value, cx: Context) -> Result<Self, ValueError> {
        Self::from_bytes(value.opaque_bytes()?, cx.order)
    }
}

/// UNDEFINED, its repeat sizes in the model's byte order.
impl Encode for CfaPattern {
    fn encode(self, _: Tag, cx: Context) -> Result<Value, ValueError> {
        Ok(Value::Undefined(self.to_bytes(cx.order).into()))
    }
}

/// Its counts and SHORTs in the model's byte order.
impl Decode for LearningPolicy {
    fn decode(value: &Value, cx: Context) -> Result<Self, ValueError> {
        // UNDEFINED only, as the spec stores it: the reader reports a
        // policy in another type, and BYTE is no writer's habit here.
        match value {
            Value::Undefined(bytes) => Self::from_bytes(bytes, cx.order),
            other => Err(other.wrong_type()),
        }
    }
}

/// UNDEFINED, its counts and SHORTs in the model's byte order.
impl Encode for LearningPolicy {
    fn encode(self, _: Tag, cx: Context) -> Result<Value, ValueError> {
        Ok(Value::Undefined(self.to_bytes(cx.order).into()))
    }
}

/// A value [`Exif::set`] takes for a key of type `T`.
///
/// A `T`, or what stands for one: `&str` for text and encoded text, and a whole
/// number for a rational (`300` for `300/1`).
///
/// [`Exif::set`]: crate::Exif::set
pub trait IntoKeyValue<T> {
    /// Converts the value into the `T` the key stores.
    fn into_key_value(self) -> T;
}

impl<T> IntoKeyValue<T> for T {
    fn into_key_value(self) -> T {
        self
    }
}

impl IntoKeyValue<alloc::string::String> for &str {
    fn into_key_value(self) -> alloc::string::String {
        self.into()
    }
}

impl IntoKeyValue<alloc::string::String> for &alloc::string::String {
    fn into_key_value(self) -> alloc::string::String {
        self.clone()
    }
}

/// As [`EncodedText::new`] encodes it.
impl IntoKeyValue<EncodedText> for &str {
    fn into_key_value(self) -> EncodedText {
        EncodedText::new(self)
    }
}

/// The photographer's notice, without an editor's.
impl IntoKeyValue<Copyright> for &str {
    fn into_key_value(self) -> Copyright {
        Copyright {
            photographer: Some(self.into()),
            editor: None,
        }
    }
}

/// `n/1`.
impl IntoKeyValue<super::Rational> for u32 {
    fn into_key_value(self) -> super::Rational {
        super::Rational::new(self, 1)
    }
}

/// `n/1`.
impl IntoKeyValue<super::SRational> for i32 {
    fn into_key_value(self) -> super::SRational {
        super::SRational::new(self, 1)
    }
}
