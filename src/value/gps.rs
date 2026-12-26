//! Typed GPS access: coordinates in decimal degrees, altitude with its datum,
//! and the other measurements with the unit or reference their tags give.
//!
//! [`Exif::gps`] gives a [`Gps`] view of the GPS IFD: latitude and longitude
//! signed by hemisphere, the altitude with the surface it is measured from,
//! speed and distance with their units, directions with the north they are
//! measured from, and the receiver's status, measurement mode and differential
//! correction. [`Exif::gps_mut`] gives a [`GpsMut`] that writes them back,
//! each value with its reference.
//!
//! [`Exif::gps`]: crate::Exif::gps
//! [`Exif::gps_mut`]: crate::Exif::gps_mut

use crate::exif::Exif;
use crate::tag::{GpsDifferential, Tag, TagOf, Version};
use crate::value::{Rational, Value, ValueError};

mod write;

pub use self::write::GpsMut;

/// Which surface an altitude is measured from: sea level or the ellipsoid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum AltitudeDatum {
    /// The ellipsoidal surface of the geodetic system (what GNSS reports).
    Ellipsoid,
    /// Mean sea level: `GPSAltitudeRef` 2 or 3, or 0 or 1 before Exif 3.0.
    SeaLevel,
}

/// An altitude in meters, with the surface it is measured from.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Altitude {
    /// Meters above (positive) or below (negative) the datum.
    #[cfg_attr(feature = "serde", serde(with = "super::floats::one"))]
    pub meters: f64,
    /// The surface the altitude is measured from.
    pub datum: AltitudeDatum,
}

impl Altitude {
    /// `meters` above (positive) or below (negative) mean sea level.
    #[must_use]
    pub const fn sea_level(meters: f64) -> Self {
        Self {
            meters,
            datum: AltitudeDatum::SeaLevel,
        }
    }

    /// `meters` above (positive) or below (negative) the ellipsoid.
    ///
    /// This is the height GNSS reports.
    #[must_use]
    pub const fn ellipsoidal(meters: f64) -> Self {
        Self {
            meters,
            datum: AltitudeDatum::Ellipsoid,
        }
    }
}

/// The unit of a GPS speed: `GPSSpeedRef` (section 4.6.7.1.13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum SpeedUnit {
    /// Kilometers per hour, stored as the letter `K`.
    KilometersPerHour,
    /// Miles per hour, stored as the letter `M`.
    MilesPerHour,
    /// Knots (nautical miles per hour), stored as the letter `N`.
    Knots,
}

/// The speed of the GPS receiver, in its unit.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Speed {
    /// The speed, in `unit`, not converted to another unit.
    #[cfg_attr(feature = "serde", serde(with = "super::floats::one"))]
    pub value: f64,
    /// The unit `value` is in: kilometers per hour, miles per hour or knots.
    pub unit: SpeedUnit,
}

impl Speed {
    /// `value` kilometers per hour.
    #[must_use]
    pub const fn kilometers_per_hour(value: f64) -> Self {
        Self {
            value,
            unit: SpeedUnit::KilometersPerHour,
        }
    }

    /// `value` miles per hour.
    #[must_use]
    pub const fn miles_per_hour(value: f64) -> Self {
        Self {
            value,
            unit: SpeedUnit::MilesPerHour,
        }
    }

    /// `value` knots.
    #[must_use]
    pub const fn knots(value: f64) -> Self {
        Self {
            value,
            unit: SpeedUnit::Knots,
        }
    }
}

/// The north a direction is measured from: true or magnetic.
///
/// `GPSTrackRef`, `GPSImgDirectionRef` and `GPSDestBearingRef` (sections
/// 4.6.7.1.15, 4.6.7.1.17 and 4.6.7.1.24).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum NorthReference {
    /// True north, stored as the letter `T`.
    True,
    /// Magnetic north, stored as the letter `M`.
    Magnetic,
}

/// A direction in degrees, with the north it is measured from.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Direction {
    /// Degrees from `reference`, which the spec gives as 0.00 to 359.99.
    ///
    /// The range is not checked, as for [`Gps::latitude`].
    #[cfg_attr(feature = "serde", serde(with = "super::floats::one"))]
    pub degrees: f64,
    /// The north the direction is measured from.
    pub reference: NorthReference,
}

impl Direction {
    /// `degrees` from true north.
    #[must_use]
    pub const fn true_north(degrees: f64) -> Self {
        Self {
            degrees,
            reference: NorthReference::True,
        }
    }

    /// `degrees` from magnetic north.
    #[must_use]
    pub const fn magnetic(degrees: f64) -> Self {
        Self {
            degrees,
            reference: NorthReference::Magnetic,
        }
    }
}

/// The unit of a distance: `GPSDestDistanceRef` (section 4.6.7.1.26).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum DistanceUnit {
    /// Kilometers, stored as the letter `K`.
    Kilometers,
    /// Miles (statute miles), stored as the letter `M`.
    Miles,
    /// Nautical miles, stored as the letter `N`.
    NauticalMiles,
}

/// A GPS distance, such as to the destination point, in its unit.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Distance {
    /// The distance, in `unit`, not converted to another unit.
    #[cfg_attr(feature = "serde", serde(with = "super::floats::one"))]
    pub value: f64,
    /// The unit `value` is in: kilometers, miles or nautical miles.
    pub unit: DistanceUnit,
}

impl Distance {
    /// `value` kilometers.
    #[must_use]
    pub const fn kilometers(value: f64) -> Self {
        Self {
            value,
            unit: DistanceUnit::Kilometers,
        }
    }

    /// `value` statute miles.
    #[must_use]
    pub const fn miles(value: f64) -> Self {
        Self {
            value,
            unit: DistanceUnit::Miles,
        }
    }

    /// `value` nautical miles.
    #[must_use]
    pub const fn nautical_miles(value: f64) -> Self {
        Self {
            value,
            unit: DistanceUnit::NauticalMiles,
        }
    }
}

/// The status of the GPS receiver when the image was recorded.
///
/// `GPSStatus` (section 4.6.7.1.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum GpsStatus {
    /// Measurement in progress, stored as the letter `A`.
    InProgress,
    /// Measurement interrupted, stored as the letter `V`.
    Interrupted,
    /// A letter the spec reserves, as stored.
    Other(u8),
}

/// The GPS measurement mode: `GPSMeasureMode` (section 4.6.7.1.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum GpsMeasureMode {
    /// Two-dimensional measurement: latitude and longitude (`2`).
    TwoDimensional,
    /// Three-dimensional measurement: latitude, longitude and altitude
    /// (`3`).
    ThreeDimensional,
    /// A code the spec reserves, as stored.
    Other(u8),
}

/// A read-only view of the GPS IFD. Get one with [`Exif::gps`].
#[derive(Debug, Clone, Copy)]
pub struct Gps<'a> {
    exif: &'a Exif,
}

impl Exif {
    /// Returns a view of the GPS IFD.
    #[must_use]
    pub const fn gps(&self) -> Gps<'_> {
        Gps { exif: self }
    }
}

impl Gps<'_> {
    /// Latitude in decimal degrees, negative for south.
    ///
    /// A missing `GPSLatitudeRef` is treated as north.
    ///
    /// # Errors
    ///
    /// Fails if the value is not three rationals with non-zero denominators,
    /// or the reference is not `N` or `S`.
    pub fn latitude(self) -> Result<Option<f64>, ValueError> {
        self.coordinate(Tag::GPS_LATITUDE, Tag::GPS_LATITUDE_REF, b'N', b'S')
    }

    /// Longitude in decimal degrees, negative for west.
    ///
    /// A missing `GPSLongitudeRef` is treated as east.
    ///
    /// # Errors
    ///
    /// Fails like [`Gps::latitude`], with `E` and `W` as references.
    pub fn longitude(self) -> Result<Option<f64>, ValueError> {
        self.coordinate(Tag::GPS_LONGITUDE, Tag::GPS_LONGITUDE_REF, b'E', b'W')
    }

    /// Latitude and longitude, if both are present.
    ///
    /// # Errors
    ///
    /// As [`Gps::latitude`] and [`Gps::longitude`].
    pub fn coordinates(self) -> Result<Option<(f64, f64)>, ValueError> {
        Ok(self.latitude()?.zip(self.longitude()?))
    }

    /// Latitude of the destination point in decimal degrees, negative for
    /// south.
    ///
    /// A missing `GPSDestLatitudeRef` is treated as north, as for
    /// [`Gps::latitude`].
    ///
    /// # Errors
    ///
    /// Fails like [`Gps::latitude`].
    pub fn destination_latitude(self) -> Result<Option<f64>, ValueError> {
        self.coordinate(
            Tag::GPS_DEST_LATITUDE,
            Tag::GPS_DEST_LATITUDE_REF,
            b'N',
            b'S',
        )
    }

    /// Longitude of the destination point in decimal degrees, negative for
    /// west.
    ///
    /// A missing `GPSDestLongitudeRef` is treated as east, as for
    /// [`Gps::longitude`].
    ///
    /// # Errors
    ///
    /// Fails like [`Gps::longitude`].
    pub fn destination_longitude(self) -> Result<Option<f64>, ValueError> {
        self.coordinate(
            Tag::GPS_DEST_LONGITUDE,
            Tag::GPS_DEST_LONGITUDE_REF,
            b'E',
            b'W',
        )
    }

    /// Latitude and longitude of the destination point, if both are
    /// present.
    ///
    /// # Errors
    ///
    /// As [`Gps::destination_latitude`] and [`Gps::destination_longitude`].
    pub fn destination_coordinates(self) -> Result<Option<(f64, f64)>, ValueError> {
        Ok(self
            .destination_latitude()?
            .zip(self.destination_longitude()?))
    }

    /// The speed of the GPS receiver: `GPSSpeed` in the unit
    /// `GPSSpeedRef` gives.
    ///
    /// A missing `GPSSpeedRef` is treated as kilometers per hour (the
    /// spec's default).
    ///
    /// # Errors
    ///
    /// Fails if `GPSSpeed` is not one rational with a non-zero denominator,
    /// or `GPSSpeedRef` is not text or not one of the letters `K`, `M` and
    /// `N`.
    pub fn speed(self) -> Result<Option<Speed>, ValueError> {
        let Some(value) = self.real(Tag::GPS_SPEED)? else {
            return Ok(None);
        };
        let unit = self
            .unit_reference(Tag::GPS_SPEED_REF, SPEED_UNITS)?
            .unwrap_or(SpeedUnit::KilometersPerHour);
        Ok(Some(Speed { value, unit }))
    }

    /// The direction the GPS receiver moves in: `GPSTrack`.
    ///
    /// Measured from the north `GPSTrackRef` gives.
    ///
    /// A missing `GPSTrackRef` is treated as true north (the spec's
    /// default).
    ///
    /// # Errors
    ///
    /// Fails if `GPSTrack` is not one rational with a non-zero
    /// denominator, or `GPSTrackRef` is not text or not one of the letters
    /// `T` and `M`.
    pub fn track(self) -> Result<Option<Direction>, ValueError> {
        self.direction(Tag::GPS_TRACK, Tag::GPS_TRACK_REF)
    }

    /// The direction the image was captured in: `GPSImgDirection`.
    ///
    /// Measured from the north `GPSImgDirectionRef` gives.
    ///
    /// A missing `GPSImgDirectionRef` is treated as true north (the spec's
    /// default).
    ///
    /// # Errors
    ///
    /// Fails like [`Gps::track`].
    pub fn image_direction(self) -> Result<Option<Direction>, ValueError> {
        self.direction(Tag::GPS_IMG_DIRECTION, Tag::GPS_IMG_DIRECTION_REF)
    }

    /// The bearing to the destination point: `GPSDestBearing`.
    ///
    /// Measured from the north `GPSDestBearingRef` gives.
    ///
    /// A missing `GPSDestBearingRef` is treated as true north (the spec's
    /// default).
    ///
    /// # Errors
    ///
    /// Fails like [`Gps::track`].
    pub fn destination_bearing(self) -> Result<Option<Direction>, ValueError> {
        self.direction(Tag::GPS_DEST_BEARING, Tag::GPS_DEST_BEARING_REF)
    }

    /// The distance to the destination point: `GPSDestDistance`.
    ///
    /// In the unit `GPSDestDistanceRef` gives.
    ///
    /// A missing `GPSDestDistanceRef` is treated as kilometers (the spec's
    /// default).
    ///
    /// # Errors
    ///
    /// Fails if `GPSDestDistance` is not one rational with a non-zero
    /// denominator, or `GPSDestDistanceRef` is not text or not one of the
    /// letters `K`, `M` and `N`.
    pub fn destination_distance(self) -> Result<Option<Distance>, ValueError> {
        let Some(value) = self.real(Tag::GPS_DEST_DISTANCE)? else {
            return Ok(None);
        };
        let unit = self
            .unit_reference(Tag::GPS_DEST_DISTANCE_REF, DISTANCE_UNITS)?
            .unwrap_or(DistanceUnit::Kilometers);
        Ok(Some(Distance { value, unit }))
    }

    /// The status of the GPS receiver: `GPSStatus`.
    ///
    /// Empty text counts as none, and a letter the spec reserves is kept as
    /// [`GpsStatus::Other`].
    ///
    /// # Errors
    ///
    /// Fails if the value is not text, or is more than one letter.
    pub fn status(self) -> Result<Option<GpsStatus>, ValueError> {
        self.code(Tag::GPS_STATUS, STATUSES, GpsStatus::Other)
    }

    /// The GPS measurement mode: `GPSMeasureMode`.
    ///
    /// Empty text counts as none, and a code the spec reserves is kept as
    /// [`GpsMeasureMode::Other`].
    ///
    /// # Errors
    ///
    /// Fails if the value is not text, or is more than one character.
    pub fn measure_mode(self) -> Result<Option<GpsMeasureMode>, ValueError> {
        self.code(Tag::GPS_MEASURE_MODE, MEASURE_MODES, GpsMeasureMode::Other)
    }

    /// Whether differential correction was applied: `GPSDifferential`.
    ///
    /// Values the spec does not define are kept as
    /// [`GpsDifferential::Other`].
    ///
    /// # Errors
    ///
    /// Fails if the value is not one unsigned integer that fits a SHORT.
    pub fn differential(self) -> Result<Option<GpsDifferential>, ValueError> {
        self.exif.get(crate::tag::GPS_DIFFERENTIAL)
    }

    /// Altitude and the datum it is measured from.
    ///
    /// Exif 3.0 redefined `GPSAltitudeRef` 0 and 1 from sea level to
    /// ellipsoidal height and added 2 and 3 for sea level. Files that declare
    /// an `ExifVersion` before `"0300"`, or none, use the old meaning.
    ///
    /// # Errors
    ///
    /// Fails if `GPSAltitude` is not one rational with a non-zero denominator,
    /// or `GPSAltitudeRef` is not 0–3.
    pub fn altitude(self) -> Result<Option<Altitude>, ValueError> {
        let Some(meters) = self.real(Tag::GPS_ALTITUDE)? else {
            return Ok(None);
        };
        let reference = self.altitude_ref()?;
        let modern = self
            .exif
            .exif_version()
            .is_some_and(|v| v >= Version::new(3, 0));
        let (datum, below) = match (reference, modern) {
            (0 | 1, true) => (AltitudeDatum::Ellipsoid, reference == 1),
            (0 | 1, false) => (AltitudeDatum::SeaLevel, reference == 1),
            (2 | 3, _) => (AltitudeDatum::SeaLevel, reference == 3),
            _ => return Err(ValueError::Invalid),
        };
        let meters = if below { -meters } else { meters };
        Ok(Some(Altitude { meters, datum }))
    }

    /// The `GPSAltitudeRef` number, 0 if there is none (the spec's
    /// default).
    ///
    /// # Errors
    ///
    /// Fails if it is not one BYTE, or ASCII `"0"` to `"3"`.
    pub(crate) fn altitude_ref(self) -> Result<u8, ValueError> {
        Ok(
            match self.exif.entry(Tag::GPS_ALTITUDE_REF).map(|e| e.value()) {
                None => 0,
                Some(Value::Byte(v) | Value::Undefined(v)) => match v.as_slice() {
                    [r] => *r,
                    _ => return Err(ValueError::Invalid),
                },
                // **quirk:** some writers store the reference as ASCII "0" / "1";
                // raising the version to 3.0 remaps those to "2" / "3".
                Some(value @ Value::Ascii(_)) => match value.text() {
                    Some("0") => 0,
                    Some("1") => 1,
                    Some("2") => 2,
                    Some("3") => 3,
                    _ => return Err(ValueError::Invalid),
                },
                Some(value) => return Err(value.wrong_type()),
            },
        )
    }

    fn coordinate(
        self,
        tag: Tag,
        reference: Tag,
        positive: u8,
        negative: u8,
    ) -> Result<Option<f64>, ValueError> {
        let Some(dms) = self
            .exif
            .get(TagOf::<alloc::vec::Vec<Rational>>::new(tag))?
        else {
            return Ok(None);
        };
        let [d, m, s] = dms.as_slice() else {
            return Err(ValueError::WrongCount { found: dms.len() });
        };
        let degrees = d.try_to_f64()? + m.try_to_f64()? / 60.0 + s.try_to_f64()? / 3600.0;
        let sign = self
            .reference(reference, Letters(&[(positive, 1.0), (negative, -1.0)]))?
            .unwrap_or(1.0);
        Ok(Some(sign * degrees))
    }

    /// A direction tag with its north reference, true north if there is
    /// none.
    fn direction(self, tag: Tag, reference: Tag) -> Result<Option<Direction>, ValueError> {
        let Some(degrees) = self.real(tag)? else {
            return Ok(None);
        };
        let reference = self
            .unit_reference(reference, NORTH_REFERENCES)?
            .unwrap_or(NorthReference::True);
        Ok(Some(Direction { degrees, reference }))
    }

    /// A single rational tag as `f64`; [`ValueError::Invalid`] for a zero
    /// denominator.
    fn real(self, tag: Tag) -> Result<Option<f64>, ValueError> {
        self.exif
            .get(TagOf::<Rational>::new(tag))?
            .map(Rational::try_to_f64)
            .transpose()
    }

    /// What a coordinate reference stands for, among `letters`: one letter, as [`Gps::letter`] reads it. `None` if
    /// the tag is missing, empty or not text, so the caller applies its
    /// default; [`ValueError::Invalid`] for another letter, or text after
    /// it, which no reading of the coordinate would show.
    fn reference<T: Copy>(
        self,
        tag: Tag,
        letters: Letters<'_, T>,
    ) -> Result<Option<T>, ValueError> {
        let Some(value) = self.exif.entry(tag).map(|e| e.value()) else {
            return Ok(None);
        };
        match one_letter(value) {
            Err(ValueError::WrongType { .. }) | Ok(None) => Ok(None),
            Ok(Some(letter)) => letters.pick(letter).map(Some).ok_or(ValueError::Invalid),
            Err(error) => Err(error),
        }
    }

    /// What a unit or north reference stands for, among `letters`. `None` if the tag is missing or empty, so
    /// the caller applies the spec's default; [`ValueError::WrongType`] if
    /// it is not text, and [`ValueError::Invalid`] for more than one
    /// letter or another letter.
    fn unit_reference<T: Copy>(
        self,
        tag: Tag,
        letters: Letters<'_, T>,
    ) -> Result<Option<T>, ValueError> {
        match self.letter(tag)? {
            None => Ok(None),
            Some(letter) => letters.pick(letter).map(Some).ok_or(ValueError::Invalid),
        }
    }

    /// What a one-letter text tag stands for, among `letters`, else
    /// `other` with the letter as stored; `None` if the tag is missing or
    /// empty.
    fn code<T: Copy>(
        self,
        tag: Tag,
        letters: Letters<'_, T>,
        other: fn(u8) -> T,
    ) -> Result<Option<T>, ValueError> {
        Ok(self
            .letter(tag)?
            .map(|letter| letters.pick(letter).unwrap_or(other(letter))))
    }

    /// The one letter of a text tag, as [`one_letter`] reads it; `None` if
    /// the tag is missing.
    fn letter(self, tag: Tag) -> Result<Option<u8>, ValueError> {
        self.exif
            .entry(tag)
            .map_or(Ok(None), |entry| one_letter(entry.value()))
    }
}

/// The one letter of a reference or code: a text value of one byte,
/// followed by NUL padding at most. `None` if it is empty (or all NUL),
/// [`ValueError::WrongType`] if it is not text, and [`ValueError::Invalid`]
/// for anything more, text after a NUL included: what [`Value::text`]
/// would hide.
fn one_letter(value: &Value) -> Result<Option<u8>, ValueError> {
    let (Value::Ascii(bytes) | Value::Utf8(bytes)) = value else {
        return Err(value.wrong_type());
    };
    match super::trim_trailing_nuls(bytes) {
        [] => Ok(None),
        &[letter] => Ok(Some(letter)),
        _ => Err(ValueError::Invalid),
    }
}

/// The letters a reference or code is written as, and what each stands
/// for: one table for reading and writing alike.
#[derive(Clone, Copy)]
struct Letters<'a, T>(&'a [(u8, T)]);

impl<T: Copy> Letters<'_, T> {
    /// What `letter` stands for, ignoring case.
    fn pick(self, letter: u8) -> Option<T> {
        self.0
            .iter()
            .find(|(choice, _)| choice.eq_ignore_ascii_case(&letter))
            .map(|&(_, value)| value)
    }

    /// The letter `value` is written as: the reverse of
    /// [`Letters::pick`]. `None` for a value none stands for (an `Other`
    /// code).
    fn letter_of(self, value: T) -> Option<u8>
    where
        T: PartialEq,
    {
        self.0
            .iter()
            .find(|&&(_, choice)| choice == value)
            .map(|&(letter, _)| letter)
    }
}

/// The letters of `GPSSpeedRef`, and the units they stand for.
const SPEED_UNITS: Letters<'_, SpeedUnit> = Letters(&[
    (b'K', SpeedUnit::KilometersPerHour),
    (b'M', SpeedUnit::MilesPerHour),
    (b'N', SpeedUnit::Knots),
]);

/// The letters of `GPSDestDistanceRef`, and the units they stand for.
const DISTANCE_UNITS: Letters<'_, DistanceUnit> = Letters(&[
    (b'K', DistanceUnit::Kilometers),
    (b'M', DistanceUnit::Miles),
    (b'N', DistanceUnit::NauticalMiles),
]);

/// The letters of a direction's reference (`GPSTrackRef` and the like),
/// and the norths they stand for.
const NORTH_REFERENCES: Letters<'_, NorthReference> = Letters(&[
    (b'T', NorthReference::True),
    (b'M', NorthReference::Magnetic),
]);

/// The letters of `GPSStatus`, and the statuses they stand for.
const STATUSES: Letters<'_, GpsStatus> = Letters(&[
    (b'A', GpsStatus::InProgress),
    (b'V', GpsStatus::Interrupted),
]);

/// The codes of `GPSMeasureMode`, and the modes they stand for.
const MEASURE_MODES: Letters<'_, GpsMeasureMode> = Letters(&[
    (b'2', GpsMeasureMode::TwoDimensional),
    (b'3', GpsMeasureMode::ThreeDimensional),
]);

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::test_util::internal::exif_with;

    #[test]
    fn coordinates() {
        let exif = exif_with(&[
            (Tag::GPS_LATITUDE_REF, Value::ascii("S")),
            (
                Tag::GPS_LATITUDE,
                Value::Rational(
                    [
                        Rational::new(33, 1),
                        Rational::new(51, 1),
                        Rational::new(5442, 100),
                    ]
                    .into(),
                ),
            ),
            (Tag::GPS_LONGITUDE_REF, Value::ascii("E")),
            (
                Tag::GPS_LONGITUDE,
                Value::Rational(
                    [
                        Rational::new(151, 1),
                        Rational::new(12, 1),
                        Rational::new(3, 1),
                    ]
                    .into(),
                ),
            ),
        ]);
        let (lat, lon) = exif.gps().coordinates().unwrap().unwrap();
        assert!((lat - -33.8651).abs() < 1e-4, "{lat}");
        assert!((lon - 151.200_833).abs() < 1e-4, "{lon}");
    }

    #[test]
    fn bad_coordinates() {
        let zero_den = exif_with(&[(
            Tag::GPS_LATITUDE,
            Value::Rational(
                [
                    Rational::new(1, 0),
                    Rational::new(0, 1),
                    Rational::new(0, 1),
                ]
                .into(),
            ),
        )]);
        assert_eq!(zero_den.gps().latitude(), Err(ValueError::Invalid));
        let two = exif_with(&[(
            Tag::GPS_LATITUDE,
            Value::Rational([Rational::new(1, 1), Rational::new(0, 1)].into()),
        )]);
        assert_eq!(
            two.gps().latitude(),
            Err(ValueError::WrongCount { found: 2 })
        );
        assert_eq!(Exif::new().gps().coordinates(), Ok(None));
        assert_eq!(zero_den.gps().coordinates(), Err(ValueError::Invalid));
    }

    #[test]
    fn altitude_datum_depends_on_version() {
        let tags = |version: &[u8; 4], reference: u8| {
            exif_with(&[
                (Tag::EXIF_VERSION, Value::Undefined(version.into())),
                (Tag::GPS_ALTITUDE_REF, Value::Byte([reference].into())),
                (
                    Tag::GPS_ALTITUDE,
                    Value::Rational([Rational::new(125, 2)].into()),
                ),
            ])
        };
        let alt = |exif: &Exif| exif.gps().altitude().unwrap().unwrap();

        let old = alt(&tags(b"0232", 1));
        assert_eq!((old.meters, old.datum), (-62.5, AltitudeDatum::SeaLevel));
        let new = alt(&tags(b"0300", 1));
        assert_eq!((new.meters, new.datum), (-62.5, AltitudeDatum::Ellipsoid));
        let sea = alt(&tags(b"0300", 2));
        assert_eq!((sea.meters, sea.datum), (62.5, AltitudeDatum::SeaLevel));
        assert_eq!(tags(b"0300", 4).gps().altitude(), Err(ValueError::Invalid));
    }

    #[test]
    fn altitude_ref_as_ascii_quirk() {
        let exif = exif_with(&[
            (Tag::GPS_ALTITUDE_REF, Value::ascii("1")),
            (
                Tag::GPS_ALTITUDE,
                Value::Rational([Rational::new(10, 1)].into()),
            ),
        ]);
        let alt = exif.gps().altitude().unwrap().unwrap();
        assert_eq!((alt.meters, alt.datum), (-10.0, AltitudeDatum::SeaLevel));
    }

    #[test]
    fn destination_coordinates() {
        let exif = exif_with(&[
            (Tag::GPS_DEST_LATITUDE_REF, Value::ascii("S")),
            (
                Tag::GPS_DEST_LATITUDE,
                Value::Rational(
                    [
                        Rational::new(33, 1),
                        Rational::new(30, 1),
                        Rational::new(0, 1),
                    ]
                    .into(),
                ),
            ),
            (Tag::GPS_DEST_LONGITUDE_REF, Value::ascii("W")),
            (
                Tag::GPS_DEST_LONGITUDE,
                Value::Rational(
                    [
                        Rational::new(70, 1),
                        Rational::new(3, 2),
                        Rational::new(0, 1),
                    ]
                    .into(),
                ),
            ),
        ]);
        let gps = exif.gps();
        assert_eq!(gps.destination_coordinates(), Ok(Some((-33.5, -70.025))));
        // The main coordinates are separate tags.
        assert_eq!(gps.coordinates(), Ok(None));
        // A missing reference is north or east; another letter fails.
        let unsigned = exif_with(&[(
            Tag::GPS_DEST_LATITUDE,
            Value::Rational(
                [
                    Rational::new(10, 1),
                    Rational::new(0, 1),
                    Rational::new(0, 1),
                ]
                .into(),
            ),
        )]);
        assert_eq!(unsigned.gps().destination_latitude(), Ok(Some(10.0)));
        // A coordinate reference is one letter, in either case, with NUL
        // padding at most; an empty or non-text one is the default.
        for reference in [
            Value::ascii("s"),
            Value::Ascii(b"S".into()),
            Value::Ascii(b"S\0\0".into()),
        ] {
            let exif = exif_with(&[
                (Tag::GPS_DEST_LATITUDE_REF, reference),
                (
                    Tag::GPS_DEST_LATITUDE,
                    Value::Rational(
                        [
                            Rational::new(10, 1),
                            Rational::new(0, 1),
                            Rational::new(0, 1),
                        ]
                        .into(),
                    ),
                ),
            ]);
            assert_eq!(exif.gps().destination_latitude(), Ok(Some(-10.0)));
        }
        for reference in [Value::ascii(""), Value::Byte(b"S".into())] {
            let exif = exif_with(&[
                (Tag::GPS_LATITUDE_REF, reference),
                (
                    Tag::GPS_LATITUDE,
                    Value::Rational(
                        [
                            Rational::new(10, 1),
                            Rational::new(0, 1),
                            Rational::new(0, 1),
                        ]
                        .into(),
                    ),
                ),
            ]);
            assert_eq!(exif.gps().latitude(), Ok(Some(10.0)));
        }
        // Text after the letter, before or after a NUL, is malformed: the
        // coordinate would not show it.
        for reference in [
            Value::ascii("South"),
            Value::Ascii(b"NJane Roe\0".into()),
            Value::Ascii(b"N\0Jane Roe\0".into()),
        ] {
            let exif = exif_with(&[
                (Tag::GPS_LATITUDE_REF, reference.clone()),
                (
                    Tag::GPS_LATITUDE,
                    Value::Rational(
                        [
                            Rational::new(10, 1),
                            Rational::new(0, 1),
                            Rational::new(0, 1),
                        ]
                        .into(),
                    ),
                ),
            ]);
            assert_eq!(
                exif.gps().latitude(),
                Err(ValueError::Invalid),
                "{reference:?}"
            );
        }
        for reference in [
            Value::ascii("N"),
            Value::Ascii(b"N".into()),
            Value::ascii("n"),
        ] {
            let exif = exif_with(&[
                (Tag::GPS_LATITUDE_REF, reference),
                (
                    Tag::GPS_LATITUDE,
                    Value::Rational(
                        [
                            Rational::new(10, 1),
                            Rational::new(0, 1),
                            Rational::new(0, 1),
                        ]
                        .into(),
                    ),
                ),
            ]);
            assert_eq!(exif.gps().latitude(), Ok(Some(10.0)));
        }
        // Units and codes read the same way.
        let hidden = exif_with(&[
            (Tag::GPS_SPEED_REF, Value::Ascii(b"K\0hidden\0".into())),
            (
                Tag::GPS_SPEED,
                Value::Rational([Rational::new(1, 1)].into()),
            ),
            (Tag::GPS_STATUS, Value::Ascii(b"A\0x".into())),
        ]);
        assert_eq!(hidden.gps().speed(), Err(ValueError::Invalid));
        assert_eq!(hidden.gps().status(), Err(ValueError::Invalid));
        let bad = exif_with(&[
            (Tag::GPS_DEST_LONGITUDE_REF, Value::ascii("N")),
            (
                Tag::GPS_DEST_LONGITUDE,
                Value::Rational(
                    [
                        Rational::new(10, 1),
                        Rational::new(0, 1),
                        Rational::new(0, 1),
                    ]
                    .into(),
                ),
            ),
        ]);
        assert_eq!(bad.gps().destination_longitude(), Err(ValueError::Invalid));
        let two = exif_with(&[(
            Tag::GPS_DEST_LATITUDE,
            Value::Rational([Rational::new(1, 1), Rational::new(0, 1)].into()),
        )]);
        assert_eq!(
            two.gps().destination_latitude(),
            Err(ValueError::WrongCount { found: 2 })
        );
    }

    #[test]
    fn speed_and_distance_take_their_units() {
        let speeds = [
            ("K", SpeedUnit::KilometersPerHour),
            ("M", SpeedUnit::MilesPerHour),
            ("N", SpeedUnit::Knots),
            ("n", SpeedUnit::Knots),
        ];
        for (letter, unit) in speeds {
            let exif = exif_with(&[
                (Tag::GPS_SPEED_REF, Value::ascii(letter)),
                (
                    Tag::GPS_SPEED,
                    Value::Rational([Rational::new(25, 2)].into()),
                ),
            ]);
            assert_eq!(
                exif.gps().speed(),
                Ok(Some(Speed { value: 12.5, unit })),
                "{letter}"
            );
        }
        let distances = [
            ("K", DistanceUnit::Kilometers),
            ("M", DistanceUnit::Miles),
            ("N", DistanceUnit::NauticalMiles),
        ];
        for (letter, unit) in distances {
            let exif = exif_with(&[
                (Tag::GPS_DEST_DISTANCE_REF, Value::ascii(letter)),
                (
                    Tag::GPS_DEST_DISTANCE,
                    Value::Rational([Rational::new(3, 1)].into()),
                ),
            ]);
            assert_eq!(
                exif.gps().destination_distance(),
                Ok(Some(Distance { value: 3.0, unit })),
                "{letter}"
            );
        }
        // Without a reference, the spec's default: kilometers (per hour).
        let bare = exif_with(&[
            (
                Tag::GPS_SPEED,
                Value::Rational([Rational::new(5, 1)].into()),
            ),
            (
                Tag::GPS_DEST_DISTANCE,
                Value::Rational([Rational::new(7, 1)].into()),
            ),
            (Tag::GPS_DEST_DISTANCE_REF, Value::ascii("")),
        ]);
        let gps = bare.gps();
        assert_eq!(
            gps.speed(),
            Ok(Some(Speed {
                value: 5.0,
                unit: SpeedUnit::KilometersPerHour
            }))
        );
        assert_eq!(
            gps.destination_distance(),
            Ok(Some(Distance {
                value: 7.0,
                unit: DistanceUnit::Kilometers
            }))
        );
        // Exactly one letter: longer text is malformed, whatever it starts
        // with.
        for reference in ["knots", "Kn", "km"] {
            let exif = exif_with(&[
                (Tag::GPS_SPEED_REF, Value::ascii(reference)),
                (
                    Tag::GPS_SPEED,
                    Value::Rational([Rational::new(1, 1)].into()),
                ),
                (Tag::GPS_DEST_DISTANCE_REF, Value::ascii(reference)),
                (
                    Tag::GPS_DEST_DISTANCE,
                    Value::Rational([Rational::new(1, 1)].into()),
                ),
            ]);
            assert_eq!(exif.gps().speed(), Err(ValueError::Invalid), "{reference}");
            assert_eq!(
                exif.gps().destination_distance(),
                Err(ValueError::Invalid),
                "{reference}"
            );
        }
        // A reference that is not text is the wrong type, not the default.
        let byte = exif_with(&[
            (Tag::GPS_SPEED_REF, Value::Byte(b"K".into())),
            (
                Tag::GPS_SPEED,
                Value::Rational([Rational::new(1, 1)].into()),
            ),
        ]);
        assert!(matches!(
            byte.gps().speed(),
            Err(ValueError::WrongType { .. })
        ));
        // A reference alone is no value.
        let reference_only = exif_with(&[(Tag::GPS_SPEED_REF, Value::ascii("X"))]);
        assert_eq!(reference_only.gps().speed(), Ok(None));
        // Malformed: an undefined unit, a zero denominator, two values.
        let malformed = [
            (
                Value::ascii("X"),
                Value::Rational([Rational::new(1, 1)].into()),
            ),
            (
                Value::ascii("K"),
                Value::Rational([Rational::new(1, 0)].into()),
            ),
        ];
        for (reference, speed) in malformed {
            let exif = exif_with(&[(Tag::GPS_SPEED_REF, reference), (Tag::GPS_SPEED, speed)]);
            assert_eq!(exif.gps().speed(), Err(ValueError::Invalid));
        }
        let two = exif_with(&[(
            Tag::GPS_DEST_DISTANCE,
            Value::Rational([Rational::new(1, 1), Rational::new(2, 1)].into()),
        )]);
        assert_eq!(
            two.gps().destination_distance(),
            Err(ValueError::WrongCount { found: 2 })
        );
    }

    #[test]
    fn directions_take_their_north() {
        type Getter = fn(Gps<'_>) -> Result<Option<Direction>, ValueError>;
        let getters: [(Tag, Tag, Getter); 3] = [
            (Tag::GPS_TRACK, Tag::GPS_TRACK_REF, |g| g.track()),
            (Tag::GPS_IMG_DIRECTION, Tag::GPS_IMG_DIRECTION_REF, |g| {
                g.image_direction()
            }),
            (Tag::GPS_DEST_BEARING, Tag::GPS_DEST_BEARING_REF, |g| {
                g.destination_bearing()
            }),
        ];
        for (tag, reference, get) in getters {
            let with = |letter: Option<&str>, value: Rational| {
                let mut values = vec![(tag, Value::Rational([value].into()))];
                values.extend(letter.map(|l| (reference, Value::ascii(l))));
                exif_with(&values)
            };
            let direction = |degrees, reference| Ok(Some(Direction { degrees, reference }));
            let half = Rational::new(1801, 10);
            assert_eq!(
                get(with(Some("T"), half).gps()),
                direction(180.1, NorthReference::True)
            );
            assert_eq!(
                get(with(Some("M"), half).gps()),
                direction(180.1, NorthReference::Magnetic)
            );
            // Missing or empty: true north, the spec's default.
            assert_eq!(
                get(with(None, half).gps()),
                direction(180.1, NorthReference::True)
            );
            assert_eq!(
                get(with(Some(""), half).gps()),
                direction(180.1, NorthReference::True)
            );
            assert_eq!(get(with(Some("X"), half).gps()), Err(ValueError::Invalid));
            assert_eq!(
                get(with(Some("True"), half).gps()),
                Err(ValueError::Invalid)
            );
            let byte = exif_with(&[
                (tag, Value::Rational([half].into())),
                (reference, Value::Byte(b"T".into())),
            ]);
            assert!(matches!(get(byte.gps()), Err(ValueError::WrongType { .. })));
            assert_eq!(
                get(with(Some("T"), Rational::new(0, 0)).gps()),
                Err(ValueError::Invalid)
            );
            assert_eq!(get(Exif::new().gps()), Ok(None));
        }
    }

    #[test]
    fn status_measure_mode_and_differential() {
        let exif = exif_with(&[
            (Tag::GPS_STATUS, Value::ascii("A")),
            (Tag::GPS_MEASURE_MODE, Value::ascii("3")),
            (Tag::GPS_DIFFERENTIAL, Value::Short([1].into())),
        ]);
        let gps = exif.gps();
        assert_eq!(gps.status(), Ok(Some(GpsStatus::InProgress)));
        assert_eq!(
            gps.measure_mode(),
            Ok(Some(GpsMeasureMode::ThreeDimensional))
        );
        assert_eq!(gps.differential(), Ok(Some(GpsDifferential::Corrected)));

        let other = exif_with(&[
            (Tag::GPS_STATUS, Value::ascii("V")),
            (Tag::GPS_MEASURE_MODE, Value::ascii("2")),
            (Tag::GPS_DIFFERENTIAL, Value::Short([0].into())),
        ]);
        let gps = other.gps();
        assert_eq!(gps.status(), Ok(Some(GpsStatus::Interrupted)));
        assert_eq!(gps.measure_mode(), Ok(Some(GpsMeasureMode::TwoDimensional)));
        assert_eq!(gps.differential(), Ok(Some(GpsDifferential::Uncorrected)));

        let none = Exif::new();
        assert_eq!(none.gps().status(), Ok(None));
        assert_eq!(none.gps().measure_mode(), Ok(None));
        assert_eq!(none.gps().differential(), Ok(None));
        let empty = exif_with(&[(Tag::GPS_STATUS, Value::ascii(""))]);
        assert_eq!(empty.gps().status(), Ok(None));

        // Reserved values are kept, as stored.
        let reserved = exif_with(&[
            (Tag::GPS_STATUS, Value::ascii("x")),
            (Tag::GPS_MEASURE_MODE, Value::ascii("4")),
            (Tag::GPS_DIFFERENTIAL, Value::Short([2].into())),
        ]);
        let gps = reserved.gps();
        assert_eq!(gps.status(), Ok(Some(GpsStatus::Other(b'x'))));
        assert_eq!(gps.measure_mode(), Ok(Some(GpsMeasureMode::Other(b'4'))));
        assert_eq!(gps.differential(), Ok(Some(GpsDifferential::Other(2))));
        // Letters match ignoring case.
        let lower = exif_with(&[(Tag::GPS_STATUS, Value::ascii("v"))]);
        assert_eq!(lower.gps().status(), Ok(Some(GpsStatus::Interrupted)));
        // More than one letter is malformed.
        let long = exif_with(&[
            (Tag::GPS_STATUS, Value::ascii("AV")),
            (Tag::GPS_MEASURE_MODE, Value::ascii("3D")),
        ]);
        assert_eq!(long.gps().status(), Err(ValueError::Invalid));
        assert_eq!(long.gps().measure_mode(), Err(ValueError::Invalid));
        let wrong_type = exif_with(&[
            (Tag::GPS_STATUS, Value::Byte(b"A".into())),
            (Tag::GPS_DIFFERENTIAL, Value::ascii("1")),
        ]);
        assert!(matches!(
            wrong_type.gps().status(),
            Err(ValueError::WrongType { .. })
        ));
        assert!(matches!(
            wrong_type.gps().differential(),
            Err(ValueError::WrongType { .. })
        ));
    }

    #[test]
    fn differential_is_set_and_shown_as_the_spec_names_it() {
        use alloc::string::ToString;

        let mut exif = Exif::new();
        exif.set_tag(Tag::GPS_DIFFERENTIAL, GpsDifferential::Corrected)
            .unwrap();
        let entry = exif.entry(Tag::GPS_DIFFERENTIAL).unwrap();
        assert_eq!(entry.value(), &Value::Short([1].into()));
        assert_eq!(
            entry.to_string(),
            "GPSDifferential: Differential correction applied"
        );
        // As for every tag with an enum, reserved values are refused.
        assert!(exif.set_tag(Tag::GPS_DIFFERENTIAL, 2u16).is_err());
        assert!(
            exif.set_tag(Tag::GPS_DIFFERENTIAL, GpsDifferential::Other(2))
                .is_err()
        );
    }
}
