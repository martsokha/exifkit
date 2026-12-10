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
    /// XMP, IPTC and Photoshop image resources carried in TIFF tags:
    /// [`Category::Embedded`].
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

#[cfg(test)]
mod tests;
