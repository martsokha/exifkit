use alloc::format;
use alloc::string::{String, ToString};

use crate::ifd::Entry;
use crate::tag::Tag;
use crate::value::{Rational, SRational, Value};

fn shown(tag: Tag, value: Value) -> String {
    Entry::new(tag, value).to_string()
}

#[test]
fn values_are_shown_in_their_units() {
    let r = |n, d| Value::Rational([Rational::new(n, d)].into());
    let s = |n, d| Value::SRational([SRational::new(n, d)].into());
    for (tag, value, expected) in [
        (Tag::EXPOSURE_TIME, r(1, 250), "ExposureTime: 1/250 s"),
        (Tag::EXPOSURE_TIME, r(10, 2500), "ExposureTime: 1/250 s"),
        (Tag::EXPOSURE_TIME, r(1, 4), "ExposureTime: 1/4 s"),
        (Tag::EXPOSURE_TIME, r(3, 10), "ExposureTime: 0.3 s"),
        (Tag::EXPOSURE_TIME, r(30, 1), "ExposureTime: 30 s"),
        (Tag::F_NUMBER, r(71, 10), "FNumber: f/7.1"),
        (Tag::F_NUMBER, r(8, 1), "FNumber: f/8"),
        (
            Tag::SHUTTER_SPEED_VALUE,
            s(7_965_784, 1_000_000),
            "ShutterSpeedValue: 1/250 s",
        ),
        (
            Tag::APERTURE_VALUE,
            r(5_655_638, 1_000_000),
            "ApertureValue: f/7.1",
        ),
        (Tag::MAX_APERTURE_VALUE, r(3, 1), "MaxApertureValue: f/2.8"),
        (
            Tag::EXPOSURE_BIAS_VALUE,
            s(2, 3),
            "ExposureBiasValue: +0.67 EV",
        ),
        (
            Tag::EXPOSURE_BIAS_VALUE,
            s(-1, 1),
            "ExposureBiasValue: -1 EV",
        ),
        (Tag::EXPOSURE_BIAS_VALUE, s(0, 1), "ExposureBiasValue: 0 EV"),
        (Tag::FOCAL_LENGTH, r(43, 10), "FocalLength: 4.3 mm"),
        (
            Tag::FOCAL_LENGTH_IN_35MM_FILM,
            Value::Short([50].into()),
            "FocalLengthIn35mmFilm: 50 mm",
        ),
        (
            Tag::SUBJECT_DISTANCE,
            r(u32::MAX, 1),
            "SubjectDistance: infinity",
        ),
        (
            Tag::SUBJECT_DISTANCE,
            r(125, 100),
            "SubjectDistance: 1.25 m",
        ),
        (Tag::GPS_ALTITUDE, r(1234, 10), "GPSAltitude: 123.4 m"),
        (Tag::SUBJECT_DISTANCE, r(0, 1), "SubjectDistance: unknown"),
        (Tag::HUMIDITY, r(1, u32::MAX), "Humidity: unknown"),
        (Tag::PRESSURE, r(0, u32::MAX), "Pressure: unknown"),
        (Tag::TEMPERATURE, s(1, -1), "Temperature: unknown"),
        (
            Tag::CAMERA_ELEVATION_ANGLE,
            s(5, -1),
            "CameraElevationAngle: unknown",
        ),
        (Tag::BRIGHTNESS_VALUE, s(-1, 1), "BrightnessValue: unknown"),
        (
            Tag::BRIGHTNESS_VALUE,
            s(-1, 100),
            "BrightnessValue: unknown",
        ),
        (Tag::BRIGHTNESS_VALUE, s(-2, 1), "BrightnessValue: -2 EV"),
        (
            Tag::FOCAL_LENGTH_IN_35MM_FILM,
            Value::Short([0].into()),
            "FocalLengthIn35mmFilm: unknown",
        ),
        // A measurement that happens to be negative is still one.
        (Tag::TEMPERATURE, s(-3, 1), "Temperature: -3 °C"),
        // Only SubjectDistance gives 0xFFFFFFFF a meaning.
        (
            Tag::GPS_ALTITUDE,
            r(u32::MAX, 1),
            "GPSAltitude: 4294967295 m",
        ),
        (
            Tag::GPS_IMG_DIRECTION,
            r(9025, 100),
            "GPSImgDirection: 90.25°",
        ),
        (Tag::TEMPERATURE, s(-55, 10), "Temperature: -5.5 °C"),
        (Tag::HUMIDITY, r(40, 1), "Humidity: 40 %"),
        (Tag::PRESSURE, r(10132, 10), "Pressure: 1013.2 hPa"),
        (Tag::ACCELERATION, r(980, 1), "Acceleration: 980 mGal"),
    ] {
        assert_eq!(shown(tag, value), expected);
    }
}

#[test]
fn a_lens_specification_reads_as_a_lens() {
    let lens =
        |v: [(u32, u32); 4]| Value::Rational(v.iter().map(|&(n, d)| Rational::new(n, d)).collect());
    for (value, expected) in [
        (
            lens([(24, 1), (70, 1), (28, 10), (28, 10)]),
            "24-70 mm f/2.8",
        ),
        (
            lens([(18, 1), (55, 1), (35, 10), (56, 10)]),
            "18-55 mm f/3.5-5.6",
        ),
        (lens([(50, 1), (50, 1), (18, 10), (18, 10)]), "50 mm f/1.8"),
        (lens([(50, 1), (50, 1), (0, 0), (0, 0)]), "50 mm"),
        (lens([(0, 0), (200, 1), (4, 1), (0, 0)]), "?-200 mm f/4-?"),
    ] {
        assert_eq!(
            shown(Tag::LENS_SPECIFICATION, value),
            format!("LensSpecification: {expected}")
        );
    }
}

#[test]
fn values_a_unit_cannot_show_are_shown_plainly() {
    for (tag, value, expected) in [
        (
            Tag::EXPOSURE_TIME,
            Value::Rational([Rational::new(1, 0)].into()),
            "ExposureTime: 1/0",
        ),
        (
            Tag::FOCAL_LENGTH,
            Value::Rational([Rational::new(1, 1), Rational::new(2, 1)].into()),
            "FocalLength: 1/1, 2/1",
        ),
        (
            Tag::LENS_SPECIFICATION,
            Value::Rational([Rational::new(1, 1)].into()),
            "LensSpecification: 1/1",
        ),
    ] {
        assert_eq!(shown(tag, value), expected);
    }
}

#[test]
fn long_numbers_still_display() {
    // Past the stack buffer: formatted through the allocating path.
    let shown = super::Decimal(1e100, 2).to_string();
    assert_eq!(shown.len(), 101);
    assert!(shown.starts_with("1000000000000000015902891"));
    assert_eq!(super::Decimal(-0.001, 2).to_string(), "0");
    assert_eq!(super::Decimal(2.50, 2).to_string(), "2.5");
}
