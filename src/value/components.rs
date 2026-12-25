//! How an image's color components are stored: `ComponentsConfiguration`
//! (their order) and `YCbCrSubSampling` (the chrominance sampling).

use alloc::vec::Vec;
use core::fmt;

use crate::tag::{ColorComponent, Tag};
use crate::value::{FromValue, IntoValue, Value, ValueError};

/// A `ComponentsConfiguration` value: the component each channel holds.
///
/// Section 4.6.6.3.3: the component each of the four channels holds, first to
/// fourth, one byte each. Undefined codes are kept as
/// [`ColorComponent::Other`].
///
/// ```
/// use exifkit::tag::ColorComponent::{Absent, Cb, Cr, Y};
/// use exifkit::value::ComponentsConfiguration;
///
/// let ycbcr = ComponentsConfiguration([Y, Cb, Cr, Absent]);
/// assert_eq!(ycbcr.to_bytes(), [1, 2, 3, 0]);
/// assert_eq!(ycbcr.to_string(), "Y, Cb, Cr, -");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ComponentsConfiguration(pub [ColorComponent; 4]);

impl ComponentsConfiguration {
    /// Reads the four stored bytes, one component code per channel.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 4]) -> Self {
        let [a, b, c, d] = bytes;
        Self([
            ColorComponent::from_u8(a),
            ColorComponent::from_u8(b),
            ColorComponent::from_u8(c),
            ColorComponent::from_u8(d),
        ])
    }

    /// The four stored bytes: each channel's component code, in order.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; 4] {
        let [a, b, c, d] = self.0;
        [a.to_u8(), b.to_u8(), c.to_u8(), d.to_u8()]
    }
}

/// Converts four UNDEFINED (or BYTE) values.
///
/// # Errors
///
/// [`ValueError::WrongType`] for a value of another type, and
/// [`ValueError::Invalid`] for another count.
impl FromValue for ComponentsConfiguration {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        <[u8; 4]>::try_from(value.opaque_bytes()?)
            .map(Self::from_bytes)
            .map_err(|_| ValueError::Invalid)
    }
}

/// Converts to four UNDEFINED bytes.
impl IntoValue for ComponentsConfiguration {
    fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
        self.to_bytes().into_value(tag)
    }
}

impl fmt::Display for ComponentsConfiguration {
    /// `Y, Cb, Cr, -`: each channel's component, `-` for one that does
    /// not exist.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, component) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            match component {
                ColorComponent::Absent => f.write_str("-")?,
                other => write!(f, "{other}")?,
            }
        }
        Ok(())
    }
}

/// A `YCbCrSubSampling` value: how much the chrominance is subsampled.
///
/// Section 4.6.5.1.12: the subsampling horizontally then vertically, as two
/// SHORTs. The spec defines `[2, 1]` and `[2, 2]`; any other pair is kept as
/// [`Other`].
///
/// ```
/// use exifkit::value::YCbCrSubSampling;
///
/// assert_eq!(YCbCrSubSampling::from_shorts([2, 2]), YCbCrSubSampling::YCbCr420);
/// assert_eq!(YCbCrSubSampling::YCbCr422.to_shorts(), [2, 1]);
/// ```
///
/// [`Other`]: Self::Other
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(from = "[u16; 2]", into = "[u16; 2]"))]
#[non_exhaustive]
pub enum YCbCrSubSampling {
    /// YCbCr 4:2:2 (`[2, 1]`): chrominance halved horizontally only.
    YCbCr422,
    /// YCbCr 4:2:0 (`[2, 2]`): chrominance halved in both directions.
    YCbCr420,
    /// A pair the spec does not define.
    ///
    /// Build it with [`Self::from_shorts`] so defined values stay
    /// canonical.
    Other {
        /// The horizontal subsampling factor (the first SHORT).
        horizontal: u16,
        /// The vertical subsampling factor (the second SHORT).
        vertical: u16,
    },
}

impl YCbCrSubSampling {
    /// Reads the two stored SHORTs, horizontal then vertical.
    #[must_use]
    pub const fn from_shorts(shorts: [u16; 2]) -> Self {
        match shorts {
            [2, 1] => Self::YCbCr422,
            [2, 2] => Self::YCbCr420,
            [horizontal, vertical] => Self::Other {
                horizontal,
                vertical,
            },
        }
    }

    /// The two stored SHORTs, horizontal then vertical.
    #[must_use]
    pub const fn to_shorts(self) -> [u16; 2] {
        match self {
            Self::YCbCr422 => [2, 1],
            Self::YCbCr420 => [2, 2],
            Self::Other {
                horizontal,
                vertical,
            } => [horizontal, vertical],
        }
    }
}

/// Reads the two SHORTs, as [`YCbCrSubSampling::from_shorts`] does.
impl From<[u16; 2]> for YCbCrSubSampling {
    fn from(shorts: [u16; 2]) -> Self {
        Self::from_shorts(shorts)
    }
}

/// The two SHORTs, as [`YCbCrSubSampling::to_shorts`] returns them.
impl From<YCbCrSubSampling> for [u16; 2] {
    fn from(value: YCbCrSubSampling) -> Self {
        value.to_shorts()
    }
}

/// Converts two SHORTs (or other unsigned integers that fit one).
///
/// # Errors
///
/// [`ValueError::WrongType`] for a value that is not unsigned integers,
/// [`ValueError::OutOfRange`] for one past a SHORT, and
/// [`ValueError::Invalid`] for another count.
impl FromValue for YCbCrSubSampling {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        match Vec::<u16>::from_value(value)?.as_slice() {
            &[horizontal, vertical] => Ok(Self::from_shorts([horizontal, vertical])),
            _ => Err(ValueError::Invalid),
        }
    }
}

/// Converts to two SHORTs.
impl IntoValue for YCbCrSubSampling {
    fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
        self.to_shorts().into_value(tag)
    }
}

impl fmt::Display for YCbCrSubSampling {
    /// The subsampling as the spec names it, such as `YCbCr4:2:2`.
    ///
    /// `YCbCr4:2:2` or `YCbCr4:2:0`, else the two numbers: `1, 1`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::YCbCr422 => f.write_str("YCbCr4:2:2"),
            Self::YCbCr420 => f.write_str("YCbCr4:2:0"),
            Self::Other {
                horizontal,
                vertical,
            } => write!(f, "{horizontal}, {vertical}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;
    use crate::tag::ColorComponent;
    use crate::{Exif, tag};

    #[test]
    fn components_decode_and_round_trip() {
        let values = [
            (0, ColorComponent::Absent),
            (1, ColorComponent::Y),
            (2, ColorComponent::Cb),
            (3, ColorComponent::Cr),
            (4, ColorComponent::R),
            (5, ColorComponent::G),
            (6, ColorComponent::B),
            (7, ColorComponent::Other(7)),
            (255, ColorComponent::Other(255)),
        ];
        for (byte, component) in values {
            let config = ComponentsConfiguration::from_bytes([byte, 0, 0, 0]);
            assert_eq!(
                config.0,
                [
                    component,
                    ColorComponent::Absent,
                    ColorComponent::Absent,
                    ColorComponent::Absent
                ]
            );
            assert_eq!(config.to_bytes(), [byte, 0, 0, 0]);
        }
        let rgb = ComponentsConfiguration::from_bytes([4, 5, 6, 0]);
        assert_eq!(
            rgb.0,
            [
                ColorComponent::R,
                ColorComponent::G,
                ColorComponent::B,
                ColorComponent::Absent
            ]
        );
        assert_eq!(rgb.to_string(), "R, G, B, -");
        assert_eq!(
            ComponentsConfiguration::from_bytes([1, 2, 3, 9]).to_string(),
            "Y, Cb, Cr, Unknown (9)"
        );
    }

    #[test]
    fn components_are_set_and_read_as_undefined() {
        let mut exif = Exif::new();
        let ycbcr = ComponentsConfiguration([
            ColorComponent::Y,
            ColorComponent::Cb,
            ColorComponent::Cr,
            ColorComponent::Absent,
        ]);
        exif.set(tag::COMPONENTS_CONFIGURATION, ycbcr).unwrap();
        assert_eq!(
            exif.entry(Tag::COMPONENTS_CONFIGURATION).unwrap().value(),
            &Value::Undefined([1, 2, 3, 0].into())
        );
        assert_eq!(exif.get(tag::COMPONENTS_CONFIGURATION), Ok(Some(ycbcr)));
        // A BYTE value is read too; another count or type is not.
        let byte = Value::Byte([1, 2, 3, 0].into());
        assert_eq!(ComponentsConfiguration::from_value(&byte), Ok(ycbcr));
        for bad in [
            Value::Undefined([1, 2, 3].into()),
            Value::Undefined([].into()),
        ] {
            assert_eq!(
                ComponentsConfiguration::from_value(&bad),
                Err(ValueError::Invalid)
            );
        }
        assert!(matches!(
            ComponentsConfiguration::from_value(&Value::Short([1, 2, 3, 0].into())),
            Err(ValueError::WrongType { .. })
        ));
    }

    #[test]
    fn subsampling_decodes_and_round_trips() {
        assert_eq!(
            YCbCrSubSampling::from_shorts([2, 1]),
            YCbCrSubSampling::YCbCr422
        );
        assert_eq!(
            YCbCrSubSampling::from_shorts([2, 2]),
            YCbCrSubSampling::YCbCr420
        );
        let other = YCbCrSubSampling::from_shorts([1, 1]);
        assert_eq!(
            other,
            YCbCrSubSampling::Other {
                horizontal: 1,
                vertical: 1
            }
        );
        for shorts in [[2, 1], [2, 2], [1, 1], [4, 2], [0, 65535]] {
            assert_eq!(YCbCrSubSampling::from_shorts(shorts).to_shorts(), shorts);
            assert_eq!(<[u16; 2]>::from(YCbCrSubSampling::from(shorts)), shorts);
        }
        assert_eq!(YCbCrSubSampling::YCbCr422.to_string(), "YCbCr4:2:2");
        assert_eq!(YCbCrSubSampling::YCbCr420.to_string(), "YCbCr4:2:0");
        assert_eq!(other.to_string(), "1, 1");
    }

    #[test]
    fn subsampling_is_set_and_read_as_shorts() {
        let mut exif = Exif::new();
        exif.set(tag::Y_CB_CR_SUB_SAMPLING, YCbCrSubSampling::YCbCr420)
            .unwrap();
        assert_eq!(
            exif.entry(Tag::Y_CB_CR_SUB_SAMPLING).unwrap().value(),
            &Value::Short([2, 2].into())
        );
        assert_eq!(
            exif.get(tag::Y_CB_CR_SUB_SAMPLING),
            Ok(Some(YCbCrSubSampling::YCbCr420))
        );
        for bad in [Value::Short([2].into()), Value::Short([2, 1, 1].into())] {
            assert_eq!(YCbCrSubSampling::from_value(&bad), Err(ValueError::Invalid));
        }
        assert_eq!(
            YCbCrSubSampling::from_value(&Value::Long([2, 70_000].into())),
            Err(ValueError::OutOfRange)
        );
        assert!(matches!(
            YCbCrSubSampling::from_value(&Value::ascii("2")),
            Err(ValueError::WrongType { .. })
        ));
    }
}
