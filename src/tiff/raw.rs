//! Zero-copy parsing of one IFD.

use core::ops::Range;

use super::{Type, View};

/// Size of one IFD entry, in bytes.
const ENTRY_LEN: u32 = 12;

/// Size of an IFD table of `entries` entries, in bytes: the entry count,
/// the entries and the next-IFD offset.
pub(crate) const fn table_len(entries: u64) -> u64 {
    entries.saturating_mul(ENTRY_LEN as u64).saturating_add(6)
}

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
        let [t0, t1, y0, y1, c0, c1, c2, c3, f0, f1, f2, f3] = self.reader.array(at)?;
        let order = self.reader.byte_order();
        Some(RawEntry {
            reader: self.reader,
            offset: at,
            tag: order.u16([t0, t1]),
            type_id: order.u16([y0, y1]),
            count: order.u32([c0, c1, c2, c3]),
            field: [f0, f1, f2, f3],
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

/// Why an entry's value cannot be located: its type is unknown, or its size
/// overflows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DataError {
    /// The field type is unknown, so the data size cannot be computed.
    UnknownType(u16),
    /// `count × size` overflows.
    TooLarge,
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

    /// Returns where the value data lives, as a TIFF-relative range: inside
    /// the entry when it fits in 4 bytes, otherwise at the offset stored in
    /// the field. Computed in `u64`, so it cannot overflow.
    ///
    /// # Errors
    ///
    /// Fails like [`RawEntry::byte_len`].
    pub(crate) fn span(&self) -> Result<Range<u64>, DataError> {
        let len = self.byte_len()?;
        let start = if len <= 4 {
            u64::from(self.offset) + 8
        } else {
            u64::from(self.reader.byte_order().u32(self.field))
        };
        Ok(start..start + u64::from(len))
    }

    /// Where the value is ([`RawEntry::span`]), if all of it is in the
    /// block: a reader drops a value that is not, unread.
    #[cfg(feature = "tiff")]
    pub(crate) fn span_in_block(&self) -> Option<Range<u64>> {
        self.span().ok().filter(|span| self.reader.contains(span))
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
        let start = u32::try_from(self.span().ok()?.start).ok()?;
        match self.ty()? {
            // As the walker reads them: a value a byte, for writers that
            // store pointers as bytes.
            Type::Byte | Type::Undefined => self
                .reader
                .array(start.checked_add(index)?)
                .map(|[byte]| u32::from(byte)),
            Type::Short => self
                .reader
                .u16(start.checked_add(index.checked_mul(2)?)?)
                .map(u32::from),
            Type::Long | Type::Ifd => self.reader.u32(start.checked_add(index.checked_mul(4)?)?),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;
    use crate::test_util::files::tiff::{ASCII, SHORT, Tiff};
    use crate::tiff::ByteOrder;

    /// IFD0 with one SHORT entry (Orientation = 6) and one out-of-line
    /// ASCII entry (Make = "Canon"), then next = 0; and IFD0's offset.
    fn tiff() -> (Vec<u8>, u32) {
        let mut t = Tiff::new();
        let make = t.blob(b"Canon\0");
        let ifd0 = t.ifd(&[(0x0112, SHORT, 1, 6), (0x010F, ASCII, 6, make)], 0);
        (t.root(ifd0), ifd0)
    }

    #[test]
    fn parses_entries_and_data() {
        let (tiff, ifd0) = tiff();
        let reader = View::new(&tiff, ByteOrder::LittleEndian);
        let ifd = RawIfd::parse(reader, ifd0).unwrap();
        assert_eq!(ifd.len(), 2);
        assert!(!ifd.is_truncated());
        assert_eq!(ifd.next(), None);
        let entries: Vec<_> = ifd.entries().collect();
        assert_eq!(entries[0].tag, 0x0112);
        let data = |entry: &RawEntry<'_>| reader.get(entry.span().unwrap());
        assert_eq!(data(&entries[0]).as_deref(), Some(&[6, 0][..]));
        assert_eq!(data(&entries[1]).as_deref(), Some(&b"Canon\0"[..]));
    }

    #[test]
    fn truncated_ifd_keeps_what_fits() {
        // Cut inside entry 1, at its field.
        let (tiff, ifd0) = tiff();
        let short = &tiff[..Tiff::field(ifd0, 1) as usize];
        let ifd = RawIfd::parse(View::new(short, ByteOrder::LittleEndian), ifd0).unwrap();
        assert_eq!(ifd.declared_len(), 2);
        assert_eq!(ifd.len(), 1);
        assert!(ifd.is_truncated());
        assert_eq!(ifd.next(), None);
    }

    #[test]
    fn huge_counts_do_not_allocate_or_panic() {
        let mut t = Tiff::new();
        let ifd0 = t.ifd(&[(0x0112, SHORT, u32::MAX, 6)], 0);
        let data = t.root(ifd0);
        let ifd = RawIfd::parse(View::new(&data, ByteOrder::LittleEndian), ifd0).unwrap();
        let entry = ifd.entry(0).unwrap();
        assert_eq!(entry.byte_len(), Err(DataError::TooLarge));
        assert_eq!(entry.span(), Err(DataError::TooLarge));
    }
}
