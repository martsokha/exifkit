//! `DevelopmentType` (Exif 3.1): how far the recorded image's development
//! departs from the captured scene, and from the device's factory default.

use core::fmt;

use crate::tag::{DevelopmentCharacteristic, DevelopmentDifference, Tag};
use crate::value::{FromValue, IntoValue, Value, ValueError};

/// A `DevelopmentType` value: the development characteristic and difference.
///
/// Section 4.6.6.7.47, Figure 26: one SHORT, its high byte the development
/// characteristic, its low byte the difference from the factory default.
///
/// ```
/// use exifkit::tag::{DevelopmentCharacteristic, DevelopmentDifference};
/// use exifkit::value::DevelopmentType;
///
/// let faithful = DevelopmentType {
///     characteristic: DevelopmentCharacteristic::Faithful,
///     difference: DevelopmentDifference::FactoryDefault,
/// };
/// assert_eq!(faithful.to_u16(), 0x0101);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DevelopmentType {
    /// How far the development departs from the captured scene (high byte).
    pub characteristic: DevelopmentCharacteristic,
    /// Whether the user's development differs from the factory default.
    ///
    /// This is the value's low byte.
    pub difference: DevelopmentDifference,
}

impl DevelopmentType {
    /// Splits a stored value into its two bytes.
    #[must_use]
    pub const fn from_u16(value: u16) -> Self {
        let [high, low] = value.to_be_bytes();
        Self {
            characteristic: DevelopmentCharacteristic::from_u8(high),
            difference: DevelopmentDifference::from_u8(low),
        }
    }

    /// The stored SHORT, with the characteristic in its high byte.
    ///
    /// The difference is in the low byte.
    #[must_use]
    pub const fn to_u16(self) -> u16 {
        u16::from_be_bytes([self.characteristic.to_u8(), self.difference.to_u8()])
    }
}

/// Splits a stored value, as [`DevelopmentType::from_u16`] does.
impl From<u16> for DevelopmentType {
    fn from(value: u16) -> Self {
        Self::from_u16(value)
    }
}

/// The stored value, as [`DevelopmentType::to_u16`] returns it.
impl From<DevelopmentType> for u16 {
    fn from(value: DevelopmentType) -> Self {
        value.to_u16()
    }
}

/// Converts a single SHORT (or any unsigned integer that fits one).
impl FromValue for DevelopmentType {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        u16::from_value(value).map(Self::from_u16)
    }
}

/// Converts to a SHORT.
impl IntoValue for DevelopmentType {
    fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
        self.to_u16().into_value(tag)
    }
}

impl fmt::Display for DevelopmentType {
    /// Formats the characteristic and the difference, separated by `; `.
    ///
    /// `Faithful reproduction of the captured scene; Not different from
    /// the factory default`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}; {}", self.characteristic, self.difference)
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;
    use crate::Exif;
    use crate::tag::{DevelopmentCharacteristic, DevelopmentDifference};

    #[test]
    fn the_bytes_split_and_join() {
        let value = DevelopmentType::from_u16(0x0402);
        assert_eq!(value.characteristic, DevelopmentCharacteristic::Extreme);
        assert_eq!(value.difference, DevelopmentDifference::Different);
        assert_eq!(value.to_u16(), 0x0402);
        // Reserved values are kept.
        let reserved = DevelopmentType::from_u16(0x0308);
        assert_eq!(
            (reserved.characteristic, reserved.difference),
            (
                DevelopmentCharacteristic::Other(3),
                DevelopmentDifference::Other(8)
            )
        );
        assert_eq!(reserved.to_u16(), 0x0308);
    }

    #[test]
    fn it_is_set_and_read_as_a_short() {
        let mut exif = Exif::new();
        let value = DevelopmentType::from_u16(0x0101);
        exif.set_tag(Tag::DEVELOPMENT_TYPE, value).unwrap();
        assert_eq!(
            exif.entry(Tag::DEVELOPMENT_TYPE).unwrap().value(),
            &Value::Short(alloc::vec![0x0101])
        );
        assert_eq!(
            exif.get_tag::<DevelopmentType>(Tag::DEVELOPMENT_TYPE),
            Ok(Some(value))
        );
        assert_eq!(
            value.to_string(),
            "Faithful reproduction of the captured scene; Not different from the factory default"
        );
    }

    #[test]
    fn converts_to_and_from_u16() {
        let value = DevelopmentType::from(0x0402);
        assert_eq!(value, DevelopmentType::from_u16(0x0402));
        assert_eq!(u16::from(value), 0x0402);
    }
}
