//! The Annex H post-processing rules, applied when software has edited
//! the metadata ([`Exif::prepare_for_metadata_edit`]) or the image
//! ([`Exif::prepare_for_image_edit`]).

use crate::error::Result;
use crate::exif::Exif;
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

    /// The edited image's width and height in pixels, recorded as
    /// `PixelXDimension` and `PixelYDimension`.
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
    /// Updates the metadata after an edit of the metadata alone, at `time`,
    /// following Exif Annex H (an informative guideline; see
    /// [`Rank`](crate::tag::Rank)). Nothing is applied unless this is
    /// called.
    ///
    /// Sets `DateTime`, `SubSecTime` and `OffsetTime` to `time` (Update 0:
    /// updated with every edit), and records the `software`, if given, as
    /// `MetadataEditingSoftware`.
    ///
    /// # Errors
    ///
    /// As [`Exif::set`], if `software` is not valid text for its tag.
    pub fn prepare_for_metadata_edit(
        &mut self,
        time: DateTime,
        software: Option<&str>,
    ) -> Result<()> {
        self.set_date_time(time)?;
        if let Some(software) = software {
            self.set(Tag::METADATA_EDITING_SOFTWARE, software)?;
        }
        Ok(())
    }

    /// Updates the metadata after an edit of the pixels, following Exif
    /// Annex H (an informative guideline; see [`Rank`](crate::tag::Rank)).
    /// Nothing is applied unless this is called.
    ///
    /// - Sets `DateTime`, `SubSecTime` and `OffsetTime` to the edit's time
    ///   (Update 0: updated with every edit).
    /// - Records the [software](ImageEdit::software) as
    ///   `ImageEditingSoftware` and the [editor](ImageEdit::editor) as
    ///   `ImageEditor`, if given.
    /// - Sets `PixelXDimension` and `PixelYDimension` to the
    ///   [size](ImageEdit::size), or without one removes them.
    /// - Removes the Update 0 tags that describe the old pixels and cannot
    ///   be recomputed here: `SubjectArea`, `SubjectLocation` (positions in
    ///   the old image) and `CompressedBitsPerPixel`.
    /// - Removes the IFD1 JPEG thumbnail, which shows the old pixels, as
    ///   [`Strip::THUMBNAIL`](crate::Strip::THUMBNAIL) does (set a new one
    ///   with [`Exif::set_thumbnail`]). Image data IFD1 holds in strips or
    ///   tiles stays, as it may be a TIFF page: remove IFD1 with
    ///   [`Exif::remove_ifd`] if it is a thumbnail of the old pixels too.
    ///
    /// Freeze tags (capture settings and time, location, `ImageUniqueID`)
    /// are left alone, as Annex H asks. So are the tags that say how the
    /// pixels are stored (`ImageWidth`, compression, strips, samples) or
    /// shown (orientation, color space, resolution): the encoder that
    /// writes the new pixels knows them; this crate does not.
    ///
    /// # Errors
    ///
    /// As [`Exif::set`], if a given name is not valid text for its tag.
    pub fn prepare_for_image_edit(&mut self, edit: &ImageEdit<'_>) -> Result<()> {
        self.set_date_time(edit.time)?;
        if let Some(software) = edit.software {
            self.set(Tag::IMAGE_EDITING_SOFTWARE, software)?;
        }
        if let Some(editor) = edit.editor {
            self.set(Tag::IMAGE_EDITOR, editor)?;
        }
        for tag in STALE_AFTER_IMAGE_EDIT {
            self.remove(tag);
        }
        if let Some((width, height)) = edit.size {
            self.set(Tag::PIXEL_X_DIMENSION, width)?;
            self.set(Tag::PIXEL_Y_DIMENSION, height)?;
        }
        self.strip(crate::Strip::THUMBNAIL);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec;

    use super::*;
    use crate::tag::Rank;
    use crate::value::Value;

    fn edited() -> Exif {
        let mut exif = Exif::new();
        for (tag, text) in [
            (Tag::MAKE, "Canon"),
            (Tag::IMAGE_UNIQUE_ID, "0123456789abcdef0123456789abcdef"),
            (Tag::DATE_TIME_ORIGINAL, "2024:05:01 12:00:00"),
            (Tag::DATE_TIME, "2024:05:01 12:00:00"),
        ] {
            exif.set(tag, text).unwrap();
        }
        exif.set(Tag::PIXEL_X_DIMENSION, 4000u32).unwrap();
        exif.set(Tag::PIXEL_Y_DIMENSION, 3000u32).unwrap();
        exif.set(Tag::SUBJECT_AREA, Value::Short(vec![2000, 1500]))
            .unwrap();
        exif.set(Tag::IMAGE_WIDTH, 4000u32).unwrap();
        exif.set_thumbnail(Some(vec![0xFF, 0xD8, 0xFF, 0xD9]));
        exif
    }

    fn now() -> DateTime {
        DateTime::parse("2026:12:08 18:30:00").unwrap().unwrap()
    }

    fn text(exif: &Exif, tag: Tag) -> Option<String> {
        exif.get::<String>(tag).unwrap()
    }

    #[test]
    fn a_metadata_edit_touches_only_the_time_and_software() {
        let mut exif = edited();
        let before = exif.clone();
        exif.prepare_for_metadata_edit(now(), Some("Tagger 1.0"))
            .unwrap();
        assert_eq!(exif.date_time(), Ok(Some(now())));
        assert_eq!(
            text(&exif, Tag::METADATA_EDITING_SOFTWARE).as_deref(),
            Some("Tagger 1.0")
        );
        for tag in [Tag::IMAGE_EDITOR, Tag::IMAGE_EDITING_SOFTWARE] {
            assert!(exif.entry(tag).is_none(), "{tag}");
        }
        for tag in [Tag::PIXEL_X_DIMENSION, Tag::SUBJECT_AREA, Tag::IMAGE_WIDTH] {
            assert_eq!(exif.entry(tag), before.entry(tag), "{tag}");
        }
        assert!(exif.thumbnail().is_some());
    }

    #[test]
    fn an_image_edit_drops_what_describes_the_old_pixels() {
        let mut exif = edited();
        let edit = ImageEdit::new(now()).software("Painter 3").editor("Jane");
        exif.prepare_for_image_edit(&edit).unwrap();
        assert_eq!(exif.date_time(), Ok(Some(now())));
        assert_eq!(
            text(&exif, Tag::IMAGE_EDITING_SOFTWARE).as_deref(),
            Some("Painter 3")
        );
        assert_eq!(text(&exif, Tag::IMAGE_EDITOR).as_deref(), Some("Jane"));
        for tag in STALE_AFTER_IMAGE_EDIT {
            assert!(exif.entry(tag).is_none(), "{tag}");
            assert_eq!(tag.info().unwrap().rank(), Some(Rank::Update0), "{tag}");
        }
        assert!(exif.thumbnail().is_none());
        // Freeze tags stay.
        for tag in [Tag::MAKE, Tag::IMAGE_UNIQUE_ID, Tag::DATE_TIME_ORIGINAL] {
            assert!(exif.entry(tag).is_some(), "{tag}");
        }
        assert_eq!(exif.get::<u32>(Tag::IMAGE_WIDTH), Ok(Some(4000)));
    }

    #[test]
    fn an_image_edit_with_a_size_records_it() {
        let mut exif = edited();
        exif.prepare_for_image_edit(&ImageEdit::new(now()).size(1600, 1200))
            .unwrap();
        assert_eq!(exif.get::<u32>(Tag::PIXEL_X_DIMENSION), Ok(Some(1600)));
        assert_eq!(exif.get::<u32>(Tag::PIXEL_Y_DIMENSION), Ok(Some(1200)));
        // How the pixels are stored is the encoder's to say.
        assert_eq!(exif.get::<u32>(Tag::IMAGE_WIDTH), Ok(Some(4000)));
        assert!(exif.entry(Tag::SUBJECT_AREA).is_none());
    }

    #[test]
    fn ranks_follow_annex_h() {
        for (tag, rank) in [
            (Tag::IMAGE_UNIQUE_ID, Rank::Freeze0),
            (Tag::MAKE, Rank::Freeze1),
            (Tag::BODY_SERIAL_NUMBER, Rank::Freeze1),
            (Tag::DATE_TIME_ORIGINAL, Rank::Freeze2),
            (Tag::GPS_LATITUDE, Rank::Freeze2),
            (Tag::DATE_TIME, Rank::Update0),
            (Tag::OFFSET_TIME, Rank::Update0),
            (Tag::SUB_SEC_TIME, Rank::Update0),
            (Tag::LEARNING_OPT_OUT_IN, Rank::Update1),
            (Tag::METADATA_EDITING_SOFTWARE, Rank::Update1),
            (Tag::INTEROPERABILITY_INDEX, Rank::Update0),
        ] {
            assert_eq!(tag.info().unwrap().rank(), Some(rank), "{tag}");
        }
        assert_eq!(Tag::DOCUMENT_NAME.info().unwrap().rank(), None);
    }
}
