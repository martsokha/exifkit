//! The Exif model: its IFDs, the thumbnail, and where things sat in the
//! block it was read from.

use alloc::vec::Vec;

use crate::error::{Error, Result};
use crate::ifd::{Entry, Ifd, IfdKind};
use crate::tag::{Namespace, Tag, Version};
use crate::tiff::ByteOrder;
use crate::value::{FromValue, IntoValue, UnicodeForm, Value, ValueError};

/// Exif metadata: a tree of IFDs and their entries, with typed access.
///
/// Equality compares content: byte order, IFDs and thumbnail. Where things
/// sat in the source (IFD offsets, the MakerNote offset, `OffsetSchema`) is
/// layout, not content, and is ignored.
///
/// With `serde`, the content is serialized: byte order, IFDs and thumbnail.
/// Where things sat in the source is not, so a model read back writes like
/// a model built in code: a MakerNote that moved is not tracked, and a TIFF
/// file takes it only through [`merge`](Self::merge).
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "ExifRepr"))]
pub struct Exif {
    pub(crate) byte_order: ByteOrder,
    pub(crate) ifds: Vec<Ifd>,
    pub(crate) thumbnail: Option<Vec<u8>>,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) layout: Option<SourceLayout>,
}

/// IFD0 and the Exif IFD, which take the same tags: [`Exif::merge`] puts
/// a tag in whichever of the two the target already has it in.
const PRIMARY_AND_EXIF: [IfdKind; 2] = [IfdKind::Primary, IfdKind::Exif];

/// An [`Exif`] as serialized, checked before it becomes one.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct ExifRepr {
    byte_order: ByteOrder,
    ifds: Vec<Ifd>,
    thumbnail: Option<Vec<u8>>,
}

#[cfg(feature = "serde")]
impl TryFrom<ExifRepr> for Exif {
    type Error = &'static str;

    /// Refuses two IFDs of the same kind, a page of the IFD0 chain whose
    /// predecessor is not in the model, and a SubIFD whose parent is not
    /// (IFD0 always is: the writer writes it) or that leads back to itself.
    /// Sorts the IFDs as a read does, and gives a thumbnail its IFD1, as
    /// [`Exif::set_thumbnail`] does.
    fn try_from(mut repr: ExifRepr) -> core::result::Result<Self, Self::Error> {
        if repr.thumbnail.is_some() && !repr.ifds.iter().any(|ifd| ifd.kind == IfdKind::Thumbnail) {
            repr.ifds.push(Ifd::new(IfdKind::Thumbnail));
        }
        repr.ifds.sort_by_key(Ifd::kind);
        if repr
            .ifds
            .windows(2)
            .any(|w| matches!(w, [a, b] if a.kind == b.kind))
        {
            return Err("two IFDs of the same kind");
        }
        let ifds = &repr.ifds;
        let index = |kind: IfdKind| ifds.binary_search_by_key(&kind, |ifd| ifd.kind).ok();
        for ifd in ifds {
            // The writer links each page to the one before it.
            if let IfdKind::Chain(_) = ifd.kind
                && let Some(before) = ifd.kind.prev_in_chain()
                && index(before).is_none()
            {
                return Err("a chain IFD's predecessor is not in the model");
            }
        }
        // Up the SubIFD parents: each must exist, and the walk must not come
        // back to an IFD on its own path. Each IFD is walked once.
        #[derive(Clone, Copy, PartialEq)]
        enum Seen {
            No,
            OnPath,
            Checked,
        }
        let mut seen = alloc::vec![Seen::No; ifds.len()];
        let mut path = Vec::new();
        for start in 0..ifds.len() {
            let mut at = start;
            while let Some(ifd) = ifds.get(at)
                && let IfdKind::SubIfd(_) = ifd.kind
            {
                match seen.get(at) {
                    Some(Seen::Checked) => break,
                    Some(Seen::OnPath) => return Err("SubIFD parents loop"),
                    _ => {}
                }
                if let Some(slot) = seen.get_mut(at) {
                    *slot = Seen::OnPath;
                }
                path.push(at);
                match ifd.parent {
                    Some(IfdKind::Primary) => break,
                    parent => {
                        at = parent
                            .and_then(index)
                            .ok_or("a SubIFD's parent is not in the model")?;
                    }
                }
            }
            for i in path.drain(..) {
                if let Some(slot) = seen.get_mut(i) {
                    *slot = Seen::Checked;
                }
            }
        }
        let mut exif = Self {
            byte_order: repr.byte_order,
            ifds: repr.ifds,
            ..Self::new()
        };
        exif.set_thumbnail(repr.thumbnail);
        Ok(exif)
    }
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
    /// The MakerNote the reader tracked: the IFD holding it, and where its
    /// data sat.
    pub(crate) maker_note: Option<(IfdKind, core::ops::Range<u32>)>,
    /// The source's `OffsetSchema` (0xEA1D): how far an earlier writer
    /// moved the MakerNote.
    pub(crate) offset_schema: Option<i32>,
    pub(crate) thumbnail: Option<u32>,
    /// The ranges the model's offset/length pairs referenced when it was
    /// read ([`Exif::referenced`]): a range no longer referenced when
    /// writing is freed, however its reference was removed. `None` if they
    /// were not recorded (past the reader's allocation budget): what was
    /// removed is then unknown, so the writer keeps only what the model
    /// references, as with
    /// [`ExifWriter::preserve_unreferenced(false)`](crate::ExifWriter::preserve_unreferenced).
    pub(crate) referenced: Option<Vec<core::ops::Range<u32>>>,
}

/// The version an `ExifVersion` value declares: four ASCII digits, stored
/// as UNDEFINED, as the spec says, or as ASCII or BYTE, as some writers do.
fn version_of(value: &Value) -> Option<Version> {
    match value {
        Value::Undefined(bytes) | Value::Ascii(bytes) | Value::Byte(bytes) => {
            Version::from_digits(bytes)
        }
        _ => None,
    }
}

/// The IFD [`Exif::insert`] puts `tag` in: the one the spec places it in,
/// else its namespace's (IFD0 for the main namespace).
fn home(tag: Tag) -> IfdKind {
    tag.info().map_or(
        match tag.namespace() {
            Namespace::Gps => IfdKind::Gps,
            Namespace::Interop => IfdKind::Interop,
            _ => IfdKind::Primary,
        },
        |info| info.ifd(),
    )
}

/// Whether `version` is Exif 3.0 or later.
fn is_v3(version: Option<Version>) -> bool {
    version.is_some_and(|v| v >= Version::new(3, 0))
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

    /// Returns the main image's entry for `tag`, from IFD0 or the Exif IFD
    /// (which take the same tags), the one the spec places it in first.
    /// Unlike [`Exif::entry`], other images (IFD1, SubIFDs, later pages)
    /// are not looked in.
    pub(crate) fn main_entry(&self, tag: Tag) -> Option<&Entry> {
        let home = tag.info().map(|info| info.ifd());
        let [first, second] = if home == Some(IfdKind::Exif) {
            [IfdKind::Exif, IfdKind::Primary]
        } else {
            PRIMARY_AND_EXIF
        };
        [first, second]
            .into_iter()
            .find_map(|kind| self.ifd(kind)?.entry(tag))
    }

    /// Removes `tag` from the main image: IFD0 and the Exif IFD.
    pub(crate) fn remove_from_main(&mut self, tag: Tag) {
        for ifd in self
            .ifds
            .iter_mut()
            .filter(|ifd| PRIMARY_AND_EXIF.contains(&ifd.kind))
        {
            ifd.remove(tag);
        }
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
    pub(crate) fn maker_note_offset(&self) -> Option<u32> {
        let (_, range) = self.layout.as_ref()?.maker_note.as_ref()?;
        Some(range.start)
    }

    /// Returns the source's `OffsetSchema` (0xEA1D): how far an earlier
    /// writer moved the MakerNote. The writer keeps it consistent.
    #[must_use]
    pub(crate) fn offset_schema(&self) -> Option<i32> {
        self.layout.as_ref()?.offset_schema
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
        self.ifd_mut(home(entry.tag)).insert(entry)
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

    /// Sets a tag to a typed value, in the IFD the spec places it in, and
    /// returns the previous value.
    ///
    /// The value is converted with [`IntoValue`] and checked against the
    /// tag table: allowed type, count, and for enumerations a defined
    /// value. Text needing UTF-8 (a UTF-8 string, or encoded text with
    /// the `UNICODE` prefix and UTF-8 text, as Exif 3.0 defines it) and
    /// tags introduced in Exif 3.0 raise `ExifVersion` to `"0300"` (adding
    /// it if missing), since older readers do not expect them. Raising it
    /// across 3.0, so or by setting `ExifVersion`, rewrites a
    /// `GPSAltitudeRef` of 0 or 1 (sea level before
    /// 3.0) as 2 or 3, which mean sea level since, and the main image's
    /// other encoded text with the `UNICODE` code from UTF-16 to UTF-8, or
    /// to the `ASCII` code for ASCII text (text that does not decode whole
    /// stays as it is). Unknown tags are
    /// stored unchecked. To store a non-conforming value on purpose, use
    /// [`Exif::insert`].
    ///
    /// ```
    /// use exifkit::Exif;
    /// use exifkit::tag::{Orientation, Tag};
    ///
    /// let mut exif = Exif::new();
    /// exif.set(Tag::ARTIST, "Jane Doe")?;
    /// exif.set(Tag::ORIENTATION, Orientation::Rotate180)?;
    /// exif.set(Tag::X_RESOLUTION, 300u32)?; // RATIONAL 300/1
    /// assert!(exif.set(Tag::ORIENTATION, 42u16).is_err()); // not a defined value
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// - [`Error::InvalidValue`] if the value does not fit the tag.
    /// - [`Error::InvalidEntry`] for tags the writer computes (pointers,
    ///   data offsets and lengths).
    pub fn set<T: IntoValue>(&mut self, tag: Tag, value: T) -> Result<Option<Value>> {
        let value = Self::checked(tag, value)?;
        let v3 = tag != Tag::EXIF_VERSION && value.needs_v3(tag, UnicodeForm::Utf8);
        let before = self.exif_version();
        let previous = self.insert(Entry::new(tag, value))?;
        if v3 {
            self.require_version_3();
        }
        // Raised across 3.0, by the value or as `ExifVersion` itself.
        if !is_v3(before) && is_v3(self.exif_version()) {
            self.remap_altitude_ref();
            // All but the value just set, which is the caller's.
            let set = (home(tag), tag);
            self.transcode_legacy_text(|kind, text, duplicate| duplicate || (kind, text) != set);
        }
        Ok(previous.map(Entry::into_value))
    }

    /// `value` converted for `tag` and checked against the tag table, as
    /// [`Exif::set`] stores it: an edit setting several tags checks them
    /// all first, so a failure changes nothing.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] if the value does not fit the tag.
    pub(crate) fn checked<T: IntoValue>(tag: Tag, value: T) -> Result<Value> {
        let invalid = |error| Error::InvalidValue { tag, error };
        let value = value.into_value(tag).map_err(invalid)?;
        if let Some(info) = tag.info() {
            info.check(&value).map_err(invalid)?;
        }
        Ok(value)
    }

    /// Makes the Exif IFD declare `ExifVersion` 3.0 or higher, as UNDEFINED
    /// four ASCII digits. Only the Exif IFD's counts: that is where readers
    /// look for it, so one misplaced elsewhere does not spare the model its
    /// own. The Exif IFD gets the main image's version
    /// ([`Exif::exif_version`]: the Exif IFD's, else IFD0's, in any type)
    /// if it is 3.0 or higher, so the version is never lowered, and
    /// `"0300"` otherwise.
    fn require_version_3(&mut self) {
        let declared = self
            .ifd(IfdKind::Exif)
            .and_then(|ifd| ifd.entry(Tag::EXIF_VERSION))
            .map(Entry::value);
        if let Some(value @ Value::Undefined(bytes)) = declared
            && bytes.len() == 4
            && is_v3(version_of(value))
        {
            return;
        }
        let digits = self
            .exif_version()
            .filter(|&v| is_v3(Some(v)))
            .and_then(Version::digits)
            .unwrap_or(*b"0300");
        let _ = self.insert(Entry::new(
            Tag::EXIF_VERSION,
            Value::Undefined(digits.to_vec()),
        ));
    }

    /// Rewrites the GPS IFD's `GPSAltitudeRef` from its meaning before Exif
    /// 3.0 to its meaning since: 0 (above sea level) becomes 2 and 1 (below)
    /// becomes 3, in the same type. Called when the model's version is
    /// raised across 3.0, which redefined 0 and 1 as ellipsoidal height.
    /// Other values are left alone. A `GPSAltitude` without a reference,
    /// above sea level before 3.0 (the reference defaults to 0), gets the
    /// reference 2, as BYTE.
    fn remap_altitude_ref(&mut self) {
        let Some(gps) = self.ifds.iter_mut().find(|ifd| ifd.kind == IfdKind::Gps) else {
            return;
        };
        if gps.entry(Tag::GPS_ALTITUDE).is_some() && gps.entry(Tag::GPS_ALTITUDE_REF).is_none() {
            let _ = gps.insert(Entry::new(
                Tag::GPS_ALTITUDE_REF,
                Value::Byte(alloc::vec![2]),
            ));
            return;
        }
        for entry in gps
            .entries
            .iter_mut()
            .chain(gps.duplicates.iter_mut())
            .filter(|entry| entry.tag == Tag::GPS_ALTITUDE_REF)
        {
            let reference = match &mut entry.value {
                Value::Byte(bytes) | Value::Undefined(bytes) => match bytes.as_mut_slice() {
                    [r @ (0 | 1)] => r,
                    _ => continue,
                },
                // **quirk:** ASCII "0" or "1", read up to the first NUL as
                // `Gps::altitude` reads it; the padding after stays.
                Value::Ascii(bytes) => match bytes.split_mut(|&b| b == 0).next() {
                    Some([r @ (b'0' | b'1')]) => r,
                    _ => continue,
                },
                _ => continue,
            };
            *reference += 2;
        }
    }

    /// Rewrites the main image's encoded text (`UserComment` and the GPS
    /// text tags, in IFD0, the Exif IFD and the GPS IFD, duplicates
    /// included) that has the `UNICODE` code and was written before Exif
    /// 3.0, from UTF-16 to UTF-8, as 3.0 defines it, or to the `ASCII` code
    /// for ASCII text, as [`EncodedText::new`](crate::value::EncodedText::new)
    /// encodes it. Called when the
    /// model's version is raised across 3.0. `legacy` says, for an entry's
    /// IFD and tag and whether it is a duplicate, whether it was written
    /// before 3.0. Text that does not decode whole stays as it is.
    fn transcode_legacy_text(&mut self, mut legacy: impl FnMut(IfdKind, Tag, bool) -> bool) {
        let order = self.byte_order;
        for ifd in self
            .ifds
            .iter_mut()
            .filter(|ifd| matches!(ifd.kind, IfdKind::Primary | IfdKind::Exif | IfdKind::Gps))
        {
            let kind = ifd.kind;
            let entries = ifd.entries.iter_mut().map(|entry| (entry, false));
            let duplicates = ifd.duplicates.iter_mut().map(|entry| (entry, true));
            for (entry, duplicate) in entries.chain(duplicates) {
                if entry.tag.info().and_then(crate::tag::TagInfo::layout)
                    != Some(crate::tag::Layout::Text)
                    || !legacy(kind, entry.tag, duplicate)
                {
                    continue;
                }
                // **quirk:** BYTE text, as some writers store it, is read
                // as UNDEFINED is, and converted the same, keeping its type.
                if let Value::Undefined(bytes) | Value::Byte(bytes) = &mut entry.value
                    && let Some(utf8) = crate::value::utf16_text_as_utf8(bytes, order)
                {
                    *bytes = utf8;
                }
            }
        }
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
    /// A higher `ExifVersion` is copied, as UNDEFINED four digits; a lower
    /// one is not. Each model's version is its main image's (the Exif
    /// IFD's, else IFD0's). A `GPSAltitudeRef` of 0 or 1 written before Exif 3.0,
    /// the target's or a copied one, becomes 2 or 3 if the result declares
    /// 3.0 or higher: 3.0 redefined 0 and 1 as ellipsoidal height. A
    /// copied `GPSAltitude` whose donor has no reference gets the donor's
    /// default written out, so its datum stays the donor's. A copied value
    /// only Exif 3.0 can hold raises the result to 3.0, as
    /// [`set`](Self::set) does: UTF-8 text, a 3.0 tag, and a 3.0 donor's
    /// ellipsoidal altitude (reference 0 or 1, or none). Encoded text with
    /// the `UNICODE` prefix is UTF-8 from a donor at 3.0 or higher and
    /// UTF-16 from one below ([`UnicodeForm`]); in a result at 3.0 or
    /// higher, UTF-16 text, the target's from before 3.0 or a copied one
    /// from a donor below 3.0, is rewritten as UTF-8, as
    /// [`set`](Self::set) does when it raises the version. So is a 3.0
    /// donor's text that is not UTF-8 (read as UTF-16) when the byte orders
    /// differ, rather than swapped, which raises the result to 3.0 too.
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
        // Whose `GPSAltitudeRef` the result holds, and under which version
        // it was written: Exif 3.0 changed what 0 and 1 mean.
        let before = self.exif_version();
        let mut altitude_ref_from_donor = false;
        let mut altitude_from_donor = false;
        let mut copied = usize::from(self.merge_version(other, &mut keep));
        let mut version_3 = false;
        // The encoded text copied from the donor, and where it went.
        let mut text_from_donor: Vec<(IfdKind, Tag)> = Vec::new();
        // The donor's `UNICODE` text is UTF-8 or UTF-16 by its version.
        let donor_unicode = UnicodeForm::of_version(other.exif_version());
        for ifd in &other.ifds {
            let kind = ifd.kind;
            if !matches!(
                kind,
                IfdKind::Primary | IfdKind::Exif | IfdKind::Gps | IfdKind::Interop
            ) {
                continue;
            }
            for entry in &ifd.entries {
                // The version is the main image's, merged above.
                if entry.tag == Tag::EXIF_VERSION
                    || !(self.mergeable(kind, entry) && keep(kind, entry))
                {
                    continue;
                }
                // A fresh entry: the donor's offsets mean nothing here.
                let mut value = entry.value.clone();
                if let Value::Undefined(bytes) = &mut value
                    && let Some(layout) = entry.tag.info().and_then(crate::tag::TagInfo::layout)
                {
                    layout.reorder(bytes, other.byte_order, self.byte_order, donor_unicode);
                }
                let to = self.merge_target(kind, entry.tag);
                // Read after the conversion: the donor's UTF-16 text left in
                // a 3.0 model may have been rewritten as UTF-8.
                let v3 = value.needs_v3(entry.tag, donor_unicode);
                if self.merge_insert(to, Entry::new(entry.tag, value)) {
                    copied += 1;
                    version_3 |= v3;
                    if entry.tag.info().and_then(crate::tag::TagInfo::layout)
                        == Some(crate::tag::Layout::Text)
                    {
                        text_from_donor.push((to, entry.tag));
                    }
                    altitude_ref_from_donor |=
                        to == IfdKind::Gps && entry.tag == Tag::GPS_ALTITUDE_REF;
                    altitude_from_donor |= to == IfdKind::Gps && entry.tag == Tag::GPS_ALTITUDE;
                }
            }
        }
        // A copied altitude whose donor has no reference meant the donor's
        // default, 0: it is written out, so it is read below under the
        // donor's version rather than as the target's reference.
        if altitude_from_donor
            && !altitude_ref_from_donor
            && other.entry(Tag::GPS_ALTITUDE_REF).is_none()
        {
            let implicit = Entry::new(Tag::GPS_ALTITUDE_REF, Value::Byte(alloc::vec![0]));
            altitude_ref_from_donor = self.merge_insert(IfdKind::Gps, implicit);
        }
        // A 3.0 donor's reference of 0 or 1 means ellipsoidal height, which
        // only 3.0 can say: the result declares it, as for copied UTF-8.
        if altitude_ref_from_donor
            && is_v3(other.exif_version())
            && matches!(other.gps().altitude_ref(), Ok(0 | 1))
        {
            version_3 = true;
        }
        if version_3 {
            self.require_version_3();
        }
        let written_under = if altitude_ref_from_donor {
            other.exif_version()
        } else {
            before
        };
        if is_v3(self.exif_version()) && !is_v3(written_under) {
            self.remap_altitude_ref();
        }
        // Text written before 3.0, the target's or a copied one, becomes
        // UTF-8 in a 3.0 result. A copy replaced the target's duplicates.
        if is_v3(self.exif_version()) {
            let donor_legacy = !is_v3(other.exif_version());
            let target_legacy = !is_v3(before);
            self.transcode_legacy_text(|kind, tag, duplicate| {
                if !duplicate && text_from_donor.contains(&(kind, tag)) {
                    donor_legacy
                } else {
                    target_legacy
                }
            });
        }
        copied
    }

    /// Copies the donor's `ExifVersion` for [`merge`](Self::merge), if
    /// `keep` takes it and it is higher: the main image's of each
    /// ([`Exif::exif_version`]), so one misplaced in IFD0 beside the Exif
    /// IFD's does not count. It goes in as the spec writes it, UNDEFINED
    /// four digits, where the target declares its own. Returns whether it
    /// was copied.
    fn merge_version(
        &mut self,
        other: &Self,
        keep: &mut impl FnMut(IfdKind, &Entry) -> bool,
    ) -> bool {
        let Some((kind, entry)) = [IfdKind::Exif, IfdKind::Primary]
            .into_iter()
            .find_map(|kind| Some((kind, other.ifd(kind)?.entry(Tag::EXIF_VERSION)?)))
        else {
            return false;
        };
        let Some(theirs) = version_of(entry.value()) else {
            return false;
        };
        let Some(digits) = theirs.digits() else {
            return false;
        };
        if self.exif_version().is_some_and(|own| own >= theirs) || !keep(kind, entry) {
            return false;
        }
        let to = self.merge_target(kind, Tag::EXIF_VERSION);
        let copy = Entry::new(Tag::EXIF_VERSION, Value::Undefined(digits.to_vec()));
        self.merge_insert(to, copy)
    }

    /// Inserts a copy [`merge`](Self::merge) made into the IFD `to`, and
    /// removes the target's own value: its duplicates of the tag in `to`,
    /// and the tag in the other of IFD0 and the Exif IFD, which take the
    /// same tags, so lookups see the copy. Returns whether it was inserted.
    fn merge_insert(&mut self, to: IfdKind, copy: Entry) -> bool {
        let tag = copy.tag;
        let ifd = self.ifd_mut(to);
        if ifd.insert(copy).is_err() {
            return false;
        }
        ifd.duplicates.retain(|entry| entry.tag != tag);
        if PRIMARY_AND_EXIF.contains(&to) {
            for own in self
                .ifds
                .iter_mut()
                .filter(|own| own.kind != to && PRIMARY_AND_EXIF.contains(&own.kind))
            {
                own.remove(tag);
            }
        }
        true
    }

    /// Whether [`merge`](Self::merge) may copy `entry`, from the donor's IFD
    /// `kind`, into this model: never what belongs to the file holding the
    /// pixels. `ExifVersion` is decided apart, by
    /// [`merge_version`](Self::merge_version).
    fn mergeable(&self, kind: IfdKind, entry: &Entry) -> bool {
        use crate::tag::{Category, Role};

        match entry.tag.info() {
            Some(info) if info.role() != Role::Value => false,
            Some(info) => match info.category() {
                Category::Layout => false,
                // How to show the image is the target's, if it says,
                // in IFD0 or the Exif IFD (IFD1 is another image).
                Category::Image => PRIMARY_AND_EXIF
                    .iter()
                    .all(|&k| self.ifd(k).is_none_or(|own| own.entry(entry.tag).is_none())),
                _ => true,
            },
            None => kind != IfdKind::Primary,
        }
    }

    /// The IFD [`merge`](Self::merge) puts a copy of `tag`, from the donor's
    /// IFD `kind`, in. IFD0 and the Exif IFD take the same tags. A known tag
    /// goes where the target has it, preferring the IFD the spec places it
    /// in, and there if the target has it in neither: lookups see the copy,
    /// and `ExifVersion` stays where the version guard reads it.
    fn merge_target(&self, kind: IfdKind, tag: Tag) -> IfdKind {
        match tag.info() {
            Some(info)
                if PRIMARY_AND_EXIF.contains(&kind) && PRIMARY_AND_EXIF.contains(&info.ifd()) =>
            {
                let home = info.ifd();
                let away = if home == IfdKind::Primary {
                    IfdKind::Exif
                } else {
                    IfdKind::Primary
                };
                let holds = |k| self.ifd(k).is_some_and(|own| own.entry(tag).is_some());
                if !holds(home) && holds(away) {
                    away
                } else {
                    home
                }
            }
            _ => kind,
        }
    }

    /// The version the main image declares: the Exif IFD's `ExifVersion`,
    /// else IFD0's (not IFD1's, a SubIFD's or a later page's). `None` if
    /// neither has one, or it is not four ASCII digits.
    pub(crate) fn exif_version(&self) -> Option<Version> {
        let entry = [IfdKind::Exif, IfdKind::Primary]
            .into_iter()
            .find_map(|kind| self.ifd(kind)?.entry(Tag::EXIF_VERSION))?;
        version_of(entry.value())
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

impl Value {
    /// Whether the model has to declare `ExifVersion` 3.0 for this value
    /// of `tag`: UTF-8 text, encoded text with the `UNICODE` prefix whose
    /// text is UTF-8 (only from Exif 3.0, in a model whose `UNICODE` text
    /// is `unicode`), and tags introduced in 3.0 or later.
    fn needs_v3(&self, tag: Tag, unicode: UnicodeForm) -> bool {
        matches!(self, Self::Utf8(_))
            || (unicode == UnicodeForm::Utf8 && self.is_utf8_unicode_text(tag))
            || tag
                .info()
                .and_then(|info| info.since())
                .is_some_and(|since| since >= Version::new(3, 0))
    }
}

/// Builds models directly, for unit tests of the typed helpers.
#[cfg(test)]
pub(crate) mod tests_support {
    use super::Exif;
    use crate::ifd::{Entry, IfdKind};
    use crate::tag::Tag;
    use crate::value::Value;

    /// An [`Exif`] holding each value in the IFD the spec places its tag in.
    pub(crate) fn exif_with(values: &[(Tag, Value)]) -> Exif {
        let mut exif = Exif::new();
        for (tag, value) in values {
            let kind = tag.info().map_or(IfdKind::Primary, |i| i.ifd());
            let ifd = exif.ifd_mut(kind);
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
    use crate::tag::{Namespace, Tag, Version};
    use crate::value::{AltitudeDatum, Value};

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
        assert_eq!(exif.exif_version(), Some(Version::new(2, 30)));
        assert!(
            exif.ifd(IfdKind::Primary)
                .unwrap()
                .entry(Tag::EXIF_VERSION)
                .is_none()
        );

        // Misplaced in the donor, it lands in the target's Exif IFD.
        let mut exif = Exif::new();
        assert_eq!(exif.merge(&from(IfdKind::Primary, b"0232"), |_, _| true), 1);
        assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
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
        entry.at = Some(128..134);
        other.ifd_mut(IfdKind::Primary).insert(entry).unwrap();
        let mut exif = Exif::new();
        assert_eq!(exif.merge(&other, |_, _| true), 1);
        let copy = exif.entry(Tag::ARTIST).unwrap();
        assert_eq!((copy.source(), copy.at.clone()), (None, None));
    }

    #[test]
    fn a_misplaced_exif_version_does_not_count_for_writing() {
        // 3.0 declared in IFD0, where readers do not look for it.
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Primary)
            .insert(Entry::new(
                Tag::EXIF_VERSION,
                Value::Undefined(b"0300".to_vec()),
            ))
            .unwrap();
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        let declared = exif
            .ifd(IfdKind::Exif)
            .and_then(|ifd| ifd.entry(Tag::EXIF_VERSION))
            .map(Entry::value);
        assert_eq!(declared, Some(&Value::Undefined(b"0300".to_vec())));
    }

    #[test]
    fn merge_never_lowers_exif_version() {
        let version = |exif: &Exif| exif.exif_version();
        // The target has UTF-8 text, so it declares 3.0.
        let mut exif = Exif::new();
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(version(&exif), Some(Version::new(3, 0)));
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(Entry::new(
                Tag::EXIF_VERSION,
                Value::Undefined(b"0230".to_vec()),
            ))
            .unwrap();
        exif.merge(&other, |_, _| true);
        assert_eq!(version(&exif), Some(Version::new(3, 0)));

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
        assert_eq!(version(&exif), Some(Version::new(3, 0)));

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
        assert_eq!(version(&exif), Some(Version::new(3, 10)));
    }

    fn version(v: &[u8]) -> Entry {
        Entry::new(Tag::EXIF_VERSION, Value::Undefined(v.to_vec()))
    }

    /// The Exif IFD's declared `ExifVersion` value.
    fn declared(exif: &Exif) -> Option<&Value> {
        exif.ifd(IfdKind::Exif)?
            .entry(Tag::EXIF_VERSION)
            .map(Entry::value)
    }

    #[test]
    fn exif_version_is_the_main_images() {
        // Only IFD1 or a SubIFD declares one: the main image does not.
        for kind in [IfdKind::Thumbnail, IfdKind::SubIfd(0), IfdKind::Chain(2)] {
            let mut exif = Exif::new();
            exif.ifd_mut(kind).insert(version(b"0300")).unwrap();
            assert_eq!(exif.exif_version(), None, "{kind}");
        }
        // IFD0's counts without the Exif IFD's, and the Exif IFD's first.
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Primary)
            .insert(version(b"0300"))
            .unwrap();
        assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
        exif.ifd_mut(IfdKind::Exif)
            .insert(version(b"0232"))
            .unwrap();
        assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
    }

    #[test]
    fn a_copied_altitude_without_a_reference_keeps_its_datum() {
        let altitude = || {
            Entry::new(
                Tag::GPS_ALTITUDE,
                Value::Rational(alloc::vec![crate::value::Rational::new(100, 1)]),
            )
        };
        let altitude_ref = |r: u8| Entry::new(Tag::GPS_ALTITUDE_REF, Value::Byte(alloc::vec![r]));
        let datum = |exif: &Exif| exif.gps().altitude().unwrap().unwrap().datum;
        // A 2.32 donor's altitude, sea level by default, into a 3.0 target
        // whose own reference (below sea level) belonged to its own altitude.
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(version(b"0232"))
            .unwrap();
        other.ifd_mut(IfdKind::Gps).insert(altitude()).unwrap();
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Exif)
            .insert(version(b"0300"))
            .unwrap();
        exif.ifd_mut(IfdKind::Gps).insert(altitude()).unwrap();
        exif.ifd_mut(IfdKind::Gps).insert(altitude_ref(3)).unwrap();
        assert_eq!(datum(&other), AltitudeDatum::SeaLevel);
        exif.merge(&other, |_, _| true);
        assert_eq!(datum(&exif), AltitudeDatum::SeaLevel);
        assert_eq!(exif.gps().altitude().unwrap().unwrap().meters, 100.0);
        // A 3.0 donor's, ellipsoidal by default, stays ellipsoidal.
        other
            .ifd_mut(IfdKind::Exif)
            .insert(version(b"0300"))
            .unwrap();
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Exif)
            .insert(version(b"0300"))
            .unwrap();
        exif.ifd_mut(IfdKind::Gps).insert(altitude_ref(3)).unwrap();
        exif.merge(&other, |_, _| true);
        assert_eq!(datum(&exif), AltitudeDatum::Ellipsoid);
        assert_eq!(exif.gps().altitude().unwrap().unwrap().meters, 100.0);
    }

    #[test]
    fn a_copied_ellipsoidal_altitude_raises_the_version() {
        // A 3.0 donor's altitude without a reference is ellipsoidal; the
        // donor's version is not taken, so the altitude raises it.
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(version(b"0300"))
            .unwrap();
        other
            .ifd_mut(IfdKind::Gps)
            .insert(Entry::new(
                Tag::GPS_ALTITUDE,
                Value::Rational(vec![crate::value::Rational::new(100, 1)]),
            ))
            .unwrap();
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Exif)
            .insert(version(b"0232"))
            .unwrap();
        exif.merge(&other, |_, e| e.tag() != Tag::EXIF_VERSION);
        assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
        let altitude = exif.gps().altitude().unwrap().unwrap();
        assert_eq!(
            (altitude.meters, altitude.datum),
            (100.0, AltitudeDatum::Ellipsoid)
        );
    }

    #[test]
    fn a_replaced_tag_takes_its_duplicates_with_it() {
        let mut exif = with_altitude(b"0300", 1);
        exif.ifd_mut(IfdKind::Gps)
            .duplicates
            .push(Entry::new(Tag::GPS_ALTITUDE_REF, Value::Byte(vec![1])));
        exif.merge(&with_altitude(b"0232", 0), |_, _| true);
        let gps = exif.ifd(IfdKind::Gps).unwrap();
        assert!(gps.duplicates().is_empty(), "{:?}", gps.duplicates());
        assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![2])));
    }

    #[test]
    fn copied_unicode_text_follows_the_donors_version() {
        let with_comment = |v: &[u8], comment: &[u8]| {
            let mut exif = Exif::new();
            exif.ifd_mut(IfdKind::Exif).insert(version(v)).unwrap();
            exif.ifd_mut(IfdKind::Exif)
                .insert(Entry::new(
                    Tag::USER_COMMENT,
                    Value::Undefined(comment.to_vec()),
                ))
                .unwrap();
            exif
        };
        let not_version = |_: IfdKind, e: &Entry| e.tag() != Tag::EXIF_VERSION;
        // A 3.0 donor's UTF-8 "é" raises a 2.32 target.
        let mut exif = with_altitude(b"0232", 0);
        exif.merge(&with_comment(b"0300", b"UNICODE\0\xC3\xA9"), not_version);
        assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
        let comment = exif.user_comment().unwrap().unwrap();
        assert_eq!(comment.text().as_deref(), Some("é"));
        // A 2.32 donor's UTF-16 "中" (bytes that are also UTF-8 "-N")
        // does not.
        let mut exif = with_altitude(b"0232", 0);
        exif.merge(&with_comment(b"0232", b"UNICODE\0\x2D\x4E"), not_version);
        assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
        let comment = exif.user_comment().unwrap().unwrap();
        assert_eq!(comment.text().as_deref(), Some("中"));
    }

    /// A model declaring `v`, with `UserComment` `comment`, as UNDEFINED.
    fn with_comment(v: &[u8], comment: &[u8]) -> Exif {
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Exif).insert(version(v)).unwrap();
        exif.ifd_mut(IfdKind::Exif)
            .insert(Entry::new(
                Tag::USER_COMMENT,
                Value::Undefined(comment.to_vec()),
            ))
            .unwrap();
        exif
    }

    /// UTF-16 LE "中", whose bytes are also UTF-8 "-N", and it in UTF-8.
    const LEGACY_ZHONG: &[u8] = b"UNICODE\0\x2D\x4E";
    const UTF8_ZHONG: &[u8] = b"UNICODE\0\xE4\xB8\xAD";

    fn comment(exif: &Exif) -> (&Value, Option<String>) {
        (
            exif.entry(Tag::USER_COMMENT).unwrap().value(),
            exif.user_comment().unwrap().unwrap().text(),
        )
    }

    #[test]
    fn raising_the_version_across_3_0_makes_unicode_text_utf8() {
        let mut exif = with_comment(b"0232", LEGACY_ZHONG);
        exif.ifd_mut(IfdKind::Exif).duplicates.push(Entry::new(
            Tag::USER_COMMENT,
            Value::Undefined(b"UNICODE\0H\0i\0".to_vec()),
        ));
        exif.ifd_mut(IfdKind::Gps)
            .insert(Entry::new(
                Tag::GPS_AREA_INFORMATION,
                Value::Undefined(b"UNICODE\0\xFE\xFF\0O\0K".to_vec()),
            ))
            .unwrap();
        assert_eq!(comment(&exif).1.as_deref(), Some("中"));
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
        let utf8 = Value::Undefined(UTF8_ZHONG.to_vec());
        assert_eq!(comment(&exif), (&utf8, Some("中".into())));
        let duplicate = &exif.ifd(IfdKind::Exif).unwrap().duplicates()[0];
        assert_eq!(
            duplicate.value(),
            &Value::Undefined(b"ASCII\0\0\0Hi".to_vec())
        );
        assert_eq!(
            exif.entry(Tag::GPS_AREA_INFORMATION).unwrap().value(),
            &Value::Undefined(b"ASCII\0\0\0OK".to_vec())
        );
        // The value set is the caller's: bytes that are UTF-8 raise the
        // version and stay as they are.
        let mut exif = with_comment(b"0232", b"ASCII\0\0\0x");
        exif.set(Tag::USER_COMMENT, Value::Undefined(LEGACY_ZHONG.to_vec()))
            .unwrap();
        assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
        assert_eq!(
            exif.entry(Tag::USER_COMMENT).unwrap().value(),
            &Value::Undefined(LEGACY_ZHONG.to_vec())
        );
        // Text that does not decode whole stays.
        let mut cut = with_comment(b"0232", b"UNICODE\0H\0\0\0i\0");
        cut.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(
            cut.entry(Tag::USER_COMMENT).unwrap().value(),
            &Value::Undefined(b"UNICODE\0H\0\0\0i\0".to_vec())
        );
    }

    #[test]
    fn merge_makes_legacy_unicode_text_utf8_in_a_3_0_result() {
        let utf8 = Value::Undefined(UTF8_ZHONG.to_vec());
        let all = |_: IfdKind, _: &Entry| true;
        // The target's own, retained into a 3.0 result.
        let mut exif = with_comment(b"0232", LEGACY_ZHONG);
        let mut donor = Exif::new();
        donor.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        exif.merge(&donor, all);
        assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
        assert_eq!(comment(&exif), (&utf8, Some("中".into())));
        // A legacy donor's, copied into a 3.0 target.
        let mut exif = with_comment(b"0300", b"ASCII\0\0\0old");
        exif.merge(&with_comment(b"0232", LEGACY_ZHONG), all);
        assert_eq!(comment(&exif), (&utf8, Some("中".into())));
        // A 3.0 donor's UTF-8, into a 3.0 target, as it is: "-N".
        let mut exif = with_comment(b"0300", b"ASCII\0\0\0old");
        exif.merge(&with_comment(b"0310", LEGACY_ZHONG), all);
        assert_eq!(
            comment(&exif),
            (&Value::Undefined(LEGACY_ZHONG.to_vec()), Some("-N".into()))
        );
        // A 3.0 donor's UTF-8 over a legacy target's: the target's goes.
        let mut exif = with_comment(b"0232", LEGACY_ZHONG);
        exif.merge(&with_comment(b"0300", b"UNICODE\0-N"), all);
        assert_eq!(comment(&exif).1.as_deref(), Some("-N"));
    }

    #[test]
    fn setting_exif_version_across_3_0_migrates_the_model() {
        let utf8 = Value::Undefined(UTF8_ZHONG.to_vec());
        let mut exif = with_altitude(b"0232", 1);
        exif.ifd_mut(IfdKind::Exif)
            .insert(Entry::new(
                Tag::USER_COMMENT,
                Value::Undefined(LEGACY_ZHONG.to_vec()),
            ))
            .unwrap();
        exif.set(Tag::EXIF_VERSION, Value::Undefined(b"0300".to_vec()))
            .unwrap();
        assert_eq!(comment(&exif), (&utf8, Some("中".into())));
        assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![3])));
        // Within a form, nothing changes.
        for (from, to) in [(&b"0300"[..], &b"0310"[..]), (b"0220", b"0232")] {
            let mut exif = with_comment(from, LEGACY_ZHONG);
            exif.set(Tag::EXIF_VERSION, Value::Undefined(to.to_vec()))
                .unwrap();
            assert_eq!(comment(&exif).0, &Value::Undefined(LEGACY_ZHONG.to_vec()));
        }
    }

    #[test]
    fn byte_text_is_made_utf8_keeping_its_type() {
        // **quirk:** a `UserComment` stored as BYTE, which the getter reads.
        let mut exif = with_comment(b"0232", b"ASCII\0\0\0x");
        exif.ifd_mut(IfdKind::Exif)
            .insert(Entry::new(
                Tag::USER_COMMENT,
                Value::Byte(LEGACY_ZHONG.to_vec()),
            ))
            .unwrap();
        assert_eq!(comment(&exif).1.as_deref(), Some("中"));
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(
            comment(&exif),
            (&Value::Byte(UTF8_ZHONG.to_vec()), Some("中".into()))
        );
    }

    #[test]
    fn merge_makes_a_3_0_donors_utf16_text_utf8_across_byte_orders() {
        // U+C3A9 as UTF-16 LE, left in a 3.0 model: swapped, its bytes
        // would be UTF-8 "é".
        let donor = with_comment(b"0300", b"UNICODE\0\xA9\xC3");
        assert_eq!(comment(&donor).1.as_deref(), Some("\u{C3A9}"));
        let utf8 = Value::Undefined("UNICODE\0\u{C3A9}".as_bytes().to_vec());
        let all = |_: IfdKind, _: &Entry| true;
        let not_version = |_: IfdKind, e: &Entry| e.tag() != Tag::EXIF_VERSION;
        for (v, keep) in [
            (&b"0300"[..], &all as &dyn Fn(IfdKind, &Entry) -> bool),
            // A 2.32 target, the version not taken: the UTF-8 raises it.
            (b"0232", &not_version),
        ] {
            let mut exif = with_altitude(v, 2);
            exif.byte_order = crate::tiff::ByteOrder::BigEndian;
            exif.merge(&donor, keep);
            assert_eq!(exif.exif_version(), Some(Version::new(3, 0)), "{v:?}");
            assert_eq!(comment(&exif), (&utf8, Some("\u{C3A9}".into())), "{v:?}");
        }
    }

    #[test]
    fn merge_ignores_a_version_another_image_declares() {
        // The target's 3.0 is IFD1's: the donor's 2.32 is still higher than
        // the main image's none.
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Thumbnail)
            .insert(version(b"0300"))
            .unwrap();
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(version(b"0232"))
            .unwrap();
        assert_eq!(exif.merge(&other, |_, _| true), 1);
        assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
    }

    #[test]
    fn merge_writes_a_winning_version_as_undefined_digits() {
        for donor in [
            Value::Ascii(b"0310\0".to_vec()),
            Value::Byte(b"0310".to_vec()),
        ] {
            let mut other = Exif::new();
            other
                .ifd_mut(IfdKind::Exif)
                .insert(Entry::new(Tag::EXIF_VERSION, donor))
                .unwrap();
            let mut exif = Exif::new();
            assert_eq!(exif.merge(&other, |_, _| true), 1);
            assert_eq!(declared(&exif), Some(&Value::Undefined(b"0310".to_vec())));
        }
    }

    #[test]
    fn requiring_3_0_rewrites_a_nonconforming_declaration() {
        // ASCII 3.1 becomes UNDEFINED 3.1, not 3.0.
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Exif)
            .insert(Entry::new(
                Tag::EXIF_VERSION,
                Value::Ascii(b"0310\0".to_vec()),
            ))
            .unwrap();
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(declared(&exif), Some(&Value::Undefined(b"0310".to_vec())));

        // A conforming one stays.
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Exif)
            .insert(version(b"0310"))
            .unwrap();
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(declared(&exif), Some(&Value::Undefined(b"0310".to_vec())));
    }

    /// A model declaring `v`, with `GPSAltitudeRef` `reference` and an
    /// altitude of 10 m.
    fn with_altitude(v: &[u8], reference: u8) -> Exif {
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Exif).insert(version(v)).unwrap();
        let gps = exif.ifd_mut(IfdKind::Gps);
        gps.insert(Entry::new(
            Tag::GPS_ALTITUDE_REF,
            Value::Byte(vec![reference]),
        ))
        .unwrap();
        gps.insert(Entry::new(
            Tag::GPS_ALTITUDE,
            Value::Rational(vec![crate::value::Rational::new(10, 1)]),
        ))
        .unwrap();
        exif
    }

    fn altitude_ref(exif: &Exif) -> Option<&Value> {
        exif.entry(Tag::GPS_ALTITUDE_REF).map(Entry::value)
    }

    fn sea_level(exif: &Exif) -> (f64, AltitudeDatum) {
        let altitude = exif.gps().altitude().unwrap().unwrap();
        (altitude.meters, altitude.datum)
    }

    #[test]
    fn raising_the_version_across_3_0_remaps_the_altitude_ref() {
        let mut exif = with_altitude(b"0232", 1);
        assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
        assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![3])));
        assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));

        // **quirk:** an ASCII reference stays ASCII.
        let mut exif = with_altitude(b"0232", 0);
        exif.ifd_mut(IfdKind::Gps)
            .insert(Entry::new(Tag::GPS_ALTITUDE_REF, Value::ascii("1")))
            .unwrap();
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(altitude_ref(&exif), Some(&Value::ascii("3")));
        assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));

        // Already 3.0: 1 is below the ellipsoid, and stays.
        let mut exif = with_altitude(b"0300", 1);
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![1])));
    }

    #[test]
    fn merge_remaps_an_altitude_ref_written_before_3_0() {
        let title = || {
            let mut exif = Exif::new();
            exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
            exif
        };
        let all = |_: IfdKind, _: &Entry| true;

        // The target's legacy reference, raised by a donor at 3.0.
        let mut exif = with_altitude(b"0232", 0);
        exif.merge(&title(), all);
        assert_eq!(altitude_ref(&exif), Some(&Value::Byte(alloc::vec![2])));
        assert_eq!(sea_level(&exif), (10.0, AltitudeDatum::SeaLevel));

        // The donor's legacy reference, into a target at 3.0.
        let mut exif = title();
        exif.merge(&with_altitude(b"0232", 1), all);
        assert_eq!(exif.exif_version(), Some(Version::new(3, 0)));
        assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![3])));
        assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));

        // Both at 3.0: the donor's 1 means the ellipsoid already.
        let mut exif = with_altitude(b"0300", 0);
        exif.merge(&with_altitude(b"0310", 1), all);
        assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![1])));
        assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::Ellipsoid));

        // The target's own reference under 3.0 stays when the donor's is
        // not taken.
        let mut exif = with_altitude(b"0300", 1);
        exif.merge(&with_altitude(b"0232", 0), |_, e| {
            e.tag() != Tag::GPS_ALTITUDE_REF
        });
        assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![1])));
    }

    #[test]
    fn requiring_3_0_keeps_a_higher_version_ifd0_declares() {
        for misplaced in [
            Value::Ascii(b"0310\0".to_vec()),
            Value::Undefined(b"0310".to_vec()),
        ] {
            let mut exif = Exif::new();
            exif.ifd_mut(IfdKind::Primary)
                .insert(Entry::new(Tag::EXIF_VERSION, misplaced))
                .unwrap();
            exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
            assert_eq!(declared(&exif), Some(&Value::Undefined(b"0310".to_vec())));
            assert_eq!(exif.exif_version(), Some(Version::new(3, 10)));
        }
    }

    #[test]
    fn raising_the_version_across_3_0_keeps_an_altitude_without_a_reference_at_sea_level() {
        let mut exif = with_altitude(b"0232", 0);
        exif.ifd_mut(IfdKind::Gps).remove(Tag::GPS_ALTITUDE_REF);
        assert_eq!(sea_level(&exif), (10.0, AltitudeDatum::SeaLevel));
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(altitude_ref(&exif), Some(&Value::Byte(vec![2])));
        assert_eq!(sea_level(&exif), (10.0, AltitudeDatum::SeaLevel));

        // No altitude, no reference.
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Exif)
            .insert(version(b"0232"))
            .unwrap();
        exif.ifd_mut(IfdKind::Gps)
            .insert(Entry::new(Tag::GPS_LATITUDE_REF, Value::ascii("N")))
            .unwrap();
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(altitude_ref(&exif), None);
    }

    #[test]
    fn a_padded_ascii_altitude_ref_is_remapped() {
        let mut exif = with_altitude(b"0232", 0);
        exif.ifd_mut(IfdKind::Gps)
            .insert(Entry::new(
                Tag::GPS_ALTITUDE_REF,
                Value::Ascii(b"1\0\0".to_vec()),
            ))
            .unwrap();
        assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));
        exif.set(Tag::IMAGE_TITLE, "Café ☕").unwrap();
        assert_eq!(altitude_ref(&exif), Some(&Value::Ascii(b"3\0\0".to_vec())));
        assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));
    }

    #[test]
    fn merge_takes_the_donors_main_image_version() {
        // The donor's IFD0 misplaces 3.1, but its Exif IFD declares 2.32:
        // that is its version.
        let mut other = Exif::new();
        other
            .ifd_mut(IfdKind::Primary)
            .insert(Entry::new(
                Tag::EXIF_VERSION,
                Value::Ascii(b"0310\0".to_vec()),
            ))
            .unwrap();
        other
            .ifd_mut(IfdKind::Exif)
            .insert(version(b"0232"))
            .unwrap();
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Exif)
            .insert(version(b"0220"))
            .unwrap();
        assert_eq!(exif.merge(&other, |_, _| true), 1);
        assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));
        assert_eq!(declared(&exif), Some(&Value::Undefined(b"0232".to_vec())));
        assert!(
            exif.ifd(IfdKind::Primary)
                .is_none_or(|ifd| ifd.entry(Tag::EXIF_VERSION).is_none())
        );

        // A target declaring its version in IFD0 only gets it there.
        let mut exif = Exif::new();
        exif.ifd_mut(IfdKind::Primary)
            .insert(version(b"0220"))
            .unwrap();
        assert_eq!(exif.merge(&other, |_, _| true), 1);
        assert_eq!(declared(&exif), None);
        assert_eq!(exif.exif_version(), Some(Version::new(2, 32)));

        // `keep` is asked about it.
        let mut exif = Exif::new();
        assert_eq!(exif.merge(&other, |_, e| e.tag() != Tag::EXIF_VERSION), 0);
        assert_eq!(exif.exif_version(), None);
    }

    #[test]
    fn the_altitude_ref_follows_the_main_images_version() {
        // IFD1's 3.0 does not make the main image's reference modern.
        let mut exif = with_altitude(b"0232", 1);
        exif.ifd_mut(IfdKind::Exif).remove(Tag::EXIF_VERSION);
        exif.ifd_mut(IfdKind::Thumbnail)
            .insert(version(b"0300"))
            .unwrap();
        assert_eq!(sea_level(&exif), (-10.0, AltitudeDatum::SeaLevel));
    }
}

#[cfg(test)]
#[cfg(feature = "serde")]
mod serde_tests {
    use alloc::string::ToString;

    use super::Exif;
    use crate::ifd::IfdKind;
    use crate::tag::Tag;
    use crate::value::{DateTime, Offset, Rational, SubSec};

    fn photo() -> Exif {
        let mut exif = Exif::new();
        exif.set(Tag::MAKE, "Canon").unwrap();
        exif.set(Tag::X_RESOLUTION, Rational::new(300, 1)).unwrap();
        exif.set(Tag::GPS_LATITUDE_REF, "N").unwrap();
        exif.set_date_time_original(DateTime {
            year: 2024,
            month: 5,
            day: 1,
            hour: 12,
            minute: 30,
            second: 15,
            subsec: SubSec::parse("05").unwrap(),
            offset: Offset::parse("+09:00").unwrap(),
        })
        .unwrap();
        exif.set_thumbnail(Some(alloc::vec![0xFF, 0xD8, 0xFF, 0xD9]));
        exif
    }

    #[test]
    fn a_model_round_trips() {
        let exif = photo();
        let json = serde_json::to_string(&exif).unwrap();
        let back: Exif = serde_json::from_str(&json).unwrap();
        assert_eq!(back, exif);
    }

    #[test]
    fn layout_is_not_serialized() {
        let json = serde_json::to_value(photo()).unwrap();
        let keys: alloc::vec::Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(|k| k.as_str())
            .collect();
        assert_eq!(keys, ["byte_order", "ifds", "thumbnail"]);
        let entry = &json["ifds"][0]["entries"][0];
        assert_eq!(entry.as_object().unwrap().len(), 2, "{entry}");
    }

    #[test]
    fn ifds_and_entries_come_back_sorted() {
        let mut json = serde_json::to_value(photo()).unwrap();
        let ifds = json["ifds"].as_array_mut().unwrap();
        ifds.reverse();
        let primary = ifds
            .iter_mut()
            .find(|ifd| ifd["kind"] == "Primary")
            .unwrap();
        let entries = primary["entries"].as_array_mut().unwrap();
        assert!(entries.len() > 1);
        entries.reverse();
        assert!(entries[0]["tag"]["id"].as_u64() > entries[1]["tag"]["id"].as_u64());
        let back: Exif = serde_json::from_value(json).unwrap();
        assert_eq!(back, photo());
    }

    #[test]
    fn invalid_models_are_refused() {
        let json = serde_json::to_value(photo()).unwrap();

        let mut twice = json.clone();
        let first = twice["ifds"][0].clone();
        twice["ifds"].as_array_mut().unwrap().push(first);
        let err = serde_json::from_value::<Exif>(twice).unwrap_err();
        assert!(err.to_string().contains("same kind"), "{err}");

        // A GPS tag in IFD0.
        let mut misplaced = json;
        let gps = misplaced["ifds"]
            .as_array()
            .unwrap()
            .iter()
            .position(|ifd| ifd["kind"] == "Gps")
            .unwrap();
        let entry = misplaced["ifds"][gps]["entries"][0].clone();
        misplaced["ifds"][0]["entries"]
            .as_array_mut()
            .unwrap()
            .push(entry);
        let err = serde_json::from_value::<Exif>(misplaced).unwrap_err();
        assert!(err.to_string().contains("namespace"), "{err}");
    }

    #[test]
    fn offsets_and_subsec_are_text() {
        let dt = photo().date_time_original().unwrap().unwrap();
        let json = serde_json::to_value(dt).unwrap();
        assert_eq!(json["offset"], "+09:00");
        assert_eq!(json["subsec"], "05");
        assert!(serde_json::from_str::<Offset>("\"9:00\"").is_err());
        assert!(serde_json::from_str::<SubSec>("\"5x\"").is_err());
        assert_eq!(
            IfdKind::Primary,
            serde_json::from_str("\"Primary\"").unwrap()
        );
    }

    #[test]
    fn non_finite_floats_keep_their_bits() {
        use crate::ifd::Entry;
        use crate::tag::Namespace;
        use crate::value::Value;

        let payload = f64::from_bits(0x7ff8_0000_0000_0001);
        let mut exif = Exif::new();
        exif.insert(Entry::new(
            Tag::new(Namespace::Main, 0xC000),
            Value::Double(alloc::vec![1.5, payload, f64::NEG_INFINITY]),
        ))
        .unwrap();
        exif.insert(Entry::new(
            Tag::new(Namespace::Main, 0xC001),
            Value::Float(alloc::vec![f32::INFINITY, -0.0]),
        ))
        .unwrap();
        let json = serde_json::to_value(&exif).unwrap();
        let doubles = &json["ifds"][0]["entries"][0]["value"]["Double"];
        assert_eq!(doubles[0], 1.5);
        assert_eq!(doubles[1], "0x7ff8000000000001");
        assert_eq!(doubles[2], "0xfff0000000000000");
        let back: Exif = serde_json::from_value(json).unwrap();
        assert_eq!(back, exif);
        assert!(serde_json::from_str::<Exif>(
            r#"{"byte_order":"LittleEndian","ifds":[{"kind":"Primary","parent":null,"entries":[{"tag":{"ns":"Main","id":49152},"value":{"Double":["0x12"]}}],"duplicates":[]}],"thumbnail":null}"#
        )
        .is_err());
    }

    /// The model as JSON, with one IFD replaced by `ifd`.
    fn with_ifd(ifd: serde_json::Value) -> Result<Exif, serde_json::Error> {
        let mut json = serde_json::to_value(photo()).unwrap();
        json["ifds"].as_array_mut().unwrap().push(ifd);
        serde_json::from_value(json)
    }

    fn ifd(kind: serde_json::Value, parent: serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "kind": kind, "parent": parent, "entries": [], "duplicates": [] })
    }

    #[test]
    fn ifds_the_writer_cannot_place_are_refused() {
        use serde_json::json;

        let refused = |ifd, why: &str| {
            let err = with_ifd(ifd).unwrap_err().to_string();
            assert!(err.contains(why), "{err}");
        };
        refused(ifd(json!({ "Chain": 0 }), json!(null)), "numbered from 2");
        refused(ifd(json!({ "Chain": 1 }), json!(null)), "numbered from 2");
        refused(ifd(json!("Interop"), json!("Primary")), "parent");
        refused(ifd(json!({ "SubIfd": 0 }), json!("Gps")), "parent");
        refused(
            ifd(json!({ "SubIfd": 0 }), json!({ "SubIfd": 0 })),
            "parent",
        );
        refused(
            ifd(json!({ "SubIfd": 0 }), json!({ "Chain": 3 })),
            "not in the model",
        );

        // Two SubIFDs that hang off each other.
        let mut json = serde_json::to_value(photo()).unwrap();
        let ifds = json["ifds"].as_array_mut().unwrap();
        ifds.push(ifd(json!({ "SubIfd": 0 }), json!({ "SubIfd": 1 })));
        ifds.push(ifd(json!({ "SubIfd": 1 }), json!({ "SubIfd": 0 })));
        let err = serde_json::from_value::<Exif>(json)
            .unwrap_err()
            .to_string();
        assert!(err.contains("loop"), "{err}");

        // What a read gives is accepted: nested SubIFDs, and a later page.
        let mut json = serde_json::to_value(photo()).unwrap();
        let ifds = json["ifds"].as_array_mut().unwrap();
        ifds.push(ifd(json!({ "SubIfd": 0 }), json!("Primary")));
        ifds.push(ifd(json!({ "SubIfd": 1 }), json!({ "SubIfd": 0 })));
        ifds.push(ifd(json!({ "Chain": 2 }), json!(null)));
        serde_json::from_value::<Exif>(json).unwrap();

        // A page after a gap in the chain: the writer cannot link it.
        refused(ifd(json!({ "Chain": 3 }), json!(null)), "predecessor");
        let mut json = serde_json::to_value(Exif::new()).unwrap();
        json["ifds"]
            .as_array_mut()
            .unwrap()
            .push(ifd(json!({ "Chain": 2 }), json!(null)));
        let err = serde_json::from_value::<Exif>(json)
            .unwrap_err()
            .to_string();
        assert!(err.contains("predecessor"), "{err}");
    }

    #[test]
    fn entries_a_read_never_gives_are_refused() {
        use serde_json::json;

        let primary = |entry| {
            let mut json = serde_json::to_value(photo()).unwrap();
            json["ifds"][0]["entries"]
                .as_array_mut()
                .unwrap()
                .push(entry);
            serde_json::from_value::<Exif>(json).map_err(|e| e.to_string())
        };
        let unknown = |type_id: u16| {
            json!({
                "tag": { "ns": "Main", "id": 0xC123 },
                "value": { "Unknown": { "type_id": type_id, "count": 1, "field": [0, 0, 0, 0] } },
            })
        };
        let err = primary(json!({
            "tag": { "ns": "Main", "id": 0x8769 },
            "value": { "Long": [26] },
        }))
        .unwrap_err();
        assert!(err.contains("pointer"), "{err}");
        let err = primary(unknown(3)).unwrap_err();
        assert!(err.contains("type id"), "{err}");
        // A type id a read cannot decode is what `Unknown` is for.
        primary(unknown(99)).unwrap();
    }

    #[test]
    fn a_thumbnails_ifd1_can_be_a_subifd_parent() {
        let json = serde_json::json!({
            "byte_order": "LittleEndian",
            "ifds": [ifd(serde_json::json!({ "SubIfd": 0 }), serde_json::json!("Thumbnail"))],
            "thumbnail": [255, 216, 255, 217],
        });
        let exif: Exif = serde_json::from_value(json).unwrap();
        assert!(exif.ifd(IfdKind::Thumbnail).is_some());
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_long_subifd_chain_is_checked_quickly() {
        // Each SubIFD hangs off the one before: walking every path anew
        // would take millions of steps.
        let mut json = serde_json::to_value(Exif::new()).unwrap();
        let ifds = json["ifds"].as_array_mut().unwrap();
        ifds.push(ifd(
            serde_json::json!({ "SubIfd": 0 }),
            serde_json::json!("Primary"),
        ));
        for n in 1..3000u16 {
            ifds.push(ifd(
                serde_json::json!({ "SubIfd": n }),
                serde_json::json!({ "SubIfd": n - 1 }),
            ));
        }
        let started = std::time::Instant::now();
        serde_json::from_value::<Exif>(json).unwrap();
        assert!(started.elapsed() < core::time::Duration::from_secs(1));
    }

    #[test]
    fn a_thumbnail_gets_its_ifd1() {
        let json = serde_json::json!({
            "byte_order": "LittleEndian",
            "ifds": [],
            "thumbnail": [255, 216, 255, 217],
        });
        let exif: Exif = serde_json::from_value(json).unwrap();
        assert!(exif.ifd(IfdKind::Thumbnail).is_some());
        let mut built = Exif::new();
        built.set_thumbnail(Some(alloc::vec![255, 216, 255, 217]));
        assert_eq!(exif, built);
    }

    #[test]
    fn only_the_text_a_value_writes_is_read() {
        for text in ["\"5 \"", "\"5\\u0000\"", "\"\""] {
            assert!(serde_json::from_str::<SubSec>(text).is_err(), "{text}");
        }
        for text in ["\"+09:00 \"", "\"+09:00\\u0000\"", "\"\""] {
            assert!(serde_json::from_str::<Offset>(text).is_err(), "{text}");
        }
        assert_eq!(
            serde_json::from_str::<Offset>("\"-03:30\"").unwrap(),
            Offset::from_minutes(-210).unwrap()
        );
    }

    #[test]
    fn value_enums_are_the_numbers_tags_hold() {
        use crate::tag::Orientation;

        assert_eq!(serde_json::to_string(&Orientation::Rotate90).unwrap(), "6");
        assert_eq!(
            serde_json::from_str::<Orientation>("6").unwrap(),
            Orientation::Rotate90
        );
        assert_eq!(serde_json::to_string(&Orientation::Other(9)).unwrap(), "9");
        assert_eq!(
            serde_json::from_str::<Orientation>("9").unwrap(),
            Orientation::Other(9)
        );
    }

    #[test]
    fn a_binary_format_keeps_every_float() {
        use crate::ifd::Entry;
        use crate::tag::Namespace;
        use crate::value::Value;

        let mut exif = photo();
        exif.insert(Entry::new(
            Tag::new(Namespace::Main, 0xC000),
            Value::Double(alloc::vec![1.5, f64::from_bits(0x7ff8_0000_0000_0001)]),
        ))
        .unwrap();
        exif.insert(Entry::new(
            Tag::new(Namespace::Main, 0xC001),
            Value::Float(alloc::vec![f32::NAN, 0.1]),
        ))
        .unwrap();
        let bytes = postcard::to_allocvec(&exif).unwrap();
        let back: Exif = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back, exif);
        // The dates and offsets, as text, read back too.
        assert_eq!(back.date_time_original(), photo().date_time_original());
    }

    #[test]
    fn floats_read_back_only_as_written() {
        let value = |json: &str| serde_json::from_str::<crate::value::Value>(json);
        // Too large for a FLOAT, but fine for a DOUBLE.
        assert!(value(r#"{"Float":[1e300]}"#).is_err());
        assert!(value(r#"{"Double":[1e300]}"#).is_ok());
        // Hex only for NaN and infinity, and only in lowercase.
        assert!(value(r#"{"Double":["0x3ff0000000000000"]}"#).is_err());
        assert!(value(r#"{"Float":["0x7FC00000"]}"#).is_err());
        assert!(value(r#"{"Float":["0x7fc00000"]}"#).is_ok());
    }

    #[test]
    fn encoded_text_must_match_its_encoding() {
        use crate::value::EncodedText;

        let text = |json: &str| serde_json::from_str::<EncodedText>(json);
        let good = EncodedText::parse(
            b"ASCII\0\0\0hello",
            crate::tiff::ByteOrder::LittleEndian,
            crate::value::UnicodeForm::Utf8,
        )
        .unwrap();
        let json = serde_json::to_string(&good).unwrap();
        assert_eq!(text(&json).unwrap(), good);
        // Shorter than a prefix.
        assert!(
            text(
                r#"{"encoding":"Invalid","data":[104,105],"order":"LittleEndian","unicode":"Utf8"}"#
            )
            .is_err()
        );
        // Bytes that start with a valid prefix are not `Invalid`.
        assert!(
            text(
                r#"{"encoding":"Invalid","data":[65,83,67,73,73,0,0,0,104],"order":"LittleEndian","unicode":"Utf8"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn other_with_a_named_number_reads_back_named() {
        use crate::tag::Orientation;

        let json = serde_json::to_string(&Orientation::Other(6)).unwrap();
        assert_eq!(
            serde_json::from_str::<Orientation>(&json).unwrap(),
            Orientation::Rotate90
        );
    }
}
