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
use crate::tag::{Layout, Tag, TagInfo};
use crate::tiff::{ByteOrder, Type};
use crate::value::{IntoValue, Value, ValueError};

/// The character code named by the 8-byte prefix of an encoded text value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum TextEncoding {
    /// `"ASCII\0\0\0"`.
    Ascii,
    /// `"UNICODE\0"`: UTF-8 since Exif 3.0, UTF-16 (UCS-2) before; see
    /// [`UnicodeForm`].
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

/// How `UNICODE` text is encoded. Exif 3.0 defines the `UNICODE` character
/// code as UTF-8; Exif 2.x only said "Unicode", which writers stored as
/// UTF-16 (UCS-2), in either byte order and sometimes with a byte-order
/// mark. Which a value uses follows the version of the model it is in
/// ([`Exif::user_comment`] and the other getters choose by it). Raising a
/// model's version across 3.0 ([`Exif::set`], [`Exif::merge`]) rewrites
/// its UTF-16 text as UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum UnicodeForm {
    /// UTF-8, as Exif 3.0 and later define it. Text that is not UTF-8
    /// (with no NUL before its end), as written by older tools, is read
    /// as UTF-16.
    Utf8,
    /// UTF-16, as written for Exif 2.x.
    Utf16,
}

impl UnicodeForm {
    /// The form `UNICODE` text takes in a model of `version`: UTF-8 from
    /// Exif 3.0, UTF-16 before or without a version.
    pub(crate) fn of_version(version: Option<crate::tag::Version>) -> Self {
        if version.is_some_and(|v| v >= crate::tag::Version::new(3, 0)) {
            Self::Utf8
        } else {
            Self::Utf16
        }
    }

    /// Whether `UNICODE` text `data` in this form is UTF-16, so its code
    /// units are in a byte order: always for [`Utf16`](Self::Utf16), and
    /// for [`Utf8`](Self::Utf8) when the text is not UTF-8.
    pub(crate) fn is_utf16(self, data: &[u8]) -> bool {
        self == Self::Utf16 || utf8_text(data).is_none()
    }
}

/// `data` as UTF-8 text: valid UTF-8 with no NUL except trailing padding,
/// which is left out. UTF-16 text in the ASCII range has a zero byte in
/// every code unit, so past its first character it is not taken for UTF-8.
pub(crate) fn utf8_text(data: &[u8]) -> Option<&str> {
    let end = data.iter().rposition(|&b| b != 0).map_or(0, |at| at + 1);
    let text = core::str::from_utf8(data.get(..end)?).ok()?;
    (!text.contains('\0')).then_some(text)
}

/// An encoded text value: an 8-byte character-code prefix, then the text.
///
/// What the `UNICODE` character code means depends on the Exif version:
/// UTF-8 since 3.0, UTF-16 before (see [`UnicodeForm`]). A value carries
/// the form its text is read in.
///
/// With `serde`, a value read back must be one [`parse`](Self::parse)
/// gives for the bytes it stores: an encoding that matches its text.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "EncodedTextRepr"))]
pub struct EncodedText {
    encoding: TextEncoding,
    data: Vec<u8>,
    order: ByteOrder,
    unicode: UnicodeForm,
    /// Whether the text was given as a string ([`EncodedText::new`]), so
    /// its bytes are UTF-8 whatever they look like. Only the check for a
    /// NUL inside the text reads it; equality and `serde` leave it out.
    #[cfg_attr(feature = "serde", serde(skip))]
    from_str: bool,
}

impl PartialEq for EncodedText {
    fn eq(&self, other: &Self) -> bool {
        self.encoding == other.encoding
            && self.data == other.data
            && self.order == other.order
            && self.unicode == other.unicode
    }
}

impl Eq for EncodedText {}

/// An [`EncodedText`] as serialized, checked before it becomes one.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct EncodedTextRepr {
    encoding: TextEncoding,
    data: Vec<u8>,
    order: ByteOrder,
    unicode: UnicodeForm,
}

#[cfg(feature = "serde")]
impl TryFrom<EncodedTextRepr> for EncodedText {
    type Error = &'static str;

    /// Refuses parts that the bytes they store do not parse back to (an
    /// `Invalid` value shorter than a prefix, or one whose bytes start with
    /// a valid prefix). The encoding is checked against the prefix, not the
    /// text: a read keeps bytes its encoding does not allow.
    fn try_from(repr: EncodedTextRepr) -> Result<Self, Self::Error> {
        let text = Self {
            encoding: repr.encoding,
            data: repr.data,
            order: repr.order,
            unicode: repr.unicode,
            from_str: false,
        };
        match Self::parse(&text.to_bytes(), text.order, text.unicode) {
            Ok(parsed) if parsed == text => Ok(text),
            _ => Err("the encoding does not match the text"),
        }
    }
}

impl EncodedText {
    /// Encodes text for `UserComment` and the GPS text tags: with the ASCII
    /// prefix when it is ASCII, else with the `UNICODE` prefix as UTF-8, as
    /// Exif 3.0 defines it. [`Exif::set`] raises the model to Exif 3.0 for
    /// UTF-8 text, as for a UTF-8 string.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let encoding = if text.is_ascii() {
            TextEncoding::Ascii
        } else {
            TextEncoding::Unicode
        };
        Self {
            encoding,
            data: text.as_bytes().to_vec(),
            order: ByteOrder::LittleEndian,
            unicode: UnicodeForm::Utf8,
            from_str: true,
        }
    }

    /// Parses an UNDEFINED value. `unicode` is the form `UNICODE` text is
    /// in: UTF-8 in an Exif 3.0 model, UTF-16 before. `order` is the TIFF
    /// block's byte order, used for UTF-16 when the text itself gives no
    /// hint.
    ///
    /// **quirk** (as ExifTool): spaces instead of NULs in the prefix are
    /// accepted, and only the upper-case `UNICODE` prefix means Unicode.
    ///
    /// # Errors
    ///
    /// Returns [`ValueError::Invalid`] if the value is shorter than the prefix.
    pub fn parse(bytes: &[u8], order: ByteOrder, unicode: UnicodeForm) -> Result<Self, ValueError> {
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
            unicode,
            from_str: false,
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

    /// Returns the character code.
    #[must_use]
    pub const fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    /// Returns the form `UNICODE` text is read in.
    #[must_use]
    pub const fn unicode_form(&self) -> UnicodeForm {
        self.unicode
    }

    /// Returns the text bytes after the prefix (the whole value for
    /// [`TextEncoding::Invalid`]).
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Decodes the text, trimming trailing blanks. ASCII and undefined text
    /// stops at the first NUL and is decoded as UTF-8, replacing invalid
    /// bytes. `UNICODE` text is decoded in the value's [`UnicodeForm`]:
    /// as UTF-8 if it is UTF-8, else as UTF-16, whose byte order is taken
    /// from a BOM, else guessed from the text, else the TIFF byte order.
    /// Returns `None` for JIS, which needs conversion tables this crate
    /// does not carry.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        let mut text = match self.encoding {
            TextEncoding::Jis => return None,
            TextEncoding::Unicode => match self.unicode {
                UnicodeForm::Utf8 => utf8_text(&self.data)
                    .map_or_else(|| decode_utf16(&self.data, self.order), String::from),
                UnicodeForm::Utf16 => decode_utf16(&self.data, self.order),
            },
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

/// UTF-16 code units and their byte order: the order from a BOM (which is
/// skipped), else from where the zero bytes are (ASCII-range text has its
/// zeros on the high byte), else the TIFF byte order. A trailing odd byte
/// is left out.
fn utf16_units(data: &[u8], order: ByteOrder) -> (&[[u8; 2]], ByteOrder) {
    let (units, _) = data.as_chunks::<2>();
    match units.split_first() {
        Some(([0xFF, 0xFE], rest)) => (rest, ByteOrder::LittleEndian),
        Some(([0xFE, 0xFF], rest)) => (rest, ByteOrder::BigEndian),
        _ => {
            let zeros_high_first = units.iter().filter(|[a, b]| *a == 0 && *b != 0).count();
            let zeros_high_last = units.iter().filter(|[a, b]| *a != 0 && *b == 0).count();
            let guessed = match zeros_high_first.cmp(&zeros_high_last) {
                core::cmp::Ordering::Greater => ByteOrder::BigEndian,
                core::cmp::Ordering::Less => ByteOrder::LittleEndian,
                core::cmp::Ordering::Equal => order,
            };
            (units, guessed)
        }
    }
}

/// Decodes UTF-16 up to its first NUL, its byte order as [`utf16_units`]
/// finds it, replacing what does not decode.
fn decode_utf16(data: &[u8], order: ByteOrder) -> String {
    let (units, order) = utf16_units(data, order);
    let code_units = units
        .iter()
        .map(|&unit| order.u16(unit))
        .take_while(|&unit| unit != 0);
    char::decode_utf16(code_units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// `UNICODE` text written before Exif 3.0 (UTF-16, decoded as
/// [`UnicodeForm::Utf16`] decodes it) re-encoded as [`EncodedText::new`]
/// encodes text: with the `ASCII` code if it is ASCII, else with the
/// `UNICODE` code as UTF-8, as Exif 3.0 defines it. `None`
/// for a value that is not `UNICODE` text, or whose text does not decode
/// whole (an unpaired surrogate, an odd byte left over, or a NUL before
/// the end; trailing NULs are padding, and dropped), or that is empty.
pub(crate) fn utf16_text_as_utf8(bytes: &[u8], order: ByteOrder) -> Option<Vec<u8>> {
    let (prefix, data) = bytes.split_first_chunk::<8>()?;
    if TextEncoding::of_prefix(prefix) != TextEncoding::Unicode || data.len() % 2 != 0 {
        return None;
    }
    let (units, order) = utf16_units(data, order);
    let units: Vec<u16> = units.iter().map(|&unit| order.u16(unit)).collect();
    let end = units
        .iter()
        .rposition(|&unit| unit != 0)
        .map_or(0, |at| at + 1);
    let units = units.get(..end)?;
    if units.is_empty() || units.contains(&0) {
        return None;
    }
    let text: String = char::decode_utf16(units.iter().copied())
        .collect::<Result<_, _>>()
        .ok()?;
    Some(EncodedText::new(&text).to_bytes())
}

/// `UNICODE` text in a model at Exif 3.0 or later that is not UTF-8 text,
/// as an older writer left it, and so is read as UTF-16
/// ([`UnicodeForm::Utf8`]), rewritten as UTF-8: the text as
/// [`EncodedText::text`] reads it, trailing blanks kept, encoded as
/// [`EncodedText::new`] encodes it (with the `ASCII` code if it is ASCII). Its
/// UTF-16 code units are read in `order` unless the text says otherwise.
/// `None` for a value that is not `UNICODE` text, whose text is UTF-8, or
/// whose UTF-16 does not decode whole, as [`utf16_text_as_utf8`] decodes it:
/// such bytes are left as they are rather than lose what does not decode.
pub(crate) fn utf16_fallback_as_utf8(bytes: &[u8], order: ByteOrder) -> Option<Vec<u8>> {
    let (prefix, data) = bytes.split_first_chunk::<8>()?;
    if TextEncoding::of_prefix(prefix) != TextEncoding::Unicode || !UnicodeForm::Utf8.is_utf16(data)
    {
        return None;
    }
    utf16_text_as_utf8(bytes, order)
}

/// The 8-byte character-code prefix, then the text, as the value holds
/// them. Text a NUL would cut short ([`EncodedText::text`] stops at the
/// first) is refused with [`ValueError::Invalid`]; trailing NULs, as some
/// writers pad with, are kept. JIS and [`TextEncoding::Invalid`] values are
/// not checked.
///
/// `UNICODE` text in the UTF-16 form ([`UnicodeForm::Utf16`], as parsed
/// from a model before Exif 3.0) is stored as [`EncodedText::new`] encodes
/// the text [`EncodedText::text`] reads, trailing blanks kept: its bytes
/// alone could read as other, UTF-8, text. ASCII text gets the `ASCII`
/// code; other text the `UNICODE` code as UTF-8, for which [`Exif::set`]
/// raises the model to 3.0. UTF-16 that does not decode whole (an odd byte
/// left over, an unpaired surrogate) is refused rather than stored with
/// what does not decode lost; empty text (nothing, NULs, or only a
/// byte-order mark) keeps its bytes.
impl IntoValue for EncodedText {
    fn into_value(self, _: Tag) -> Result<Value, ValueError> {
        if self.cut_by_nul() {
            return Err(ValueError::Invalid);
        }
        if self.encoding == TextEncoding::Unicode
            && self.unicode == UnicodeForm::Utf16
            && !self.is_empty_utf16()
        {
            return utf16_text_as_utf8(&self.to_bytes(), self.order)
                .map(Value::Undefined)
                .ok_or(ValueError::Invalid);
        }
        Ok(Value::Undefined(self.to_bytes()))
    }
}

impl EncodedText {
    /// Whether the text is empty UTF-16: whole code units, all of them NUL
    /// after a byte-order mark, if there is one. An odd byte left over is
    /// not empty text.
    fn is_empty_utf16(&self) -> bool {
        self.data.len().is_multiple_of(2)
            && utf16_units(&self.data, self.order)
                .0
                .iter()
                .all(|&unit| unit == [0, 0])
    }

    /// Whether a NUL ends the text before more of it: in code units for
    /// UTF-16, else in bytes. `UNICODE` text is UTF-16 when
    /// [`EncodedText::text`] reads it so, but for text given as a string
    /// ([`EncodedText::new`]), which is UTF-8 even with a NUL inside.
    fn cut_by_nul(&self) -> bool {
        fn cut<T: PartialEq + Default>(mut units: impl Iterator<Item = T>) -> bool {
            units.by_ref().any(|unit| unit == T::default());
            units.any(|unit| unit != T::default())
        }
        match self.encoding {
            TextEncoding::Jis | TextEncoding::Invalid => false,
            TextEncoding::Unicode if !self.from_str && self.unicode.is_utf16(&self.data) => {
                cut(self.data.as_chunks::<2>().0.iter().copied())
            }
            TextEncoding::Unicode | TextEncoding::Ascii | TextEncoding::Undefined => {
                cut(self.data.iter().copied())
            }
        }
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

impl Value {
    /// Whether this is encoded text for `tag` (a tag with the
    /// [`Layout::Text`] layout) with the `UNICODE` prefix and UTF-8 text,
    /// which only Exif 3.0 defines. Empty text does not count.
    pub(crate) fn is_utf8_unicode_text(&self, tag: Tag) -> bool {
        if tag.info().and_then(TagInfo::layout) == Some(Layout::Text)
            && let Self::Undefined(bytes) = self
            && let Some((prefix, data)) = bytes.split_first_chunk::<8>()
            && TextEncoding::of_prefix(prefix) == TextEncoding::Unicode
        {
            return utf8_text(data).is_some_and(|text| !text.is_empty());
        }
        false
    }
}

impl Exif {
    fn encoded_text(&self, tag: Tag) -> Result<Option<EncodedText>, ValueError> {
        match self.entry(tag).map(|e| e.value()) {
            None => Ok(None),
            Some(Value::Undefined(bytes) | Value::Byte(bytes)) => EncodedText::parse(
                bytes,
                self.byte_order(),
                UnicodeForm::of_version(self.exif_version()),
            )
            .map(Some),
            Some(value) => Err(ValueError::WrongType { found: value.ty() }),
        }
    }

    /// The `UserComment` tag. Its `UNICODE` text is read as UTF-8 if the
    /// model declares Exif 3.0 or later ([`UnicodeForm::Utf8`]), else as
    /// UTF-16.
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
        let enc =
            EncodedText::parse(b"ASCII\0\0\0x", ByteOrder::BigEndian, UnicodeForm::Utf8).unwrap();
        assert_eq!(enc.encoding(), TextEncoding::Ascii);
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
                let parsed =
                    EncodedText::parse(&encoded.to_bytes(), block, UnicodeForm::Utf8).unwrap();
                assert_eq!(parsed.text().as_deref(), Some(text));
            }
        }
        let ascii = EncodedText::new("plain");
        assert_eq!(ascii.encoding(), TextEncoding::Ascii);
        assert_eq!(ascii.to_bytes(), b"ASCII\0\0\0plain");
    }

    #[test]
    fn text_cut_short_by_nul_is_refused() {
        let tag = Tag::USER_COMMENT;
        assert_eq!(
            EncodedText::new("a\0b").into_value(tag),
            Err(ValueError::Invalid)
        );
        assert_eq!(
            EncodedText::new("é\0b").into_value(tag),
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
                parsed.into_value(tag),
                Ok(Value::Undefined(bytes.to_vec())),
                "{bytes:?}"
            );
        }
        let cut = EncodedText::parse(
            b"UNICODE\0H\0\0\0i\0",
            ByteOrder::LittleEndian,
            UnicodeForm::Utf16,
        );
        assert_eq!(cut.unwrap().into_value(tag), Err(ValueError::Invalid));
    }

    #[test]
    fn parsed_text_is_checked_for_nul_as_it_is_read() {
        let tag = Tag::USER_COMMENT;
        // Not UTF-8 text (a NUL inside), so read as two UTF-16 units,
        // U+C3A9 and "A" (big-endian, by where the zero byte is), neither
        // a NUL: nothing is cut.
        let bytes = b"UNICODE\0\xC3\xA9\0A";
        let parsed = EncodedText::parse(bytes, ByteOrder::LittleEndian, UnicodeForm::Utf8).unwrap();
        assert_eq!(parsed.text().as_deref(), Some("\u{C3A9}A"));
        assert_eq!(parsed.into_value(tag), Ok(Value::Undefined(bytes.to_vec())));
        // The same bytes given as a string are UTF-8, cut by the NUL.
        assert_eq!(
            EncodedText::new("é\0A").into_value(tag),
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
            let parsed =
                EncodedText::parse(data, ByteOrder::LittleEndian, UnicodeForm::Utf16).unwrap();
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
}
