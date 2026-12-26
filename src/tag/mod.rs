//! Tags: their identity, typed keys, the tag table and enum values.
//!
//! [`Tag`] has a constant for every tag of Exif 3.1, TIFF 6.0 and DNG, and
//! [`Tag::info`] describes it: name, IFD, field types and count. Enumerated
//! tags such as `Orientation` have a typed value, like [`Orientation`].
//!
//! This module also has a typed key, a [`TagOf`], for every tag but the
//! pointers, named as the tag's constant: [`tag::ORIENTATION`] is the
//! [`Tag::ORIENTATION`] whose value reads and writes as an [`Orientation`].
//! [`Exif::get`] and [`Exif::set`] take one.
//!
//! ```
//! use exifkit::Exif;
//! use exifkit::tag::{self, Orientation};
//!
//! let mut exif = Exif::new();
//! exif.set(tag::ARTIST, "Jane Roe")?;
//! exif.set(tag::ORIENTATION, Orientation::Rotate90)?;
//! assert_eq!(exif.get(tag::ORIENTATION)?, Some(Orientation::Rotate90));
//! # Ok::<(), exifkit::Error>(())
//! ```
//!
//! The table lives in `data/tags.toml`. `cargo xtask codegen` turns it into
//! `generated.rs`, `enums.rs` and `keys.rs`, which are committed and must not
//! be edited.
//!
//! [`tag::ORIENTATION`]: ORIENTATION
//! [`Exif::get`]: crate::Exif::get
//! [`Exif::set`]: crate::Exif::set

#[macro_use]
mod macros;

pub(crate) use self::macros::u16_value;

mod enums;
mod generated;
mod key;
mod keys;

use core::fmt;

pub use self::enums::*;
use self::generated::{NAMES, TAGS};
pub use self::key::TagOf;
pub use self::keys::*;
use crate::ifd::IfdKind;
use crate::tiff::Type;
use crate::value::{Value, ValueError};

/// A tag id space: the main IFDs, the GPS IFD or the Interoperability IFD.
///
/// IFD0, IFD1, the Exif IFD and SubIFDs share one id space ([`Main`]). The GPS
/// and Interoperability IFDs reuse low ids, so each needs its own.
///
/// [`Main`]: Namespace::Main
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Namespace {
    /// Tags of IFD0, IFD1, the Exif IFD and SubIFDs.
    Main,
    /// Tags of the GPS IFD, whose ids overlap those of [`Main`].
    ///
    /// [`Main`]: Self::Main
    Gps,
    /// Tags of the Interoperability IFD.
    Interop,
}

/// A tag: an id within a [`Namespace`], with a constant for every known tag.
///
/// Known tags are available as associated constants, such as
/// [`Tag::ORIENTATION`]. Unknown tags are just as valid: build them with
/// [`Tag::new`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Tag {
    ns: Namespace,
    id: u16,
}

impl Tag {
    /// Creates a tag from its namespace and id.
    #[must_use]
    pub const fn new(ns: Namespace, id: u16) -> Self {
        Self { ns, id }
    }

    /// Returns the namespace the tag's id belongs to.
    #[must_use]
    pub const fn namespace(self) -> Namespace {
        self.ns
    }

    /// Returns the tag's numeric id within its namespace.
    #[must_use]
    pub const fn id(self) -> u16 {
        self.id
    }

    /// Returns the table entry for this tag, or `None` if it is unknown.
    #[must_use]
    pub fn info(self) -> Option<&'static TagInfo> {
        TAGS.binary_search_by_key(&self, |info| info.tag())
            .ok()
            .and_then(|i| TAGS.get(i))
    }

    /// Returns the spec name, such as `"DateTimeDigitized"`.
    #[must_use]
    pub fn name(self) -> Option<&'static str> {
        self.info().map(|info| info.name())
    }

    /// Returns what the tag is about, or `None` if it is unknown.
    #[must_use]
    pub fn category(self) -> Option<Category> {
        self.info().map(|info| info.category())
    }

    /// Whether the tag holds the offset or length of strips, tiles or a JPEG.
    ///
    /// These are `StripOffsets`, `TileByteCounts`, `JPEGInterchangeFormat`
    /// and the like. The writer keeps them consistent with the data it
    /// copies, and [`Exif::retain`] keeps them.
    ///
    /// [`Exif::retain`]: crate::Exif::retain
    #[must_use]
    pub fn is_data_reference(self) -> bool {
        self.info()
            .is_some_and(|info| info.role().is_data_reference())
    }

    /// Whether this is one of the JPEG thumbnail references:
    /// `JPEGInterchangeFormat` or `JPEGInterchangeFormatLength`.
    pub(crate) fn is_thumbnail_reference(self) -> bool {
        matches!(
            self,
            Self::JPEG_INTERCHANGE_FORMAT | Self::JPEG_INTERCHANGE_FORMAT_LENGTH
        )
    }

    /// The kind of IFD this tag points to, if it is an IFD pointer: an
    /// Exif, GPS or Interoperability IFD (in IFD0's set; a reader moves it
    /// to the pointer's with [`IfdKind::in_set_of`]), or a SubIFD.
    pub(crate) fn pointer_target(self) -> Option<IfdKind> {
        match self.info()?.role() {
            Role::Pointer(target) => Some(target),
            _ => None,
        }
    }

    /// Looks a tag up by its spec name or its ExifTool alias.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        NAMES
            .binary_search_by_key(&name, |&(n, _)| n)
            .ok()
            .and_then(|i| NAMES.get(i))
            .and_then(|&(_, index)| TAGS.get(usize::from(index)))
            .map(|info| info.tag())
    }

    /// Returns every known tag, ordered by namespace and id.
    pub fn all() -> impl ExactSizeIterator<Item = &'static TagInfo> {
        TAGS.iter()
    }
}

impl fmt::Debug for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(name) => write!(f, "{name}"),
            None => write!(f, "{:?}(0x{:04X})", self.ns, self.id),
        }
    }
}

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// Parses a tag by its spec name or its ExifTool alias, as
/// [`Tag::from_name`] does.
impl core::str::FromStr for Tag {
    type Err = UnknownTag;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::from_name(name).ok_or(UnknownTag)
    }
}

/// The error of parsing a [`Tag`] from a name the tag table does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnknownTag;

impl fmt::Display for UnknownTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown tag name")
    }
}

impl core::error::Error for UnknownTag {}

/// How many values a tag holds: any number, a fixed number, or one of a set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Count {
    /// Any number of values: every count, zero included, is allowed.
    Any,
    /// Exactly this many values, such as 1 for `Orientation`.
    Fixed(u32),
    /// One of these counts, such as 2, 3 or 4 for `SubjectArea`.
    OneOf(&'static [u32]),
}

impl Count {
    /// Returns whether `count` is allowed.
    #[must_use]
    pub fn allows(self, count: u32) -> bool {
        match self {
            Self::Any => true,
            Self::Fixed(n) => n == count,
            Self::OneOf(ns) => ns.contains(&count),
        }
    }
}

/// What the writer does with a tag: write it as is, or compute it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Role {
    /// An ordinary value, written as the model holds it.
    Value,
    /// The offset of a child IFD. Computed by the writer.
    Pointer(IfdKind),
    /// The offset of image or thumbnail data. Computed by the writer.
    DataOffset,
    /// The length of image or thumbnail data. Computed by the writer.
    DataLength,
    /// The vendor MakerNote blob, placed as [`MakerNotePolicy`] says.
    ///
    /// [`MakerNotePolicy`]: crate::MakerNotePolicy
    MakerNote,
    /// Another value the writer computes, such as `OffsetSchema`.
    Computed,
}

impl Role {
    /// Whether the tag holds the offset or length of image data.
    ///
    /// The data is strips, tiles or the thumbnail; the writer keeps these tags
    /// consistent with the data it copies.
    #[must_use]
    pub const fn is_data_reference(self) -> bool {
        matches!(self, Self::DataOffset | Self::DataLength)
    }
}

/// Which document defines a tag: TIFF, TIFF/EP, Exif, DNG and so on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Origin {
    /// TIFF 6.0 or its technical notes.
    Tiff,
    /// TIFF/EP (ISO 12234-2): TIFF for electronic still photography.
    TiffEp,
    /// CIPA DC-008 (Exif): the Exchangeable image file format.
    Exif,
    /// Adobe DNG: the Digital Negative raw image format.
    Dng,
    /// Adobe, outside DNG (for example XMP in TIFF).
    Adobe,
    /// Microsoft (Windows Photo tags, `OffsetSchema`, `Padding`).
    Microsoft,
    /// Any other source, such as `InteroperabilityVersion`'s.
    Other,
}

/// What a tag is about: the groups a caller keeps or removes together.
///
/// The tag table records it. A redacted field takes its whole group with it, or
/// the rest of the group could rebuild it.
///
/// [`Exif::strip`] removes categories by name; with [`Exif::retain`] any other
/// combination is a filter. Unknown tags have no category.
///
/// [`Exif::strip`]: crate::Exif::strip
/// [`Exif::retain`]: crate::Exif::retain
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Category {
    /// How this file stores the pixels, the thumbnail's data included.
    ///
    /// Size, samples, compression, strips and tiles, palette, YCbCr layout.
    /// Re-encoding the image changes them, so they belong to the file, not the
    /// photo.
    Layout,
    /// How to show the pixels, whatever their encoding.
    ///
    /// Orientation, resolution, color space and profile, white point, gamma.
    Image,
    /// How the photo was taken, and the image's unique id.
    ///
    /// Exposure, focus, flash, scene, sensor and the conditions at the time
    /// (temperature, depth and so on).
    Capture,
    /// What made or edited the image: the camera, lens and software.
    ///
    /// Camera and lens make, model and serial numbers, firmware, the software
    /// that wrote it and the host computer.
    Device,
    /// When the image was taken, digitized and last changed.
    ///
    /// `DateTime`, `DateTimeOriginal`, `DateTimeDigitized` and their time zones
    /// and fractions of a second. GPS time is [`Location`], as part of the GPS
    /// fix.
    ///
    /// [`Location`]: Self::Location
    Time,
    /// Where: every GPS tag, the GPS date and time included.
    Location,
    /// Who: the artist, author, photographer, editor and camera owner.
    Person,
    /// The copyright notice and the opt-out from machine learning.
    Rights,
    /// What people wrote about the image.
    ///
    /// Titles, descriptions, comments, keywords, ratings, the document name and
    /// a related sound file.
    Description,
    /// Metadata in another format, carried in a TIFF tag.
    ///
    /// XMP, IPTC and Photoshop image resources.
    Embedded,
    /// The vendor's MakerNote: camera-specific data in its own format.
    Vendor,
    /// What holds the rest together: IFD pointers, version tags, padding.
    ///
    /// Also the interoperability IFD and `OffsetSchema`.
    Structure,
}

/// The structure of UNDEFINED data that holds numbers in the block's byte
/// order, so a change of byte order can convert them. See
/// `data/tags.toml` for what each covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    /// Every two bytes are one SHORT or UCS-2 unit.
    Shorts,
    /// A SHORT count n, then exactly n pairs of SHORTs:
    /// `LearningOptOutIn`.
    CountedPairs,
    /// Two SHORTs (columns, rows), the column names (NUL-terminated
    /// ASCII), then columns × rows rationals: `OECF`,
    /// `SpatialFrequencyResponse`.
    Table,
    /// Two SHORTs (the repeat), then one byte per filter: `CFAPattern`.
    Cfa,
    /// Seven rationals, a SHORT count of sequences, and per sequence a
    /// SHORT count and as many rationals:
    /// `SourceExposureTimesOfCompositeImage`.
    ExposureTimes,
    /// An 8-byte character code, then the text: UCS-2 units if the code is
    /// `UNICODE` (with a NUL or, as some writers do, a space after it) in a
    /// model before Exif 3.0, which made it UTF-8 (see [`UnicodeForm`]).
    ///
    /// [`UnicodeForm`]: crate::value::UnicodeForm
    Text,
}

/// How a tag is to be handled when software edits the image.
///
/// Its rank in Exif Annex H (Tables 63-67), which the spec gives as guidance.
///
/// [`Exif::prepare_for_metadata_edit`] and [`Exif::prepare_for_image_edit`]
/// apply it. Tags Annex H does not list (TIFF tags outside Exif, DNG, vendor
/// and unknown tags) have none.
///
/// [`Exif::prepare_for_metadata_edit`]: crate::Exif::prepare_for_metadata_edit
/// [`Exif::prepare_for_image_edit`]: crate::Exif::prepare_for_image_edit
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Rank {
    /// Update 0: updated when the image structure changes.
    ///
    /// Covers the size, the color space and the time of the last edit.
    Update0,
    /// Update 1: may be updated whether or not the image changes.
    ///
    /// Covers descriptions, copyright, the editor and editing software.
    Update1,
    /// Freeze 0: never deleted or updated (`ImageUniqueID`).
    Freeze0,
    /// Freeze 1: deleted only in special cases.
    ///
    /// Special cases include protecting a person's safety or privacy. Covers
    /// capture settings, make and model.
    Freeze1,
    /// Freeze 2: corrected if wrong, added if empty, deleted in special cases.
    ///
    /// Covers the capture time, location, lens and owner.
    Freeze2,
}

/// What a tag's numbers are in, so they can be shown with their unit.
///
/// As [`Entry`]'s `Display` does: `ExposureTime: 1/250 s`.
///
/// Units a reference tag picks (`GPSSpeedRef`, `ResolutionUnit`, …) are not
/// recorded: the value alone cannot be read without its reference.
///
/// [`Entry`]: crate::ifd::Entry
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Unit {
    /// Seconds, shown as a fraction below a quarter second: `1/250 s`.
    Seconds,
    /// An f-number, the focal length over the aperture: `f/7.1`.
    FNumber,
    /// Millimeters, as for `FocalLength`: `50 mm`.
    Millimeters,
    /// Meters, as for `SubjectDistance` and `GPSAltitude`: `12.5 m`.
    Meters,
    /// Exposure values (APEX), signed: `+0.7 EV`.
    Ev,
    /// Degrees of angle, as for `CameraElevationAngle`: `90°`.
    Degrees,
    /// Degrees Celsius, as for `Temperature`: `21.5 °C`.
    Celsius,
    /// Percent, as for `Humidity`: `40 %`.
    Percent,
    /// Hectopascals, as for `Pressure`: `1013 hPa`.
    Hectopascals,
    /// Milligals, as for `Acceleration`: `980 mGal`.
    Milligals,
    /// `LensSpecification`'s focal lengths and f-numbers: `24-70 mm f/2.8`.
    ///
    /// Four rationals: the focal lengths, then the f-numbers.
    Lens,
    /// An APEX time value, shown as the exposure time it stands for: `1/250 s`.
    ///
    /// See [`apex::exposure_time`].
    ///
    /// [`apex::exposure_time`]: crate::value::apex::exposure_time
    ApexShutterSpeed,
    /// An APEX aperture value, shown as the f-number it stands for: `f/7.1`.
    ///
    /// See [`apex::f_number`].
    ///
    /// [`apex::f_number`]: crate::value::apex::f_number
    ApexAperture,
}

/// An Exif version, such as 2.32 or 3.0, as the tag table records it.
///
/// The minor version is in hundredths, as `ExifVersion`'s last two digits
/// write it: 2.32 is `{ major: 2, minor: 32 }`, 2.3 is `{ major: 2, minor:
/// 30 }` and 3.1 is `{ major: 3, minor: 10 }`, so versions order as
/// decimals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    /// Major version: 2 in 2.32, 3 in 3.0.
    pub major: u8,
    /// Minor version, in hundredths from 0 to 99: 2.3 has 30.
    pub minor: u8,
}

impl Version {
    /// Creates a version from its major and minor numbers.
    ///
    /// `minor` is in hundredths, from 0 to 99 (`Version::new(2, 30)` is 2.3).
    #[must_use]
    pub const fn new(major: u8, minor: u8) -> Self {
        Self { major, minor }
    }

    /// Parses `ExifVersion`'s four ASCII digits: `"0232"` is 2.32, `"0300"`
    /// is 3.0 and `"0310"` is 3.1. Bytes past the fourth are ignored.
    pub(crate) fn from_digits(bytes: &[u8]) -> Option<Self> {
        let &[a, b, c, d, ..] = bytes else {
            return None;
        };
        let digit = |x: u8| x.is_ascii_digit().then(|| x - b'0');
        Some(Self::new(
            digit(a)? * 10 + digit(b)?,
            digit(c)? * 10 + digit(d)?,
        ))
    }

    /// `ExifVersion`'s four ASCII digits for this version: 3.1 is `"0310"`.
    /// `None` if the major or minor version is over 99.
    pub(crate) const fn digits(self) -> Option<[u8; 4]> {
        if self.major > 99 || self.minor > 99 {
            return None;
        }
        Some([
            b'0' + self.major / 10,
            b'0' + self.major % 10,
            b'0' + self.minor / 10,
            b'0' + self.minor % 10,
        ])
    }
}

/// The version as a decimal: `2.3`, `2.32`, `3.0`, `3.1`. A minor of 100
/// or more, which is out of range, is written as it is after the point.
impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { major, minor } = *self;
        if minor >= 100 {
            write!(f, "{major}.{minor}")
        } else if minor % 10 == 0 {
            write!(f, "{major}.{}", minor / 10)
        } else {
            write!(f, "{major}.{minor:02}")
        }
    }
}

/// Whether a string tag holds ASCII, UTF-8 or either, as the spec allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StringKind {
    /// ASCII only: the tag allows no UTF-8 type.
    Ascii,
    /// ASCII or, since Exif 3.0, UTF-8.
    AsciiOrUtf8,
    /// UTF-8 only: the tag allows no ASCII type.
    Utf8,
}

/// Static description of a known tag, as the tag table records it.
///
/// Its name, IFD, types, count, role and what it is about. [`Tag::info`] looks
/// one up; [`Tag::all`] lists them.
#[derive(Debug, Clone, Copy)]
pub struct TagInfo {
    tag: Tag,
    name: &'static str,
    alias: Option<&'static str>,
    ifd: IfdKind,
    types: &'static [Type],
    count: Count,
    role: Role,
    origin: Origin,
    since: Option<Version>,
    category: Category,
    personal: bool,
    rank: Option<Rank>,
    unit: Option<Unit>,
    layout: Option<Layout>,
    values: &'static [(u16, &'static str)],
}

impl TagInfo {
    /// Returns the tag this entry describes.
    #[must_use]
    pub const fn tag(&self) -> Tag {
        self.tag
    }

    /// Returns the spec name, such as `"DateTimeDigitized"`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the ExifTool name, when it differs from the spec name.
    #[must_use]
    pub const fn alias(&self) -> Option<&'static str> {
        self.alias
    }

    /// Returns the IFD the tag belongs in.
    #[must_use]
    pub const fn ifd(&self) -> IfdKind {
        self.ifd
    }

    /// Returns the allowed field types, preferred type first.
    #[must_use]
    pub const fn types(&self) -> &'static [Type] {
        self.types
    }

    /// Returns the allowed number of values.
    #[must_use]
    pub const fn count(&self) -> Count {
        self.count
    }

    /// Returns what the writer does with the tag.
    #[must_use]
    pub const fn role(&self) -> Role {
        self.role
    }

    /// Returns the document that defines the tag.
    #[must_use]
    pub const fn origin(&self) -> Origin {
        self.origin
    }

    /// Returns the Exif version that introduced the tag, if 2.3 or later.
    ///
    /// `None` for an older tag, or one whose version is not known.
    #[must_use]
    pub const fn since(&self) -> Option<Version> {
        self.since
    }

    /// Returns what the tag is about.
    #[must_use]
    pub const fn category(&self) -> Category {
        self.category
    }

    /// Whether the tag can identify a person, whatever its category.
    ///
    /// [`Strip::PERSONAL`] removes such tags: serial numbers are
    /// [`Category::Device`] and personal, for example.
    ///
    /// [`Strip::PERSONAL`]: crate::Strip::PERSONAL
    #[must_use]
    pub const fn is_personal(&self) -> bool {
        self.personal
    }

    /// Returns the tag's Annex H post-processing rank, if Annex H lists it.
    #[must_use]
    pub const fn rank(&self) -> Option<Rank> {
        self.rank
    }

    /// The structure of the tag's UNDEFINED data, if it holds numbers in
    /// the block's byte order.
    pub(crate) const fn layout(&self) -> Option<Layout> {
        self.layout
    }

    /// Returns what the tag's numbers are in, if the table records it.
    #[must_use]
    pub const fn unit(&self) -> Option<Unit> {
        self.unit
    }

    /// Returns the named values of a tag that holds an enumeration.
    ///
    /// Each comes with its description; other tags have none.
    pub fn values(&self) -> impl ExactSizeIterator<Item = (u16, &'static str)> + use<> {
        self.values.iter().copied()
    }

    /// Returns the string kind, or `None` if the tag is not a string.
    #[must_use]
    pub fn string_kind(&self) -> Option<StringKind> {
        let ascii = self.types.contains(&Type::Ascii);
        let utf8 = self.types.contains(&Type::Utf8);
        match (ascii, utf8) {
            (true, true) => Some(StringKind::AsciiOrUtf8),
            (true, false) => Some(StringKind::Ascii),
            (false, true) => Some(StringKind::Utf8),
            (false, false) => None,
        }
    }

    /// Returns the description of a named value, if the tag defines it.
    #[must_use]
    pub fn describe(&self, value: u16) -> Option<&'static str> {
        self.values
            .iter()
            .find(|&&(v, _)| v == value)
            .map(|&(_, desc)| desc)
    }

    /// Checks a value against this row of the tag table: an allowed type,
    /// an allowed count and, for enumerations, a defined value.
    pub(crate) fn check(&self, value: &Value) -> Result<(), ValueError> {
        let ty = value.ty();
        if !ty.is_some_and(|ty| self.types().contains(&ty)) {
            return Err(ValueError::WrongType { found: ty });
        }
        let count = u32::try_from(value.count()).unwrap_or(u32::MAX);
        if !self.count().allows(count) {
            return Err(ValueError::CountNotAllowed {
                found: value.count(),
            });
        }
        if self.values().next().is_some() {
            let raw = match value {
                Value::Short(v) => v.first().copied(),
                Value::Byte(v) | Value::Undefined(v) => v.first().copied().map(u16::from),
                _ => None,
            };
            if raw.is_some_and(|raw| self.describe(raw).is_none()) {
                return Err(ValueError::OutOfRange);
            }
        }
        if let Value::Utf8(_) = value
            && value.text().is_none()
        {
            return Err(ValueError::InvalidText);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
