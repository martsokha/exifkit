//! Zero-copy parsing of one IFD.

use alloc::borrow::Cow;
use core::fmt;

use super::{Type, View};

/// Size of one IFD entry, in bytes.
const ENTRY_LEN: u32 = 12;

/// One IFD, parsed lazily from a [`View`]: its entries and next offset.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawIfd<'a> {
    reader: View<'a>,
    offset: u32,
    declared: u16,
    available: u16,
}

impl<'a> RawIfd<'a> {
    /// Parses the IFD at `offset`. Returns `None` if even the entry count is
    /// out of bounds. Entries that run past the end of the data are dropped;
    /// see [`RawIfd::is_truncated`].
    #[must_use]
    pub(crate) fn parse(reader: View<'a>, offset: u32) -> Option<Self> {
        let declared = reader.u16(offset)?;
        let room = u64::try_from(reader.len())
            .unwrap_or(u64::MAX)
            .saturating_sub(u64::from(offset))
            .saturating_sub(2)
            / u64::from(ENTRY_LEN);
        let available = u16::try_from(room.min(u64::from(declared))).unwrap_or(declared);
        Some(Self {
            reader,
            offset,
            declared,
            available,
        })
    }

    /// Returns the TIFF-relative offset of this IFD.
    #[cfg(test)]
    pub(crate) const fn offset(&self) -> u32 {
        self.offset
    }

    /// Returns the entry count stored in the IFD.
    #[cfg(test)]
    pub(crate) const fn declared_len(&self) -> u16 {
        self.declared
    }

    /// Returns how many entries are actually within bounds.
    #[must_use]
    pub(crate) const fn len(&self) -> u16 {
        self.available
    }

    /// Returns whether some declared entries run past the end of the data.
    #[must_use]
    pub(crate) const fn is_truncated(&self) -> bool {
        self.available < self.declared
    }

    /// Returns the entry at `index`, if it is within bounds.
    #[must_use]
    pub(crate) fn entry(&self, index: u16) -> Option<RawEntry<'a>> {
        if index >= self.available {
            return None;
        }
        let at = self
            .offset
            .checked_add(2)?
            .checked_add(u32::from(index).checked_mul(ENTRY_LEN)?)?;
        Some(RawEntry {
            reader: self.reader,
            offset: at,
            tag: self.reader.u16(at)?,
            type_id: self.reader.u16(at.checked_add(2)?)?,
            count: self.reader.u32(at.checked_add(4)?)?,
            field: self.reader.array(at.checked_add(8)?)?,
        })
    }

    /// Iterates over the entries that are within bounds.
    pub(crate) fn entries(&self) -> impl Iterator<Item = RawEntry<'a>> + use<'a> {
        let ifd = *self;
        (0..self.available).filter_map(move |i| ifd.entry(i))
    }

    /// Returns the offset of the next IFD in the chain, or `None` if it is
    /// zero, missing or the IFD is truncated.
    #[must_use]
    pub(crate) fn next(&self) -> Option<u32> {
        if self.is_truncated() {
            return None;
        }
        let at = self
            .offset
            .checked_add(2)?
            .checked_add(u32::from(self.declared).checked_mul(ENTRY_LEN)?)?;
        self.reader.u32(at).filter(|&next| next != 0)
    }
}

/// One 12-byte IFD entry: tag, type, count, and the value or its offset.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawEntry<'a> {
    reader: View<'a>,
    offset: u32,
    /// Tag id.
    pub tag: u16,
    /// Field-type id.
    pub type_id: u16,
    /// Number of values.
    pub count: u32,
    /// The 4-byte value-or-offset field.
    pub field: [u8; 4],
}

/// Why an entry's value could not be read: unknown type, size or offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum DataError {
    /// The field type is unknown, so the data size cannot be computed.
    UnknownType(u16),
    /// `count × size` overflows.
    TooLarge,
    /// The data lies outside the TIFF block.
    OutOfBounds {
        /// TIFF-relative offset the entry points to.
        offset: u32,
    },
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownType(id) => write!(f, "unknown field type {id}"),
            Self::TooLarge => f.write_str("value size overflows"),
            Self::OutOfBounds { offset } => write!(f, "value at offset {offset} is out of bounds"),
        }
    }
}

impl<'a> RawEntry<'a> {
    /// Returns the TIFF-relative offset of this entry.
    #[must_use]
    pub(crate) const fn offset(&self) -> u32 {
        self.offset
    }

    /// Returns the field type, or `None` if it is unknown.
    #[must_use]
    pub(crate) const fn ty(&self) -> Option<Type> {
        Type::from_u16(self.type_id)
    }

    /// Returns the size of the value data, in bytes.
    ///
    /// # Errors
    ///
    /// Fails for an unknown type or when the size overflows `u32`.
    pub(crate) fn byte_len(&self) -> Result<u32, DataError> {
        let ty = self.ty().ok_or(DataError::UnknownType(self.type_id))?;
        u32::from(ty.size())
            .checked_mul(self.count)
            .ok_or(DataError::TooLarge)
    }

    /// Returns where the value data lives: inside the entry when it fits in
    /// 4 bytes, otherwise at the offset stored in the field.
    ///
    /// # Errors
    ///
    /// Fails like [`RawEntry::byte_len`].
    pub(crate) fn data_offset(&self) -> Result<u32, DataError> {
        if self.byte_len()? <= 4 {
            self.offset.checked_add(8).ok_or(DataError::TooLarge)
        } else {
            Ok(self.reader.byte_order().u32(self.field))
        }
    }

    /// The offset at `index` of an IFD pointer entry, decoded by its type:
    /// LONG and IFD, or SHORT, BYTE or UNDEFINED, which some writers use and
    /// the model accepts alike.
    /// Read on its own, so a long table is never held. `None` for another
    /// type, or an offset past the end.
    #[cfg(feature = "tiff")]
    pub(crate) fn pointer(&self, index: u32) -> Option<u32> {
        // Only the values the entry declares are its pointers.
        if index >= self.count {
            return None;
        }
        let start = self.data_offset().ok()?;
        match self.ty()? {
            // As the walker reads them: a value a byte, for writers that
            // store pointers as bytes.
            Type::Byte | Type::Undefined => self
                .reader
                .bytes(start.checked_add(index)?, 1)
                .and_then(|byte| byte.first().copied())
                .map(u32::from),
            Type::Short => self
                .reader
                .u16(start.checked_add(index.checked_mul(2)?)?)
                .map(u32::from),
            Type::Long | Type::Ifd => self.reader.u32(start.checked_add(index.checked_mul(4)?)?),
            _ => None,
        }
    }

    /// Whether the value lies inside the first `len` bytes of the block.
    #[cfg(feature = "tiff")]
    pub(crate) fn in_file(&self, len: u64) -> bool {
        let (Ok(start), Ok(size)) = (self.data_offset(), self.byte_len()) else {
            return false;
        };
        u64::from(start).saturating_add(u64::from(size)) <= len
    }

    /// Returns the value data: borrowed from a TIFF block in memory, or read
    /// from a stream.
    ///
    /// # Errors
    ///
    /// Fails like [`RawEntry::byte_len`], or with
    /// [`DataError::OutOfBounds`] when the data is not inside the block.
    pub(crate) fn data(&self) -> Result<Cow<'a, [u8]>, DataError> {
        let len = self.byte_len()?;
        let offset = self.data_offset()?;
        self.reader
            .bytes(offset, len)
            .ok_or(DataError::OutOfBounds { offset })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiff::ByteOrder;

    /// Header + IFD at 8 with one SHORT entry (Orientation = 6) and one
    /// out-of-line ASCII entry, then next = 0.
    const TIFF: &[u8] = &[
        b'I', b'I', 42, 0, 8, 0, 0, 0, //
        2, 0, //
        0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, //
        0x0F, 0x01, 2, 0, 6, 0, 0, 0, 38, 0, 0, 0, //
        0, 0, 0, 0, //
        b'C', b'a', b'n', b'o', b'n', 0,
    ];

    #[test]
    fn parses_entries_and_data() {
        let reader = View::new(TIFF, ByteOrder::LittleEndian);
        let ifd = RawIfd::parse(reader, 8).unwrap();
        assert_eq!(ifd.len(), 2);
        assert!(!ifd.is_truncated());
        assert_eq!(ifd.next(), None);
        let entries: alloc::vec::Vec<_> = ifd.entries().collect();
        assert_eq!(entries[0].tag, 0x0112);
        assert_eq!(entries[0].data().as_deref(), Ok(&[6, 0][..]));
        assert_eq!(entries[1].data().as_deref(), Ok(&b"Canon\0"[..]));
    }

    #[test]
    fn truncated_ifd_keeps_what_fits() {
        let short = &TIFF[..30];
        let ifd = RawIfd::parse(View::new(short, ByteOrder::LittleEndian), 8).unwrap();
        assert_eq!(ifd.declared_len(), 2);
        assert_eq!(ifd.len(), 1);
        assert!(ifd.is_truncated());
        assert_eq!(ifd.next(), None);
    }

    #[test]
    fn huge_counts_do_not_allocate_or_panic() {
        let mut data = TIFF.to_vec();
        data[14..18].copy_from_slice(&u32::MAX.to_le_bytes()); // count of entry 0
        let ifd = RawIfd::parse(View::new(&data, ByteOrder::LittleEndian), 8).unwrap();
        let entry = ifd.entry(0).unwrap();
        assert_eq!(entry.byte_len(), Err(DataError::TooLarge));
        assert!(entry.data().is_err());
    }
}
