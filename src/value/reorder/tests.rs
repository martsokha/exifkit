use alloc::vec;

use super::*;
use crate::tag::{Tag, TagInfo};
use crate::tiff::ByteOrder::{BigEndian, LittleEndian};

/// What the writer and `merge` do: convert by the tag's layout, if any,
/// here for a model before Exif 3.0.
fn reorder(tag: Tag, bytes: &mut Vec<u8>, from: ByteOrder, to: ByteOrder) {
    if let Some(layout) = tag.info().and_then(TagInfo::layout)
        && let Some(utf8) = layout.reorder(bytes, from, to, UnicodeForm::Utf16)
    {
        *bytes = utf8;
    }
}

fn converted(tag: Tag, little: &[u8]) -> Vec<u8> {
    let mut bytes = little.to_vec();
    reorder(tag, &mut bytes, LittleEndian, BigEndian);
    bytes
}

#[test]
fn each_layout_converts_its_numbers_and_only_them() {
    // OECF: 2 columns, 1 row, names "a" and "bc", then two SRATIONALs.
    let mut oecf = vec![2, 0, 1, 0, b'a', 0, b'b', b'c', 0];
    oecf.extend_from_slice(&[1, 0, 0, 0, 2, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 4, 0, 0, 0]);
    let mut expected = vec![0, 2, 0, 1, b'a', 0, b'b', b'c', 0];
    expected.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 2, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 4]);
    for (tag, little, big) in [
        (Tag::OECF, oecf, expected),
        (
            Tag::CFA_PATTERN,
            vec![2, 0, 1, 0, 0, 1],
            vec![0, 2, 0, 1, 0, 1],
        ),
        (
            Tag::DEVICE_SETTING_DESCRIPTION,
            vec![1, 0, 2, 0, b'x', 0],
            vec![0, 1, 0, 2, 0, b'x'],
        ),
        (
            Tag::USER_COMMENT,
            b"UNICODE\0h\0i\0".to_vec(),
            b"UNICODE\0\0h\0i".to_vec(),
        ),
        // **quirk:** a space after UNICODE, as `EncodedText` accepts.
        (
            Tag::USER_COMMENT,
            b"UNICODE h\0i\0".to_vec(),
            b"UNICODE \0h\0i".to_vec(),
        ),
        // One set: its usage and intention.
        (
            Tag::LEARNING_OPT_OUT_IN,
            vec![1, 0, 2, 0, 1, 0],
            vec![0, 1, 0, 2, 0, 1],
        ),
        // ASCII text has no numbers.
        (
            Tag::USER_COMMENT,
            b"ASCII\0\0\0hi".to_vec(),
            b"ASCII\0\0\0hi".to_vec(),
        ),
        // Nor has a tag without a layout.
        (Tag::MAKER_NOTE, vec![1, 0, 2, 0], vec![1, 0, 2, 0]),
    ] {
        assert_eq!(converted(tag, &little), big, "{tag}");
        let mut back = big.clone();
        reorder(tag, &mut back, BigEndian, LittleEndian);
        assert_eq!(back, little, "{tag} back");
    }
}

#[test]
fn unicode_text_is_converted_only_as_utf16() {
    let convert = |bytes: &[u8], unicode| {
        let mut bytes = bytes.to_vec();
        Layout::Text
            .reorder(&mut bytes, LittleEndian, BigEndian, unicode)
            .unwrap_or(bytes)
    };
    // UTF-8 "é" in an Exif 3.0 model has no byte order.
    let utf8 = b"UNICODE\0\xC3\xA9";
    assert_eq!(convert(utf8, UnicodeForm::Utf8), utf8);
    assert_eq!(convert(utf8, UnicodeForm::Utf16), b"UNICODE\0\xA9\xC3");
    // UTF-16 an older writer left in a 3.0 model is rewritten as the
    // text it reads as, ASCII with its own code: swapped, U+C3A9 would
    // read as UTF-8 "é".
    assert_eq!(
        convert(b"UNICODE\0h\0i\0", UnicodeForm::Utf8),
        b"ASCII\0\0\0hi"
    );
    assert_eq!(
        convert(b"UNICODE\0\xA9\xC3", UnicodeForm::Utf8),
        "UNICODE\0\u{C3A9}".as_bytes()
    );
}

#[test]
fn exposure_times_follow_their_counts() {
    let rational = |n: u8| [n, 0, 0, 0, 1, 0, 0, 0];
    let mut little: Vec<u8> = (1..=7).flat_map(rational).collect();
    // Two sequences, of one and two exposure times.
    little.extend_from_slice(&[2, 0, 1, 0]);
    little.extend_from_slice(&rational(8));
    little.extend_from_slice(&[2, 0]);
    little.extend(rational(9).into_iter().chain(rational(10)));
    let big = converted(Tag::SOURCE_EXPOSURE_TIMES_OF_COMPOSITE_IMAGE, &little);
    assert_eq!(big[..8], [0, 0, 0, 1, 0, 0, 0, 1]);
    assert_eq!(big[56..60], [0, 2, 0, 1]);
    assert_eq!(big[big.len() - 8..], [0, 0, 0, 10, 0, 0, 0, 1]);
}

#[test]
fn data_that_does_not_follow_its_layout_is_left_alone() {
    for (tag, bytes) in [
        // Names running past the end.
        (Tag::OECF, vec![1, 0, 1, 0, b'a']),
        // Fewer rationals than columns × rows.
        (
            Tag::SPATIAL_FREQUENCY_RESPONSE,
            vec![1, 0, 2, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0],
        ),
        // More filters than the repeat.
        (Tag::CFA_PATTERN, vec![1, 0, 1, 0, 0, 1]),
        (Tag::LEARNING_OPT_OUT_IN, vec![1, 0, 0]),
        // Two sets declared, one present.
        (Tag::LEARNING_OPT_OUT_IN, vec![2, 0, 0, 0, 1, 0]),
        (Tag::USER_COMMENT, b"UNICODE\0h\0i".to_vec()),
        (Tag::SOURCE_EXPOSURE_TIMES_OF_COMPOSITE_IMAGE, vec![0; 55]),
    ] {
        assert_eq!(converted(tag, &bytes), bytes, "{tag}");
    }
}
