use alloc::format;

use super::Strip;
use crate::Exif;
use crate::ifd::{Entry, IfdKind, Owner};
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
        exif.set_tag(tag, value).unwrap();
    }
    exif.set_tag(Tag::ORIENTATION, 6u16).unwrap();
    exif.set_tag(Tag::EXIF_VERSION, Value::Undefined(b"0232".to_vec()))
        .unwrap();
    exif.set_tag(
        Tag::LEARNING_OPT_OUT_IN,
        Value::Undefined(alloc::vec![0, 1, 0, 1]),
    )
    .unwrap();
    exif.set_tag(Tag::EXPOSURE_TIME, crate::value::Rational::new(1, 250))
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
    assert!(exif.ifd(IfdKind::GPS).is_none());
    assert!(has(&exif, Tag::MAKE));
}

#[test]
fn location_removes_every_page_and_sub_ifd_gps_ifd() {
    // Each image's own GPS IFD is a location too; only IFD0's used to go.
    let mut exif = photo();
    exif.ifd_mut(IfdKind::Chain(2));
    exif.ifd_mut(IfdKind::SubIfd(0));
    for owner in [Owner::Chain(2), Owner::SubIfd(0)] {
        exif.ifd_mut(IfdKind::Gps(owner))
            .insert(Entry::new(
                Tag::GPS_LATITUDE_REF,
                Value::Ascii(b"S\0".to_vec()),
            ))
            .unwrap();
    }
    assert_eq!(exif.strip(Strip::LOCATION), 4);
    assert!(
        exif.ifds()
            .iter()
            .all(|ifd| !matches!(ifd.kind(), IfdKind::Gps(_)))
    );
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
        assert_eq!(
            Strip::ALL.contains(flag),
            flag != Strip::UNKNOWN && flag != Strip::IMAGES,
            "{name}"
        );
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

/// A JPEG's Exif with every kind of image: IFD0 pointing at a preview by
/// strips and by a JPEG (one copy repeated), its Exif IFD holding a
/// misplaced tile reference and a SubIFD, a held thumbnail in IFD1 with its
/// own Exif IFD, and page 2 with a GPS IFD.
fn with_images() -> Exif {
    let long = |tag, v| Entry::new(tag, Value::Long(alloc::vec![v]));
    let mut exif = photo();
    let ifd0 = exif.ifd_mut(IfdKind::Primary);
    ifd0.entries.extend([
        long(Tag::STRIP_OFFSETS, 100),
        long(Tag::STRIP_BYTE_COUNTS, 50),
        long(Tag::JPEG_INTERCHANGE_FORMAT, 200),
        long(Tag::JPEG_INTERCHANGE_FORMAT_LENGTH, 20),
    ]);
    ifd0.duplicates.push(long(Tag::STRIP_OFFSETS, 100));
    ifd0.normalize();
    exif.ifd_mut(IfdKind::EXIF)
        .entries
        .push(long(Tag::TILE_OFFSETS, 300));
    exif.insert_ifd(crate::ifd::Ifd::sub_ifd(0, IfdKind::EXIF).unwrap());
    exif.ifd_mut(IfdKind::Exif(Owner::Thumbnail))
        .insert(Entry::new(
            Tag::EXPOSURE_TIME,
            Value::Rational(alloc::vec![crate::value::Rational::new(1, 2)]),
        ))
        .unwrap();
    exif.ifd_mut(IfdKind::Chain(2))
        .insert(Entry::new(Tag::IMAGE_WIDTH, Value::Short(alloc::vec![8])))
        .unwrap();
    exif.ifd_mut(IfdKind::Gps(Owner::Chain(2)));
    exif
}

#[test]
fn images_go_every_one_and_ifd0s_data_with_them() {
    let mut exif = with_images();
    assert!(exif.has_images());
    let removed = exif.remove_images();
    let kinds: alloc::vec::Vec<_> = removed.ifds.iter().map(|ifd| ifd.kind()).collect();
    assert_eq!(
        kinds,
        [
            IfdKind::Thumbnail,
            IfdKind::Chain(2),
            IfdKind::Exif(Owner::Thumbnail),
            IfdKind::Gps(Owner::Chain(2)),
            IfdKind::SubIfd(0),
        ]
    );
    assert!(removed.thumbnail.is_some());
    let tags: alloc::vec::Vec<_> = removed.data_references.iter().map(Entry::tag).collect();
    assert_eq!(
        tags,
        [
            Tag::STRIP_OFFSETS,
            Tag::STRIP_BYTE_COUNTS,
            Tag::JPEG_INTERCHANGE_FORMAT,
            Tag::JPEG_INTERCHANGE_FORMAT_LENGTH,
            Tag::STRIP_OFFSETS,
            Tag::TILE_OFFSETS,
        ]
    );
    // IFD1's Compression, IFD1's Exif ExposureTime, page 2's ImageWidth,
    // and the six references.
    assert_eq!(removed.entry_count(), 2 + 6);
    assert!(!exif.has_images());
    assert_eq!(exif.unlinked(), None);
    // IFD0's set keeps everything else.
    assert!(has(&exif, Tag::MAKE));
    assert!(has(&exif, Tag::ORIENTATION));
    assert!(exif.ifd(IfdKind::GPS).is_some());
    // Nothing is left to remove.
    assert!(exif.remove_images().is_empty());
}

#[test]
fn images_is_a_strip_group_outside_all() {
    let mut exif = with_images();
    let mut by_method = exif.clone();
    let removed = by_method.remove_images();
    // The entries, and the thumbnail as one.
    assert_eq!(exif.strip(Strip::IMAGES), removed.entry_count() + 1);
    assert_eq!(exif, by_method);
    assert_eq!(format!("{:?}", Strip::IMAGES), "Strip(IMAGES)");
    // `ALL` keeps the pages, SubIFDs and IFD0's data, taking only the
    // thumbnail.
    let mut exif = with_images();
    exif.strip(Strip::ALL);
    assert!(exif.has_images());
    assert!(exif.thumbnail().is_none());
    assert!(exif.ifd(IfdKind::Chain(2)).is_some());
    assert!(
        exif.ifd(IfdKind::Primary)
            .unwrap()
            .entry(Tag::STRIP_OFFSETS)
            .is_some()
    );
}

#[test]
fn a_block_without_images_has_none() {
    let mut exif = photo();
    exif.set_thumbnail(None);
    exif.remove_ifd(IfdKind::Thumbnail);
    assert!(!exif.has_images());
    assert!(exif.remove_images().is_empty());
    assert!(Tag::STRIP_OFFSETS.is_data_reference());
    assert!(!Tag::ORIENTATION.is_data_reference());
}
