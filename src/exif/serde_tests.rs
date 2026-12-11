use alloc::string::ToString;

use super::Exif;
use crate::ifd::IfdKind;
use crate::tag::Tag;
use crate::value::{DateTime, Offset, Rational, SubSec};

fn photo() -> Exif {
    let mut exif = Exif::new();
    exif.set_tag(Tag::MAKE, "Canon").unwrap();
    exif.set_tag(Tag::X_RESOLUTION, Rational::new(300, 1))
        .unwrap();
    exif.set_tag(Tag::GPS_LATITUDE_REF, "N").unwrap();
    exif.set_date_time_original(DateTime {
        year: 2024,
        month: 5,
        day: 1,
        hour: 12,
        minute: 30,
        second: 15,
        subsec: SubSec::parse("05").unwrap(),
        offset: Offset::parse("+09:00").unwrap(),
    })
    .unwrap();
    exif.set_thumbnail(Some(alloc::vec![0xFF, 0xD8, 0xFF, 0xD9]));
    exif
}

#[test]
fn a_model_round_trips() {
    let exif = photo();
    let json = serde_json::to_string(&exif).unwrap();
    let back: Exif = serde_json::from_str(&json).unwrap();
    assert_eq!(back, exif);
}

#[test]
fn layout_is_not_serialized() {
    let json = serde_json::to_value(photo()).unwrap();
    let keys: alloc::vec::Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(keys, ["byte_order", "ifds", "thumbnail"]);
    let entry = &json["ifds"][0]["entries"][0];
    assert_eq!(entry.as_object().unwrap().len(), 2, "{entry}");
}

#[test]
fn ifds_and_entries_come_back_sorted() {
    let mut json = serde_json::to_value(photo()).unwrap();
    let ifds = json["ifds"].as_array_mut().unwrap();
    ifds.reverse();
    let primary = ifds
        .iter_mut()
        .find(|ifd| ifd["kind"] == "Primary")
        .unwrap();
    let entries = primary["entries"].as_array_mut().unwrap();
    assert!(entries.len() > 1);
    entries.reverse();
    assert!(entries[0]["tag"]["id"].as_u64() > entries[1]["tag"]["id"].as_u64());
    let back: Exif = serde_json::from_value(json).unwrap();
    assert_eq!(back, photo());
}

#[test]
fn invalid_models_are_refused() {
    let json = serde_json::to_value(photo()).unwrap();

    let mut twice = json.clone();
    let first = twice["ifds"][0].clone();
    twice["ifds"].as_array_mut().unwrap().push(first);
    let err = serde_json::from_value::<Exif>(twice).unwrap_err();
    assert!(err.to_string().contains("same kind"), "{err}");

    // A GPS tag in IFD0.
    let mut misplaced = json;
    let gps = misplaced["ifds"]
        .as_array()
        .unwrap()
        .iter()
        .position(|ifd| ifd["kind"] == serde_json::json!({ "Gps": "Primary" }))
        .unwrap();
    let entry = misplaced["ifds"][gps]["entries"][0].clone();
    misplaced["ifds"][0]["entries"]
        .as_array_mut()
        .unwrap()
        .push(entry);
    let err = serde_json::from_value::<Exif>(misplaced).unwrap_err();
    assert!(err.to_string().contains("namespace"), "{err}");
}

#[test]
fn offsets_and_subsec_are_text() {
    let dt = photo().date_time_original().unwrap().unwrap();
    let json = serde_json::to_value(dt).unwrap();
    assert_eq!(json["offset"], "+09:00");
    assert_eq!(json["subsec"], "05");
    assert!(serde_json::from_str::<Offset>("\"9:00\"").is_err());
    assert!(serde_json::from_str::<SubSec>("\"5x\"").is_err());
    assert_eq!(
        IfdKind::Primary,
        serde_json::from_str("\"Primary\"").unwrap()
    );
}

#[test]
fn non_finite_floats_keep_their_bits() {
    use crate::ifd::Entry;
    use crate::tag::Namespace;
    use crate::value::Value;

    let payload = f64::from_bits(0x7ff8_0000_0000_0001);
    let mut exif = Exif::new();
    exif.insert(Entry::new(
        Tag::new(Namespace::Main, 0xC000),
        Value::Double(alloc::vec![1.5, payload, f64::NEG_INFINITY]),
    ))
    .unwrap();
    exif.insert(Entry::new(
        Tag::new(Namespace::Main, 0xC001),
        Value::Float(alloc::vec![f32::INFINITY, -0.0]),
    ))
    .unwrap();
    let json = serde_json::to_value(&exif).unwrap();
    let doubles = &json["ifds"][0]["entries"][0]["value"]["Double"];
    assert_eq!(doubles[0], 1.5);
    assert_eq!(doubles[1], "0x7ff8000000000001");
    assert_eq!(doubles[2], "0xfff0000000000000");
    let back: Exif = serde_json::from_value(json).unwrap();
    assert_eq!(back, exif);
    assert!(serde_json::from_str::<Exif>(
        r#"{"byte_order":"LittleEndian","ifds":[{"kind":"Primary","parent":null,"entries":[{"tag":{"ns":"Main","id":49152},"value":{"Double":["0x12"]}}],"duplicates":[]}],"thumbnail":null}"#
    )
    .is_err());
}

/// The model as JSON, with one IFD replaced by `ifd`.
fn with_ifd(ifd: serde_json::Value) -> Result<Exif, serde_json::Error> {
    let mut json = serde_json::to_value(photo()).unwrap();
    json["ifds"].as_array_mut().unwrap().push(ifd);
    serde_json::from_value(json)
}

fn ifd(kind: serde_json::Value, parent: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "kind": kind, "parent": parent, "entries": [], "duplicates": [] })
}

#[test]
fn ifds_the_writer_cannot_place_are_refused() {
    use serde_json::json;

    let refused = |ifd, why: &str| {
        let err = with_ifd(ifd).unwrap_err().to_string();
        assert!(err.contains(why), "{err}");
    };
    refused(ifd(json!({ "Chain": 0 }), json!(null)), "numbered from 2");
    refused(ifd(json!({ "Chain": 1 }), json!(null)), "numbered from 2");
    refused(
        ifd(json!({ "Interop": "Primary" }), json!("Primary")),
        "parent",
    );
    refused(
        ifd(json!({ "SubIfd": 0 }), json!({ "Gps": "Primary" })),
        "parent",
    );
    // A set's IFDs hang off their owner, which must be a page numbered
    // from 2 and in the model.
    refused(
        ifd(json!({ "Exif": { "Chain": 2 } }), json!("Primary")),
        "parent",
    );
    refused(
        ifd(json!({ "Gps": { "Chain": 1 } }), json!("Thumbnail")),
        "numbered from 2",
    );
    refused(
        ifd(json!({ "Exif": { "SubIfd": 4 } }), json!({ "SubIfd": 4 })),
        "not linked",
    );
    refused(
        ifd(json!({ "SubIfd": 0 }), json!({ "SubIfd": 0 })),
        "parent",
    );
    refused(
        ifd(json!({ "SubIfd": 0 }), json!({ "Chain": 3 })),
        "not linked",
    );

    // Two SubIFDs that hang off each other.
    let mut json = serde_json::to_value(photo()).unwrap();
    let ifds = json["ifds"].as_array_mut().unwrap();
    ifds.push(ifd(json!({ "SubIfd": 0 }), json!({ "SubIfd": 1 })));
    ifds.push(ifd(json!({ "SubIfd": 1 }), json!({ "SubIfd": 0 })));
    let err = serde_json::from_value::<Exif>(json)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not linked"), "{err}");

    // What a read gives is accepted: nested SubIFDs, and a later page.
    let mut json = serde_json::to_value(photo()).unwrap();
    let ifds = json["ifds"].as_array_mut().unwrap();
    ifds.push(ifd(json!({ "SubIfd": 0 }), json!("Primary")));
    ifds.push(ifd(json!({ "SubIfd": 1 }), json!({ "SubIfd": 0 })));
    ifds.push(ifd(json!({ "Chain": 2 }), json!(null)));
    // And a page's or SubIFD's own Exif, Interop and GPS IFDs.
    ifds.push(ifd(
        json!({ "Exif": { "Chain": 2 } }),
        json!({ "Chain": 2 }),
    ));
    ifds.push(ifd(
        json!({ "Interop": { "Chain": 2 } }),
        json!({ "Exif": { "Chain": 2 } }),
    ));
    ifds.push(ifd(
        json!({ "Gps": { "SubIfd": 1 } }),
        json!({ "SubIfd": 1 }),
    ));
    serde_json::from_value::<Exif>(json).unwrap();

    // A page after a gap in the chain: the writer cannot link it.
    refused(ifd(json!({ "Chain": 3 }), json!(null)), "not linked");
    let mut json = serde_json::to_value(Exif::new()).unwrap();
    json["ifds"]
        .as_array_mut()
        .unwrap()
        .push(ifd(json!({ "Chain": 2 }), json!(null)));
    let err = serde_json::from_value::<Exif>(json)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not linked"), "{err}");
}

#[test]
fn entries_a_read_never_gives_are_refused() {
    use serde_json::json;

    let primary = |entry| {
        let mut json = serde_json::to_value(photo()).unwrap();
        json["ifds"][0]["entries"]
            .as_array_mut()
            .unwrap()
            .push(entry);
        serde_json::from_value::<Exif>(json).map_err(|e| e.to_string())
    };
    let unknown = |type_id: u16| {
        json!({
            "tag": { "ns": "Main", "id": 0xC123 },
            "value": { "Unknown": { "type_id": type_id, "count": 1, "field": [0, 0, 0, 0] } },
        })
    };
    let err = primary(json!({
        "tag": { "ns": "Main", "id": 0x8769 },
        "value": { "Long": [26] },
    }))
    .unwrap_err();
    assert!(err.contains("pointer"), "{err}");
    let err = primary(unknown(3)).unwrap_err();
    assert!(err.contains("type id"), "{err}");
    // A type id a read cannot decode is what `Unknown` is for.
    primary(unknown(99)).unwrap();
}

#[test]
fn a_thumbnails_ifd1_can_be_a_subifd_parent() {
    let json = serde_json::json!({
        "byte_order": "LittleEndian",
        "ifds": [ifd(serde_json::json!({ "SubIfd": 0 }), serde_json::json!("Thumbnail"))],
        "thumbnail": [255, 216, 255, 217],
    });
    let exif: Exif = serde_json::from_value(json).unwrap();
    assert!(exif.ifd(IfdKind::Thumbnail).is_some());
}

#[cfg(feature = "std")]
#[test]
fn a_long_subifd_chain_is_checked_quickly() {
    // Each SubIFD hangs off the one before: walking every path anew
    // would take millions of steps.
    let mut json = serde_json::to_value(Exif::new()).unwrap();
    let ifds = json["ifds"].as_array_mut().unwrap();
    ifds.push(ifd(
        serde_json::json!({ "SubIfd": 0 }),
        serde_json::json!("Primary"),
    ));
    for n in 1..3000u16 {
        ifds.push(ifd(
            serde_json::json!({ "SubIfd": n }),
            serde_json::json!({ "SubIfd": n - 1 }),
        ));
    }
    let started = std::time::Instant::now();
    serde_json::from_value::<Exif>(json).unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < core::time::Duration::from_secs(1),
        "took {elapsed:?}"
    );
}

#[test]
fn a_thumbnail_gets_its_ifd1() {
    let json = serde_json::json!({
        "byte_order": "LittleEndian",
        "ifds": [],
        "thumbnail": [255, 216, 255, 217],
    });
    let exif: Exif = serde_json::from_value(json).unwrap();
    assert!(exif.ifd(IfdKind::Thumbnail).is_some());
    let mut built = Exif::new();
    built.set_thumbnail(Some(alloc::vec![255, 216, 255, 217]));
    assert_eq!(exif, built);
}

#[test]
fn only_the_text_a_value_writes_is_read() {
    for text in ["\"5 \"", "\"5\\u0000\"", "\"\""] {
        assert!(serde_json::from_str::<SubSec>(text).is_err(), "{text}");
    }
    for text in ["\"+09:00 \"", "\"+09:00\\u0000\"", "\"\""] {
        assert!(serde_json::from_str::<Offset>(text).is_err(), "{text}");
    }
    assert_eq!(
        serde_json::from_str::<Offset>("\"-03:30\"").unwrap(),
        Offset::from_minutes(-210).unwrap()
    );
}

#[test]
fn value_enums_are_the_numbers_tags_hold() {
    use crate::tag::Orientation;

    assert_eq!(serde_json::to_string(&Orientation::Rotate90).unwrap(), "6");
    assert_eq!(
        serde_json::from_str::<Orientation>("6").unwrap(),
        Orientation::Rotate90
    );
    assert_eq!(serde_json::to_string(&Orientation::Other(9)).unwrap(), "9");
    assert_eq!(
        serde_json::from_str::<Orientation>("9").unwrap(),
        Orientation::Other(9)
    );
}

#[test]
fn a_binary_format_keeps_every_float() {
    use crate::ifd::Entry;
    use crate::tag::Namespace;
    use crate::value::Value;

    let mut exif = photo();
    exif.insert(Entry::new(
        Tag::new(Namespace::Main, 0xC000),
        Value::Double(alloc::vec![1.5, f64::from_bits(0x7ff8_0000_0000_0001)]),
    ))
    .unwrap();
    exif.insert(Entry::new(
        Tag::new(Namespace::Main, 0xC001),
        Value::Float(alloc::vec![f32::NAN, 0.1]),
    ))
    .unwrap();
    let bytes = postcard::to_allocvec(&exif).unwrap();
    let back: Exif = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(back, exif);
    // The dates and offsets, as text, read back too.
    assert_eq!(back.date_time_original(), photo().date_time_original());
}

#[test]
fn floats_read_back_only_as_written() {
    let value = |json: &str| serde_json::from_str::<crate::value::Value>(json);
    // Too large for a FLOAT, but fine for a DOUBLE.
    assert!(value(r#"{"Float":[1e300]}"#).is_err());
    assert!(value(r#"{"Double":[1e300]}"#).is_ok());
    // Hex only for NaN and infinity, and only in lowercase.
    assert!(value(r#"{"Double":["0x3ff0000000000000"]}"#).is_err());
    assert!(value(r#"{"Float":["0x7FC00000"]}"#).is_err());
    assert!(value(r#"{"Float":["0x7fc00000"]}"#).is_ok());
}

#[test]
fn encoded_text_must_match_its_encoding() {
    use crate::value::EncodedText;

    let text = |json: &str| serde_json::from_str::<EncodedText>(json);
    let good = EncodedText::parse(
        b"ASCII\0\0\0hello",
        crate::tiff::ByteOrder::LittleEndian,
        crate::value::UnicodeForm::Utf8,
    )
    .unwrap();
    let json = serde_json::to_string(&good).unwrap();
    assert_eq!(text(&json).unwrap(), good);
    // Shorter than a prefix.
    assert!(
        text(r#"{"encoding":"Invalid","data":[104,105],"order":"LittleEndian","unicode":"Utf8"}"#)
            .is_err()
    );
    // Bytes that start with a valid prefix are not `Invalid`.
    assert!(
        text(
            r#"{"encoding":"Invalid","data":[65,83,67,73,73,0,0,0,104],"order":"LittleEndian","unicode":"Utf8"}"#
        )
        .is_err()
    );
}

#[test]
fn other_with_a_named_number_reads_back_named() {
    use crate::tag::Orientation;

    let json = serde_json::to_string(&Orientation::Other(6)).unwrap();
    assert_eq!(
        serde_json::from_str::<Orientation>(&json).unwrap(),
        Orientation::Rotate90
    );
}

#[test]
fn packed_values_round_trip() {
    use crate::tag::{CfaColor, ColorComponent};
    use crate::value::{CfaPattern, ComponentsConfiguration, Flash, YCbCrSubSampling};

    // As the stored SHORT: reserved flash bits survive, and only bits 7
    // to 15 of `reserved` are carried.
    let flash = Flash::from_u16(0x26F1);
    let json = serde_json::to_string(&flash).unwrap();
    assert_eq!(json, "9969");
    assert_eq!(serde_json::from_str::<Flash>(&json).unwrap(), flash);
    let stray = Flash {
        reserved: 0xFFFF,
        ..Flash::default()
    };
    assert_eq!(serde_json::to_string(&stray).unwrap(), "65408");

    let components = ComponentsConfiguration::from_bytes([1, 2, 3, 9]);
    let json = serde_json::to_string(&components).unwrap();
    assert_eq!(json, "[1,2,3,9]");
    assert_eq!(
        serde_json::from_str::<ComponentsConfiguration>(&json).unwrap(),
        components
    );
    assert_eq!(components.0[3], ColorComponent::Other(9));

    // As the two SHORTs, so a defined pair reads back named.
    let subsampling = YCbCrSubSampling::YCbCr422;
    assert_eq!(serde_json::to_string(&subsampling).unwrap(), "[2,1]");
    assert_eq!(
        serde_json::from_str::<YCbCrSubSampling>("[1,1]").unwrap(),
        YCbCrSubSampling::from_shorts([1, 1])
    );

    let pattern = CfaPattern::new(2, 1, alloc::vec![CfaColor::Red, CfaColor::Other(9)]).unwrap();
    let json = serde_json::to_string(&pattern).unwrap();
    assert_eq!(json, r#"{"columns":2,"rows":1,"colors":[0,9]}"#);
    assert_eq!(serde_json::from_str::<CfaPattern>(&json).unwrap(), pattern);
    // Sizes that do not match the colors are refused.
    assert!(serde_json::from_str::<CfaPattern>(r#"{"columns":2,"rows":2,"colors":[0]}"#).is_err());
}

#[test]
fn gps_measurements_round_trip() {
    use crate::value::{Direction, NorthReference, Speed, SpeedUnit};

    let speed = Speed {
        value: 12.5,
        unit: SpeedUnit::Knots,
    };
    let json = serde_json::to_string(&speed).unwrap();
    assert_eq!(serde_json::from_str::<Speed>(&json).unwrap(), speed);
    let direction = Direction {
        degrees: 180.25,
        reference: NorthReference::Magnetic,
    };
    let json = serde_json::to_string(&direction).unwrap();
    assert_eq!(serde_json::from_str::<Direction>(&json).unwrap(), direction);
}
