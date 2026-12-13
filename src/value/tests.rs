use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::*;

#[test]
fn decodes_both_byte_orders() {
    let le = Value::decode(
        Type::Short,
        Cow::Borrowed(&[1, 0, 0, 1]),
        ByteOrder::LittleEndian,
    );
    let be = Value::decode(
        Type::Short,
        Cow::Borrowed(&[0, 1, 1, 0]),
        ByteOrder::BigEndian,
    );
    assert_eq!(le, Value::Short([1, 256].into()));
    assert_eq!(le, be);
    let r = Value::decode(
        Type::SRational,
        Cow::Borrowed(&[0xFF, 0xFF, 0xFF, 0xFF, 3, 0, 0, 0]),
        ByteOrder::LittleEndian,
    );
    assert_eq!(r, Value::SRational([SRational::new(-1, 3)].into()));
}

#[test]
fn conversions_are_lossless() {
    assert_eq!(u32::from_value(&Value::Short([7].into())), Ok(7));
    assert_eq!(
        u16::from_value(&Value::Long([70_000].into())),
        Err(ValueError::OutOfRange)
    );
    assert_eq!(
        u16::from_value(&Value::Short([1, 2].into())),
        Err(ValueError::WrongCount { found: 2 })
    );
    assert_eq!(
        u32::from_value(&Value::Rational([Rational::new(1, 2)].into())),
        Err(ValueError::WrongType {
            found: Some(Type::Rational)
        })
    );
}

#[test]
fn scalars_read_one_value_of_any_width() {
    assert_eq!(u8::from_value(&Value::Long([200].into())), Ok(200));
    assert_eq!(u16::from_value(&Value::Byte([7].into())), Ok(7));
    assert_eq!(
        u8::from_value(&Value::Short([256].into())),
        Err(ValueError::OutOfRange)
    );
    assert_eq!(
        u32::from_value(&Value::Long([].into())),
        Err(ValueError::WrongCount { found: 0 })
    );
    assert_eq!(i32::from_value(&Value::SByte([-3].into())), Ok(-3));
    assert_eq!(i32::from_value(&Value::SShort([-300].into())), Ok(-300));
    assert_eq!(
        i32::from_value(&Value::SLong([i32::MIN].into())),
        Ok(i32::MIN)
    );
    assert_eq!(
        i32::from_value(&Value::SLong([1, 2, 3].into())),
        Err(ValueError::WrongCount { found: 3 })
    );
    assert_eq!(
        i32::from_value(&Value::Long([1].into())),
        Err(ValueError::WrongType {
            found: Some(Type::Long)
        })
    );
}

#[test]
fn text_stops_at_nul() {
    let v = Value::Ascii(b"Canon\0\0\0".into());
    assert_eq!(v.text(), Some("Canon"));
    assert_eq!(v.to_string(), "Canon");
    assert_eq!(Value::ascii("x"), Value::Ascii(b"x\0".into()));
    assert_eq!(Value::Ascii(b"\xFF\0".into()).text(), None);
}

#[test]
fn strings_splits_on_nul() {
    fn strings(bytes: &[u8]) -> Vec<String> {
        Value::Ascii(bytes.into())
            .strings()
            .unwrap()
            .map(Cow::into_owned)
            .collect()
    }
    fn backward(bytes: &[u8]) -> Vec<String> {
        let mut v: Vec<String> = Value::Ascii(bytes.into())
            .strings()
            .unwrap()
            .rev()
            .map(Cow::into_owned)
            .collect();
        v.reverse();
        v
    }
    let cases: &[(&[u8], &[&str])] = &[
        (b"Jane Roe\0Ann Lee\0", &["Jane Roe", "Ann Lee"]),
        // Padding, runs of NULs, a leading NUL and a missing terminator.
        (b"Canon\0\0\0", &["Canon"]),
        (b"\0a\0\0b", &["a", "b"]),
        (b"", &[]),
        (b"\0\0", &[]),
        // Junk after the terminator, as a Polaroid ION230 writes `Model`.
        (b"ION230\0F", &["ION230", "F"]),
        (b"a\xFF\0b\0", &["a\u{FFFD}", "b"]),
    ];
    for &(bytes, expected) in cases {
        assert_eq!(strings(bytes), expected, "{bytes:?}");
        assert_eq!(backward(bytes), expected, "{bytes:?} backward");
    }
    let three = Value::Ascii(b"a\0b\0c\0".into());
    let mut both = three.strings().unwrap();
    assert_eq!(both.next().as_deref(), Some("a"));
    assert_eq!(both.next_back().as_deref(), Some("c"));
    assert_eq!(both.next().as_deref(), Some("b"));
    assert_eq!(both.next_back(), None);
    assert_eq!(both.next(), None);

    let utf8 = Value::Utf8("Zoë\0Ann".as_bytes().into());
    assert_eq!(utf8.strings().unwrap().collect::<Vec<_>>(), ["Zoë", "Ann"]);
    assert!(Value::Byte(b"a\0b".into()).strings().is_none());
}

#[test]
fn display_shows_every_string() {
    assert_eq!(
        Value::Ascii(b"Jane Roe\0\0Ann Lee\0".into()).to_string(),
        "Jane Roe, Ann Lee"
    );
    assert_eq!(Value::Ascii(b"\0\0".into()).to_string(), "");
    let artist = crate::ifd::Entry::new(
        crate::tag::Tag::ARTIST,
        Value::Ascii(b"Jane Roe\0Ann Lee\0".into()),
    );
    assert_eq!(artist.display_value().to_string(), "Jane Roe, Ann Lee");
}

#[test]
fn display_escapes_control_characters() {
    let junk = Value::Ascii(b"Canon\0\x1b[2J\0a\tb\nc\0".into());
    assert_eq!(junk.to_string(), "Canon, \\u{1b}[2J, a\\tb\\nc");
    assert_eq!(Value::utf8("Zoë \u{7f}").to_string(), "Zoë \\u{7f}");
}

#[test]
fn display_names_copyright_parts() {
    fn shown(bytes: &[u8]) -> String {
        crate::ifd::Entry::new(crate::tag::Tag::COPYRIGHT, Value::Ascii(bytes.into()))
            .display_value()
            .to_string()
    }
    assert_eq!(shown(b"Jane Roe\0"), "Jane Roe");
    assert_eq!(shown(b"Jane Roe\0Ann Lee\0"), "Jane Roe; editor: Ann Lee");
    // The spec writes an absent photographer as a single space.
    assert_eq!(shown(b" \0Ann Lee\0"), "editor: Ann Lee");
    assert_eq!(shown(b"\0\0"), "");
    // Nothing after the editor is hidden.
    assert_eq!(shown(b"A\0B\0C\0\0D"), "A; editor: B, C, D");
    assert_eq!(shown(b"A\0B\x1b\0"), "A; editor: B\\u{1b}");
    // Parts are shown as stored, not trimmed.
    assert_eq!(shown(b"\tJane\n\0Ann\t\0"), "\\tJane\\n; editor: Ann\\t");
    assert_eq!(shown(b"\t\0Ann\0"), "\\t; editor: Ann");
    assert_eq!(shown(b"  \0Ann\0"), "  ; editor: Ann");
}

#[test]
fn equality_is_bitwise_for_floats() {
    // Found by fuzzing: a NaN made a model unequal to itself.
    let nan = Value::Float([f32::NAN].into());
    assert_eq!(nan, nan.clone());
    assert_eq!(
        Value::Double([f64::NAN].into()),
        Value::Double([f64::NAN].into())
    );
    assert_ne!(Value::Float([0.0].into()), Value::Float([-0.0].into()));
    assert_ne!(Value::Long([1].into()), Value::Ifd([1].into()));
}

#[test]
fn display() {
    assert_eq!(Value::Undefined(b"0300".into()).to_string(), "0300");
    assert_eq!(Value::Undefined([1, 2, 3].into()).to_string(), "01 02 03");
    assert_eq!(
        Value::Rational([Rational::new(1, 250)].into()).to_string(),
        "1/250"
    );
    assert_eq!(Value::Short([1, 2].into()).to_string(), "1, 2");
}
