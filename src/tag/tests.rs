use alloc::string::ToString;

use super::*;

#[test]
fn versions_parse_and_compare_as_decimals() {
    let parse = |s: &str| Version::from_digits(s.as_bytes());
    assert_eq!(parse("0232"), Some(Version::new(2, 32)));
    assert_eq!(parse("0230"), Some(Version::new(2, 30)));
    assert_eq!(parse("0300"), Some(Version::new(3, 0)));
    assert_eq!(parse("0310"), Some(Version::new(3, 10)));
    assert_eq!(parse("0310\0"), Some(Version::new(3, 10)));
    assert_eq!(parse("030"), None);
    assert_eq!(parse("03a0"), None);
    assert!(parse("0221") < parse("0230"));
    assert!(parse("0230") < parse("0231"));
    assert!(parse("0232") < parse("0300"));
}

#[test]
fn table_is_sorted_and_unique() {
    assert!(TAGS.windows(2).all(|w| w[0].tag < w[1].tag));
    assert!(NAMES.windows(2).all(|w| w[0].0 < w[1].0));
}

#[test]
fn layout_tags_are_layout() {
    // What a re-encode changes: the tags elide (#14) keeps for a TIFF.
    for name in [
        "NewSubfileType",
        "SubfileType",
        "ImageWidth",
        "ImageLength",
        "BitsPerSample",
        "Compression",
        "PhotometricInterpretation",
        "FillOrder",
        "StripOffsets",
        "SamplesPerPixel",
        "RowsPerStrip",
        "StripByteCounts",
        "PlanarConfiguration",
        "Predictor",
        "ColorMap",
        "TileWidth",
        "TileLength",
        "TileOffsets",
        "TileByteCounts",
        "ExtraSamples",
        "SampleFormat",
        "JPEGTables",
        "YCbCrCoefficients",
        "YCbCrSubSampling",
        "YCbCrPositioning",
        "ReferenceBlackWhite",
        "JPEGInterchangeFormat",
        "JPEGInterchangeFormatLength",
    ] {
        let tag = Tag::from_name(name).unwrap_or_else(|| panic!("{name} is not in the table"));
        assert_eq!(tag.category(), Some(Category::Layout), "{name}");
    }
    assert_eq!(Tag::ORIENTATION.category(), Some(Category::Image));
    assert_eq!(Tag::new(Namespace::Main, 0xC000).category(), None);
}

#[test]
fn groups_a_redaction_clears_together() {
    let all = |category: Category| -> alloc::vec::Vec<&str> {
        Tag::all()
            .filter(|info| info.category() == category)
            .map(|info| info.name())
            .collect()
    };
    let time = all(Category::Time);
    for name in [
        "DateTime",
        "DateTimeOriginal",
        "OffsetTimeOriginal",
        "SubSecTimeDigitized",
    ] {
        assert!(time.contains(&name), "{name}");
    }
    let device = all(Category::Device);
    for name in [
        "Make",
        "Model",
        "BodySerialNumber",
        "LensMake",
        "LensModel",
        "LensSerialNumber",
    ] {
        assert!(device.contains(&name), "{name}");
    }
    // GPS time goes with the GPS fix.
    assert_eq!(Tag::GPS_DATE_STAMP.category(), Some(Category::Location));
    assert_eq!(Tag::GPS_TIME_STAMP.category(), Some(Category::Location));
}

#[test]
fn lookup_by_tag_and_name() {
    for info in Tag::all() {
        assert_eq!(info.tag().info().map(|i| i.name()), Some(info.name()));
        assert_eq!(Tag::from_name(info.name()), Some(info.tag()));
        if let Some(alias) = info.alias() {
            assert_eq!(Tag::from_name(alias), Some(info.tag()));
        }
    }
    assert_eq!(Tag::from_name("CreateDate"), Some(Tag::DATE_TIME_DIGITIZED));
    assert_eq!(
        Tag::new(Namespace::Main, 0xFFFF).info().map(|i| i.name()),
        None
    );
}

#[test]
fn namespaces_keep_overlapping_ids_apart() {
    assert_eq!(Tag::GPS_LATITUDE_REF.id(), Tag::INTEROPERABILITY_INDEX.id());
    assert_ne!(Tag::GPS_LATITUDE_REF, Tag::INTEROPERABILITY_INDEX);
}

#[test]
fn enums_round_trip() {
    assert_eq!(Orientation::from_u16(6), Orientation::Rotate90);
    assert_eq!(u16::from(Orientation::Rotate90), 6);
    assert_eq!(Orientation::from_u16(99), Orientation::Other(99));
    assert_eq!(LightSource::from_u16(34), LightSource::WarmWhiteLed);
}

#[test]
fn string_kinds() {
    let kind = |tag: Tag| tag.info().and_then(TagInfo::string_kind);
    assert_eq!(kind(Tag::DATE_TIME), Some(StringKind::Ascii));
    assert_eq!(kind(Tag::ARTIST), Some(StringKind::AsciiOrUtf8));
    assert_eq!(
        kind(Tag::DEVELOPMENT_TYPE_DESCRIPTION),
        Some(StringKind::Utf8)
    );
    assert_eq!(kind(Tag::ORIENTATION), None);
    // DC-008-2026 Table 18: serial numbers are ASCII only.
    assert_eq!(kind(Tag::BODY_SERIAL_NUMBER), Some(StringKind::Ascii));
    assert_eq!(kind(Tag::LENS_SERIAL_NUMBER), Some(StringKind::Ascii));
}

#[test]
fn spec_corrections() {
    // Table 18 says RATIONAL; the definition in section 4.6.6.7.41 says SHORT.
    let gain = Tag::GAIN_CONTROL.info().map(|i| i.types());
    assert_eq!(gain, Some(&[Type::Short][..]));
    // Exif 3.0 redefined GPSAltitudeRef and added the sea-level values.
    assert_eq!(AltitudeRef::from_u16(2), AltitudeRef::AboveSeaLevel);
    assert_eq!(
        Tag::GPS_ALTITUDE_REF.info().and_then(|i| i.describe(1)),
        Some("Negative ellipsoidal height (below the ellipsoidal surface)")
    );
}

#[test]
fn tags_parse_from_names() {
    assert_eq!("Orientation".parse::<Tag>(), Ok(Tag::ORIENTATION));
    assert_eq!("NoSuchTag".parse::<Tag>(), Err(UnknownTag));
    assert_eq!(UnknownTag.to_string(), "unknown tag name");
}

#[test]
fn versions_display_as_decimals() {
    for (version, shown) in [
        (Version::new(2, 30), "2.3"),
        (Version::new(2, 32), "2.32"),
        (Version::new(3, 0), "3.0"),
        (Version::new(3, 10), "3.1"),
        (Version::new(2, 1), "2.01"),
        // Out of range: the raw minor, not a misleading decimal.
        (Version::new(2, 100), "2.100"),
        (Version::new(2, 255), "2.255"),
    ] {
        assert_eq!(version.to_string(), shown);
    }
}
