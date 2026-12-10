use alloc::string::ToString;
use alloc::vec;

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
    assert_eq!(le, Value::Short(vec![1, 256]));
    assert_eq!(le, be);
    let r = Value::decode(
        Type::SRational,
        Cow::Borrowed(&[0xFF, 0xFF, 0xFF, 0xFF, 3, 0, 0, 0]),
        ByteOrder::LittleEndian,
    );
    assert_eq!(r, Value::SRational(vec![SRational::new(-1, 3)]));
}

#[test]
fn conversions_are_lossless() {
    assert_eq!(u32::from_value(&Value::Short(vec![7])), Ok(7));
    assert_eq!(
        u16::from_value(&Value::Long(vec![70_000])),
        Err(ValueError::OutOfRange)
    );
    assert_eq!(
        u16::from_value(&Value::Short(vec![1, 2])),
        Err(ValueError::WrongCount { found: 2 })
    );
    assert_eq!(
        u32::from_value(&Value::Rational(vec![Rational::new(1, 2)])),
        Err(ValueError::WrongType {
            found: Some(Type::Rational)
        })
    );
}

#[test]
fn scalars_read_one_value_of_any_width() {
    assert_eq!(u8::from_value(&Value::Long(vec![200])), Ok(200));
    assert_eq!(u16::from_value(&Value::Byte(vec![7])), Ok(7));
    assert_eq!(
        u8::from_value(&Value::Short(vec![256])),
        Err(ValueError::OutOfRange)
    );
    assert_eq!(
        u32::from_value(&Value::Long(vec![])),
        Err(ValueError::WrongCount { found: 0 })
    );
    assert_eq!(i32::from_value(&Value::SByte(vec![-3])), Ok(-3));
    assert_eq!(i32::from_value(&Value::SShort(vec![-300])), Ok(-300));
    assert_eq!(i32::from_value(&Value::SLong(vec![i32::MIN])), Ok(i32::MIN));
    assert_eq!(
        i32::from_value(&Value::SLong(vec![1, 2, 3])),
        Err(ValueError::WrongCount { found: 3 })
    );
    assert_eq!(
        i32::from_value(&Value::Long(vec![1])),
        Err(ValueError::WrongType {
            found: Some(Type::Long)
        })
    );
}

#[test]
fn text_stops_at_nul() {
    let v = Value::Ascii(b"Canon\0\0\0".to_vec());
    assert_eq!(v.text(), Some("Canon"));
    assert_eq!(v.to_string(), "Canon");
    assert_eq!(Value::ascii("x"), Value::Ascii(b"x\0".to_vec()));
    assert_eq!(Value::Ascii(b"\xFF\0".to_vec()).text(), None);
}

#[test]
fn equality_is_bitwise_for_floats() {
    // Found by fuzzing: a NaN made a model unequal to itself.
    let nan = Value::Float(vec![f32::NAN]);
    assert_eq!(nan, nan.clone());
    assert_eq!(Value::Double(vec![f64::NAN]), Value::Double(vec![f64::NAN]));
    assert_ne!(Value::Float(vec![0.0]), Value::Float(vec![-0.0]));
    assert_ne!(Value::Long(vec![1]), Value::Ifd(vec![1]));
}

#[test]
fn display() {
    assert_eq!(Value::Undefined(b"0300".to_vec()).to_string(), "0300");
    assert_eq!(Value::Undefined(vec![1, 2, 3]).to_string(), "01 02 03");
    assert_eq!(
        Value::Rational(vec![Rational::new(1, 250)]).to_string(),
        "1/250"
    );
    assert_eq!(Value::Short(vec![1, 2]).to_string(), "1, 2");
}
