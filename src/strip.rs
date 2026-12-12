//! [`Strip`]: groups of metadata to remove, and [`Exif::strip`],
//! which removes them.
//!
//! [`Exif::strip`]: crate::Exif::strip

use core::fmt;
use core::ops::{BitOr, BitOrAssign, Sub, SubAssign};

use crate::exif::Exif;
use crate::ifd::{Ifd, IfdKind};
use crate::tag::{Category, Tag};

/// Groups of metadata for [`Exif::strip`] to remove, combined with `|`:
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
/// A raw file (NEF, CR2, ORF and the like) needs more: raw decoders tell the
/// camera by `Make` and `Model`, and some read settings such as white balance
/// from the MakerNote. [`DEVICE`], [`MAKER_NOTE`] and [`ALL`] remove them, and
/// the file may then no longer decode. To strip a raw file, keep them:
///
/// ```
/// use exifkit::{Exif, Strip, tag};
///
/// let mut exif = Exif::new();
/// exif.set(tag::MAKE, "Nikon")?;
/// exif.set(tag::BODY_SERIAL_NUMBER, "3001234")?;
/// exif.strip(Strip::ALL - Strip::DEVICE - Strip::MAKER_NOTE);
/// assert!(exif.get(tag::MAKE)?.is_some());
/// // Serial numbers are personal: [`PERSONAL`](Strip::PERSONAL) takes them.
/// assert!(exif.get(tag::BODY_SERIAL_NUMBER)?.is_none());
/// # Ok::<(), exifkit::Error>(())
/// ```
///
/// [`Exif::strip`]: crate::Exif::strip
/// [`DEVICE`]: Self::DEVICE
/// [`MAKER_NOTE`]: Self::MAKER_NOTE
/// [`ALL`]: Self::ALL
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Strip(u16);

impl Strip {
    /// Every group but [`UNKNOWN`] and [`IMAGES`]; not for a raw file.
    ///
    /// What is left is how the pixels are stored and shown, the structure,
    /// the tags the table does not know, and the images the block describes
    /// besides the thumbnail. See above for raw files.
    ///
    /// [`UNKNOWN`]: Self::UNKNOWN
    /// [`IMAGES`]: Self::IMAGES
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
    /// How the photo was taken: [`Category::Capture`].
    ///
    /// Exposure, focus, flash and the other capture settings.
    pub const CAPTURE: Self = Self(1 << 6);
    /// What the image shows or is: [`Category::Description`].
    ///
    /// Titles, descriptions, comments, keywords and ratings.
    pub const DESCRIPTION: Self = Self(1 << 5);
    /// What made the image: [`Category::Device`], serial numbers included.
    pub const DEVICE: Self = Self(1 << 2);
    /// Other metadata carried in TIFF tags: [`Category::Embedded`].
    ///
    /// XMP, IPTC and Photoshop image resources.
    pub const EMBEDDED: Self = Self(1 << 7);
    /// Every flag, by name.
    const FLAGS: [(Self, &'static str); 13] = [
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
        (Self::IMAGES, "IMAGES"),
    ];
    /// Every image but IFD0's, with everything that hangs off each, and
    /// IFD0's references to image data, as [`Exif::remove_images`] removes
    /// them; not in [`ALL`].
    ///
    /// For a JPEG, PNG, WebP, HEIF or JPEG XL file, whose pixels are outside
    /// the Exif block: any image the block describes is a copy of them.
    /// **Not for a TIFF or raw file**, whose IFD0 data, pages and SubIFDs
    /// are the file's own images.
    ///
    /// [`Exif::remove_images`]: crate::Exif::remove_images
    /// [`ALL`]: Self::ALL
    pub const IMAGES: Self = Self(1 << 12);
    /// Where: every GPS IFD (IFD0's, and a page's or SubIFD's own), every
    /// tag in it (known or not) included.
    pub const LOCATION: Self = Self(1 << 0);
    /// The vendor MakerNote: [`Category::Vendor`].
    pub const MAKER_NOTE: Self = Self(1 << 8);
    /// No group: a strip with it removes nothing.
    pub const NONE: Self = Self(0);
    /// Who made or is in the image: [`Category::Person`].
    pub const PERSON: Self = Self(1 << 3);
    /// Every tag that can identify a person, whatever its category.
    ///
    /// Names, owner and serial numbers, the host computer (see
    /// [`TagInfo::is_personal`]).
    ///
    /// [`TagInfo::is_personal`]: crate::tag::TagInfo::is_personal
    pub const PERSONAL: Self = Self(1 << 9);
    /// The copyright notice and the AI opt-out: [`Category::Rights`].
    ///
    /// Not in [`PERSONAL`], since removing an opt-out is the wrong default.
    ///
    /// [`PERSONAL`]: Self::PERSONAL
    pub const RIGHTS: Self = Self(1 << 4);
    /// The IFD1 JPEG thumbnail, which shows the image as it was before edits.
    ///
    /// Extracted or not, its references go too. IFD1 itself stays, and so does
    /// a TIFF page's image data in it (with a `JPEGInterchangeFormat` on the
    /// page's strips or tiles, which is the page's image).
    ///
    /// The writer zeroes an unextracted thumbnail's bytes where IFD1 gives its
    /// offset and length, except bytes another reference still uses. A
    /// duplicate offset with no length of its own has no known extent, so its
    /// bytes stay, as any bytes no tag bounds do; write with
    /// [`ExifWriter::preserve_unreferenced(false)`] to be rid of those too.
    ///
    /// [`ExifWriter::preserve_unreferenced(false)`]: crate::ExifWriter::preserve_unreferenced
    pub const THUMBNAIL: Self = Self(1 << 10);
    /// When: [`Category::Time`]. GPS time goes with [`LOCATION`].
    ///
    /// [`LOCATION`]: Self::LOCATION
    pub const TIME: Self = Self(1 << 1);
    /// Tags the tag table does not know; not in [`ALL`], nor is
    /// [`IMAGES`].
    ///
    /// [`IMAGES`]: Self::IMAGES
    ///
    /// In a TIFF or raw file, an unknown tag in an image IFD may be needed to
    /// decode the image (DNG tags, for example).
    ///
    /// [`ALL`]: Self::ALL
    pub const UNKNOWN: Self = Self(1 << 11);

    /// Whether every group in `other` is in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether `self` names no group of metadata, so it strips nothing.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether these groups remove `tag`. The GPS IFD's unknown tags are
    /// removed with the IFD, by [`Exif::strip`].
    ///
    /// [`Exif::strip`]: crate::Exif::strip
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
    /// Removes the groups of metadata `what` names.
    ///
    /// Returns how many entries were removed, counting the thumbnail as one.
    ///
    /// ```
    /// use exifkit::tag::Orientation;
    /// use exifkit::{Exif, Strip, tag};
    ///
    /// let mut exif = Exif::new();
    /// exif.set(tag::MAKE, "Canon")?;
    /// exif.set(tag::DATE_TIME_ORIGINAL, "2024:05:01 12:00:00")?;
    /// exif.set(tag::ORIENTATION, Orientation::Normal)?;
    ///
    /// assert_eq!(exif.strip(Strip::DEVICE | Strip::TIME), 2);
    /// assert!(exif.get(tag::ORIENTATION)?.is_some());
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    pub fn strip(&mut self, what: Strip) -> usize {
        let mut removed = 0;
        if what.contains(Strip::IMAGES) {
            let images = self.remove_images();
            removed += images.entry_count() + usize::from(images.thumbnail.is_some());
        }
        if what.contains(Strip::THUMBNAIL) && self.remove_thumbnail() {
            removed += 1;
        }
        // Every GPS IFD, whole: every tag in one is a location, known or
        // not, and each page or SubIFD can have its own.
        if what.contains(Strip::LOCATION) {
            self.ifds.retain(|ifd| {
                let gps = matches!(ifd.kind, IfdKind::Gps(_));
                if gps {
                    removed += ifd.entries.len() + ifd.duplicates.len();
                }
                !gps
            });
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
