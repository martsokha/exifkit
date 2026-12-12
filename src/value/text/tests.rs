use super::*;

fn text(bytes: &[u8]) -> Option<String> {
    EncodedText::parse(bytes, ByteOrder::LittleEndian, UnicodeForm::Utf16)
        .unwrap()
        .text()
}

fn text_v3(bytes: &[u8]) -> Option<String> {
    EncodedText::parse(bytes, ByteOrder::LittleEndian, UnicodeForm::Utf8)
        .unwrap()
        .text()
}

#[test]
fn ascii_and_undefined() {
    assert_eq!(text(b"ASCII\0\0\0Hello\0garbage"), Some("Hello".into()));
    assert_eq!(
        text(b"ASCII   Spaces in prefix   "),
        Some("Spaces in prefix".into())
    );
    assert_eq!(text(b"\0\0\0\0\0\0\0\0plain"), Some("plain".into()));
    assert_eq!(text(b"        "), Some(String::new()));
    let enc = EncodedText::parse(b"ASCII\0\0\0x", ByteOrder::BigEndian, UnicodeForm::Utf8).unwrap();
    assert_eq!(enc.encoding(), TextEncoding::Ascii);
}

#[test]
fn strings_go_past_the_first_nul() {
    let strings = |bytes: &[u8], unicode| {
        EncodedText::parse(bytes, ByteOrder::LittleEndian, unicode)
            .unwrap()
            .strings()
    };
    let utf16 = |text: &str| -> Vec<u8> {
        b"UNICODE\0"
            .iter()
            .copied()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()
    };
    for (bytes, expected) in [
        (
            &b"ASCII\0\0\0Jane Roe\0Ann Lee\0"[..],
            &["Jane Roe", "Ann Lee"][..],
        ),
        // Blank padding, runs of NULs, and trailing blanks on each string.
        (b"ASCII\0\0\0Jane  \0\0Ann\0     ", &["Jane", "Ann"]),
        (b"ASCII\0\0\0        ", &[]),
        (b"\0\0\0\0\0\0\0\0a\0b", &["a", "b"]),
        (b"Comment\0hidden", &["Comment", "hidden"]),
        (b"ASCII\0\0\0a\xFF\0b", &["a\u{FFFD}", "b"]),
    ] {
        assert_eq!(
            strings(bytes, UnicodeForm::Utf16).unwrap(),
            expected,
            "{bytes:?}"
        );
    }
    let two = utf16("Jane\0\0Ann \0");
    assert_eq!(strings(&two, UnicodeForm::Utf16).unwrap(), ["Jane", "Ann"]);
    // In a 3.0 model, text with a NUL inside is UTF-16, as `text` reads it.
    assert_eq!(strings(&two, UnicodeForm::Utf8).unwrap(), ["Jane", "Ann"]);
    assert_eq!(
        strings(b"UNICODE\0Zo\xC3\xAB\0\0", UnicodeForm::Utf8).unwrap(),
        ["Zoë"]
    );
    assert_eq!(strings(b"JIS\0\0\0\0\0ab", UnicodeForm::Utf16), None);
}

#[test]
fn unicode_byte_order() {
    let le = b"UNICODE\0H\0i\0";
    let be = b"UNICODE\0\0H\0i";
    let bom = b"UNICODE\0\xFE\xFF\0O\0K";
    // Little-endian text in a big-endian file (Microsoft Photo) is detected.
    assert_eq!(
        EncodedText::parse(le, ByteOrder::BigEndian, UnicodeForm::Utf16)
            .unwrap()
            .text(),
        Some("Hi".into())
    );
    assert_eq!(text(be), Some("Hi".into()));
    assert_eq!(text(bom), Some("OK".into()));
    let accented = "UNICODE\0"
        .bytes()
        .chain("é".encode_utf16().flat_map(u16::to_le_bytes));
    assert_eq!(text(&accented.collect::<Vec<_>>()), Some("é".into()));
}

#[test]
fn unicode_is_utf8_from_exif_3() {
    // "é" in UTF-8: Exif 3.0 reads it as such; before, as UTF-16.
    assert_eq!(text_v3(b"UNICODE\0\xC3\xA9"), Some("é".into()));
    assert_eq!(text_v3(b"UNICODE\0\xC3\xA9\0\0"), Some("é".into()));
    assert_eq!(text(b"UNICODE\0\xC3\xA9"), Some("꧃".into()));
    // UTF-16 from an older writer is still read in a 3.0 model: not
    // UTF-8, or NULs inside the text.
    assert_eq!(text_v3(b"UNICODE\0\xFF\xFEO\0K\0"), Some("OK".into()));
    assert_eq!(text_v3(b"UNICODE\0\0H\0i"), Some("Hi".into()));
    assert_eq!(text_v3(b"UNICODE\0H\0i\0"), Some("Hi".into()));
}

#[test]
fn new_text_is_ascii_or_utf8() {
    for text in ["Ā", "中", "Zoë 中"] {
        let encoded = EncodedText::new(text);
        assert_eq!(encoded.encoding(), TextEncoding::Unicode);
        assert_eq!(encoded.data(), text.as_bytes());
        assert_eq!(encoded.text().as_deref(), Some(text));
        // Read back from the bytes stored, in a block of either order.
        for block in [ByteOrder::LittleEndian, ByteOrder::BigEndian] {
            let parsed = EncodedText::parse(&encoded.to_bytes(), block, UnicodeForm::Utf8).unwrap();
            assert_eq!(parsed.text().as_deref(), Some(text));
        }
    }
    let ascii = EncodedText::new("plain");
    assert_eq!(ascii.encoding(), TextEncoding::Ascii);
    assert_eq!(ascii.to_bytes(), b"ASCII\0\0\0plain");
}

#[test]
fn text_cut_short_by_nul_is_refused() {
    assert_eq!(
        EncodedText::new("a\0b").into_value(Tag::USER_COMMENT),
        Err(ValueError::Invalid)
    );
    assert_eq!(
        EncodedText::new("é\0b").into_value(Tag::USER_COMMENT),
        Err(ValueError::Invalid)
    );
    // Trailing padding stays, so a parsed value round-trips, but for
    // UTF-16 in its own form, which is stored as UTF-8 (below).
    for (bytes, form) in [
        (&b"ASCII\0\0\0hi\0\0"[..], UnicodeForm::Utf16),
        (b"UNICODE\0\xC3\xA9\0", UnicodeForm::Utf8),
        (b"UNICODE\0H\0i\0\0\0", UnicodeForm::Utf8),
    ] {
        let parsed = EncodedText::parse(bytes, ByteOrder::LittleEndian, form).unwrap();
        assert_eq!(
            parsed.into_value(Tag::USER_COMMENT),
            Ok(Value::Undefined(bytes.to_vec())),
            "{bytes:?}"
        );
    }
    let cut = EncodedText::parse(
        b"UNICODE\0H\0\0\0i\0",
        ByteOrder::LittleEndian,
        UnicodeForm::Utf16,
    );
    assert_eq!(
        cut.unwrap().into_value(Tag::USER_COMMENT),
        Err(ValueError::Invalid)
    );
}

#[test]
fn parsed_text_is_checked_for_nul_as_it_is_read() {
    // Not UTF-8 text (a NUL inside), so read as two UTF-16 units,
    // U+C3A9 and "A" (big-endian, by where the zero byte is), neither
    // a NUL: nothing is cut.
    let bytes = b"UNICODE\0\xC3\xA9\0A";
    let parsed = EncodedText::parse(bytes, ByteOrder::LittleEndian, UnicodeForm::Utf8).unwrap();
    assert_eq!(parsed.text().as_deref(), Some("\u{C3A9}A"));
    assert_eq!(
        parsed.into_value(Tag::USER_COMMENT),
        Ok(Value::Undefined(bytes.to_vec()))
    );
    // The same bytes given as a string are UTF-8, cut by the NUL.
    assert_eq!(
        EncodedText::new("é\0A").into_value(Tag::USER_COMMENT),
        Err(ValueError::Invalid)
    );
}

#[test]
fn utf16_text_is_stored_as_utf8() {
    // "中" as UTF-16: its bytes alone are UTF-8 "-N".
    let parsed = EncodedText::parse(
        b"UNICODE\0\x2D\x4E\0\0",
        ByteOrder::LittleEndian,
        UnicodeForm::Utf16,
    )
    .unwrap();
    assert_eq!(parsed.text().as_deref(), Some("中"));
    let value = parsed.into_value(Tag::USER_COMMENT).unwrap();
    assert_eq!(value, Value::Undefined("UNICODE\0中".as_bytes().to_vec()));
    // UTF-8 in its own form keeps its bytes.
    let bytes = "UNICODE\0中".as_bytes();
    let parsed = EncodedText::parse(bytes, ByteOrder::BigEndian, UnicodeForm::Utf8).unwrap();
    assert_eq!(
        parsed.into_value(Tag::USER_COMMENT),
        Ok(Value::Undefined(bytes.to_vec()))
    );
}

#[test]
fn utf16_that_does_not_decode_whole_is_not_converted() {
    // An odd byte left over, and an unpaired surrogate: decoded, both
    // would lose bytes.
    for data in [&b"UNICODE\0\xFF\xFEA\0\xFF"[..], b"UNICODE\0\x00\xD8A\0"] {
        assert_eq!(utf16_fallback_as_utf8(data, ByteOrder::LittleEndian), None);
        let parsed = EncodedText::parse(data, ByteOrder::LittleEndian, UnicodeForm::Utf16).unwrap();
        assert_eq!(
            parsed.into_value(Tag::USER_COMMENT),
            Err(ValueError::Invalid)
        );
    }
    // Whole UTF-16 is still converted; empty text keeps its bytes.
    assert_eq!(
        utf16_fallback_as_utf8(b"UNICODE\0\xFF\xFEA\0\xA9\xC3", ByteOrder::LittleEndian),
        Some("UNICODE\0A\u{C3A9}".as_bytes().to_vec())
    );
    for empty in [
        &b"UNICODE\0"[..],
        b"UNICODE\0\0\0",
        b"UNICODE\0\xFF\xFE",
        b"UNICODE\0\xFE\xFF\0\0",
    ] {
        let parsed =
            EncodedText::parse(empty, ByteOrder::LittleEndian, UnicodeForm::Utf16).unwrap();
        assert_eq!(
            parsed.into_value(Tag::USER_COMMENT),
            Ok(Value::Undefined(empty.to_vec()))
        );
    }
    // A byte-order mark and an odd byte is not empty text.
    let odd = EncodedText::parse(
        b"UNICODE\0\xFF\xFE\x41",
        ByteOrder::LittleEndian,
        UnicodeForm::Utf16,
    )
    .unwrap();
    assert_eq!(odd.into_value(Tag::USER_COMMENT), Err(ValueError::Invalid));
}

#[test]
fn jis_invalid_and_short() {
    assert_eq!(text(b"JIS\0\0\0\0\0\x30\x21"), None);
    let invalid = EncodedText::parse(
        b"Unicode\0ASCII text",
        ByteOrder::LittleEndian,
        UnicodeForm::Utf8,
    )
    .unwrap();
    assert_eq!(invalid.encoding(), TextEncoding::Invalid);
    assert_eq!(invalid.text(), Some("Unicode".into()));
    assert_eq!(
        EncodedText::parse(b"short", ByteOrder::LittleEndian, UnicodeForm::Utf8),
        Err(ValueError::Invalid)
    );
}

#[test]
fn copyright_parts() {
    let both = Copyright::parse(b"Jane Doe\0Editor Co\0");
    assert_eq!(both.photographer.as_deref(), Some("Jane Doe"));
    assert_eq!(both.editor.as_deref(), Some("Editor Co"));
    let editor_only = Copyright::parse(b" \0Editor Co\0");
    assert_eq!(
        (editor_only.photographer, editor_only.editor.as_deref()),
        (None, Some("Editor Co"))
    );
    assert_eq!(
        Copyright::parse(b"Solo\0"),
        Copyright {
            photographer: Some("Solo".into()),
            editor: None
        }
    );
}
