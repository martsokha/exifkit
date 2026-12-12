mod blocks {
    use alloc::vec::Vec;

    use crate::ExifReader;
    use crate::container::blocks::tests::*;
    use crate::container::{Block, BlockKind, blocks, retain_blocks};
    use crate::error::Error;
    use crate::ifd::{IfdKind, Owner};
    use crate::tag::Tag;
    use crate::test_util::files::contains;

    /// Strips `data` with `keep`, as a slice and (with `std`) as a stream,
    /// which must give the same file and removed list. A TIFF strip rewrites
    /// the file, so a removed value is gone only because the writer leaves
    /// its bytes out: none of `gone` may be left in the file, and every one
    /// of `kept` must be.
    fn strip_checked(
        data: &[u8],
        keep: impl Fn(&Block) -> bool,
        gone: &[&[u8]],
        kept: &[&[u8]],
    ) -> (Vec<u8>, Vec<Block>) {
        let (out, removed) = retain_blocks(data, &keep).unwrap();
        #[cfg(feature = "std")]
        {
            let mut streamed = Vec::new();
            let removed_streamed = crate::container::retain_blocks_stream(
                std::io::Cursor::new(data),
                &mut streamed,
                &keep,
            )
            .unwrap();
            assert_eq!(streamed, out, "retain_blocks_stream wrote another file");
            assert_eq!(removed_streamed, removed);
        }
        for bytes in gone {
            assert!(contains(data, bytes), "{bytes:?} is not in the input");
            assert!(!contains(&out, bytes), "{bytes:?} was left in the file");
        }
        for bytes in kept {
            assert!(contains(&out, bytes), "{bytes:?} was lost");
        }
        (out, removed)
    }

    /// IFD0 with ImageWidth, XMLPacket, IPTCNAA, Photoshop and
    /// InterColorProfile, each value 6 bytes after the IFD.
    fn sample() -> Vec<u8> {
        let tags: [(u16, u16); 5] = [
            (0x0100, 3),
            (0x02BC, 1),
            (0x83BB, 7),
            (0x8649, 1),
            (0x8773, 7),
        ];
        let mut out = b"II*\0\x08\0\0\0".to_vec();
        out.extend_from_slice(&(tags.len() as u16).to_le_bytes());
        let values = 8 + 2 + 12 * tags.len() as u32 + 4;
        for (i, (tag, ty)) in tags.iter().enumerate() {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&ty.to_le_bytes());
            if *tag == 0x0100 {
                out.extend_from_slice(&1u32.to_le_bytes());
                out.extend_from_slice(&64u32.to_le_bytes());
            } else {
                out.extend_from_slice(&6u32.to_le_bytes());
                out.extend_from_slice(&(values + 6 * i as u32).to_le_bytes());
            }
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&[0; 6]); // ImageWidth's slot, unused
        for value in [b"<x:x/>", b"iptc!!", b"8BIM!!", b"icc!!!"] {
            out.extend_from_slice(value);
        }
        out
    }

    #[test]
    fn lists_ifd0_blocks_and_strips_them() {
        use BlockKind::*;
        let data = sample();
        assert_eq!(kinds(&blocks(&data).unwrap()), [Xmp, Iptc, Photoshop, Icc]);
        // No Exif IFD here, so there is no Exif to keep or refuse.
        let (out, removed) = strip_checked(
            &data,
            rendering,
            &[b"<x:x/>", b"iptc!!", b"8BIM!!"],
            &[b"icc!!!"],
        );
        assert_eq!(kinds(&removed), [Xmp, Iptc, Photoshop]);
        assert_eq!(kinds(&blocks(&out).unwrap()), [Icc]);
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        assert_eq!(exif.get_tag::<u32>(Tag::IMAGE_WIDTH), Ok(Some(64)));
        assert_eq!(
            super::super::super::icc_profile(&out).unwrap().as_deref(),
            Some(&b"icc!!!"[..])
        );
    }

    /// A TIFF of IFDs given as `(tag, type, value)` lists, chained in
    /// order. Values of 4 bytes or less are inline; longer ones follow each
    /// IFD; `tag` 0x8769 with `value` empty points to the next IFD as an
    /// Exif IFD instead of chaining it.
    fn chain(ifds: &[&[(u16, u16, &[u8])]]) -> Vec<u8> {
        let mut out = b"II*\0\x08\0\0\0".to_vec();
        for (index, entries) in ifds.iter().enumerate() {
            let start = out.len() as u32;
            let table = 2 + 12 * entries.len() as u32 + 4;
            let mut values = Vec::new();
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            let mut exif_at = None;
            for (tag, ty, value) in entries.iter() {
                out.extend_from_slice(&tag.to_le_bytes());
                out.extend_from_slice(&ty.to_le_bytes());
                if *tag == 0x8769 {
                    out.extend_from_slice(&1u32.to_le_bytes());
                    exif_at = Some(out.len());
                    out.extend_from_slice(&[0; 4]);
                    continue;
                }
                // The count is in values of the type, not bytes.
                let size = match ty {
                    3 | 8 => 2,
                    4 | 9 | 11 | 13 => 4,
                    5 | 10 | 12 => 8,
                    _ => 1,
                };
                out.extend_from_slice(&((value.len() / size) as u32).to_le_bytes());
                if value.len() <= 4 {
                    // Inline, in the entry's value field.
                    let mut field = [0u8; 4];
                    field[..value.len()].copy_from_slice(value);
                    out.extend_from_slice(&field);
                    continue;
                }
                out.extend_from_slice(&(start + table + values.len() as u32).to_le_bytes());
                values.extend_from_slice(value);
            }
            let next_at = out.len();
            out.extend_from_slice(&[0; 4]);
            out.extend_from_slice(&values);
            let next = out.len() as u32;
            if index + 1 < ifds.len() {
                let field = exif_at.unwrap_or(next_at);
                out[field..field + 4].copy_from_slice(&next.to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn short_pointers_are_followed() {
        // Big-endian IFD0 with a GPS pointer stored as SHORT, to a GPS
        // IFD with one entry (GPSVersionID).
        let mut data = b"MM\0*\0\0\0\x08".to_vec();
        data.extend_from_slice(&[0, 1, 0x88, 0x25, 0, 3, 0, 0, 0, 1, 0, 26, 0, 0, 0, 0, 0, 0]);
        data.extend_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0, 0, 4, 2, 3, 0, 0, 0, 0, 0, 0]);
        let found = blocks(&data).unwrap();
        assert_eq!(kinds(&found), [BlockKind::Exif]);
        assert_eq!(found[0].range, 26..26 + 2 + 12 + 4);
    }

    #[test]
    fn too_many_ifds_is_an_error_not_a_shorter_list() {
        // 1,025 empty IFDs in a chain, the last holding XMP.
        let mut data = b"II*\0\x08\0\0\0".to_vec();
        for n in 0..crate::container::tiff::blocks::MAX_IFDS {
            let next = 8 + 6 * (n as u32 + 1);
            data.extend_from_slice(&0u16.to_le_bytes());
            data.extend_from_slice(&next.to_le_bytes());
        }
        data.extend(&chain(&[&[(0x02BC, 1, b"<x:x/>")]])[8..]);
        assert!(matches!(
            blocks(&data),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::Ifds))
        ));
    }

    #[test]
    fn repeated_sub_ifd_offsets_are_queued_once() {
        // IFD0 whose SubIFDs list one empty IFD 100,000 times.
        const COUNT: u32 = 100_000;
        let mut data = b"II*\0\x08\0\0\0".to_vec();
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&[0x4A, 0x01, 4, 0]);
        data.extend_from_slice(&COUNT.to_le_bytes());
        data.extend_from_slice(&26u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        let target = 26 + 4 * COUNT;
        for _ in 0..COUNT {
            data.extend_from_slice(&target.to_le_bytes());
        }
        data.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        assert!(blocks(&data).unwrap().is_empty());
    }

    #[test]
    fn a_pointer_table_past_the_end_is_skipped_unread() {
        // IFD0 whose SubIFDs claim 2^30 offsets in a 26-byte file: nothing
        // is read or allocated for them, and nothing is listed.
        let mut data = b"II*\0\x08\0\0\0".to_vec();
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&[0x4A, 0x01, 4, 0]);
        data.extend_from_slice(&(1u32 << 30).to_le_bytes());
        data.extend_from_slice(&8u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        assert!(blocks(&data).unwrap().is_empty());
    }

    #[test]
    fn a_model_missing_ifds_is_not_stripped() {
        // IFD0 with 65 SubIFDs, the last holding XMP: the model reads
        // 64, so it could not remove that XMP.
        const COUNT: u32 = 65;
        let mut data = b"II*\0\x08\0\0\0".to_vec();
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&[0x4A, 0x01, 4, 0]);
        data.extend_from_slice(&COUNT.to_le_bytes());
        data.extend_from_slice(&26u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        let first = 26 + 4 * COUNT;
        for n in 0..COUNT {
            data.extend_from_slice(&(first + 6 * n).to_le_bytes());
        }
        for _ in 0..COUNT - 1 {
            data.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        }
        // The last SubIFD: XMLPacket, 6 bytes right after it.
        let at = first + 6 * (COUNT - 1);
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&[0xBC, 0x02, 1, 0, 6, 0, 0, 0]);
        data.extend_from_slice(&(at + 18).to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(b"<x:x/>");
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Xmp]);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::SubIfds))
        ));
    }

    #[test]
    fn every_page_and_the_exif_ifd_are_walked() {
        use BlockKind::*;
        // XMP on page 2 is found and removed.
        let data = chain(&[&[(0x0100, 7, b"width!")], &[(0x02BC, 1, b"<x:x/>")]]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [Xmp]);
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(kinds(&removed), [Xmp]);
        assert!(blocks(&out).unwrap().is_empty());
        // An Exif IFD is Exif: it must be kept, and its tags are walked.
        let data = chain(&[&[(0x8769, 4, b"")], &[(0x83BB, 7, b"iptc!!")]]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [Exif, Iptc]);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { .. })
        ));
        let (out, _) = retain_blocks(&data, with_exif).unwrap();
        assert_eq!(kinds(&blocks(&out).unwrap()), [Exif]);
        // An IFD that points at itself is visited once.
        let mut looped = chain(&[&[(0x02BC, 1, b"<x:x/>")]]);
        let next_at = 8 + 2 + 12;
        looped[next_at..next_at + 4].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(kinds(&blocks(&looped).unwrap()), [Xmp]);
    }

    #[test]
    fn only_the_rejected_copies_go() {
        use BlockKind::*;
        // XMP on both pages, and a 4-byte one inline on page 2; only the
        // first page's and the inline one are rejected.
        let data = chain(&[
            &[(0x02BC, 1, b"<a:a/>")],
            &[(0x02BC, 1, b"<b:b/>"), (0x83BB, 7, b"ip")],
        ]);
        let listed = blocks(&data).unwrap();
        assert_eq!(kinds(&listed), [Xmp, Iptc, Xmp]);
        let first = listed[0].range.clone();
        let inline = listed[1].range.clone();
        let (out, removed) = strip_checked(
            &data,
            |b| b.range != first && b.range != inline,
            &[b"<a:a/>"],
            &[b"<b:b/>"],
        );
        assert_eq!(kinds(&removed), [Xmp, Iptc]);
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        let held: Vec<_> = exif
            .ifds()
            .iter()
            .flat_map(|ifd| ifd.entries())
            .filter(|e| matches!(e.tag(), Tag::XML_PACKET | Tag::IPTC_NAA))
            .map(|e| e.value().clone())
            .collect();
        assert_eq!(held, [crate::value::Value::Byte(b"<b:b/>".to_vec())]);
    }

    #[test]
    fn a_rejected_icc_profile_goes() {
        let (out, removed) = retain_blocks(&sample(), |b| b.kind != BlockKind::Icc).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Icc]);
        assert_eq!(super::super::super::icc_profile(&out).unwrap(), None);
        assert!(super::super::super::xmp(&out).unwrap().is_some());
    }

    #[test]
    fn listed_ranges_stay_inside_the_file() {
        use BlockKind::*;
        // An Exif pointer to a one-entry IFD at offset 38, cut short by the
        // end of the 42-byte file, and an XMP value past the end.
        let mut data = b"II*\0\x08\0\0\0\x02\0".to_vec();
        data.extend_from_slice(&[0xBC, 0x02, 1, 0, 6, 0, 0, 0, 0xFF, 0, 0, 0]);
        data.extend_from_slice(&[0x69, 0x87, 4, 0, 1, 0, 0, 0, 38, 0, 0, 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&[1, 0, 0, 0]);
        let len = data.len() as u64;
        let found = blocks(&data).unwrap();
        assert_eq!(kinds(&found), [Exif]);
        assert_eq!(found[0].range, 38..len);
        assert!(found.iter().all(|b| b.range.end <= len));
    }

    #[test]
    fn every_entry_sharing_a_removed_value_goes() {
        // Two pages whose XMP entries point at the same bytes: one block,
        // and removing it removes both entries.
        let mut data = chain(&[&[(0x02BC, 1, b"<a:a/>")], &[(0x02BC, 1, b"<b:b/>")]]);
        let listed = blocks(&data).unwrap();
        let first = listed[0].range.start as u32;
        // Point page 2's XMP at page 1's value.
        let second = listed[1].range.start as u32;
        let field = data
            .windows(4)
            .rposition(|w| w == second.to_le_bytes())
            .unwrap();
        data[field..field + 4].copy_from_slice(&first.to_le_bytes());
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Xmp]);
        // Page 2's own `<b:b/>` is referenced by nothing, even in the input,
        // so like any unreferenced bytes it stays where it was.
        let (out, removed) = strip_checked(&data, |b| b.kind != BlockKind::Xmp, &[b"<a:a/>"], &[]);
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        assert!(blocks(&out).unwrap().is_empty());
    }

    #[test]
    fn an_inline_copy_is_matched_exactly() {
        use crate::value::Value;

        // IFD0 holding IPTC twice, each inline: rejecting the second copy
        // keeps the first.
        let data = chain(&[&[(0x83BB, 7, b"ab"), (0x83BB, 7, b"cd")]]);
        let listed = blocks(&data).unwrap();
        assert_eq!(kinds(&listed), [BlockKind::Iptc, BlockKind::Iptc]);
        let second = listed[1].range.clone();
        let (out, removed) = retain_blocks(&data, |b| b.range != second).unwrap();
        assert_eq!(removed.len(), 1);
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        assert_eq!(
            exif.entry(Tag::IPTC_NAA).map(|e| e.value()),
            Some(&Value::Undefined(b"ab".to_vec()))
        );
    }

    #[test]
    fn an_inline_copy_the_model_lacks_is_an_error() {
        // IFD0 { SubIFDs, IPTC "ab" inline }, and a SubIFD the model drops
        // (its first entry has an invalid type) holding IPTC "cd" inline.
        let mut data = b"II*\0\x08\0\0\0\x02\0".to_vec();
        data.extend_from_slice(&[0x4A, 0x01, 4, 0, 1, 0, 0, 0, 38, 0, 0, 0]);
        data.extend_from_slice(&[0xBB, 0x83, 7, 0, 2, 0, 0, 0, b'a', b'b', 0, 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&[2, 0]);
        data.extend_from_slice(&[0x00, 0x01, 99, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        data.extend_from_slice(&[0xBB, 0x83, 7, 0, 2, 0, 0, 0, b'c', b'd', 0, 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        let listed = blocks(&data).unwrap();
        assert_eq!(kinds(&listed), [BlockKind::Iptc, BlockKind::Iptc]);
        let (in_ifd0, in_sub_ifd) = (listed[0].range.clone(), listed[1].range.clone());
        // Removing the copy the model lacks: IFD0's is not removed in its
        // place; the strip fails.
        assert!(matches!(
            retain_blocks(&data, |b| b.range != in_sub_ifd),
            Err(Error::Unsupported { .. })
        ));
        // Keeping it: the rewrite would lose it, reported as kept; the
        // strip fails too.
        assert!(matches!(
            retain_blocks(&data, |b| b.range != in_ifd0),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn values_starting_together_are_told_apart_by_length() {
        use crate::value::Value;

        // Two pages' XMP entries start at the same offset, 6 and 8 bytes
        // long: two blocks, and rejecting one keeps the other.
        let mut data = chain(&[&[(0x02BC, 1, b"<a:a/>")], &[(0x02BC, 1, b"<bb:bb/>")]]);
        let listed = blocks(&data).unwrap();
        let (first, second) = (listed[0].range.start as u32, listed[1].range.start as u32);
        let field = data
            .windows(4)
            .rposition(|w| w == second.to_le_bytes())
            .unwrap();
        data[field..field + 4].copy_from_slice(&first.to_le_bytes());
        let listed = blocks(&data).unwrap();
        assert_eq!(kinds(&listed), [BlockKind::Xmp, BlockKind::Xmp]);
        let short = listed
            .iter()
            .find(|b| b.range.end - b.range.start == 6)
            .unwrap()
            .range
            .clone();
        let (out, removed) = retain_blocks(&data, |b| b.range != short).unwrap();
        assert_eq!(removed.len(), 1);
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        let xmp: Vec<_> = exif
            .ifds()
            .iter()
            .flat_map(|ifd| ifd.entries())
            .filter(|e| e.tag() == Tag::XML_PACKET)
            .map(|e| e.value().clone())
            .collect();
        assert_eq!(xmp.len(), 1);
        assert!(matches!(&xmp[0], Value::Byte(bytes) if bytes.len() == 8));
    }

    #[test]
    fn a_kept_second_copy_takes_the_first_ones_place() {
        use crate::value::Value;

        // One IFD holding XMP twice: rejecting the first keeps the second.
        let data = chain(&[&[(0x02BC, 1, b"<a:a/>"), (0x02BC, 1, b"<b:b/>")]]);
        let listed = blocks(&data).unwrap();
        assert_eq!(kinds(&listed), [BlockKind::Xmp, BlockKind::Xmp]);
        let first = listed[0].range.clone();
        let (out, _) = retain_blocks(&data, |b| b.range != first).unwrap();
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        assert_eq!(
            exif.entry(Tag::XML_PACKET).map(|e| e.value()),
            Some(&Value::Byte(b"<b:b/>".to_vec()))
        );
        // Keeping both copies while rewriting the file cannot be done.
        let data = chain(&[&[
            (0x02BC, 1, b"<a:a/>"),
            (0x02BC, 1, b"<b:b/>"),
            (0x83BB, 7, b"iptc!!"),
        ]]);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Iptc),
            Err(Error::Unsupported { .. })
        ));
    }

    /// `count` chained IFDs, each with a SubIFDs table of `n` offsets, all
    /// to one empty IFD: at the same place, or each 4 bytes after the last.
    fn shared_tables(count: u32, n: u32, overlapping: bool) -> Vec<u8> {
        let mut data = b"II*\0\x08\0\0\0".to_vec();
        let table = 8 + 18 * count;
        let entries = n + if overlapping { count } else { 0 };
        let empty = table + 4 * entries;
        for i in 0..count {
            let start = table + if overlapping { 4 * i } else { 0 };
            let next = if i + 1 < count { 8 + 18 * (i + 1) } else { 0 };
            data.extend_from_slice(&1u16.to_le_bytes());
            data.extend_from_slice(&[0x4A, 0x01, 4, 0]);
            data.extend_from_slice(&n.to_le_bytes());
            data.extend_from_slice(&start.to_le_bytes());
            data.extend_from_slice(&next.to_le_bytes());
        }
        for _ in 0..entries {
            data.extend_from_slice(&empty.to_le_bytes());
        }
        data.extend_from_slice(&[0; 6]);
        data
    }

    #[test]
    fn pointer_tables_are_read_once_within_the_file() {
        // Eight IFDs sharing one table: read once, and fine.
        assert!(blocks(&shared_tables(8, 100, false)).unwrap().is_empty());
        // Eight overlapping tables, each nearly the whole file: malformed.
        assert!(matches!(
            blocks(&shared_tables(8, 100, true)),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    fn copies_with_the_same_bytes_strip_as_one() {
        // IFD0 holding ICC twice, both pointing at the same bytes (listed
        // once), and XMP: removing the XMP keeps the ICC profile.
        let mut data = chain(&[&[
            (0x02BC, 1, b"<x:x/>"),
            (0x8773, 7, b"icc!!!"),
            (0x8773, 7, b"other!"),
        ]]);
        let listed = blocks(&data).unwrap();
        let icc: Vec<_> = listed.iter().filter(|b| b.kind == BlockKind::Icc).collect();
        let (first, second) = (icc[0].range.start as u32, icc[1].range.start as u32);
        let field = data
            .windows(4)
            .rposition(|w| w == second.to_le_bytes())
            .unwrap();
        data[field..field + 4].copy_from_slice(&first.to_le_bytes());
        assert_eq!(
            kinds(&blocks(&data).unwrap()),
            [BlockKind::Xmp, BlockKind::Icc]
        );
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        assert_eq!(
            super::super::super::icc_profile(&out).unwrap().as_deref(),
            Some(&b"icc!!!"[..])
        );
    }

    #[test]
    fn overlapping_values_are_decided_on_their_own() {
        use crate::value::Value;

        // Page 1's XMP is 16 bytes; page 2's, 6 bytes inside it. Rejecting
        // the outer one keeps the inner one.
        let mut data = chain(&[
            &[(0x02BC, 1, b"<x:xmpmeta/>....")],
            &[(0x02BC, 1, b"<b:b/>")],
        ]);
        let listed = blocks(&data).unwrap();
        let (outer, inner) = (listed[0].range.start as u32, listed[1].range.start as u32);
        let field = data
            .windows(4)
            .rposition(|w| w == inner.to_le_bytes())
            .unwrap();
        data[field..field + 4].copy_from_slice(&(outer + 2).to_le_bytes());
        let listed = blocks(&data).unwrap();
        assert_eq!(listed[1].range, u64::from(outer + 2)..u64::from(outer + 8));
        let outer = listed[0].range.clone();
        let (out, removed) = retain_blocks(&data, |b| b.range != outer).unwrap();
        assert_eq!(removed.len(), 1);
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        // Page 2's, the only copy left.
        let left: Vec<_> = exif
            .copies(Tag::XML_PACKET)
            .map(|(_, e)| e.value())
            .collect();
        assert_eq!(left, [&Value::Byte(b":xmpme".to_vec())]);
    }

    #[test]
    fn a_table_read_as_short_and_as_long_is_read_both_ways() {
        // The same 8 bytes at 34, read first as 2 LONG offsets (by IFD0,
        // pointing past the file) and then as 4 SHORT ones (by IFD1,
        // pointing at 128, 8, 192 and 8). Only the SHORT reading reaches the
        // IFD at 128, which holds XMP: it must not be skipped as a table
        // already read.
        let mut data = b"II*\0\x08\0\0\0".to_vec();
        // IFD0 at 8: SubIFDs LONG, count 2, at 34; next IFD at 50.
        data.extend_from_slice(&[1, 0, 0x4A, 0x01, 4, 0, 2, 0, 0, 0, 34, 0, 0, 0, 50, 0, 0, 0]);
        // 26..34: unused; 34..42: the table.
        data.extend_from_slice(&[0; 8]);
        data.extend_from_slice(&[128, 0, 8, 0, 192, 0, 8, 0]);
        // 42..50: unused.
        data.extend_from_slice(&[0; 8]);
        // IFD1 at 50: SubIFDs SHORT, count 4, at 34.
        data.extend_from_slice(&[1, 0, 0x4A, 0x01, 3, 0, 4, 0, 0, 0, 34, 0, 0, 0, 0, 0, 0, 0]);
        data.resize(128, 0);
        // At 128: an IFD holding XMP; at 192: an empty one.
        data.extend_from_slice(&[1, 0, 0xBC, 0x02, 1, 0, 6, 0, 0, 0, 146, 0, 0, 0, 0, 0, 0, 0]);
        data.extend_from_slice(b"<x:x/>");
        data.resize(192, 0);
        data.extend_from_slice(&[0; 6]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Xmp]);
    }

    #[test]
    fn entries_the_rewrite_would_lose_refuse_the_strip() {
        // IFD0 with XMP and a private tag of unknown type 99: the rewrite
        // cannot write the latter, so stripping the XMP is refused.
        let data = chain(&[&[(0x02BC, 1, b"<x:x/>"), (0xC000, 99, b"ab")]]);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
        // Make twice with different values: the second would be lost.
        let data = chain(&[&[
            (0x010F, 2, b"one\0"),
            (0x010F, 2, b"two\0"),
            (0x02BC, 1, b"<x:x/>"),
        ]]);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
        // Twice with the same value: nothing is lost.
        let data = chain(&[&[
            (0x010F, 2, b"one\0"),
            (0x010F, 2, b"one\0"),
            (0x02BC, 1, b"<x:x/>"),
        ]]);
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        assert_eq!(
            exif.get_tag::<alloc::string::String>(Tag::MAKE)
                .unwrap()
                .as_deref(),
            Some("one")
        );
    }

    #[test]
    fn a_pointer_with_no_values_points_nowhere() {
        // An Exif pointer declaring 0 values, its field naming offset 26,
        // where an empty IFD sits: it is not a pointer, so nothing is
        // listed.
        let mut data = b"II*\0\x08\0\0\0\x01\0".to_vec();
        data.extend_from_slice(&[0x69, 0x87, 4, 0, 0, 0, 0, 0, 26, 0, 0, 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&[0; 6]);
        assert!(blocks(&data).unwrap().is_empty());
    }

    #[test]
    fn repeated_blocks_are_listed_once_whatever_lies_between() {
        // XMP on pages 1 and 3 and ICC on page 2, all three at page 1's
        // value: XMP, ICC, XMP at one range. Listed once each, and
        // removing the XMP keeps the ICC.
        let mut data = chain(&[
            &[(0x02BC, 1, b"<x:x/>")],
            &[(0x8773, 7, b"icc!!!")],
            &[(0x02BC, 1, b"<y:y/>")],
        ]);
        let listed = blocks(&data).unwrap();
        let at = listed[0].range.start as u32;
        for other in [listed[1].range.start as u32, listed[2].range.start as u32] {
            let field = data
                .windows(4)
                .rposition(|w| w == other.to_le_bytes())
                .unwrap();
            data[field..field + 4].copy_from_slice(&at.to_le_bytes());
        }
        let listed = blocks(&data).unwrap();
        assert_eq!(listed.len(), 2, "{listed:?}");
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        assert_eq!(kinds(&blocks(&out).unwrap()), [BlockKind::Icc]);
    }

    #[test]
    fn exif_on_a_later_page_is_kept() {
        // IFD0 with XMP, IFD1 pointing at its own Exif IFD: the rewrite
        // keeps that Exif under IFD1, so stripping the XMP holds. It used
        // to be refused, as the model moved every Exif IFD under IFD0.
        let data = chain(&[
            &[(0x02BC, 1, b"<x:x/>")],
            &[(0x8769, 4, b"")],
            &[(0x9000, 7, b"0232")],
        ]);
        assert_eq!(
            kinds(&blocks(&data).unwrap()),
            [BlockKind::Xmp, BlockKind::Exif]
        );
        let (out, removed) = retain_blocks(&data, with_exif_but_not_xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        assert_eq!(kinds(&blocks(&out).unwrap()), [BlockKind::Exif]);
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        assert!(exif.ifd(IfdKind::EXIF).is_none());
        let page = exif.ifd(IfdKind::Exif(Owner::Thumbnail)).unwrap();
        assert_eq!(page.parent(), Some(IfdKind::Thumbnail));
        assert!(page.entry(Tag::EXIF_VERSION).is_some());
        // On IFD0, it is kept where it is.
        let data = chain(&[
            &[(0x02BC, 1, b"<x:x/>"), (0x8769, 4, b"")],
            &[(0x9000, 7, b"0232")],
        ]);
        let (out, removed) = retain_blocks(&data, with_exif_but_not_xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        assert_eq!(kinds(&blocks(&out).unwrap()), [BlockKind::Exif]);
    }

    fn with_exif_but_not_xmp(block: &crate::container::Block) -> bool {
        block.kind != BlockKind::Xmp
    }

    /// An entry: `(tag, type, count, field)`.
    type Field = (u16, u16, u32, u32);

    /// A little-endian TIFF of `ifds` laid out from offset 8, each a list
    /// of `(tag, type, count, field)` entries and a next-IFD offset, with
    /// `tail` after them. Offsets are given by the caller.
    fn laid_out(ifds: &[(&[Field], u32)], tail: &[u8]) -> Vec<u8> {
        let mut out = b"II*\0\x08\0\0\0".to_vec();
        for (entries, next) in ifds {
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            for (tag, ty, count, field) in entries.iter() {
                out.extend_from_slice(&tag.to_le_bytes());
                out.extend_from_slice(&ty.to_le_bytes());
                out.extend_from_slice(&count.to_le_bytes());
                out.extend_from_slice(&field.to_le_bytes());
            }
            out.extend_from_slice(&next.to_le_bytes());
        }
        out.extend_from_slice(tail);
        out
    }

    #[test]
    fn an_exif_gps_or_interop_pointer_the_rewrite_would_drop_or_move_refuses_the_strip() {
        let version = u32::from_le_bytes(*b"0232");
        // IFD0 (XMP, Exif) at 8, IFD1 at 38 pointing at the same Exif IFD
        // at 56, the XMP at 74: the model holds that Exif IFD once, in
        // IFD0's set, so the rewrite would drop IFD1's pointer.
        let shared = laid_out(
            &[
                (&[(0x02BC, 1, 6, 74), (0x8769, 4, 1, 56)], 38),
                (&[(0x8769, 4, 1, 56)], 0),
                (&[(0x9000, 7, 4, version)], 0),
            ],
            b"<x:x/>",
        );
        // IFD0 (XMP, Exif) at 8, its Exif IFD at 38 holding the GPS pointer
        // to the GPS IFD at 56: the rewrite would move it under IFD0.
        let misplaced = laid_out(
            &[
                (&[(0x02BC, 1, 6, 74), (0x8769, 4, 1, 38)], 0),
                (&[(0x8825, 4, 1, 56)], 0),
                (&[(0x0001, 2, 2, u32::from_le_bytes(*b"N\0\0\0"))], 0),
            ],
            b"<x:x/>",
        );
        let r98 = u32::from_le_bytes(*b"R98\0");
        // IFD0 (XMP, Exif) at 8 and IFD1 (Exif) at 38, whose Exif IFDs at 56
        // and 74 both point at the Interop IFD at 92, the XMP at 110: the
        // model holds it once, in IFD0's set, so IFD1's link would go.
        let shared_interop = laid_out(
            &[
                (&[(0x02BC, 1, 6, 110), (0x8769, 4, 1, 56)], 38),
                (&[(0x8769, 4, 1, 74)], 0),
                (&[(0xA005, 4, 1, 92)], 0),
                (&[(0xA005, 4, 1, 92)], 0),
                (&[(0x0001, 2, 4, r98)], 0),
            ],
            b"<x:x/>",
        );
        // IFD0 (XMP, an Interop pointer) at 8, the Interop IFD at 38: the
        // rewrite would move it under an Exif IFD.
        let misplaced_interop = laid_out(
            &[
                (&[(0x02BC, 1, 6, 56), (0xA005, 4, 1, 38)], 0),
                (&[(0x0001, 2, 4, r98)], 0),
            ],
            b"<x:x/>",
        );
        for data in [shared, misplaced, shared_interop, misplaced_interop] {
            assert!(kinds(&blocks(&data).unwrap()).contains(&BlockKind::Xmp));
            assert!(matches!(
                retain_blocks(&data, with_exif_but_not_xmp),
                Err(Error::Unsupported { what }) if what.contains("pointer")
            ));
        }
    }

    #[test]
    fn a_tiff_read_cut_short_by_a_limit_is_not_rewritten() {
        // IFD0 at 8, IFD1 at 26: with one IFD allowed, the read stops
        // before the second page, which a rewrite would lose.
        let data = laid_out(
            &[(&[(0x0100, 3, 1, 8)], 26), (&[(0x0100, 3, 1, 4)], 0)],
            b"",
        );
        let limits = crate::Limits::DEFAULT.max_ifds(1);
        let (exif, _) = ExifReader::new().limits(limits).read(&data).unwrap();
        assert!(exif.ifd(IfdKind::Thumbnail).is_none());
        assert!(matches!(
            crate::ExifWriter::new().write(&exif, &data),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::Ifds))
        ));
        // Read whole, it is rewritten.
        let (exif, _) = ExifReader::new().read(&data).unwrap();
        let out = crate::ExifWriter::new().write(&exif, &data).unwrap();
        let (back, _) = ExifReader::new().read(&out).unwrap();
        assert!(back.ifd(IfdKind::Thumbnail).is_some());
    }

    #[test]
    fn a_pointer_tag_is_read_in_its_ifds_namespace() {
        // IFD0 (XMP, GPS) at 8, its GPS IFD at 38 holding private tag 0xA005
        // as LONG 8, the XMP at 56. In a GPS IFD that is GPS data, not an
        // Interop pointer to IFD0: the strip holds.
        let data = laid_out(
            &[
                (&[(0x02BC, 1, 6, 56), (0x8825, 4, 1, 38)], 0),
                (&[(0xA005, 4, 1, 8)], 0),
            ],
            b"<x:x/>",
        );
        let (out, removed) = retain_blocks(&data, with_exif_but_not_xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        let gps = exif.ifd(IfdKind::GPS).unwrap();
        assert!(gps.entries().iter().any(|e| e.tag().id() == 0xA005));
    }

    #[test]
    fn a_pointer_whose_further_offset_reaches_an_ifd_refuses_the_strip() {
        // IFD0 (XMP at 82, an Exif pointer of two offsets at 74) at 8, then
        // IFDs at 38 and 56. Only the first is read and written back.
        let version = u32::from_le_bytes(*b"0232");
        let with = |second: u32| {
            let mut tail = Vec::new();
            tail.extend_from_slice(&38u32.to_le_bytes());
            tail.extend_from_slice(&second.to_le_bytes());
            tail.extend_from_slice(b"<x:x/>");
            laid_out(
                &[
                    (&[(0x02BC, 1, 6, 82), (0x8769, 4, 2, 74)], 0),
                    (&[(0x9000, 7, 4, version)], 0),
                    (&[(0x9000, 7, 4, version)], 0),
                ],
                &tail,
            )
        };
        assert!(matches!(
            retain_blocks(&with(56), with_exif_but_not_xmp),
            Err(Error::Unsupported { what }) if what.contains("pointer")
        ));
        // The same IFD twice, an offset into the header (0, as padding) or
        // one past the file loses nothing.
        for second in [38, 0, 4, 0xFFFF0] {
            let (_, removed) = retain_blocks(&with(second), with_exif_but_not_xmp).unwrap();
            assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        }
    }

    #[test]
    fn a_pointer_whose_value_runs_past_the_file_is_dropped_unscanned() {
        // IFD0 (XMP at 82, an Exif pointer of four offsets at 74) at 8,
        // then IFDs at 38 and 56. The pointer's value runs two bytes past
        // the end of the file, so the reader rejects it without following
        // it, and the rewrite drops it. Its in-file offsets are not
        // scanned: the second, 56, reaches an IFD, and would refuse the
        // strip were the pointer read.
        let version = u32::from_le_bytes(*b"0232");
        let mut tail = Vec::new();
        tail.extend_from_slice(&38u32.to_le_bytes());
        tail.extend_from_slice(&56u32.to_le_bytes());
        tail.extend_from_slice(b"<x:x/>");
        let data = laid_out(
            &[
                (&[(0x02BC, 1, 6, 82), (0x8769, 4, 4, 74)], 0),
                (&[(0x9000, 7, 4, version)], 0),
                (&[(0x9000, 7, 4, version)], 0),
            ],
            &tail,
        );
        assert_eq!(data.len(), 88);
        let (_, diagnostics) = ExifReader::new().read(&data).unwrap();
        assert!(
            diagnostics
                .iter()
                .any(|d| d.kind == crate::diagnostic::DiagnosticKind::OutOfBounds)
        );
        let (out, removed) = retain_blocks(&data, with_exif_but_not_xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        assert!(exif.ifd(IfdKind::EXIF).is_none());
    }

    #[test]
    fn a_read_cut_short_is_refused_before_its_pointers_are_scanned() {
        // IFD0 (65 SubIFDs, one past the limit; XMP; an Exif pointer of
        // two offsets, to the IFDs at 50 and 68) at 8. The read stopped at
        // the limit, which is what is reported: the pointers are not read
        // again past what the read did.
        let version = u32::from_le_bytes(*b"0232");
        let mut tail = Vec::new();
        tail.extend_from_slice(&50u32.to_le_bytes());
        tail.extend_from_slice(&68u32.to_le_bytes());
        tail.extend_from_slice(&[0; 65 * 4]);
        tail.extend_from_slice(b"<x:x/>");
        let data = laid_out(
            &[
                (
                    &[(0x014A, 4, 65, 94), (0x02BC, 1, 6, 354), (0x8769, 4, 2, 86)],
                    0,
                ),
                (&[(0x9000, 7, 4, version)], 0),
                (&[(0x9000, 7, 4, version)], 0),
            ],
            &tail,
        );
        assert!(kinds(&blocks(&data).unwrap()).contains(&BlockKind::Xmp));
        assert!(matches!(
            retain_blocks(&data, with_exif_but_not_xmp),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::SubIfds))
        ));
    }

    #[test]
    fn a_pages_own_interop_ifd_is_kept() {
        // IFD0 (XMP) at 8, IFD1 at 26 → its Exif IFD at 44 → its Interop
        // IFD at 62, the XMP at 80: each link is where the rewrite puts it.
        let data = laid_out(
            &[
                (&[(0x02BC, 1, 6, 80)], 26),
                (&[(0x8769, 4, 1, 44)], 0),
                (&[(0xA005, 4, 1, 62)], 0),
                (&[(0x0001, 2, 4, u32::from_le_bytes(*b"R98\0"))], 0),
            ],
            b"<x:x/>",
        );
        let (out, removed) = retain_blocks(&data, with_exif_but_not_xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        let interop = exif.ifd(IfdKind::Interop(Owner::Thumbnail)).unwrap();
        assert!(interop.entry(Tag::INTEROPERABILITY_INDEX).is_some());
    }

    #[test]
    fn an_exif_pointer_out_of_bounds_does_not_refuse_the_strip() {
        // IFD0 (XMP at 38, an Exif pointer past the end): the pointer leads
        // nowhere, so the rewrite drops nothing with it.
        let data = laid_out(
            &[(&[(0x02BC, 1, 6, 38), (0x8769, 4, 1, 0xFFFF0)], 0)],
            b"<x:x/>",
        );
        let (out, removed) = retain_blocks(&data, with_exif_but_not_xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        assert!(blocks(&out).unwrap().is_empty());
    }

    #[test]
    fn an_ifd_the_model_drops_refuses_the_strip() {
        // IFD0 { SubIFDs, XMP } and a SubIFD with no blocks whose first
        // entry has an invalid type: the model drops it, so would the
        // rewrite.
        let mut data = b"II*\0\x08\0\0\0\x02\0".to_vec();
        data.extend_from_slice(&[0x4A, 0x01, 4, 0, 1, 0, 0, 0, 38, 0, 0, 0]);
        data.extend_from_slice(&[0xBC, 0x02, 1, 0, 3, 0, 0, 0, b'<', b'x', b'>', 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&[1, 0]);
        data.extend_from_slice(&[0x00, 0x01, 99, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Xmp]);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn an_exif_pointer_stored_as_bytes_is_listed() {
        // IFD0's Exif pointer as one BYTE (offset 26), as some writers store
        // it and the model reads it: its Exif IFD is listed, so a strip that
        // rejects Exif is refused.
        let mut data = b"II*\0\x08\0\0\0\x01\0".to_vec();
        data.extend_from_slice(&[0x69, 0x87, 1, 0, 1, 0, 0, 0, 26, 0, 0, 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&[0; 6]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Exif]);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn a_subifd_two_ifds_share_refuses_the_strip() {
        // IFD0 { SubIFDs → 56, XMP } chained to IFD1 { SubIFDs → 56 }, and an
        // empty IFD at 56: the model keeps one link to it, so the rewrite
        // would drop the other.
        let mut data = b"II*\0\x08\0\0\0\x02\0".to_vec();
        data.extend_from_slice(&[0x4A, 0x01, 4, 0, 1, 0, 0, 0, 56, 0, 0, 0]);
        data.extend_from_slice(&[0xBC, 0x02, 1, 0, 3, 0, 0, 0, b'<', b'x', b'>', 0]);
        data.extend_from_slice(&[38, 0, 0, 0]);
        data.extend_from_slice(&[1, 0]);
        data.extend_from_slice(&[0x4A, 0x01, 4, 0, 1, 0, 0, 0, 56, 0, 0, 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&[0; 6]);
        assert_eq!(data.len(), 62);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
    }

    /// IFD0 with XMP, chained to IFD1 with JPEGInterchangeFormat at each of
    /// `offsets` and a length of 4, and a 4-byte thumbnail at 74 (IFD1's
    /// entries are three, so the thumbnail follows IFD1 at 74 either way).
    fn with_thumbnail_offsets(offsets: [u32; 2]) -> Vec<u8> {
        let mut data = b"II*\0\x08\0\0\0\x01\0".to_vec();
        data.extend_from_slice(&[0xBC, 0x02, 1, 0, 6, 0, 0, 0, 26, 0, 0, 0]);
        data.extend_from_slice(&32u32.to_le_bytes());
        data.extend_from_slice(b"<x:x/>");
        data.extend_from_slice(&3u16.to_le_bytes());
        for offset in offsets {
            data.extend_from_slice(&[0x01, 0x02, 4, 0, 1, 0, 0, 0]);
            data.extend_from_slice(&offset.to_le_bytes());
        }
        data.extend_from_slice(&[0x02, 0x02, 4, 0, 1, 0, 0, 0, 4, 0, 0, 0]);
        data.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(data.len(), 74);
        data.extend_from_slice(b"\xFF\xD8\xFF\xD9");
        data
    }

    #[test]
    fn a_removed_block_sharing_bytes_with_a_strip_refuses_the_strip() {
        // IFD0 { XMLPacket, StripOffsets, StripByteCounts }, the XMP value
        // and the one strip the same 6 bytes at 50: the writer would free
        // the strip with the XMP.
        let mut data = b"II*\0\x08\0\0\0\x03\0".to_vec();
        data.extend_from_slice(&[0xBC, 0x02, 1, 0, 6, 0, 0, 0, 50, 0, 0, 0]);
        data.extend_from_slice(&[0x11, 0x01, 4, 0, 1, 0, 0, 0, 50, 0, 0, 0]);
        data.extend_from_slice(&[0x17, 0x01, 4, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
        data.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(data.len(), 50);
        data.extend_from_slice(b"<x:x/>");
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { what }) if what.contains("image data")
        ));
        // Keeping the XMP keeps the strip too.
        retain_blocks(&data, |_| true).unwrap();
    }

    #[test]
    fn a_removed_block_apart_from_the_strips_goes() {
        // IFD0 { XMLPacket, StripOffsets, StripByteCounts }, the XMP value
        // and the strip 6 bytes each at 50 and 56, in either order: they
        // share no bytes, so the XMP goes and the strip stays.
        for (xmp_at, strip_at) in [(50u32, 56u32), (56, 50)] {
            let mut data = b"II*\0\x08\0\0\0\x03\0".to_vec();
            data.extend_from_slice(&[0xBC, 0x02, 1, 0, 6, 0, 0, 0]);
            data.extend_from_slice(&xmp_at.to_le_bytes());
            data.extend_from_slice(&[0x11, 0x01, 4, 0, 1, 0, 0, 0]);
            data.extend_from_slice(&strip_at.to_le_bytes());
            data.extend_from_slice(&[0x17, 0x01, 4, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
            data.extend_from_slice(&0u32.to_le_bytes());
            assert_eq!(data.len(), 50);
            let (first, second): (&[u8], &[u8]) = if xmp_at < strip_at {
                (b"<x:x/>", b"PIXELS")
            } else {
                (b"PIXELS", b"<x:x/>")
            };
            data.extend_from_slice(first);
            data.extend_from_slice(second);
            let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
            assert_eq!(kinds(&removed), [BlockKind::Xmp]);
            let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
            assert!(exif.entry(Tag::XML_PACKET).is_none());
            let offsets = exif.entry(Tag::STRIP_OFFSETS).unwrap().value();
            let at = usize::try_from(offsets.u32s().next().unwrap()).unwrap();
            assert_eq!(out.get(at..at + 6), Some(&b"PIXELS"[..]), "{xmp_at}");
        }
    }

    #[test]
    fn two_different_thumbnail_offsets_refuse_the_strip() {
        // The second offset points elsewhere: the rewrite would lose it.
        let data = with_thumbnail_offsets([74, 70]);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn two_equal_thumbnail_offsets_strip() {
        // The same offset twice: nothing is lost, so stripping the XMP works
        // and keeps the thumbnail.
        let data = with_thumbnail_offsets([74, 74]);
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        assert_eq!(exif.thumbnail(), Some(&b"\xFF\xD8\xFF\xD9"[..]));
    }

    #[test]
    fn an_ifd_chained_after_a_subifd_refuses_the_strip() {
        // IFD0 { SubIFDs → 38, XMP }; the SubIFD at 38 chains to an empty
        // IFD at 44, which the model does not follow: the rewrite would make
        // it unreachable.
        let mut data = b"II*\0\x08\0\0\0\x02\0".to_vec();
        data.extend_from_slice(&[0x4A, 0x01, 4, 0, 1, 0, 0, 0, 38, 0, 0, 0]);
        data.extend_from_slice(&[0xBC, 0x02, 1, 0, 3, 0, 0, 0, b'<', b'x', b'>', 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&[0, 0, 44, 0, 0, 0]);
        data.extend_from_slice(&[0; 6]);
        assert_eq!(data.len(), 50);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn an_exif_ifd_two_pages_share_refuses_the_strip() {
        // IFD0 { Exif → 56, XMP } chained to IFD1 { Exif → 56 }: the rewrite
        // keeps only IFD0's pointer, so page 2 would lose its Exif.
        let mut data = b"II*\0\x08\0\0\0\x02\0".to_vec();
        data.extend_from_slice(&[0xBC, 0x02, 1, 0, 3, 0, 0, 0, b'<', b'x', b'>', 0]);
        data.extend_from_slice(&[0x69, 0x87, 4, 0, 1, 0, 0, 0, 56, 0, 0, 0]);
        data.extend_from_slice(&[38, 0, 0, 0]);
        data.extend_from_slice(&[1, 0]);
        data.extend_from_slice(&[0x69, 0x87, 4, 0, 1, 0, 0, 0, 56, 0, 0, 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&[0; 6]);
        assert_eq!(data.len(), 62);
        assert!(matches!(
            retain_blocks(&data, with_exif_but_not_xmp),
            Err(Error::Unsupported { .. })
        ));
    }
}

mod extras {
    use crate::container::dispatch::Container;
    use crate::container::{Input, Slice};
    use crate::error::Result;

    /// An input whose length is not known.
    struct Unmeasured<'a>(Slice<'a>);

    impl Input for Unmeasured<'_> {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool> {
            self.0.read_at(offset, buf)
        }

        fn len(&mut self) -> Result<Option<u64>> {
            Ok(None)
        }
    }

    #[test]
    fn an_input_of_unknown_length_is_an_error() {
        let mut input = Unmeasured(Slice(crate::test_util::files::EMPTY_TIFF));
        let mut tiff = super::super::Tiff::open(&mut input);
        assert!(tiff.xmp().is_err());
        assert!(tiff.icc().is_err());
    }
}

#[cfg(feature = "std")]
mod large {
    use alloc::vec::Vec;

    use crate::container::blocks_from;
    use crate::error::Error;
    use crate::test_util::files::EMPTY_TIFF;
    use crate::test_util::streams::{FailingStream, Sparse};

    #[test]
    fn a_subifd_table_crossing_4_gib_is_an_error() {
        // IFD0's SubIFDs: 4 LONGs at 2^32 - 8, in a file 8 bytes past
        // 4 GiB. The last two cannot be read with a TIFF offset.
        let mut head = b"II*\0\x08\0\0\0\x01\0".to_vec();
        head.extend_from_slice(&[0x4A, 0x01, 4, 0, 4, 0, 0, 0, 0xF8, 0xFF, 0xFF, 0xFF]);
        head.extend_from_slice(&[0, 0, 0, 0]);
        let stream = Sparse::new(head, Vec::new(), (1 << 32) + 8);
        assert!(matches!(blocks_from(stream), Err(Error::Malformed { .. })));
    }

    #[test]
    fn a_tiff_of_4_gib_is_not_rewritten() {
        // IFD0 with XMP, in a file 4 GiB long: listing works, but neither a
        // strip nor a write rewrites it.
        let mut head = b"II*\0\x08\0\0\0\x01\0".to_vec();
        head.extend_from_slice(&[0xBC, 0x02, 1, 0, 3, 0, 0, 0, b'<', b'x', b'>', 0]);
        head.extend_from_slice(&[0, 0, 0, 0]);
        let stream = || Sparse::new(head.clone(), Vec::new(), 1 << 32);
        assert_eq!(blocks_from(stream()).unwrap().len(), 1);
        let unsupported =
            |result: crate::error::Result<()>| matches!(result, Err(Error::Unsupported { .. }));
        let strip =
            crate::container::retain_blocks_stream(stream(), std::io::sink(), |_| false).map(drop);
        assert!(unsupported(strip));
        let write =
            crate::ExifWriter::new().write_stream(&crate::Exif::new(), stream(), std::io::sink());
        assert!(unsupported(write));
    }

    #[test]
    fn a_failed_read_in_a_subifd_table_is_an_io_error() {
        // IFD0's SubIFDs: 2 LONGs at 8192, a page the stream cannot read.
        let mut data = b"II*\0\x08\0\0\0\x01\0".to_vec();
        data.extend_from_slice(&[0x4A, 0x01, 4, 0, 2, 0, 0, 0, 0, 0x20, 0, 0]);
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.resize(8192 + 8, 0);
        let stream = FailingStream::new(&data, 4096);
        let result = blocks_from(stream);
        assert!(matches!(result, Err(Error::Io(_))), "{result:?}");
    }

    #[test]
    fn a_large_file_written_from_a_small_source_is_not_refused() {
        // The file is 4 GiB, but the caller's source is what the write
        // copies from, and it is small.
        let source = EMPTY_TIFF;
        let stream = Sparse::new(source.to_vec(), Vec::new(), 1 << 32);
        let (exif, _) = crate::ExifReader::new().read(source).unwrap();
        let mut out = Vec::new();
        crate::ExifWriter::new()
            .source(source)
            .write_stream(&exif, stream, &mut out)
            .unwrap();
        assert!(out.starts_with(b"II*\0"));
    }
}

mod own_file {
    use alloc::string::String;
    use alloc::vec::Vec;

    use crate::error::Error;
    use crate::ifd::{Entry, IfdKind};
    use crate::tag::Tag;
    use crate::test_util::files::contains;
    use crate::value::Value;
    use crate::{Exif, ExifReader, ExifWriter};

    /// Where IFD0's next-IFD field sits in [`tiff`]: after the header and
    /// nine entries.
    const NEXT_IFD_AT: usize = 8 + 2 + 9 * 12;
    /// Where [`tiff`]'s strip starts: right after IFD0.
    const STRIP_AT: usize = NEXT_IFD_AT + 4;

    /// A one-row, 8-bit grayscale TIFF holding `pixels`, in one strip after
    /// IFD0.
    fn tiff(pixels: &[u8]) -> Vec<u8> {
        let width = u32::try_from(pixels.len()).unwrap();
        let entries: [(u16, u16, u32); 9] = [
            (0x0100, 4, width),
            (0x0101, 3, 1),
            (0x0102, 3, 8),
            (0x0103, 3, 1),
            (0x0106, 3, 1),
            (0x0111, 4, STRIP_AT as u32),
            (0x0115, 3, 1),
            (0x0116, 3, 1),
            (0x0117, 4, width),
        ];
        let mut data = b"II*\0\x08\0\0\0".to_vec();
        data.extend_from_slice(&9u16.to_le_bytes());
        for (tag, ty, value) in entries {
            data.extend_from_slice(&tag.to_le_bytes());
            data.extend_from_slice(&ty.to_le_bytes());
            data.extend_from_slice(&1u32.to_le_bytes());
            if ty == 3 {
                data.extend_from_slice(&u16::try_from(value).unwrap().to_le_bytes());
                data.extend_from_slice(&[0, 0]);
            } else {
                data.extend_from_slice(&value.to_le_bytes());
            }
        }
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(pixels);
        data
    }

    fn read(data: &[u8]) -> Exif {
        ExifReader::new().read(data).unwrap().0
    }

    /// The bytes the file's strip points at.
    fn strip_of(data: &[u8]) -> Vec<u8> {
        let exif = read(data);
        let at = exif.get_tag::<u32>(Tag::STRIP_OFFSETS).unwrap().unwrap();
        let len = exif
            .get_tag::<u32>(Tag::STRIP_BYTE_COUNTS)
            .unwrap()
            .unwrap();
        data[at as usize..(at + len) as usize].to_vec()
    }

    /// [`tiff`] with IFD1 holding a 4-byte JPEG thumbnail after the strip.
    fn with_thumbnail(pixels: &[u8]) -> Vec<u8> {
        let mut data = tiff(pixels);
        let ifd1 = u32::try_from(data.len()).unwrap();
        data[NEXT_IFD_AT..STRIP_AT].copy_from_slice(&ifd1.to_le_bytes());
        let jpeg_at = ifd1 + 2 + 2 * 12 + 4;
        data.extend_from_slice(&2u16.to_le_bytes());
        for (tag, value) in [(0x0201u16, jpeg_at), (0x0202, 4)] {
            data.extend_from_slice(&tag.to_le_bytes());
            data.extend_from_slice(&4u16.to_le_bytes());
            data.extend_from_slice(&1u32.to_le_bytes());
            data.extend_from_slice(&value.to_le_bytes());
        }
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(b"\xFF\xD8\xFF\xD9");
        data
    }

    #[test]
    fn metadata_read_without_the_thumbnail_is_written() {
        // The model keeps IFD1's thumbnail references as entries; a walk
        // with the default options would extract them instead.
        let data = with_thumbnail(&[7, 8, 9]);
        let (exif, _) = ExifReader::new().load_thumbnail(false).read(&data).unwrap();
        assert!(
            exif.ifd(IfdKind::Thumbnail)
                .unwrap()
                .entry(Tag::JPEG_INTERCHANGE_FORMAT)
                .is_some()
        );
        let out = ExifWriter::new().write(&exif, &data).unwrap();
        assert_eq!(read(&out).thumbnail(), Some(&b"\xFF\xD8\xFF\xD9"[..]));
        assert_eq!(strip_of(&out), [7, 8, 9]);
    }

    #[test]
    fn a_thumbnail_not_extracted_is_stripped() {
        let data = with_thumbnail(&[7, 8, 9]);
        let (mut exif, _) = ExifReader::new().load_thumbnail(false).read(&data).unwrap();
        assert_eq!(exif.strip(crate::Strip::THUMBNAIL), 1);
        let out = ExifWriter::new().write(&exif, &data).unwrap();
        assert_eq!(read(&out).thumbnail(), None);
        assert!(!contains(&out, b"\xFF\xD8\xFF\xD9"));
        assert_eq!(strip_of(&out), [7, 8, 9]);
    }

    #[test]
    fn a_thumbnail_overlapping_the_image_keeps_the_image() {
        // IFD1's thumbnail reference points at the strip: removing the
        // reference must not free the strip's bytes.
        let mut data = with_thumbnail(&[7, 8, 9]);
        let ifd1 = data.len() - 4 - 4 - 2 * 12 - 2;
        let field = ifd1 + 2 + 8;
        data[field..field + 4].copy_from_slice(&u32::try_from(STRIP_AT).unwrap().to_le_bytes());
        let (mut exif, _) = ExifReader::new().load_thumbnail(false).read(&data).unwrap();
        assert_eq!(exif.strip(crate::Strip::THUMBNAIL), 1);
        let out = ExifWriter::new().write(&exif, &data).unwrap();
        assert_eq!(strip_of(&out), [7, 8, 9]);
    }

    #[test]
    fn every_copy_of_an_unextracted_thumbnail_is_freed() {
        // IFD1 references two thumbnails, by two offset/length pairs.
        let mut data = tiff(&[7, 8, 9]);
        let ifd1 = u32::try_from(data.len()).unwrap();
        data[NEXT_IFD_AT..STRIP_AT].copy_from_slice(&ifd1.to_le_bytes());
        let first = ifd1 + 2 + 4 * 12 + 4;
        data.extend_from_slice(&4u16.to_le_bytes());
        for (tag, value) in [
            (0x0201u16, first),
            (0x0201, first + 4),
            (0x0202, 4),
            (0x0202, 4),
        ] {
            data.extend_from_slice(&tag.to_le_bytes());
            data.extend_from_slice(&4u16.to_le_bytes());
            data.extend_from_slice(&1u32.to_le_bytes());
            data.extend_from_slice(&value.to_le_bytes());
        }
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(b"\xFF\xD8\x01\xD9\xFF\xD8\x02\xD9");
        let (mut exif, _) = ExifReader::new().load_thumbnail(false).read(&data).unwrap();
        assert_eq!(exif.strip(crate::Strip::THUMBNAIL), 1);
        let out = ExifWriter::new().write(&exif, &data).unwrap();
        for payload in [b"\xFF\xD8\x01\xD9", b"\xFF\xD8\x02\xD9"] {
            assert!(!contains(&out, payload), "{payload:?} was left");
        }
        assert_eq!(strip_of(&out), [7, 8, 9]);
    }

    #[test]
    fn only_a_known_thumbnail_pair_is_freed() {
        // Three offsets and two lengths: only the first pair is known to
        // belong together, so the other two spans stay.
        let mut data = tiff(&[7, 8, 9]);
        let ifd1 = u32::try_from(data.len()).unwrap();
        data[NEXT_IFD_AT..STRIP_AT].copy_from_slice(&ifd1.to_le_bytes());
        let first = ifd1 + 2 + 5 * 12 + 4;
        data.extend_from_slice(&5u16.to_le_bytes());
        for (tag, value) in [
            (0x0201u16, first),
            (0x0201, first + 4),
            (0x0201, first + 8),
            (0x0202, 4),
            (0x0202, 4),
        ] {
            data.extend_from_slice(&tag.to_le_bytes());
            data.extend_from_slice(&4u16.to_le_bytes());
            data.extend_from_slice(&1u32.to_le_bytes());
            data.extend_from_slice(&value.to_le_bytes());
        }
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(b"\xFF\xD8\x01\xD9\xFF\xD8\x02\xD9\xFF\xD8\x03\xD9");
        let (mut exif, _) = ExifReader::new().load_thumbnail(false).read(&data).unwrap();
        assert_eq!(exif.strip(crate::Strip::THUMBNAIL), 1);
        let out = ExifWriter::new().write(&exif, &data).unwrap();
        assert!(!contains(&out, b"\xFF\xD8\x01\xD9"));
        assert!(contains(&out, b"\xFF\xD8\x02\xD9"));
        assert!(contains(&out, b"\xFF\xD8\x03\xD9"));
        assert_eq!(strip_of(&out), [7, 8, 9]);
    }

    #[test]
    fn a_tiff_file_can_leave_out_unreferenced_bytes() {
        let mut data = tiff(&[7, 8, 9]);
        data.extend_from_slice(b"ORPHANSECRET");
        let exif = read(&data);
        let has = |out: &[u8]| contains(out, b"ORPHANSECRET");
        assert!(has(&ExifWriter::new().write(&exif, &data).unwrap()));
        let out = ExifWriter::new()
            .preserve_unreferenced(false)
            .write(&exif, &data)
            .unwrap();
        assert!(!has(&out), "unreferenced bytes survived");
        assert_eq!(strip_of(&out), [7, 8, 9]);
        assert_eq!(read(&out), exif);
    }

    #[test]
    fn the_check_reads_references_within_the_budget() {
        // The write's budget is smaller than the file's strip arrays.
        let target = tiff(&[7, 8, 9]);
        let exif = read(&target);
        let limits = crate::Limits::DEFAULT.max_metadata(2);
        let result = ExifWriter::new().limits(limits).write(&exif, &target);
        assert!(matches!(result, Err(Error::LimitExceeded(_))), "{result:?}");
    }

    #[test]
    fn metadata_from_another_tiff_is_refused() {
        // The model would copy a two-byte strip from the target's offsets.
        let source = tiff(&[1, 2]);
        let target = tiff(&[7, 8, 9]);
        let result = ExifWriter::new().write(&read(&source), &target);
        assert!(
            matches!(result, Err(Error::Unsupported { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn metadata_without_the_image_is_refused() {
        // A model with no strips (built from scratch, or read from a JPEG)
        // would write a TIFF file without its image.
        let target = tiff(&[7, 8, 9]);
        let result = ExifWriter::new().write(&Exif::new(), &target);
        assert!(
            matches!(result, Err(Error::Unsupported { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn metadata_read_from_the_file_is_written() {
        let target = tiff(&[7, 8, 9]);
        let mut exif = read(&target);
        exif.set_tag(Tag::ARTIST, "Jane").unwrap();
        let out = ExifWriter::new().write(&exif, &target).unwrap();
        assert_eq!(
            read(&out)
                .get_tag::<String>(Tag::ARTIST)
                .unwrap()
                .as_deref(),
            Some("Jane")
        );
        assert_eq!(strip_of(&out), [7, 8, 9]);
    }

    #[test]
    fn merged_metadata_lands_on_a_reencoded_tiff() {
        let mut source = read(&tiff(&[1, 2]));
        source.set_tag(Tag::MAKE, "Canon").unwrap();
        source.set_tag(Tag::ORIENTATION, 6u16).unwrap();
        source
            .set_tag(Tag::DATE_TIME_ORIGINAL, "2024:05:01 12:00:00")
            .unwrap();
        source.set_tag(Tag::GPS_LATITUDE_REF, "N").unwrap();
        source
            .insert(Entry::new(
                Tag::MAKER_NOTE,
                Value::Undefined(b"vendor".to_vec()),
            ))
            .unwrap();

        let target = tiff(&[7, 8, 9]);
        let mut exif = read(&target);
        // Make, Orientation, DateTimeOriginal, GPSLatitudeRef: not the
        // MakerNote, nor the source's layout.
        assert_eq!(exif.merge(&source, |_, _| true), 4);
        let out = ExifWriter::new().write(&exif, &target).unwrap();

        let back = read(&out);
        assert_eq!(
            back.get_tag::<String>(Tag::MAKE).unwrap().as_deref(),
            Some("Canon")
        );
        assert_eq!(back.get_tag::<u16>(Tag::ORIENTATION).unwrap(), Some(6));
        assert!(back.entry(Tag::DATE_TIME_ORIGINAL).is_some());
        assert!(back.ifd(IfdKind::GPS).is_some());
        assert!(back.entry(Tag::MAKER_NOTE).is_none());
        assert_eq!(back.get_tag::<u32>(Tag::IMAGE_WIDTH).unwrap(), Some(3));
        assert_eq!(strip_of(&out), [7, 8, 9]);
    }
}
