//! [`Strip`]: groups of metadata to remove, and [`Exif::strip`](crate::Exif::strip),
//! which removes them.

use core::fmt;
use core::ops::{BitOr, BitOrAssign, Sub, SubAssign};

use crate::exif::Exif;
use crate::ifd::{Ifd, IfdKind};
use crate::tag::{Category, Tag};

/// Groups of metadata for [`Exif::strip`](crate::Exif::strip) to remove,
/// combined with `|`:
///
/// ```
/// use exifkit::Strip;
///
/// let what = Strip::LOCATION | Strip::PERSONAL | Strip::THUMBNAIL;
/// assert!(what.contains(Strip::LOCATION));
/// ```
///
/// Most follow a tag [`Category`]. How the pixels are stored and shown
/// ([`Category::Layout`], [`Category::Image`]) and what holds the model
/// together ([`Category::Structure`]) are never removed.
///
/// A raw file (NEF, CR2, ORF and the like) needs more: raw decoders tell
/// the camera by `Make` and `Model`, and some read settings such as white
/// balance from the MakerNote. [`DEVICE`](Self::DEVICE),
/// [`MAKER_NOTE`](Self::MAKER_NOTE) and [`ALL`](Self::ALL) remove them, and
/// the file may then no longer decode. To strip a raw file, keep them:
///
/// ```
/// use exifkit::{Exif, Strip};
/// use exifkit::tag::Tag;
///
/// let mut exif = Exif::new();
/// exif.set(Tag::MAKE, "Nikon")?;
/// exif.set(Tag::BODY_SERIAL_NUMBER, "3001234")?;
/// exif.strip(Strip::ALL - Strip::DEVICE - Strip::MAKER_NOTE);
/// assert!(exif.entry(Tag::MAKE).is_some());
/// // Serial numbers are personal: [`PERSONAL`](Strip::PERSONAL) takes them.
/// assert!(exif.entry(Tag::BODY_SERIAL_NUMBER).is_none());
/// # Ok::<(), exifkit::Error>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Strip(u16);

impl Strip {
    /// Everything above but [`UNKNOWN`](Self::UNKNOWN): what is left is how
    /// the pixels are stored and shown, the structure, and the tags the
    /// table does not know. Not for a raw file: see above.
    pub const ALL: Self = Self(
        Self::LOCATION.0
            | Self::TIME.0
            | Self::DEVICE.0
            | Self::PERSON.0
            | Self::RIGHTS.0
            | Self::DESCRIPTION.0
            | Self::CAPTURE.0
            | Self::EMBEDDED.0
            | Self::MAKER_NOTE.0
            | Self::PERSONAL.0
            | Self::THUMBNAIL.0,
    );
    /// Exposure, focus, flash and the rest of how the photo was taken:
    /// [`Category::Capture`].
    pub const CAPTURE: Self = Self(1 << 6);
    /// Titles, descriptions, comments, keywords, ratings:
    /// [`Category::Description`].
    pub const DESCRIPTION: Self = Self(1 << 5);
    /// What made the image: [`Category::Device`], serial numbers included.
    pub const DEVICE: Self = Self(1 << 2);
    /// XMP and IPTC carried in TIFF tags: [`Category::Embedded`].
    pub const EMBEDDED: Self = Self(1 << 7);
    /// Every flag, by name.
    const FLAGS: [(Self, &'static str); 12] = [
        (Self::LOCATION, "LOCATION"),
        (Self::TIME, "TIME"),
        (Self::DEVICE, "DEVICE"),
        (Self::PERSON, "PERSON"),
        (Self::RIGHTS, "RIGHTS"),
        (Self::DESCRIPTION, "DESCRIPTION"),
        (Self::CAPTURE, "CAPTURE"),
        (Self::EMBEDDED, "EMBEDDED"),
        (Self::MAKER_NOTE, "MAKER_NOTE"),
        (Self::PERSONAL, "PERSONAL"),
        (Self::THUMBNAIL, "THUMBNAIL"),
        (Self::UNKNOWN, "UNKNOWN"),
    ];
    /// Where: the GPS IFD, every tag in it (known or not) included.
    pub const LOCATION: Self = Self(1 << 0);
    /// The vendor MakerNote: [`Category::Vendor`].
    pub const MAKER_NOTE: Self = Self(1 << 8);
    /// Nothing.
    pub const NONE: Self = Self(0);
    /// Who: [`Category::Person`].
    pub const PERSON: Self = Self(1 << 3);
    /// Every tag that can identify a person, whatever its category: names,
    /// owner and serial numbers, the host computer (see
    /// [`TagInfo::is_personal`](crate::tag::TagInfo::is_personal)).
    pub const PERSONAL: Self = Self(1 << 9);
    /// The copyright notice and the machine-learning opt-out:
    /// [`Category::Rights`]. Not in [`PERSONAL`](Self::PERSONAL), since
    /// removing an opt-out is the wrong default.
    pub const RIGHTS: Self = Self(1 << 4);
    /// The IFD1 JPEG thumbnail, which shows the image as it was before any
    /// edit to its pixels: extracted or not, its references go too. IFD1
    /// itself stays, and so does a TIFF page's image data in it (with a
    /// `JPEGInterchangeFormat` on the page's strips or tiles, which is the
    /// page's image).
    ///
    /// The writer zeroes an unextracted thumbnail's bytes where IFD1 gives
    /// its offset and length, except bytes another reference still uses. A duplicate offset with no length of its own
    /// has no known extent, so its bytes stay, as any bytes no tag bounds
    /// do; write with
    /// [`ExifWriter::preserve_unreferenced(false)`](crate::ExifWriter::preserve_unreferenced)
    /// to be rid of those too.
    pub const THUMBNAIL: Self = Self(1 << 10);
    /// When: [`Category::Time`]. GPS time goes with [`LOCATION`](Self::LOCATION).
    pub const TIME: Self = Self(1 << 1);
    /// Tags the tag table does not know. Not in [`ALL`](Self::ALL): in a
    /// TIFF or raw file, an unknown tag in an image IFD may be needed to
    /// decode the image (DNG tags, for example).
    pub const UNKNOWN: Self = Self(1 << 11);

    /// Whether every group in `other` is in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether `self` names nothing.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether these groups remove `tag`. The GPS IFD's unknown tags are
    /// removed with the IFD, by [`Exif::strip`](crate::Exif::strip).
    pub(crate) fn removes(self, tag: Tag) -> bool {
        let Some(info) = tag.info() else {
            return self.contains(Self::UNKNOWN);
        };
        let group = match info.category() {
            Category::Location => Self::LOCATION,
            Category::Time => Self::TIME,
            Category::Device => Self::DEVICE,
            Category::Person => Self::PERSON,
            Category::Rights => Self::RIGHTS,
            Category::Description => Self::DESCRIPTION,
            Category::Capture => Self::CAPTURE,
            Category::Embedded => Self::EMBEDDED,
            Category::Vendor => Self::MAKER_NOTE,
            Category::Layout | Category::Image | Category::Structure => Self::NONE,
        };
        (!group.is_empty() && self.contains(group))
            || (info.is_personal() && self.contains(Self::PERSONAL))
    }
}

impl BitOr for Strip {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Strip {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// All but: the groups of `self` that are not in `rhs`.
impl Sub for Strip {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self(self.0 & !rhs.0)
    }
}

impl SubAssign for Strip {
    fn sub_assign(&mut self, rhs: Self) {
        self.0 &= !rhs.0;
    }
}

impl fmt::Debug for Strip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return f.write_str("Strip(NONE)");
        }
        f.write_str("Strip(")?;
        let mut first = true;
        for (flag, name) in Self::FLAGS {
            if self.contains(flag) {
                if !first {
                    f.write_str(" | ")?;
                }
                f.write_str(name)?;
                first = false;
            }
        }
        f.write_str(")")
    }
}

impl Exif {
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
    pub fn strip(&mut self, what: Strip) -> usize {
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
    /// reference goes, and the writer frees the bytes they no longer
    /// reference. In a TIFF page (IFD1 with strips or tiles of its own),
    /// `JPEGInterchangeFormat` can be the image itself: it stays if its
    /// bytes overlap the page's strips or tiles.
    fn remove_thumbnail(&mut self) -> bool {
        let held = self.thumbnail.take().is_some();
        let Some(ifd1) = self
            .ifds
            .iter_mut()
            .find(|ifd| ifd.kind == IfdKind::Thumbnail)
        else {
            return held;
        };
        if jpeg_is_page_data(ifd1) {
            return held;
        }
        let offset = ifd1.remove(Tag::JPEG_INTERCHANGE_FORMAT).is_some();
        let length = ifd1.remove(Tag::JPEG_INTERCHANGE_FORMAT_LENGTH).is_some();
        held || offset || length
    }
}

/// Whether IFD1's `JPEGInterchangeFormat` overlaps the bytes of the
/// page's own strips or tiles, so the page uses them
/// ([`Ifd::image_data_overlaps`]). Without a length, the JPEG is its first
/// byte.
fn jpeg_is_page_data(ifd1: &Ifd) -> bool {
    let first = |tag| ifd1.entry(tag).and_then(|e| e.value().u32s().next());
    let Some(at) = first(Tag::JPEG_INTERCHANGE_FORMAT) else {
        return false;
    };
    let len = first(Tag::JPEG_INTERCHANGE_FORMAT_LENGTH).unwrap_or(0);
    ifd1.image_data_overlaps(at, len)
}

impl Ifd {
    /// Whether the `len` bytes at `at` (its first byte if `len` is 0)
    /// overlap the bytes of this IFD's own strips or tiles. Strips or tiles
    /// without lengths could be anywhere, so they count as overlapping; an
    /// empty strip or tile overlaps nothing.
    pub(crate) fn image_data_overlaps(&self, at: u32, len: u32) -> bool {
        let range = u64::from(at)..u64::from(at) + u64::from(len.max(1));
        [
            (Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS),
            (Tag::TILE_OFFSETS, Tag::TILE_BYTE_COUNTS),
        ]
        .into_iter()
        .filter_map(|(offsets, lengths)| Some((self.entry(offsets)?, self.entry(lengths))))
        .any(|(offsets, lengths)| {
            let Some(lengths) = lengths else {
                return true;
            };
            offsets
                .value()
                .u32s()
                .zip(lengths.value().u32s())
                .any(|(start, len)| {
                    let start = u64::from(start);
                    len > 0 && start < range.end && range.start < start + u64::from(len)
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::Strip;
    use crate::Exif;
    use crate::ifd::{Entry, IfdKind};
    use crate::tag::{Category, Namespace, Tag};
    use crate::value::Value;

    fn photo() -> Exif {
        let mut exif = Exif::new();
        for (tag, value) in [
            (Tag::MAKE, "Canon"),
            (Tag::BODY_SERIAL_NUMBER, "123"),
            (Tag::ARTIST, "Jane"),
            (Tag::COPYRIGHT, "Jane"),
            (Tag::DATE_TIME_ORIGINAL, "2024:05:01 12:00:00"),
            (Tag::IMAGE_DESCRIPTION, "A cat"),
            (Tag::GPS_LATITUDE_REF, "N"),
        ] {
            exif.set(tag, value).unwrap();
        }
        exif.set(Tag::ORIENTATION, 6u16).unwrap();
        exif.set(Tag::EXIF_VERSION, Value::Undefined(b"0232".to_vec()))
            .unwrap();
        exif.set(
            Tag::LEARNING_OPT_OUT_IN,
            Value::Undefined(alloc::vec![0, 1, 0, 1]),
        )
        .unwrap();
        exif.set(Tag::EXPOSURE_TIME, crate::value::Rational::new(1, 250))
            .unwrap();
        // An unknown tag in IFD0 and one in the GPS IFD.
        exif.insert(Entry::new(
            Tag::new(Namespace::Main, 0xC000),
            Value::Short(alloc::vec![1]),
        ))
        .unwrap();
        exif.insert(Entry::new(
            Tag::new(Namespace::Gps, 0x0F00),
            Value::Short(alloc::vec![1]),
        ))
        .unwrap();
        exif.set_thumbnail(Some(alloc::vec![0xFF, 0xD8, 0xFF, 0xD9]));
        exif
    }

    fn has(exif: &Exif, tag: Tag) -> bool {
        exif.entry(tag).is_some()
    }

    #[test]
    fn location_removes_the_gps_ifd_unknown_tags_included() {
        let mut exif = photo();
        assert_eq!(exif.strip(Strip::LOCATION), 2);
        assert!(exif.ifd(IfdKind::Gps).is_none());
        assert!(has(&exif, Tag::MAKE));
    }

    #[test]
    fn personal_keeps_the_opt_out_and_takes_serial_numbers() {
        let mut exif = photo();
        assert_eq!(exif.strip(Strip::PERSONAL), 2);
        assert!(!has(&exif, Tag::ARTIST));
        assert!(!has(&exif, Tag::BODY_SERIAL_NUMBER));
        assert!(has(&exif, Tag::MAKE));
        assert!(has(&exif, Tag::LEARNING_OPT_OUT_IN));
        assert!(has(&exif, Tag::COPYRIGHT));
    }

    #[test]
    fn groups_combine() {
        let mut exif = photo();
        assert_eq!(
            exif.strip(Strip::DEVICE | Strip::TIME | Strip::THUMBNAIL),
            4
        );
        assert!(!has(&exif, Tag::MAKE));
        assert!(!has(&exif, Tag::BODY_SERIAL_NUMBER));
        assert!(!has(&exif, Tag::DATE_TIME_ORIGINAL));
        assert!(exif.thumbnail().is_none());
        // IFD1 stays: in a TIFF file it can be a page.
        assert!(exif.ifd(IfdKind::Thumbnail).is_some());
        assert!(has(&exif, Tag::ARTIST));
    }

    #[test]
    fn all_keeps_what_renders_the_structure_and_unknown_tags() {
        let mut exif = photo();
        let removed = exif.strip(Strip::ALL);
        // Eight entries, the GPS IFD with its two, and the thumbnail.
        assert_eq!(removed, 11);
        let left: alloc::vec::Vec<Tag> = exif.entries().map(|(_, e)| e.tag()).collect();
        assert_eq!(
            left,
            [
                Tag::ORIENTATION,
                Tag::new(Namespace::Main, 0xC000),
                Tag::EXIF_VERSION
            ]
        );
        assert_eq!(exif.strip(Strip::UNKNOWN), 1);
    }

    #[test]
    fn nothing_removes_nothing() {
        let mut exif = photo();
        let before = exif.clone();
        assert_eq!(exif.strip(Strip::NONE), 0);
        assert_eq!(exif, before);
    }

    #[test]
    fn all_is_every_group_but_unknown() {
        for (flag, name) in Strip::FLAGS {
            assert_eq!(Strip::ALL.contains(flag), flag != Strip::UNKNOWN, "{name}");
        }
    }

    #[test]
    fn never_removes_layout_image_or_structure() {
        for info in Tag::all() {
            if matches!(
                info.category(),
                Category::Layout | Category::Image | Category::Structure
            ) {
                assert!(
                    !(Strip::ALL | Strip::UNKNOWN).removes(info.tag()),
                    "{}",
                    info.name()
                );
            }
        }
    }

    #[test]
    fn debug_names_the_groups() {
        assert_eq!(format!("{:?}", Strip::NONE), "Strip(NONE)");
        assert_eq!(
            format!("{:?}", Strip::TIME | Strip::LOCATION),
            "Strip(LOCATION | TIME)"
        );
    }

    #[test]
    fn a_pages_jpeg_goes_unless_it_is_the_pages_data() {
        // IFD1 is a TIFF page with a strip at 100..150, and a JPEG thumbnail
        // the reader did not extract at `jpeg`.
        let page = |jpeg: u32| {
            let mut exif = Exif::new();
            let ifd1 = exif.ifd_mut(IfdKind::Thumbnail);
            for (tag, value) in [
                (Tag::STRIP_OFFSETS, 100),
                (Tag::STRIP_BYTE_COUNTS, 50),
                (Tag::JPEG_INTERCHANGE_FORMAT, jpeg),
                (Tag::JPEG_INTERCHANGE_FORMAT_LENGTH, 20),
            ] {
                ifd1.entries
                    .push(Entry::new(tag, Value::Long(alloc::vec![value])));
            }
            ifd1.normalize();
            exif
        };
        let has = |exif: &Exif, tag| {
            exif.ifd(IfdKind::Thumbnail)
                .is_some_and(|ifd| ifd.entry(tag).is_some())
        };
        // Apart from the strip: the thumbnail goes, the strip stays.
        let mut exif = page(200);
        assert_eq!(exif.strip(Strip::THUMBNAIL), 1);
        assert!(!has(&exif, Tag::JPEG_INTERCHANGE_FORMAT));
        assert!(!has(&exif, Tag::JPEG_INTERCHANGE_FORMAT_LENGTH));
        assert!(has(&exif, Tag::STRIP_OFFSETS));
        // On the strip's bytes: the page uses them, and they stay.
        for jpeg in [100, 140, 81] {
            let mut exif = page(jpeg);
            assert_eq!(exif.strip(Strip::THUMBNAIL), 0, "{jpeg}");
            assert!(has(&exif, Tag::JPEG_INTERCHANGE_FORMAT), "{jpeg}");
        }
        // Touching it is apart.
        let mut exif = page(150);
        assert_eq!(exif.strip(Strip::THUMBNAIL), 1);
    }

    #[test]
    fn an_empty_strip_is_no_pages_data() {
        // A JPEG at 140..160, and an empty strip at 145: it overlaps no
        // byte of the JPEG, which goes.
        let mut exif = Exif::new();
        let ifd1 = exif.ifd_mut(IfdKind::Thumbnail);
        for (tag, value) in [
            (Tag::STRIP_OFFSETS, 145),
            (Tag::STRIP_BYTE_COUNTS, 0),
            (Tag::JPEG_INTERCHANGE_FORMAT, 140),
            (Tag::JPEG_INTERCHANGE_FORMAT_LENGTH, 20),
        ] {
            ifd1.entries
                .push(Entry::new(tag, Value::Long(alloc::vec![value])));
        }
        ifd1.normalize();
        assert_eq!(exif.strip(Strip::THUMBNAIL), 1);
        let ifd1 = exif.ifd(IfdKind::Thumbnail).unwrap();
        assert!(ifd1.entry(Tag::JPEG_INTERCHANGE_FORMAT).is_none());
        assert!(ifd1.entry(Tag::STRIP_OFFSETS).is_some());
    }
}
