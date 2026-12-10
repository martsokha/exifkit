//! Tag identity, the static tag table, and the typed values of enum tags.
//!
//! [`Tag`] has a constant for every tag of Exif 3.1, TIFF 6.0 and DNG, and
//! [`Tag::info`] describes it: name, IFD, field types and count. Enumerated
//! tags such as `Orientation` have a typed value, like [`Orientation`].
//!
//! The table lives in `data/tags.toml`. `cargo xtask codegen` turns it into
//! `generated.rs` and `enums.rs`, which are committed and must not be edited.

#[macro_use]
mod macros;

mod enums;
mod generated;

use core::fmt;

pub use self::enums::*;
use self::generated::{NAMES, TAGS};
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
    /// Tags of the GPS IFD.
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

    /// Returns the namespace.
    #[must_use]
    pub const fn namespace(self) -> Namespace {
        self.ns
    }

    /// Returns the numeric id.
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

    /// Whether the tag holds the offset or length of image data, which the
    /// writer keeps consistent with the data it copies.
    #[must_use]
    pub(crate) fn is_data_reference(self) -> bool {
        self.info()
            .is_some_and(|info| info.role().is_data_reference())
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
    /// Any number of values.
    Any,
    /// Exactly this many values.
    Fixed(u32),
    /// One of these counts.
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
    /// The vendor MakerNote blob, placed as
    /// [`MakerNotePolicy`](crate::MakerNotePolicy) says.
    MakerNote,
    /// Another value the writer computes, such as `OffsetSchema`.
    Computed,
}

impl Role {
    /// Whether the tag holds the offset or length of image data (strips,
    /// tiles, the thumbnail), which the writer keeps consistent with the
    /// data it copies.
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
    /// TIFF/EP (ISO 12234-2).
    TiffEp,
    /// CIPA DC-008 (Exif).
    Exif,
    /// Adobe DNG.
    Dng,
    /// Adobe, outside DNG (for example XMP in TIFF).
    Adobe,
    /// Microsoft (Windows Photo tags, `OffsetSchema`, `Padding`).
    Microsoft,
    /// Any other source.
    Other,
}

/// What a tag is about, as the tag table records it: the groups a caller
/// keeps or removes together. A redacted field takes its whole group with it,
/// or the rest of the group could rebuild it.
///
/// [`Exif::strip`](crate::Exif::strip) removes categories by name; with
/// [`Exif::retain`](crate::Exif::retain) any other combination is a filter.
/// Unknown tags have no category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Category {
    /// How this file stores the pixels: size, samples, compression, strips
    /// and tiles, palette, YCbCr layout, the thumbnail's data. Re-encoding
    /// the image changes them, so they belong to the file, not the photo.
    Layout,
    /// How to show the pixels, whatever their encoding: orientation,
    /// resolution, color space and profile, white point, gamma.
    Image,
    /// How the photo was taken: exposure, focus, flash, scene, sensor and
    /// the conditions at the time (temperature, depth and so on), and the
    /// image's unique id.
    Capture,
    /// What made or edited the image: camera and lens make, model and serial
    /// numbers, firmware, the software that wrote it and the host computer.
    Device,
    /// When: `DateTime`, `DateTimeOriginal`, `DateTimeDigitized` and their
    /// time zones and fractions of a second. GPS time is
    /// [`Location`](Self::Location), as part of the GPS fix.
    Time,
    /// Where: every GPS tag, the GPS date and time included.
    Location,
    /// Who: the artist, author, photographer, editor and camera owner.
    Person,
    /// The copyright notice and the opt-out from machine learning.
    Rights,
    /// What people wrote about the image: titles, descriptions, comments,
    /// keywords, ratings, the document name and a related sound file.
    Description,
    /// Metadata in another format, carried in a TIFF tag: XMP, IPTC and
    /// Photoshop image resources.
    Embedded,
    /// The vendor's MakerNote.
    Vendor,
    /// What holds the rest together: IFD pointers, version tags, the
    /// interoperability IFD, padding and `OffsetSchema`.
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
    /// model before Exif 3.0, which made it UTF-8 (see
    /// [`UnicodeForm`](crate::value::UnicodeForm)).
    Text,
}

/// How a tag is to be handled when software edits the image: its rank in
/// Exif Annex H (Tables 63-67), which the spec gives as guidance.
///
/// [`Exif::prepare_for_metadata_edit`](crate::Exif::prepare_for_metadata_edit)
/// and [`Exif::prepare_for_image_edit`](crate::Exif::prepare_for_image_edit)
/// apply it.
/// Tags Annex H does not list (TIFF tags outside Exif, DNG, vendor and
/// unknown tags) have none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Rank {
    /// Update 0: updated when the image structure changes (size, color
    /// space, the time of the last edit).
    Update0,
    /// Update 1: may be updated whether or not the image changes
    /// (descriptions, copyright, the editor and editing software).
    Update1,
    /// Freeze 0: never deleted or updated (`ImageUniqueID`).
    Freeze0,
    /// Freeze 1: deleted only in special cases, such as protecting a
    /// person's safety or privacy (capture settings, make and model).
    Freeze1,
    /// Freeze 2: corrected if wrong, added if empty, deleted in special
    /// cases (capture time, location, lens, owner).
    Freeze2,
}

/// What a tag's numbers are in, so they can be shown with their unit
/// ([`Entry`](crate::ifd::Entry)'s `Display`: `ExposureTime: 1/250 s`).
///
/// Units a reference tag picks (`GPSSpeedRef`, `ResolutionUnit`, …) are not
/// recorded: the value alone cannot be read without its reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Unit {
    /// Seconds, shown as a fraction below a quarter second: `1/250 s`.
    Seconds,
    /// An f-number: `f/7.1`.
    FNumber,
    /// Millimeters: `50 mm`.
    Millimeters,
    /// Meters: `12.5 m`.
    Meters,
    /// Exposure values (APEX), signed: `+0.7 EV`.
    Ev,
    /// Degrees of angle: `90°`.
    Degrees,
    /// Degrees Celsius: `21.5 °C`.
    Celsius,
    /// Percent: `40 %`.
    Percent,
    /// Hectopascals: `1013 hPa`.
    Hectopascals,
    /// Milligals: `980 mGal`.
    Milligals,
    /// `LensSpecification`'s four rationals, focal lengths then f-numbers:
    /// `24-70 mm f/2.8`.
    Lens,
    /// An APEX time value, shown as the exposure time it stands for:
    /// `1/250 s`. See [`apex::exposure_time`](crate::value::apex::exposure_time).
    ApexShutterSpeed,
    /// An APEX aperture value, shown as the f-number it stands for:
    /// `f/7.1`. See [`apex::f_number`](crate::value::apex::f_number).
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
    /// Major version.
    pub major: u8,
    /// Minor version, in hundredths from 0 to 99: 2.3 has 30.
    pub minor: u8,
}

impl Version {
    /// Creates a version; `minor` is in hundredths, from 0 to 99
    /// (`Version::new(2, 30)` is 2.3).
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
    /// ASCII only.
    Ascii,
    /// ASCII or, since Exif 3.0, UTF-8.
    AsciiOrUtf8,
    /// UTF-8 only.
    Utf8,
}

/// Static description of a known tag: name, IFD, types, count, role and
/// what it is about. [`Tag::info`] looks one up; [`Tag::all`] lists them.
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
    /// Returns the tag.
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

    /// Returns the Exif version that introduced the tag, when known and 2.3
    /// or later.
    #[must_use]
    pub const fn since(&self) -> Option<Version> {
        self.since
    }

    /// Returns what the tag is about.
    #[must_use]
    pub const fn category(&self) -> Category {
        self.category
    }

    /// Whether the tag can identify a person (removed by
    /// [`Strip::PERSONAL`](crate::Strip::PERSONAL)), whatever its category:
    /// serial numbers are [`Category::Device`] and personal, for example.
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

    /// Returns the named values of a tag that holds an enumeration, with
    /// their descriptions; none for other tags.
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
mod tests {
    use alloc::string::ToString;

    use super::*;

    #[test]
    fn versions_parse_and_compare_as_decimals() {
        let parse = |s: &str| Version::from_digits(s.as_bytes());
        assert_eq!(parse("0232"), Some(Version::new(2, 32)));
        assert_eq!(parse("0230"), Some(Version::new(2, 30)));
        assert_eq!(parse("0300"), Some(Version::new(3, 0)));
        assert_eq!(parse("0310"), Some(Version::new(3, 10)));
        assert_eq!(parse("0310\0"), Some(Version::new(3, 10)));
        assert_eq!(parse("030"), None);
        assert_eq!(parse("03a0"), None);
        assert!(parse("0221") < parse("0230"));
        assert!(parse("0230") < parse("0231"));
        assert!(parse("0232") < parse("0300"));
    }

    #[test]
    fn table_is_sorted_and_unique() {
        assert!(TAGS.windows(2).all(|w| w[0].tag < w[1].tag));
        assert!(NAMES.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn layout_tags_are_layout() {
        // What a re-encode changes: the tags elide (#14) keeps for a TIFF.
        for name in [
            "NewSubfileType",
            "SubfileType",
            "ImageWidth",
            "ImageLength",
            "BitsPerSample",
            "Compression",
            "PhotometricInterpretation",
            "FillOrder",
            "StripOffsets",
            "SamplesPerPixel",
            "RowsPerStrip",
            "StripByteCounts",
            "PlanarConfiguration",
            "Predictor",
            "ColorMap",
            "TileWidth",
            "TileLength",
            "TileOffsets",
            "TileByteCounts",
            "ExtraSamples",
            "SampleFormat",
            "JPEGTables",
            "YCbCrCoefficients",
            "YCbCrSubSampling",
            "YCbCrPositioning",
            "ReferenceBlackWhite",
            "JPEGInterchangeFormat",
            "JPEGInterchangeFormatLength",
        ] {
            let tag = Tag::from_name(name).unwrap_or_else(|| panic!("{name} is not in the table"));
            assert_eq!(tag.category(), Some(Category::Layout), "{name}");
        }
        assert_eq!(Tag::ORIENTATION.category(), Some(Category::Image));
        assert_eq!(Tag::new(Namespace::Main, 0xC000).category(), None);
    }

    #[test]
    fn groups_a_redaction_clears_together() {
        let all = |category: Category| -> alloc::vec::Vec<&str> {
            Tag::all()
                .filter(|info| info.category() == category)
                .map(|info| info.name())
                .collect()
        };
        let time = all(Category::Time);
        for name in [
            "DateTime",
            "DateTimeOriginal",
            "OffsetTimeOriginal",
            "SubSecTimeDigitized",
        ] {
            assert!(time.contains(&name), "{name}");
        }
        let device = all(Category::Device);
        for name in [
            "Make",
            "Model",
            "BodySerialNumber",
            "LensMake",
            "LensModel",
            "LensSerialNumber",
        ] {
            assert!(device.contains(&name), "{name}");
        }
        // GPS time goes with the GPS fix.
        assert_eq!(Tag::GPS_DATE_STAMP.category(), Some(Category::Location));
        assert_eq!(Tag::GPS_TIME_STAMP.category(), Some(Category::Location));
    }

    #[test]
    fn lookup_by_tag_and_name() {
        for info in Tag::all() {
            assert_eq!(info.tag().info().map(|i| i.name()), Some(info.name()));
            assert_eq!(Tag::from_name(info.name()), Some(info.tag()));
            if let Some(alias) = info.alias() {
                assert_eq!(Tag::from_name(alias), Some(info.tag()));
            }
        }
        assert_eq!(Tag::from_name("CreateDate"), Some(Tag::DATE_TIME_DIGITIZED));
        assert_eq!(
            Tag::new(Namespace::Main, 0xFFFF).info().map(|i| i.name()),
            None
        );
    }

    #[test]
    fn namespaces_keep_overlapping_ids_apart() {
        assert_eq!(Tag::GPS_LATITUDE_REF.id(), Tag::INTEROPERABILITY_INDEX.id());
        assert_ne!(Tag::GPS_LATITUDE_REF, Tag::INTEROPERABILITY_INDEX);
    }

    #[test]
    fn enums_round_trip() {
        assert_eq!(Orientation::from_u16(6), Orientation::Rotate90);
        assert_eq!(u16::from(Orientation::Rotate90), 6);
        assert_eq!(Orientation::from_u16(99), Orientation::Other(99));
        assert_eq!(LightSource::from_u16(34), LightSource::WarmWhiteLed);
    }

    #[test]
    fn string_kinds() {
        let kind = |tag: Tag| tag.info().and_then(TagInfo::string_kind);
        assert_eq!(kind(Tag::DATE_TIME), Some(StringKind::Ascii));
        assert_eq!(kind(Tag::ARTIST), Some(StringKind::AsciiOrUtf8));
        assert_eq!(
            kind(Tag::DEVELOPMENT_TYPE_DESCRIPTION),
            Some(StringKind::Utf8)
        );
        assert_eq!(kind(Tag::ORIENTATION), None);
        // DC-008-2026 Table 18: serial numbers are ASCII only.
        assert_eq!(kind(Tag::BODY_SERIAL_NUMBER), Some(StringKind::Ascii));
        assert_eq!(kind(Tag::LENS_SERIAL_NUMBER), Some(StringKind::Ascii));
    }

    #[test]
    fn spec_corrections() {
        // Table 18 says RATIONAL; the definition in section 4.6.6.7.41 says SHORT.
        let gain = Tag::GAIN_CONTROL.info().map(|i| i.types());
        assert_eq!(gain, Some(&[Type::Short][..]));
        // Exif 3.0 redefined GPSAltitudeRef and added the sea-level values.
        assert_eq!(AltitudeRef::from_u16(2), AltitudeRef::AboveSeaLevel);
        assert_eq!(
            Tag::GPS_ALTITUDE_REF.info().and_then(|i| i.describe(1)),
            Some("Negative ellipsoidal height (below the ellipsoidal surface)")
        );
    }

    #[test]
    fn tags_parse_from_names() {
        assert_eq!("Orientation".parse::<Tag>(), Ok(Tag::ORIENTATION));
        assert_eq!("NoSuchTag".parse::<Tag>(), Err(UnknownTag));
        assert_eq!(UnknownTag.to_string(), "unknown tag name");
    }

    #[test]
    fn versions_display_as_decimals() {
        for (version, shown) in [
            (Version::new(2, 30), "2.3"),
            (Version::new(2, 32), "2.32"),
            (Version::new(3, 0), "3.0"),
            (Version::new(3, 10), "3.1"),
            (Version::new(2, 1), "2.01"),
            // Out of range: the raw minor, not a misleading decimal.
            (Version::new(2, 100), "2.100"),
            (Version::new(2, 255), "2.255"),
        ] {
            assert_eq!(version.to_string(), shown);
        }
    }
}
