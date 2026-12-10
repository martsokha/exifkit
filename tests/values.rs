//! Typed values decoded from real files in the sample corpus: what the
//! decoding gives makes sense against what ExifTool shows for the same
//! files. A file not downloaded yet is skipped.

// A test harness over trusted, pinned inputs: the no-panic lints the
// library keeps for untrusted input do not apply here.
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use common::{fixture, root};
use exifkit::ifd::IfdKind;
use exifkit::tag::{CfaColor, ColorComponent, Tag};
use exifkit::value::{
    CfaPattern, ComponentsConfiguration, Direction, Flash, FlashMode, FlashReturn, NorthReference,
    Speed, SpeedUnit, YCbCrSubSampling,
};
use exifkit::{Exif, ExifReader};

mod common;

/// The model read from a sample, or `None` if it is not downloaded.
fn sample(path: &str) -> Option<Exif> {
    let data = fixture(&root().join("tests/fixtures/external").join(path))?;
    Some(ExifReader::new().read(&data).unwrap().0)
}

#[test]
fn flash() {
    // ExifTool: "Auto, Fired".
    if let Some(exif) = sample("exif-py/tests/resources/jpg/Sony_DSLR-A200.jpg") {
        let flash = exif.get::<Flash>(Tag::FLASH).unwrap().unwrap();
        assert!(flash.fired);
        assert_eq!(flash.mode, FlashMode::Auto);
        assert_eq!(flash.return_light, FlashReturn::NoDetection);
        assert_eq!(flash.to_u16(), 0x19);
        assert_eq!(
            exif.entry(Tag::FLASH).unwrap().to_string(),
            "Flash: Flash fired; Auto mode"
        );
    }
    // ExifTool: "Unknown (0x26f1)": reserved bits, kept.
    if let Some(exif) = sample("exif-py/tests/resources/jpg/long_description.jpg") {
        let flash = exif.get::<Flash>(Tag::FLASH).unwrap().unwrap();
        assert_eq!(flash.reserved, 0x2680);
        assert_eq!(flash.to_u16(), 0x26F1);
    }
    // ExifTool: "No Flash" (0).
    if let Some(exif) = sample("exiftool/t/images/Nikon.nef") {
        let flash = exif.get::<Flash>(Tag::FLASH).unwrap().unwrap();
        assert_eq!(flash, Flash::default());
    }
    // ExifTool: "Off, Did not fire" (0x10).
    if let Some(exif) = sample("exif-py/tests/resources/jpg/hdr/iphone_hdr_YES.jpg") {
        let flash = exif.get::<Flash>(Tag::FLASH).unwrap().unwrap();
        assert!(!flash.fired);
        assert_eq!(flash.mode, FlashMode::CompulsorySuppression);
        assert_eq!(
            flash.to_string(),
            "Flash did not fire; Compulsory flash suppression"
        );
    }
}

#[test]
fn components_and_subsampling() {
    // ExifTool: "Y, Cb, Cr, -" and "YCbCr4:2:2 (2 1)".
    if let Some(exif) = sample("exif-py/tests/resources/jpg/Sony_DSLR-A200.jpg") {
        let components = exif
            .get::<ComponentsConfiguration>(Tag::COMPONENTS_CONFIGURATION)
            .unwrap()
            .unwrap();
        use ColorComponent::{Absent, Cb, Cr, Y};
        assert_eq!(components, ComponentsConfiguration([Y, Cb, Cr, Absent]));
        assert_eq!(components.to_string(), "Y, Cb, Cr, -");
    }
    // ExifTool: "YCbCr4:2:0 (2 2)" in SubIFD1, "YCbCr4:4:4 (1 1)" in
    // SubIFD2.
    if let Some(exif) = sample("exiftool/t/images/DNG.dng") {
        let subsampling = |n| {
            let entry = exif
                .ifd(IfdKind::SubIfd(n))?
                .entry(Tag::Y_CB_CR_SUB_SAMPLING)?;
            Some(exifkit::value::FromValue::from_value(entry.value()).unwrap())
        };
        let found: Vec<YCbCrSubSampling> = (0..4).filter_map(subsampling).collect();
        assert!(found.contains(&YCbCrSubSampling::YCbCr420), "{found:?}");
        assert!(
            found.contains(&YCbCrSubSampling::Other {
                horizontal: 1,
                vertical: 1
            }),
            "{found:?}"
        );
    }
}

#[test]
fn cfa_pattern() {
    // ExifTool: "[Green,Red][Blue,Green]", sizes in the block's byte order.
    if let Some(exif) = sample("little_exif/issue_tests/resources/issue_000021/dsc22921.jpg") {
        let pattern = exif.cfa_pattern().unwrap().unwrap();
        use CfaColor::{Blue, Green, Red};
        assert_eq!(
            pattern,
            CfaPattern::new(2, 2, vec![Green, Red, Blue, Green]).unwrap()
        );
    }
    // ExifTool: "[Blue,Green][Green,Red]", sizes big-endian in a
    // little-endian block.
    if let Some(exif) = sample("exiftool/t/images/Nikon.nef") {
        let pattern = exif.cfa_pattern().unwrap().unwrap();
        assert_eq!(pattern.to_string(), "[Blue, Green] [Green, Red]");
    }
}

#[test]
fn gps_references() {
    // ExifTool: speed 0 km/h, image direction 211.2013423 and destination
    // bearing 31.2013245, both true north.
    if let Some(exif) = sample("exif-py/tests/resources/jpg/hdr/iphone_hdr_YES.jpg") {
        let gps = exif.gps();
        assert_eq!(
            gps.speed().unwrap(),
            Some(Speed {
                value: 0.0,
                unit: SpeedUnit::KilometersPerHour
            })
        );
        let direction = gps.image_direction().unwrap().unwrap();
        assert!((direction.degrees - 211.201_342_3).abs() < 1e-6);
        assert_eq!(direction.reference, NorthReference::True);
        let bearing = gps.destination_bearing().unwrap().unwrap();
        assert!((bearing.degrees - 31.201_324_5).abs() < 1e-6);
    }
    // ExifTool: speed 251.999815 km/h, track 34.223909 true north.
    if let Some(exif) = sample("exif-py/tests/resources/jxl/test_0001.jxl") {
        let gps = exif.gps();
        assert_eq!(gps.speed().unwrap().unwrap().value, 251.999_815);
        assert_eq!(
            gps.track().unwrap(),
            Some(Direction {
                degrees: 34.223_909,
                reference: NorthReference::True
            })
        );
    }
    // ExifTool: image direction 56, magnetic north.
    if let Some(exif) = sample("exif-py/tests/resources/jpg/mobile/HMD_Nokia_8.3_5G.jpg") {
        assert_eq!(
            exif.gps().image_direction().unwrap(),
            Some(Direction {
                degrees: 56.0,
                reference: NorthReference::Magnetic
            })
        );
    }
    // ExifTool: destination latitude 0 deg 0' 0.00" N.
    if let Some(exif) = sample("exif-py/tests/resources/jpg/tests/67-0_length_string.jpg") {
        assert_eq!(exif.gps().destination_latitude().unwrap(), Some(0.0));
        assert_eq!(exif.gps().destination_longitude().unwrap(), None);
    }
    // GPSImgDirection 0/0 (a zero denominator) is malformed, whatever the
    // empty GPSImgDirectionRef beside it.
    if let Some(exif) = sample(
        "little_exif/issue_tests/resources/issue_000006/\
         309465781-9420afb8-2a57-4bae-a188-a719f6d62b1f.JPG",
    ) {
        assert_eq!(
            exif.gps().image_direction(),
            Err(exifkit::value::ValueError::Invalid)
        );
    }
}
