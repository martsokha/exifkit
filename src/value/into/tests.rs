use alloc::string::ToString;
use alloc::vec::Vec;

use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::ifd::{Entry, IfdKind};
use crate::tag::{FileSource, Orientation, Tag};
use crate::value::{
    Copyright, DateTime, EncodedText, Offset, Rational, SubSec, UnicodeForm, Value, ValueError,
};
use crate::{ExifReader, ExifWriter, tag};

fn exif_version(exif: &Exif) -> Option<Vec<u8>> {
    match exif.ifd(IfdKind::EXIF)?.entry(Tag::EXIF_VERSION)?.value() {
        Value::Undefined(v) => Some(v.to_vec()),
        _ => None,
    }
}

fn invalid(result: Result<Option<Value>>) -> Option<ValueError> {
    match result {
        Err(Error::InvalidValue { error, .. }) => Some(error),
        _ => None,
    }
}

#[test]
fn integers_take_the_tags_type() {
    let mut exif = Exif::new();
    exif.set_tag(Tag::ORIENTATION, Orientation::Rotate180)
        .unwrap();
    assert_eq!(
        exif.entry(Tag::ORIENTATION).unwrap().value(),
        &Value::Short([3].into())
    );
    // The table's preferred type first: ImageWidth prefers LONG.
    exif.set_tag(Tag::IMAGE_WIDTH, 640u32).unwrap();
    assert_eq!(
        exif.entry(Tag::IMAGE_WIDTH).unwrap().value(),
        &Value::Long([640].into())
    );
    // A preferred type the value does not fit is passed over: SubjectArea is
    // SHORT only, so a big value has nowhere to go.
    assert_eq!(
        invalid(exif.set_tag(Tag::SUBJECT_AREA, [70_000u32, 1])),
        Some(ValueError::OutOfRange)
    );
    // A rational-only tag takes n/1.
    exif.set_tag(Tag::X_RESOLUTION, 300u16).unwrap();
    assert_eq!(
        exif.entry(Tag::X_RESOLUTION).unwrap().value(),
        &Value::Rational([Rational::new(300, 1)].into())
    );
    // A single-byte UNDEFINED enum.
    exif.set_tag(Tag::FILE_SOURCE, FileSource::Dsc).unwrap();
    assert_eq!(
        exif.entry(Tag::FILE_SOURCE).unwrap().value(),
        &Value::Undefined([3].into())
    );
    assert_eq!(
        exif.get_tag::<FileSource>(Tag::FILE_SOURCE).unwrap(),
        Some(FileSource::Dsc)
    );
    // Too big for SHORT, and SHORT is all Orientation allows.
    assert_eq!(
        invalid(exif.set_tag(Tag::ORIENTATION, 70_000u32)),
        Some(ValueError::OutOfRange)
    );
}

#[test]
fn unsigned_integers_take_a_signed_only_type() {
    use crate::value::SRational;

    let mut exif = Exif::new();
    exif.set_tag(Tag::TEMPERATURE, 20u8).unwrap();
    assert_eq!(
        exif.entry(Tag::TEMPERATURE).unwrap().value(),
        &Value::SRational([SRational::new(20, 1)].into())
    );
    exif.set_tag(Tag::EXPOSURE_BIAS_VALUE, 1u32).unwrap();
    assert_eq!(
        exif.entry(Tag::EXPOSURE_BIAS_VALUE).unwrap().value(),
        &Value::SRational([SRational::new(1, 1)].into())
    );
    // As the signed value would.
    let mut signed = Exif::new();
    signed.set_tag(Tag::TEMPERATURE, 20i32).unwrap();
    assert_eq!(signed.entry(Tag::TEMPERATURE), exif.entry(Tag::TEMPERATURE));
    // Too big for SRATIONAL's i32.
    assert_eq!(
        invalid(exif.set_tag(Tag::TEMPERATURE, u32::MAX)),
        Some(ValueError::OutOfRange)
    );
    // A tag taking no integer still refuses one.
    assert!(matches!(
        invalid(exif.set_tag(Tag::ARTIST, 1u8)),
        Some(ValueError::WrongType { .. })
    ));
}

#[test]
fn encoded_text_cannot_contain_nul() {
    let mut exif = Exif::new();
    for tag in [
        Tag::USER_COMMENT,
        Tag::GPS_PROCESSING_METHOD,
        Tag::GPS_AREA_INFORMATION,
    ] {
        // A trailing NUL, too, ASCII or not: a string is not padded.
        for text in ["a\0b", "hi\0", "é\0"] {
            assert_eq!(
                invalid(exif.set_tag(tag, text)),
                Some(ValueError::Invalid),
                "{tag} {text:?}"
            );
        }
        assert!(exif.entry(tag).is_none(), "{tag}");
    }
    // Bytes given as they are stay unchecked.
    let raw = b"ASCII\0\0\0a\0b".to_vec();
    exif.set_tag(Tag::USER_COMMENT, Value::Undefined(raw.clone().into()))
        .unwrap();
    assert_eq!(
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        &Value::Undefined(raw.into())
    );
}

#[test]
fn values_are_checked_against_the_table() {
    let mut exif = Exif::new();
    // Not a defined enumeration value.
    assert_eq!(
        invalid(exif.set_tag(Tag::ORIENTATION, 42u16)),
        Some(ValueError::OutOfRange)
    );
    assert_eq!(
        invalid(exif.set_tag(Tag::FILE_SOURCE, 9u8)),
        Some(ValueError::OutOfRange)
    );
    // GPSLatitude is three rationals.
    assert_eq!(
        invalid(exif.set_tag(Tag::GPS_LATITUDE, Rational::new(1, 1))),
        Some(ValueError::CountNotAllowed { found: 1 })
    );
    exif.set_tag(
        Tag::GPS_LATITUDE,
        [
            Rational::new(50, 1),
            Rational::new(27, 1),
            Rational::new(0, 1),
        ],
    )
    .unwrap();
    // A float never becomes a rational implicitly.
    assert!(matches!(
        invalid(exif.set_tag(Tag::EXPOSURE_TIME, 0.004f64)),
        Some(ValueError::WrongType { .. })
    ));
    // A raw Value is checked too.
    assert!(matches!(
        invalid(exif.set_tag(Tag::ORIENTATION, Value::Long([1].into()))),
        Some(ValueError::WrongType { .. })
    ));
    // Computed tags are refused, as by insert.
    assert!(matches!(
        exif.set_tag(Tag::STRIP_OFFSETS, 8u32),
        Err(Error::InvalidEntry { .. })
    ));
    // Failures leave the model alone.
    assert!(exif.entry(Tag::ORIENTATION).is_none());
    // Unknown tags are stored unchecked.
    let unknown = Tag::new(crate::tag::Namespace::Main, 0xC0DE);
    exif.set_tag(unknown, 7u16).unwrap();
    assert_eq!(
        exif.entry(unknown).unwrap().value(),
        &Value::Short([7].into())
    );
}

#[test]
fn text_picks_ascii_or_utf8_and_raises_the_version() {
    let mut exif = Exif::new();
    exif.set_tag(Tag::ARTIST, "Jane Doe").unwrap();
    assert_eq!(
        exif.entry(Tag::ARTIST).unwrap().value(),
        &Value::ascii("Jane Doe")
    );
    assert_eq!(exif_version(&exif), None, "ASCII needs no version");
    exif.ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::EXIF_VERSION,
            Value::Undefined(b"0232".into()),
        ))
        .unwrap();
    let previous = exif.set_tag(Tag::ARTIST, "Олена").unwrap();
    assert_eq!(previous, Some(Value::ascii("Jane Doe")));
    assert_eq!(
        exif.entry(Tag::ARTIST).unwrap().value(),
        &Value::utf8("Олена")
    );
    assert_eq!(exif_version(&exif).as_deref(), Some(&b"0300"[..]));
    // Serial numbers are ASCII only, even in Exif 3.1.
    assert!(matches!(
        invalid(exif.set_tag(Tag::BODY_SERIAL_NUMBER, "№1")),
        Some(ValueError::WrongType { .. })
    ));
    // NUL would end the string early.
    assert_eq!(
        invalid(exif.set_tag(Tag::ARTIST, "a\0b")),
        Some(ValueError::Invalid)
    );
    // An UNDEFINED tag takes the bytes as they are.
    exif.set_tag(Tag::EXIF_VERSION, "0310").unwrap();
    assert_eq!(exif_version(&exif).as_deref(), Some(&b"0310"[..]));
    // A later version is never lowered.
    exif.set_tag(Tag::IMAGE_DESCRIPTION, "Café").unwrap();
    assert_eq!(exif_version(&exif).as_deref(), Some(&b"0310"[..]));
}

#[test]
fn exif_3_tags_raise_the_version() {
    let mut exif = Exif::new();
    exif.set_tag(Tag::DEVELOPMENT_TYPE_DESCRIPTION, "raw")
        .unwrap();
    // UTF-8 is the only type this tag allows, ASCII text or not.
    assert_eq!(
        exif.entry(Tag::DEVELOPMENT_TYPE_DESCRIPTION)
            .unwrap()
            .value(),
        &Value::utf8("raw")
    );
    assert_eq!(exif_version(&exif).as_deref(), Some(&b"0300"[..]));
}

#[test]
fn date_times_write_all_three_tags() {
    let mut exif = Exif::new();
    let mut taken = DateTime::parse("2026:01:30 12:34:56").unwrap().unwrap();
    taken.subsec = SubSec::parse("120").unwrap();
    taken.offset = Offset::from_minutes(9 * 60);
    exif.set_date_time_original(taken).unwrap();
    assert_eq!(exif.date_time_original().unwrap(), Some(taken));
    assert_eq!(
        exif.entry(Tag::OFFSET_TIME_ORIGINAL).unwrap().value(),
        &Value::ascii("+09:00")
    );
    // Dropping the parts removes their tags, so nothing stale remains.
    let plain = DateTime {
        subsec: None,
        offset: None,
        ..taken
    };
    exif.set_date_time_original(plain).unwrap();
    assert_eq!(exif.date_time_original().unwrap(), Some(plain));
    assert!(exif.entry(Tag::SUB_SEC_TIME_ORIGINAL).is_none());
    assert!(exif.entry(Tag::OFFSET_TIME_ORIGINAL).is_none());
    // An impossible date changes nothing.
    let bad = DateTime { month: 13, ..taken };
    assert!(exif.set_date_time_original(bad).is_err());
    assert_eq!(exif.date_time_original().unwrap(), Some(plain));
}

#[test]
fn date_times_are_the_main_images() {
    let page_tags = [
        (Tag::SUB_SEC_TIME, Value::ascii("25")),
        (Tag::OFFSET_TIME, Value::ascii("+02:00")),
    ];
    for page in [IfdKind::Chain(2), IfdKind::SubIfd(0)] {
        let mut exif = Exif::new();
        let ifd = exif.ifd_mut(page);
        ifd.insert(Entry::new(
            Tag::DATE_TIME,
            Value::ascii("2020:01:01 00:00:00"),
        ))
        .unwrap();
        for (tag, value) in page_tags.clone() {
            ifd.insert(Entry::new(tag, value)).unwrap();
        }
        // Another page's companions are not the main image's.
        let plain = DateTime::parse("2026:01:30 12:34:56").unwrap().unwrap();
        exif.set_tag(Tag::DATE_TIME, plain).unwrap();
        assert_eq!(exif.date_time().unwrap(), Some(plain), "{page}");
        // Setting the main image's time leaves the page's alone.
        exif.set_date_time(plain).unwrap();
        assert_eq!(exif.date_time().unwrap(), Some(plain), "{page}");
        let ifd = exif.ifd(page).unwrap();
        for (tag, value) in &page_tags {
            assert_eq!(
                ifd.entry(*tag).map(Entry::value),
                Some(value),
                "{page} {tag}"
            );
        }
        // The main image's own companions go.
        exif.set_tag(Tag::SUB_SEC_TIME, "5").unwrap();
        exif.set_date_time(plain).unwrap();
        assert!(
            exif.ifd(IfdKind::EXIF)
                .unwrap()
                .entry(Tag::SUB_SEC_TIME)
                .is_none()
        );
        assert!(exif.ifd(page).unwrap().entry(Tag::SUB_SEC_TIME).is_some());
    }
    // Without a main image's date, another page's is not taken.
    let mut exif = Exif::new();
    exif.ifd_mut(IfdKind::Chain(2))
        .insert(Entry::new(
            Tag::DATE_TIME,
            Value::ascii("2020:01:01 00:00:00"),
        ))
        .unwrap();
    assert_eq!(exif.date_time().unwrap(), None);
}

#[test]
fn encoded_text_and_copyright_round_trip() {
    // A model read from a big-endian block keeps that order, which UTF-8
    // text does not depend on.
    let big_endian = ExifReader::new()
        .read(crate::test_util::files::EMPTY_TIFF_BE)
        .unwrap()
        .0;
    for mut model in [Exif::new(), big_endian] {
        for text in ["hello", "привіт 👋"] {
            model
                .set_tag(Tag::USER_COMMENT, EncodedText::new(text))
                .unwrap();
            let back = model.get(tag::USER_COMMENT).unwrap().unwrap();
            assert_eq!(back.text().as_deref(), Some(text));
        }
    }
    let mut exif = Exif::new();
    // Plain text gets the ASCII prefix, so the getter reads it back.
    exif.set_tag(Tag::USER_COMMENT, "hi").unwrap();
    assert_eq!(
        exif.get(tag::USER_COMMENT)
            .unwrap()
            .unwrap()
            .text()
            .as_deref(),
        Some("hi")
    );
    assert_eq!(exif_version(&exif), None);
    // ExifVersion still takes the bytes as they are.
    exif.set_tag(Tag::EXIF_VERSION, "0300").unwrap();
    let copyright = Copyright {
        photographer: None,
        editor: Some("Editor".to_string()),
    };
    exif.set_tag(Tag::COPYRIGHT, copyright.clone()).unwrap();
    assert_eq!(
        exif.entry(Tag::COPYRIGHT).unwrap().value(),
        &Value::Ascii(b" \0Editor\0".into())
    );
    assert_eq!(exif.get(tag::COPYRIGHT).unwrap(), Some(copyright));
    // "©" needs UTF-8, which Exif 3.0 allows for Copyright.
    let copyright = Copyright {
        photographer: Some("© 2026 Олена".to_string()),
        editor: Some("Editor".to_string()),
    };
    exif.set_tag(Tag::COPYRIGHT, copyright.clone()).unwrap();
    assert!(matches!(
        exif.entry(Tag::COPYRIGHT).unwrap().value(),
        Value::Utf8(_)
    ));
    assert_eq!(exif.get(tag::COPYRIGHT).unwrap(), Some(copyright));
    assert_eq!(exif_version(&exif).as_deref(), Some(&b"0300"[..]));
}

#[test]
fn unicode_user_comments_are_utf8_and_raise_the_version() {
    for text in ["é…", "Ā", "中"] {
        let mut set_typed = Exif::new();
        set_typed
            .set_tag(Tag::USER_COMMENT, EncodedText::new(text))
            .unwrap();
        let mut set_str = Exif::new();
        set_str.set_tag(Tag::USER_COMMENT, text).unwrap();
        for exif in [set_typed, set_str] {
            let mut expected = b"UNICODE\0".to_vec();
            expected.extend_from_slice(text.as_bytes());
            assert_eq!(
                exif.entry(Tag::USER_COMMENT).unwrap().value(),
                &Value::Undefined(expected.into())
            );
            assert_eq!(exif_version(&exif).as_deref(), Some(&b"0300"[..]));
            let back = exif.get(tag::USER_COMMENT).unwrap().unwrap();
            assert_eq!(back.text().as_deref(), Some(text));
        }
    }
    // UTF-16 given as bytes is not UTF-8 text: the version stays.
    let mut exif = Exif::new();
    exif.set_tag(
        Tag::USER_COMMENT,
        Value::Undefined(b"UNICODE\0H\0i\0".into()),
    )
    .unwrap();
    assert_eq!(exif_version(&exif), None);
    assert_eq!(
        exif.get(tag::USER_COMMENT)
            .unwrap()
            .unwrap()
            .text()
            .as_deref(),
        Some("Hi")
    );
}

#[test]
fn parsed_utf16_text_is_set_as_utf8() {
    // UTF-16 LE "中", whose bytes alone are UTF-8 "-N", parsed from a model
    // before 3.0, set on another: it is stored as UTF-8, which raises the
    // model, and reads back the same.
    let parsed = EncodedText::parse(
        b"UNICODE\0\x2D\x4E",
        crate::tiff::ByteOrder::LittleEndian,
        UnicodeForm::Utf16,
    )
    .unwrap();
    let mut exif = Exif::new();
    exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0232".into()))
        .unwrap();
    exif.set_tag(Tag::USER_COMMENT, parsed).unwrap();
    assert_eq!(
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        &Value::Undefined("UNICODE\0中".as_bytes().into())
    );
    assert_eq!(exif_version(&exif).as_deref(), Some(&b"0300"[..]));
    assert_eq!(
        exif.get(tag::USER_COMMENT)
            .unwrap()
            .unwrap()
            .text()
            .as_deref(),
        Some("中")
    );
}

#[test]
fn parsed_utf16_ascii_text_is_set_as_ascii() {
    // UTF-16 LE "Hi" parsed from a model before 3.0, set on another: ASCII
    // text gets the ASCII code, which needs no version raise.
    let parsed = EncodedText::parse(
        b"UNICODE\0H\0i\0",
        crate::tiff::ByteOrder::LittleEndian,
        UnicodeForm::Utf16,
    )
    .unwrap();
    let mut exif = Exif::new();
    exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0232".into()))
        .unwrap();
    exif.set_tag(Tag::USER_COMMENT, parsed).unwrap();
    assert_eq!(
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        &Value::Undefined(b"ASCII\0\0\0Hi".into())
    );
    assert_eq!(exif_version(&exif).as_deref(), Some(&b"0232"[..]));
    assert_eq!(
        exif.get(tag::USER_COMMENT)
            .unwrap()
            .unwrap()
            .text()
            .as_deref(),
        Some("Hi")
    );
}

#[test]
fn encoded_text_cut_by_nul_is_refused() {
    let mut exif = Exif::new();
    let order = exif.byte_order();
    assert_eq!(
        invalid(exif.set_tag(Tag::USER_COMMENT, EncodedText::new("a\0b"))),
        Some(ValueError::Invalid)
    );
    assert!(exif.entry(Tag::USER_COMMENT).is_none());
    // A parsed value with trailing padding round-trips.
    let padded = b"ASCII\0\0\0hi\0\0\0".to_vec();
    let parsed = EncodedText::parse(&padded, order, UnicodeForm::Utf16).unwrap();
    exif.set_tag(Tag::USER_COMMENT, parsed).unwrap();
    assert_eq!(
        exif.entry(Tag::USER_COMMENT).unwrap().value(),
        &Value::Undefined(padded.into())
    );
    assert_eq!(
        exif.get(tag::USER_COMMENT)
            .unwrap()
            .unwrap()
            .text()
            .as_deref(),
        Some("hi")
    );
}

#[test]
fn set_values_survive_writing() {
    let mut exif = Exif::new();
    exif.set_tag(Tag::ARTIST, "Олена").unwrap();
    exif.set_tag(Tag::ORIENTATION, Orientation::Rotate180)
        .unwrap();
    exif.set_tag(Tag::X_RESOLUTION, 72u32).unwrap();
    exif.set_tag(Tag::SUBJECT_AREA, [10u16, 20, 30]).unwrap();
    let (back, diagnostics) = ExifReader::new()
        .read(&ExifWriter::new().encode(&exif).unwrap())
        .unwrap();
    assert_eq!(back, exif);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}
