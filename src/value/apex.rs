//! APEX (Additive System of Photographic Exposure) conversions.
//!
//! `ShutterSpeedValue`, `ApertureValue` and `MaxApertureValue` store
//! exposure settings on the APEX scale (Exif section 4.6.6.7, Annex C):
//! `Tv = -log2(exposure time)` and `Av = 2 log2(f-number)`. These turn them
//! back into seconds and f-numbers. [`Exif::exposure_time`] and
//! [`Exif::f_number`] use them when a file records only the APEX value.

use crate::exif::Exif;
use crate::tag::Tag;
use crate::value::ValueError;

/// The exposure time in seconds an APEX time value stands for: `2^-tv`.
///
/// ```
/// use exifkit::value::apex;
///
/// assert_eq!(apex::exposure_time(8.0), 1.0 / 256.0);
/// ```
#[must_use]
pub fn exposure_time(tv: f64) -> f64 {
    libm::exp2(-tv)
}

/// The f-number an APEX aperture value stands for: `2^(av / 2)`.
///
/// ```
/// use exifkit::value::apex;
///
/// assert_eq!(apex::f_number(4.0), 4.0);
/// ```
#[must_use]
pub fn f_number(av: f64) -> f64 {
    libm::exp2(av / 2.0)
}

impl Exif {
    /// The exposure time in seconds: `ExposureTime` or `ShutterSpeedValue`.
    ///
    /// `ExposureTime` if present, else converted from `ShutterSpeedValue`. Each
    /// is read from the main image: the IFD the spec places it in, else the
    /// other of IFD0 and the Exif IFD (never the thumbnail's IFD1, a SubIFD or
    /// a later page).
    ///
    /// # Errors
    ///
    /// Fails if the tag it is taken from is not a single rational with a
    /// non-zero denominator.
    pub fn exposure_time(&self) -> Result<Option<f64>, ValueError> {
        self.real_or_apex(Tag::EXPOSURE_TIME, Tag::SHUTTER_SPEED_VALUE, exposure_time)
    }

    /// The f-number: `FNumber`, else converted from `ApertureValue`.
    ///
    /// Each is read from the main image as for [`Exif::exposure_time`].
    ///
    /// # Errors
    ///
    /// As [`Exif::exposure_time`].
    pub fn f_number(&self) -> Result<Option<f64>, ValueError> {
        self.real_or_apex(Tag::F_NUMBER, Tag::APERTURE_VALUE, f_number)
    }

    fn real_or_apex(
        &self,
        tag: Tag,
        apex: Tag,
        convert: fn(f64) -> f64,
    ) -> Result<Option<f64>, ValueError> {
        if let Some(entry) = self.main_entry(tag) {
            return entry.value().real().map(Some);
        }
        self.main_entry(apex)
            .map(|entry| entry.value().real().map(convert))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{Rational, SRational};

    #[test]
    fn apex_values_fall_back() {
        let mut exif = Exif::new();
        assert_eq!(exif.exposure_time(), Ok(None));
        exif.set_tag(Tag::SHUTTER_SPEED_VALUE, SRational::new(8, 1))
            .unwrap();
        exif.set_tag(Tag::APERTURE_VALUE, Rational::new(5, 1))
            .unwrap();
        assert_eq!(exif.exposure_time(), Ok(Some(1.0 / 256.0)));
        let f = exif.f_number().unwrap().unwrap();
        assert!((f - 5.656_854_249_492_381).abs() < 1e-12);
        // The direct tags win.
        exif.set_tag(Tag::EXPOSURE_TIME, Rational::new(1, 250))
            .unwrap();
        exif.set_tag(Tag::F_NUMBER, Rational::new(71, 10)).unwrap();
        assert_eq!(exif.exposure_time(), Ok(Some(0.004)));
        assert_eq!(exif.f_number(), Ok(Some(7.1)));
        exif.set_tag(Tag::F_NUMBER, Rational::new(71, 0)).unwrap();
        assert_eq!(exif.f_number(), Err(ValueError::Invalid));
    }
}
