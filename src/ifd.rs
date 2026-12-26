//! The IFDs of the Exif model, their entries, and which IFD is which.
//!
//! An [`Exif`] is a tree of [`Ifd`]s: IFD0 and IFD1 for the image and its
//! thumbnail, the Exif, GPS and Interoperability IFDs, further pages and
//! SubIFDs. [`IfdKind`] names each, and each holds [`Entry`]s sorted by tag id.
//!
//! [`Exif`]: crate::Exif

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::error::{Error, Result};
use crate::tag::{Namespace, Role, Tag};
use crate::value::{Flash, FromValue, RawCopyright, Strings, Value, write_text};

/// Which IFD in the Exif graph an entry lives in: IFD0, Exif, GPS and so on.
///
/// The Exif, GPS and Interoperability IFDs name the IFD whose set they
/// belong to: IFD0's are [`IfdKind::EXIF`], [`IfdKind::GPS`] and
/// [`IfdKind::INTEROP`], and a later page or a SubIFD can have its own, as
/// in a multi-page TIFF or a DNG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum IfdKind {
    /// IFD0: the primary image, first in the IFD0 chain.
    Primary,
    /// IFD1: the thumbnail, after IFD0 in the IFD0 chain.
    Thumbnail,
    /// IFD2 and later in the IFD0 chain (multi-page TIFF). Holds the chain index.
    Chain(u16),
    /// The Exif IFD of an `Owner`, pointed to by `ExifIFDPointer` (0x8769).
    Exif(Owner),
    /// The GPS IFD of an `Owner`, pointed to by `GPSInfoIFDPointer` (0x8825).
    Gps(Owner),
    /// The Interoperability IFD of an `Owner`, pointed to by tag 0xA005.
    ///
    /// The tag is `InteroperabilityIFDPointer`, in the `Owner`'s Exif IFD.
    Interop(Owner),
    /// A SubIFD, pointed to by `SubIFDs` (0x014A). Holds its index.
    SubIfd(u16),
}

/// The image whose metadata an Exif, GPS or Interoperability IFD holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Owner {
    /// IFD0, the main image.
    Primary,
    /// IFD1.
    Thumbnail,
    /// IFD2 and later in the IFD0 chain.
    Chain(u16),
    /// A SubIFD.
    SubIfd(u16),
}

impl Owner {
    /// The kind of the owning IFD.
    #[must_use]
    pub const fn kind(self) -> IfdKind {
        match self {
            Self::Primary => IfdKind::Primary,
            Self::Thumbnail => IfdKind::Thumbnail,
            Self::Chain(n) => IfdKind::Chain(n),
            Self::SubIfd(n) => IfdKind::SubIfd(n),
        }
    }
}

/// The IFD's name: `IFD0`, `IFD1`, `IFD2` and on for the chain, `Exif IFD`,
/// `GPS IFD`, `Interoperability IFD`, and `SubIFD 0` and on. The Exif, GPS
/// and Interoperability IFDs of another image than IFD0's name it:
/// `Exif IFD of IFD2`.
impl fmt::Display for IfdKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, owner) = match *self {
            Self::Primary => return f.write_str("IFD0"),
            Self::Thumbnail => return f.write_str("IFD1"),
            Self::Chain(n) => return write!(f, "IFD{n}"),
            Self::SubIfd(n) => return write!(f, "SubIFD {n}"),
            Self::Exif(owner) => ("Exif IFD", owner),
            Self::Gps(owner) => ("GPS IFD", owner),
            Self::Interop(owner) => ("Interoperability IFD", owner),
        };
        f.write_str(name)?;
        match owner {
            Owner::Primary => Ok(()),
            owner => write!(f, " of {}", owner.kind()),
        }
    }
}

/// One entry of an IFD: a tag and its value, exactly as stored.
///
/// Equality compares the tag and value, not where the value sat in the
/// source.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Entry {
    pub(crate) tag: Tag,
    pub(crate) value: Value,
    /// Where the value sat in the source block: its data's range, inside
    /// the entry itself for an inline value. What identifies the entry to a
    /// strip, which removes it by the block it listed.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) at: Option<core::ops::Range<u64>>,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.tag == other.tag && self.value == other.value
    }
}

impl Eq for Entry {}

impl Entry {
    /// Creates an entry for `tag` holding `value`, without validating it.
    #[must_use]
    pub const fn new(tag: Tag, value: Value) -> Self {
        Self {
            tag,
            value,
            at: None,
        }
    }

    /// Offset of the value's data in the source block, if it was out of
    /// line: longer than the 4 bytes the entry itself holds.
    pub(crate) fn source(&self) -> Option<u32> {
        let at = self.at.as_ref()?;
        if at.end.saturating_sub(at.start) <= 4 {
            return None;
        }
        u32::try_from(at.start).ok()
    }

    /// Returns the tag that identifies this entry within its IFD.
    #[must_use]
    pub const fn tag(&self) -> Tag {
        self.tag
    }

    /// Returns the value as stored, with its type and count; not decoded.
    #[must_use]
    pub const fn value(&self) -> &Value {
        &self.value
    }

    /// The value for people to read: described, decoded or with its unit.
    ///
    /// An enumerated value is described (`Rotate 90 CW`), a `Flash` value
    /// decoded ([`Flash`]'s `Display`), a number shown in its [`Unit`] (`1/250
    /// s`, `f/7.1`, APEX values converted), anything else as [`Value`] shows
    /// it. Text shows every string the value holds, separated by `, ` (see
    /// [`Value::strings`]), with control characters escaped. `Copyright` shows
    /// its parts: `Jane Roe; editor: Ann Lee`.
    ///
    /// ```
    /// use exifkit::ifd::Entry;
    /// use exifkit::tag::Tag;
    /// use exifkit::value::{Rational, Value};
    ///
    /// let entry = Entry::new(Tag::F_NUMBER, Value::Rational([Rational::new(71, 10)].into()));
    /// assert_eq!(entry.display_value().to_string(), "f/7.1");
    /// assert_eq!(entry.to_string(), "FNumber: f/7.1");
    /// ```
    ///
    /// [`Unit`]: crate::tag::Unit
    #[must_use]
    pub const fn display_value(&self) -> DisplayValue<'_> {
        DisplayValue(self)
    }

    /// Consumes the entry, returning its value.
    #[must_use]
    pub fn into_value(self) -> Value {
        self.value
    }
}

impl fmt::Display for Entry {
    /// Formats as `Name: value`, using [`Entry::display_value`].
    ///
    /// For example `Orientation: Rotate 90 CW` or `ExposureTime: 1/250 s`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.tag, self.display_value())
    }
}

/// An entry's value for people to read; see [`Entry::display_value`].
#[derive(Debug, Clone, Copy)]
pub struct DisplayValue<'a>(&'a Entry);

impl fmt::Display for DisplayValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Entry { tag, value, .. } = self.0;
        // `Flash` packs several fields into its bits, which no single
        // description covers.
        if *tag == Tag::FLASH
            && let Ok(flash) = Flash::from_value(value)
        {
            return write!(f, "{flash}");
        }
        if *tag == Tag::COPYRIGHT
            && let Value::Ascii(bytes) | Value::Utf8(bytes) = value
        {
            return write_copyright(f, bytes);
        }
        let info = tag.info();
        if let Some(info) = info
            && let Ok(raw) = u16::from_value(value)
            && let Some(desc) = info.describe(raw)
        {
            return f.write_str(desc);
        }
        if let Some(unit) = info.and_then(|info| info.unit())
            && let Some(result) = unit.write(*tag, value, f)
        {
            return result;
        }
        write!(f, "{value}")
    }
}

/// Writes a `Copyright` value as its photographer and editor parts:
/// `Jane Roe`, `editor: Ann Lee`, or `Jane Roe; editor: Ann Lee`. An empty
/// part is not shown, nor a photographer that is the single space the spec
/// writes for an absent one. The parts are shown as stored, not trimmed,
/// and any strings after the editor's follow, separated by `, `, so nothing
/// is hidden.
fn write_copyright(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    let RawCopyright {
        photographer,
        editor,
        rest,
    } = RawCopyright::split(bytes);
    let mut first = true;
    if let Some(photographer) = photographer {
        write_text(f, &String::from_utf8_lossy(photographer))?;
        first = false;
    }
    if let Some(editor) = editor {
        f.write_str(if first { "editor: " } else { "; editor: " })?;
        write_text(f, &String::from_utf8_lossy(editor))?;
        first = false;
    }
    for string in Strings::new(rest) {
        if !first {
            f.write_str(", ")?;
        }
        write_text(f, &string)?;
        first = false;
    }
    Ok(())
}

/// One IFD of the model: its entries, sorted by tag id, and its duplicates.
///
/// Pointer tags (`ExifIFDPointer`, `SubIFDs`, …) are not entries: the model
/// holds the IFDs they point to, and the writer recomputes them.
///
/// Equality compares content (kind, parent, entries, duplicates), not the
/// offset the IFD was read from.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "IfdRepr"))]
pub struct Ifd {
    pub(crate) kind: IfdKind,
    pub(crate) parent: Option<IfdKind>,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) offset: Option<u32>,
    pub(crate) entries: Vec<Entry>,
    pub(crate) duplicates: Vec<Entry>,
}

/// An [`Ifd`] as serialized, checked before it becomes one.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct IfdRepr {
    kind: IfdKind,
    parent: Option<IfdKind>,
    entries: Vec<Entry>,
    duplicates: Vec<Entry>,
}

#[cfg(feature = "serde")]
impl TryFrom<IfdRepr> for Ifd {
    type Error = &'static str;

    /// Refuses what a read never gives and the writer cannot place: an
    /// entry of another namespace (a GPS tag in IFD0, say), an IFD pointer,
    /// an unknown value of a type a read decodes, a chain IFD (or the
    /// owner of an Exif, GPS or Interoperability IFD) numbered below 2
    /// (IFD0 and IFD1 have kinds of their own), a parent other than the
    /// kind's own, or a SubIFD hanging off itself or an IFD
    /// outside the main namespace. Sorts the entries, moving repeated tags
    /// to the duplicates, as a read leaves them. Whether a SubIFD's parent
    /// exists is checked with the whole model.
    fn try_from(repr: IfdRepr) -> core::result::Result<Self, Self::Error> {
        if matches!(repr.kind.owner(), Owner::Chain(n) if n < 2) {
            return Err("a chain IFD is numbered from 2");
        }
        let parent_ok = match repr.kind {
            IfdKind::SubIfd(n) => repr
                .parent
                .is_some_and(|parent| Ifd::sub_ifd(n, parent).is_some()),
            kind => repr.parent == kind.default_parent(),
        };
        if !parent_ok {
            return Err("an IFD's parent is not one it can hang off");
        }
        let namespace = repr.kind.namespace();
        for entry in repr.entries.iter().chain(&repr.duplicates) {
            if entry.tag.namespace() != namespace {
                return Err("an entry's tag belongs to another IFD's namespace");
            }
            // A read follows a pointer instead of keeping it; the writer
            // writes its own.
            if entry.tag.pointer_target().is_some() {
                return Err("an entry is an IFD pointer, which the writer computes");
            }
            // A read gives an unknown value only for a type it cannot decode.
            if let Value::Unknown { type_id, .. } = entry.value
                && crate::tiff::Type::from_u16(type_id).is_some()
            {
                return Err("an unknown value has a type id a read decodes");
            }
        }
        let mut ifd = Self {
            kind: repr.kind,
            parent: repr.parent,
            offset: None,
            entries: repr.entries,
            duplicates: repr.duplicates,
        };
        ifd.normalize();
        Ok(ifd)
    }
}

impl PartialEq for Ifd {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.parent == other.parent
            && self.entries == other.entries
            && self.duplicates == other.duplicates
    }
}

impl Eq for Ifd {}

impl Ifd {
    /// Creates an empty IFD of `kind`, under the parent that kind usually has.
    ///
    /// A SubIFD made so hangs off IFD0; [`Ifd::sub_ifd`] hangs one elsewhere.
    #[must_use]
    pub const fn new(kind: IfdKind) -> Self {
        Self {
            kind,
            parent: kind.default_parent(),
            offset: None,
            entries: Vec::new(),
            duplicates: Vec::new(),
        }
    }

    /// Creates an empty SubIFD `number` under `parent`.
    ///
    /// The parent lists it in its `SubIFDs` tag. It can be IFD0, IFD1, a page,
    /// another SubIFD or an Exif IFD, as a DNG nests them.
    ///
    /// `None` for a parent that cannot hold SubIFDs (a GPS or
    /// Interoperability IFD), or the SubIFD itself.
    ///
    /// ```
    /// use exifkit::Exif;
    /// use exifkit::ifd::{Ifd, IfdKind};
    ///
    /// let mut exif = Exif::new();
    /// exif.ifd_mut(IfdKind::SubIfd(0));
    /// let nested = Ifd::sub_ifd(1, IfdKind::SubIfd(0)).expect("a SubIFD can hold one");
    /// exif.insert_ifd(nested);
    /// let parent = exif.ifd(IfdKind::SubIfd(1)).and_then(Ifd::parent);
    /// assert_eq!(parent, Some(IfdKind::SubIfd(0)));
    /// ```
    #[must_use]
    pub fn sub_ifd(number: u16, parent: IfdKind) -> Option<Self> {
        let kind = IfdKind::SubIfd(number);
        (parent != kind && parent.namespace() == Namespace::Main).then(|| Self {
            parent: Some(parent),
            ..Self::new(kind)
        })
    }

    /// Returns which IFD this is: IFD0, the Exif IFD, a SubIFD and so on.
    #[must_use]
    pub const fn kind(&self) -> IfdKind {
        self.kind
    }

    /// Returns the tag namespace of this IFD.
    #[must_use]
    pub const fn namespace(&self) -> Namespace {
        self.kind.namespace()
    }

    /// Returns the IFD whose pointer tag leads here, if any.
    ///
    /// The pointer tag is `ExifIFDPointer`, `SubIFDs` and so on; IFDs in the
    /// IFD0 chain have none, and give `None`.
    #[must_use]
    pub const fn parent(&self) -> Option<IfdKind> {
        self.parent
    }

    /// Returns the TIFF-relative offset this IFD was read from, if any.
    #[must_use]
    pub const fn offset(&self) -> Option<u32> {
        self.offset
    }

    /// Returns the entries, sorted by tag id.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Returns the entries whose tag already appeared in the source IFD.
    ///
    /// That is every occurrence of a tag after the first. The model keeps them
    /// as the file holds them; the writer leaves them out, since a TIFF IFD
    /// holds each tag once. [`Exif::remove_unwritable`] removes them.
    ///
    /// [`Exif::remove_unwritable`]: crate::Exif::remove_unwritable
    #[must_use]
    pub fn duplicates(&self) -> &[Entry] {
        &self.duplicates
    }

    /// Returns this IFD's entry for `tag`, a `Tag` or a typed key, if present.
    #[must_use]
    pub fn entry(&self, tag: impl Into<Tag>) -> Option<&Entry> {
        let tag = tag.into();
        self.entries
            .binary_search_by_key(&tag, |e| e.tag)
            .ok()
            .and_then(|i| self.entries.get(i))
    }

    /// Every entry, the kept ones and then the duplicates.
    pub(crate) fn all_entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().chain(&self.duplicates)
    }

    /// Every entry, mutably, the kept ones and then the duplicates.
    pub(crate) fn all_entries_mut(&mut self) -> impl Iterator<Item = &mut Entry> {
        self.entries.iter_mut().chain(&mut self.duplicates)
    }

    /// How many entries there are, duplicates included.
    pub(crate) fn len_with_duplicates(&self) -> usize {
        self.entries.len() + self.duplicates.len()
    }

    /// Every copy of `tag`: the kept entry, then its duplicates in file
    /// order.
    pub(crate) fn copies(&self, tag: Tag) -> impl Iterator<Item = &Entry> {
        self.entry(tag)
            .into_iter()
            .chain(self.duplicates.iter().filter(move |e| e.tag == tag))
    }

    /// Returns the number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns whether the IFD has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Inserts an entry, replacing and returning any entry with the same tag.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidEntry`] if the tag belongs to another namespace (for
    /// example a GPS tag in IFD0), or is one the writer computes itself:
    /// IFD pointers, image-data offsets and lengths, and `OffsetSchema`.
    pub fn insert(&mut self, entry: Entry) -> Result<Option<Entry>> {
        let tag = entry.tag;
        if tag.namespace() != self.namespace() {
            return Err(Error::InvalidEntry {
                tag,
                reason: "tag belongs to another IFD's namespace",
            });
        }
        if tag
            .info()
            .is_some_and(|info| info.role() != Role::Value && info.role() != Role::MakerNote)
        {
            return Err(Error::InvalidEntry {
                tag,
                reason: "tag is computed by the writer",
            });
        }
        Ok(match self.entries.binary_search_by_key(&tag, |e| e.tag) {
            Ok(i) => self
                .entries
                .get_mut(i)
                .map(|slot| core::mem::replace(slot, entry)),
            Err(i) => {
                self.entries.insert(i, entry);
                None
            }
        })
    }

    /// Removes and returns the entry for `tag`; its duplicates go too.
    pub fn remove(&mut self, tag: impl Into<Tag>) -> Option<Entry> {
        let tag = tag.into();
        self.duplicates.retain(|e| e.tag != tag);
        let index = self.entries.binary_search_by_key(&tag, |e| e.tag).ok()?;
        Some(self.entries.remove(index))
    }

    /// Keeps only the entries for which `keep` returns `true`, duplicates
    /// included.
    ///
    /// Returns how many were removed. Every entry is offered, the offsets and
    /// lengths of image data included; unlike [`Exif::retain`], which keeps
    /// those.
    ///
    /// [`Exif::retain`]: crate::Exif::retain
    pub fn retain(&mut self, mut keep: impl FnMut(&Entry) -> bool) -> usize {
        let before = self.len_with_duplicates();
        self.entries.retain(&mut keep);
        self.duplicates.retain(keep);
        before - self.len_with_duplicates()
    }

    /// Sorts entries by tag id and moves repeated tags to `duplicates`,
    /// keeping the first occurrence. Returns the duplicated tags.
    pub(crate) fn normalize(&mut self) -> Vec<Tag> {
        self.entries.sort_by_key(|e| e.tag);
        let mut kept: Vec<Entry> = Vec::with_capacity(self.entries.len());
        let mut repeated = Vec::new();
        for entry in self.entries.drain(..) {
            if kept.last().is_some_and(|last| last.tag == entry.tag) {
                repeated.push(entry.tag);
                self.duplicates.push(entry);
            } else {
                kept.push(entry);
            }
        }
        self.entries = kept;
        repeated
    }
}

/// What [`Exif::remove_image`] or [`Exif::remove_previews`] took out.
///
/// Enough to report what went, or to put it back with
/// [`Exif::insert_ifd`] and [`Exif::set_thumbnail`].
///
/// [`Exif::remove_image`]: crate::Exif::remove_image
/// [`Exif::remove_previews`]: crate::Exif::remove_previews
/// [`Exif::insert_ifd`]: crate::Exif::insert_ifd
/// [`Exif::set_thumbnail`]: crate::Exif::set_thumbnail
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RemovedImages {
    /// The IFDs removed, sorted by kind.
    ///
    /// Each image's own IFD goes with its Exif, GPS and Interoperability IFDs,
    /// and its SubIFDs.
    pub ifds: Vec<Ifd>,
    /// The IFD1 thumbnail the model held, if it went.
    ///
    /// One the reader did not extract is referenced from IFD1 instead, by
    /// entries in [`RemovedImages::ifds`].
    pub thumbnail: Option<Vec<u8>>,
    /// The image-data references removed from an IFD that stayed.
    ///
    /// [`Exif::remove_previews`] removes IFD0's set's (strips, tiles, a JPEG)
    /// where the pixels are outside the block, or a TIFF's IFD1 JPEG
    /// thumbnail's.
    ///
    /// [`Exif::remove_previews`]: crate::Exif::remove_previews
    pub data_references: Vec<Entry>,
    /// Whether [`RemovedImages::data_references`] are IFD0's set's image
    /// data, not IFD1's JPEG thumbnail: the entries do not say which.
    pub(crate) ifd0_data: bool,
}

impl RemovedImages {
    /// Adds the IFDs and thumbnail `images` hold, from another removal, to
    /// these: the thumbnail held first stays.
    pub(crate) fn absorb_images(&mut self, images: Self) {
        self.ifds.extend(images.ifds);
        self.thumbnail = self.thumbnail.take().or(images.thumbnail);
    }

    /// Whether nothing was removed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ifds.is_empty() && self.thumbnail.is_none() && self.data_references.is_empty()
    }

    /// How many entries went: the removed IFDs' and the data references.
    ///
    /// The removed IFDs' duplicates count; the thumbnail is not an entry.
    #[must_use]
    pub fn entry_count(&self) -> usize {
        self.ifds
            .iter()
            .map(Ifd::len_with_duplicates)
            .sum::<usize>()
            + self.data_references.len()
    }

    /// How many images went, each counted once.
    ///
    /// That is every page and SubIFD whose own IFD was removed, the thumbnail
    /// however the model held it (extracted, in a removed IFD1, or as IFD1's
    /// JPEG references), and IFD0's image data while its references are in
    /// [`RemovedImages::data_references`].
    ///
    /// An image is its own IFD, as TIFF has it, whether or not that IFD
    /// points at pixel data: an IFD1 with only metadata tags counts. An
    /// Exif, GPS or Interoperability IFD removed without its image's own IFD
    /// does not.
    ///
    /// ```
    /// use exifkit::Exif;
    /// use exifkit::ifd::IfdKind;
    ///
    /// let mut exif = Exif::new();
    /// exif.ifd_mut(IfdKind::Primary);
    /// exif.set_thumbnail(Some(b"\xFF\xD8\xFF\xD9".to_vec()));
    /// exif.ifd_mut(IfdKind::SubIfd(0));
    ///
    /// // IFD1 and the thumbnail it holds are one image, SubIFD 0 another.
    /// assert_eq!(exif.remove_previews().image_count(), 2);
    /// ```
    #[must_use]
    pub fn image_count(&self) -> usize {
        // An image's own IFD, not an Exif, GPS or Interoperability IFD,
        // which can go without it.
        let images = self
            .ifds
            .iter()
            .filter(|ifd| ifd.kind == ifd.kind.owner().kind());
        let ifd1 = images.clone().any(|ifd| ifd.kind == IfdKind::Thumbnail);
        let references = !self.data_references.is_empty();
        let thumbnail_elsewhere = self.thumbnail.is_some() || (!self.ifd0_data && references);
        images.count()
            + usize::from(thumbnail_elsewhere && !ifd1)
            + usize::from(self.ifd0_data && references)
    }
}

/// Where an IFD sorts, compared field by field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rank {
    /// Its owner's place among the kinds of owner (IFD0, IFD1, the chain,
    /// SubIFDs), as the order ranks them.
    pub(crate) owner: u8,
    /// The owner's number: a page's or a SubIFD's, else 0.
    pub(crate) index: u16,
    /// Its place in the owner's set: the owner itself (0), then its Exif
    /// (1), Interoperability (2) and GPS (3) IFDs.
    pub(crate) member: u8,
}

impl IfdKind {
    /// IFD0's Exif IFD, the main image's.
    pub const EXIF: Self = Self::Exif(Owner::Primary);
    /// IFD0's GPS IFD, the main image's.
    pub const GPS: Self = Self::Gps(Owner::Primary);
    /// IFD0's Interoperability IFD, the main image's.
    pub const INTEROP: Self = Self::Interop(Owner::Primary);

    /// The image whose set this IFD is in: the owner of an Exif, GPS or
    /// Interoperability IFD, else the IFD itself.
    pub(crate) const fn owner(self) -> Owner {
        match self {
            Self::Primary => Owner::Primary,
            Self::Thumbnail => Owner::Thumbnail,
            Self::Chain(n) => Owner::Chain(n),
            Self::SubIfd(n) => Owner::SubIfd(n),
            Self::Exif(owner) | Self::Gps(owner) | Self::Interop(owner) => owner,
        }
    }

    /// The tag a parent points to an IFD of this kind with: the Exif, GPS
    /// or Interoperability IFD pointer, or SubIFDs. `None` for an IFD of
    /// the IFD0 chain, which the one before it links to.
    pub(crate) const fn pointer_tag(self) -> Option<Tag> {
        match self {
            Self::Exif(_) => Some(Tag::EXIF_IFD_POINTER),
            Self::Gps(_) => Some(Tag::GPS_INFO_IFD_POINTER),
            Self::Interop(_) => Some(Tag::INTEROPERABILITY_IFD_POINTER),
            Self::SubIfd(_) => Some(Tag::SUB_IFDS),
            Self::Primary | Self::Thumbnail | Self::Chain(_) => None,
        }
    }

    /// The same kind in `owner`'s set: an Exif, GPS or Interoperability IFD
    /// moved to that set; any other kind unchanged.
    pub(crate) const fn in_set_of(self, owner: Owner) -> Self {
        match self {
            Self::Exif(_) => Self::Exif(owner),
            Self::Gps(_) => Self::Gps(owner),
            Self::Interop(_) => Self::Interop(owner),
            other => other,
        }
    }

    /// This kind with its SubIFD number mapped by `f`: a SubIFD's own, or
    /// that of the SubIFD whose set an Exif, GPS or Interoperability IFD is
    /// in. Any other kind is unchanged.
    pub(crate) fn map_sub_ifd(self, f: impl Fn(u16) -> u16) -> Self {
        match self {
            Self::SubIfd(n) => Self::SubIfd(f(n)),
            other => match other.owner() {
                Owner::SubIfd(n) => other.in_set_of(Owner::SubIfd(f(n))),
                _ => other,
            },
        }
    }

    /// This kind with its place in the IFD0 chain mapped by `f`: a page's
    /// own (IFD1 is place 1, `Chain(n)` place `n`), or that of the page
    /// whose set an Exif, GPS or Interoperability IFD is in. IFD0 and
    /// SubIFDs, and their sets, are unchanged, as is a page `f` maps to 0.
    pub(crate) fn map_chain(self, f: impl Fn(u16) -> u16) -> Self {
        let page = |owner: Owner| {
            let place = match owner {
                Owner::Thumbnail => 1,
                Owner::Chain(n) => n,
                other => return other,
            };
            match f(place) {
                0 => owner,
                1 => Owner::Thumbnail,
                n => Owner::Chain(n),
            }
        };
        match self {
            Self::Thumbnail | Self::Chain(_) => page(self.owner()).kind(),
            other => other.in_set_of(page(other.owner())),
        }
    }

    /// Where an IFD of this kind sorts: by its owner, placed as `owner`
    /// ranks the four kinds of owner (IFD0, IFD1, the chain, SubIFDs), then
    /// the owner itself before its Exif, Interoperability and GPS IFDs.
    fn rank(self, owner: fn(Owner) -> u8) -> Rank {
        let set = self.owner();
        let index = match set {
            Owner::Chain(n) | Owner::SubIfd(n) => n,
            Owner::Primary | Owner::Thumbnail => 0,
        };
        let member = match self {
            Self::Exif(_) => 1,
            Self::Interop(_) => 2,
            Self::Gps(_) => 3,
            _ => 0,
        };
        Rank {
            owner: owner(set),
            index,
            member,
        }
    }

    /// A stable order: IFD0's set, IFD1's, the chain's, then SubIFDs'.
    pub(crate) fn read_order(self) -> Rank {
        self.rank(|owner| match owner {
            Owner::Primary => 0,
            Owner::Thumbnail => 1,
            Owner::Chain(_) => 2,
            Owner::SubIfd(_) => 3,
        })
    }

    /// Where the writer puts this IFD: IFD0's set and SubIFDs' first, the
    /// thumbnail's and the chain's last, so the thumbnail blob (written
    /// after all tables) sits at the end.
    pub(crate) fn write_rank(self) -> Rank {
        self.rank(|owner| match owner {
            Owner::Primary => 0,
            Owner::SubIfd(_) => 1,
            Owner::Thumbnail => 2,
            Owner::Chain(_) => 3,
        })
    }

    /// The parent an IFD of this kind normally has: its owner for an Exif
    /// or GPS IFD, the owner's Exif IFD for an Interoperability IFD.
    pub(crate) const fn default_parent(self) -> Option<Self> {
        match self {
            Self::Primary | Self::Thumbnail | Self::Chain(_) => None,
            Self::SubIfd(_) => Some(Self::Primary),
            Self::Exif(owner) | Self::Gps(owner) => Some(owner.kind()),
            Self::Interop(owner) => Some(Self::Exif(owner)),
        }
    }

    /// The tag namespace of an IFD of this kind.
    pub(crate) const fn namespace(self) -> Namespace {
        match self {
            Self::Gps(_) => Namespace::Gps,
            Self::Interop(_) => Namespace::Interop,
            _ => Namespace::Main,
        }
    }

    /// The kind of the IFD before this one in the IFD0 chain (IFD0, IFD1,
    /// IFD2 and on), whose next-IFD offset leads here; `None` for IFD0 and
    /// IFDs outside the chain. Pages are numbered from 2 (IFD0 and IFD1
    /// have kinds of their own), so `Chain(0)` and `Chain(1)` are never
    /// built; they map to `Chain(0)`, as the writer's tables always did.
    pub(crate) fn prev_in_chain(self) -> Option<Self> {
        match self {
            Self::Thumbnail => Some(Self::Primary),
            Self::Chain(2) => Some(Self::Thumbnail),
            Self::Chain(n) => Some(Self::Chain(n.saturating_sub(1))),
            _ => None,
        }
    }

    /// The kind of the IFD that follows this one in the IFD0 chain.
    pub(crate) fn next_in_chain(self) -> Option<Self> {
        match self {
            Self::Primary => Some(Self::Thumbnail),
            Self::Thumbnail => Some(Self::Chain(2)),
            Self::Chain(n) => n.checked_add(1).map(Self::Chain),
            _ => None,
        }
    }
}
