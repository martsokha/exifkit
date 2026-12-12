//! The Exif model: its IFDs, the thumbnail, and where things sat in the
//! block it was read from.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::error::{Error, Result};
use crate::ifd::{Entry, Ifd, IfdKind, Owner, RemovedImages};
use crate::tag::{Namespace, Tag, TagOf, Version};
use crate::tiff::ByteOrder;
use crate::value::{Context, Decode, Encode, IntoKeyValue, UnicodeForm, Value, ValueError};

/// Exif metadata: a tree of IFDs and their entries, with typed access.
///
/// Equality compares content: byte order, IFDs and thumbnail. Where things
/// sat in the source (IFD offsets, the MakerNote offset, `OffsetSchema`) is
/// layout, not content, and is ignored.
///
/// With `serde`, the content is serialized: byte order, IFDs and thumbnail.
/// Where things sat in the source is not, so a model read back writes like a
/// model built in code: a MakerNote that moved is not tracked, and a TIFF file
/// takes it only through [`merge`].
///
/// [`merge`]: Self::merge
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "ExifRepr"))]
pub struct Exif {
    pub(crate) byte_order: ByteOrder,
    pub(crate) ifds: Vec<Ifd>,
    pub(crate) thumbnail: Option<Vec<u8>>,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) layout: Option<SourceLayout>,
    /// The MakerNote the reader tracked in each set, by the set's owner: a
    /// page's or a SubIFD's moves, and is described, apart from IFD0's.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) maker_notes: BTreeMap<Owner, MakerNoteOrigin>,
    /// Where the pixels of the image the model describes are, as the reader
    /// learned: what tells the image from a preview of it.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) pixels: Pixels,
}

/// Where the pixels of the image an [`Exif`] describes are.
///
/// A TIFF or raw file is its own Exif block, so its image data is the
/// pixels, and only an image marked reduced-resolution is a preview. Any
/// other file keeps its pixels outside the block, so every image the block
/// describes is a copy of them: a preview. A model read from a bare block,
/// built in code or deserialized is the second kind: the writer writes one
/// into a TIFF file only if it was read from that file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Pixels {
    /// In the block: the model was read from a TIFF or raw file.
    InBlock,
    /// Outside the block, in the file that holds it.
    #[default]
    Elsewhere,
}

/// IFD0 and the Exif IFD, which take the same tags: [`Exif::merge`] puts
/// a tag in whichever of the two the target already has it in.
const PRIMARY_AND_EXIF: [IfdKind; 2] = [IfdKind::Primary, IfdKind::EXIF];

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

    /// Refuses two IFDs of the same kind, and an IFD the writer would refuse
    /// as [`Error::UnlinkedIfd`]. Sorts the IFDs as a read does, and gives a
    /// thumbnail its IFD1, as [`Exif::set_thumbnail`] does.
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
        let mut exif = Self {
            byte_order: repr.byte_order,
            ifds: repr.ifds,
            ..Self::new()
        };
        exif.set_thumbnail(repr.thumbnail);
        if exif.unlinked().is_some() {
            return Err("an IFD is not linked from IFD0");
        }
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
    pub(crate) thumbnail: Option<u32>,
    /// The ranges the model's offset/length pairs referenced when it was read
    /// ([`Exif::referenced`]): a range no longer referenced when writing is
    /// freed, however its reference was removed. `None` if they were not
    /// recorded (past the reader's allocation budget): what was removed is then
    /// unknown, so the writer keeps only what the model references, as with
    /// [`ExifWriter::preserve_unreferenced(false)`].
    ///
    /// [`ExifWriter::preserve_unreferenced(false)`]: crate::ExifWriter::preserve_unreferenced
    pub(crate) referenced: Option<Vec<core::ops::Range<u32>>>,
    /// The first limit the read stopped at, if any: the model lacks what lay
    /// past it (IFDs, entries, values), so a rewrite of the file from it
    /// would lose that, image data included.
    pub(crate) limit: Option<crate::diagnostic::Limit>,
}

/// Where a MakerNote the reader tracked sat, relative to the TIFF header
/// its internal offsets count from, and how far an earlier writer had moved
/// it: one per set, as each set's Exif IFD has its own `OffsetSchema`.
///
/// Unlike [`SourceLayout`], this holds wherever the model is written: it
/// describes the MakerNote's own offsets, not the block. A writer keeps the
/// MakerNote at `range.start` where it can, and otherwise records how far
/// it moved in `OffsetSchema` (0xEA1D).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MakerNoteOrigin {
    /// The IFD holding it.
    pub(crate) ifd: IfdKind,
    /// Where its data sat.
    pub(crate) range: core::ops::Range<u32>,
    /// Its set's `OffsetSchema` in the source: how far an earlier writer
    /// moved it.
    pub(crate) offset_schema: Option<i32>,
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

/// Where the IFD of kind `kind` is in `ifds`, sorted by kind, as
/// [`slice::binary_search`] gives it: `Err` if missing, with where it would go.
fn position(ifds: &[Ifd], kind: IfdKind) -> core::result::Result<usize, usize> {
    ifds.binary_search_by_key(&kind, |ifd| ifd.kind)
}

/// The IFD [`Exif::insert`] puts `tag` in: the one the spec places it in,
/// else its namespace's (IFD0 for the main namespace).
fn home(tag: Tag) -> IfdKind {
    tag.info().map_or(
        match tag.namespace() {
            Namespace::Gps => IfdKind::GPS,
            Namespace::Interop => IfdKind::INTEROP,
            _ => IfdKind::Primary,
        },
        |info| info.ifd(),
    )
}

/// Whether `version` is Exif 3.0 or later.
fn is_v3(version: Option<Version>) -> bool {
    version.is_some_and(|v| v >= Version::new(3, 0))
}

/// The previews [`Exif::remove_previews`] removes; see [`Exif::previews`].
struct Previews {
    /// The images that are previews, sorted; each goes with what hangs off
    /// it.
    images: Vec<Owner>,
    /// Whether the image-data references of IFD0's set are a preview's:
    /// the pixels are elsewhere, so whatever they point at is a copy.
    ifd0_data: bool,
    /// Whether IFD1's JPEG references go on their own: in a TIFF, IFD1 is
    /// a page, and its JPEG, apart from the page's data, a thumbnail.
    ifd1_jpeg: bool,
    /// Whether the thumbnail the model holds is a preview: not when it was
    /// read from a TIFF IFD1 whose JPEG is that page's own image.
    thumbnail: bool,
}

/// The tags of the entries of `ifd`, its duplicates aside, the writer
/// cannot write: of unknown type, or a data reference whose data runs past
/// the end of a source of `source_len` bytes, by the writer's own test.
/// What [`Exif::remove_unwritable`] removes and [`Exif::has_unwritable`]
/// finds, with every duplicate.
fn unwritable(ifd: &Ifd, source_len: Option<u64>) -> impl Iterator<Item = Tag> + '_ {
    ifd.entries
        .iter()
        .filter(move |entry| {
            matches!(entry.value, Value::Unknown { .. })
                || source_len
                    .is_some_and(|len| entry.tag.is_data_reference() && ifd.dangles(entry.tag, len))
        })
        .map(|entry| entry.tag)
}

/// Takes the entries of `ifd` whose tag `which` picks, duplicates
/// included, and returns them.
fn take_entries(ifd: &mut Ifd, which: impl Fn(Tag) -> bool) -> Vec<Entry> {
    let mut taken = Vec::new();
    for list in [&mut ifd.entries, &mut ifd.duplicates] {
        let (picked, kept): (Vec<Entry>, Vec<Entry>) = core::mem::take(list)
            .into_iter()
            .partition(|entry| which(entry.tag));
        *list = kept;
        taken.extend(picked);
    }
    taken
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
        Self::with_byte_order(ByteOrder::LittleEndian)
    }

    /// Creates empty metadata in byte order `order`.
    ///
    /// The values whose bytes depend on it (UCS-2 text, `CFAPattern` and
    /// the like, as [`Context`] says) are then read and written in it. An
    /// [`ExifWriter`] writes in it unless told otherwise.
    ///
    /// [`ExifWriter`]: crate::ExifWriter
    #[must_use]
    pub const fn with_byte_order(order: ByteOrder) -> Self {
        Self {
            byte_order: order,
            ifds: Vec::new(),
            thumbnail: None,
            layout: None,
            maker_notes: BTreeMap::new(),
            pixels: Pixels::Elsewhere,
        }
    }

    /// The byte order the block was read in.
    ///
    /// An [`ExifWriter`] keeps it unless told otherwise.
    ///
    /// [`ExifWriter`]: crate::ExifWriter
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
        position(&self.ifds, kind)
            .ok()
            .and_then(|i| self.ifds.get(i))
    }

    /// Returns the entry for `tag` in the IFD the spec places it in.
    ///
    /// That is IFD0 for an unknown tag of the main namespace, and where
    /// [`Exif::set`] and [`Exif::insert`] put it.
    ///
    /// A copy elsewhere (misplaced, which the reader reports as
    /// [`MisplacedTag`], or another image's, in IFD1, a later page or a
    /// SubIFD, or in one's own Exif or GPS IFD) is not looked at: find those with [`Exif::copies`] or [`Ifd::entry`].
    ///
    /// `tag` is a [`Tag`] or a typed key such as [`tag::ARTIST`]: every lookup
    /// and removal takes either. What each one covers:
    ///
    /// - the home copy: [`Exif::entry`], [`Exif::get`], [`Exif::set`];
    /// - one named IFD's copy: [`Exif::get_in`], [`Exif::remove_in`];
    /// - every copy: [`Exif::copies`], [`Exif::remove`].
    ///
    /// [`MisplacedTag`]: crate::diagnostic::DiagnosticKind::MisplacedTag
    /// [`tag::ARTIST`]: crate::tag::ARTIST
    #[must_use]
    pub fn entry(&self, tag: impl Into<Tag>) -> Option<&Entry> {
        let tag = tag.into();
        self.ifd(home(tag))?.entry(tag)
    }

    /// Every entry for `tag`, in every IFD of its namespace, with its IFD.
    ///
    /// That is the home IFD's and every other copy: what [`Exif::remove`]
    /// removes. A tag an IFD repeats gives the copy it keeps (see
    /// [`Ifd::duplicates`]).
    pub fn copies(&self, tag: impl Into<Tag>) -> impl Iterator<Item = (IfdKind, &Entry)> {
        let tag = tag.into();
        self.ifds
            .iter()
            .filter(move |ifd| ifd.namespace() == tag.namespace())
            .filter_map(move |ifd| Some((ifd.kind, ifd.entry(tag)?)))
    }

    /// Returns the main image's entry for `tag`, from IFD0 or the Exif IFD
    /// (which take the same tags), the one the spec places it in first.
    /// Unlike [`Exif::entry`], other images (IFD1, SubIFDs, later pages)
    /// are not looked in.
    pub(crate) fn main_entry(&self, tag: Tag) -> Option<&Entry> {
        let home = tag.info().map(|info| info.ifd());
        let [first, second] = if home == Some(IfdKind::EXIF) {
            [IfdKind::EXIF, IfdKind::Primary]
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

    /// The IFD whose pointer tag leads to `kind` in the written block.
    pub(crate) fn written_parent(&self, kind: IfdKind) -> Option<IfdKind> {
        match kind {
            IfdKind::Primary | IfdKind::Thumbnail | IfdKind::Chain(_) => kind.prev_in_chain(),
            IfdKind::Exif(_) | IfdKind::Gps(_) | IfdKind::Interop(_) => kind.default_parent(),
            IfdKind::SubIfd(_) => Some(
                self.ifd(kind)
                    .and_then(Ifd::parent)
                    .unwrap_or(IfdKind::Primary),
            ),
        }
    }

    /// The first IFD the writer cannot link from IFD0, if any.
    ///
    /// The writer reaches each IFD through its [`written_parent`]s, and makes
    /// up only the parents that are valid without the model's entries: IFD0,
    /// IFD1 for a thumbnail, and the Exif IFD an Interoperability IFD hangs
    /// off. Any other parent must be in the model, and SubIFD parents must not
    /// loop.
    ///
    /// [`written_parent`]: Self::written_parent
    pub(crate) fn unlinked(&self) -> Option<IfdKind> {
        #[derive(Clone, Copy, PartialEq)]
        enum Seen {
            No,
            OnPath,
            Linked,
        }
        // The next IFD up that the model holds, by its place in `ifds`, past
        // the parents the writer makes up: `Some(None)` at the top (IFD0),
        // `None` at a parent that is missing.
        let up = |mut kind: IfdKind| loop {
            let Some(parent) = self.written_parent(kind) else {
                return Some(None);
            };
            if let Ok(at) = position(&self.ifds, parent) {
                return Some(Some(at));
            }
            let made_up = parent == IfdKind::Primary
                || (parent == IfdKind::Thumbnail && self.thumbnail.is_some())
                || matches!((kind, parent), (IfdKind::Interop(_), IfdKind::Exif(_)));
            if !made_up {
                return None;
            }
            kind = parent;
        };
        // By place in `ifds`, so each IFD is walked once without a set.
        let mut seen = alloc::vec![Seen::No; self.ifds.len()];
        let mut path = Vec::new();
        for (start, ifd) in self.ifds.iter().enumerate() {
            let mut at = Some(start);
            while let Some(i) = at {
                match seen.get(i) {
                    Some(Seen::Linked) => break,
                    Some(Seen::OnPath) => return Some(ifd.kind),
                    _ => {}
                }
                if let Some(slot) = seen.get_mut(i) {
                    *slot = Seen::OnPath;
                }
                path.push(i);
                let Some(held) = self.ifds.get(i) else {
                    break;
                };
                match up(held.kind) {
                    Some(next) => at = next,
                    None => return Some(ifd.kind),
                }
            }
            for i in path.drain(..) {
                if let Some(slot) = seen.get_mut(i) {
                    *slot = Seen::Linked;
                }
            }
        }
        None
    }

    /// Returns the value of `key` in the IFD the spec places its tag in.
    ///
    /// The entry is the one [`Exif::entry`] finds; `None` if absent.
    ///
    /// No other IFD is looked in: a misplaced copy, or another image's, is read
    /// with [`Exif::get_in`], or found with [`Exif::copies`] and read with
    /// [`Exif::decode`].
    ///
    /// ```
    /// use exifkit::ifd::{Entry, IfdKind};
    /// use exifkit::tag::Tag;
    /// use exifkit::value::Value;
    /// use exifkit::{Exif, tag};
    ///
    /// // A comment misplaced in IFD0, not in the Exif IFD.
    /// let mut exif = Exif::new();
    /// let comment = Value::Undefined(b"ASCII\0\0\0hello".to_vec());
    /// exif.ifd_mut(IfdKind::Primary).insert(Entry::new(Tag::USER_COMMENT, comment))?;
    /// assert!(exif.get(tag::USER_COMMENT)?.is_none());
    /// let found = exif.get_in(IfdKind::Primary, tag::USER_COMMENT)?.unwrap();
    /// assert_eq!(found.text().as_deref(), Some("hello"));
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// A [`ValueError`] if the value does not decode as a `T`.
    pub fn get<T: Decode>(&self, key: TagOf<T>) -> Result<Option<T>, ValueError> {
        self.get_in(home(key.tag()), key)
    }

    /// Returns the value of `key` in the IFD `ifd`, and nowhere else.
    ///
    /// `None` if absent.
    ///
    /// # Errors
    ///
    /// A [`ValueError`] if the value does not decode as a `T`.
    pub fn get_in<T: Decode>(&self, ifd: IfdKind, key: TagOf<T>) -> Result<Option<T>, ValueError> {
        self.ifd(ifd)
            .and_then(|ifd| ifd.entry(key.tag()))
            .map(|entry| T::decode(entry.value(), self.context_in(ifd)))
            .transpose()
    }

    /// Decodes `entry` as `key`'s value; `None` if it is another tag's.
    ///
    /// The entry is one found by [`Exif::entries`], [`Exif::copies`] or an
    /// [`Ifd`] of this model. `UNICODE` text is read as the main image's
    /// Exif version says: for another image's, whose own Exif IFD may
    /// declare another version, use [`Exif::get_in`] with its IFD.
    ///
    /// # Errors
    ///
    /// A [`ValueError`] if the value does not decode as a `T`.
    pub fn decode<T: Decode>(&self, entry: &Entry, key: TagOf<T>) -> Result<Option<T>, ValueError> {
        if entry.tag() != key.tag() {
            return Ok(None);
        }
        T::decode(entry.value(), self.context()).map(Some)
    }

    /// What reading and writing a value of this model needs.
    ///
    /// That is its byte order, and the form the main image's `UNICODE` text
    /// takes. Another image's own Exif IFD may declare another version: its
    /// values are read with [`Exif::get_in`].
    #[must_use]
    pub fn context(&self) -> Context {
        self.context_in(IfdKind::Primary)
    }

    /// What reading and writing a value of IFD `kind` needs: the byte order,
    /// and the form `UNICODE` text takes as its set's version says, else the
    /// main image's, as a file usually declares it once. A page whose Exif
    /// IFD declares 3.0 has UTF-8 text even when IFD0's declares 2.32.
    pub(crate) fn context_in(&self, kind: IfdKind) -> Context {
        let version = self
            .version_in(kind.owner())
            .or_else(|| self.exif_version());
        Context::new(self.byte_order, UnicodeForm::of_version(version))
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

    /// Returns the TIFF-relative offset of the first tracked MakerNote's
    /// data in the source (IFD0's set's first), as the reader recorded it.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn maker_note_offset(&self) -> Option<u32> {
        Some(self.maker_notes.values().next()?.range.start)
    }

    /// Returns the first tracked MakerNote's `OffsetSchema` (0xEA1D) in the
    /// source: how far an earlier writer moved it.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn offset_schema(&self) -> Option<i32> {
        self.maker_notes.values().next()?.offset_schema
    }

    /// Returns the IFD of the given kind, creating it if it is missing.
    pub fn ifd_mut(&mut self, kind: IfdKind) -> &mut Ifd {
        let index = match position(&self.ifds, kind) {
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

    /// Inserts `ifd`, and returns the IFD of its kind it replaces, if any.
    ///
    /// As [`Exif::remove_ifd`] takes one out, this puts one in: built with
    /// [`Ifd::new`] or [`Ifd::sub_ifd`], or taken from another model. Its
    /// parent must be in the model when it is written, else the writer
    /// refuses it ([`Error::UnlinkedIfd`]).
    pub fn insert_ifd(&mut self, ifd: Ifd) -> Option<Ifd> {
        match position(&self.ifds, ifd.kind) {
            Ok(index) => self
                .ifds
                .get_mut(index)
                .map(|held| core::mem::replace(held, ifd)),
            Err(index) => {
                self.ifds.insert(index, ifd);
                None
            }
        }
    }

    /// Removes and returns the IFD of the given kind.
    ///
    /// Only that IFD goes. An IFD that hangs off it stays, unlinked: the
    /// Exif, GPS and Interoperability IFDs of an image whose own IFD is
    /// removed, the SubIFDs under it, and for IFD1 or a page every later
    /// page. Writing the model then fails with [`Error::UnlinkedIfd`]
    /// naming one, so remove those too, or put the IFD back with
    /// [`Exif::insert_ifd`]. To remove an image with everything that hangs
    /// off it, use [`Exif::remove_image`].
    pub fn remove_ifd(&mut self, kind: IfdKind) -> Option<Ifd> {
        let index = position(&self.ifds, kind).ok()?;
        Some(self.ifds.remove(index))
    }

    /// Removes the image `owner` with everything that hangs off it.
    ///
    /// Returns what went: the IFDs, sorted by kind, and for IFD1 the
    /// thumbnail.
    ///
    /// That is the image's own IFD, its Exif, GPS and Interoperability
    /// IFDs, and every SubIFD under any of them, with its own set and
    /// SubIFDs, however deep. A SubIFD's number is left free; other SubIFDs
    /// keep theirs.
    ///
    /// Removing IFD1 or a page moves every later page down one, so the IFD0
    /// chain stays linked: removing IFD3 of five makes IFD4 the new IFD3,
    /// with its set, its SubIFDs and its MakerNote. Removing IFD1 removes
    /// the thumbnail too, as it is IFD1's, and makes IFD2 the new IFD1. A
    /// JPEG that page referenced (`JPEGInterchangeFormat`) stays one of its
    /// entries, which the writer keeps as it is, and a reader may then take
    /// for a thumbnail.
    ///
    /// Unlike [`Exif::remove_ifd`], this leaves nothing unlinked. The later
    /// pages move down even if the page's own IFD is already gone (removed
    /// with [`Exif::remove_ifd`], say), which closes the gap it left. An
    /// image the model does not hold, with no page after it, removes and
    /// moves nothing.
    ///
    /// ```
    /// use exifkit::Exif;
    /// use exifkit::ifd::{Ifd, IfdKind, Owner};
    ///
    /// let mut exif = Exif::new();
    /// for kind in [IfdKind::Primary, IfdKind::Thumbnail, IfdKind::Chain(2)] {
    ///     exif.ifd_mut(kind);
    /// }
    /// exif.ifd_mut(IfdKind::Exif(Owner::Thumbnail));
    /// exif.ifd_mut(IfdKind::Exif(Owner::Chain(2)));
    ///
    /// let removed = exif.remove_image(Owner::Thumbnail)?;
    /// let kinds: Vec<_> = removed.ifds.iter().map(Ifd::kind).collect();
    /// assert_eq!(kinds, [IfdKind::Thumbnail, IfdKind::Exif(Owner::Thumbnail)]);
    /// // IFD2 and its Exif IFD moved down to IFD1's place.
    /// let kinds: Vec<_> = exif.ifds().iter().map(Ifd::kind).collect();
    /// assert_eq!(
    ///     kinds,
    ///     [IfdKind::Primary, IfdKind::Thumbnail, IfdKind::Exif(Owner::Thumbnail)]
    /// );
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for [`Owner::Primary`]: every other IFD
    /// hangs off IFD0. To empty the model, start from [`Exif::new`].
    pub fn remove_image(&mut self, owner: Owner) -> Result<RemovedImages> {
        if owner == Owner::Primary {
            return Err(Error::Unsupported {
                what: "removing IFD0, which every other IFD hangs off",
            });
        }
        // The sets removed: the image's, then those of the SubIFDs under
        // an IFD of one removed, however deep, each set once.
        let mut children: BTreeMap<Owner, Vec<Owner>> = BTreeMap::new();
        for ifd in &self.ifds {
            if let IfdKind::SubIfd(n) = ifd.kind
                && let Some(parent) = self.written_parent(ifd.kind)
            {
                children
                    .entry(parent.owner())
                    .or_default()
                    .push(Owner::SubIfd(n));
            }
        }
        let mut owners = alloc::collections::BTreeSet::from([owner]);
        let mut stack = alloc::vec![owner];
        while let Some(set) = stack.pop() {
            for &child in children.get(&set).into_iter().flatten() {
                if owners.insert(child) {
                    stack.push(child);
                }
            }
        }
        let page = match owner {
            Owner::Thumbnail => Some(1),
            Owner::Chain(n) => Some(n),
            Owner::Primary | Owner::SubIfd(_) => None,
        };
        let mut removed = self.remove_sets(|set| owners.contains(&set));
        if owner == Owner::Thumbnail {
            removed.thumbnail = self.thumbnail.take();
        }
        if let Some(page) = page {
            self.close_chain_gap(page);
        }
        Ok(removed)
    }

    /// Removes every preview of the image the model describes.
    ///
    /// Each goes with everything that hangs off it, and the result says what
    /// went.
    ///
    /// What is a preview depends on where the image's pixels are, which the
    /// model knows from how it was read; the caller need not:
    ///
    /// - A JPEG, PNG, WebP, HEIF, JPEG XL or CR3 file keeps its pixels
    ///   outside its Exif block, so every image the block describes is a
    ///   copy of them, often of the unedited original: the thumbnail, held
    ///   or referenced, later pages and SubIFDs, with their sets, and the
    ///   strips, tiles or JPEG that IFD0 or its Exif IFD points into the
    ///   block. All go. So for a bare block ([`ExifReader::decode`]) and a
    ///   model built in code.
    /// - A TIFF or raw file is its own block, so its image data is the
    ///   pixels. Only an image it marks as a reduced-resolution copy goes
    ///   (`NewSubfileType` bit 0, or `SubfileType` 2), with what hangs off
    ///   it, and the thumbnail, held or referenced as IFD1's JPEG unless
    ///   that JPEG is the page's own data. Removing a page moves the later
    ///   ones down, as [`Exif::remove_image`] does. An IFD1 the thumbnail
    ///   leaves with no image data goes too if it is the last page; if
    ///   pages follow it stays, empty, as [`Strip::THUMBNAIL`] leaves it,
    ///   since raw formats such as CR2 find their images by their place in
    ///   the chain.
    ///   IFD0 stays even if it is itself a preview, as in most DNG, NEF and
    ///   ARW files: it is the file's first IFD, which everything hangs off,
    ///   and a TIFF IFD needs its image data.
    ///
    /// IFD0 stays in either case, with the rest of its metadata. Written
    /// with the source, the removed images' bytes go with their references.
    ///
    /// ```
    /// use exifkit::Exif;
    /// use exifkit::ifd::IfdKind;
    ///
    /// let mut exif = Exif::new();
    /// exif.ifd_mut(IfdKind::Primary);
    /// exif.set_thumbnail(Some(b"\xFF\xD8\xFF\xD9".to_vec()));
    /// exif.ifd_mut(IfdKind::SubIfd(0));
    /// assert!(exif.has_previews());
    ///
    /// let removed = exif.remove_previews();
    /// assert!(removed.thumbnail.is_some());
    /// assert_eq!(removed.ifds.len(), 2); // IFD1 and SubIFD 0
    /// assert!(!exif.has_previews());
    /// ```
    ///
    /// [`ExifReader::decode`]: crate::ExifReader::decode
    /// [`Strip::THUMBNAIL`]: crate::Strip::THUMBNAIL
    pub fn remove_previews(&mut self) -> RemovedImages {
        let previews = self.previews();
        let mut removed = RemovedImages::default();
        if previews.ifd1_jpeg
            && let Ok(at) = position(&self.ifds, IfdKind::Thumbnail)
            && let Some(ifd1) = self.ifds.get_mut(at)
        {
            removed.data_references = take_entries(ifd1, |tag| {
                tag == Tag::JPEG_INTERCHANGE_FORMAT || tag == Tag::JPEG_INTERCHANGE_FORMAT_LENGTH
            });
        }
        match self.pixels {
            Pixels::Elsewhere => {
                removed.ifds = self.remove_sets(|set| set != Owner::Primary).ifds;
            }
            // Last first, so moving a page down moves none still to go.
            Pixels::InBlock => {
                let ifd1_goes = previews.images.contains(&Owner::Thumbnail);
                let shifts = ifd1_goes && self.ifd(IfdKind::Chain(2)).is_some();
                for &owner in previews.images.iter().rev() {
                    if let Ok(images) = self.remove_image(owner) {
                        removed.ifds.extend(images.ifds);
                        removed.thumbnail = removed.thumbnail.or(images.thumbnail);
                    }
                }
                // A page moved down into IFD1 would be read as an Exif
                // thumbnail IFD next time, its JPEG as a thumbnail: unmarked,
                // it is marked full-resolution, which is what TIFF readers
                // take a missing `NewSubfileType` to mean.
                if shifts
                    && let Some(page) = self
                        .ifds
                        .iter_mut()
                        .find(|ifd| ifd.kind == IfdKind::Thumbnail)
                    && page.entry(Tag::NEW_SUBFILE_TYPE).is_none()
                    && page.entry(Tag::SUBFILE_TYPE).is_none()
                {
                    let _ = page.insert(Entry::new(
                        Tag::NEW_SUBFILE_TYPE,
                        Value::Long(alloc::vec![0]),
                    ));
                }
                // An IFD1 the thumbnail leaves with no image data would be a
                // TIFF page without any: it goes too, but only as the last
                // page, since raw formats (CR2) find their images by their
                // place in the chain, which moving a page down would break.
                // Only the IFD1 that held the thumbnail: once it has gone,
                // IFD1 is the page that moved down.
                let emptied = !ifd1_goes && (previews.thumbnail || previews.ifd1_jpeg);
                let last = !self
                    .ifds
                    .iter()
                    .any(|ifd| matches!(ifd.kind, IfdKind::Chain(_)));
                // A SubIFD still under IFD1 is no preview, and would go
                // with it: IFD1 stays for it.
                let sub_ifds = self.ifds.iter().any(|ifd| {
                    matches!(ifd.kind, IfdKind::SubIfd(_))
                        && self.written_parent(ifd.kind) == Some(IfdKind::Thumbnail)
                });
                if emptied
                    && last
                    && !sub_ifds
                    && self.ifd(IfdKind::Thumbnail).is_some_and(|ifd1| {
                        !ifd1
                            .entries
                            .iter()
                            .any(|entry| entry.tag.is_data_reference())
                    })
                    && let Ok(images) = self.remove_image(Owner::Thumbnail)
                {
                    removed.ifds.extend(images.ifds);
                    removed.thumbnail = removed.thumbnail.or(images.thumbnail);
                }
                removed.ifds.sort_by_key(|ifd| ifd.kind);
            }
        }
        if previews.ifd0_data {
            for ifd in self
                .ifds
                .iter_mut()
                .filter(|ifd| ifd.namespace() == Namespace::Main)
            {
                removed
                    .data_references
                    .extend(take_entries(ifd, Tag::is_data_reference));
            }
            removed.ifd0_data = !removed.data_references.is_empty();
        }
        if previews.thumbnail {
            removed.thumbnail = removed.thumbnail.or_else(|| self.thumbnail.take());
        }
        removed
    }

    /// Whether [`Exif::remove_previews`] would remove anything.
    ///
    /// For checking a file's metadata after a redaction.
    ///
    /// It answers for the model as it was read: a bare block read with
    /// [`ExifReader::read`] without its `Exif\0\0` header is the same bytes
    /// as a TIFF file, and is checked as one, so IFD0's data and unmarked
    /// images count as the image, not as previews. Read a block, such as
    /// what [`container::exif`] returns, with [`ExifReader::decode`].
    ///
    /// [`ExifReader::read`]: crate::ExifReader::read
    /// [`ExifReader::decode`]: crate::ExifReader::decode
    /// [`container::exif`]: crate::container::exif
    #[must_use]
    pub fn has_previews(&self) -> bool {
        let previews = self.previews();
        previews.thumbnail
            || !previews.images.is_empty()
            || previews.ifd1_jpeg
            || (previews.ifd0_data
                && self
                    .ifds
                    .iter()
                    .filter(|ifd| ifd.namespace() == Namespace::Main)
                    .flat_map(|ifd| ifd.entries.iter().chain(&ifd.duplicates))
                    .any(|entry| entry.tag.is_data_reference()))
    }

    /// The previews of the image the model describes, as
    /// [`Exif::remove_previews`] says what they are: the one place that
    /// decides, so [`Exif::has_previews`] checks what it removes.
    fn previews(&self) -> Previews {
        let mut images: Vec<Owner> = Vec::new();
        for ifd in &self.ifds {
            let owner = ifd.kind.owner();
            if owner == Owner::Primary || images.last() == Some(&owner) {
                continue;
            }
            let preview = match self.pixels {
                Pixels::Elsewhere => true,
                Pixels::InBlock => ifd.kind == owner.kind() && self.is_reduced(ifd.kind),
            };
            if preview && !images.contains(&owner) {
                images.push(owner);
            }
        }
        images.sort_unstable();
        // In a TIFF, IFD1's JPEG, as its entries or as the thumbnail the
        // reader took out of them, is a thumbnail unless it is the page's
        // own data: on its strips or tiles, or its only data in an IFD1
        // marked full-resolution (an old-style JPEG page).
        let page_ifd1 = self
            .ifd(IfdKind::Thumbnail)
            .filter(|_| self.pixels == Pixels::InBlock && !images.contains(&Owner::Thumbnail));
        let ifd1_page_jpeg = page_ifd1.is_some_and(|ifd1| {
            let only_data = !ifd1.entries.iter().any(|entry| {
                entry.tag.is_data_reference()
                    && entry.tag != Tag::JPEG_INTERCHANGE_FORMAT
                    && entry.tag != Tag::JPEG_INTERCHANGE_FORMAT_LENGTH
            });
            crate::strip::jpeg_is_page_data(ifd1)
                || (only_data && self.is_full_resolution(IfdKind::Thumbnail))
        });
        let ifd1_jpeg = !ifd1_page_jpeg
            && page_ifd1.is_some_and(|ifd1| {
                // Duplicates too: the reader takes out the first pair only.
                ifd1.copies(Tag::JPEG_INTERCHANGE_FORMAT).next().is_some()
            });
        Previews {
            images,
            ifd0_data: self.pixels == Pixels::Elsewhere,
            ifd1_jpeg,
            thumbnail: self.thumbnail.is_some() && !ifd1_page_jpeg,
        }
    }

    /// Whether the image whose own IFD is `kind` says it is full-resolution:
    /// `NewSubfileType` bit 0 clear, or, without a `NewSubfileType` that
    /// decodes, the old `SubfileType` 1.
    fn is_full_resolution(&self, kind: IfdKind) -> bool {
        match self.get_in(kind, crate::tag::NEW_SUBFILE_TYPE) {
            Ok(Some(bits)) => bits & 1 == 0,
            _ => self.get_in(kind, crate::tag::SUBFILE_TYPE).ok().flatten() == Some(1),
        }
    }

    /// Whether the image whose own IFD is `kind` says it is a
    /// reduced-resolution copy of another: `NewSubfileType` bit 0, or the
    /// old `SubfileType` 2. A value that does not decode says nothing.
    fn is_reduced(&self, kind: IfdKind) -> bool {
        let new = self
            .get_in(kind, crate::tag::NEW_SUBFILE_TYPE)
            .ok()
            .flatten()
            .is_some_and(|bits| bits & 1 == 1);
        let old = self.get_in(kind, crate::tag::SUBFILE_TYPE).ok().flatten() == Some(2);
        new || old
    }

    /// Removes every IFD whose set `removed` names, with the sets' tracked
    /// MakerNotes, and returns them, sorted by kind.
    fn remove_sets(&mut self, removed: impl Fn(Owner) -> bool) -> RemovedImages {
        let (ifds, kept): (Vec<Ifd>, Vec<Ifd>) = core::mem::take(&mut self.ifds)
            .into_iter()
            .partition(|ifd| removed(ifd.kind.owner()));
        self.ifds = kept;
        self.maker_notes.retain(|&set, _| !removed(set));
        RemovedImages {
            ifds,
            ..RemovedImages::default()
        }
    }

    /// Moves every page after the IFD0 chain's place `gap` (1 for IFD1)
    /// down one, with its set, the parents of the SubIFDs under them and
    /// their tracked MakerNotes, so the chain is linked again once the page
    /// at `gap` is gone.
    fn close_chain_gap(&mut self, gap: u16) {
        let down = |place: u16| if place > gap { place - 1 } else { place };
        for ifd in &mut self.ifds {
            ifd.kind = ifd.kind.map_chain(down);
            ifd.parent = ifd.parent.map(|parent| parent.map_chain(down));
        }
        self.ifds.sort_by_key(|ifd| ifd.kind);
        self.maker_notes = core::mem::take(&mut self.maker_notes)
            .into_iter()
            .map(|(set, mut origin)| {
                origin.ifd = origin.ifd.map_chain(down);
                (set.kind().map_chain(down).owner(), origin)
            })
            .collect();
    }

    /// Inserts an entry into the IFD the spec places its tag in.
    ///
    /// That is IFD0 for unknown tags of the main namespace. Any previous value
    /// is replaced.
    ///
    /// # Errors
    ///
    /// As [`Ifd::insert`].
    pub fn insert(&mut self, entry: Entry) -> Result<Option<Entry>> {
        self.ifd_mut(home(entry.tag)).insert(entry)
    }

    /// Removes every copy of `tag`, and returns the first one found.
    ///
    /// That is every copy [`Exif::copies`] lists, in every IFD of the tag's
    /// namespace, not only the home copy [`Exif::entry`] reads: what a
    /// redaction wants. To remove one IFD's copy, use [`Exif::remove_in`].
    pub fn remove(&mut self, tag: impl Into<Tag>) -> Option<Entry> {
        let tag = tag.into();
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

    /// Removes `tag` from the IFD `ifd` alone, and returns it.
    ///
    /// The tag's duplicates in that IFD go too; other IFDs' copies stay. A
    /// missing IFD is left missing, where [`Exif::ifd_mut`] would create it.
    pub fn remove_in(&mut self, ifd: IfdKind, tag: impl Into<Tag>) -> Option<Entry> {
        let index = position(&self.ifds, ifd).ok()?;
        self.ifds.get_mut(index)?.remove(tag)
    }

    /// Sets `key` to `value` in its tag's IFD and returns the previous value.
    ///
    /// The IFD is the one the spec places the tag in, where [`Exif::get`] reads
    /// it. The value is encoded ([`Encode`]) and checked against the tag table:
    /// allowed type, count, and for enumerations a defined value. Text needing
    /// UTF-8 (a UTF-8 string, or encoded text with the `UNICODE` prefix and
    /// UTF-8 text, as Exif 3.0 defines it) and tags introduced in Exif 3.0
    /// raise `ExifVersion` to `"0300"` (adding it if missing), since older
    /// readers do not expect them. Raising it across 3.0, so or by setting
    /// `ExifVersion`, rewrites a `GPSAltitudeRef` of 0 or 1 (sea level before
    /// 3.0) as 2 or 3, which mean sea level since, and the main image's other
    /// encoded text with the `UNICODE` code from UTF-16 to UTF-8, or to the
    /// `ASCII` code for ASCII text (text that does not decode whole stays as it
    /// is). Unknown tags are stored unchecked. To store a non-conforming value
    /// on purpose, use [`Exif::insert`].
    ///
    /// ```
    /// use exifkit::tag::Orientation;
    /// use exifkit::{Exif, tag};
    ///
    /// let mut exif = Exif::new();
    /// exif.set(tag::ARTIST, "Jane Doe")?;
    /// exif.set(tag::ORIENTATION, Orientation::Rotate180)?;
    /// exif.set(tag::X_RESOLUTION, 300)?; // RATIONAL 300/1
    /// // Not a defined value:
    /// assert!(exif.set(tag::ORIENTATION, Orientation::Other(42)).is_err());
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    ///
    /// A value of another type does not compile:
    ///
    /// ```compile_fail
    /// # let mut exif = exifkit::Exif::new();
    /// exif.set(exifkit::tag::ORIENTATION, 6u16)?;
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// - [`Error::InvalidValue`] if the value does not fit the tag.
    /// - [`Error::InvalidEntry`] for tags the writer computes (pointers,
    ///   data offsets and lengths).
    pub fn set<T: Encode>(
        &mut self,
        key: TagOf<T>,
        value: impl IntoKeyValue<T>,
    ) -> Result<Option<Value>> {
        self.set_tag(key.tag(), value.into_key_value())
    }

    /// [`Exif::get`] for a tag known only at run time.
    #[cfg(test)]
    pub(crate) fn get_tag<T: Decode>(&self, tag: Tag) -> Result<Option<T>, ValueError> {
        self.get(TagOf::new(tag))
    }

    /// [`Exif::set`] for a tag known only at run time.
    pub(crate) fn set_tag(&mut self, tag: Tag, value: impl Encode) -> Result<Option<Value>> {
        let before = self.exif_version();
        let cx = Context::new(self.byte_order, UnicodeForm::of_version(before));
        let value = Self::checked(cx, tag, value)?;
        let v3 = tag != Tag::EXIF_VERSION && value.needs_v3(tag, UnicodeForm::Utf8);
        let previous = self.insert(Entry::new(tag, value))?;
        if v3 {
            self.require_version_3();
        }
        // Raised across 3.0, by the value or as `ExifVersion` itself.
        if !is_v3(before) && self.is_version_3() {
            self.remap_altitude_ref(|_| true);
            // All but the value just set, which is the caller's.
            let set = (home(tag), tag);
            self.transcode_legacy_text(|kind, text, duplicate| duplicate || (kind, text) != set);
        }
        Ok(previous.map(Entry::into_value))
    }

    /// `value` converted for `tag`, in a model of context `cx`, and checked
    /// against the tag table, as [`Exif::set`] stores it: an edit setting
    /// several tags checks them all first, so a failure changes nothing.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidValue`] if the value does not fit the tag.
    pub(crate) fn checked(cx: Context, tag: Tag, value: impl Encode) -> Result<Value> {
        let invalid = |error| Error::InvalidValue { tag, error };
        let value = value.encode(tag, cx).map_err(invalid)?;
        if let Some(info) = tag.info() {
            info.check(&value).map_err(invalid)?;
        }
        Ok(value)
    }

    /// Raises the model to Exif 3.0, as [`Exif::set`] does for a value only
    /// 3.0 can express: the Exif IFD declares 3.0 or higher, and if that
    /// crosses 3.0, every `GPSAltitudeRef` and `UNICODE` text written before
    /// it is rewritten to keep its meaning.
    pub(crate) fn raise_to_version_3(&mut self) {
        let before = self.exif_version();
        self.require_version_3();
        if !is_v3(before) {
            self.remap_altitude_ref(|_| true);
            self.transcode_legacy_text(|_, _, _| true);
        }
    }

    /// Whether the main image's version ([`Exif::exif_version`]) is Exif
    /// 3.0 or later.
    pub(crate) fn is_version_3(&self) -> bool {
        is_v3(self.exif_version())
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
            .ifd(IfdKind::EXIF)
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

    /// Rewrites `GPSAltitudeRef` from its meaning before Exif 3.0 to its
    /// meaning since, in IFD0's GPS IFD and in that of every set that follows
    /// IFD0's version ([`Exif::follows_main`]), where `legacy` says, for the
    /// set's owner, that its reference was written before 3.0: 0 (above sea
    /// level) becomes 2 and 1 (below) becomes 3, in the same type. Called when
    /// the model's version is raised across 3.0, which redefined 0 and 1 as
    /// ellipsoidal height. Other values are left alone. A `GPSAltitude`
    /// without a reference, above sea level before 3.0 (the reference
    /// defaults to 0), gets the reference 2, as BYTE.
    fn remap_altitude_ref(&mut self, legacy: impl Fn(Owner) -> bool) {
        let following = self.following_main();
        for gps in self.ifds.iter_mut().filter(|ifd| {
            matches!(ifd.kind, IfdKind::Gps(owner) if following.binary_search(&owner).is_ok() && legacy(owner))
        }) {
            Self::remap_altitude_ref_in(gps);
        }
    }

    /// [`Exif::remap_altitude_ref`] in one GPS IFD.
    fn remap_altitude_ref_in(gps: &mut Ifd) {
        Self::raise_gps_version_in(gps);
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

    /// Raises a GPS IFD's `GPSVersionID` below 2.4.0.0 to 2.4.0.0: the
    /// version that gives `GPSAltitudeRef` its Exif 3.0 meaning, 0 and 1
    /// ellipsoidal height (CIPA DC-008-2026, 4.6.7.1.1). Called where its
    /// references take that meaning. A missing or malformed one is left
    /// alone.
    pub(crate) fn raise_gps_version_in(gps: &mut Ifd) {
        const V2_4: [u8; 4] = [2, 4, 0, 0];
        if let Some(entry) = gps
            .entries
            .iter_mut()
            .find(|entry| entry.tag == Tag::GPS_VERSION_ID)
            && let Value::Byte(bytes) | Value::Undefined(bytes) = &entry.value
            && bytes.len() == 4
            && bytes.as_slice() < V2_4.as_slice()
        {
            entry.value = Value::Byte(V2_4.to_vec());
        }
    }

    /// Rewrites encoded text (`UserComment` and the GPS text tags, in the
    /// owner, the Exif IFD and the GPS IFD of IFD0's set and of every set
    /// that follows IFD0's version ([`Exif::follows_main`]), duplicates
    /// included) that has the `UNICODE` code and was written before Exif 3.0,
    /// from UTF-16 to UTF-8, as 3.0 defines it, or to the `ASCII` code for
    /// ASCII text, as [`EncodedText::new`] encodes it. Called when the model's
    /// version is raised across 3.0. `legacy` says, for an entry's IFD and tag
    /// and whether it is a duplicate, whether it was written before 3.0. Text
    /// that does not decode whole stays as it is.
    ///
    /// [`EncodedText::new`]: crate::value::EncodedText::new
    fn transcode_legacy_text(&mut self, mut legacy: impl FnMut(IfdKind, Tag, bool) -> bool) {
        let order = self.byte_order;
        let following = self.following_main();
        for ifd in self.ifds.iter_mut().filter(|ifd| {
            let owner = ifd.kind.owner();
            following.binary_search(&owner).is_ok()
                && (ifd.kind == owner.kind()
                    || matches!(ifd.kind, IfdKind::Exif(_) | IfdKind::Gps(_)))
        }) {
            let kind = ifd.kind;
            let entries = ifd.entries.iter_mut().map(|entry| (entry, false));
            let duplicates = ifd.duplicates.iter_mut().map(|entry| (entry, true));
            for (entry, duplicate) in entries.chain(duplicates) {
                // BYTE text too, keeping its type (see `Layout::of`).
                if crate::tag::Layout::of(entry.tag, entry.value.ty())
                    != Some(crate::tag::Layout::Text)
                    || !legacy(kind, entry.tag, duplicate)
                {
                    continue;
                }
                if let Value::Undefined(bytes) | Value::Byte(bytes) = &mut entry.value
                    && let Some(utf8) = crate::value::utf16_text_as_utf8(bytes, order)
                {
                    *bytes = utf8;
                }
            }
        }
    }

    /// Keeps only the entries for which `keep` returns `true`, in every IFD.
    ///
    /// Returns how many were removed. `keep` gets the IFD each entry is in.
    ///
    /// The offsets and lengths of image data (`StripOffsets`, `TileByteCounts`,
    /// the thumbnail's `JPEGInterchangeFormat` and the like) are kept without
    /// asking `keep`: without them the image cannot be found. Remove one with
    /// [`Ifd::remove`], or the thumbnail with [`strip`]. Emptied IFDs stay.
    ///
    /// `keep` is asked about every copy of a tag an IFD repeats, so a
    /// duplicate whose tag passes stays, though the writer never writes it.
    /// [`Exif::remove_unwritable`] removes such entries.
    ///
    /// ```
    /// use exifkit::tag::{Category, Orientation, Tag};
    /// use exifkit::{Exif, tag};
    ///
    /// let mut exif = Exif::new();
    /// exif.set(tag::MAKE, "Canon")?;
    /// exif.set(tag::ARTIST, "Jane Doe")?;
    /// exif.set(tag::ORIENTATION, Orientation::Normal)?;
    ///
    /// // Keep only what the image needs to be shown.
    /// let removed = exif.retain(|_, entry| {
    ///     matches!(entry.tag().category(), Some(Category::Layout | Category::Image))
    /// });
    /// assert_eq!(removed, 2);
    /// assert!(exif.entry(Tag::ORIENTATION).is_some());
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    ///
    /// [`strip`]: Self::strip
    pub fn retain(&mut self, mut keep: impl FnMut(IfdKind, &Entry) -> bool) -> usize {
        self.ifds
            .iter_mut()
            .map(|ifd| {
                let kind = ifd.kind;
                ifd.retain(|entry| entry.tag.is_data_reference() || keep(kind, entry))
            })
            .sum()
    }

    /// Removes the entries the writer cannot write, and returns how many went.
    ///
    /// Those are:
    ///
    /// - every duplicate ([`Ifd::duplicates`]): a TIFF IFD holds each tag once;
    /// - every entry of unknown type ([`Value::Unknown`]): its size, and so
    ///   its data, is unknown;
    /// - every data reference (strips, tiles, an unextracted thumbnail) whose
    ///   data runs past the end of the block the model was read from: its
    ///   offsets would point at other bytes.
    ///
    /// A model read from a file holds what the file holds, these included, and
    /// the writer leaves them out. Once they are removed, the model is what
    /// [`ExifWriter::write`] writes into that file: reading the result back
    /// gives an equal model, unless the writer drops the MakerNote
    /// ([`MakerNotePolicy::Drop`]). So comparing it with the model as read
    /// tells whether writing changes the metadata. [`Exif::retain`] and
    /// [`Exif::strip`] keep what they are not asked to remove, written or not.
    ///
    /// A model built in code or deserialized was read from no block, so its
    /// data references are not checked; [`ExifWriter::source`] gives the
    /// block a writer copies image data from.
    ///
    /// Writing frees the data a removed reference alone pointed at, as for
    /// any removed reference, with [`ExifWriter::preserve_unreferenced`] on
    /// or off.
    ///
    /// [`ExifWriter::write`]: crate::ExifWriter::write
    /// [`ExifWriter::source`]: crate::ExifWriter::source
    /// [`ExifWriter::preserve_unreferenced`]: crate::ExifWriter::preserve_unreferenced
    /// [`MakerNotePolicy::Drop`]: crate::MakerNotePolicy::Drop
    pub fn remove_unwritable(&mut self) -> usize {
        let source_len = self.source_len();
        let mut removed = 0;
        for ifd in &mut self.ifds {
            removed += ifd.duplicates.len();
            ifd.duplicates.clear();
            let unwritable: Vec<Tag> = unwritable(ifd, source_len).collect();
            removed += ifd.retain(|entry| !unwritable.contains(&entry.tag));
        }
        removed
    }

    /// Whether [`Exif::remove_unwritable`] would remove anything.
    ///
    /// On a model as read, it tells whether writing would leave anything
    /// out, without cloning the model to call [`Exif::remove_unwritable`] on.
    /// A file exifkit wrote holds nothing unwritable, so on one read back it
    /// is `false`.
    #[must_use]
    pub fn has_unwritable(&self) -> bool {
        let source_len = self.source_len();
        self.ifds
            .iter()
            .any(|ifd| !ifd.duplicates.is_empty() || unwritable(ifd, source_len).next().is_some())
    }

    /// The length of the block the model was read from, which its data
    /// references must stay within; `None` for a model read from none.
    fn source_len(&self) -> Option<u64> {
        self.layout.as_ref().map(|layout| u64::from(layout.len))
    }

    /// Copies the entries of `other` that `keep` accepts into this model.
    ///
    /// Entries with the same tag are replaced. Returns how many entries were
    /// copied.
    ///
    /// IFD0 and the Exif IFD take the same tags. A known tag goes in the IFD
    /// the spec places it in, whichever of the two `other` had it in, as
    /// [`set`] puts it, and the target's copy in the other of the two
    /// (misplaced) goes: [`get`] returns the copied value.
    ///
    /// How to show the image ([`Category::Image`]: orientation, color profile
    /// and space, resolution) only fills gaps: a re-encoder that rotated the
    /// pixels or converted their colors wrote its own values, and they stay. A
    /// gap is a tag the target lacks where the spec places it, where [`get`]
    /// reads it; a misplaced copy, which `get` does not read, is replaced.
    ///
    /// This carries metadata onto a file whose image data is new, such as a
    /// re-encoded image: read the new file, merge the old one's metadata into
    /// it, and write it back. What belongs to the file holding the pixels is
    /// never copied, whatever `keep` returns, so the new file stays
    /// readable:
    ///
    /// - only IFD0 and the Exif, GPS and Interoperability IFDs are copied
    ///   (IFD1 and later IFDs are other images);
    /// - [`Category::Layout`] tags, and tags the writer computes, belong to the
    ///   file;
    /// - the MakerNote, whose internal offsets point into its own file;
    /// - unknown tags in IFD0, which may describe how the pixels are stored.
    ///
    /// The thumbnail is not copied either.
    ///
    /// A higher `ExifVersion` is copied, as UNDEFINED four digits; a lower one
    /// is not. Each model's version is its main image's (the Exif IFD's, else
    /// IFD0's). A `GPSAltitudeRef` of 0 or 1 written before Exif 3.0, the
    /// target's or a copied one, becomes 2 or 3 if the result declares 3.0 or
    /// higher: 3.0 redefined 0 and 1 as ellipsoidal height. A copied
    /// `GPSAltitude` whose donor has no reference gets the donor's default
    /// written out, so its datum stays the donor's. A copied value only Exif
    /// 3.0 can hold raises the result to 3.0, as [`set`] does: UTF-8 text, a
    /// 3.0 tag, and a 3.0 donor's ellipsoidal altitude (reference 0 or 1, or
    /// none). Encoded text with the `UNICODE` prefix is UTF-8 from a donor at
    /// 3.0 or higher and UTF-16 from one below ([`UnicodeForm`]); in a result
    /// at 3.0 or higher, UTF-16 text, the target's from before 3.0 or a copied
    /// one from a donor below 3.0, is rewritten as UTF-8, as [`set`] does when
    /// it raises the version. So is a 3.0 donor's text that is not UTF-8 (read
    /// as UTF-16) when the byte orders differ, rather than swapped, which
    /// raises the result to 3.0 too.
    ///
    /// A re-encoder often writes no Exif at all, so the new file may have
    /// none: start from an empty model then.
    ///
    /// ```no_run
    /// # fn main() -> exifkit::Result<()> {
    /// use exifkit::{Error, Exif, ExifReader, ExifWriter};
    ///
    /// let original = std::fs::read("original.jpg")?;
    /// let reencoded = std::fs::read("reencoded.jpg")?;
    /// let (source, _) = ExifReader::new().read(&original)?;
    /// let mut exif = match ExifReader::new().read(&reencoded) {
    ///     Ok((exif, _)) => exif,
    ///     Err(Error::NoExif) => Exif::new(),
    ///     Err(e) => return Err(e),
    /// };
    /// exif.merge(&source, |_, _| true);
    /// let out = ExifWriter::new().write(&exif, &reencoded)?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`set`]: Self::set
    /// [`get`]: Self::get
    /// [`Category::Image`]: crate::tag::Category::Image
    /// [`Category::Layout`]: crate::tag::Category::Layout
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
                IfdKind::Primary | IfdKind::EXIF | IfdKind::GPS | IfdKind::INTEROP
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
                value.reorder(entry.tag, other.byte_order, self.byte_order, donor_unicode);
                let to = Self::merge_target(kind, entry.tag);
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
                        to == IfdKind::GPS && entry.tag == Tag::GPS_ALTITUDE_REF;
                    altitude_from_donor |= to == IfdKind::GPS && entry.tag == Tag::GPS_ALTITUDE;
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
            altitude_ref_from_donor = self.merge_insert(IfdKind::GPS, implicit);
        }
        // A 3.0 donor's reference of 0 or 1 means ellipsoidal height, which
        // only 3.0 can say: the result declares it, as for copied UTF-8.
        if altitude_ref_from_donor
            && other.is_version_3()
            && matches!(other.gps().altitude_ref(), Ok(0 | 1))
        {
            version_3 = true;
        }
        if version_3 {
            self.require_version_3();
        }
        // A reference written before 3.0 in a 3.0 result means sea level:
        // IFD0's was written under the donor's version if copied, else the
        // target's; another set's, under the target's.
        if self.is_version_3() {
            let written_under = if altitude_ref_from_donor {
                other.exif_version()
            } else {
                before
            };
            self.remap_altitude_ref(|owner| {
                !is_v3(if owner == Owner::Primary {
                    written_under
                } else {
                    before
                })
            });
        }
        // Text written before 3.0, the target's or a copied one, becomes
        // UTF-8 in a 3.0 result. A copy replaced the target's duplicates.
        if self.is_version_3() {
            let donor_legacy = !other.is_version_3();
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

    /// Copies the donor's `ExifVersion` for [`merge`], if `keep` takes it and
    /// it is higher: the main image's of each ([`Exif::exif_version`]), so one
    /// misplaced in IFD0 beside the Exif IFD's does not count. It goes in as
    /// the spec writes it, UNDEFINED four digits, where the target declares its
    /// own. Returns whether it was copied.
    ///
    /// [`merge`]: Self::merge
    fn merge_version(
        &mut self,
        other: &Self,
        keep: &mut impl FnMut(IfdKind, &Entry) -> bool,
    ) -> bool {
        let Some((kind, entry)) = [IfdKind::EXIF, IfdKind::Primary]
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
        let to = Self::merge_target(kind, Tag::EXIF_VERSION);
        let copy = Entry::new(Tag::EXIF_VERSION, Value::Undefined(digits.to_vec()));
        self.merge_insert(to, copy)
    }

    /// Inserts a copy [`merge`] made into the IFD `to`, and removes the
    /// target's own value: its duplicates of the tag in `to`, and the tag in
    /// the other of IFD0 and the Exif IFD, which take the same tags, so lookups
    /// see the copy. Returns whether it was inserted.
    ///
    /// [`merge`]: Self::merge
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

    /// Whether [`merge`] may copy `entry`, from the donor's IFD `kind`, into
    /// this model: never what belongs to the file holding the pixels.
    /// `ExifVersion` is decided apart, by [`merge_version`].
    ///
    /// [`merge`]: Self::merge
    /// [`merge_version`]: Self::merge_version
    fn mergeable(&self, kind: IfdKind, entry: &Entry) -> bool {
        use crate::tag::{Category, Role};

        match entry.tag.info() {
            Some(info) if info.role() != Role::Value => false,
            Some(info) => match info.category() {
                Category::Layout => false,
                // How to show the image is the target's, if it says where
                // the spec places it, as `get` reads it.
                Category::Image => self.entry(entry.tag).is_none(),
                _ => true,
            },
            None => kind != IfdKind::Primary,
        }
    }

    /// The IFD [`merge`] puts a copy of `tag`, from the donor's IFD `kind`, in.
    /// IFD0 and the Exif IFD take the same tags: a known tag of either goes in
    /// the one the spec places it in, where [`get`] reads it and the version
    /// guard reads `ExifVersion`. Any other goes where the donor had it.
    ///
    /// [`merge`]: Self::merge
    /// [`get`]: Self::get
    fn merge_target(kind: IfdKind, tag: Tag) -> IfdKind {
        let home = home(tag);
        if tag.info().is_some()
            && PRIMARY_AND_EXIF.contains(&kind)
            && PRIMARY_AND_EXIF.contains(&home)
        {
            home
        } else {
            kind
        }
    }

    /// The version the main image declares: the Exif IFD's `ExifVersion`,
    /// else IFD0's (not IFD1's, a SubIFD's or a later page's). `None` if
    /// neither has one, or it is not four ASCII digits.
    pub(crate) fn exif_version(&self) -> Option<Version> {
        self.version_in(Owner::Primary)
    }

    /// Whether `owner`'s set follows IFD0's version: IFD0's own, and any
    /// other that declares none of its own. Its values are read as IFD0's
    /// version says ([`Exif::context_in`]), so raising IFD0's across 3.0
    /// rewrites them as it does IFD0's; a set with its own version keeps it.
    fn follows_main(&self, owner: Owner) -> bool {
        owner == Owner::Primary || self.version_in(owner).is_none()
    }

    /// The owners of the model's sets that follow IFD0's version, IFD0's
    /// own included, sorted (for `binary_search`).
    fn following_main(&self) -> Vec<Owner> {
        let mut owners: Vec<Owner> = self.ifds.iter().map(|ifd| ifd.kind.owner()).collect();
        owners.sort_unstable();
        owners.dedup();
        owners.retain(|&owner| self.follows_main(owner));
        owners
    }

    /// The version `owner`'s set declares: its Exif IFD's `ExifVersion`,
    /// else the owner's own. `None` if neither has one, or it is not four
    /// ASCII digits.
    fn version_in(&self, owner: Owner) -> Option<Version> {
        let entry = [IfdKind::Exif(owner), owner.kind()]
            .into_iter()
            .find_map(|kind| self.ifd(kind)?.entry(Tag::EXIF_VERSION))?;
        version_of(entry.value())
    }

    /// Sets or removes the IFD1 JPEG thumbnail.
    ///
    /// Setting one creates IFD1 if it is missing, since the thumbnail is
    /// referenced from there; removing one leaves IFD1 and its other tags
    /// alone.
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

#[cfg(test)]
mod tests;

#[cfg(test)]
#[cfg(feature = "serde")]
mod serde_tests;
