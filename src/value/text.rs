//! Encoded text tags such as `UserComment`, and the `Copyright` tag.
//!
//! [`EncodedText`] decodes the 8-byte character code and text of
//! `UserComment`, `GPSProcessingMethod` and `GPSAreaInformation`.
//! [`Copyright`] splits the `Copyright` tag into its photographer and editor
//! parts.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use crate::exif::Exif;
use crate::tag::Tag;
use crate::tiff::{ByteOrder, Type};
use crate::value::{IntoValue, Value, ValueError};

/// The character code named by the 8-byte prefix of an encoded text value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum TextEncoding {
    /// `"ASCII\0\0\0"`.
    Ascii,
    /// `"UNICODE\0"`: UTF-16 (UCS-2).
    Unicode,
    /// `"JIS\0\0\0\0\0"`: JIS X 0208.
    Jis,
    /// Eight NULs: undefined character code.
    Undefined,
    /// A prefix the spec does not define. The whole value is the text.
    Invalid,
}

impl TextEncoding {
    /// The character code an 8-byte prefix names. [`EncodedText::parse`]
    /// and the byte-order conversion of encoded text both read it here.
    ///
    /// **quirk** (as ExifTool): spaces instead of NULs are accepted, and
    /// only the upper-case `UNICODE` means UTF-16.
    pub(crate) fn of_prefix(prefix: &[u8; 8]) -> Self {
        let blank = |rest: &[u8]| rest.iter().all(|&b| b == 0 || b == b' ');
        match prefix {
            [0, ..] => Self::Undefined,
            p if blank(p) => Self::Undefined,
            [b'A', b'S', b'C', b'I', b'I', 0, ..] => Self::Ascii,
            [b'A', b'S', b'C', b'I', b'I', rest @ ..] if blank(rest) => Self::Ascii,
            [b'U', b'N', b'I', b'C', b'O', b'D', b'E', 0 | b' '] => Self::Unicode,
            [b'J', b'I', b'S', rest @ ..] if blank(rest) => Self::Jis,
            _ => Self::Invalid,
        }
    }
}

/// An encoded text value: an 8-byte character-code prefix, then the text.
///
/// With `serde`, a value read back must be one [`parse`](Self::parse)
/// gives for the bytes it stores: an encoding that matches its text.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "EncodedTextRepr"))]
pub struct EncodedText {
    encoding: TextEncoding,
    data: Vec<u8>,
    order: ByteOrder,
}

/// An [`EncodedText`] as serialized, checked before it becomes one.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct EncodedTextRepr {
    encoding: TextEncoding,
    data: Vec<u8>,
    order: ByteOrder,
}

#[cfg(feature = "serde")]
impl TryFrom<EncodedTextRepr> for EncodedText {
    type Error = &'static str;

    /// Refuses parts that the bytes they store do not parse back to (an
    /// `Invalid` value shorter than a prefix, or one whose bytes start with
    /// a valid prefix). The encoding is checked against the prefix, not the
    /// text: a read keeps bytes its encoding does not allow.
    fn try_from(repr: EncodedTextRepr) -> Result<Self, Self::Error> {
        let text = Self::from_parts(repr.encoding, repr.data, repr.order);
        match Self::parse(&text.to_bytes(), text.order) {
            Ok(parsed) if parsed == text => Ok(text),
            _ => Err("the encoding does not match the text"),
        }
    }
}

impl EncodedText {
    /// Encodes text for `UserComment` and the GPS text tags: with the ASCII
    /// prefix when it is ASCII, else as UTF-16 (`UNICODE`) in `order`, which
    /// should be the [`Exif::byte_order`] it is stored in. UTF-16 starts
    /// with a byte-order mark, so a reader need not guess the order.
    #[must_use]
    pub fn new(text: &str, order: ByteOrder) -> Self {
        if text.is_ascii() {
            return Self::from_parts(TextEncoding::Ascii, text.as_bytes().to_vec(), order);
        }
        let mut data = Vec::with_capacity(text.len().saturating_mul(2).saturating_add(2));
        for unit in core::iter::once(0xFEFF).chain(text.encode_utf16()) {
            order.put_u16(&mut data, unit);
        }
        Self::from_parts(TextEncoding::Unicode, data, order)
    }

    /// Parses an UNDEFINED value. `order` is the TIFF block's byte order,
    /// used for UTF-16 when the text itself gives no hint.
    ///
    /// **quirk** (as ExifTool): spaces instead of NULs in the prefix are
    /// accepted, and only the upper-case `UNICODE` prefix means UTF-16.
    ///
    /// # Errors
    ///
    /// Returns [`ValueError::Invalid`] if the value is shorter than the prefix.
    pub fn parse(bytes: &[u8], order: ByteOrder) -> Result<Self, ValueError> {
        let Some((prefix, data)) = bytes.split_first_chunk::<8>() else {
            return Err(ValueError::Invalid);
        };
        let encoding = TextEncoding::of_prefix(prefix);
        let data = if encoding == TextEncoding::Invalid {
            bytes.to_vec()
        } else {
            data.to_vec()
        };
        Ok(Self {
            encoding,
            data,
            order,
        })
    }

    /// Returns the bytes the value stores: the prefix, then the text (the
    /// whole value for [`TextEncoding::Invalid`]).
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let prefix: &[u8; 8] = match self.encoding {
            TextEncoding::Ascii => b"ASCII\0\0\0",
            TextEncoding::Unicode => b"UNICODE\0",
            TextEncoding::Jis => b"JIS\0\0\0\0\0",
            TextEncoding::Undefined => &[0; 8],
            TextEncoding::Invalid => return self.data.clone(),
        };
        let mut bytes = prefix.to_vec();
        bytes.extend_from_slice(&self.data);
        bytes
    }

    /// Assembles a value from its parts.
    pub(crate) const fn from_parts(
        encoding: TextEncoding,
        data: Vec<u8>,
        order: ByteOrder,
    ) -> Self {
        Self {
            encoding,
            data,
            order,
        }
    }

    /// Returns the character code.
    #[must_use]
    pub const fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    /// Returns the text bytes after the prefix (the whole value for
    /// [`TextEncoding::Invalid`]).
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Decodes the text, trimming trailing blanks. ASCII and undefined text
    /// stops at the first NUL and is decoded as UTF-8, replacing invalid
    /// bytes. UTF-16 byte order is taken from a BOM, else guessed from the
    /// text, else the TIFF byte order. Returns `None` for JIS, which needs
    /// conversion tables this crate does not carry.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        let mut text = match self.encoding {
            TextEncoding::Jis => return None,
            TextEncoding::Unicode => decode_utf16(&self.data, self.order),
            TextEncoding::Ascii | TextEncoding::Undefined | TextEncoding::Invalid => {
                let end = self
                    .data
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(self.data.len());
                match String::from_utf8_lossy(self.data.get(..end).unwrap_or_default()) {
                    Cow::Borrowed(text) => String::from(text),
                    Cow::Owned(text) => text,
                }
            }
        };
        text.truncate(text.trim_end_matches(' ').len());
        Some(text)
    }
}

/// Decodes UTF-16, choosing the byte order from a BOM, else from where the
/// zero bytes are (ASCII-range text has its zeros on the high byte), else
/// from the TIFF byte order.
fn decode_utf16(data: &[u8], order: ByteOrder) -> String {
    let (units, _) = data.as_chunks::<2>();
    let (order, skip) = match units.first() {
        Some([0xFF, 0xFE]) => (ByteOrder::LittleEndian, 1),
        Some([0xFE, 0xFF]) => (ByteOrder::BigEndian, 1),
        _ => {
            let zeros_high_first = units.iter().filter(|[a, b]| *a == 0 && *b != 0).count();
            let zeros_high_last = units.iter().filter(|[a, b]| *a != 0 && *b == 0).count();
            let guessed = match zeros_high_first.cmp(&zeros_high_last) {
                core::cmp::Ordering::Greater => ByteOrder::BigEndian,
                core::cmp::Ordering::Less => ByteOrder::LittleEndian,
                core::cmp::Ordering::Equal => order,
            };
            (guessed, 0)
        }
    };
    let code_units = units
        .iter()
        .skip(skip)
        .map(|&unit| order.u16(unit))
        .take_while(|&unit| unit != 0);
    char::decode_utf16(code_units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// The 8-byte character-code prefix, then the text.
impl IntoValue for EncodedText {
    fn into_value(self, _: Tag) -> Result<Value, ValueError> {
        Ok(Value::Undefined(self.to_bytes()))
    }
}

/// The `Copyright` tag: photographer and editor copyright, NUL separated.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Copyright {
    /// The photographer's copyright notice.
    pub photographer: Option<String>,
    /// The editor's copyright notice.
    pub editor: Option<String>,
}

impl Copyright {
    /// Parses `"photographer\0editor\0"`. A part that is a single space (as
    /// the spec writes an absent photographer) or empty is `None`.
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Self {
        let mut parts = bytes.split(|&b| b == 0);
        let mut part = || {
            parts
                .next()
                .map(|p| String::from(String::from_utf8_lossy(p).trim()))
                .filter(|p| !p.is_empty())
        };
        Self {
            photographer: part(),
            editor: part(),
        }
    }

    /// Returns the bytes the tag stores: `"photographer\0editor\0"`, with
    /// a single space for an absent photographer when there is an editor,
    /// as the spec writes it.
    ///
    /// # Errors
    ///
    /// [`ValueError::Invalid`] if a part contains NUL, which would split it.
    pub(crate) fn to_bytes(&self) -> Result<Vec<u8>, ValueError> {
        let photographer = self.photographer.as_deref().unwrap_or("");
        let editor = self.editor.as_deref();
        if photographer.contains('\0') || editor.is_some_and(|e| e.contains('\0')) {
            return Err(ValueError::Invalid);
        }
        let mut bytes = Vec::new();
        match editor {
            Some(editor) => {
                bytes.extend_from_slice(
                    if photographer.is_empty() {
                        " "
                    } else {
                        photographer
                    }
                    .as_bytes(),
                );
                bytes.push(0);
                bytes.extend_from_slice(editor.as_bytes());
            }
            None => bytes.extend_from_slice(photographer.as_bytes()),
        }
        bytes.push(0);
        Ok(bytes)
    }
}

/// `"photographer\0editor\0"`; an absent photographer is a single space
/// when there is an editor, as the spec writes it. ASCII text is stored as
/// ASCII, other text (such as "©") as UTF-8.
impl IntoValue for Copyright {
    fn into_value(self, tag: Tag) -> Result<Value, ValueError> {
        let bytes = self.to_bytes()?;
        let ascii = bytes.is_ascii();
        // Exif 3.0 allows UTF-8 here, so "©" works; `set` then raises
        // `ExifVersion`. A tag that is ASCII-only still refuses it.
        let utf8_allowed = tag
            .info()
            .is_none_or(|info| info.types().contains(&Type::Utf8));
        if !ascii && !utf8_allowed {
            return Err(ValueError::WrongType {
                found: Some(Type::Utf8),
            });
        }
        Ok(if ascii {
            Value::Ascii(bytes)
        } else {
            Value::Utf8(bytes)
        })
    }
}

impl Exif {
    fn encoded_text(&self, tag: Tag) -> Result<Option<EncodedText>, ValueError> {
        match self.entry(tag).map(|e| e.value()) {
            None => Ok(None),
            Some(Value::Undefined(bytes) | Value::Byte(bytes)) => {
                EncodedText::parse(bytes, self.byte_order()).map(Some)
            }
            Some(value) => Err(ValueError::WrongType { found: value.ty() }),
        }
    }

    /// The `UserComment` tag.
    ///
    /// # Errors
    ///
    /// Fails if the value is not UNDEFINED or is shorter than its prefix.
    pub fn user_comment(&self) -> Result<Option<EncodedText>, ValueError> {
        self.encoded_text(Tag::USER_COMMENT)
    }

    /// The `GPSProcessingMethod` tag.
    ///
    /// # Errors
    ///
    /// Fails like [`Exif::user_comment`].
    pub fn gps_processing_method(&self) -> Result<Option<EncodedText>, ValueError> {
        self.encoded_text(Tag::GPS_PROCESSING_METHOD)
    }

    /// The `GPSAreaInformation` tag.
    ///
    /// # Errors
    ///
    /// Fails like [`Exif::user_comment`].
    pub fn gps_area_information(&self) -> Result<Option<EncodedText>, ValueError> {
        self.encoded_text(Tag::GPS_AREA_INFORMATION)
    }

    /// The `Copyright` tag, split into its photographer and editor parts.
    ///
    /// # Errors
    ///
    /// Fails if the value is not text.
    pub fn copyright(&self) -> Result<Option<Copyright>, ValueError> {
        match self.entry(Tag::COPYRIGHT).map(|e| e.value()) {
            None => Ok(None),
            Some(Value::Ascii(bytes) | Value::Utf8(bytes)) => Ok(Some(Copyright::parse(bytes))),
            Some(value) => Err(ValueError::WrongType { found: value.ty() }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: &[u8]) -> Option<String> {
        EncodedText::parse(bytes, ByteOrder::LittleEndian)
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
        let enc = EncodedText::parse(b"ASCII\0\0\0x", ByteOrder::BigEndian).unwrap();
        assert_eq!(enc.encoding(), TextEncoding::Ascii);
    }

    #[test]
    fn unicode_byte_order() {
        let le = b"UNICODE\0H\0i\0";
        let be = b"UNICODE\0\0H\0i";
        let bom = b"UNICODE\0\xFE\xFF\0O\0K";
        // Little-endian text in a big-endian file (Microsoft Photo) is detected.
        assert_eq!(
            EncodedText::parse(le, ByteOrder::BigEndian).unwrap().text(),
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
    fn new_unicode_text_round_trips_in_either_order() {
        for order in [ByteOrder::LittleEndian, ByteOrder::BigEndian] {
            for text in ["Ā", "中", "Zoë 中"] {
                let encoded = EncodedText::new(text, order);
                assert_eq!(encoded.encoding(), TextEncoding::Unicode);
                assert_eq!(encoded.text().as_deref(), Some(text), "{order:?}");
                // Read back from the bytes stored, in a block of either order.
                for block in [ByteOrder::LittleEndian, ByteOrder::BigEndian] {
                    let parsed = EncodedText::parse(&encoded.to_bytes(), block).unwrap();
                    assert_eq!(parsed.text().as_deref(), Some(text), "{order:?}");
                }
            }
        }
        // The mark comes first, in the given order.
        let le = EncodedText::new("Ā", ByteOrder::LittleEndian);
        assert_eq!(le.data(), [0xFF, 0xFE, 0x00, 0x01]);
        let be = EncodedText::new("Ā", ByteOrder::BigEndian);
        assert_eq!(be.data(), [0xFE, 0xFF, 0x01, 0x00]);
    }

    #[test]
    fn jis_invalid_and_short() {
        assert_eq!(text(b"JIS\0\0\0\0\0\x30\x21"), None);
        let invalid = EncodedText::parse(b"Unicode\0ASCII text", ByteOrder::LittleEndian).unwrap();
        assert_eq!(invalid.encoding(), TextEncoding::Invalid);
        assert_eq!(invalid.text(), Some("Unicode".into()));
        assert_eq!(
            EncodedText::parse(b"short", ByteOrder::LittleEndian),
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
}
