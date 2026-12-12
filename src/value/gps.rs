//! Typed GPS access: coordinates in decimal degrees, altitude with its datum,
//! and the other measurements with the unit or reference their tags give.
//!
//! [`Exif::gps`] gives a [`Gps`] view of the GPS IFD: latitude and longitude
//! signed by hemisphere, the altitude with the surface it is measured from,
//! speed and distance with their units, directions with the north they are
//! measured from, and the receiver's status, measurement mode and differential
//! correction.
//!
//! [`Exif::gps`]: crate::Exif::gps

use crate::exif::Exif;
use crate::tag::{GpsDifferential, Tag, TagOf, Version};
use crate::value::{Rational, Value, ValueError};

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
            .unit_reference(
                Tag::GPS_SPEED_REF,
                &[
                    (b'K', SpeedUnit::KilometersPerHour),
                    (b'M', SpeedUnit::MilesPerHour),
                    (b'N', SpeedUnit::Knots),
                ],
            )?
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
            .unit_reference(
                Tag::GPS_DEST_DISTANCE_REF,
                &[
                    (b'K', DistanceUnit::Kilometers),
                    (b'M', DistanceUnit::Miles),
                    (b'N', DistanceUnit::NauticalMiles),
                ],
            )?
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
        self.code(
            Tag::GPS_STATUS,
            &[
                (b'A', GpsStatus::InProgress),
                (b'V', GpsStatus::Interrupted),
            ],
            GpsStatus::Other,
        )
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
        self.code(
            Tag::GPS_MEASURE_MODE,
            &[
                (b'2', GpsMeasureMode::TwoDimensional),
                (b'3', GpsMeasureMode::ThreeDimensional),
            ],
            GpsMeasureMode::Other,
        )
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
                Some(value) => return Err(ValueError::WrongType { found: value.ty() }),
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
        let part = |r: &Rational| r.to_f64().ok_or(ValueError::Invalid);
        let degrees = part(d)? + part(m)? / 60.0 + part(s)? / 3600.0;
        let sign = self
            .reference(reference, &[(positive, 1.0), (negative, -1.0)])?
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
            .unit_reference(
                reference,
                &[
                    (b'T', NorthReference::True),
                    (b'M', NorthReference::Magnetic),
                ],
            )?
            .unwrap_or(NorthReference::True);
        Ok(Some(Direction { degrees, reference }))
    }

    /// A single rational tag as `f64`; [`ValueError::Invalid`] for a zero
    /// denominator.
    fn real(self, tag: Tag) -> Result<Option<f64>, ValueError> {
        self.exif
            .get(TagOf::<Rational>::new(tag))?
            .map(|r| r.to_f64().ok_or(ValueError::Invalid))
            .transpose()
    }

    /// What a coordinate reference's first letter stands for, among
    /// `choices` (matched ignoring case). `None` if the tag is missing,
    /// empty or not text, so the caller applies its default;
    /// [`ValueError::Invalid`] for another letter.
    fn reference<T: Copy>(self, tag: Tag, choices: &[(u8, T)]) -> Result<Option<T>, ValueError> {
        match self.exif.entry(tag).and_then(|e| e.value().text_bytes()) {
            None | Some([]) => Ok(None),
            Some([letter, ..]) => pick(*letter, choices).map(Some).ok_or(ValueError::Invalid),
        }
    }

    /// What a unit or north reference stands for, among `choices`
    /// (matched ignoring case). `None` if the tag is missing or empty, so
    /// the caller applies the spec's default; [`ValueError::WrongType`] if
    /// it is not text, and [`ValueError::Invalid`] for more than one
    /// letter or another letter.
    fn unit_reference<T: Copy>(
        self,
        tag: Tag,
        choices: &[(u8, T)],
    ) -> Result<Option<T>, ValueError> {
        match self.letter(tag)? {
            None => Ok(None),
            Some(letter) => pick(letter, choices).map(Some).ok_or(ValueError::Invalid),
        }
    }

    /// What a one-letter text tag stands for, among `choices` (matched
    /// ignoring case), else `other` with the letter as stored; `None` if
    /// the tag is missing or empty.
    fn code<T: Copy>(
        self,
        tag: Tag,
        choices: &[(u8, T)],
        other: fn(u8) -> T,
    ) -> Result<Option<T>, ValueError> {
        Ok(self
            .letter(tag)?
            .map(|letter| pick(letter, choices).unwrap_or(other(letter))))
    }

    /// The one letter of a text tag: `None` if the tag is missing or
    /// empty, [`ValueError::WrongType`] if it is not text, and
    /// [`ValueError::Invalid`] for more than one letter.
    fn letter(self, tag: Tag) -> Result<Option<u8>, ValueError> {
        let Some(entry) = self.exif.entry(tag) else {
            return Ok(None);
        };
        let value = entry.value();
        match value.text_bytes() {
            None => Err(ValueError::WrongType { found: value.ty() }),
            Some([]) => Ok(None),
            Some(&[letter]) => Ok(Some(letter)),
            Some(_) => Err(ValueError::Invalid),
        }
    }
}

/// Setters mirroring [`Gps`]'s getters, as [`Exif::set_date_time`] mirrors
/// [`Exif::date_time`]. Each writes IFD0's GPS IFD, where [`Exif::gps`]
/// reads, and writes a value with its reference (hemisphere, unit or
/// north), so the two always agree. `None` removes the value and its
/// reference from that IFD; other images' GPS IFDs keep theirs. Setting a
/// value adds the `GPSVersionID` the spec requires if the GPS IFD has none
/// (2.4.0.0 from Exif 3.0, 2.3.0.0 before); one already there stays. Every
/// value is checked before anything is written, so one refused changes
/// nothing.
impl Exif {
    /// Sets the latitude and longitude, in decimal degrees: negative for
    /// south and west.
    ///
    /// Writes `GPSLatitude` and `GPSLongitude` as degrees, minutes and
    /// seconds (to a ten-thousandth of a second, about 3 mm), and
    /// `GPSLatitudeRef` and `GPSLongitudeRef` as `N` or `S`, `E` or `W`.
    ///
    /// ```
    /// use exifkit::Exif;
    ///
    /// let mut exif = Exif::new();
    /// exif.set_coordinates(Some((-33.8651, 151.2008)))?;
    /// let (lat, lon) = exif.gps().coordinates()?.unwrap();
    /// assert!((lat - -33.8651).abs() < 1e-7 && (lon - 151.2008).abs() < 1e-7);
    /// // Out of range: nothing is written.
    /// assert!(exif.set_coordinates(Some((91.0, 0.0))).is_err());
    /// exif.set_coordinates(None)?;
    /// assert_eq!(exif.gps().coordinates()?, None);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for a latitude outside ±90 or a longitude
    /// outside ±180, or one that is not finite.
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_coordinates(&mut self, coordinates: Option<(f64, f64)>) -> crate::Result<()> {
        self.set_coordinate_tags(
            [
                Tag::GPS_LATITUDE,
                Tag::GPS_LATITUDE_REF,
                Tag::GPS_LONGITUDE,
                Tag::GPS_LONGITUDE_REF,
            ],
            coordinates,
        )
    }

    /// Sets the latitude and longitude of the destination point, as
    /// [`Exif::set_coordinates`] sets the image's.
    ///
    /// Writes `GPSDestLatitude`, `GPSDestLongitude` and their references.
    ///
    /// # Errors
    ///
    /// As [`Exif::set_coordinates`].
    pub fn set_destination_coordinates(
        &mut self,
        coordinates: Option<(f64, f64)>,
    ) -> crate::Result<()> {
        self.set_coordinate_tags(
            [
                Tag::GPS_DEST_LATITUDE,
                Tag::GPS_DEST_LATITUDE_REF,
                Tag::GPS_DEST_LONGITUDE,
                Tag::GPS_DEST_LONGITUDE_REF,
            ],
            coordinates,
        )
    }

    /// Sets the altitude, with the surface it is measured from.
    ///
    /// Writes `GPSAltitude` (the distance from the datum) and the
    /// `GPSAltitudeRef` that means the datum and side under the model's
    /// Exif version, as [`Gps::altitude`] reads it: 2 or 3 for sea level
    /// since Exif 3.0, 0 or 1 before. An ellipsoidal height (0 or 1) only
    /// 3.0 can express, so setting one raises `ExifVersion` to `"0300"`,
    /// as [`Exif::set`] does for a 3.0 value, rewriting the references
    /// written before.
    ///
    /// ```
    /// use exifkit::Exif;
    /// use exifkit::value::{Altitude, AltitudeDatum};
    ///
    /// let mut exif = Exif::new();
    /// let altitude = Altitude { meters: -12.5, datum: AltitudeDatum::Ellipsoid };
    /// exif.set_altitude(Some(altitude))?;
    /// assert_eq!(exif.gps().altitude()?, Some(altitude));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for a distance that is not finite, or does
    /// not fit a RATIONAL.
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_altitude(&mut self, altitude: Option<Altitude>) -> crate::Result<()> {
        let tags = [Tag::GPS_ALTITUDE, Tag::GPS_ALTITUDE_REF];
        let Some(Altitude { meters, datum }) = altitude else {
            return self.set_gps_tags(tags, None);
        };
        let distance = rational_of(meters.abs()).ok_or(out_of_range(Tag::GPS_ALTITUDE))?;
        if datum == AltitudeDatum::Ellipsoid {
            self.raise_to_version_3();
        }
        let below = u8::from(meters < 0.0);
        let reference = match datum {
            AltitudeDatum::Ellipsoid => below,
            AltitudeDatum::SeaLevel if self.is_version_3() => below + 2,
            AltitudeDatum::SeaLevel => below,
        };
        self.set_gps_tags(
            tags,
            Some([
                Value::Rational(alloc::vec![distance]),
                Value::Byte(alloc::vec![reference]),
            ]),
        )
    }

    /// Sets the speed of the GPS receiver, in its unit.
    ///
    /// Writes `GPSSpeed` and `GPSSpeedRef` (`K`, `M` or `N`).
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for a speed that is negative, not finite, or
    /// does not fit a RATIONAL.
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_speed(&mut self, speed: Option<Speed>) -> crate::Result<()> {
        let values = speed
            .map(|Speed { value, unit }| {
                let letter = match unit {
                    SpeedUnit::KilometersPerHour => "K",
                    SpeedUnit::MilesPerHour => "M",
                    SpeedUnit::Knots => "N",
                };
                let value = rational_of(value).ok_or(out_of_range(Tag::GPS_SPEED))?;
                Ok::<_, crate::Error>([Value::Rational(alloc::vec![value]), Value::ascii(letter)])
            })
            .transpose()?;
        self.set_gps_tags([Tag::GPS_SPEED, Tag::GPS_SPEED_REF], values)
    }

    /// Sets the direction the GPS receiver moves in, with the north it is
    /// measured from.
    ///
    /// Writes `GPSTrack` and `GPSTrackRef` (`T` or `M`).
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for degrees outside 0 to 360 (360
    /// excluded), or not finite.
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_track(&mut self, track: Option<Direction>) -> crate::Result<()> {
        self.set_direction([Tag::GPS_TRACK, Tag::GPS_TRACK_REF], track)
    }

    /// Sets the direction the image was captured in, with the north it is
    /// measured from.
    ///
    /// Writes `GPSImgDirection` and `GPSImgDirectionRef`.
    ///
    /// # Errors
    ///
    /// As [`Exif::set_track`].
    pub fn set_image_direction(&mut self, direction: Option<Direction>) -> crate::Result<()> {
        self.set_direction(
            [Tag::GPS_IMG_DIRECTION, Tag::GPS_IMG_DIRECTION_REF],
            direction,
        )
    }

    /// Sets the bearing to the destination point, with the north it is
    /// measured from.
    ///
    /// Writes `GPSDestBearing` and `GPSDestBearingRef`.
    ///
    /// # Errors
    ///
    /// As [`Exif::set_track`].
    pub fn set_destination_bearing(&mut self, bearing: Option<Direction>) -> crate::Result<()> {
        self.set_direction([Tag::GPS_DEST_BEARING, Tag::GPS_DEST_BEARING_REF], bearing)
    }

    /// Sets the distance to the destination point, in its unit.
    ///
    /// Writes `GPSDestDistance` and `GPSDestDistanceRef` (`K`, `M` or `N`).
    ///
    /// # Errors
    ///
    /// As [`Exif::set_speed`].
    pub fn set_destination_distance(&mut self, distance: Option<Distance>) -> crate::Result<()> {
        let values = distance
            .map(|Distance { value, unit }| {
                let letter = match unit {
                    DistanceUnit::Kilometers => "K",
                    DistanceUnit::Miles => "M",
                    DistanceUnit::NauticalMiles => "N",
                };
                let value = rational_of(value).ok_or(out_of_range(Tag::GPS_DEST_DISTANCE))?;
                Ok::<_, crate::Error>([Value::Rational(alloc::vec![value]), Value::ascii(letter)])
            })
            .transpose()?;
        self.set_gps_tags([Tag::GPS_DEST_DISTANCE, Tag::GPS_DEST_DISTANCE_REF], values)
    }

    /// Sets the status of the GPS receiver: `GPSStatus`, `A` or `V`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for [`GpsStatus::Other`]: a letter the spec
    /// reserves, which [`Exif::set`] refuses as it refuses any reserved
    /// value.
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_status(&mut self, status: Option<GpsStatus>) -> crate::Result<()> {
        let values = status
            .map(|status| match status {
                GpsStatus::InProgress => Ok([Value::ascii("A")]),
                GpsStatus::Interrupted => Ok([Value::ascii("V")]),
                GpsStatus::Other(_) => Err(out_of_range(Tag::GPS_STATUS)),
            })
            .transpose()?;
        self.set_gps_tags([Tag::GPS_STATUS], values)
    }

    /// Sets the GPS measurement mode: `GPSMeasureMode`, `2` or `3`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for [`GpsMeasureMode::Other`], as
    /// [`Exif::set_status`].
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_measure_mode(&mut self, mode: Option<GpsMeasureMode>) -> crate::Result<()> {
        let values = mode
            .map(|mode| match mode {
                GpsMeasureMode::TwoDimensional => Ok([Value::ascii("2")]),
                GpsMeasureMode::ThreeDimensional => Ok([Value::ascii("3")]),
                GpsMeasureMode::Other(_) => Err(out_of_range(Tag::GPS_MEASURE_MODE)),
            })
            .transpose()?;
        self.set_gps_tags([Tag::GPS_MEASURE_MODE], values)
    }

    /// Sets whether differential correction was applied:
    /// `GPSDifferential`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for [`GpsDifferential::Other`], as
    /// [`Exif::set_status`].
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_differential(&mut self, differential: Option<GpsDifferential>) -> crate::Result<()> {
        let values = differential
            .map(|differential| Self::checked(self.context(), Tag::GPS_DIFFERENTIAL, differential))
            .transpose()?
            .map(|value| [value]);
        self.set_gps_tags([Tag::GPS_DIFFERENTIAL], values)
    }

    /// Sets a pair of coordinates: `tags` are the latitude, its reference,
    /// the longitude and its reference.
    fn set_coordinate_tags(
        &mut self,
        tags: [Tag; 4],
        coordinates: Option<(f64, f64)>,
    ) -> crate::Result<()> {
        let [latitude, _, longitude, _] = tags;
        let values = coordinates
            .map(|(lat, lon)| {
                let north = dms(lat, 90.0).ok_or(out_of_range(latitude))?;
                let east = dms(lon, 180.0).ok_or(out_of_range(longitude))?;
                Ok::<_, crate::Error>([
                    Value::Rational(north.to_vec()),
                    Value::ascii(if lat < 0.0 { "S" } else { "N" }),
                    Value::Rational(east.to_vec()),
                    Value::ascii(if lon < 0.0 { "W" } else { "E" }),
                ])
            })
            .transpose()?;
        self.set_gps_tags(tags, values)
    }

    /// Sets a direction: `tags` are its degrees and its north reference.
    fn set_direction(&mut self, tags: [Tag; 2], direction: Option<Direction>) -> crate::Result<()> {
        let [tag, _] = tags;
        let values = direction
            .map(|Direction { degrees, reference }| {
                let letter = match reference {
                    NorthReference::True => "T",
                    NorthReference::Magnetic => "M",
                };
                if !(0.0..360.0).contains(&degrees) {
                    return Err(out_of_range(tag));
                }
                // Rounded up to 360, a direction just short of it is north.
                let degrees = rational_of(degrees)
                    .filter(|r| r.to_f64().is_some_and(|d| d < 360.0))
                    .unwrap_or(Rational::new(0, 1));
                Ok([Value::Rational(alloc::vec![degrees]), Value::ascii(letter)])
            })
            .transpose()?;
        self.set_gps_tags(tags, values)
    }

    /// Sets `tags` to `values` in IFD0's GPS IFD, or removes them all from
    /// it for `None`. The values are built for their tags, so setting them
    /// fails only as a bug would.
    fn set_gps_tags<const N: usize>(
        &mut self,
        tags: [Tag; N],
        values: Option<[Value; N]>,
    ) -> crate::Result<()> {
        let Some(values) = values else {
            for tag in tags {
                self.remove_in(crate::ifd::IfdKind::GPS, tag);
            }
            return Ok(());
        };
        for (tag, value) in tags.into_iter().zip(values) {
            self.set_tag(tag, value)?;
        }
        // The spec requires `GPSVersionID` in every GPS IFD (4.6.7.1.1):
        // 2.4.0.0, the version that defines `GPSAltitudeRef` 0 and 1 as
        // ellipsoidal height (Exif 3.0 on), and 2.3.0.0 under an older
        // model, whose 0 and 1 mean sea level, as Exif 2.3x's did.
        let gps = crate::ifd::IfdKind::GPS;
        if self
            .ifd(gps)
            .is_some_and(|ifd| ifd.entry(Tag::GPS_VERSION_ID).is_none())
        {
            let minor = if self.is_version_3() { 4 } else { 3 };
            self.ifd_mut(gps).insert(crate::ifd::Entry::new(
                Tag::GPS_VERSION_ID,
                Value::Byte(alloc::vec![2, minor, 0, 0]),
            ))?;
        }
        Ok(())
    }
}

/// The error for a value a GPS setter refuses for `tag`.
const fn out_of_range(tag: Tag) -> crate::Error {
    crate::Error::InvalidValue {
        tag,
        error: ValueError::OutOfRange,
    }
}

/// `x` as an unsigned rational, to a millionth where the numerator fits a
/// LONG, and to fewer decimals for larger values, reduced by the powers of
/// ten numerator and denominator share. `None` for a negative or non-finite
/// `x`, or one past `u32::MAX`.
fn rational_of(x: f64) -> Option<Rational> {
    if !(x.is_finite() && x >= 0.0) {
        return None;
    }
    let mut den = 1_000_000u32;
    let mut num = loop {
        let scaled = libm::round(x * f64::from(den));
        if scaled <= f64::from(u32::MAX) {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "finite, non-negative and at most u32::MAX"
            )]
            break scaled as u32;
        }
        if den == 1 {
            return None;
        }
        den /= 10;
    };
    while den > 1 && num % 10 == 0 {
        num /= 10;
        den /= 10;
    }
    Some(Rational::new(num, den))
}

/// `degrees`' magnitude as degrees, minutes and seconds, the seconds to a
/// ten-thousandth; `None` if it is not finite or past `max`.
fn dms(degrees: f64, max: f64) -> Option<[Rational; 3]> {
    /// Ten-thousandths in a second.
    const PER_SECOND: u64 = 10_000;
    if !(degrees.is_finite() && degrees.abs() <= max) {
        return None;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "finite, non-negative and at most 180 degrees in ten-thousandths of a second"
    )]
    let total = libm::round(degrees.abs() * 3600.0 * PER_SECOND as f64) as u64;
    let whole = |n: u64| u32::try_from(n).ok();
    let d = whole(total / (3600 * PER_SECOND))?;
    let rest = total % (3600 * PER_SECOND);
    let m = whole(rest / (60 * PER_SECOND))?;
    let s = rest % (60 * PER_SECOND);
    // Reduced as `rational_of` reduces.
    let (mut num, mut den) = (whole(s)?, whole(PER_SECOND)?);
    while den > 1 && num % 10 == 0 {
        num /= 10;
        den /= 10;
    }
    Some([
        Rational::new(d, 1),
        Rational::new(m, 1),
        Rational::new(num, den),
    ])
}

/// The choice `letter` names, ignoring case.
fn pick<T: Copy>(letter: u8, choices: &[(u8, T)]) -> Option<T> {
    choices
        .iter()
        .find(|(choice, _)| choice.eq_ignore_ascii_case(&letter))
        .map(|&(_, value)| value)
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;
    use crate::ifd::Entry;
    use crate::test_util::internal::exif_with;

    fn r(num: u32, den: u32) -> Rational {
        Rational::new(num, den)
    }

    #[test]
    fn coordinates() {
        let exif = exif_with(&[
            (Tag::GPS_LATITUDE_REF, Value::ascii("S")),
            (
                Tag::GPS_LATITUDE,
                Value::Rational(vec![r(33, 1), r(51, 1), r(5442, 100)]),
            ),
            (Tag::GPS_LONGITUDE_REF, Value::ascii("E")),
            (
                Tag::GPS_LONGITUDE,
                Value::Rational(vec![r(151, 1), r(12, 1), r(3, 1)]),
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
            Value::Rational(vec![r(1, 0), r(0, 1), r(0, 1)]),
        )]);
        assert_eq!(zero_den.gps().latitude(), Err(ValueError::Invalid));
        let two = exif_with(&[(Tag::GPS_LATITUDE, Value::Rational(vec![r(1, 1), r(0, 1)]))]);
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
                (Tag::EXIF_VERSION, Value::Undefined(version.to_vec())),
                (Tag::GPS_ALTITUDE_REF, Value::Byte(vec![reference])),
                (Tag::GPS_ALTITUDE, Value::Rational(vec![r(125, 2)])),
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
            (Tag::GPS_ALTITUDE, Value::Rational(vec![r(10, 1)])),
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
                Value::Rational(vec![r(33, 1), r(30, 1), r(0, 1)]),
            ),
            (Tag::GPS_DEST_LONGITUDE_REF, Value::ascii("W")),
            (
                Tag::GPS_DEST_LONGITUDE,
                Value::Rational(vec![r(70, 1), r(3, 2), r(0, 1)]),
            ),
        ]);
        let gps = exif.gps();
        assert_eq!(gps.destination_coordinates(), Ok(Some((-33.5, -70.025))));
        // The main coordinates are separate tags.
        assert_eq!(gps.coordinates(), Ok(None));
        // A missing reference is north or east; another letter fails.
        let unsigned = exif_with(&[(
            Tag::GPS_DEST_LATITUDE,
            Value::Rational(vec![r(10, 1), r(0, 1), r(0, 1)]),
        )]);
        assert_eq!(unsigned.gps().destination_latitude(), Ok(Some(10.0)));
        // Coordinate references stay lenient: the first letter counts, and
        // an empty or non-text one is the default.
        for reference in [Value::ascii("South"), Value::ascii("s")] {
            let exif = exif_with(&[
                (Tag::GPS_DEST_LATITUDE_REF, reference),
                (
                    Tag::GPS_DEST_LATITUDE,
                    Value::Rational(vec![r(10, 1), r(0, 1), r(0, 1)]),
                ),
            ]);
            assert_eq!(exif.gps().destination_latitude(), Ok(Some(-10.0)));
        }
        for reference in [Value::ascii(""), Value::Byte(vec![b'S'])] {
            let exif = exif_with(&[
                (Tag::GPS_LATITUDE_REF, reference),
                (
                    Tag::GPS_LATITUDE,
                    Value::Rational(vec![r(10, 1), r(0, 1), r(0, 1)]),
                ),
            ]);
            assert_eq!(exif.gps().latitude(), Ok(Some(10.0)));
        }
        let bad = exif_with(&[
            (Tag::GPS_DEST_LONGITUDE_REF, Value::ascii("N")),
            (
                Tag::GPS_DEST_LONGITUDE,
                Value::Rational(vec![r(10, 1), r(0, 1), r(0, 1)]),
            ),
        ]);
        assert_eq!(bad.gps().destination_longitude(), Err(ValueError::Invalid));
        let two = exif_with(&[(
            Tag::GPS_DEST_LATITUDE,
            Value::Rational(vec![r(1, 1), r(0, 1)]),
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
                (Tag::GPS_SPEED, Value::Rational(vec![r(25, 2)])),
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
                (Tag::GPS_DEST_DISTANCE, Value::Rational(vec![r(3, 1)])),
            ]);
            assert_eq!(
                exif.gps().destination_distance(),
                Ok(Some(Distance { value: 3.0, unit })),
                "{letter}"
            );
        }
        // Without a reference, the spec's default: kilometers (per hour).
        let bare = exif_with(&[
            (Tag::GPS_SPEED, Value::Rational(vec![r(5, 1)])),
            (Tag::GPS_DEST_DISTANCE, Value::Rational(vec![r(7, 1)])),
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
                (Tag::GPS_SPEED, Value::Rational(vec![r(1, 1)])),
                (Tag::GPS_DEST_DISTANCE_REF, Value::ascii(reference)),
                (Tag::GPS_DEST_DISTANCE, Value::Rational(vec![r(1, 1)])),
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
            (Tag::GPS_SPEED_REF, Value::Byte(vec![b'K'])),
            (Tag::GPS_SPEED, Value::Rational(vec![r(1, 1)])),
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
            (Value::ascii("X"), Value::Rational(vec![r(1, 1)])),
            (Value::ascii("K"), Value::Rational(vec![r(1, 0)])),
        ];
        for (reference, speed) in malformed {
            let exif = exif_with(&[(Tag::GPS_SPEED_REF, reference), (Tag::GPS_SPEED, speed)]);
            assert_eq!(exif.gps().speed(), Err(ValueError::Invalid));
        }
        let two = exif_with(&[(
            Tag::GPS_DEST_DISTANCE,
            Value::Rational(vec![r(1, 1), r(2, 1)]),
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
                let mut values = vec![(tag, Value::Rational(vec![value]))];
                values.extend(letter.map(|l| (reference, Value::ascii(l))));
                exif_with(&values)
            };
            let direction = |degrees, reference| Ok(Some(Direction { degrees, reference }));
            let half = r(1801, 10);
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
                (tag, Value::Rational(vec![half])),
                (reference, Value::Byte(vec![b'T'])),
            ]);
            assert!(matches!(get(byte.gps()), Err(ValueError::WrongType { .. })));
            assert_eq!(
                get(with(Some("T"), r(0, 0)).gps()),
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
            (Tag::GPS_DIFFERENTIAL, Value::Short(vec![1])),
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
            (Tag::GPS_DIFFERENTIAL, Value::Short(vec![0])),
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
            (Tag::GPS_DIFFERENTIAL, Value::Short(vec![2])),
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
            (Tag::GPS_STATUS, Value::Byte(vec![b'A'])),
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
        assert_eq!(entry.value(), &Value::Short(vec![1]));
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

    #[test]
    fn setters_read_back_through_the_getters() {
        let mut exif = Exif::new();
        exif.set_coordinates(Some((-33.8651, 151.2008))).unwrap();
        exif.set_destination_coordinates(Some((51.5, -0.1275)))
            .unwrap();
        let speed = Speed {
            value: 12.5,
            unit: SpeedUnit::Knots,
        };
        exif.set_speed(Some(speed)).unwrap();
        let direction = |degrees, reference| Direction { degrees, reference };
        exif.set_track(Some(direction(90.25, NorthReference::Magnetic)))
            .unwrap();
        exif.set_image_direction(Some(direction(359.99, NorthReference::True)))
            .unwrap();
        exif.set_destination_bearing(Some(direction(0.0, NorthReference::True)))
            .unwrap();
        let distance = Distance {
            value: 3.75,
            unit: DistanceUnit::Miles,
        };
        exif.set_destination_distance(Some(distance)).unwrap();
        exif.set_status(Some(GpsStatus::Interrupted)).unwrap();
        exif.set_measure_mode(Some(GpsMeasureMode::ThreeDimensional))
            .unwrap();
        exif.set_differential(Some(GpsDifferential::Corrected))
            .unwrap();

        let gps = exif.gps();
        let (lat, lon) = gps.coordinates().unwrap().unwrap();
        assert!((lat - -33.8651).abs() < 1e-7, "{lat}");
        assert!((lon - 151.2008).abs() < 1e-7, "{lon}");
        let (lat, lon) = gps.destination_coordinates().unwrap().unwrap();
        assert!((lat - 51.5).abs() < 1e-7 && (lon - -0.1275).abs() < 1e-7);
        assert_eq!(gps.speed(), Ok(Some(speed)));
        assert_eq!(
            gps.track(),
            Ok(Some(direction(90.25, NorthReference::Magnetic)))
        );
        assert_eq!(
            gps.image_direction(),
            Ok(Some(direction(359.99, NorthReference::True)))
        );
        assert_eq!(
            gps.destination_bearing(),
            Ok(Some(direction(0.0, NorthReference::True)))
        );
        assert_eq!(gps.destination_distance(), Ok(Some(distance)));
        assert_eq!(gps.status(), Ok(Some(GpsStatus::Interrupted)));
        assert_eq!(
            gps.measure_mode(),
            Ok(Some(GpsMeasureMode::ThreeDimensional))
        );
        assert_eq!(gps.differential(), Ok(Some(GpsDifferential::Corrected)));
        // As stored: degrees and minutes whole, the seconds reduced, the
        // references as one-letter ASCII.
        let value = |tag| exif.entry(tag).map(|e| e.value().clone());
        assert_eq!(
            value(Tag::GPS_LATITUDE),
            Some(Value::Rational(vec![r(33, 1), r(51, 1), r(5436, 100)]))
        );
        assert_eq!(value(Tag::GPS_LATITUDE_REF), Some(Value::ascii("S")));
        assert_eq!(value(Tag::GPS_LONGITUDE_REF), Some(Value::ascii("E")));
        assert_eq!(
            value(Tag::GPS_SPEED),
            Some(Value::Rational(vec![r(125, 10)]))
        );
        assert_eq!(value(Tag::GPS_SPEED_REF), Some(Value::ascii("N")));
        // Everything went in IFD0's GPS IFD.
        assert!(
            exif.ifds()
                .iter()
                .all(|ifd| matches!(ifd.kind(), crate::ifd::IfdKind::GPS))
        );
    }

    #[test]
    fn none_removes_a_value_with_its_reference() {
        use crate::ifd::{IfdKind, Owner};
        let mut exif = Exif::new();
        exif.set_coordinates(Some((1.0, 2.0))).unwrap();
        exif.set_speed(Some(Speed {
            value: 1.0,
            unit: SpeedUnit::Knots,
        }))
        .unwrap();
        exif.set_status(Some(GpsStatus::InProgress)).unwrap();
        // Another image's GPS IFD keeps its own.
        let page = IfdKind::Gps(Owner::Chain(2));
        exif.ifd_mut(page)
            .insert(Entry::new(Tag::GPS_SPEED_REF, Value::ascii("K")))
            .unwrap();
        exif.set_coordinates(None).unwrap();
        exif.set_speed(None).unwrap();
        exif.set_status(None).unwrap();
        let gps = exif.ifd(IfdKind::GPS).unwrap();
        let tags: Vec<_> = gps.entries().iter().map(Entry::tag).collect();
        assert_eq!(tags, [Tag::GPS_VERSION_ID]);
        assert!(exif.ifd(page).unwrap().entry(Tag::GPS_SPEED_REF).is_some());
        // Removing from a model without a GPS IFD makes none.
        let mut empty = Exif::new();
        empty.set_altitude(None).unwrap();
        assert!(empty.ifds().is_empty());
    }

    #[test]
    fn out_of_range_values_change_nothing() {
        use crate::Error;
        let mut exif = Exif::new();
        exif.set_coordinates(Some((10.0, 20.0))).unwrap();
        let before = exif.clone();
        let refused = |result: crate::Result<()>, tag| {
            assert!(
                matches!(result, Err(Error::InvalidValue { tag: t, error: ValueError::OutOfRange }) if t == tag),
                "{tag:?}"
            );
        };
        refused(exif.set_coordinates(Some((90.5, 0.0))), Tag::GPS_LATITUDE);
        refused(
            exif.set_coordinates(Some((0.0, -180.5))),
            Tag::GPS_LONGITUDE,
        );
        refused(
            exif.set_coordinates(Some((f64::NAN, 0.0))),
            Tag::GPS_LATITUDE,
        );
        refused(
            exif.set_destination_coordinates(Some((0.0, f64::INFINITY))),
            Tag::GPS_DEST_LONGITUDE,
        );
        let altitude = |meters| Altitude {
            meters,
            datum: AltitudeDatum::Ellipsoid,
        };
        refused(
            exif.set_altitude(Some(altitude(f64::NAN))),
            Tag::GPS_ALTITUDE,
        );
        refused(exif.set_altitude(Some(altitude(1e10))), Tag::GPS_ALTITUDE);
        let speed = |value| Speed {
            value,
            unit: SpeedUnit::Knots,
        };
        refused(exif.set_speed(Some(speed(-1.0))), Tag::GPS_SPEED);
        let direction = |degrees| Direction {
            degrees,
            reference: NorthReference::True,
        };
        refused(exif.set_track(Some(direction(360.0))), Tag::GPS_TRACK);
        refused(
            exif.set_image_direction(Some(direction(-0.5))),
            Tag::GPS_IMG_DIRECTION,
        );
        refused(
            exif.set_destination_distance(Some(Distance {
                value: f64::INFINITY,
                unit: DistanceUnit::Kilometers,
            })),
            Tag::GPS_DEST_DISTANCE,
        );
        refused(
            exif.set_status(Some(GpsStatus::Other(b'X'))),
            Tag::GPS_STATUS,
        );
        refused(
            exif.set_measure_mode(Some(GpsMeasureMode::Other(b'4'))),
            Tag::GPS_MEASURE_MODE,
        );
        assert!(matches!(
            exif.set_differential(Some(GpsDifferential::Other(2))),
            Err(Error::InvalidValue { .. })
        ));
        // A refused ellipsoidal height did not raise the version either.
        assert_eq!(exif, before);
    }

    #[test]
    fn a_setter_adds_the_gps_version_the_spec_requires() {
        let version = |exif: &Exif| exif.get(crate::tag::GPS_VERSION_ID).unwrap();
        let mut exif = Exif::new();
        exif.set_coordinates(Some((48.0, 11.0))).unwrap();
        assert_eq!(version(&exif), Some([2, 3, 0, 0]));
        // An ellipsoidal height raises the model to 3.0 first.
        let mut exif = Exif::new();
        exif.set_altitude(Some(Altitude {
            meters: 1.0,
            datum: AltitudeDatum::Ellipsoid,
        }))
        .unwrap();
        assert_eq!(version(&exif), Some([2, 4, 0, 0]));
        // One already there stays; removing a value adds none.
        let mut exif = Exif::new();
        exif.set_tag(Tag::GPS_VERSION_ID, [2u8, 2, 0, 0]).unwrap();
        exif.set_speed(Some(Speed {
            value: 1.0,
            unit: SpeedUnit::Knots,
        }))
        .unwrap();
        assert_eq!(version(&exif), Some([2, 2, 0, 0]));
        let mut exif = Exif::new();
        exif.ifd_mut(crate::ifd::IfdKind::GPS);
        exif.set_speed(None).unwrap();
        assert_eq!(version(&exif), None);
    }

    #[test]
    fn rounding_carries_and_stays_in_range() {
        // Just short of a whole minute and of a whole degree: the seconds
        // round up into them, never to 60.
        let dms = |deg| dms(deg, 180.0).unwrap();
        assert_eq!(dms(10.0 + 59.99999999 / 60.0), [r(11, 1), r(0, 1), r(0, 1)]);
        assert_eq!(dms(179.999999999), [r(180, 1), r(0, 1), r(0, 1)]);
        assert_eq!(rational_of(0.1), Some(r(1, 10)));
        assert_eq!(rational_of(5000.0), Some(r(5000, 1)));
        // Past a millionth's room in a LONG: fewer decimals.
        assert_eq!(rational_of(123_456.789), Some(r(123_456_789, 1000)));
        assert_eq!(rational_of(4_294_967_295.0), Some(r(u32::MAX, 1)));
        assert_eq!(rational_of(4_294_967_296.0), None);
        // A direction that rounds up to 360 is north.
        let mut exif = Exif::new();
        exif.set_track(Some(Direction {
            degrees: 359.999_999_9,
            reference: NorthReference::True,
        }))
        .unwrap();
        assert_eq!(
            exif.entry(Tag::GPS_TRACK).map(|e| e.value().clone()),
            Some(Value::Rational(vec![r(0, 1)]))
        );
    }

    #[test]
    fn altitude_reference_follows_the_version() {
        let sea = |meters| Altitude {
            meters,
            datum: AltitudeDatum::SeaLevel,
        };
        let ellipsoid = |meters| Altitude {
            meters,
            datum: AltitudeDatum::Ellipsoid,
        };
        let reference = |exif: &Exif| exif.entry(Tag::GPS_ALTITUDE_REF).map(|e| e.value().clone());
        // No version: sea level is 0 or 1, as before 3.0.
        let mut exif = Exif::new();
        exif.set_altitude(Some(sea(-4.5))).unwrap();
        assert_eq!(reference(&exif), Some(Value::Byte(vec![1])));
        assert_eq!(exif.gps().altitude(), Ok(Some(sea(-4.5))));
        assert_eq!(exif.exif_version(), None);
        // 3.0: sea level is 2 or 3.
        let mut exif = Exif::new();
        exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0300".to_vec()))
            .unwrap();
        exif.set_altitude(Some(sea(4.5))).unwrap();
        assert_eq!(reference(&exif), Some(Value::Byte(vec![2])));
        assert_eq!(exif.gps().altitude(), Ok(Some(sea(4.5))));
        // An ellipsoidal height raises 2.32 to 3.0, and the page that
        // follows IFD0's version keeps its sea-level meaning.
        use crate::ifd::{IfdKind, Owner};
        let page = IfdKind::Gps(Owner::Chain(2));
        let mut exif = Exif::new();
        exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0232".to_vec()))
            .unwrap();
        exif.ifd_mut(IfdKind::Chain(2));
        let gps = exif.ifd_mut(page);
        gps.insert(Entry::new(Tag::GPS_ALTITUDE_REF, Value::Byte(vec![0])))
            .unwrap();
        gps.insert(Entry::new(
            Tag::GPS_ALTITUDE,
            Value::Rational(vec![r(7, 1)]),
        ))
        .unwrap();
        exif.set_altitude(Some(ellipsoid(-3.0))).unwrap();
        assert!(exif.is_version_3());
        assert_eq!(reference(&exif), Some(Value::Byte(vec![1])));
        assert_eq!(exif.gps().altitude(), Ok(Some(ellipsoid(-3.0))));
        assert_eq!(
            exif.ifd(page)
                .unwrap()
                .entry(Tag::GPS_ALTITUDE_REF)
                .map(Entry::value),
            Some(&Value::Byte(vec![2]))
        );
        // Sea level again, now under 3.0.
        exif.set_altitude(Some(sea(-3.0))).unwrap();
        assert_eq!(reference(&exif), Some(Value::Byte(vec![3])));
        exif.set_altitude(None).unwrap();
        assert_eq!(exif.gps().altitude(), Ok(None));
        assert_eq!(reference(&exif), None);
    }
}
