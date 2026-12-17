//! Byte order inside UNDEFINED data (and BYTE text, as some writers store
//! it): some tags store SHORTs, rationals or UTF-16 text in raw bytes, in
//! the TIFF block's byte order. The model keeps the bytes as stored, so
//! writing in the other byte order, or copying a value into a model of the
//! other byte order, converts them here.

use alloc::vec::Vec;
use core::ops::Range;

use crate::tag::{Layout, Tag, TagInfo};
use crate::tiff::{ByteOrder, Type};
use crate::value::{TextEncoding, UnicodeForm, Value, utf16_fallback_as_utf8};

impl Layout {
    /// The layout of `tag`'s data stored as `ty`, if it has one there:
    /// UNDEFINED data, as the spec stores it, and (**quirk**) BYTE text, as
    /// some writers store it and the text getters read it.
    pub(crate) fn of(tag: Tag, ty: Option<Type>) -> Option<Self> {
        let layout = tag.info().and_then(TagInfo::layout)?;
        match ty? {
            Type::Undefined => Some(layout),
            Type::Byte if layout == Self::Text => Some(layout),
            _ => None,
        }
    }

    /// Converts bytes with this layout ([`Layout::of`]: UNDEFINED data, or
    /// BYTE text), stored in `from`, to `to`. `unicode` is the form `UNICODE` text is in, which follows the
    /// version of the model the bytes come from. UTF-8 text has no byte
    /// order, and UTF-16 text has its code units swapped, but in the UTF-8
    /// form (Exif 3.0 and later): there, text that is not UTF-8 is read as
    /// UTF-16, and swapped it could read as other, UTF-8, text, so it is
    /// rewritten as UTF-8 instead, as it reads. Bytes that do not follow
    /// the layout (so which of them are numbers is unknown) are left as
    /// they are. Swaps in place; returns the UTF-8 text to put in the
    /// bytes' place when it rewrites them.
    #[must_use]
    pub(crate) fn reorder(
        self,
        bytes: &mut [u8],
        from: ByteOrder,
        to: ByteOrder,
        unicode: UnicodeForm,
    ) -> Option<Vec<u8>> {
        if from == to {
            return None;
        }
        if self == Self::Text && unicode == UnicodeForm::Utf8 {
            return utf16_fallback_as_utf8(bytes, from);
        }
        // Every field is found before any is swapped: a layout that does
        // not parse to the end changes nothing.
        if let Some(fields) = self.fields(bytes, from, unicode) {
            for (range, width) in fields {
                if let Some(run) = bytes.get_mut(range) {
                    for field in run.chunks_exact_mut(width) {
                        field.reverse();
                    }
                }
            }
        }
        None
    }

    /// The runs of numbers in `bytes`, each with its field width, read with
    /// counts in `order`; `None` if the bytes do not follow the layout.
    fn fields(
        self,
        bytes: &[u8],
        order: ByteOrder,
        unicode: UnicodeForm,
    ) -> Option<Vec<(Range<usize>, usize)>> {
        let mut parser = Parser {
            bytes,
            order,
            at: 0,
            fields: Vec::new(),
        };
        match self {
            Self::Shorts => parser.run(bytes.len() / 2, 2)?,
            Self::Table => {
                let columns = parser.short()?;
                let rows = parser.short()?;
                for _ in 0..columns {
                    parser.text()?;
                }
                parser.rationals(usize::from(columns) * usize::from(rows))?;
            }
            Self::Cfa => {
                let columns = parser.short()?;
                let rows = parser.short()?;
                parser.skip(usize::from(columns) * usize::from(rows))?;
            }
            Self::ExposureTimes => {
                parser.rationals(7)?;
                for _ in 0..parser.short()? {
                    let count = parser.short()?;
                    parser.rationals(usize::from(count))?;
                }
            }
            Self::CountedPairs => {
                let count = parser.short()?;
                parser.run(usize::from(count).checked_mul(2)?, 2)?;
            }
            Self::Text => {
                let code: &[u8; 8] = parser.take(8)?.try_into().ok()?;
                let text = bytes.get(8..).unwrap_or_default();
                if TextEncoding::of_prefix(code) == TextEncoding::Unicode && unicode.is_utf16(text)
                {
                    parser.run(text.len() / 2, 2)?;
                } else {
                    parser.at = bytes.len();
                }
            }
        }
        (parser.at == bytes.len()).then_some(parser.fields)
    }
}

/// Reads a layout front to back, noting where its numbers are.
struct Parser<'a> {
    bytes: &'a [u8],
    order: ByteOrder,
    at: usize,
    fields: Vec<(Range<usize>, usize)>,
}

impl Parser<'_> {
    fn take(&mut self, len: usize) -> Option<&[u8]> {
        let end = self.at.checked_add(len)?;
        let taken = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(taken)
    }

    fn skip(&mut self, len: usize) -> Option<()> {
        self.take(len).map(drop)
    }

    /// `count` fields of `width` bytes.
    fn run(&mut self, count: usize, width: usize) -> Option<()> {
        let start = self.at;
        self.skip(count.checked_mul(width)?)?;
        self.fields.push((start..self.at, width));
        Some(())
    }

    fn short(&mut self) -> Option<u16> {
        let start = self.at;
        let &[a, b] = self.take(2)? else {
            return None;
        };
        self.fields.push((start..self.at, 2));
        Some(self.order.u16([a, b]))
    }

    /// `count` rationals or signed rationals: two 4-byte fields each.
    fn rationals(&mut self, count: usize) -> Option<()> {
        self.run(count.checked_mul(2)?, 4)
    }

    /// A NUL-terminated ASCII string.
    fn text(&mut self) -> Option<()> {
        let len = self.bytes.get(self.at..)?.iter().position(|&b| b == 0)?;
        self.skip(len + 1)
    }
}

impl Value {
    /// Converts the bytes of `tag`'s value, stored in `from`, to `to`, if
    /// its layout puts numbers or UTF-16 text in them ([`Layout::of`]);
    /// `unicode` as [`Layout::reorder`] says.
    pub(crate) fn reorder(
        &mut self,
        tag: Tag,
        from: ByteOrder,
        to: ByteOrder,
        unicode: UnicodeForm,
    ) {
        if let Some(layout) = Layout::of(tag, self.ty())
            && let Self::Undefined(bytes) | Self::Byte(bytes) = self
            && let Some(utf8) = layout.reorder(bytes, from, to, unicode)
        {
            *bytes = utf8.into();
        }
    }
}

#[cfg(test)]
mod tests;
