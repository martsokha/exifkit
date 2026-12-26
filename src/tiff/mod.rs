//! The TIFF building blocks Exif is made of: byte order and field types.
//!
//! Exif data is a TIFF structure. Its [`ByteOrder`] is chosen by the file (`II`
//! or `MM`), and every entry has a field [`Type`], which sets how its value is
//! stored. Both show up in the model, for example in [`Exif::byte_order`] and
//! [`Value::ty`].
//!
//! [`Exif::byte_order`]: crate::Exif::byte_order
//! [`Value::ty`]: crate::value::Value::ty

mod raw;
mod view;

use core::fmt;

pub(crate) use self::raw::{RawEntry, RawIfd, table_len};
pub(crate) use self::view::View;
use crate::error::{Error, Result};

/// Byte order of a TIFF structure: little-endian `II` or big-endian `MM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ByteOrder {
    /// `II`: little-endian (Intel), the least significant byte first.
    LittleEndian,
    /// `MM`: big-endian (Motorola), the most significant byte first.
    BigEndian,
}

impl ByteOrder {
    /// The other byte order: big-endian for little-endian, and back.
    ///
    /// ```
    /// use exifkit::tiff::ByteOrder;
    ///
    /// assert_eq!(ByteOrder::LittleEndian.opposite(), ByteOrder::BigEndian);
    /// ```
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::LittleEndian => Self::BigEndian,
            Self::BigEndian => Self::LittleEndian,
        }
    }

    /// Decodes a `u16` stored in this byte order.
    #[must_use]
    pub const fn u16(self, bytes: [u8; 2]) -> u16 {
        match self {
            Self::LittleEndian => u16::from_le_bytes(bytes),
            Self::BigEndian => u16::from_be_bytes(bytes),
        }
    }

    /// Decodes a `u32` stored in this byte order.
    #[must_use]
    pub const fn u32(self, bytes: [u8; 4]) -> u32 {
        match self {
            Self::LittleEndian => u32::from_le_bytes(bytes),
            Self::BigEndian => u32::from_be_bytes(bytes),
        }
    }

    /// Encodes `v` in this byte order.
    pub(crate) const fn u16_bytes(self, v: u16) -> [u8; 2] {
        match self {
            Self::LittleEndian => v.to_le_bytes(),
            Self::BigEndian => v.to_be_bytes(),
        }
    }

    /// Encodes `v` in this byte order.
    pub(crate) const fn u32_bytes(self, v: u32) -> [u8; 4] {
        match self {
            Self::LittleEndian => v.to_le_bytes(),
            Self::BigEndian => v.to_be_bytes(),
        }
    }

    /// Appends `v` in this byte order.
    pub(crate) fn put_u16(self, out: &mut alloc::vec::Vec<u8>, v: u16) {
        out.extend_from_slice(&self.u16_bytes(v));
    }

    /// Appends `v` in this byte order.
    pub(crate) fn put_u32(self, out: &mut alloc::vec::Vec<u8>, v: u32) {
        out.extend_from_slice(&self.u32_bytes(v));
    }

    /// Appends `v` in this byte order.
    pub(crate) fn put_u64(self, out: &mut alloc::vec::Vec<u8>, v: u64) {
        out.extend_from_slice(&match self {
            Self::LittleEndian => v.to_le_bytes(),
            Self::BigEndian => v.to_be_bytes(),
        });
    }

    /// Decodes a `u64` stored in this byte order.
    #[must_use]
    pub const fn u64(self, bytes: [u8; 8]) -> u64 {
        match self {
            Self::LittleEndian => u64::from_le_bytes(bytes),
            Self::BigEndian => u64::from_be_bytes(bytes),
        }
    }
}

/// The field type of an IFD entry, from BYTE to the Exif 3.0 UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Type {
    /// 1: BYTE, an 8-bit unsigned integer per component.
    Byte,
    /// 2: 7-bit ASCII text, NUL-terminated.
    Ascii,
    /// 3: SHORT, a 16-bit unsigned integer per component.
    Short,
    /// 4: LONG, a 32-bit unsigned integer per component.
    Long,
    /// 5: two `Long`s, numerator then denominator.
    Rational,
    /// 6: SBYTE, an 8-bit signed integer per component.
    SByte,
    /// 7: 8-bit byte whose meaning depends on the tag.
    Undefined,
    /// 8: SSHORT, a 16-bit signed integer per component.
    SShort,
    /// 9: SLONG, a 32-bit signed integer per component.
    SLong,
    /// 10: two `SLong`s, numerator then denominator.
    SRational,
    /// 11: IEEE 754 single-precision float.
    Float,
    /// 12: IEEE 754 double-precision float.
    Double,
    /// 13: offset of a child IFD (TIFF/EP, DNG).
    Ifd,
    /// 129: UTF-8 text, NUL-terminated (Exif 3.0).
    Utf8,
}

impl Type {
    /// Returns the type for a field-type id, or `None` if it is unknown.
    #[must_use]
    pub const fn from_u16(id: u16) -> Option<Self> {
        Some(match id {
            1 => Self::Byte,
            2 => Self::Ascii,
            3 => Self::Short,
            4 => Self::Long,
            5 => Self::Rational,
            6 => Self::SByte,
            7 => Self::Undefined,
            8 => Self::SShort,
            9 => Self::SLong,
            10 => Self::SRational,
            11 => Self::Float,
            12 => Self::Double,
            13 => Self::Ifd,
            129 => Self::Utf8,
            _ => return None,
        })
    }

    /// Returns the field-type id written to the file.
    #[must_use]
    pub const fn to_u16(self) -> u16 {
        match self {
            Self::Byte => 1,
            Self::Ascii => 2,
            Self::Short => 3,
            Self::Long => 4,
            Self::Rational => 5,
            Self::SByte => 6,
            Self::Undefined => 7,
            Self::SShort => 8,
            Self::SLong => 9,
            Self::SRational => 10,
            Self::Float => 11,
            Self::Double => 12,
            Self::Ifd => 13,
            Self::Utf8 => 129,
        }
    }

    /// Returns the size of one value of this type, in bytes.
    #[must_use]
    pub const fn size(self) -> u8 {
        match self {
            Self::Byte | Self::Ascii | Self::SByte | Self::Undefined | Self::Utf8 => 1,
            Self::Short | Self::SShort => 2,
            Self::Long | Self::SLong | Self::Float | Self::Ifd => 4,
            Self::Rational | Self::SRational | Self::Double => 8,
        }
    }
}

/// Looks a field-type id up, as [`Type::from_u16`] does; the error is the
/// unknown id.
impl TryFrom<u16> for Type {
    type Error = u16;

    fn try_from(id: u16) -> core::result::Result<Self, Self::Error> {
        Self::from_u16(id).ok_or(id)
    }
}

/// The field-type id, as [`Type::to_u16`] returns it.
impl From<Type> for u16 {
    fn from(ty: Type) -> Self {
        ty.to_u16()
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Byte => "BYTE",
            Self::Ascii => "ASCII",
            Self::Short => "SHORT",
            Self::Long => "LONG",
            Self::Rational => "RATIONAL",
            Self::SByte => "SBYTE",
            Self::Undefined => "UNDEFINED",
            Self::SShort => "SSHORT",
            Self::SLong => "SLONG",
            Self::SRational => "SRATIONAL",
            Self::Float => "FLOAT",
            Self::Double => "DOUBLE",
            Self::Ifd => "IFD",
            Self::Utf8 => "UTF-8",
        })
    }
}

/// The 8-byte header of a TIFF structure: byte order, magic and IFD0 offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Header {
    /// Byte order of every multi-byte value in the structure.
    pub byte_order: ByteOrder,
    /// Offset of IFD0, relative to the start of the header.
    pub ifd0_offset: u32,
    /// The magic number: [`Header::TIFF`] (42), or a raw format's own value
    /// for a TIFF structure under another name.
    pub magic: u16,
}

impl Header {
    /// Where a CR2 file's header extension sits, past the header: `CR`, a
    /// version, and the offset of the IFD the raw image is in.
    pub(crate) const CR2: core::ops::Range<u64> = Self::LEN as u64..Self::LEN as u64 + 8;
    /// Size of the header, in bytes.
    pub(crate) const LEN: usize = 8;
    /// Olympus ORF (`IIRO` or `MMOR`).
    pub(crate) const ORF: u16 = 0x4F52;
    /// Olympus ORF from some models (`IIRS`).
    pub(crate) const ORF_RS: u16 = 0x5352;
    /// Panasonic RW2 and Leica RWL (`IIU\0`).
    pub(crate) const RW2: u16 = 0x55;
    /// Standard TIFF.
    pub(crate) const TIFF: u16 = 42;

    /// Whether a header with this byte order and magic is one readers
    /// recognize: TIFF in either order, ORF as `IIRO` or `MMOR`, and ORF
    /// `IIRS` and RW2 (`IIU\0`) little-endian only, the only forms those
    /// cameras write.
    #[must_use]
    pub(crate) const fn is_known(byte_order: ByteOrder, magic: u16) -> bool {
        matches!(
            (byte_order, magic),
            (_, Self::TIFF | Self::ORF) | (ByteOrder::LittleEndian, Self::ORF_RS | Self::RW2)
        )
    }

    /// The byte order and magic number of a header that starts with
    /// `head`, if it is one readers recognize ([`Header::is_known`]).
    #[must_use]
    pub(crate) const fn sniff(head: [u8; 4]) -> Option<(ByteOrder, u16)> {
        let [b0, b1, m0, m1] = head;
        let byte_order = match [b0, b1] {
            [b'I', b'I'] => ByteOrder::LittleEndian,
            [b'M', b'M'] => ByteOrder::BigEndian,
            _ => return None,
        };
        let magic = byte_order.u16([m0, m1]);
        if Self::is_known(byte_order, magic) {
            Some((byte_order, magic))
        } else {
            None
        }
    }

    /// Creates a standard TIFF header.
    #[must_use]
    pub(crate) const fn new(byte_order: ByteOrder, ifd0_offset: u32) -> Self {
        Self {
            byte_order,
            ifd0_offset,
            magic: Self::TIFF,
        }
    }

    /// Parses the header at the start of `data`.
    ///
    /// # Errors
    ///
    /// - [`Error::Unsupported`] for BigTIFF (magic 43).
    /// - [`Error::InvalidHeader`] if `data` is shorter than 8 bytes, the
    ///   byte-order mark or magic number is wrong, or IFD0 would overlap
    ///   the header. Besides 42, the ORF and RW2 magic numbers are accepted
    ///   (their structure is TIFF), as [`Header::sniff`] does.
    pub(crate) fn parse(data: &[u8]) -> Result<Self> {
        let Some(&[b0, b1, m0, m1, o0, o1, o2, o3]) = data.first_chunk::<8>() else {
            return Err(Error::InvalidHeader);
        };
        let Some((byte_order, magic)) = Self::sniff([b0, b1, m0, m1]) else {
            return Err(match [b0, b1, m0, m1] {
                [b'I', b'I', 43, 0] | [b'M', b'M', 0, 43] => Error::Unsupported { what: "BigTIFF" },
                _ => Error::InvalidHeader,
            });
        };
        let ifd0_offset = byte_order.u32([o0, o1, o2, o3]);
        if (ifd0_offset as usize) < Self::LEN {
            return Err(Error::InvalidHeader);
        }
        Ok(Self {
            byte_order,
            ifd0_offset,
            magic,
        })
    }

    /// Encodes the header.
    #[must_use]
    pub(crate) const fn to_bytes(self) -> [u8; 8] {
        let order = self.byte_order;
        let [b0, b1] = match order {
            ByteOrder::LittleEndian => *b"II",
            ByteOrder::BigEndian => *b"MM",
        };
        let [m0, m1] = order.u16_bytes(self.magic);
        let [o0, o1, o2, o3] = order.u32_bytes(self.ifd0_offset);
        [b0, b1, m0, m1, o0, o1, o2, o3]
    }
}

/// What some writers put before a TIFF block: JPEG's APP1 header, kept by
/// other formats too.
pub(crate) const EXIF_HEADER: &[u8; 6] = b"Exif\0\0";

/// Whether `lead`, what comes before a TIFF block, is [`EXIF_HEADER`]: the
/// standard lead of a JPEG APP1 payload and of a bare Exif block.
#[must_use]
pub(crate) fn is_exif_header(lead: &[u8]) -> bool {
    lead == EXIF_HEADER
}

/// Where the TIFF block starts in the Exif payload beginning with `head`:
/// at 0 if it begins with a valid TIFF header, else past the Exif header
/// some writers put before it: [`EXIF_HEADER`], `Exif\0` and any byte, or
/// `Exif` followed directly by a TIFF header. Eight bytes are enough.
///
/// Which lead is standard depends on the container, so each caller
/// decides: JPEG's APP1 and a bare Exif block have [`EXIF_HEADER`], the
/// other formats nothing.
#[must_use]
pub(crate) fn tiff_start(head: &[u8]) -> Option<usize> {
    match head {
        [b'E', b'x', b'i', b'f', 0, 0, ..] => Some(EXIF_HEADER.len()),
        [b'E', b'x', b'i', b'f', b0, b1, m0, m1, ..]
            if Header::sniff([*b0, *b1, *m0, *m1]).is_some() =>
        {
            Some(4)
        }
        [b'E', b'x', b'i', b'f', 0, _, ..] => Some(EXIF_HEADER.len()),
        _ => Header::parse(head).is_ok().then_some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trips() {
        for byte_order in [ByteOrder::LittleEndian, ByteOrder::BigEndian] {
            for magic in [Header::TIFF, Header::ORF, Header::ORF_RS, Header::RW2] {
                let header = Header {
                    magic,
                    ..Header::new(byte_order, 8)
                };
                // ORF `IIRS` and RW2 exist only little-endian.
                let known = Header::is_known(byte_order, magic);
                assert_eq!(
                    Header::parse(&header.to_bytes()).ok(),
                    known.then_some(header)
                );
            }
        }
    }

    #[test]
    fn header_rejects_bad_input() {
        assert!(matches!(Header::parse(b"II*\0"), Err(Error::InvalidHeader)));
        // Raw formats spell their magic as letters.
        assert_eq!(Header::parse(b"IIRO\x08\0\0\0").unwrap().magic, Header::ORF);
        assert_eq!(Header::parse(b"MMOR\0\0\0\x08").unwrap().magic, Header::ORF);
        assert_eq!(
            Header::parse(b"IIRS\x08\0\0\0").unwrap().magic,
            Header::ORF_RS
        );
        assert_eq!(
            Header::parse(b"IIU\0\x18\0\0\0").unwrap().magic,
            Header::RW2
        );
        assert!(matches!(
            Header::parse(b"XX*\0\x08\0\0\0"),
            Err(Error::InvalidHeader)
        ));
        assert!(matches!(
            Header::parse(b"II*\0\x04\0\0\0"),
            Err(Error::InvalidHeader)
        ));
        assert!(matches!(
            Header::parse(b"II+\0\x08\0\0\0"),
            Err(Error::Unsupported { .. })
        ));
        // ORF `IIRS` and RW2 exist only little-endian.
        assert!(Header::parse(b"MMRS\0\0\0\x08").is_err());
        assert!(Header::parse(b"MM\0U\0\0\0\x08").is_err());
    }

    #[test]
    fn tiff_starts() {
        assert_eq!(tiff_start(b"Exif\0\0II*\0"), Some(6));
        assert_eq!(tiff_start(b"Exif\0\0"), Some(6));
        assert_eq!(tiff_start(b"Exif\0\x01II*\0"), Some(6));
        assert_eq!(tiff_start(b"ExifMM\0*\0\0\0\x08"), Some(4));
        assert_eq!(tiff_start(b"ExifIIRO"), Some(4));
        assert_eq!(tiff_start(b"ExifXX*\0"), None);
        assert_eq!(tiff_start(b"Exif\0"), None);
        // A TIFF header with nothing before it, as `Header::parse` takes it.
        assert_eq!(tiff_start(b"II*\0\x08\0\0\0"), Some(0));
        assert_eq!(tiff_start(b"MM\0*\0\0\0\x08"), Some(0));
        assert_eq!(tiff_start(b"IIU\0\x18\0\0\0"), Some(0));
        assert_eq!(tiff_start(b"II*\0\x04\0\0\0"), None);
        assert_eq!(tiff_start(b"II*\0"), None);
        assert_eq!(tiff_start(b"II+\0\x08\0\0\0"), None);
    }

    #[test]
    fn type_ids_round_trip() {
        for id in 0..=u16::MAX {
            if let Some(ty) = Type::from_u16(id) {
                assert_eq!(ty.to_u16(), id);
            }
        }
    }

    #[test]
    fn types_convert_to_and_from_ids() {
        assert_eq!(Type::try_from(129), Ok(Type::Utf8));
        assert_eq!(Type::try_from(14), Err(14));
        assert_eq!(u16::from(Type::Rational), 5);
    }
}
