//! Writing GPS values: [`GpsMut`], which [`Exif::gps_mut`] gives.

use super::{
    Altitude, AltitudeDatum, DISTANCE_UNITS, Direction, Distance, GpsMeasureMode, GpsStatus,
    Letters, MEASURE_MODES, NORTH_REFERENCES, SPEED_UNITS, STATUSES, Speed,
};
use crate::error::Result;
use crate::exif::Exif;
use crate::ifd::{Entry, IfdKind};
use crate::tag::{GpsDifferential, Tag};
use crate::value::{Rational, Value, ValueError};

/// Writes the GPS values [`Gps`] reads. Get one with [`Exif::gps_mut`].
///
/// Each setter writes IFD0's GPS IFD, where [`Exif::gps`] reads, and
/// writes a value with its reference (hemisphere, unit or north), so the
/// two always agree. Each `remove_` method removes a value with its
/// reference, and [`GpsMut::clear`] the whole GPS IFD. Other images' GPS
/// IFDs are left alone.
///
/// A setter adds the `GPSVersionID` the spec requires if the GPS IFD has
/// none: 2.4.0.0 from Exif 3.0, 2.3.0.0 before. A value is checked before
/// anything is written, so one refused changes nothing.
///
/// ```
/// use exifkit::Exif;
/// use exifkit::value::{Altitude, Direction, Speed};
///
/// let mut exif = Exif::new();
/// let mut gps = exif.gps_mut();
/// gps.set_coordinates(51.5007, -0.1246)?;
/// gps.set_altitude(Altitude::sea_level(35.0))?;
/// gps.set_speed(Speed::knots(12.5))?;
/// gps.set_image_direction(Direction::magnetic(90.0))?;
///
/// let (lat, lon) = exif.gps().coordinates()?.unwrap();
/// assert!((lat - 51.5007).abs() < 1e-7 && (lon - -0.1246).abs() < 1e-7);
/// assert_eq!(exif.gps().altitude()?, Some(Altitude::sea_level(35.0)));
///
/// exif.gps_mut().remove_speed();
/// assert_eq!(exif.gps().speed()?, None);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// [`Gps`]: super::Gps
#[derive(Debug)]
pub struct GpsMut<'a> {
    exif: &'a mut Exif,
}

impl Exif {
    /// Returns a view that writes the GPS IFD; see [`GpsMut`].
    #[must_use]
    pub const fn gps_mut(&mut self) -> GpsMut<'_> {
        GpsMut { exif: self }
    }
}

impl GpsMut<'_> {
    /// Sets the latitude and longitude, in decimal degrees.
    ///
    /// Negative degrees are south and west.
    ///
    /// Writes `GPSLatitude` and `GPSLongitude` as degrees, minutes and
    /// seconds (to a ten-thousandth of a second, about 3 mm), and
    /// `GPSLatitudeRef` and `GPSLongitudeRef` as `N` or `S`, `E` or `W`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for a latitude outside ±90 or a longitude
    /// outside ±180, or one that is not finite.
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_coordinates(&mut self, latitude: f64, longitude: f64) -> Result<()> {
        let values = coordinate_values(COORDINATES, latitude, longitude)?;
        self.set(COORDINATES, values)
    }

    /// Removes the latitude and longitude, with their references.
    pub fn remove_coordinates(&mut self) {
        self.remove(COORDINATES);
    }

    /// Sets the latitude and longitude of the destination point.
    ///
    /// It writes `GPSDestLatitude`, `GPSDestLongitude` and their references,
    /// as [`GpsMut::set_coordinates`] writes the image's.
    ///
    /// # Errors
    ///
    /// As [`GpsMut::set_coordinates`].
    pub fn set_destination_coordinates(&mut self, latitude: f64, longitude: f64) -> Result<()> {
        let values = coordinate_values(DESTINATION, latitude, longitude)?;
        self.set(DESTINATION, values)
    }

    /// Removes the destination's latitude and longitude, with their
    /// references.
    pub fn remove_destination_coordinates(&mut self) {
        self.remove(DESTINATION);
    }

    /// Sets the altitude, with the surface it is measured from.
    ///
    /// Writes `GPSAltitude` (the distance from the datum) and the
    /// `GPSAltitudeRef` that means the datum and side under the model's
    /// Exif version, as [`Gps::altitude`] reads it: 2 or 3 for sea level
    /// since Exif 3.0, 0 or 1 before. Only 3.0 can express an ellipsoidal
    /// height (0 or 1), so setting one raises `ExifVersion` to `"0300"`,
    /// as [`Exif::set`] does for a 3.0 value, rewriting the references
    /// written before.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for a distance that is not finite, or does
    /// not fit a RATIONAL.
    ///
    /// [`Gps::altitude`]: super::Gps::altitude
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_altitude(&mut self, altitude: Altitude) -> Result<()> {
        let Altitude { meters, datum } = altitude;
        let distance =
            rational_of(meters.abs()).ok_or(ValueError::OutOfRange.with_tag(Tag::GPS_ALTITUDE))?;
        if datum == AltitudeDatum::Ellipsoid {
            self.exif.raise_to_version_3();
        }
        let below = u8::from(meters < 0.0);
        let reference = match datum {
            AltitudeDatum::SeaLevel if self.exif.is_version_3() => below + 2,
            AltitudeDatum::SeaLevel | AltitudeDatum::Ellipsoid => below,
        };
        self.set(
            ALTITUDE,
            [
                Value::Rational([distance].into()),
                Value::Byte([reference].into()),
            ],
        )?;
        // Written with its 3.0 meaning, which only GPS version 2.4 has.
        if self.exif.is_version_3()
            && let Some(gps) = self.exif.existing_ifd_mut(IfdKind::GPS)
        {
            Exif::raise_gps_version_in(gps);
        }
        Ok(())
    }

    /// Removes the altitude, with its reference.
    pub fn remove_altitude(&mut self) {
        self.remove(ALTITUDE);
    }

    /// Sets the speed of the GPS receiver: `GPSSpeed` and `GPSSpeedRef`.
    ///
    /// The reference is written as `K`, `M` or `N`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for a speed that is negative, not finite, or
    /// does not fit a RATIONAL.
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_speed(&mut self, speed: Speed) -> Result<()> {
        let value =
            rational_of(speed.value).ok_or(ValueError::OutOfRange.with_tag(Tag::GPS_SPEED))?;
        self.set_measure(SPEED, value, speed.unit, SPEED_UNITS)
    }

    /// Removes the speed, with its unit.
    pub fn remove_speed(&mut self) {
        self.remove(SPEED);
    }

    /// Sets the direction the GPS receiver moves in: `GPSTrack`.
    ///
    /// `GPSTrackRef` is written with it, as `T` or `M`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for degrees outside 0 to 360 (360
    /// excluded), or not finite.
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_track(&mut self, track: Direction) -> Result<()> {
        self.set_direction(TRACK, track)
    }

    /// Removes the track, with its north reference.
    pub fn remove_track(&mut self) {
        self.remove(TRACK);
    }

    /// Sets the direction the image was captured in: `GPSImgDirection`.
    ///
    /// `GPSImgDirectionRef` is written with it.
    ///
    /// # Errors
    ///
    /// As [`GpsMut::set_track`].
    pub fn set_image_direction(&mut self, direction: Direction) -> Result<()> {
        self.set_direction(IMAGE_DIRECTION, direction)
    }

    /// Removes the image direction, with its north reference.
    pub fn remove_image_direction(&mut self) {
        self.remove(IMAGE_DIRECTION);
    }

    /// Sets the bearing to the destination point: `GPSDestBearing`.
    ///
    /// `GPSDestBearingRef` is written with it.
    ///
    /// # Errors
    ///
    /// As [`GpsMut::set_track`].
    pub fn set_destination_bearing(&mut self, bearing: Direction) -> Result<()> {
        self.set_direction(BEARING, bearing)
    }

    /// Removes the destination bearing, with its north reference.
    pub fn remove_destination_bearing(&mut self) {
        self.remove(BEARING);
    }

    /// Sets the distance to the destination point: `GPSDestDistance`.
    ///
    /// `GPSDestDistanceRef` is written with it, as `K`, `M` or `N`.
    ///
    /// # Errors
    ///
    /// As [`GpsMut::set_speed`].
    pub fn set_destination_distance(&mut self, distance: Distance) -> Result<()> {
        let value = rational_of(distance.value)
            .ok_or(ValueError::OutOfRange.with_tag(Tag::GPS_DEST_DISTANCE))?;
        self.set_measure(DISTANCE, value, distance.unit, DISTANCE_UNITS)
    }

    /// Removes the destination distance, with its unit.
    pub fn remove_destination_distance(&mut self) {
        self.remove(DISTANCE);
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
    pub fn set_status(&mut self, status: GpsStatus) -> Result<()> {
        let letter = STATUSES.text(Tag::GPS_STATUS, status)?;
        self.set([Tag::GPS_STATUS], [letter])
    }

    /// Removes the receiver status.
    pub fn remove_status(&mut self) {
        self.remove([Tag::GPS_STATUS]);
    }

    /// Sets the GPS measurement mode: `GPSMeasureMode`, `2` or `3`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for [`GpsMeasureMode::Other`], as
    /// [`GpsMut::set_status`].
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_measure_mode(&mut self, mode: GpsMeasureMode) -> Result<()> {
        let code = MEASURE_MODES.text(Tag::GPS_MEASURE_MODE, mode)?;
        self.set([Tag::GPS_MEASURE_MODE], [code])
    }

    /// Removes the measurement mode.
    pub fn remove_measure_mode(&mut self) {
        self.remove([Tag::GPS_MEASURE_MODE]);
    }

    /// Sets whether differential correction was applied:
    /// `GPSDifferential`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for [`GpsDifferential::Other`], as
    /// [`GpsMut::set_status`].
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    pub fn set_differential(&mut self, differential: GpsDifferential) -> Result<()> {
        if let GpsDifferential::Other(_) = differential {
            return Err(ValueError::OutOfRange.with_tag(Tag::GPS_DIFFERENTIAL));
        }
        let value = Exif::checked(self.exif.context(), Tag::GPS_DIFFERENTIAL, differential)?;
        self.set([Tag::GPS_DIFFERENTIAL], [value])
    }

    /// Removes the differential correction.
    pub fn remove_differential(&mut self) {
        self.remove([Tag::GPS_DIFFERENTIAL]);
    }

    /// Removes IFD0's GPS IFD, with every GPS value in it.
    ///
    /// Works as [`Exif::remove_ifd`] does. Other images' GPS IFDs stay; to
    /// remove every location the model holds, use [`Exif::strip`] with
    /// [`Strip::LOCATION`].
    ///
    /// [`Strip::LOCATION`]: crate::Strip::LOCATION
    pub fn clear(&mut self) {
        self.exif.remove_ifd(IfdKind::GPS);
    }

    /// Sets a direction: `tags` are its degrees and its north reference.
    fn set_direction(&mut self, tags: [Tag; 2], direction: Direction) -> Result<()> {
        let [tag, _] = tags;
        let Direction { degrees, reference } = direction;
        if !(0.0..360.0).contains(&degrees) {
            return Err(ValueError::OutOfRange.with_tag(tag));
        }
        // Rounded up to 360, a direction just short of it is north.
        let degrees = rational_of(degrees)
            .filter(|r| r.to_f64().is_some_and(|d| d < 360.0))
            .unwrap_or(Rational::new(0, 1));
        self.set_measure(tags, degrees, reference, NORTH_REFERENCES)
    }

    /// Sets a measure: `tags` are its value and its reference, the letter
    /// `letters` give `reference`.
    fn set_measure<T: Copy + PartialEq>(
        &mut self,
        tags: [Tag; 2],
        value: Rational,
        reference: T,
        letters: Letters<'_, T>,
    ) -> Result<()> {
        let [_, reference_tag] = tags;
        let letter = letters.text(reference_tag, reference)?;
        self.set(tags, [Value::Rational([value].into()), letter])
    }

    /// Sets `tags` to `values` in IFD0's GPS IFD, and gives it the
    /// `GPSVersionID` the spec requires (4.6.7.1.1) if it has none:
    /// 2.4.0.0, the version that defines `GPSAltitudeRef` 0 and 1 as
    /// ellipsoidal height (Exif 3.0 on), and 2.3.0.0 under an older model,
    /// whose 0 and 1 mean sea level, as Exif 2.3x's did. The values are
    /// built for their tags, so setting them fails only as a bug would.
    fn set<const N: usize>(&mut self, tags: [Tag; N], values: [Value; N]) -> Result<()> {
        for (tag, value) in tags.into_iter().zip(values) {
            self.exif.set_tag(tag, value)?;
        }
        if self
            .exif
            .ifd(IfdKind::GPS)
            .is_some_and(|ifd| ifd.entry(Tag::GPS_VERSION_ID).is_none())
        {
            let minor = if self.exif.is_version_3() { 4 } else { 3 };
            self.exif.ifd_mut(IfdKind::GPS).insert(Entry::new(
                Tag::GPS_VERSION_ID,
                Value::Byte([2, minor, 0, 0].into()),
            ))?;
        }
        Ok(())
    }

    /// Removes `tags` from IFD0's GPS IFD, without creating it.
    fn remove<const N: usize>(&mut self, tags: [Tag; N]) {
        for tag in tags {
            self.exif.remove_in(IfdKind::GPS, tag);
        }
    }
}

/// The image's coordinates: latitude, its reference, longitude and its
/// reference.
const COORDINATES: [Tag; 4] = [
    Tag::GPS_LATITUDE,
    Tag::GPS_LATITUDE_REF,
    Tag::GPS_LONGITUDE,
    Tag::GPS_LONGITUDE_REF,
];
/// The destination's coordinates, as [`COORDINATES`].
const DESTINATION: [Tag; 4] = [
    Tag::GPS_DEST_LATITUDE,
    Tag::GPS_DEST_LATITUDE_REF,
    Tag::GPS_DEST_LONGITUDE,
    Tag::GPS_DEST_LONGITUDE_REF,
];
/// The altitude and its reference.
const ALTITUDE: [Tag; 2] = [Tag::GPS_ALTITUDE, Tag::GPS_ALTITUDE_REF];
/// The speed and its unit.
const SPEED: [Tag; 2] = [Tag::GPS_SPEED, Tag::GPS_SPEED_REF];
/// The track and its north.
const TRACK: [Tag; 2] = [Tag::GPS_TRACK, Tag::GPS_TRACK_REF];
/// The image direction and its north.
const IMAGE_DIRECTION: [Tag; 2] = [Tag::GPS_IMG_DIRECTION, Tag::GPS_IMG_DIRECTION_REF];
/// The destination bearing and its north.
const BEARING: [Tag; 2] = [Tag::GPS_DEST_BEARING, Tag::GPS_DEST_BEARING_REF];
/// The destination distance and its unit.
const DISTANCE: [Tag; 2] = [Tag::GPS_DEST_DISTANCE, Tag::GPS_DEST_DISTANCE_REF];

/// The values of a pair of coordinates, for `tags` as [`COORDINATES`]
/// orders them.
fn coordinate_values(tags: [Tag; 4], latitude: f64, longitude: f64) -> Result<[Value; 4]> {
    let [lat_tag, _, lon_tag, _] = tags;
    let north = dms(latitude, 90.0).ok_or(ValueError::OutOfRange.with_tag(lat_tag))?;
    let east = dms(longitude, 180.0).ok_or(ValueError::OutOfRange.with_tag(lon_tag))?;
    Ok([
        Value::Rational(north.into()),
        Value::ascii(if latitude < 0.0 { "S" } else { "N" }),
        Value::Rational(east.into()),
        Value::ascii(if longitude < 0.0 { "W" } else { "E" }),
    ])
}

impl<T: Copy + PartialEq> Letters<'_, T> {
    /// The one-letter text `tag` holds for `value`, NUL-terminated as
    /// [`Value::ascii`] writes text.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] for a value no letter stands for (an `Other`
    /// code the spec reserves).
    ///
    /// [`Error::InvalidValue`]: crate::Error::InvalidValue
    fn text(self, tag: Tag, value: T) -> Result<Value> {
        let letter = self
            .letter_of(value)
            .ok_or(ValueError::OutOfRange.with_tag(tag))?;
        Ok(Value::Ascii([letter, 0].into()))
    }
}

/// `x` as an unsigned rational, to a millionth where the numerator fits a
/// LONG, and to fewer decimals for larger values, reduced by the powers of
/// ten numerator and denominator share. `None` for a negative or non-finite
/// `x`, or one past `u32::MAX`.
fn rational_of(x: f64) -> Option<Rational> {
    // Checked before rounding, so nothing past the limit rounds into it.
    if !(x.is_finite() && x >= 0.0 && x <= f64::from(u32::MAX)) {
        return None;
    }
    let mut den = 1_000_000u32;
    let num = loop {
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
    Some(Rational::decimal(num, den))
}

impl Rational {
    /// `num` over `den`, a power of ten, reduced by the powers of ten they
    /// share.
    const fn decimal(mut num: u32, mut den: u32) -> Self {
        while den > 1 && num.is_multiple_of(10) {
            num /= 10;
            den /= 10;
        }
        Self::new(num, den)
    }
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
    Some([
        Rational::new(d, 1),
        Rational::new(m, 1),
        Rational::decimal(whole(s)?, whole(PER_SECOND)?),
    ])
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;
    use crate::Error;
    use crate::ifd::Owner;

    fn value(exif: &Exif, tag: Tag) -> Option<Value> {
        exif.entry(tag).map(|e| e.value().clone())
    }

    #[test]
    fn setters_read_back_through_the_getters() {
        let mut exif = Exif::new();
        let mut gps = exif.gps_mut();
        gps.set_coordinates(-33.8651, 151.2008).unwrap();
        gps.set_destination_coordinates(51.5, -0.1275).unwrap();
        gps.set_speed(Speed::knots(12.5)).unwrap();
        gps.set_track(Direction::magnetic(90.25)).unwrap();
        gps.set_image_direction(Direction::true_north(359.99))
            .unwrap();
        gps.set_destination_bearing(Direction::true_north(0.0))
            .unwrap();
        gps.set_destination_distance(Distance::miles(3.75)).unwrap();
        gps.set_status(GpsStatus::Interrupted).unwrap();
        gps.set_measure_mode(GpsMeasureMode::ThreeDimensional)
            .unwrap();
        gps.set_differential(GpsDifferential::Corrected).unwrap();

        let gps = exif.gps();
        let (lat, lon) = gps.coordinates().unwrap().unwrap();
        assert!((lat - -33.8651).abs() < 1e-7, "{lat}");
        assert!((lon - 151.2008).abs() < 1e-7, "{lon}");
        let (lat, lon) = gps.destination_coordinates().unwrap().unwrap();
        assert!((lat - 51.5).abs() < 1e-7 && (lon - -0.1275).abs() < 1e-7);
        assert_eq!(gps.speed(), Ok(Some(Speed::knots(12.5))));
        assert_eq!(gps.track(), Ok(Some(Direction::magnetic(90.25))));
        assert_eq!(
            gps.image_direction(),
            Ok(Some(Direction::true_north(359.99)))
        );
        assert_eq!(
            gps.destination_bearing(),
            Ok(Some(Direction::true_north(0.0)))
        );
        assert_eq!(gps.destination_distance(), Ok(Some(Distance::miles(3.75))));
        assert_eq!(gps.status(), Ok(Some(GpsStatus::Interrupted)));
        assert_eq!(
            gps.measure_mode(),
            Ok(Some(GpsMeasureMode::ThreeDimensional))
        );
        assert_eq!(gps.differential(), Ok(Some(GpsDifferential::Corrected)));
        // As stored: degrees and minutes whole, the seconds reduced, the
        // references as one-letter ASCII.
        assert_eq!(
            value(&exif, Tag::GPS_LATITUDE),
            Some(Value::Rational(
                [
                    Rational::new(33, 1),
                    Rational::new(51, 1),
                    Rational::new(5436, 100)
                ]
                .into()
            ))
        );
        assert_eq!(value(&exif, Tag::GPS_LATITUDE_REF), Some(Value::ascii("S")));
        assert_eq!(
            value(&exif, Tag::GPS_LONGITUDE_REF),
            Some(Value::ascii("E"))
        );
        assert_eq!(
            value(&exif, Tag::GPS_SPEED),
            Some(Value::Rational([Rational::new(125, 10)].into()))
        );
        assert_eq!(value(&exif, Tag::GPS_SPEED_REF), Some(Value::ascii("N")));
        // Everything went in IFD0's GPS IFD.
        let kinds: Vec<_> = exif.ifds().iter().map(|ifd| ifd.kind()).collect();
        assert_eq!(kinds, [IfdKind::GPS]);
    }

    #[test]
    fn removing_takes_a_value_with_its_reference() {
        let mut exif = Exif::new();
        let mut gps = exif.gps_mut();
        gps.set_coordinates(1.0, 2.0).unwrap();
        gps.set_destination_coordinates(1.0, 2.0).unwrap();
        gps.set_altitude(Altitude::sea_level(3.0)).unwrap();
        gps.set_speed(Speed::knots(1.0)).unwrap();
        gps.set_track(Direction::true_north(1.0)).unwrap();
        gps.set_image_direction(Direction::true_north(1.0)).unwrap();
        gps.set_destination_bearing(Direction::true_north(1.0))
            .unwrap();
        gps.set_destination_distance(Distance::kilometers(1.0))
            .unwrap();
        gps.set_status(GpsStatus::InProgress).unwrap();
        gps.set_measure_mode(GpsMeasureMode::TwoDimensional)
            .unwrap();
        gps.set_differential(GpsDifferential::Uncorrected).unwrap();
        // Another image's GPS IFD keeps its own.
        let page = IfdKind::Gps(Owner::Chain(2));
        exif.ifd_mut(page)
            .insert(Entry::new(Tag::GPS_SPEED_REF, Value::ascii("K")))
            .unwrap();
        let mut gps = exif.gps_mut();
        gps.remove_coordinates();
        gps.remove_destination_coordinates();
        gps.remove_altitude();
        gps.remove_speed();
        gps.remove_track();
        gps.remove_image_direction();
        gps.remove_destination_bearing();
        gps.remove_destination_distance();
        gps.remove_status();
        gps.remove_measure_mode();
        gps.remove_differential();
        let tags: Vec<_> = exif
            .ifd(IfdKind::GPS)
            .unwrap()
            .entries()
            .iter()
            .map(Entry::tag)
            .collect();
        assert_eq!(tags, [Tag::GPS_VERSION_ID]);
        assert!(exif.ifd(page).unwrap().entry(Tag::GPS_SPEED_REF).is_some());
        // Clearing removes IFD0's GPS IFD, and only that one.
        exif.gps_mut().clear();
        assert!(exif.ifd(IfdKind::GPS).is_none());
        assert!(exif.ifd(page).is_some());
        // Removing from a model without a GPS IFD makes none.
        let mut empty = Exif::new();
        empty.gps_mut().remove_altitude();
        empty.gps_mut().clear();
        assert!(empty.ifds().is_empty());
    }

    #[test]
    fn out_of_range_values_change_nothing() {
        let mut exif = Exif::new();
        exif.gps_mut().set_coordinates(10.0, 20.0).unwrap();
        let before = exif.clone();
        let refused = |result: Result<()>, tag| {
            assert!(
                matches!(
                    result,
                    Err(Error::InvalidValue { tag: t, error: ValueError::OutOfRange }) if t == tag
                ),
                "{tag:?}"
            );
        };
        let mut gps = exif.gps_mut();
        refused(gps.set_coordinates(90.5, 0.0), Tag::GPS_LATITUDE);
        refused(gps.set_coordinates(0.0, -180.5), Tag::GPS_LONGITUDE);
        refused(gps.set_coordinates(f64::NAN, 0.0), Tag::GPS_LATITUDE);
        refused(
            gps.set_destination_coordinates(0.0, f64::INFINITY),
            Tag::GPS_DEST_LONGITUDE,
        );
        refused(
            gps.set_altitude(Altitude::ellipsoidal(f64::NAN)),
            Tag::GPS_ALTITUDE,
        );
        refused(
            gps.set_altitude(Altitude::ellipsoidal(1e10)),
            Tag::GPS_ALTITUDE,
        );
        refused(gps.set_speed(Speed::knots(-1.0)), Tag::GPS_SPEED);
        refused(gps.set_track(Direction::true_north(360.0)), Tag::GPS_TRACK);
        refused(
            gps.set_image_direction(Direction::true_north(-0.5)),
            Tag::GPS_IMG_DIRECTION,
        );
        refused(
            gps.set_destination_distance(Distance::kilometers(f64::INFINITY)),
            Tag::GPS_DEST_DISTANCE,
        );
        refused(gps.set_status(GpsStatus::Other(b'X')), Tag::GPS_STATUS);
        refused(
            gps.set_measure_mode(GpsMeasureMode::Other(b'4')),
            Tag::GPS_MEASURE_MODE,
        );
        assert!(matches!(
            gps.set_differential(GpsDifferential::Other(0)),
            Err(Error::InvalidValue { .. })
        ));
        // A refused ellipsoidal height did not raise the version either.
        assert_eq!(exif, before);
    }

    #[test]
    fn a_setter_adds_the_gps_version_the_spec_requires() {
        let version = |exif: &Exif| exif.get(crate::tag::GPS_VERSION_ID).unwrap();
        let mut exif = Exif::new();
        exif.gps_mut().set_coordinates(48.0, 11.0).unwrap();
        assert_eq!(version(&exif), Some([2, 3, 0, 0]));
        // An ellipsoidal height raises the model to 3.0 first.
        let mut exif = Exif::new();
        exif.gps_mut()
            .set_altitude(Altitude::ellipsoidal(1.0))
            .unwrap();
        assert_eq!(version(&exif), Some([2, 4, 0, 0]));
        // One already there stays; removing a value adds none.
        let mut exif = Exif::new();
        exif.set_tag(Tag::GPS_VERSION_ID, [2u8, 2, 0, 0]).unwrap();
        exif.gps_mut().set_speed(Speed::knots(1.0)).unwrap();
        assert_eq!(version(&exif), Some([2, 2, 0, 0]));
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::GPS);
        exif.gps_mut().remove_speed();
        assert_eq!(version(&exif), None);
    }

    #[test]
    fn an_altitude_with_its_3_0_meaning_raises_the_gps_version() {
        let version = |exif: &Exif| exif.get(crate::tag::GPS_VERSION_ID).unwrap();
        // Coordinates first declare 2.3; the ellipsoidal height that raises
        // the model to 3.0 raises the GPS version with it.
        let mut exif = Exif::new();
        exif.gps_mut().set_coordinates(1.0, 2.0).unwrap();
        assert_eq!(version(&exif), Some([2, 3, 0, 0]));
        exif.gps_mut()
            .set_altitude(Altitude::ellipsoidal(5.0))
            .unwrap();
        assert_eq!(version(&exif), Some([2, 4, 0, 0]));
        // The other order gives the same.
        let mut other = Exif::new();
        other
            .gps_mut()
            .set_altitude(Altitude::ellipsoidal(5.0))
            .unwrap();
        other.gps_mut().set_coordinates(1.0, 2.0).unwrap();
        assert_eq!(other, exif);
        // A 3.0 model's stale 2.3 rises with any altitude it writes, but
        // not with a value whose meaning did not change.
        let mut exif = Exif::new();
        exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0300".into()))
            .unwrap();
        exif.set_tag(Tag::GPS_VERSION_ID, [2u8, 3, 0, 0]).unwrap();
        exif.gps_mut().set_speed(Speed::knots(1.0)).unwrap();
        assert_eq!(version(&exif), Some([2, 3, 0, 0]));
        exif.gps_mut()
            .set_altitude(Altitude::sea_level(5.0))
            .unwrap();
        assert_eq!(version(&exif), Some([2, 4, 0, 0]));
        // A version written as UNDEFINED reads the same, and rises to the
        // BYTE form the tag takes; a newer one stays.
        for (found, raised) in [([2, 3, 0, 0], [2, 4, 0, 0]), ([2, 5, 0, 0], [2, 5, 0, 0])] {
            let mut exif = Exif::new();
            exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0300".into()))
                .unwrap();
            exif.ifd_mut(IfdKind::GPS)
                .insert(Entry::new(
                    Tag::GPS_VERSION_ID,
                    Value::Undefined(found.into()),
                ))
                .unwrap();
            exif.gps_mut()
                .set_altitude(Altitude::sea_level(5.0))
                .unwrap();
            let entry = exif.ifd(IfdKind::GPS).unwrap().entry(Tag::GPS_VERSION_ID);
            let expected = if found == raised {
                Value::Undefined(found.into())
            } else {
                Value::Byte(raised.into())
            };
            assert_eq!(entry.map(Entry::value), Some(&expected));
        }
        // Raising the model across 3.0 by `set` raises it too.
        let mut exif = Exif::new();
        exif.gps_mut().set_coordinates(1.0, 2.0).unwrap();
        exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0300".into()))
            .unwrap();
        assert_eq!(version(&exif), Some([2, 4, 0, 0]));
    }

    #[test]
    fn rounding_carries_and_stays_in_range() {
        // Just short of a whole minute and of a whole degree: the seconds
        // round up into them, never to 60.
        let dms = |deg| dms(deg, 180.0).unwrap();
        assert_eq!(
            dms(10.0 + 59.99999999 / 60.0),
            [
                Rational::new(11, 1),
                Rational::new(0, 1),
                Rational::new(0, 1)
            ]
        );
        assert_eq!(
            dms(179.999999999),
            [
                Rational::new(180, 1),
                Rational::new(0, 1),
                Rational::new(0, 1)
            ]
        );
        assert_eq!(rational_of(0.1), Some(Rational::new(1, 10)));
        assert_eq!(rational_of(5000.0), Some(Rational::new(5000, 1)));
        // Past a millionth's room in a LONG: fewer decimals.
        assert_eq!(
            rational_of(123_456.789),
            Some(Rational::new(123_456_789, 1000))
        );
        assert_eq!(
            rational_of(4_294_967_295.0),
            Some(Rational::new(u32::MAX, 1))
        );
        assert_eq!(rational_of(4_294_967_296.0), None);
        assert_eq!(rational_of(4_294_967_295.25), None);
        // A direction that rounds up to 360 is north.
        let mut exif = Exif::new();
        exif.gps_mut()
            .set_track(Direction::true_north(359.999_999_9))
            .unwrap();
        assert_eq!(
            value(&exif, Tag::GPS_TRACK),
            Some(Value::Rational([Rational::new(0, 1)].into()))
        );
    }

    #[test]
    fn altitude_reference_follows_the_version() {
        let reference = |exif: &Exif| value(exif, Tag::GPS_ALTITUDE_REF);
        // No version: sea level is 0 or 1, as before 3.0.
        let mut exif = Exif::new();
        exif.gps_mut()
            .set_altitude(Altitude::sea_level(-4.5))
            .unwrap();
        assert_eq!(reference(&exif), Some(Value::Byte([1].into())));
        assert_eq!(exif.gps().altitude(), Ok(Some(Altitude::sea_level(-4.5))));
        assert_eq!(exif.exif_version(), None);
        // 3.0: sea level is 2 or 3.
        let mut exif = Exif::new();
        exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0300".into()))
            .unwrap();
        exif.gps_mut()
            .set_altitude(Altitude::sea_level(4.5))
            .unwrap();
        assert_eq!(reference(&exif), Some(Value::Byte([2].into())));
        assert_eq!(exif.gps().altitude(), Ok(Some(Altitude::sea_level(4.5))));
        // An ellipsoidal height raises 2.32 to 3.0, and the page that
        // follows IFD0's version keeps its sea-level meaning.
        let page = IfdKind::Gps(Owner::Chain(2));
        let mut exif = Exif::new();
        exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0232".into()))
            .unwrap();
        exif.ifd_mut(IfdKind::Chain(2));
        let gps = exif.ifd_mut(page);
        gps.insert(Entry::new(Tag::GPS_ALTITUDE_REF, Value::Byte([0].into())))
            .unwrap();
        gps.insert(Entry::new(
            Tag::GPS_ALTITUDE,
            Value::Rational([Rational::new(7, 1)].into()),
        ))
        .unwrap();
        exif.gps_mut()
            .set_altitude(Altitude::ellipsoidal(-3.0))
            .unwrap();
        assert!(exif.is_version_3());
        assert_eq!(reference(&exif), Some(Value::Byte([1].into())));
        assert_eq!(exif.gps().altitude(), Ok(Some(Altitude::ellipsoidal(-3.0))));
        assert_eq!(
            exif.ifd(page)
                .unwrap()
                .entry(Tag::GPS_ALTITUDE_REF)
                .map(Entry::value),
            Some(&Value::Byte([2].into()))
        );
        // Sea level again, now under 3.0.
        exif.gps_mut()
            .set_altitude(Altitude::sea_level(-3.0))
            .unwrap();
        assert_eq!(reference(&exif), Some(Value::Byte([3].into())));
        exif.gps_mut().remove_altitude();
        assert_eq!(exif.gps().altitude(), Ok(None));
        assert_eq!(reference(&exif), None);
    }
}
