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
    /// The Exif IFD, pointed to by `ExifIFDPointer` (0x8769).
    Exif,
    /// The GPS IFD, pointed to by `GPSInfoIFDPointer` (0x8825).
    Gps,
    /// The Interoperability IFD, pointed to by tag 0xA005.
    ///
    /// The tag is `InteroperabilityIFDPointer`.
    Interop,
    /// A SubIFD, pointed to by `SubIFDs` (0x014A). Holds its index.
    SubIfd(u16),
}

/// The IFD's name: `IFD0`, `IFD1`, `IFD2` and on for the chain, `Exif IFD`,
/// `GPS IFD`, `Interoperability IFD`, and `SubIFD 0` and on.
impl fmt::Display for IfdKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Primary => f.write_str("IFD0"),
            Self::Thumbnail => f.write_str("IFD1"),
            Self::Chain(n) => write!(f, "IFD{n}"),
            Self::Exif => f.write_str("Exif IFD"),
            Self::Gps => f.write_str("GPS IFD"),
            Self::Interop => f.write_str("Interoperability IFD"),
            Self::SubIfd(n) => write!(f, "SubIFD {n}"),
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
    /// let entry = Entry::new(Tag::F_NUMBER, Value::Rational(vec![Rational::new(71, 10)]));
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
    /// an unknown value of a type a read decodes, a chain IFD
    /// numbered below 2 (IFD0 and IFD1 have kinds of their own), a parent
    /// other than the kind's own, or a SubIFD hanging off itself or an IFD
    /// outside the main namespace. Sorts the entries, moving repeated tags
    /// to the duplicates, as a read leaves them. Whether a SubIFD's parent
    /// exists is checked with the whole model.
    fn try_from(repr: IfdRepr) -> core::result::Result<Self, Self::Error> {
        if matches!(repr.kind, IfdKind::Chain(n) if n < 2) {
            return Err("a chain IFD is numbered from 2");
        }
        let parent_ok = match repr.kind {
            IfdKind::SubIfd(_) => repr
                .parent
                .is_some_and(|parent| parent != repr.kind && parent.namespace() == Namespace::Main),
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
            if entry
                .tag
                .info()
                .is_some_and(|info| matches!(info.role(), Role::Pointer(_)))
            {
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
    /// That is every occurrence of a tag after the first. They are kept so
    /// nothing is lost.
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

    /// Removes and returns the entry for `tag`. Duplicates of the tag are
    /// removed too.
    pub fn remove(&mut self, tag: impl Into<Tag>) -> Option<Entry> {
        let tag = tag.into();
        self.duplicates.retain(|e| e.tag != tag);
        let index = self.entries.binary_search_by_key(&tag, |e| e.tag).ok()?;
        Some(self.entries.remove(index))
    }

    /// Drops the duplicate entries kept from the source.
    ///
    /// The writer does this anyway, since a TIFF IFD holds each tag once.
    pub fn clear_duplicates(&mut self) {
        self.duplicates.clear();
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
        let before = self.entries.len() + self.duplicates.len();
        self.entries.retain(&mut keep);
        self.duplicates.retain(keep);
        before - self.entries.len() - self.duplicates.len()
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

impl IfdKind {
    /// A stable order for IFD kinds that are not SubIFDs.
    pub(crate) const fn read_order(self) -> u8 {
        match self {
            Self::Primary => 0,
            Self::Exif => 1,
            Self::Interop => 2,
            Self::Gps => 3,
            Self::Thumbnail => 4,
            Self::Chain(_) => 5,
            Self::SubIfd(_) => 6,
        }
    }

    /// Where the writer puts this IFD: IFD0's subtree first, the thumbnail
    /// and chain last, so the thumbnail blob (written after all tables)
    /// sits at the end.
    pub(crate) const fn write_rank(self) -> (u8, u16) {
        match self {
            Self::Primary => (0, 0),
            Self::Exif => (1, 0),
            Self::Interop => (2, 0),
            Self::Gps => (3, 0),
            Self::SubIfd(n) => (4, n),
            Self::Thumbnail => (5, 0),
            Self::Chain(n) => (6, n),
        }
    }

    /// The parent an IFD of this kind normally has.
    pub(crate) const fn default_parent(self) -> Option<Self> {
        match self {
            Self::Primary | Self::Thumbnail | Self::Chain(_) => None,
            Self::Exif | Self::Gps | Self::SubIfd(_) => Some(Self::Primary),
            Self::Interop => Some(Self::Exif),
        }
    }

    /// The tag namespace of an IFD of this kind.
    pub(crate) const fn namespace(self) -> Namespace {
        match self {
            Self::Gps => Namespace::Gps,
            Self::Interop => Namespace::Interop,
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
