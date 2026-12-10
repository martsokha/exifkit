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
    let located = Heif::open(&mut Slice(data))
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

/// The parsed `meta` box of `file`.
fn meta_of(file: &[u8]) -> Meta {
    let meta_box = Boxes::new(0..file.len() as u64)
        .find(&mut Slice(file), b"meta")
        .unwrap()
        .unwrap();
    Meta::read(&mut Slice(file), meta_box).unwrap().0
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
            exif.get::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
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
        let data = heif(vec![
            Item::new(1, b"hvc1", PIXELS),
            Item::exif(2, ORIENTED_TIFF),
        ])
        .build();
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
        assert!(meta.describes_primary(3));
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
            vec![(1, vec![1])]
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
        assert!(meta.describes_primary(0x1_0000));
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
        let pixels = data
            .windows(PIXELS.len())
            .position(|w| w == PIXELS)
            .unwrap() as u32;
        let mut stco = 1u32.to_be_bytes().to_vec();
        stco.extend_from_slice(&pixels.to_be_bytes());
        let stbl = bx(b"stbl", &full(b"stco", 0, 0, &stco));
        let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &stbl)));
        let mut with_moov = data.clone();
        with_moov.extend(bx(b"moov", &trak));
        let out = written(&with_moov, Some(ORIENTED_TIFF));
        let moved = out.windows(PIXELS.len()).position(|w| w == PIXELS).unwrap() as u32;
        assert!(moved > pixels);
        // Past the type, version and flags, and entry count.
        let at = contains_at(&out, b"stco") + 12;
        assert_eq!(&out[at..at + 4], &moved.to_be_bytes());
        assert_eq!(written(&out, None), with_moov);
    }

    /// Where `needle` starts in `data`.
    fn contains_at(data: &[u8], needle: &[u8]) -> usize {
        data.windows(needle.len())
            .position(|w| w == needle)
            .unwrap()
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

    #[test]
    fn exif_data_must_be_item_data() {
        let data = heif(vec![Item::exif(2, ORIENTED_TIFF)]).build();
        let meta = meta_of(&data);
        let iloc = meta.iloc.as_ref().unwrap().b.clone();
        let at = meta.location(2).unwrap().extents[0].offset as u32;
        let field =
            contains_at(&data[iloc.start as usize..], &at.to_be_bytes()) + iloc.start as usize;
        // Into `meta`, and across the end of `mdat`'s header.
        for bad in [iloc.start as u32, top(&data)[2].start as u32 + 4] {
            let mut moved = data.clone();
            moved[field..field + 4].copy_from_slice(&bad.to_be_bytes());
            assert!(matches!(
                crate::container::remove_exif(&moved),
                Err(Error::Malformed { .. })
            ));
            assert!(matches!(
                splice(&moved, Some(EMPTY_TIFF)),
                Err(Error::Malformed { .. })
            ));
        }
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
