use alloc::string::String;
use alloc::vec;

use super::*;
use crate::ifd::IfdKind;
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
        exif.set_tag(tag, text).unwrap();
    }
    exif.set_tag(Tag::PIXEL_X_DIMENSION, 4000u32).unwrap();
    exif.set_tag(Tag::PIXEL_Y_DIMENSION, 3000u32).unwrap();
    exif.set_tag(Tag::SUBJECT_AREA, Value::Short([2000, 1500].into()))
        .unwrap();
    exif.set_tag(Tag::IMAGE_WIDTH, 4000u32).unwrap();
    exif.set_thumbnail(Some(vec![0xFF, 0xD8, 0xFF, 0xD9]));
    exif
}

fn now() -> DateTime {
    DateTime::parse("2026:12:08 18:30:00").unwrap().unwrap()
}

fn text(exif: &Exif, tag: Tag) -> Option<String> {
    exif.get_tag::<String>(tag).unwrap()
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
    assert_eq!(exif.get_tag::<u32>(Tag::IMAGE_WIDTH), Ok(Some(4000)));
}

#[test]
fn an_image_edit_with_a_size_records_it() {
    let mut exif = edited();
    exif.prepare_for_image_edit(&ImageEdit::new(now()).size(1600, 1200))
        .unwrap();
    assert_eq!(exif.get_tag::<u32>(Tag::PIXEL_X_DIMENSION), Ok(Some(1600)));
    assert_eq!(exif.get_tag::<u32>(Tag::PIXEL_Y_DIMENSION), Ok(Some(1200)));
    // How the pixels are stored is the encoder's to say.
    assert_eq!(exif.get_tag::<u32>(Tag::IMAGE_WIDTH), Ok(Some(4000)));
    assert!(exif.entry(Tag::SUBJECT_AREA).is_none());
}

/// The entries an edit must leave alone when it fails.
const KEPT_ON_FAILURE: [Tag; 7] = [
    Tag::DATE_TIME,
    Tag::SUB_SEC_TIME,
    Tag::OFFSET_TIME,
    Tag::METADATA_EDITING_SOFTWARE,
    Tag::IMAGE_EDITING_SOFTWARE,
    Tag::EXIF_VERSION,
    Tag::PIXEL_X_DIMENSION,
];

/// `edited`, with the parts of an older time and software already
/// recorded.
fn recorded() -> Exif {
    let mut exif = edited();
    exif.set_tag(Tag::SUB_SEC_TIME, "67").unwrap();
    exif.set_tag(Tag::OFFSET_TIME, "+01:00").unwrap();
    exif.set_tag(Tag::METADATA_EDITING_SOFTWARE, "Tagger 0.9")
        .unwrap();
    exif.set_tag(Tag::IMAGE_EDITING_SOFTWARE, "Painter 2")
        .unwrap();
    exif.set_tag(Tag::EXIF_VERSION, "0232").unwrap();
    exif
}

#[test]
fn a_rejected_metadata_edit_changes_nothing() {
    let mut exif = recorded();
    let before = exif.clone();
    assert!(matches!(
        exif.prepare_for_metadata_edit(now(), Some("Tag\0ger")),
        Err(crate::Error::InvalidValue {
            tag: Tag::METADATA_EDITING_SOFTWARE,
            ..
        })
    ));
    for tag in KEPT_ON_FAILURE {
        assert_eq!(exif.entry(tag), before.entry(tag), "{tag}");
    }
    assert_eq!(exif, before);
}

#[test]
fn a_rejected_image_edit_changes_nothing() {
    let mut exif = recorded();
    let before = exif.clone();
    let edit = ImageEdit::new(now())
        .software("Painter 3")
        .editor("Ja\0ne")
        .size(1600, 1200);
    assert!(matches!(
        exif.prepare_for_image_edit(&edit),
        Err(crate::Error::InvalidValue {
            tag: Tag::IMAGE_EDITOR,
            ..
        })
    ));
    for tag in KEPT_ON_FAILURE {
        assert_eq!(exif.entry(tag), before.entry(tag), "{tag}");
    }
    assert_eq!(exif.thumbnail(), before.thumbnail());
    assert_eq!(exif, before);
}

#[test]
fn an_image_edit_leaves_other_images_alone() {
    use crate::ifd::Entry;

    let mut exif = edited();
    for kind in [IfdKind::SubIfd(0), IfdKind::Chain(2)] {
        exif.ifd_mut(kind)
            .insert(Entry::new(
                Tag::PIXEL_X_DIMENSION,
                Value::Long([640].into()),
            ))
            .unwrap();
    }
    exif.prepare_for_image_edit(&ImageEdit::new(now())).unwrap();
    for kind in [IfdKind::Primary, IfdKind::EXIF] {
        let ifd = exif.ifd(kind).unwrap();
        assert!(ifd.entry(Tag::PIXEL_X_DIMENSION).is_none(), "{kind}");
    }
    for kind in [IfdKind::SubIfd(0), IfdKind::Chain(2)] {
        let ifd = exif.ifd(kind).unwrap();
        assert_eq!(
            ifd.entry(Tag::PIXEL_X_DIMENSION).map(|e| e.value()),
            Some(&Value::Long([640].into())),
            "{kind}"
        );
    }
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
