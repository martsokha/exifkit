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
            && let Some(entry) = self.ifd(info.ifd()).and_then(|ifd| ifd.entry(tag))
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
            |info| info.ifd(),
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

    /// Keeps only the entries for which `keep` returns `true`, in every IFD,
    /// and returns how many were removed. `keep` gets the IFD each entry is
    /// in.
    ///
    /// The offsets and lengths of image data (`StripOffsets`,
    /// `TileByteCounts`, the thumbnail's `JPEGInterchangeFormat` and the
    /// like) are kept without asking `keep`: without them the image cannot
    /// be found. Remove one with [`Ifd::remove`], or the thumbnail with
    /// [`strip`](Self::strip). Emptied IFDs stay.
    ///
    /// ```
    /// use exifkit::Exif;
    /// use exifkit::tag::{Category, Tag};
    ///
    /// let mut exif = Exif::new();
    /// exif.set(Tag::MAKE, "Canon")?;
    /// exif.set(Tag::ARTIST, "Jane Doe")?;
    /// exif.set(Tag::ORIENTATION, 1u16)?;
    ///
    /// // Keep only what the image needs to be shown.
    /// let removed = exif.retain(|_, entry| {
    ///     matches!(entry.tag().category(), Some(Category::Layout | Category::Image))
    /// });
    /// assert_eq!(removed, 2);
    /// assert!(exif.entry(Tag::ORIENTATION).is_some());
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    pub fn retain(&mut self, mut keep: impl FnMut(IfdKind, &Entry) -> bool) -> usize {
        self.ifds
            .iter_mut()
            .map(|ifd| {
                let kind = ifd.kind;
                ifd.retain(|entry| entry.tag.is_data_reference() || keep(kind, entry))
            })
            .sum()
    }

    /// Copies `other`'s metadata into this model, for which `keep` returns
    /// `true`, replacing entries with the same tag. Returns how many entries
    /// were copied.
    ///
    /// IFD0 and the Exif IFD take the same tags. A known tag is replaced
    /// where the target has it, whichever of the two `other` had it in,
    /// preferring the IFD the spec places it in; one the target lacks goes
    /// in that IFD. Lookups return the copied value.
    ///
    /// How to show the image ([`Category::Image`](crate::tag::Category::Image):
    /// orientation, color profile and space, resolution) only fills gaps: a
    /// re-encoder that rotated the pixels or converted their colors wrote its
    /// own values, and they stay.
    ///
    /// This carries metadata onto a file whose image data is new, such as a
    /// re-encoded TIFF: read the new file, merge the old one's metadata into
    /// it, and write it back. What belongs to the file holding the pixels is
    /// never copied, whatever `keep` returns, so the new file stays
    /// readable:
    ///
    /// - only IFD0 and the Exif, GPS and Interoperability IFDs are copied
    ///   (IFD1 and later IFDs are other images);
    /// - [`Category::Layout`](crate::tag::Category::Layout) tags, and tags
    ///   the writer computes, belong to the file;
    /// - the MakerNote, whose internal offsets point into its own file;
    /// - unknown tags in IFD0, which may describe how the pixels are stored.
    ///
    /// The thumbnail is not copied either.
    ///
    /// ```no_run
    /// # fn main() -> exifkit::Result<()> {
    /// use exifkit::{ExifReader, ExifWriter};
    ///
    /// let original = std::fs::read("original.tif")?;
    /// let reencoded = std::fs::read("reencoded.tif")?;
    /// let (source, _) = ExifReader::new().read(&original)?;
    /// let (mut exif, _) = ExifReader::new().read(&reencoded)?;
    /// exif.merge(&source, |_, _| true);
    /// let out = ExifWriter::new().write(&exif, &reencoded)?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn merge(&mut self, other: &Self, mut keep: impl FnMut(IfdKind, &Entry) -> bool) -> usize {
        use crate::tag::{Category, Role};

        let version_of = |entry: &Entry| match &entry.value {
            crate::value::Value::Undefined(bytes) => bytes.clone(),
            _ => Vec::new(),
        };
        let mut copied = 0;
        let mut version_3 = false;
        for ifd in &other.ifds {
            let kind = ifd.kind;
            if !matches!(
                kind,
                IfdKind::Primary | IfdKind::Exif | IfdKind::Gps | IfdKind::Interop
            ) {
                continue;
            }
            for entry in &ifd.entries {
                let copyable = match entry.tag.info() {
                    Some(info) if info.role() != Role::Value => false,
                    // The higher version wins; the copied values raise it
                    // further below, as `set` would.
                    Some(_) if entry.tag == Tag::EXIF_VERSION => self
                        .exif_version()
                        .is_none_or(|own| own < version_of(entry)),
                    Some(info) => match info.category() {
                        Category::Layout => false,
                        // How to show the image is the target's, if it says,
                        // in IFD0 or the Exif IFD (IFD1 is another image).
                        Category::Image => [IfdKind::Primary, IfdKind::Exif]
                            .iter()
                            .all(|&k| self.ifd(k).is_none_or(|own| own.entry(entry.tag).is_none())),
                        _ => true,
                    },
                    None => kind != IfdKind::Primary,
                };
                if !(copyable && keep(kind, entry)) {
                    continue;
                }
                // IFD0 and the Exif IFD take the same tags. A known tag goes
                // where the target has it, preferring the IFD the spec
                // places it in, and there if the target has it in neither:
                // lookups see the copy, and `ExifVersion` stays where the
                // version guard reads it.
                let pair = [IfdKind::Primary, IfdKind::Exif];
                let to = match entry.tag.info() {
                    Some(info) if pair.contains(&kind) && pair.contains(&info.ifd()) => {
                        let home = info.ifd();
                        let away = if home == IfdKind::Primary {
                            IfdKind::Exif
                        } else {
                            IfdKind::Primary
                        };
                        let holds = |k| {
                            self.ifd(k)
                                .is_some_and(|own| own.entry(entry.tag).is_some())
                        };
                        if !holds(home) && holds(away) {
                            away
                        } else {
                            home
                        }
                    }
                    _ => kind,
                };
                // A fresh entry: the donor's offsets mean nothing here.
                let copy = Entry::new(entry.tag, entry.value.clone());
                if self.ifd_mut(to).insert(copy).is_ok() {
                    if pair.contains(&to) {
                        for own in self
                            .ifds
                            .iter_mut()
                            .filter(|own| own.kind != to && pair.contains(&own.kind))
                        {
                            own.remove(entry.tag);
                        }
                    }
                    copied += 1;
                    version_3 |= crate::value::needs_v3(entry.tag, &entry.value);
                }
            }
        }
        if version_3 {
            self.require_version_3();
        }
        copied
    }

    /// The `ExifVersion` bytes, if the Exif IFD has an UNDEFINED one.
    fn exif_version(&self) -> Option<Vec<u8>> {
        match self.ifd(IfdKind::Exif)?.entry(Tag::EXIF_VERSION)?.value() {
            crate::value::Value::Undefined(bytes) => Some(bytes.clone()),
            _ => None,
        }
    }

    /// Removes the groups of metadata `what` names, and returns how many
    /// entries were removed, counting the thumbnail as one.
    ///
    /// ```
    /// use exifkit::{Exif, Strip};
    /// use exifkit::tag::Tag;
    ///
    /// let mut exif = Exif::new();
    /// exif.set(Tag::MAKE, "Canon")?;
    /// exif.set(Tag::DATE_TIME_ORIGINAL, "2024:05:01 12:00:00")?;
    /// exif.set(Tag::ORIENTATION, 1u16)?;
    ///
    /// assert_eq!(exif.strip(Strip::DEVICE | Strip::TIME), 2);
    /// assert!(exif.entry(Tag::ORIENTATION).is_some());
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    pub fn strip(&mut self, what: crate::Strip) -> usize {
        use crate::Strip;

        let mut removed = 0;
        if what.contains(Strip::THUMBNAIL) && self.remove_thumbnail() {
            removed += 1;
        }
        // The whole GPS IFD: every tag in it is a location, known or not.
        if what.contains(Strip::LOCATION)
            && let Some(gps) = self.remove_ifd(IfdKind::Gps)
        {
            removed += gps.entries.len() + gps.duplicates.len();
        }
        removed + self.retain(|_, entry| !what.removes(entry.tag))
    }

    /// Removes the thumbnail, held or still referenced from IFD1, and
    /// returns whether there was one. A thumbnail the reader did not extract
    /// is referenced by IFD1's `JPEGInterchangeFormat`; every copy of the
    /// reference goes, and the bytes of each offset and length paired in
    /// file order are freed when that is safe. An offset with no length to
    /// pair has no known extent, so its bytes stay. In a TIFF page (IFD1
    /// with strips or tiles of its own), `JPEGInterchangeFormat` can be the
    /// image itself, and stays.
    fn remove_thumbnail(&mut self) -> bool {
        let held = self.thumbnail.take().is_some();
        let Some(ifd1) = self
            .ifds
            .iter_mut()
            .find(|ifd| ifd.kind == IfdKind::Thumbnail)
        else {
            return held;
        };
        if ifd1.entry(Tag::STRIP_OFFSETS).is_some() || ifd1.entry(Tag::TILE_OFFSETS).is_some() {
            return held;
        }
        // Every copy, the kept one first and its duplicates in file order.
        let copies = |ifd: &Ifd, tag: Tag| -> Vec<Option<u32>> {
            ifd.entry(tag)
                .into_iter()
                .chain(ifd.duplicates.iter().filter(|e| e.tag == tag))
                .map(|e| u32::from_value(e.value()).ok())
                .collect()
        };
        let offsets = copies(ifd1, Tag::JPEG_INTERCHANGE_FORMAT);
        let lengths = copies(ifd1, Tag::JPEG_INTERCHANGE_FORMAT_LENGTH);
        ifd1.remove(Tag::JPEG_INTERCHANGE_FORMAT);
        ifd1.remove(Tag::JPEG_INTERCHANGE_FORMAT_LENGTH);
        // Copies pair up in file order only when they match in number;
        // otherwise only the first, the pair readers use, is known to
        // belong together. An unpaired copy's bytes stay, as any bytes no
        // tag bounds do.
        let pairs = if offsets.len() == lengths.len() {
            offsets.len()
        } else {
            1
        };
        for (at, len) in offsets.iter().zip(&lengths).take(pairs) {
            if let (Some(at), Some(len)) = (at, len)
                && let Some(end) = at.checked_add(*len)
            {
                self.free_thumbnail(*at..end);
            }
        }
        held || !offsets.is_empty() || !lengths.is_empty()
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
            let kind = tag.info().map_or(crate::ifd::IfdKind::Primary, |i| i.ifd());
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

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use super::Exif;
    use crate::ifd::{Entry, IfdKind};
    use crate::tag::{Namespace, Tag};
    use crate::value::Value;

    fn short(tag: Tag, v: u16) -> Entry {
        Entry::new(tag, Value::Short(vec![v]))
    }

    /// IFD0 with strips, an unknown tag and a duplicate, and IFD1.
    fn model() -> Exif {
        let mut exif = Exif::new();
        let ifd0 = exif.ifd_mut(IfdKind::Primary);
        ifd0.entries = vec![
            short(Tag::IMAGE_WIDTH, 2),
            Entry::new(Tag::MAKE, Value::Ascii(b"Canon".to_vec())),
            Entry::new(Tag::STRIP_OFFSETS, Value::Long(vec![8])),
            Entry::new(Tag::STRIP_BYTE_COUNTS, Value::Long(vec![2])),
            short(Tag::new(Namespace::Main, 0xC000), 1),
        ];
        ifd0.duplicates = vec![Entry::new(Tag::MAKE, Value::Ascii(b"Nikon".to_vec()))];
        exif.ifd_mut(IfdKind::Thumbnail)
            .insert(short(Tag::COMPRESSION, 6))
            .unwrap();
        exif
    }

    #[test]
    fn retain_counts_duplicates_and_keeps_image_data_references() {
        let mut exif = model();
        let mut asked = Vec::new();
        let removed = exif.retain(|kind, entry| {
            asked.push((kind, entry.tag()));
            false
        });
        // Width, Make and its duplicate, the unknown tag, IFD1's Compression.
        assert_eq!(removed, 5);
        assert!(!asked.iter().any(|(_, tag)| tag.is_data_reference()));
        assert!(asked.contains(&(IfdKind::Thumbnail, Tag::COMPRESSION)));
        let left: Vec<Tag> = exif.entries().map(|(_, e)| e.tag()).collect();
        assert_eq!(left, [Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS]);
        assert!(exif.ifd(IfdKind::Primary).unwrap().duplicates().is_empty());
    }

    #[test]
    fn merge_copies_what_is_not_the_files() {
        let mut other = model();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(short(Tag::new(Namespace::Main, 0xC001), 7))
            .unwrap();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(Entry::new(Tag::MAKER_NOTE, Value::Undefined(b"x".to_vec())))
            .unwrap();
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Primary)
            .insert(Entry::new(Tag::MAKE, Value::Ascii(b"Sony".to_vec())))
            .unwrap();

        // Make (replacing Sony), the Exif IFD's unknown tag. Not the width,
        // strips or unknown IFD0 tag (the file's), the MakerNote, IFD1, or
        // Make's duplicate.
        assert_eq!(exif.merge(&other, |_, _| true), 2);
        let tags: Vec<(IfdKind, Tag)> = exif.entries().map(|(k, e)| (k, e.tag())).collect();
        assert_eq!(
            tags,
            [
                (IfdKind::Primary, Tag::MAKE),
                (IfdKind::Exif, Tag::new(Namespace::Main, 0xC001))
            ]
        );
        assert_eq!(
            exif.get::<String>(Tag::MAKE).unwrap().as_deref(),
            Some("Canon")
        );
    }

    #[test]
    fn merge_asks_keep() {
        let mut exif = Exif::new();
        assert_eq!(exif.merge(&model(), |_, entry| entry.tag() != Tag::MAKE), 0);
        assert!(exif.entry(Tag::MAKE).is_none());
    }

    #[test]
    fn ifd_retain_offers_every_entry() {
        let mut exif = model();
        let ifd0 = exif.ifd_mut(IfdKind::Primary);
        assert_eq!(ifd0.retain(|e| e.tag() != Tag::STRIP_OFFSETS), 1);
        assert!(ifd0.entry(Tag::STRIP_OFFSETS).is_none());
    }

    #[test]
    fn strip_keeps_a_pages_image_data_in_ifd1() {
        // An old-style JPEG page: IFD1's JPEGInterchangeFormat is its image.
        let mut exif = Exif::new();
        let ifd1 = exif.ifd_mut(IfdKind::Thumbnail);
        ifd1.entries = vec![
            Entry::new(Tag::STRIP_OFFSETS, Value::Long(vec![100])),
            Entry::new(Tag::STRIP_BYTE_COUNTS, Value::Long(vec![10])),
            Entry::new(Tag::JPEG_INTERCHANGE_FORMAT, Value::Long(vec![100])),
            Entry::new(Tag::JPEG_INTERCHANGE_FORMAT_LENGTH, Value::Long(vec![10])),
        ];
        ifd1.normalize();
        assert_eq!(exif.strip(crate::Strip::THUMBNAIL), 0);
        assert_eq!(exif.ifd(IfdKind::Thumbnail).unwrap().len(), 4);
    }

    #[test]
    fn merge_fills_gaps_in_how_to_show_the_image() {
        let mut other = Exif::new();
        other.set(Tag::ORIENTATION, 6u16).unwrap();
        other
            .set(Tag::X_RESOLUTION, crate::value::Rational::new(300, 1))
            .unwrap();
        other.set(Tag::MAKE, "Canon").unwrap();
        let mut exif = Exif::new();
        // The re-encoder rotated the pixels and said so.
        exif.set(Tag::ORIENTATION, 1u16).unwrap();
        exif.set(Tag::MAKE, "Encoder").unwrap();

        // The resolution and Make; not the orientation.
        assert_eq!(exif.merge(&other, |_, _| true), 2);
        assert_eq!(exif.get::<u16>(Tag::ORIENTATION).unwrap(), Some(1));
        assert!(exif.entry(Tag::X_RESOLUTION).is_some());
        assert_eq!(
            exif.get::<String>(Tag::MAKE).unwrap().as_deref(),
            Some("Canon")
        );
    }

    #[test]
    fn merge_keeps_the_targets_image_tag_from_its_exif_ifd() {
        let mut other = Exif::new();
        other.set(Tag::ORIENTATION, 6u16).unwrap();
        let mut exif = Exif::new();
        // Misplaced, as some writers do, but readable.
        exif.ifd_mut(IfdKind::Exif)
            .insert(short(Tag::ORIENTATION, 1))
            .unwrap();
        assert_eq!(exif.merge(&other, |_, _| true), 0);
        assert_eq!(exif.get::<u16>(Tag::ORIENTATION).unwrap(), Some(1));
    }

    #[test]
    fn merge_replaces_the_targets_value_where_it_is() {
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(Entry::new(Tag::MAKE, Value::Ascii(b"Canon".to_vec())))
            .unwrap();
        let mut exif = Exif::new();
        exif.set(Tag::MAKE, "Sony").unwrap();
        assert_eq!(exif.merge(&other, |_, _| true), 1);
        assert_eq!(
            exif.get::<String>(Tag::MAKE).unwrap().as_deref(),
            Some("Canon")
        );
        assert!(
            exif.ifd(IfdKind::Exif)
                .is_none_or(|ifd| ifd.entry(Tag::MAKE).is_none())
        );

        // A target holding it twice keeps one.
        let mut exif = Exif::new();
        exif.set(Tag::MAKE, "Sony").unwrap();
        exif.ifd_mut(IfdKind::Exif)
            .insert(Entry::new(Tag::MAKE, Value::Ascii(b"Nikon".to_vec())))
            .unwrap();
        assert_eq!(exif.merge(&other, |_, _| true), 1);
        let makes: Vec<(IfdKind, Tag)> = exif
            .entries()
            .map(|(k, e)| (k, e.tag()))
            .filter(|&(_, tag)| tag == Tag::MAKE)
            .collect();
        assert_eq!(makes, [(IfdKind::Primary, Tag::MAKE)]);
        assert_eq!(
            exif.get::<String>(Tag::MAKE).unwrap().as_deref(),
            Some("Canon")
        );
    }

    #[test]
    fn merge_keeps_exif_version_where_the_guard_reads_it() {
        let version = |v: &[u8]| Entry::new(Tag::EXIF_VERSION, Value::Undefined(v.to_vec()));
        let from = |kind, v: &[u8]| {
            let mut other = Exif::new();
            other.ifd_mut(kind).insert(version(v)).unwrap();
            other
        };
        // In both IFDs, the 0230 lands in the Exif IFD, so 0220 cannot
        // lower it afterwards.
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Primary)
            .insert(version(b"0220"))
            .unwrap();
        exif.ifd_mut(IfdKind::Exif)
            .insert(version(b"0220"))
            .unwrap();
        assert_eq!(exif.merge(&from(IfdKind::Exif, b"0230"), |_, _| true), 1);
        assert_eq!(exif.merge(&from(IfdKind::Exif, b"0220"), |_, _| true), 0);
        assert_eq!(exif.exif_version().as_deref(), Some(&b"0230"[..]));
        assert!(
            exif.ifd(IfdKind::Primary)
                .unwrap()
                .entry(Tag::EXIF_VERSION)
                .is_none()
        );

        // Misplaced in the donor, it lands in the target's Exif IFD.
        let mut exif = Exif::new();
        assert_eq!(exif.merge(&from(IfdKind::Primary, b"0232"), |_, _| true), 1);
        assert_eq!(exif.exif_version().as_deref(), Some(&b"0232"[..]));
        assert!(
            exif.ifd(IfdKind::Primary)
                .is_none_or(|ifd| ifd.entry(Tag::EXIF_VERSION).is_none())
        );
    }

    #[test]
    fn merge_keeps_one_copy_in_the_spec_ifd() {
        let date =
            |v: &str| Entry::new(Tag::DATE_TIME_ORIGINAL, Value::Ascii(v.as_bytes().to_vec()));
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Primary)
            .insert(date("2024:05:01 12:00:00"))
            .unwrap();
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Primary)
            .insert(date("2020:01:01 00:00:00"))
            .unwrap();
        exif.ifd_mut(IfdKind::Exif)
            .insert(date("2020:01:01 00:00:00"))
            .unwrap();
        assert_eq!(exif.merge(&other, |_, _| true), 1);
        let dates: Vec<IfdKind> = exif
            .entries()
            .filter(|(_, e)| e.tag() == Tag::DATE_TIME_ORIGINAL)
            .map(|(k, _)| k)
            .collect();
        assert_eq!(dates, [IfdKind::Exif]);
        assert_eq!(
            exif.get::<String>(Tag::DATE_TIME_ORIGINAL)
                .unwrap()
                .as_deref(),
            Some("2024:05:01 12:00:00")
        );
    }

    #[test]
    fn merge_drops_the_donors_offsets() {
        let mut other = Exif::new();
        let mut entry = Entry::new(Tag::ARTIST, Value::Ascii(b"Alice\0".to_vec()));
        entry.source = Some(128);
        entry.at = Some(128..134);
        other.ifd_mut(IfdKind::Primary).insert(entry).unwrap();
        let mut exif = Exif::new();
        assert_eq!(exif.merge(&other, |_, _| true), 1);
        let copy = exif.entry(Tag::ARTIST).unwrap();
        assert_eq!((copy.source, copy.at.clone()), (None, None));
    }

    #[test]
    fn merge_never_lowers_exif_version() {
        let version = |exif: &Exif| exif.exif_version();
        // The target has UTF-8 text, so it declares 3.0.
        let mut exif = Exif::new();
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(version(&exif).as_deref(), Some(&b"0300"[..]));
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(Entry::new(
                Tag::EXIF_VERSION,
                Value::Undefined(b"0230".to_vec()),
            ))
            .unwrap();
        exif.merge(&other, |_, _| true);
        assert_eq!(version(&exif).as_deref(), Some(&b"0300"[..]));

        // A copied UTF-8 value raises it, as `set` would.
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Primary)
            .insert(Entry::new(
                Tag::ARTIST,
                Value::Utf8("Zoë".as_bytes().to_vec()),
            ))
            .unwrap();
        let mut exif = Exif::new();
        exif.merge(&other, |_, _| true);
        assert_eq!(version(&exif).as_deref(), Some(&b"0300"[..]));

        // A higher source version is taken.
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(Entry::new(
                Tag::EXIF_VERSION,
                Value::Undefined(b"0310".to_vec()),
            ))
            .unwrap();
        exif.merge(&other, |_, _| true);
        assert_eq!(version(&exif).as_deref(), Some(&b"0310"[..]));
    }
}
