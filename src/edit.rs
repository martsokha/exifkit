//! The Annex H post-processing rules, applied when software has edited
//! the metadata ([`Exif::prepare_for_metadata_edit`]) or the image
//! ([`Exif::prepare_for_image_edit`]).

use alloc::vec::Vec;

use crate::error::Result;
use crate::exif::Exif;
use crate::ifd::IfdKind;
use crate::tag::Tag;
use crate::value::DateTime;

/// What an edit of the pixels did, for [`Exif::prepare_for_image_edit`].
///
/// ```
/// use exifkit::value::DateTime;
/// use exifkit::{Exif, ImageEdit};
///
/// let now = DateTime::parse("2026:12:08 18:30:00")?.unwrap();
/// let mut exif = Exif::new();
/// let edit = ImageEdit::new(now).software("MyEditor 2.1").size(1600, 1200);
/// exif.prepare_for_image_edit(&edit)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageEdit<'a> {
    time: DateTime,
    software: Option<&'a str>,
    editor: Option<&'a str>,
    size: Option<(u32, u32)>,
}

impl<'a> ImageEdit<'a> {
    /// An edit of the pixels, made at `time`.
    #[must_use]
    pub const fn new(time: DateTime) -> Self {
        Self {
            time,
            software: None,
            editor: None,
            size: None,
        }
    }

    /// The software that made the edit, recorded as `ImageEditingSoftware`.
    #[must_use]
    pub const fn software(mut self, name: &'a str) -> Self {
        self.software = Some(name);
        self
    }

    /// The person who edited the image, recorded as `ImageEditor`.
    #[must_use]
    pub const fn editor(mut self, name: &'a str) -> Self {
        self.editor = Some(name);
        self
    }

    /// The edited image's width and height in pixels.
    ///
    /// They are recorded as `PixelXDimension` and `PixelYDimension`.
    #[must_use]
    pub const fn size(mut self, width: u32, height: u32) -> Self {
        self.size = Some((width, height));
        self
    }
}

/// Update 0 tags an image edit leaves stale and this crate cannot
/// recompute from the metadata: removed unless [`ImageEdit::size`] gives
/// the dimensions.
const STALE_AFTER_IMAGE_EDIT: [Tag; 5] = [
    Tag::PIXEL_X_DIMENSION,
    Tag::PIXEL_Y_DIMENSION,
    Tag::SUBJECT_AREA,
    Tag::SUBJECT_LOCATION,
    Tag::COMPRESSED_BITS_PER_PIXEL,
];

impl Exif {
    /// Updates the metadata after an edit of the metadata alone, at `time`.
    ///
    /// Follows Exif Annex H (an informative guideline; see [`Rank`]). Nothing
    /// is applied unless this is called.
    ///
    /// Sets `DateTime`, `SubSecTime` and `OffsetTime` to `time` (Update 0:
    /// updated with every edit), and records the `software`, if given, as
    /// `MetadataEditingSoftware`.
    ///
    /// # Errors
    ///
    /// As [`Exif::set`], if `software` is not valid text for its tag;
    /// nothing is changed then.
    ///
    /// [`Rank`]: crate::tag::Rank
    pub fn prepare_for_metadata_edit(
        &mut self,
        time: DateTime,
        software: Option<&str>,
    ) -> Result<()> {
        // Check the name first, so a failure changes nothing.
        let cx = self.context();
        let software = software
            .map(|name| Self::checked(cx, Tag::METADATA_EDITING_SOFTWARE, name))
            .transpose()?;
        self.set_date_time(time)?;
        if let Some(software) = software {
            self.set_tag(Tag::METADATA_EDITING_SOFTWARE, software)?;
        }
        Ok(())
    }

    /// Updates the metadata after an edit of the pixels.
    ///
    /// Follows Exif Annex H (an informative guideline; see [`Rank`]). Nothing
    /// is applied unless this is called.
    ///
    /// - Sets `DateTime`, `SubSecTime` and `OffsetTime` to the edit's time
    ///   (Update 0: updated with every edit).
    /// - Records the [software] as `ImageEditingSoftware` and the [editor] as
    ///   `ImageEditor`, if given.
    /// - Sets `PixelXDimension` and `PixelYDimension` to the [size], or without
    ///   one removes them.
    /// - Removes the Update 0 tags that describe the old pixels and cannot
    ///   be recomputed here: `SubjectArea`, `SubjectLocation` (positions in
    ///   the old image) and `CompressedBitsPerPixel`.
    ///
    /// Tags are removed from the main image only (IFD0 and the Exif IFD):
    /// a SubIFD or later page describes other pixels.
    /// - Removes the IFD1 JPEG thumbnail, which shows the old pixels, as
    ///   [`Strip::THUMBNAIL`] does (set a new one with
    ///   [`Exif::set_thumbnail`]). Image data IFD1 holds in strips or tiles
    ///   stays, as it may be a TIFF page: remove IFD1 with [`Exif::remove_ifd`]
    ///   if it is a thumbnail of the old pixels too.
    ///
    /// Freeze tags (capture settings and time, location, `ImageUniqueID`)
    /// are left alone, as Annex H asks. So are the tags that say how the
    /// pixels are stored (`ImageWidth`, compression, strips, samples) or
    /// shown (orientation, color space, resolution): the encoder that
    /// writes the new pixels knows them; this crate does not.
    ///
    /// # Errors
    ///
    /// As [`Exif::set`], if a given name is not valid text for its tag;
    /// nothing is changed then.
    ///
    /// [`Rank`]: crate::tag::Rank
    /// [software]: ImageEdit::software
    /// [editor]: ImageEdit::editor
    /// [size]: ImageEdit::size
    /// [`Strip::THUMBNAIL`]: crate::Strip::THUMBNAIL
    pub fn prepare_for_image_edit(&mut self, edit: &ImageEdit<'_>) -> Result<()> {
        // Check every value first, so a failure changes nothing.
        let cx = self.context();
        let mut values = Vec::new();
        for (tag, name) in [
            (Tag::IMAGE_EDITING_SOFTWARE, edit.software),
            (Tag::IMAGE_EDITOR, edit.editor),
        ] {
            if let Some(name) = name {
                values.push((tag, Self::checked(cx, tag, name)?));
            }
        }
        if let Some((width, height)) = edit.size {
            values.push((
                Tag::PIXEL_X_DIMENSION,
                Self::checked(cx, Tag::PIXEL_X_DIMENSION, width)?,
            ));
            values.push((
                Tag::PIXEL_Y_DIMENSION,
                Self::checked(cx, Tag::PIXEL_Y_DIMENSION, height)?,
            ));
        }
        self.set_date_time(edit.time)?;
        // Only the main image's: another page describes other pixels.
        for ifd in &mut self.ifds {
            if matches!(ifd.kind(), IfdKind::Primary | IfdKind::EXIF) {
                for tag in STALE_AFTER_IMAGE_EDIT {
                    ifd.remove(tag);
                }
            }
        }
        for (tag, value) in values {
            self.set_tag(tag, value)?;
        }
        self.strip(crate::Strip::THUMBNAIL);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
