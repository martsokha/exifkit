//! `Flash`: whether the flash fired, and the flash's mode and abilities.

use core::fmt;

use crate::tag::Tag;
use crate::value::{FromValue, IntoValue, Value, ValueError};

/// Whether the flash's return light was detected.
///
/// Bits 1 and 2 of a [`Flash`] value (section 4.6.6.7.21, Figure 19).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FlashReturn {
    /// No strobe return detection function (00b).
    #[default]
    NoDetection,
    /// Reserved (01b): a code the spec does not assign a meaning.
    Reserved,
    /// Strobe return light not detected (10b).
    NotDetected,
    /// Strobe return light detected (11b).
    Detected,
}

/// The camera's flash mode: compulsory firing, suppression, or auto.
///
/// Bits 3 and 4 of a [`Flash`] value (section 4.6.6.7.21, Figure 19).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FlashMode {
    /// Unknown (00b): the value does not say which mode was used.
    #[default]
    Unknown,
    /// Compulsory flash firing (01b).
    CompulsoryFiring,
    /// Compulsory flash suppression (10b).
    CompulsorySuppression,
    /// Auto mode (11b): the camera decides whether the flash fires.
    Auto,
}

/// The bits a [`Flash`] value keeps in [`Flash::reserved`]: 7 to 15, which
/// the spec does not define.
const RESERVED_BITS: u16 = 0xFF80;

/// A `Flash` value: the flash's state and abilities, as one SHORT of bits.
///
/// Section 4.6.6.7.21, Figure 19: the bits say whether the flash fired (bit 0),
/// whether its return light was detected (bits 1 and 2), the flash mode (bits 3
/// and 4), whether there is a flash function (bit 5) and whether red-eye
/// reduction is supported (bit 6). Bits 7 to 15 are kept as stored, so every
/// value round-trips.
///
/// ```
/// use exifkit::value::{Flash, FlashMode};
///
/// let flash = Flash {
///     fired: true,
///     mode: FlashMode::Auto,
///     ..Flash::default()
/// };
/// assert_eq!(flash.to_u16(), 0x19);
/// assert_eq!(Flash::from_u16(0x19), flash);
/// ```
///
/// With `serde`, a value is the SHORT it is stored as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(from = "u16", into = "u16"))]
pub struct Flash {
    /// Whether the flash fired when the image was taken (bit 0).
    pub fired: bool,
    /// Whether the return light was detected (bits 1 and 2).
    pub return_light: FlashReturn,
    /// The flash mode (bits 3 and 4).
    pub mode: FlashMode,
    /// The camera has no flash function (bit 5).
    pub no_function: bool,
    /// Red-eye reduction is supported (bit 6).
    pub red_eye_reduction: bool,
    /// Bits 7 to 15, which the spec does not define, in place.
    ///
    /// They are `0` in a value that follows the spec. Only those bits are kept:
    /// [`Flash::to_u16`] drops bits 0 to 6 of this field, so two values compare
    /// equal as stored once read back with [`Flash::from_u16`].
    pub reserved: u16,
}

impl Flash {
    /// Splits a stored value into its bits.
    #[must_use]
    pub const fn from_u16(value: u16) -> Self {
        Self {
            fired: value & 1 != 0,
            return_light: match (value >> 1) & 3 {
                0 => FlashReturn::NoDetection,
                1 => FlashReturn::Reserved,
                2 => FlashReturn::NotDetected,
                _ => FlashReturn::Detected,
            },
            mode: match (value >> 3) & 3 {
                0 => FlashMode::Unknown,
                1 => FlashMode::CompulsoryFiring,
                2 => FlashMode::CompulsorySuppression,
                _ => FlashMode::Auto,
            },
            no_function: value & (1 << 5) != 0,
            red_eye_reduction: value & (1 << 6) != 0,
            reserved: value & RESERVED_BITS,
        }
    }

    /// The stored value: the fields joined into their bits.
    #[must_use]
    pub const fn to_u16(self) -> u16 {
        let return_light: u16 = match self.return_light {
            FlashReturn::NoDetection => 0,
            FlashReturn::Reserved => 1,
            FlashReturn::NotDetected => 2,
            FlashReturn::Detected => 3,
        };
        let mode: u16 = match self.mode {
            FlashMode::Unknown => 0,
            FlashMode::CompulsoryFiring => 1,
            FlashMode::CompulsorySuppression => 2,
            FlashMode::Auto => 3,
        };
        (self.fired as u16)
            | return_light << 1
            | mode << 3
            | (self.no_function as u16) << 5
            | (self.red_eye_reduction as u16) << 6
            | (self.reserved & RESERVED_BITS)
    }
}

/// Splits a stored value, as [`Flash::from_u16`] does.
impl From<u16> for Flash {
    fn from(value: u16) -> Self {
        Self::from_u16(value)
    }
}

/// The stored value, as [`Flash::to_u16`] returns it.
impl From<Flash> for u16 {
    fn from(value: Flash) -> Self {
        value.to_u16()
    }
}

/// Converts a single SHORT (or any unsigned integer that fits one).
impl FromValue for Flash {
    fn from_value(value: &Value) -> Result<Self, ValueError> {
        u16::from_value(value).map(Self::from_u16)
    }
}

/// Converts to a SHORT.
impl IntoValue for Flash {
    fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
        self.to_u16().into_value(tag)
    }
}

impl fmt::Display for FlashReturn {
    /// The spec's wording: `Strobe return light detected`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoDetection => "No strobe return detection function",
            Self::Reserved => "Reserved",
            Self::NotDetected => "Strobe return light not detected",
            Self::Detected => "Strobe return light detected",
        })
    }
}

impl fmt::Display for FlashMode {
    /// The spec's wording: `Auto mode`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unknown => "Unknown",
            Self::CompulsoryFiring => "Compulsory flash firing",
            Self::CompulsorySuppression => "Compulsory flash suppression",
            Self::Auto => "Auto mode",
        })
    }
}

impl fmt::Display for Flash {
    /// Describes the flash in words, as in `Flash fired; Auto mode`.
    ///
    /// `Flash fired; Auto mode; Red-eye reduction supported`: whether the
    /// flash fired, then each field that is not zero, in bit order.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.fired {
            "Flash fired"
        } else {
            "Flash did not fire"
        })?;
        if self.return_light != FlashReturn::NoDetection {
            write!(f, "; {}", self.return_light)?;
        }
        if self.mode != FlashMode::Unknown {
            write!(f, "; {}", self.mode)?;
        }
        if self.no_function {
            f.write_str("; No flash function")?;
        }
        if self.red_eye_reduction {
            f.write_str("; Red-eye reduction supported")?;
        }
        let reserved = self.reserved & RESERVED_BITS;
        if reserved != 0 {
            write!(f, "; Reserved bits {reserved:#06X}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use alloc::vec;

    use super::*;
    use crate::Exif;

    #[test]
    fn every_field_decodes() {
        let returns = [
            FlashReturn::NoDetection,
            FlashReturn::Reserved,
            FlashReturn::NotDetected,
            FlashReturn::Detected,
        ];
        for (bits, expected) in (0u16..).zip(returns) {
            assert_eq!(Flash::from_u16(bits << 1).return_light, expected);
        }
        let modes = [
            FlashMode::Unknown,
            FlashMode::CompulsoryFiring,
            FlashMode::CompulsorySuppression,
            FlashMode::Auto,
        ];
        for (bits, expected) in (0u16..).zip(modes) {
            assert_eq!(Flash::from_u16(bits << 3).mode, expected);
        }
        assert_eq!(Flash::from_u16(0), Flash::default());
        assert!(Flash::from_u16(1).fired);
        assert!(Flash::from_u16(0x20).no_function);
        assert!(Flash::from_u16(0x40).red_eye_reduction);
        // 0x5F: fired, return detected, auto mode, red-eye reduction.
        assert_eq!(
            Flash::from_u16(0x5F),
            Flash {
                fired: true,
                return_light: FlashReturn::Detected,
                mode: FlashMode::Auto,
                no_function: false,
                red_eye_reduction: true,
                reserved: 0,
            }
        );
    }

    #[test]
    fn every_value_round_trips() {
        for value in 0..=u16::MAX {
            assert_eq!(Flash::from_u16(value).to_u16(), value);
        }
        // Reserved bits are kept in place, and only they are taken from
        // `reserved`.
        let odd = Flash::from_u16(0x26F1);
        assert_eq!(odd.reserved, 0x2680);
        let stray = Flash {
            reserved: 0xFFFF,
            ..Flash::default()
        };
        assert_eq!(stray.to_u16(), 0xFF80);
    }

    #[test]
    fn it_is_set_and_read_as_a_short() {
        let mut exif = Exif::new();
        let flash = Flash {
            fired: true,
            mode: FlashMode::CompulsoryFiring,
            ..Flash::default()
        };
        exif.set_tag(Tag::FLASH, flash).unwrap();
        assert_eq!(
            exif.entry(Tag::FLASH).unwrap().value(),
            &Value::Short(vec![0x09])
        );
        assert_eq!(exif.get_tag::<Flash>(Tag::FLASH), Ok(Some(flash)));
        assert_eq!(u16::from(flash), 0x09);
        assert_eq!(Flash::from(0x09), flash);
        // Malformed: two values, or text.
        exif.set_tag(Tag::FLASH, Value::Short(vec![1, 2]))
            .unwrap_err();
        let two = Value::Short(vec![1, 2]);
        assert_eq!(
            Flash::from_value(&two),
            Err(ValueError::WrongCount { found: 2 })
        );
        assert!(matches!(
            Flash::from_value(&Value::ascii("1")),
            Err(ValueError::WrongType { .. })
        ));
    }

    #[test]
    fn entries_display_decoded() {
        use crate::ifd::Entry;

        let entry = Entry::new(Tag::FLASH, Value::Short(vec![0x19]));
        assert_eq!(entry.to_string(), "Flash: Flash fired; Auto mode");
        // A value that is not one SHORT shows as stored.
        let two = Entry::new(Tag::FLASH, Value::Short(vec![1, 2]));
        assert_eq!(two.to_string(), "Flash: 1, 2");
    }

    #[test]
    fn display() {
        assert_eq!(Flash::from_u16(0).to_string(), "Flash did not fire");
        assert_eq!(
            Flash::from_u16(0x10).to_string(),
            "Flash did not fire; Compulsory flash suppression"
        );
        assert_eq!(
            Flash::from_u16(0x5F).to_string(),
            "Flash fired; Strobe return light detected; Auto mode; Red-eye reduction supported"
        );
        assert_eq!(
            Flash::from_u16(0x20).to_string(),
            "Flash did not fire; No flash function"
        );
        assert_eq!(
            Flash::from_u16(0x26F1).to_string(),
            "Flash fired; Compulsory flash suppression; No flash function; \
             Red-eye reduction supported; Reserved bits 0x2680"
        );
    }
}
