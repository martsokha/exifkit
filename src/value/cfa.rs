//! `CFAPattern`: the color filter array of a one-chip color sensor.
//!
//! The value is UNDEFINED bytes whose two leading SHORTs are in the block's
//! byte order (section 4.6.6.7.34, Figure 23). [`Exif::get`] and [`Exif::set`]
//! read and write it with the model's byte order, through [`Decode`] and
//! [`Encode`].
//!
//! [`Exif::get`]: crate::Exif::get
//! [`Exif::set`]: crate::Exif::set
//! [`Decode`]: crate::value::Decode
//! [`Encode`]: crate::value::Encode

use alloc::vec::Vec;
use core::fmt;

use crate::error::Result;
use crate::tag::CfaColor;
use crate::tiff::ByteOrder;
use crate::value::ValueError;

/// A `CFAPattern` value: the repeating block of the sensor's color filters.
///
/// Section 4.6.6.7.34, Figure 23, Table 13: the colors of the filters in the
/// block of `columns` × `rows` pixels the sensor's color filter array repeats,
/// row by row. Undefined color codes are kept as [`CfaColor::Other`].
///
/// Some cameras (Nikon's among them) write the two sizes in the other byte
/// order than the block's; [`Exif::get`] reads those too, and [`Exif::set`]
/// writes them in the model's byte order.
///
/// ```
/// use exifkit::tag::CfaColor::{Blue, Green, Red};
/// use exifkit::value::CfaPattern;
///
/// // Figure 24: green and red, over blue and green.
/// let pattern = CfaPattern::new(2, 2, vec![Green, Red, Blue, Green])?;
/// assert_eq!(pattern.color(1, 0), Some(Blue));
/// assert_eq!(pattern.to_string(), "[Green, Red] [Blue, Green]");
/// # Ok::<(), exifkit::value::ValueError>(())
/// ```
///
/// [`Exif::get`]: crate::Exif::get
/// [`Exif::set`]: crate::Exif::set
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "CfaPatternRepr"))]
pub struct CfaPattern {
    /// The horizontal repeat, in pixels (the first SHORT).
    columns: u16,
    /// The vertical repeat, in pixels (the second SHORT).
    rows: u16,
    /// `columns` × `rows` colors, row by row.
    colors: Vec<CfaColor>,
}

/// A [`CfaPattern`] as serialized, checked before it becomes one.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct CfaPatternRepr {
    columns: u16,
    rows: u16,
    colors: Vec<CfaColor>,
}

#[cfg(feature = "serde")]
impl TryFrom<CfaPatternRepr> for CfaPattern {
    type Error = ValueError;

    fn try_from(repr: CfaPatternRepr) -> Result<Self, ValueError> {
        Self::new(repr.columns, repr.rows, repr.colors)
    }
}

impl CfaPattern {
    /// A pattern of `columns` × `rows` pixels, its `colors` given row by row.
    ///
    /// Colors compare by their code: `CfaColor::Other(0)` is [`Red`].
    ///
    /// # Errors
    ///
    /// [`ValueError::Invalid`] if there are not `columns` × `rows` colors.
    ///
    /// [`Red`]: CfaColor::Red
    pub fn new(columns: u16, rows: u16, colors: Vec<CfaColor>) -> Result<Self, ValueError> {
        if colors.len() != area(columns, rows) {
            return Err(ValueError::Invalid);
        }
        // Canonical, so a color given as `Other(n)` compares as its code.
        let colors = colors
            .into_iter()
            .map(|c| CfaColor::from_u8(c.to_u8()))
            .collect();
        Ok(Self {
            columns,
            rows,
            colors,
        })
    }

    /// The pattern's width in pixels: its horizontal repeat.
    #[must_use]
    pub const fn columns(&self) -> u16 {
        self.columns
    }

    /// The pattern's height in pixels: its vertical repeat.
    #[must_use]
    pub const fn rows(&self) -> u16 {
        self.rows
    }

    /// The filter colors of the whole pattern, row by row from the top left.
    #[must_use]
    pub fn colors(&self) -> &[CfaColor] {
        &self.colors
    }

    /// The color at `row` and `column`, or `None` outside the pattern.
    ///
    /// Both are counted from 0 at the top left.
    #[must_use]
    pub fn color(&self, row: u16, column: u16) -> Option<CfaColor> {
        if row >= self.rows || column >= self.columns {
            return None;
        }
        let index = usize::from(row) * usize::from(self.columns) + usize::from(column);
        self.colors.get(index).copied()
    }

    /// Decodes the tag's bytes, stored in `order`.
    ///
    /// **quirk:** some cameras (Nikon's among them) write the two SHORTs
    /// big-endian in a little-endian block. When the sizes do not match
    /// the colors that follow in `order`, they are read in the other byte
    /// order, as ExifTool does.
    pub(crate) fn from_bytes(bytes: &[u8], order: ByteOrder) -> Result<Self, ValueError> {
        let Some((&[a, b, c, d], colors)) = bytes.split_first_chunk::<4>() else {
            return Err(ValueError::Invalid);
        };
        let (columns, rows) = [order, order.opposite()]
            .into_iter()
            .map(|order| (order.u16([a, b]), order.u16([c, d])))
            .find(|&(columns, rows)| area(columns, rows) == colors.len())
            .ok_or(ValueError::Invalid)?;
        Ok(Self {
            columns,
            rows,
            colors: colors.iter().map(|&c| CfaColor::from_u8(c)).collect(),
        })
    }

    /// The tag's bytes, in `order`.
    pub(crate) fn to_bytes(&self, order: ByteOrder) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + self.colors.len());
        order.put_u16(&mut out, self.columns);
        order.put_u16(&mut out, self.rows);
        out.extend(self.colors.iter().map(|c| c.to_u8()));
        out
    }
}

/// The number of pixels in a `columns` × `rows` block.
fn area(columns: u16, rows: u16) -> usize {
    usize::from(columns).saturating_mul(usize::from(rows))
}

impl fmt::Display for CfaPattern {
    /// `[Green, Red] [Blue, Green]`: each row in brackets, top to bottom.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let width = usize::from(self.columns).max(1);
        for (i, row) in self.colors.chunks(width).enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            f.write_str("[")?;
            for (j, color) in row.iter().enumerate() {
                if j > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{color}")?;
            }
            f.write_str("]")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use alloc::vec;

    use super::*;
    use crate::exif::Exif;
    use crate::tag;
    use crate::tag::{CfaColor, Tag};
    use crate::test_util::internal::exif_with;
    use crate::value::Value;

    #[test]
    fn figure_24_decodes_in_both_byte_orders() {
        let pattern = CfaPattern::new(
            2,
            2,
            vec![
                CfaColor::Green,
                CfaColor::Red,
                CfaColor::Blue,
                CfaColor::Green,
            ],
        )
        .unwrap();
        let be = [0, 2, 0, 2, 1, 0, 2, 1];
        let le = [2, 0, 2, 0, 1, 0, 2, 1];
        assert_eq!(pattern.to_bytes(ByteOrder::BigEndian), be);
        assert_eq!(pattern.to_bytes(ByteOrder::LittleEndian), le);
        assert_eq!(
            CfaPattern::from_bytes(&be, ByteOrder::BigEndian),
            Ok(pattern.clone())
        );
        assert_eq!(
            CfaPattern::from_bytes(&le, ByteOrder::LittleEndian),
            Ok(pattern.clone())
        );
        assert_eq!(
            (pattern.columns(), pattern.rows(), pattern.colors().len()),
            (2, 2, 4)
        );
        assert_eq!(pattern.color(0, 0), Some(CfaColor::Green));
        assert_eq!(pattern.color(0, 1), Some(CfaColor::Red));
        assert_eq!(pattern.color(1, 0), Some(CfaColor::Blue));
        assert_eq!(pattern.color(2, 0), None);
        assert_eq!(pattern.color(0, 2), None);
        assert_eq!(pattern.to_string(), "[Green, Red] [Blue, Green]");
    }

    #[test]
    fn every_color_and_unknown_codes_round_trip() {
        let colors = [
            (0, CfaColor::Red),
            (1, CfaColor::Green),
            (2, CfaColor::Blue),
            (3, CfaColor::Cyan),
            (4, CfaColor::Magenta),
            (5, CfaColor::Yellow),
            (6, CfaColor::White),
            (7, CfaColor::Other(7)),
            (255, CfaColor::Other(255)),
        ];
        let bytes: Vec<u8> = [9, 0, 1, 0]
            .into_iter()
            .chain(colors.iter().map(|&(code, _)| code))
            .collect();
        let pattern = CfaPattern::from_bytes(&bytes, ByteOrder::LittleEndian).unwrap();
        assert_eq!((pattern.columns(), pattern.rows()), (9, 1));
        let expected: Vec<CfaColor> = colors.iter().map(|&(_, color)| color).collect();
        assert_eq!(pattern.colors(), expected);
        assert_eq!(pattern.to_bytes(ByteOrder::LittleEndian), bytes);
        assert_eq!(
            pattern.to_string(),
            "[Red, Green, Blue, Cyan, Magenta, Yellow, White, Unknown (7), Unknown (255)]"
        );
    }

    #[test]
    fn sizes_in_the_other_byte_order_are_read() {
        // Big-endian sizes in a little-endian block (Nikon).
        let bytes = [0, 2, 0, 2, 2, 1, 1, 0];
        let pattern = CfaPattern::from_bytes(&bytes, ByteOrder::LittleEndian).unwrap();
        assert_eq!((pattern.columns(), pattern.rows()), (2, 2));
        assert_eq!(
            pattern.colors(),
            [
                CfaColor::Blue,
                CfaColor::Green,
                CfaColor::Green,
                CfaColor::Red
            ]
        );
        // Written back, they follow the block's byte order.
        assert_eq!(
            pattern.to_bytes(ByteOrder::LittleEndian),
            [2, 0, 2, 0, 2, 1, 1, 0]
        );
    }

    #[test]
    fn malformed_patterns_are_refused() {
        for bytes in [
            &[][..],
            &[0, 2, 0],
            &[0, 2, 0, 2, 1, 0, 2],
            &[0, 2, 0, 2, 1, 0, 2, 1, 0],
            &[0, 1, 0, 3, 1],
        ] {
            assert_eq!(
                CfaPattern::from_bytes(bytes, ByteOrder::BigEndian),
                Err(ValueError::Invalid)
            );
        }
        assert_eq!(
            CfaPattern::new(2, 2, vec![CfaColor::Red]),
            Err(ValueError::Invalid)
        );
        // Colors given by code compare as the named ones.
        assert_eq!(
            CfaPattern::new(1, 1, vec![CfaColor::Other(1)]),
            CfaPattern::new(1, 1, vec![CfaColor::Green])
        );
        assert_eq!(
            CfaPattern::new(1, 1, vec![CfaColor::Other(1)])
                .unwrap()
                .colors(),
            [CfaColor::Green]
        );
        // An empty pattern follows the layout.
        let empty = CfaPattern::from_bytes(&[0, 0, 0, 0], ByteOrder::BigEndian).unwrap();
        assert_eq!((empty.columns(), empty.rows()), (0, 0));
        assert_eq!(empty.to_string(), "");
    }

    #[test]
    fn it_is_set_and_read_in_the_models_byte_order() {
        let pattern = CfaPattern::new(2, 1, vec![CfaColor::Cyan, CfaColor::Yellow]).unwrap();
        let mut exif = Exif::new();
        assert_eq!(exif.get(tag::CFA_PATTERN), Ok(None));
        exif.set(tag::CFA_PATTERN, pattern.clone()).unwrap();
        let stored = pattern.to_bytes(exif.byte_order());
        assert_eq!(
            exif.entry(Tag::CFA_PATTERN).unwrap().value(),
            &Value::Undefined(stored.into())
        );
        assert_eq!(exif.get(tag::CFA_PATTERN), Ok(Some(pattern)));

        let short = exif_with(&[(Tag::CFA_PATTERN, Value::Short([2, 2].into()))]);
        assert!(matches!(
            short.get(tag::CFA_PATTERN),
            Err(ValueError::WrongType { .. })
        ));
        let byte = exif_with(&[(Tag::CFA_PATTERN, Value::Byte([1, 0, 1, 0, 6].into()))]);
        assert_eq!(
            byte.get(tag::CFA_PATTERN),
            Ok(Some(CfaPattern::new(1, 1, vec![CfaColor::White]).unwrap()))
        );
        let cut = exif_with(&[(Tag::CFA_PATTERN, Value::Undefined([0, 2].into()))]);
        assert_eq!(cut.get(tag::CFA_PATTERN), Err(ValueError::Invalid));
    }
}
