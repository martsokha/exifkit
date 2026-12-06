//! The Exif model: its IFDs, the thumbnail, and where things sat in the
//! block it was read from.

use alloc::vec::Vec;

use crate::error::Result;
use crate::ifd::{Entry, Ifd, IfdKind};
use crate::tag::{Namespace, Tag};
use crate::tiff::ByteOrder;
use crate::value::{FromValue, ValueError};

/// Exif metadata: a tree of IFDs and their entries, with typed access.
///
/// Equality compares content: byte order, IFDs and thumbnail. Where things
/// sat in the source (IFD offsets, the MakerNote offset, `OffsetSchema`) is
/// layout, not content, and is ignored.
#[derive(Debug, Clone)]
pub struct Exif {
    pub(crate) byte_order: ByteOrder,
    pub(crate) ifds: Vec<Ifd>,
    pub(crate) thumbnail: Option<Vec<u8>>,
    pub(crate) maker_note_offset: Option<u32>,
    pub(crate) offset_schema: Option<i32>,
    pub(crate) layout: Option<SourceLayout>,
}

/// What the reader learned about where things sat in the source block.
///
/// `free` lists the byte ranges the model fully accounts for (IFD tables,
/// value data, the extracted thumbnail): the writer may reuse them. Every
/// other byte (MakerNote data, image strips, vendor data referenced by
/// offset, padding) is kept in place when writing with the source.
#[derive(Debug, Clone, Default)]
pub(crate) struct SourceLayout {
    pub(crate) len: u32,
    pub(crate) free: Vec<core::ops::Range<u32>>,
    pub(crate) maker_note: Option<core::ops::Range<u32>>,
    /// The IFD holding the MakerNote that `maker_note` and
    /// [`Exif::maker_note_offset`] describe.
    pub(crate) maker_note_ifd: Option<IfdKind>,
    pub(crate) thumbnail: Option<u32>,
}

impl PartialEq for Exif {
    fn eq(&self, other: &Self) -> bool {
        self.byte_order == other.byte_order
            && self.ifds == other.ifds
            && self.thumbnail == other.thumbnail
    }
}

impl Eq for Exif {}

impl Default for Exif {
    fn default() -> Self {
        Self::new()
    }
}

impl Exif {
    /// Creates empty metadata in little-endian byte order.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            byte_order: ByteOrder::LittleEndian,
            ifds: Vec::new(),
            thumbnail: None,
            maker_note_offset: None,
            offset_schema: None,
            layout: None,
        }
    }

    /// The byte order the block was read in. An
    /// [`ExifWriter`](crate::ExifWriter) keeps it unless told otherwise.
    #[must_use]
    pub const fn byte_order(&self) -> ByteOrder {
        self.byte_order
    }

    /// Returns the IFDs, sorted by kind.
    #[must_use]
    pub fn ifds(&self) -> &[Ifd] {
        &self.ifds
    }

    /// Returns the IFD of the given kind, if present.
    #[must_use]
    pub fn ifd(&self, kind: IfdKind) -> Option<&Ifd> {
        self.ifds
            .binary_search_by_key(&kind, |ifd| ifd.kind())
            .ok()
            .and_then(|i| self.ifds.get(i))
    }

    /// Returns the entry for `tag`.
    ///
    /// Looks in the IFD the spec places the tag in first, then in every other
    /// IFD of the same namespace, since real files misplace tags.
    #[must_use]
    pub fn entry(&self, tag: Tag) -> Option<&Entry> {
        if let Some(info) = tag.info()
            && let Some(entry) = self.ifd(info.ifd).and_then(|ifd| ifd.entry(tag))
        {
            return Some(entry);
        }
        self.ifds
            .iter()
            .filter(|ifd| ifd.namespace() == tag.namespace())
            .find_map(|ifd| ifd.entry(tag))
    }

    /// Returns the value of `tag` converted to `T`, or `None` if absent.
    ///
    /// # Errors
    ///
    /// Fails if the stored value cannot be converted to `T` losslessly.
    pub fn get<T: FromValue>(&self, tag: Tag) -> Result<Option<T>, ValueError> {
        self.entry(tag).map(|e| T::from_value(&e.value)).transpose()
    }

    /// Iterates over every entry with the IFD it is in.
    pub fn entries(&self) -> impl Iterator<Item = (IfdKind, &Entry)> {
        self.ifds
            .iter()
            .flat_map(|ifd| ifd.entries.iter().map(move |e| (ifd.kind, e)))
    }

    /// Returns the IFD1 JPEG thumbnail, if present and loaded.
    #[must_use]
    pub fn thumbnail(&self) -> Option<&[u8]> {
        self.thumbnail.as_deref()
    }

    /// Returns the TIFF-relative offset of the MakerNote data in the source,
    /// used to keep the MakerNote in place when writing.
    #[must_use]
    pub(crate) const fn maker_note_offset(&self) -> Option<u32> {
        self.maker_note_offset
    }

    /// Returns the source's `OffsetSchema` (0xEA1D): how far an earlier
    /// writer moved the MakerNote. The writer keeps it consistent.
    #[must_use]
    pub(crate) const fn offset_schema(&self) -> Option<i32> {
        self.offset_schema
    }

    /// Returns the IFD of the given kind, creating it if it is missing.
    pub fn ifd_mut(&mut self, kind: IfdKind) -> &mut Ifd {
        let index = match self.ifds.binary_search_by_key(&kind, |ifd| ifd.kind) {
            Ok(i) => i,
            Err(i) => {
                self.ifds.insert(i, Ifd::new(kind));
                i
            }
        };
        // The index was just found or inserted, so it is in bounds.
        #[allow(clippy::indexing_slicing)]
        &mut self.ifds[index]
    }

    /// Removes and returns the IFD of the given kind.
    pub fn remove_ifd(&mut self, kind: IfdKind) -> Option<Ifd> {
        let index = self.ifds.binary_search_by_key(&kind, |ifd| ifd.kind).ok()?;
        Some(self.ifds.remove(index))
    }

    /// Inserts an entry into the IFD the spec places its tag in (IFD0 for
    /// unknown tags of the main namespace), replacing any previous value.
    ///
    /// # Errors
    ///
    /// As [`Ifd::insert`].
    pub fn insert(&mut self, entry: Entry) -> Result<Option<Entry>> {
        let tag = entry.tag;
        let kind = tag.info().map_or(
            match tag.namespace() {
                Namespace::Gps => IfdKind::Gps,
                Namespace::Interop => IfdKind::Interop,
                _ => IfdKind::Primary,
            },
            |info| info.ifd,
        );
        self.ifd_mut(kind).insert(entry)
    }

    /// Removes `tag` from every IFD of its namespace, returning the first
    /// value found.
    pub fn remove(&mut self, tag: Tag) -> Option<Entry> {
        let mut removed = None;
        for ifd in self
            .ifds
            .iter_mut()
            .filter(|ifd| ifd.namespace() == tag.namespace())
        {
            let entry = ifd.remove(tag);
            removed = removed.or(entry);
        }
        removed
    }

    /// Sets or removes the IFD1 JPEG thumbnail. Setting one creates IFD1 if
    /// it is missing, since the thumbnail is referenced from there; removing
    /// one leaves IFD1 and its other tags alone.
    pub fn set_thumbnail(&mut self, jpeg: Option<Vec<u8>>) {
        if jpeg.is_some() {
            self.ifd_mut(IfdKind::Thumbnail);
        }
        self.thumbnail = jpeg;
    }
}

/// Builds models directly, for unit tests of the typed helpers.
#[cfg(test)]
pub(crate) mod tests_support {
    use super::Exif;
    use crate::ifd::{Entry, Ifd};
    use crate::tag::Tag;
    use crate::value::Value;

    /// An [`Exif`] holding each value in the IFD the spec places its tag in.
    pub(crate) fn exif_with(values: &[(Tag, Value)]) -> Exif {
        let mut exif = Exif::new();
        for (tag, value) in values {
            let kind = tag.info().map_or(crate::ifd::IfdKind::Primary, |i| i.ifd);
            let index = match exif.ifds.binary_search_by_key(&kind, Ifd::kind) {
                Ok(i) => i,
                Err(i) => {
                    exif.ifds.insert(i, Ifd::new(kind));
                    i
                }
            };
            let ifd = &mut exif.ifds[index];
            ifd.entries.push(Entry::new(*tag, value.clone()));
            ifd.normalize();
        }
        exif
    }
}
