//! Serde for floats that keeps every value, with the `serde` feature.
//!
//! In a binary format a float is itself, bits and all. In a text format
//! (JSON, TOML) a finite float is a plain number, and a NaN or infinity is
//! its bit pattern in lowercase hex (`"0x7fc00000"`): such formats have no
//! such numbers, and the model compares floats by their bits, so a NaN's
//! payload must survive too. Only what is written is read: a number too
//! large for the float, and hex for a finite value, are refused.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// `f32` and `f64`, as this module writes them.
pub(crate) trait Float: Copy + Serialize + for<'de> Deserialize<'de> {
    /// Hex digits in the bit pattern.
    const DIGITS: usize;
    fn is_finite(self) -> bool;
    fn bits(self) -> u64;
    fn from_bits(bits: u64) -> Option<Self>;
    /// The number as this type, or `None` if it is finite and too large.
    fn from_f64(n: f64) -> Option<Self>;
}

impl Float for f32 {
    const DIGITS: usize = 8;

    fn is_finite(self) -> bool {
        self.is_finite()
    }

    fn bits(self) -> u64 {
        u64::from(self.to_bits())
    }

    fn from_bits(bits: u64) -> Option<Self> {
        u32::try_from(bits).ok().map(Self::from_bits)
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "checked: only overflow is refused"
    )]
    fn from_f64(n: f64) -> Option<Self> {
        let narrow = n as Self;
        (narrow.is_finite() || !n.is_finite()).then_some(narrow)
    }
}

impl Float for f64 {
    const DIGITS: usize = 16;

    fn is_finite(self) -> bool {
        self.is_finite()
    }

    fn bits(self) -> u64 {
        self.to_bits()
    }

    fn from_bits(bits: u64) -> Option<Self> {
        Some(Self::from_bits(bits))
    }

    fn from_f64(n: f64) -> Option<Self> {
        Some(n)
    }
}

/// One float, written to keep its value.
struct Kept<F>(F);

impl<F: Float> Serialize for Kept<F> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.0.is_finite() || !s.is_human_readable() {
            self.0.serialize(s)
        } else {
            s.serialize_str(&format!("0x{:0width$x}", self.0.bits(), width = F::DIGITS))
        }
    }
}

impl<'de, F: Float> Deserialize<'de> for Kept<F> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        /// A float as written in a text format: a number, or the hex bits of
        /// a non-finite one.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Number(f64),
            Bits(String),
        }
        if !d.is_human_readable() {
            return F::deserialize(d).map(Self);
        }
        match Written::deserialize(d)? {
            // Some text formats parse `inf` and `nan` as numbers; the
            // contract writes them as bits, which keeps a NaN's payload.
            Written::Number(n) if !n.is_finite() => Err(D::Error::custom(format!(
                "{n} must be written as 0x and {} lowercase hex digits",
                F::DIGITS
            ))),
            Written::Number(n) => F::from_f64(n)
                .map(Self)
                .ok_or_else(|| D::Error::custom(format!("{n} is too large for the float"))),
            Written::Bits(text) => text
                .strip_prefix("0x")
                .filter(|hex| {
                    hex.len() == F::DIGITS
                        && hex
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
                .and_then(|hex| u64::from_str_radix(hex, 16).ok())
                .and_then(F::from_bits)
                .filter(|f| !f.is_finite())
                .map(Self)
                .ok_or_else(|| {
                    D::Error::custom(format!(
                        "expected a number, or 0x and {} lowercase hex digits of a NaN or infinity",
                        F::DIGITS
                    ))
                }),
        }
    }
}

/// For fields of many `f32` or `f64`.
pub(crate) mod many {
    use super::*;

    pub(crate) fn serialize<S: Serializer, F: Float>(
        values: &[F],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(values.iter().map(|&v| Kept(v)))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>, F: Float, C: FromIterator<F>>(
        d: D,
    ) -> Result<C, D::Error> {
        Ok(Vec::<Kept<F>>::deserialize(d)?
            .into_iter()
            .map(|v| v.0)
            .collect())
    }
}

/// For `f32` and `f64` fields.
pub(crate) mod one {
    use super::*;

    pub(crate) fn serialize<S: Serializer, F: Float>(value: &F, s: S) -> Result<S::Ok, S::Error> {
        Kept(*value).serialize(s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>, F: Float>(d: D) -> Result<F, D::Error> {
        Ok(Kept::deserialize(d)?.0)
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde::de::IntoDeserializer;
    use serde::de::value::Error;

    use super::Kept;

    #[test]
    fn non_finite_numbers_are_refused_in_text() {
        let read =
            |n: f64| Kept::<f64>::deserialize(IntoDeserializer::<Error>::into_deserializer(n));
        assert!(read(1.5).is_ok());
        assert!(read(f64::INFINITY).is_err());
        assert!(read(f64::NAN).is_err());
    }
}
