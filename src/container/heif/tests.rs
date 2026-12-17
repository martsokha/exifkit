use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::container::bmff::{BmffBox, Boxes};
use crate::container::{Slice, splice};
use crate::diagnostic::DiagnosticKind;
use crate::test_util::files::heif::{File, Item, full};
use crate::test_util::files::{EMPTY_TIFF, ORIENTED_TIFF, bx, contains};

/// Pixels of the primary item.
const PIXELS: &[u8] = b"pixels of the primary image";

/// A file with a primary image (item 1) and `more` items, each linked
/// to it by `cdsc`.
fn heif(more: Vec<Item>) -> File {
    let refs = more.iter().map(|i| (*b"cdsc", i.id, vec![1])).collect();
    let mut items = vec![Item::new(1, b"hvc1", PIXELS)];
    items.extend(more);
    File {
        refs,
        ..File::new(items)
    }
}

fn find(data: &[u8]) -> (Located, Diagnostics) {
    let mut diagnostics = Diagnostics::default();
    let located = Heif::open(&mut Slice(data), crate::Limits::DEFAULT)
        .locate(&mut diagnostics, ImageDataScan::WhenMissing)
        .unwrap();
    (located, diagnostics)
}

fn kinds(diagnostics: &Diagnostics) -> Vec<DiagnosticKind> {
    diagnostics.iter().map(|d| d.kind).collect()
}

/// The data of item `id` in `file`, as its location says.
fn item_data(file: &[u8], id: u32) -> Vec<u8> {
    let meta = meta_of(file);
    let location = meta.location(id).unwrap();
    meta.extents(location, file.len() as u64)
        .unwrap()
        .into_iter()
        .flat_map(|r| file[r.start as usize..r.end as usize].to_vec())
        .collect()
}

/// Where `needle` starts in `data`.
fn contains_at(data: &[u8], needle: &[u8]) -> usize {
    data.windows(needle.len())
        .position(|w| w == needle)
        .unwrap()
}

/// The parsed `meta` box of `file`.
fn meta_of(file: &[u8]) -> Meta {
    let meta_box = Boxes::new(0..file.len() as u64)
        .find(&mut Slice(file), b"meta")
        .unwrap()
        .unwrap();
    Meta::read(&mut Slice(file), meta_box, &crate::Limits::DEFAULT)
        .unwrap()
        .0
}

/// The top-level boxes of `file`.
fn top(file: &[u8]) -> Vec<BmffBox> {
    let (boxes, broken) = Boxes::new(0..file.len() as u64)
        .collect(&mut Slice(file))
        .unwrap();
    assert_eq!(broken, None);
    boxes
}

mod read {
    use super::*;

    #[test]
    fn reads_the_exif_item_in_place() {
        let data = heif(vec![Item::exif(2, ORIENTED_TIFF)]).build();
        let block = crate::container::exif(&data).unwrap().unwrap();
        assert!(matches!(block, alloc::borrow::Cow::Borrowed(_)));
        assert_eq!(&*block, ORIENTED_TIFF);
        let (exif, diagnostics) = crate::ExifReader::new().read(&data).unwrap();
        assert!(diagnostics.is_empty());
        assert_eq!(
            exif.get_tag::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
            Some(6)
        );
        #[cfg(feature = "std")]
        assert_eq!(
            crate::ExifReader::new()
                .read_from(std::io::Cursor::new(&data))
                .unwrap()
                .0,
            exif
        );
    }

    #[test]
    fn skips_the_bytes_the_tiff_header_offset_covers() {
        let mut payload = 6u32.to_be_bytes().to_vec();
        payload.extend_from_slice(b"Exif\0\0");
        payload.extend_from_slice(ORIENTED_TIFF);
        let data = heif(vec![Item::new(2, b"Exif", &payload)]).build();
        assert_eq!(
            crate::container::exif(&data).unwrap().as_deref(),
            Some(ORIENTED_TIFF)
        );
    }

    #[test]
    fn reads_exif_in_idat_and_joins_extents() {
        for item in [
            Item::exif(2, ORIENTED_TIFF).in_idat(),
            Item::exif(2, ORIENTED_TIFF).split(3),
            Item::exif(2, ORIENTED_TIFF).in_idat().split(2),
        ] {
            let data = heif(vec![item]).build();
            assert_eq!(
                crate::container::exif(&data).unwrap().as_deref(),
                Some(ORIENTED_TIFF)
            );
        }
        // A joined payload is decoded: its problems are at its item.
        let data = heif(vec![Item::exif(2, ORIENTED_TIFF).split(3)]).build();
        let (located, _) = find(&data);
        assert_eq!(located.encoding, Encoding::Joined);
        assert_eq!(located.extents.len(), 3);
        assert!(located.holder.is_some());
    }

    #[test]
    fn the_item_describing_the_primary_item_is_read_the_others_reported() {
        let mut file = heif(vec![
            Item::exif(2, EMPTY_TIFF),
            Item::exif(3, ORIENTED_TIFF),
        ]);
        // Only item 3 describes the primary image.
        file.refs.retain(|(_, from, _)| *from == 3);
        let data = file.build();
        assert_eq!(
            crate::container::exif(&data).unwrap().as_deref(),
            Some(ORIENTED_TIFF)
        );
        let (_, diagnostics) = find(&data);
        assert_eq!(kinds(&diagnostics), [DiagnosticKind::DuplicateExif]);
        let item2 = meta_of(&data).iinf.unwrap().entries[1].b.start;
        assert_eq!(diagnostics.iter().next().unwrap().offset, Some(item2));
        // With none describing it, the first.
        file.refs.clear();
        assert_eq!(
            crate::container::exif(&file.build()).unwrap().as_deref(),
            Some(EMPTY_TIFF)
        );
    }

    #[test]
    fn data_built_from_other_items_is_unsupported() {
        let mut item = Item::exif(2, ORIENTED_TIFF);
        item.method = 2;
        let data = heif(vec![item]).build();
        assert!(matches!(
            crate::container::exif(&data),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn a_cut_item_is_read_as_far_as_it_goes() {
        let data = heif(vec![Item::exif(2, ORIENTED_TIFF)]).build();
        // The Exif data is last: cut its last 4 bytes.
        let cut = &data[..data.len() - 4];
        let (located, diagnostics) = find(cut);
        assert_eq!(kinds(&diagnostics), [DiagnosticKind::TruncatedContainer]);
        let range = located.exif.unwrap();
        assert_eq!(
            &cut[range.start as usize..range.end as usize],
            &ORIENTED_TIFF[..ORIENTED_TIFF.len() - 4]
        );
    }

    #[test]
    fn an_offset_past_the_data_is_reported() {
        let mut payload = 100u32.to_be_bytes().to_vec();
        payload.extend_from_slice(ORIENTED_TIFF);
        let data = heif(vec![Item::new(2, b"Exif", &payload)]).build();
        let (located, diagnostics) = find(&data);
        assert_eq!(located.exif, None);
        assert_eq!(kinds(&diagnostics), [DiagnosticKind::InvalidExifOffset]);
        assert!(matches!(
            crate::ExifReader::new().read(&data),
            Err(Error::NoExif)
        ));
    }

    #[test]
    fn a_broken_box_in_meta_ends_what_is_read() {
        let mut data = heif(vec![Item::exif(2, ORIENTED_TIFF)]).build();
        // `iref`, last in `meta`, claims more than `meta` holds: the items
        // and their locations before it are read, the rest reported.
        let iref = meta_of(&data).iref.unwrap().b.start as usize;
        data[iref..iref + 4].copy_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
        let (located, diagnostics) = find(&data);
        assert_eq!(kinds(&diagnostics), [DiagnosticKind::TruncatedContainer]);
        assert_eq!(diagnostics.iter().next().unwrap().offset, Some(iref as u64));
        let range = located.exif.unwrap();
        assert_eq!(
            &data[range.start as usize..range.end as usize],
            ORIENTED_TIFF
        );
    }

    #[test]
    fn a_file_cut_in_its_last_meta_box_keeps_its_exif() {
        // The Exif data is in `idat`, before `iprp`; the file ends one byte
        // into `iprp`'s last `ipma` entry. What came before reads, and the
        // cut is reported.
        let mut file = heif(vec![Item::exif(2, ORIENTED_TIFF).in_idat()]);
        file.properties = vec![bx(b"colr", b"nclx\0\x01\0\x01\0\x01\0")];
        file.associations = vec![(1, vec![1]), (2, vec![1])];
        let data = file.build();
        let meta_end = meta_of(&data).b.end as usize;
        let cut = &data[..meta_end - 1];
        let check = |(exif, diagnostics): (crate::Exif, Diagnostics)| {
            assert_eq!(
                exif.get_tag::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
                Some(6)
            );
            assert!(
                diagnostics
                    .iter()
                    .any(|d| d.kind == DiagnosticKind::TruncatedContainer)
            );
        };
        check(crate::ExifReader::new().read(cut).unwrap());
        #[cfg(feature = "std")]
        check(
            crate::ExifReader::new()
                .read_from(std::io::Cursor::new(cut))
                .unwrap(),
        );
        // The writer still refuses a cut `meta`.
        assert!(matches!(
            splice(cut, Some(EMPTY_TIFF)),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    fn a_split_item_with_a_bad_offset_reads_as_no_exif() {
        let mut payload = 100u32.to_be_bytes().to_vec();
        payload.extend_from_slice(ORIENTED_TIFF);
        let data = heif(vec![Item::new(2, b"Exif", &payload).split(2)]).build();
        assert_eq!(crate::container::exif(&data).unwrap(), None);
        // Found when locating, as for an item in one piece.
        let (located, diagnostics) = find(&data);
        assert_eq!(located.exif, None);
        assert_eq!(kinds(&diagnostics), [DiagnosticKind::InvalidExifOffset]);
    }

    #[test]
    fn a_split_item_is_limited_by_its_tiff_block() {
        // The block alone counts, as for an item in one piece: not the
        // offset, nor the bytes it skips. Padded past the `meta` box, whose
        // tables the limit covers too.
        let tiff = [ORIENTED_TIFF, &[0; 1024]].concat();
        let mut payload = 6u32.to_be_bytes().to_vec();
        payload.extend_from_slice(b"Exif\0\0");
        payload.extend_from_slice(&tiff);
        let limits = crate::Limits {
            max_metadata: tiff.len(),
            ..crate::Limits::DEFAULT
        };
        for pieces in [1, 2, 5] {
            let data = heif(vec![Item::new(2, b"Exif", &payload).split(pieces)]).build();
            let (exif, _) = crate::ExifReader::new().limits(limits).read(&data).unwrap();
            assert_eq!(
                exif.get_tag::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
                Some(6)
            );
        }
    }

    #[test]
    fn an_extent_past_the_end_of_idat_is_reported() {
        let data = heif(vec![Item::exif(2, ORIENTED_TIFF).in_idat()]).build();
        // Its length, 4 + the block, made 10 bytes longer than `idat` holds.
        let len = (4 + ORIENTED_TIFF.len()) as u32;
        let iloc = meta_of(&data).iloc.unwrap().b;
        let at = contains_at(
            &data[iloc.start as usize..],
            &[&0u32.to_be_bytes()[..], &len.to_be_bytes()].concat(),
        ) + iloc.start as usize
            + 4;
        let mut long = data.clone();
        long[at..at + 4].copy_from_slice(&(len + 10).to_be_bytes());
        let (located, diagnostics) = find(&long);
        assert_eq!(kinds(&diagnostics), [DiagnosticKind::TruncatedContainer]);
        assert!(located.exif.is_some());
    }

    #[test]
    fn a_broken_box_inside_a_child_of_meta_is_reported() {
        let mut data = heif(vec![Item::exif(2, ORIENTED_TIFF)]).build();
        // The first `infe` claims more than `iinf` holds.
        let infe = meta_of(&data).iinf.unwrap().children[0].start as usize;
        data[infe..infe + 4].copy_from_slice(&0x7FFFu32.to_be_bytes());
        let (_, diagnostics) = find(&data);
        assert_eq!(kinds(&diagnostics), [DiagnosticKind::TruncatedContainer]);
        assert_eq!(diagnostics.iter().next().unwrap().offset, Some(infe as u64));
        assert!(matches!(
            crate::container::remove_exif(&data),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    fn iloc_holds_no_more_extents_than_bytes() {
        // Every field 0 bytes wide: each item's 65535 extents take none.
        let mut iloc = vec![0, 0];
        let items = 100u16;
        iloc.extend_from_slice(&items.to_be_bytes());
        for id in 1..=items {
            iloc.extend_from_slice(&id.to_be_bytes());
            iloc.extend_from_slice(&[0, 0]);
            iloc.extend_from_slice(&u16::MAX.to_be_bytes());
        }
        let mut data = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
        data.extend(full(b"meta", 0, 0, &full(b"iloc", 0, 0, &iloc)));
        let meta = top(&data)[1].clone();
        assert!(matches!(
            Meta::read(&mut Slice(&data), meta, &crate::Limits::DEFAULT),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    fn tables_of_more_items_than_allowed_are_refused() {
        // The primary image, the Exif item and an XMP one.
        let data = heif(vec![
            Item::exif(2, ORIENTED_TIFF),
            Item::new(3, b"mime", b"<x:xmpmeta/>"),
        ])
        .build();
        let reader = |max| crate::ExifReader::new().limits(crate::Limits::DEFAULT.max_items(max));
        assert!(matches!(
            reader(2).read(&data),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::Items))
        ));
        let (exif, _) = reader(3).read(&data).unwrap();
        // The writer reads the file within its own limits.
        let writer = |max| crate::ExifWriter::new().limits(crate::Limits::DEFAULT.max_items(max));
        assert!(matches!(
            writer(2).write(&exif, &data),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::Items))
        ));
        assert!(writer(3).write(&exif, &data).is_ok());
        // The reader's `max_metadata` covers the `meta` box too: the Exif
        // block alone would fit.
        assert!(ORIENTED_TIFF.len() < 128);
        let small = crate::Limits::DEFAULT.max_metadata(128);
        assert!(matches!(
            crate::ExifReader::new().limits(small).read(&data),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::Metadata))
        ));
    }

    #[test]
    fn an_iloc_count_over_the_limit_is_refused_before_its_items() {
        // Version 2, declaring u32::MAX items, with a base offset size no
        // item could be read with: the count alone is refused, and no room
        // is taken for it.
        let mut iloc = vec![0x44, 0x90];
        iloc.extend_from_slice(&u32::MAX.to_be_bytes());
        iloc.extend_from_slice(&[0; 64]);
        let mut data = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
        data.extend(full(b"meta", 0, 0, &full(b"iloc", 2, 0, &iloc)));
        let meta = top(&data)[1].clone();
        assert!(matches!(
            Meta::read(&mut Slice(&data), meta.clone(), &crate::Limits::DEFAULT),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::Items))
        ));
        // Allowed them, it is malformed at its first item.
        let unlimited = crate::Limits::DEFAULT.max_items(u32::MAX);
        assert!(matches!(
            Meta::read(&mut Slice(&data), meta, &unlimited),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    fn a_broken_infe_counts_toward_the_limit() {
        // An `iinf` of three empty `infe` boxes: none can be read, but each
        // is kept, so each counts.
        let infes = [bx(b"infe", &[]), bx(b"infe", &[]), bx(b"infe", &[])].concat();
        let mut data = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
        data.extend(full(
            b"meta",
            0,
            0,
            &full(b"iinf", 0, 0, &[&[0, 3][..], &infes].concat()),
        ));
        let meta = top(&data)[1].clone();
        let read = |max| {
            Meta::read(
                &mut Slice(&data),
                meta.clone(),
                &crate::Limits::DEFAULT.max_items(max),
            )
        };
        assert!(matches!(
            read(2),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::Items))
        ));
        assert!(read(3).is_ok());
    }

    #[test]
    #[cfg(feature = "std")]
    fn idat_is_not_read_to_find_exif() {
        // A large grid in `idat`, the Exif item in `mdat`.
        let data = heif(vec![
            Item::new(2, b"grid", &vec![7; 1 << 20]).in_idat(),
            Item::exif(3, ORIENTED_TIFF),
        ])
        .build();
        let mut stream = crate::test_util::streams::CountedStream::new(&data);
        let (exif, _) = crate::ExifReader::new().read_from(&mut stream).unwrap();
        assert_eq!(
            exif.get_tag::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
            Some(6)
        );
        assert!(
            stream.bytes_read() < 64 * 1024,
            "read {}",
            stream.bytes_read()
        );
    }

    #[test]
    fn a_meta_box_past_the_end_of_the_file_is_reported() {
        // Every item in `idat`, so `meta` can end the file: then it claims
        // 8 bytes more than there are, its children whole.
        let mut file = heif(vec![Item::exif(2, ORIENTED_TIFF).in_idat()]);
        file.items[0] = Item::new(1, b"hvc1", PIXELS).in_idat();
        let data = file.build();
        let meta = top(&data)[1].clone();
        let mut cut = data[..meta.end as usize].to_vec();
        let size = (meta.end - meta.start + 8) as u32;
        cut[meta.start as usize..meta.start as usize + 4].copy_from_slice(&size.to_be_bytes());
        let (located, diagnostics) = find(&cut);
        assert_eq!(kinds(&diagnostics), [DiagnosticKind::TruncatedContainer]);
        assert_eq!(diagnostics.iter().next().unwrap().offset, Some(meta.start));
        assert!(located.exif.is_some());
        assert!(crate::ExifReader::new().strict(true).read(&cut).is_err());
    }

    #[test]
    fn a_minimized_file_is_unsupported() {
        let mut data = bx(b"ftyp", b"mif3avif");
        data.extend(bx(b"mini", &[0; 16]));
        assert_eq!(Format::detect(&data), Some(Format::Heif));
        assert!(matches!(
            crate::container::exif(&data),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn reads_xmp_from_its_mime_item() {
        let packet = b"<x:xmpmeta/>";
        let data = heif(vec![Item::xmp(2, packet).split(2)]).build();
        assert_eq!(
            crate::container::xmp(&data).unwrap().as_deref(),
            Some(&packet[..])
        );
        let mut encoded = Item::xmp(2, packet);
        encoded.content_encoding = b"deflate";
        assert!(matches!(
            crate::container::xmp(&heif(vec![encoded]).build()),
            Err(Error::Unsupported { .. })
        ));
        // Another `mime` item is not XMP.
        let mut other = Item::xmp(2, packet);
        other.content_type = b"text/plain";
        assert_eq!(
            crate::container::xmp(&heif(vec![other]).build()).unwrap(),
            None
        );
    }

    #[test]
    fn reads_the_primary_items_icc_profile() {
        let colr = |kind: &[u8; 4], body: &[u8]| bx(b"colr", &[&kind[..], body].concat());
        let mut file = heif(Vec::new());
        file.properties = vec![
            colr(b"nclx", &[0; 7]),
            colr(b"prof", b"another profile"),
            colr(b"rICC", b"the primary's profile"),
        ];
        file.associations = vec![(1, vec![1, 0x83])];
        let data = file.build();
        assert_eq!(
            crate::container::icc_profile(&data).unwrap().as_deref(),
            Some(&b"the primary's profile"[..])
        );
        // Without an association, the first profile.
        file.associations.clear();
        assert_eq!(
            crate::container::icc_profile(&file.build())
                .unwrap()
                .as_deref(),
            Some(&b"another profile"[..])
        );
    }
}

mod write {
    use super::*;

    /// `data` with Exif written as `tiff`, after checking that the stream
    /// writer gives the same bytes.
    fn written(data: &[u8], tiff: Option<&[u8]>) -> Vec<u8> {
        let out = match tiff {
            Some(tiff) => splice(data, Some(tiff)).unwrap(),
            None => crate::container::remove_exif(data).unwrap(),
        };
        #[cfg(feature = "std")]
        if tiff.is_none() {
            let mut streamed = Vec::new();
            crate::container::remove_exif_stream(std::io::Cursor::new(data), &mut streamed)
                .unwrap();
            assert_eq!(streamed, out);
        }
        out
    }

    /// The bytes of a TIFF block holding an image description `len` bytes
    /// long.
    fn tiff_of(len: usize) -> Vec<u8> {
        let mut exif = crate::Exif::new();
        exif.insert(crate::ifd::Entry::new(
            crate::tag::Tag::IMAGE_DESCRIPTION,
            crate::value::Value::ascii(&"d".repeat(len)),
        ))
        .unwrap();
        crate::ExifWriter::new().encode(&exif).unwrap()
    }

    #[test]
    fn a_new_payload_takes_the_old_ones_place_and_later_data_moves() {
        for (grow, base) in [(100, 0), (0, 0), (100, 4)] {
            let mut file = heif(Vec::new());
            // The Exif data before the pixels, so they move.
            file.items = vec![Item::exif(2, ORIENTED_TIFF), Item::new(1, b"hvc1", PIXELS)];
            file.primary = 1;
            file.base_offset_size = base;
            let data = file.build();
            let tiff = tiff_of(grow);
            let out = written(&data, Some(&tiff));
            assert_eq!(
                crate::container::exif(&out).unwrap().as_deref(),
                Some(&tiff[..])
            );
            assert_eq!(item_data(&out, 1), PIXELS);
            // The `mdat` box grew by as much as the payload.
            let grown = tiff.len() as i64 - ORIENTED_TIFF.len() as i64;
            assert_eq!(out.len() as i64 - data.len() as i64, grown);
            let (old, new) = (&top(&data)[2], &top(&out)[2]);
            assert_eq!(
                (new.end - new.start) as i64,
                (old.end - old.start) as i64 + grown
            );
            // Nothing but the payload, `iloc` and the `mdat` size changed.
            assert_eq!(meta_of(&out).b.end, meta_of(&data).b.end);
        }
    }

    #[test]
    fn exif_in_idat_grows_idat_and_meta() {
        let file = heif(vec![
            Item::exif(2, ORIENTED_TIFF).in_idat(),
            Item::new(3, b"grid", b"grid data").in_idat(),
        ]);
        let data = file.build();
        let tiff = tiff_of(50);
        let out = written(&data, Some(&tiff));
        assert_eq!(
            crate::container::exif(&out).unwrap().as_deref(),
            Some(&tiff[..])
        );
        assert_eq!(item_data(&out, 3), b"grid data");
        assert_eq!(item_data(&out, 1), PIXELS);
        let grown = (tiff.len() - ORIENTED_TIFF.len()) as u64;
        let (old, new) = (meta_of(&data), meta_of(&out));
        assert_eq!(new.b.end - new.b.start, old.b.end - old.b.start + grown);
        let (old, new) = (old.idat.unwrap(), new.idat.unwrap());
        assert_eq!(new.end - new.start, old.end - old.start + grown);
    }

    #[test]
    fn extents_become_one() {
        let data = heif(vec![Item::exif(2, ORIENTED_TIFF).split(3)]).build();
        let out = written(&data, Some(EMPTY_TIFF));
        let meta = meta_of(&out);
        assert_eq!(meta.location(2).unwrap().extents.len(), 1);
        assert_eq!(
            crate::container::exif(&out).unwrap().as_deref(),
            Some(EMPTY_TIFF)
        );
        assert_eq!(item_data(&out, 1), PIXELS);
    }

    #[test]
    fn the_old_header_offset_and_what_it_covers_are_kept() {
        let mut payload = 6u32.to_be_bytes().to_vec();
        payload.extend_from_slice(b"Exif\0\0");
        payload.extend_from_slice(ORIENTED_TIFF);
        let data = heif(vec![Item::new(2, b"Exif", &payload)]).build();
        let out = written(&data, Some(EMPTY_TIFF));
        assert_eq!(item_data(&out, 2), [&payload[..10], EMPTY_TIFF].concat());
    }

    #[test]
    fn a_file_without_exif_gets_a_new_item() {
        let file = heif(vec![Item::xmp(2, b"<x/>")]);
        let data = file.build();
        let out = written(&data, Some(ORIENTED_TIFF));
        assert_eq!(
            crate::container::exif(&out).unwrap().as_deref(),
            Some(ORIENTED_TIFF)
        );
        let meta = meta_of(&out);
        let item = meta.iinf.as_ref().unwrap().entries.last().unwrap();
        assert_eq!((item.id, &item.kind), (3, b"Exif"));
        assert!(meta.describing_primary().contains(&3));
        // Its data is in a new `mdat` at the end; the rest moved past the
        // grown `meta`.
        let boxes = top(&out);
        assert_eq!(boxes.len(), 4);
        assert_eq!(boxes[3].data, {
            let r = meta
                .extents(meta.location(3).unwrap(), out.len() as u64)
                .unwrap();
            r[0].clone()
        });
        assert_eq!(item_data(&out, 1), PIXELS);
        assert_eq!(item_data(&out, 2), b"<x/>");
        // Removing it gives back the original.
        assert_eq!(written(&out, None), data);
    }

    #[test]
    fn removing_takes_the_item_and_every_byte_of_it() {
        let mut file = heif(vec![Item::exif(2, ORIENTED_TIFF), Item::xmp(3, b"<x/>")]);
        file.properties = vec![bx(b"irot", &[1])];
        file.associations = vec![(1, vec![1]), (2, vec![1])];
        let data = file.build();
        let out = written(&data, None);
        assert!(!contains(&out, ORIENTED_TIFF));
        // The payload, its `infe`, `iloc` entry, `cdsc` box and `ipma`
        // entry.
        let payload = 4 + ORIENTED_TIFF.len();
        assert_eq!(out.len(), data.len() - payload - 21 - 16 - 14 - 4);
        let meta = meta_of(&out);
        assert!(meta.location(2).is_none());
        assert!(
            meta.iinf
                .as_ref()
                .unwrap()
                .entries
                .iter()
                .all(|e| e.id != 2)
        );
        assert!(meta.iref.as_ref().unwrap().refs.iter().all(|r| r.from != 2));
        assert_eq!(
            meta.iprp.as_ref().unwrap().ipma[0].entries,
            [super::meta::IpmaEntry {
                item: 1,
                associations: smallvec::smallvec![1]
            }]
        );
        assert_eq!(item_data(&out, 1), PIXELS);
        assert_eq!(item_data(&out, 3), b"<x/>");
        assert!(matches!(
            crate::ExifReader::new().read(&out),
            Err(Error::NoExif)
        ));
        // Without Exif, nothing changes.
        assert_eq!(written(&out, None), out);
    }

    #[test]
    fn other_exif_items_are_removed_when_writing() {
        let data = heif(vec![
            Item::exif(2, EMPTY_TIFF),
            Item::exif(3, ORIENTED_TIFF),
        ])
        .build();
        let out = written(&data, Some(ORIENTED_TIFF));
        let meta = meta_of(&out);
        assert_eq!(meta.iinf.as_ref().unwrap().entries.len(), 2);
        let (_, diagnostics) = find(&out);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn iloc_fields_widen_to_hold_what_they_must() {
        // No extent offsets: each item's base offset says where it is, so
        // the new item's offset needs a field.
        let mut file = heif(Vec::new());
        file.offset_size = 0;
        file.base_offset_size = 4;
        let data = file.build();
        let out = written(&data, Some(ORIENTED_TIFF));
        assert_eq!(meta_of(&out).iloc.unwrap().offset_size, 4);
        assert_eq!(
            crate::container::exif(&out).unwrap().as_deref(),
            Some(ORIENTED_TIFF)
        );
        assert_eq!(item_data(&out, 1), PIXELS);
    }

    #[test]
    fn a_new_item_past_16_bits_widens_ids() {
        let mut file = heif(Vec::new());
        file.items[0].id = 0xFFFF;
        file.primary = 0xFFFF;
        let data = file.build();
        let out = written(&data, Some(ORIENTED_TIFF));
        let meta = meta_of(&out);
        assert_eq!(meta.iloc.as_ref().unwrap().version, 2);
        assert_eq!(meta.iref.as_ref().unwrap().version, 1);
        assert!(meta.describing_primary().contains(&0x1_0000));
        assert_eq!(
            crate::container::exif(&out).unwrap().as_deref(),
            Some(ORIENTED_TIFF)
        );
        assert_eq!(item_data(&out, 0xFFFF), PIXELS);
    }

    #[test]
    fn chunk_offsets_move_with_the_data() {
        // A track whose one chunk is the primary item's data, after the
        // `meta` box the new item grows.
        let data = heif(Vec::new()).build();
        let pixels = contains_at(&data, PIXELS) as u32;
        let mut with_moov = data.clone();
        with_moov.extend(moov(
            &[(b"stco", &[pixels])],
            1,
            Sizes::All(PIXELS.len() as u32),
        ));
        let out = written(&with_moov, Some(ORIENTED_TIFF));
        let moved = contains_at(&out, PIXELS) as u32;
        assert!(moved > pixels);
        // Past the type, version and flags, and entry count.
        let at = contains_at(&out, b"stco") + 12;
        assert_eq!(&out[at..at + 4], &moved.to_be_bytes());
        assert_eq!(written(&out, None), with_moov);
        // A track with two offset tables, as no track should have: both
        // move.
        let mut two = data.clone();
        let tables: [(&[u8; 4], &[u32]); 2] = [(b"stco", &[pixels]), (b"co64", &[pixels])];
        two.extend(moov(&tables, 1, Sizes::All(PIXELS.len() as u32)));
        let out = written(&two, Some(ORIENTED_TIFF));
        let moved = contains_at(&out, PIXELS) as u32;
        let at = contains_at(&out, b"stco") + 12;
        assert_eq!(&out[at..at + 4], &moved.to_be_bytes());
        let at = contains_at(&out, b"co64") + 12;
        assert_eq!(&out[at..at + 8], &u64::from(moved).to_be_bytes());
    }

    /// How a track's samples are sized.
    enum Sizes<'a> {
        /// One size for every sample (`stsz` without a table).
        All(u32),
        /// A size each (`stsz`).
        Each(&'a [u32]),
        /// A size each, in 8 bits (`stz2`).
        Compact(&'a [u8]),
        /// None: the track has no size table.
        Missing,
    }

    /// A `moov` box with one track: chunks at `offsets` (in an `stco` or
    /// `co64` table), `per_chunk` samples in each, sized as `sizes` says.
    fn moov(offsets: &[(&[u8; 4], &[u32])], per_chunk: u32, sizes: Sizes<'_>) -> Vec<u8> {
        let mut stbl = Vec::new();
        for &(kind, at) in offsets {
            let mut table = (at.len() as u32).to_be_bytes().to_vec();
            for &offset in at {
                match kind {
                    b"co64" => table.extend_from_slice(&u64::from(offset).to_be_bytes()),
                    _ => table.extend_from_slice(&offset.to_be_bytes()),
                }
            }
            stbl.extend(full(kind, 0, 0, &table));
        }
        let mut stsc = 1u32.to_be_bytes().to_vec();
        for value in [1, per_chunk, 1] {
            stsc.extend_from_slice(&value.to_be_bytes());
        }
        stbl.extend(full(b"stsc", 0, 0, &stsc));
        let samples = offsets[0].1.len() as u32 * per_chunk;
        match sizes {
            Sizes::All(size) => {
                let fields = [size.to_be_bytes(), samples.to_be_bytes()].concat();
                stbl.extend(full(b"stsz", 0, 0, &fields));
            }
            Sizes::Each(each) => {
                let mut fields = [0u32.to_be_bytes(), (each.len() as u32).to_be_bytes()].concat();
                for size in each {
                    fields.extend_from_slice(&size.to_be_bytes());
                }
                stbl.extend(full(b"stsz", 0, 0, &fields));
            }
            Sizes::Compact(each) => {
                let mut fields = vec![0, 0, 0, 8];
                fields.extend_from_slice(&(each.len() as u32).to_be_bytes());
                fields.extend_from_slice(each);
                stbl.extend(full(b"stz2", 0, 0, &fields));
            }
            Sizes::Missing => {}
        }
        bx(
            b"moov",
            &bx(b"trak", &bx(b"mdia", &bx(b"minf", &bx(b"stbl", &stbl)))),
        )
    }

    #[test]
    fn track_data_is_never_freed() {
        let data = heif(vec![Item::exif(2, ORIENTED_TIFF)]).build();
        let exif_at = meta_of(&data).location(2).unwrap().extents[0].offset as u32;
        let pixels = contains_at(&data, PIXELS) as u32;
        // The Exif item's payload: its offset, then the block.
        let payload = 4 + ORIENTED_TIFF.len() as u32;
        let refused = |moov: Vec<u8>| {
            let mut with_moov = data.clone();
            with_moov.extend(moov);
            for tiff in [None, Some(EMPTY_TIFF)] {
                let result = match tiff {
                    Some(tiff) => splice(&with_moov, Some(tiff)),
                    None => crate::container::remove_exif(&with_moov),
                };
                assert!(matches!(result, Err(Error::Unsupported { .. })), "{tiff:?}");
            }
        };
        // A chunk the payload is all of, one in a second chunk's second
        // sample, one at its last byte in a compact size table, and one in
        // a 64-bit offset table.
        refused(moov(&[(b"stco", &[exif_at])], 1, Sizes::All(payload)));
        refused(moov(
            &[(b"stco", &[pixels, exif_at - 2])],
            2,
            Sizes::Each(&[1, 1, 1, 3]),
        ));
        refused(moov(
            &[(b"stco", &[exif_at + payload - 1])],
            1,
            Sizes::Compact(&[1]),
        ));
        refused(moov(&[(b"co64", &[exif_at + 1])], 1, Sizes::All(1)));
        // One in a track's second offset table.
        refused(moov(
            &[(b"stco", &[pixels]), (b"stco", &[exif_at])],
            1,
            Sizes::All(1),
        ));
        // A track whose chunk lengths are not known.
        refused(moov(&[(b"stco", &[pixels])], 1, Sizes::Missing));
        // A chunk that ends where the payload starts is apart from it.
        let mut apart = data.clone();
        apart.extend(moov(&[(b"stco", &[exif_at - 1])], 1, Sizes::All(1)));
        assert!(splice(&apart, Some(EMPTY_TIFF)).is_ok());
        assert!(crate::container::remove_exif(&apart).is_ok());
    }

    #[test]
    fn extents_cut_to_one_empty_mdat_are_removed_once() {
        // Both extents of the Exif item point past the end of the file,
        // where an empty `mdat` ends it: cut to it, they would remove it
        // twice, and the new payload's offset would be 8 bytes short.
        let mut data = heif(vec![Item::exif(2, ORIENTED_TIFF).split(2)]).build();
        let meta = meta_of(&data);
        let iloc = meta.iloc.as_ref().unwrap().b.clone();
        // Past the end, once the empty `mdat` is appended.
        let end = data.len() as u32 + 8;
        for extent in &meta.location(2).unwrap().extents {
            // The extent's offset and length fields, as stored.
            let fields = [extent.offset as u32, extent.length as u32].map(u32::to_be_bytes);
            let at =
                contains_at(&data[iloc.start as usize..], &fields.concat()) + iloc.start as usize;
            data[at..at + 4].copy_from_slice(&end.to_be_bytes());
        }
        data.extend(bx(b"mdat", b""));
        let out = splice(&data, Some(EMPTY_TIFF)).unwrap();
        assert_eq!(
            crate::container::exif(&out).unwrap().as_deref(),
            Some(EMPTY_TIFF)
        );
        assert_eq!(item_data(&out, 2), [&[0u8; 4][..], EMPTY_TIFF].concat());
    }

    #[test]
    fn an_exif_item_without_a_location_gets_one() {
        // `iinf` lists the Exif item, `iloc` does not: the new payload must
        // be found, not only appended.
        let data = heif(vec![Item::exif(2, ORIENTED_TIFF)]).build();
        let meta = meta_of(&data);
        let iloc = meta.iloc.as_ref().unwrap();
        let mut without = data.clone();
        // The item count, after the version, flags and field sizes, made 1:
        // item 1's entry is all there is.
        let at = iloc.b.data.start as usize + 6;
        without[at..at + 2].copy_from_slice(&[0, 1]);
        assert!(meta_of(&without).location(2).is_none());
        let out = splice(&without, Some(EMPTY_TIFF)).unwrap();
        assert_eq!(
            crate::container::exif(&out).unwrap().as_deref(),
            Some(EMPTY_TIFF)
        );
    }

    #[test]
    fn redaction_zeroes_what_the_offset_skips() {
        // A payload whose offset skips JPEG's Exif header: the diff keeps
        // it, but redacting zeroes it, keeping the offset.
        let mut payload = 6u32.to_be_bytes().to_vec();
        payload.extend_from_slice(b"Exif\0\0");
        payload.extend_from_slice(ORIENTED_TIFF);
        let data = heif(vec![Item::new(2, b"Exif", &payload)]).build();
        let (exif, _) = crate::ExifReader::new().read(&data).unwrap();
        for (preserve, skipped) in [(true, b"Exif\0\0"), (false, &[0u8; 6])] {
            let out = crate::ExifWriter::new()
                .preserve_unreferenced(preserve)
                .write(&exif, &data)
                .unwrap();
            let written = item_data(&out, 2);
            assert_eq!(written[..4], 6u32.to_be_bytes(), "{preserve}");
            assert_eq!(&written[4..10], skipped, "{preserve}");
            let (back, _) = crate::ExifReader::new().read(&out).unwrap();
            assert_eq!(
                back.get_tag::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
                Some(6)
            );
        }
    }

    #[test]
    fn a_fragmented_file_is_not_changed() {
        // A fragment's offsets are its own: none could be moved with the
        // data, so neither writing nor removing goes ahead.
        for item in [Vec::new(), vec![Item::exif(2, ORIENTED_TIFF)]] {
            let mut data = heif(item).build();
            data.extend(bx(b"moof", &bx(b"mfhd", &[0; 8])));
            data.extend(bx(b"mdat", PIXELS));
            assert!(matches!(
                splice(&data, Some(EMPTY_TIFF)),
                Err(Error::Unsupported { .. })
            ));
            assert!(matches!(
                crate::container::remove_exif(&data),
                Err(Error::Unsupported { .. })
            ));
        }
    }

    #[test]
    fn data_shared_with_another_item_is_not_removed() {
        let data = heif(vec![
            Item::exif(2, ORIENTED_TIFF),
            Item::new(3, b"hvc1", b"more"),
        ])
        .build();
        // Point item 3 at the Exif data.
        let meta = meta_of(&data);
        let exif_at = meta.location(2).unwrap().extents[0].offset as u32;
        let item3_at = meta.location(3).unwrap().extents[0].offset as u32;
        let iloc = meta.iloc.unwrap().b;
        let mut shared = data.clone();
        let field = contains_at(&shared[iloc.start as usize..], &item3_at.to_be_bytes())
            + iloc.start as usize;
        shared[field..field + 4].copy_from_slice(&exif_at.to_be_bytes());
        assert!(matches!(
            crate::container::remove_exif(&shared),
            Err(Error::Unsupported { .. })
        ));
    }

    /// `data` with the 4 bytes of `old` in its `iloc` box set to `new`.
    fn patch_iloc(data: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
        let iloc = meta_of(data).iloc.unwrap().b;
        let at = contains_at(&data[iloc.start as usize..], old) + iloc.start as usize;
        let mut out = data.to_vec();
        out[at..at + new.len()].copy_from_slice(new);
        out
    }

    #[test]
    fn exif_data_must_be_item_data() {
        let file = heif(vec![Item::exif(2, ORIENTED_TIFF)]);
        let mut data = file.build();
        // A `moov` after `mdat`, its `free` box holding bytes.
        let free = data.len() + 16;
        data.extend(bx(b"moov", &bx(b"free", &[0; 40])));
        let at = meta_of(&data).location(2).unwrap().extents[0].offset as u32;
        let iloc = meta_of(&data).iloc.unwrap().b.start as u32;
        let mdat = top(&data)[2].start as u32;
        // Into `meta`, across `mdat`'s header, and inside a box in `moov`
        // (whose size the writer would not update).
        for bad in [iloc, mdat + 4, free as u32] {
            let moved = patch_iloc(&data, &at.to_be_bytes(), &bad.to_be_bytes());
            assert!(matches!(
                crate::container::remove_exif(&moved),
                Err(Error::Unsupported { .. })
            ));
            assert!(matches!(
                splice(&moved, Some(EMPTY_TIFF)),
                Err(Error::Unsupported { .. })
            ));
        }
        // Two Exif items whose data overlap.
        let data = heif(vec![
            Item::exif(2, ORIENTED_TIFF),
            Item::exif(3, EMPTY_TIFF),
        ])
        .build();
        let (at2, at3) = {
            let meta = meta_of(&data);
            let at = |id| meta.location(id).unwrap().extents[0].offset as u32;
            (at(2), at(3))
        };
        let overlapping = patch_iloc(&data, &at3.to_be_bytes(), &(at2 + 4).to_be_bytes());
        assert!(matches!(
            crate::container::remove_exif(&overlapping),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    fn a_base_inside_removed_data_still_finds_its_extent() {
        // Item 3's base points into the Exif data, its extent past it.
        let mut file = heif(vec![
            Item::exif(2, ORIENTED_TIFF),
            Item::new(3, b"hvc1", b"more"),
        ]);
        file.base_offset_size = 4;
        let data = file.build();
        let meta = meta_of(&data);
        let exif = meta.location(2).unwrap().base_offset as u32;
        let base = meta.location(3).unwrap().base_offset as u32;
        // Base 4 bytes into the Exif data; the offset makes up the rest.
        let mut patched = patch_iloc(&data, &base.to_be_bytes(), &(exif + 4).to_be_bytes());
        let offset = (base - exif - 4).to_be_bytes();
        let iloc = meta.iloc.unwrap().b;
        let entry = contains_at(&patched[iloc.start as usize..], &(exif + 4).to_be_bytes())
            + iloc.start as usize;
        // After the base: the extent count, then the offset.
        patched[entry + 6..entry + 10].copy_from_slice(&offset);
        assert_eq!(item_data(&patched, 3), b"more");
        let out = written(&patched, None);
        assert_eq!(item_data(&out, 3), b"more");
        assert_eq!(item_data(&out, 1), PIXELS);
    }

    #[test]
    fn an_extent_to_the_end_keeps_its_bytes_when_data_is_appended() {
        // The primary image's data runs to the end of the file (length 0).
        let data = heif(Vec::new()).build();
        let length = (PIXELS.len() as u32).to_be_bytes();
        let open = patch_iloc(&data, &length, &[0; 4]);
        assert_eq!(item_data(&open, 1), PIXELS);
        let out = written(&open, Some(ORIENTED_TIFF));
        assert_eq!(item_data(&out, 1), PIXELS);
        assert_eq!(
            crate::container::exif(&out).unwrap().as_deref(),
            Some(ORIENTED_TIFF)
        );
    }

    #[test]
    fn a_new_id_is_never_one_in_use() {
        let mut meta = meta_of(&heif(Vec::new()).build());
        assert_eq!(super::super::write::next_id(&meta).unwrap(), 2);
        // The last id is taken: the first free one.
        meta.primary = Some(u32::MAX);
        assert_eq!(super::super::write::next_id(&meta).unwrap(), 2);
    }

    #[test]
    fn nothing_is_appended_after_a_box_that_runs_to_the_end() {
        let mut data = heif(Vec::new()).build();
        let mdat = top(&data)[2].start as usize;
        data[mdat..mdat + 4].copy_from_slice(&[0; 4]);
        assert!(matches!(
            splice(&data, Some(ORIENTED_TIFF)),
            Err(Error::Unsupported { .. })
        ));
    }
}

mod blocks {
    use super::*;
    use crate::container::blocks::tests::{kinds, rendering, with_exif};
    use crate::container::{Block, BlockKind, blocks, retain_blocks};

    const XMP: &[u8] = b"<x:xmpmeta/>";
    const ICC: &[u8] = b"an icc profile";

    /// A file with the primary image, two Exif items (the first is read),
    /// XMP in two extents, a C2PA manifest, and an ICC profile the primary
    /// item has.
    fn sample() -> Vec<u8> {
        let mut c2pa = Item::xmp(5, b"a c2pa manifest");
        c2pa.content_type = b"application/c2pa";
        let mut file = heif(vec![
            Item::exif(2, ORIENTED_TIFF),
            Item::exif(3, EMPTY_TIFF),
            Item::xmp(4, XMP).split(2),
            c2pa,
        ]);
        file.properties = vec![bx(b"colr", &[&b"prof"[..], ICC].concat())];
        file.associations = vec![(1, vec![0x81])];
        file.build()
    }

    #[test]
    fn lists_metadata_items_and_profiles() {
        use BlockKind::*;
        let data = sample();
        let found = blocks(&data).unwrap();
        // The profile, in `meta`, then the items' data, an extent each.
        assert_eq!(
            kinds(&found),
            [Icc, Exif, DuplicateExif, Xmp, Xmp, HeifItem(*b"mime")]
        );
        let bytes = |b: &Block| &data[b.range.start as usize..b.range.end as usize];
        assert_eq!(bytes(&found[1]), item_data(&data, 2));
        assert_eq!([bytes(&found[3]), bytes(&found[4])].concat(), XMP);
        // The image item is not a block; a file without items has none.
        assert!(found.iter().all(|b| bytes(b) != PIXELS));
        let bare = heif(Vec::new()).build();
        assert!(blocks(&bare).unwrap().is_empty());
    }

    #[test]
    fn strips_all_but_what_renders() {
        use BlockKind::*;
        let data = sample();
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(
            kinds(&removed),
            [Exif, DuplicateExif, Xmp, Xmp, HeifItem(*b"mime")]
        );
        assert_eq!(kinds(&blocks(&out).unwrap()), [Icc]);
        assert!(matches!(
            crate::ExifReader::new().read(&out),
            Err(Error::NoExif)
        ));
        assert_eq!(crate::container::xmp(&out).unwrap(), None);
        assert_eq!(
            crate::container::icc_profile(&out).unwrap().as_deref(),
            Some(ICC)
        );
        // The image stays, as the only item.
        assert_eq!(item_data(&out, 1), PIXELS);
        assert_eq!(meta_of(&out).iinf.unwrap().entries.len(), 1);
        assert!(!contains(&out, XMP));
    }

    #[test]
    fn strips_keeping_exif() {
        use BlockKind::*;
        let data = sample();
        let (out, removed) = retain_blocks(&data, with_exif).unwrap();
        assert_eq!(
            kinds(&removed),
            [DuplicateExif, Xmp, Xmp, HeifItem(*b"mime")]
        );
        assert_eq!(kinds(&blocks(&out).unwrap()), [Icc, Exif]);
        let (exif, diagnostics) = crate::ExifReader::new().read(&out).unwrap();
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            exif.get_tag::<u16>(crate::tag::Tag::ORIENTATION),
            Ok(Some(6))
        );
    }

    #[test]
    fn an_item_goes_whole() {
        // Only XMP's first extent is rejected: both go, and are reported.
        let data = sample();
        let first = blocks(&data).unwrap()[3].range.clone();
        let (out, removed) = retain_blocks(&data, |b| b.range != first).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp, BlockKind::Xmp]);
        assert_eq!(crate::container::xmp(&out).unwrap(), None);
    }

    #[test]
    fn removing_exif_is_remove_exif() {
        let data = sample();
        let exif = |b: &Block| matches!(b.kind, BlockKind::Exif | BlockKind::DuplicateExif);
        let (out, _) = retain_blocks(&data, |b| !exif(b)).unwrap();
        assert_eq!(out, crate::container::remove_exif(&data).unwrap());
    }

    #[test]
    fn an_item_in_idat_is_removed_from_it() {
        let data = heif(vec![Item::xmp(2, XMP).in_idat()]).build();
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Xmp]);
        let (out, _) = retain_blocks(&data, rendering).unwrap();
        assert!(blocks(&out).unwrap().is_empty());
        assert!(!contains(&out, XMP));
        assert_eq!(item_data(&out, 1), PIXELS);
    }

    #[test]
    fn an_item_of_many_extents_goes_whole() {
        // 4 000 extents: finding an item's blocks must not scan them all for
        // each.
        let packet = vec![b'x'; 4000];
        let data = heif(vec![Item::xmp(2, &packet).split(4000)]).build();
        assert_eq!(blocks(&data).unwrap().len(), 4000);
        let first = blocks(&data).unwrap()[0].range.clone();
        let (out, removed) = retain_blocks(&data, |b| b.range != first).unwrap();
        assert_eq!(removed.len(), 4000);
        assert!(blocks(&out).unwrap().is_empty());
    }

    #[test]
    fn a_source_another_item_is_built_from_stays() {
        // Item 3 is built from item 2's data (construction method 2, an
        // `iloc` reference): item 2 cannot go, or be rewritten, without it.
        let built = |source: Item| {
            let mut from = Item::xmp(3, b"<built/>");
            from.method = 2;
            let mut file = heif(vec![source, from]);
            file.refs = vec![(*b"iloc", 3, vec![2])];
            file.build()
        };
        let data = built(Item::xmp(2, XMP));
        // Item 2's data; item 3 is listed by its `infe` box, in `meta`.
        let source = blocks(&data)
            .unwrap()
            .into_iter()
            .map(|b| b.range)
            .find(|r| &data[r.start as usize..r.end as usize] == XMP)
            .unwrap();
        // Item 3 alone can go: it owns no bytes.
        let (out, _) = retain_blocks(&data, |b| b.range == source).unwrap();
        assert_eq!(crate::container::xmp(&out).unwrap().as_deref(), Some(XMP));
        assert!(matches!(
            retain_blocks(&data, |b| b.range != source),
            Err(Error::Unsupported { .. })
        ));
        // Both going is fine.
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(removed.len(), 2);
        assert!(blocks(&out).unwrap().is_empty());
        // An Exif source is not rewritten either.
        let exif = built(Item::exif(2, EMPTY_TIFF));
        assert!(matches!(
            splice(&exif, Some(ORIENTED_TIFF)),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn the_icc_profile_stays() {
        let data = sample();
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Icc),
            Err(Error::Unsupported { .. })
        ));
    }

    #[cfg(feature = "std")]
    #[test]
    fn streams_as_in_memory() {
        let data = sample();
        let from = crate::container::blocks_from(std::io::Cursor::new(&data)).unwrap();
        assert_eq!(from, blocks(&data).unwrap());
        let mut out = Vec::new();
        let removed = crate::container::retain_blocks_stream(
            std::io::Cursor::new(&data),
            &mut out,
            with_exif,
        )
        .unwrap();
        assert_eq!((out, removed), retain_blocks(&data, with_exif).unwrap());
    }
}
