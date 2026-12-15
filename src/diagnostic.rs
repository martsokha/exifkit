//! Problems found while reading that do not stop it, and how serious each is.
//!
//! Reading is lenient: an offset out of bounds, a cycle or a truncated value is
//! skipped and reported as a [`Diagnostic`], and the rest of the file is still
//! read. [`ExifReader::strict`] makes the first error-level diagnostic fail the
//! read instead.
//!
//! [`ExifReader::strict`]: crate::ExifReader::strict

use alloc::vec::Vec;
use core::fmt;

use crate::ifd::IfdKind;
use crate::tag::Tag;
use crate::tiff::Type;

/// How serious a [`Diagnostic`] is: whether data may be wrong or missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Severity {
    /// The data deviates from the spec, but nothing was lost.
    Warning,
    /// Some data could not be read and is missing from the result.
    ///
    /// With [`ExifReader::strict`] this fails the read.
    ///
    /// [`ExifReader::strict`]: crate::ExifReader::strict
    Error,
}

/// What a [`Diagnostic`] is about: a bad offset, a cycle, a duplicate and so on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum DiagnosticKind {
    /// An entry has a field type this crate does not know.
    ///
    /// It is kept as [`Value::Unknown`], which the writer cannot write;
    /// [`Exif::remove_unwritable`] removes it.
    ///
    /// [`Value::Unknown`]: crate::value::Value::Unknown
    /// [`Exif::remove_unwritable`]: crate::Exif::remove_unwritable
    UnknownType(u16),
    /// A known tag has a type the spec does not allow. The value is kept as
    /// stored.
    TypeMismatch {
        /// The field type stored in the file, which the spec does not allow.
        found: Type,
    },
    /// A known tag has a count the spec does not allow. The value is kept.
    CountMismatch {
        /// The count stored in the file, which the spec does not allow.
        found: u32,
    },
    /// A tag was found in an IFD where the spec does not place it.
    MisplacedTag {
        /// The IFD the spec places it in.
        expected: IfdKind,
    },
    /// An entry's data lies outside the TIFF block. The entry is dropped.
    OutOfBounds,
    /// An entry's `count × size` overflows. The entry is dropped.
    ValueTooLarge,
    /// An IFD's entries are not sorted by tag id.
    UnsortedEntries,
    /// A tag appears twice in one IFD.
    ///
    /// The first is used; the others are kept as duplicates
    /// ([`Ifd::duplicates`]), which the writer leaves out;
    /// [`Exif::remove_unwritable`] removes them.
    ///
    /// [`Ifd::duplicates`]: crate::ifd::Ifd::duplicates
    /// [`Exif::remove_unwritable`]: crate::Exif::remove_unwritable
    DuplicateTag,
    /// A UTF-8 value is not valid UTF-8.
    InvalidUtf8,
    /// A value breaks a rule of its tag's definition.
    ///
    /// For example a `LearningOptOutIn` whose first set is not for all usages.
    /// The value is kept as stored.
    InvalidValue,
    /// An IFD runs past the end of the data. The entries that fit are kept.
    Truncated,
    /// An IFD offset is out of bounds. The IFD is missing.
    InvalidIfdOffset,
    /// An IFD is garbage, so some or all of its entries are missing.
    ///
    /// Its first entry has an invalid type, or it has too many bad entries. In
    /// the first case the IFD is missing; in the second, the entries after the
    /// bad run are.
    CorruptIfd,
    /// An IFD offset points at an IFD that was already read. It is skipped.
    Cycle,
    /// Two pointers in one IFD name the same kind of IFD, such as two Exif IFDs.
    ///
    /// The first wins.
    DuplicateIfd,
    /// A pointer tag has an unusable value. The child IFD is missing.
    InvalidPointer,
    /// The thumbnail data is out of bounds. The thumbnail is missing.
    InvalidThumbnail,
    /// A resource limit was hit. Data beyond it is missing.
    LimitExceeded(Limit),
    /// The file holds more than one Exif block.
    ///
    /// The first (for PNG, the `eXIf` chunk) is used; the others are ignored.
    DuplicateExif,
    /// The Exif block has a non-standard header, but was read anyway.
    ///
    /// For example a PNG `eXIf` chunk starting with JPEG's `Exif\0\0`, or a
    /// JPEG APP1 segment with none.
    NonStandardExifHeader,
    /// The Exif block comes after the image data.
    ///
    /// That is a PNG `eXIf` chunk after `IDAT` (valid since PNG 3rd edition),
    /// or a JPEG Exif APP1 segment after the scan. Some readers ignore it,
    /// others find it.
    ExifAfterImageData,
    /// A PNG chunk's CRC does not match its contents.
    CrcMismatch,
    /// The container ends before a structure it declares.
    ///
    /// The Exif data may be incomplete.
    TruncatedContainer,
    /// An ISOBMFF `Exif` payload's TIFF header offset points past its end.
    ///
    /// Such payloads are in JPEG XL and HEIF files. The Exif data is ignored.
    InvalidExifOffset,
    /// Non-zero bytes of the Exif block that nothing read references.
    ///
    /// That is, not the header, an IFD, a value, the MakerNote, strips, tiles
    /// or the thumbnail. The leftovers of an old value, or data hidden between
    /// IFDs. One is reported for each run of such bytes, at its first non-zero
    /// byte and up to its last. Data outside a MakerNote that only the
    /// MakerNote's own offsets point at is reported: the reader does not follow
    /// them.
    ///
    /// Not reported:
    ///
    /// - Zeros, which hold nothing. To tell them from data the reader reads the
    ///   gaps, up to [`Limits::max_metadata`] bytes in all; what it leaves
    ///   unread is reported as it is, since it cannot be shown to be zeros.
    /// - The byte after something that ends at an odd offset, which brings
    ///   the next offset to a word boundary: alignment padding.
    /// - Anything, when a [`Limits`] field stopped the reader from reading
    ///   everything ([`DiagnosticKind::LimitExceeded`]), since what it skipped
    ///   would count.
    ///
    /// The bytes reported are those a write with
    /// [`ExifWriter::preserve_unreferenced(false)`] zeroes.
    /// [`Diagnostics::unreferenced`] gives their total, or `None` when a limit
    /// made it unknown.
    ///
    /// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
    /// [`Limits`]: crate::Limits
    /// [`ExifWriter::preserve_unreferenced(false)`]: crate::ExifWriter::preserve_unreferenced
    UnreferencedData {
        /// The run's length in bytes, from its first non-zero byte to its last.
        len: u32,
    },
}

impl DiagnosticKind {
    /// Returns how serious this kind of problem is.
    #[must_use]
    pub const fn severity(self) -> Severity {
        match self {
            Self::UnknownType(_)
            | Self::TypeMismatch { .. }
            | Self::CountMismatch { .. }
            | Self::MisplacedTag { .. }
            | Self::UnsortedEntries
            | Self::DuplicateTag
            | Self::InvalidUtf8
            | Self::InvalidValue
            | Self::DuplicateExif
            | Self::NonStandardExifHeader
            | Self::ExifAfterImageData
            | Self::CrcMismatch
            | Self::UnreferencedData { .. } => Severity::Warning,
            Self::OutOfBounds
            | Self::ValueTooLarge
            | Self::Truncated
            | Self::InvalidIfdOffset
            | Self::CorruptIfd
            | Self::Cycle
            | Self::DuplicateIfd
            | Self::InvalidPointer
            | Self::InvalidThumbnail
            | Self::LimitExceeded(_)
            | Self::TruncatedContainer
            | Self::InvalidExifOffset => Severity::Error,
        }
    }

    /// A short, static description, used for [`Error::Malformed`].
    ///
    /// [`Error::Malformed`]: crate::Error::Malformed
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::UnknownType(_) => "unknown field type",
            Self::TypeMismatch { .. } => "field type not allowed for tag",
            Self::CountMismatch { .. } => "value count not allowed for tag",
            Self::MisplacedTag { .. } => "tag in unexpected IFD",
            Self::OutOfBounds => "value out of bounds",
            Self::ValueTooLarge => "value size overflows",
            Self::UnsortedEntries => "IFD entries not sorted",
            Self::DuplicateTag => "duplicate tag",
            Self::InvalidUtf8 => "invalid UTF-8",
            Self::InvalidValue => "value breaks its tag's definition",
            Self::Truncated => "truncated IFD",
            Self::InvalidIfdOffset => "IFD offset out of bounds",
            Self::CorruptIfd => "corrupt IFD",
            Self::Cycle => "IFD cycle",
            Self::DuplicateIfd => "duplicate IFD pointer",
            Self::InvalidPointer => "invalid IFD pointer",
            Self::InvalidThumbnail => "thumbnail out of bounds",
            Self::LimitExceeded(_) => "resource limit exceeded",
            Self::DuplicateExif => "more than one Exif block",
            Self::NonStandardExifHeader => "non-standard Exif header",
            Self::ExifAfterImageData => "Exif after image data",
            Self::CrcMismatch => "chunk CRC mismatch",
            Self::TruncatedContainer => "truncated file",
            Self::InvalidExifOffset => "Exif TIFF header offset out of bounds",
            Self::UnreferencedData { .. } => "data no tag references",
        }
    }
}

/// A problem found while reading that does not stop it, and where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Diagnostic {
    /// What went wrong; [`Diagnostic::severity`] tells how serious it is.
    pub kind: DiagnosticKind,
    /// The IFD it happened in, if any.
    pub ifd: Option<IfdKind>,
    /// The tag of the entry it concerns, if any.
    pub tag: Option<Tag>,
    /// The byte offset involved, if any, relative to the start of the file.
    ///
    /// - Inside the Exif block, where the problem is: an IFD, an entry or
    ///   its value.
    /// - In the container, the start of the structure concerned (segment,
    ///   chunk or box, from its header): the one holding a duplicate Exif
    ///   payload or one after the image data, or the one the file ends
    ///   inside, or where the file ends if that is between two of them. A
    ///   truncation is reported once.
    /// - For a non-standard Exif header, where the header starts.
    ///
    /// Reading a bare Exif block, offsets are relative to its TIFF
    /// structure, after any Exif header, and that header's diagnostic has
    /// none. A block the file keeps decoded (a compressed JPEG XL box, a
    /// legacy PNG text chunk) has no position in the file, so the
    /// diagnostics inside it have none either; a strict read failing on one
    /// gives the start of the box or chunk it was decoded from instead.
    pub offset: Option<u64>,
}

impl Diagnostic {
    /// Creates a diagnostic.
    #[must_use]
    pub(crate) const fn new(kind: DiagnosticKind) -> Self {
        Self {
            kind,
            ifd: None,
            tag: None,
            offset: None,
        }
    }

    /// Sets the IFD.
    #[must_use]
    pub(crate) const fn in_ifd(mut self, ifd: IfdKind) -> Self {
        self.ifd = Some(ifd);
        self
    }

    /// Sets the tag.
    #[must_use]
    pub(crate) const fn for_tag(mut self, tag: Tag) -> Self {
        self.tag = Some(tag);
        self
    }

    /// Sets the offset.
    #[must_use]
    pub(crate) fn at(mut self, offset: impl Into<u64>) -> Self {
        self.offset = Some(offset.into());
        self
    }

    /// Returns how serious this diagnostic is.
    #[must_use]
    pub const fn severity(&self) -> Severity {
        self.kind.severity()
    }
}

/// The [`reason`], then any detail the kind holds: `unknown field type (13)`,
/// `tag in unexpected IFD (expected GPS IFD)`.
///
/// [`reason`]: DiagnosticKind::reason
impl fmt::Display for DiagnosticKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())?;
        match *self {
            Self::UnknownType(id) => write!(f, " ({id})"),
            Self::TypeMismatch { found } => write!(f, " ({found})"),
            Self::CountMismatch { found } => write!(f, " ({found})"),
            Self::MisplacedTag { expected } => write!(f, " (expected {expected})"),
            Self::LimitExceeded(limit) => write!(f, " ({limit})"),
            Self::UnreferencedData { len } => write!(f, " ({len} bytes)"),
            _ => Ok(()),
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.kind)?;
        if let Some(tag) = self.tag {
            write!(f, ", tag {tag}")?;
        }
        if let Some(ifd) = self.ifd {
            write!(f, ", in {ifd}")?;
        }
        if let Some(offset) = self.offset {
            write!(f, ", at offset {offset}")?;
        }
        Ok(())
    }
}

/// The diagnostics collected while reading, in the order they were found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct Diagnostics(Vec<Diagnostic>);

impl Diagnostics {
    pub(crate) fn push(&mut self, diagnostic: Diagnostic) {
        self.0.push(diagnostic);
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    /// Renames every IFD the diagnostics name, as SubIFDs renumbered in the
    /// model are: the IFD each is in, and the one a misplaced tag belongs in.
    pub(crate) fn remap(&mut self, remap: impl Fn(IfdKind) -> IfdKind) {
        for diagnostic in &mut self.0 {
            diagnostic.ifd = diagnostic.ifd.map(&remap);
            if let DiagnosticKind::MisplacedTag { expected } = &mut diagnostic.kind {
                *expected = remap(*expected);
            }
        }
    }

    /// Moves every offset by `base`, turning TIFF-block offsets into file
    /// offsets, or drops them all without one (a decoded block has no
    /// position in the file).
    pub(crate) fn rebase(&mut self, base: Option<u64>) {
        for diagnostic in &mut self.0 {
            diagnostic.offset = base
                .zip(diagnostic.offset)
                .map(|(b, o)| o.saturating_add(b));
        }
    }

    /// Every diagnostic's kind and offset, in order: what tests compare.
    #[cfg(test)]
    #[cfg_attr(
        not(any(
            feature = "jpeg",
            feature = "png",
            feature = "webp",
            feature = "jxl",
            feature = "tiff"
        )),
        allow(dead_code, reason = "only the format tests use it")
    )]
    pub(crate) fn listed(&self) -> Vec<(DiagnosticKind, Option<u64>)> {
        self.0.iter().map(|d| (d.kind, d.offset)).collect()
    }

    /// Returns the number of diagnostics.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns whether there are no diagnostics.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the first diagnostic of [`Severity::Error`], if any.
    #[must_use]
    pub fn first_error(&self) -> Option<&Diagnostic> {
        self.0.iter().find(|d| d.severity() == Severity::Error)
    }

    /// Iterates over the diagnostics, in the order they were found.
    pub fn iter(&self) -> core::slice::Iter<'_, Diagnostic> {
        self.0.iter()
    }

    /// Returns whether any diagnostic has the given kind.
    #[must_use]
    pub fn contains(&self, kind: DiagnosticKind) -> bool {
        self.0.iter().any(|d| d.kind == kind)
    }

    /// Returns how many bytes of the Exif block nothing references.
    ///
    /// The total of every [`DiagnosticKind::UnreferencedData`]. `Some(0)` means
    /// there are none, so a write with
    /// [`ExifWriter::preserve_unreferenced(false)`] has nothing to clear.
    ///
    /// `None` if a limit cut the read short
    /// ([`DiagnosticKind::LimitExceeded`]): what it skipped is unknown, so
    /// no `UnreferencedData` is reported, and how many bytes nothing
    /// references is unknown too.
    ///
    /// What the reader cannot read to tell zeros from data counts: in a TIFF
    /// file, where the block is the whole file, a zero gap past
    /// [`Limits::max_metadata`] counts from that point, even in the output of a
    /// clean write.
    ///
    /// ```no_run
    /// # fn main() -> exifkit::Result<()> {
    /// # let data: &[u8] = &[];
    /// let (_, diagnostics) = exifkit::ExifReader::new().read(data)?;
    /// if diagnostics.unreferenced() != Some(0) {
    ///     // Unreferenced bytes, or unknown: rewrite the block without them.
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`ExifWriter::preserve_unreferenced(false)`]: crate::ExifWriter::preserve_unreferenced
    /// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
    #[must_use]
    pub fn unreferenced(&self) -> Option<u64> {
        let mut total = 0u64;
        for diagnostic in &self.0 {
            match diagnostic.kind {
                DiagnosticKind::LimitExceeded(_) => return None,
                DiagnosticKind::UnreferencedData { len } => {
                    total = total.saturating_add(u64::from(len));
                }
                _ => {}
            }
        }
        Some(total)
    }
}

impl<'a> IntoIterator for &'a Diagnostics {
    type IntoIter = core::slice::Iter<'a, Diagnostic>;
    type Item = &'a Diagnostic;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl IntoIterator for Diagnostics {
    type IntoIter = alloc::vec::IntoIter<Diagnostic>;
    type Item = Diagnostic;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// Which [`Limits`] field a file exceeded, as errors and diagnostics report it.
///
/// [`Limits`]: crate::Limits
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Limit {
    /// IFD nesting depth: [`Limits::max_depth`].
    ///
    /// [`Limits::max_depth`]: field@crate::Limits::max_depth
    Depth,
    /// IFDs visited in total: [`Limits::max_ifds`].
    ///
    /// [`Limits::max_ifds`]: field@crate::Limits::max_ifds
    Ifds,
    /// Entries in one IFD: [`Limits::max_entries`].
    ///
    /// [`Limits::max_entries`]: field@crate::Limits::max_entries
    Entries,
    /// SubIFDs one IFD references: [`Limits::max_sub_ifds`].
    ///
    /// [`Limits::max_sub_ifds`]: field@crate::Limits::max_sub_ifds
    SubIfds,
    /// Bytes allocated while building the model: [`Limits::max_alloc`].
    ///
    /// [`Limits::max_alloc`]: field@crate::Limits::max_alloc
    Alloc,
    /// Size of one metadata block or value: [`Limits::max_metadata`].
    ///
    /// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
    Metadata,
    /// Items in a HEIF file's item tables: [`Limits::max_items`].
    ///
    /// [`Limits::max_items`]: field@crate::Limits::max_items
    Items,
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Depth => "ifd nesting depth",
            Self::Ifds => "number of ifds",
            Self::Entries => "entries per ifd",
            Self::SubIfds => "sub-ifds per ifd",
            Self::Alloc => "allocation budget",
            Self::Metadata => "metadata block size",
            Self::Items => "heif items",
        })
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;
    use crate::ifd::Owner;

    #[test]
    fn ifd_kinds_display_their_names() {
        for (kind, shown) in [
            (IfdKind::Primary, "IFD0"),
            (IfdKind::Thumbnail, "IFD1"),
            (IfdKind::Chain(2), "IFD2"),
            (IfdKind::EXIF, "Exif IFD"),
            (IfdKind::GPS, "GPS IFD"),
            (IfdKind::INTEROP, "Interoperability IFD"),
            (IfdKind::SubIfd(0), "SubIFD 0"),
            (IfdKind::Exif(Owner::Chain(2)), "Exif IFD of IFD2"),
            (IfdKind::Gps(Owner::Thumbnail), "GPS IFD of IFD1"),
            (
                IfdKind::Interop(Owner::SubIfd(1)),
                "Interoperability IFD of SubIFD 1",
            ),
        ] {
            assert_eq!(kind.to_string(), shown);
        }
    }

    #[test]
    fn kinds_display_their_reason_and_detail() {
        assert_eq!(DiagnosticKind::Cycle.to_string(), "IFD cycle");
        assert_eq!(
            DiagnosticKind::UnknownType(14).to_string(),
            "unknown field type (14)"
        );
        assert_eq!(
            DiagnosticKind::MisplacedTag {
                expected: IfdKind::GPS
            }
            .to_string(),
            "tag in unexpected IFD (expected GPS IFD)"
        );
        let diagnostic = Diagnostic::new(DiagnosticKind::TypeMismatch { found: Type::Long })
            .for_tag(Tag::ORIENTATION)
            .in_ifd(IfdKind::EXIF)
            .at(8u32);
        assert_eq!(
            diagnostic.to_string(),
            "field type not allowed for tag (LONG), tag Orientation, in Exif IFD, at offset 8"
        );
    }
}
