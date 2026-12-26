mod blocks {
    use alloc::vec;
    use alloc::vec::Vec;

    use crate::ExifReader;
    use crate::container::blocks::tests::*;
    use crate::container::{Block, BlockKind, blocks, retain_blocks};
    use crate::error::Error;
    use crate::ifd::{IfdKind, Owner};
    use crate::tag::Tag;
    use crate::test_util::files::contains;
    use crate::test_util::files::tiff::{ASCII, BYTE, Entry, LONG, SHORT, Tiff, UNDEFINED};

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
    /// InterColorProfile, the last four's 6-byte values before it.
    fn sample() -> Vec<u8> {
        let mut t = Tiff::new();
        let xmp = t.blob(b"<x:x/>");
        let iptc = t.blob(b"iptc!!");
        let photoshop = t.blob(b"8BIM!!");
        let icc = t.blob(b"icc!!!");
        let ifd0 = t.ifd(
            &[
                (0x0100, SHORT, 1, 64),
                (0x02BC, BYTE, 6, xmp),
                (0x83BB, UNDEFINED, 6, iptc),
                (0x8649, BYTE, 6, photoshop),
                (0x8773, UNDEFINED, 6, icc),
            ],
            0,
        );
        t.root(ifd0)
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
    /// order, IFD0 first. Values of 4 bytes or less are inline; longer ones
    /// follow each IFD; `tag` 0x8769 with `value` empty points to the next
    /// IFD as an Exif IFD instead of chaining it.
    fn chain(ifds: &[&[(u16, u16, &[u8])]]) -> Vec<u8> {
        let mut t = Tiff::new();
        let mut ifd0 = None;
        // The field that is to point at the next IFD.
        let mut link = None;
        for entries in ifds {
            let mut fields: Vec<Entry> = Vec::new();
            let mut longer = Vec::new();
            let mut exif = None;
            for (index, &(tag, ty, value)) in entries.iter().enumerate() {
                let index = u32::try_from(index).unwrap();
                if tag == 0x8769 {
                    exif = Some(index);
                    fields.push((tag, ty, 1, 0));
                    continue;
                }
                // The count is in values of the type, not bytes.
                let size = match ty {
                    3 | 8 => 2,
                    4 | 9 | 11 | 13 => 4,
                    5 | 10 | 12 => 8,
                    _ => 1,
                };
                let count = u32::try_from(value.len() / size).unwrap();
                let field = if value.len() <= 4 {
                    // Inline, in the entry's value field.
                    let mut field = [0u8; 4];
                    field[..value.len()].copy_from_slice(value);
                    t.inline(field)
                } else {
                    longer.push((index, value));
                    0
                };
                fields.push((tag, ty, count, field));
            }
            let at = t.ifd(&fields, 0);
            for (index, value) in longer {
                let value = t.blob(value);
                t.patch(Tiff::field(at, index), value);
            }
            if let Some(link) = link {
                t.patch(link, at);
            }
            ifd0.get_or_insert(at);
            let entries = u32::try_from(entries.len()).unwrap();
            link = Some(match exif {
                Some(index) => Tiff::field(at, index),
                None => Tiff::next(at, entries),
            });
        }
        t.root(ifd0.unwrap())
    }

    #[test]
    fn short_pointers_are_followed() {
        // Big-endian IFD0 with a GPS pointer stored as SHORT, to a GPS
        // IFD with one entry (GPSVersionID).
        let mut t = Tiff::big_endian();
        let version = t.inline([2, 3, 0, 0]);
        let gps = t.ifd(&[(0x0000, BYTE, 4, version)], 0);
        let pointer = t.short(u16::try_from(gps).unwrap());
        let ifd0 = t.ifd(&[(0x8825, SHORT, 1, pointer)], 0);
        let data = t.root(ifd0);
        let found = blocks(&data).unwrap();
        assert_eq!(kinds(&found), [BlockKind::Exif]);
        let gps = u64::from(gps);
        assert_eq!(found[0].range, gps..gps + 2 + 12 + 4);
    }

    #[test]
    fn too_many_ifds_is_an_error_not_a_shorter_list() {
        // 1,025 IFDs in a chain: 1,024 empty ones, then one holding XMP.
        let mut t = Tiff::new();
        let xmp = t.blob(b"<x:x/>");
        let mut next = t.ifd(&[(0x02BC, BYTE, 6, xmp)], 0);
        for _ in 0..crate::container::tiff::blocks::MAX_IFDS {
            next = t.ifd(&[], next);
        }
        let data = t.root(next);
        assert!(matches!(
            blocks(&data),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::Ifds))
        ));
    }

    #[test]
    fn repeated_sub_ifd_offsets_are_queued_once() {
        // IFD0 whose SubIFDs list one empty IFD 100,000 times.
        const COUNT: u32 = 100_000;
        let mut t = Tiff::new();
        let empty = t.ifd(&[], 0);
        let table = t.longs(&vec![empty; COUNT as usize]);
        let ifd0 = t.ifd(&[(0x014A, LONG, COUNT, table)], 0);
        let data = t.root(ifd0);
        assert!(blocks(&data).unwrap().is_empty());
    }

    #[test]
    fn a_pointer_table_past_the_end_is_skipped_unread() {
        // IFD0 whose SubIFDs claim 2^30 offsets, at IFD0 itself, in a file
        // of just that IFD: nothing is read or allocated for them, and
        // nothing is listed.
        let mut t = Tiff::new();
        let ifd0 = t.pos();
        t.ifd(&[(0x014A, LONG, 1 << 30, ifd0)], 0);
        let data = t.root(ifd0);
        assert!(blocks(&data).unwrap().is_empty());
    }

    #[test]
    fn a_model_missing_ifds_is_not_stripped() {
        // IFD0 with 65 SubIFDs, the last holding XMP: the model reads
        // 64, so it could not remove that XMP.
        const COUNT: u32 = 65;
        let mut t = Tiff::new();
        let mut sub_ifds: Vec<u32> = (0..COUNT - 1).map(|_| t.ifd(&[], 0)).collect();
        let xmp = t.blob(b"<x:x/>");
        sub_ifds.push(t.ifd(&[(0x02BC, BYTE, 6, xmp)], 0));
        let table = t.longs(&sub_ifds);
        let ifd0 = t.ifd(&[(0x014A, LONG, COUNT, table)], 0);
        let data = t.root(ifd0);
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
        // An Exif IFD is Exif, and its tags are walked: the IPTC it holds
        // goes with it.
        let data = chain(&[&[(0x8769, 4, b"")], &[(0x83BB, 7, b"iptc!!")]]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [Exif, Iptc]);
        let (out, removed) = strip_checked(&data, rendering, &[b"iptc!!"], &[]);
        assert_eq!(kinds(&removed), [Exif, Iptc]);
        assert!(blocks(&out).unwrap().is_empty());
        let (out, _) = retain_blocks(&data, with_exif).unwrap();
        assert_eq!(kinds(&blocks(&out).unwrap()), [Exif]);
        // An IFD that points at itself is visited once.
        let mut t = Tiff::new();
        let xmp = t.blob(b"<x:x/>");
        let ifd0 = t.pos();
        t.ifd(&[(0x02BC, BYTE, 6, xmp)], ifd0);
        let looped = t.root(ifd0);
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
        assert_eq!(held, [crate::value::Value::Byte(b"<b:b/>".into())]);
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
        // IFD0 with an XMP value past the end, and an Exif pointer to a
        // one-entry IFD cut short by the end of the file: its entry count
        // and two bytes of the entry are all there is.
        let mut t = Tiff::new();
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, 0xFF), (0x8769, LONG, 1, 0)], 0);
        let exif = t.raw(&[1, 0, 0, 0]);
        t.patch(Tiff::field(ifd0, 1), exif);
        let data = t.root(ifd0);
        let len = data.len() as u64;
        let found = blocks(&data).unwrap();
        assert_eq!(kinds(&found), [Exif]);
        assert_eq!(found[0].range, u64::from(exif)..len);
        assert!(found.iter().all(|b| b.range.end <= len));
    }

    #[test]
    fn every_entry_sharing_a_removed_value_goes() {
        // Two pages whose XMP entries point at the same bytes: one block,
        // and removing it removes both entries.
        let mut t = Tiff::new();
        let shared = t.blob(b"<a:a/>");
        // Page 2's own value, which nothing points at.
        t.blob(b"<b:b/>");
        let ifd1 = t.ifd(&[(0x02BC, BYTE, 6, shared)], 0);
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, shared)], ifd1);
        let data = t.root(ifd0);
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
            Some(&Value::Undefined(b"ab".into()))
        );
    }

    #[test]
    fn an_inline_copy_the_model_lacks_is_an_error() {
        // IFD0 { SubIFDs, IPTC "ab" inline }, and after it a SubIFD the
        // model drops (its first entry has an invalid type) holding IPTC
        // "cd" inline. IFD0 comes first, so its copy is listed first.
        let mut t = Tiff::new();
        let ab = t.inline(*b"ab\0\0");
        let ifd0 = t.ifd(&[(0x014A, LONG, 1, 0), (0x83BB, UNDEFINED, 2, ab)], 0);
        let cd = t.inline(*b"cd\0\0");
        let sub_ifd = t.ifd(&[(0x0100, 99, 1, 0), (0x83BB, UNDEFINED, 2, cd)], 0);
        t.patch(Tiff::field(ifd0, 0), sub_ifd);
        let data = t.root(ifd0);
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
        let mut t = Tiff::new();
        let at = t.blob(b"<a:a/>!!");
        let ifd1 = t.ifd(&[(0x02BC, BYTE, 8, at)], 0);
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, at)], ifd1);
        let data = t.root(ifd0);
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
            Some(&Value::Byte(b"<b:b/>".into()))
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
        let mut t = Tiff::new();
        let empty = t.ifd(&[], 0);
        let entries = n + if overlapping { count } else { 0 };
        let table = t.longs(&vec![empty; entries as usize]);
        let mut next = 0;
        for i in (0..count).rev() {
            let start = table + if overlapping { 4 * i } else { 0 };
            next = t.ifd(&[(0x014A, LONG, n, start)], next);
        }
        t.root(next)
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
        let mut t = Tiff::new();
        let xmp = t.blob(b"<x:x/>");
        let icc = t.blob(b"icc!!!");
        let ifd0 = t.ifd(
            &[
                (0x02BC, BYTE, 6, xmp),
                (0x8773, UNDEFINED, 6, icc),
                (0x8773, UNDEFINED, 6, icc),
            ],
            0,
        );
        let data = t.root(ifd0);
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
        let mut t = Tiff::new();
        let outer = t.blob(b"<x:xmpmeta/>....");
        let ifd1 = t.ifd(&[(0x02BC, BYTE, 6, outer + 2)], 0);
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 16, outer)], ifd1);
        let data = t.root(ifd0);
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
        assert_eq!(left, [&Value::Byte(b":xmpme".into())]);
    }

    #[test]
    fn a_table_read_as_short_and_as_long_is_read_both_ways() {
        // The same 8 bytes, read first as 2 LONG offsets (by IFD0) and then
        // as 4 SHORT ones (by IFD1): an IFD holding XMP, IFD0, an empty IFD
        // and IFD0 again. Read as LONGs, IFD0's offset is each one's high
        // half, so both point past the file. Only the SHORT reading reaches
        // the IFD holding XMP: it must not be skipped as a table already
        // read.
        let mut t = Tiff::new();
        let ifd0 = t.ifd(&[(0x014A, LONG, 2, 0)], 0);
        let xmp = t.blob(b"<x:x/>");
        let with_xmp = t.ifd(&[(0x02BC, BYTE, 6, xmp)], 0);
        let empty = t.ifd(&[], 0);
        let table = t.shorts(&[with_xmp, ifd0, empty, ifd0].map(|at| u16::try_from(at).unwrap()));
        let ifd1 = t.ifd(&[(0x014A, SHORT, 4, table)], 0);
        t.patch(Tiff::field(ifd0, 0), table);
        t.patch(Tiff::next(ifd0, 1), ifd1);
        let data = t.root(ifd0);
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
        // An Exif pointer declaring 0 values, its field naming an empty
        // IFD: it is not a pointer, so nothing is listed.
        let mut t = Tiff::new();
        let empty = t.ifd(&[], 0);
        let ifd0 = t.ifd(&[(0x8769, LONG, 0, empty)], 0);
        let data = t.root(ifd0);
        assert!(blocks(&data).unwrap().is_empty());
    }

    #[test]
    fn repeated_blocks_are_listed_once_whatever_lies_between() {
        // XMP on pages 1 and 3 and ICC on page 2, all three at one value:
        // XMP, ICC, XMP at one range. Listed once each, and removing the
        // XMP keeps the ICC.
        let mut t = Tiff::new();
        let at = t.blob(b"<x:x/>");
        let ifd2 = t.ifd(&[(0x02BC, BYTE, 6, at)], 0);
        let ifd1 = t.ifd(&[(0x8773, UNDEFINED, 6, at)], ifd2);
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, at)], ifd1);
        let data = t.root(ifd0);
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
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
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
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        assert_eq!(kinds(&blocks(&out).unwrap()), [BlockKind::Exif]);
    }

    #[test]
    fn an_exif_gps_or_interop_pointer_the_rewrite_would_drop_or_move_refuses_the_strip() {
        // IFD0 (XMP, Exif) chained to IFD1 (Exif), both pointing at the same
        // Exif IFD: the model holds that Exif IFD once, in IFD0's set, so
        // the rewrite would drop IFD1's pointer.
        let shared = {
            let mut t = Tiff::new();
            let version = t.inline(*b"0232");
            let exif = t.ifd(&[(0x9000, UNDEFINED, 4, version)], 0);
            let ifd1 = t.ifd(&[(0x8769, LONG, 1, exif)], 0);
            let xmp = t.blob(b"<x:x/>");
            let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp), (0x8769, LONG, 1, exif)], ifd1);
            t.root(ifd0)
        };
        // IFD0 (XMP, Exif), its Exif IFD holding the GPS pointer: the
        // rewrite would move it under IFD0.
        let misplaced = {
            let mut t = Tiff::new();
            let north = t.inline(*b"N\0\0\0");
            let gps = t.ifd(&[(0x0001, ASCII, 2, north)], 0);
            let exif = t.ifd(&[(0x8825, LONG, 1, gps)], 0);
            let xmp = t.blob(b"<x:x/>");
            let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp), (0x8769, LONG, 1, exif)], 0);
            t.root(ifd0)
        };
        // IFD0 (XMP, Exif) chained to IFD1 (Exif), whose Exif IFDs both
        // point at one Interop IFD: the model holds it once, in IFD0's set,
        // so IFD1's link would go.
        let shared_interop = {
            let mut t = Tiff::new();
            let r98 = t.inline(*b"R98\0");
            let interop = t.ifd(&[(0x0001, ASCII, 4, r98)], 0);
            let exif0 = t.ifd(&[(0xA005, LONG, 1, interop)], 0);
            let exif1 = t.ifd(&[(0xA005, LONG, 1, interop)], 0);
            let ifd1 = t.ifd(&[(0x8769, LONG, 1, exif1)], 0);
            let xmp = t.blob(b"<x:x/>");
            let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp), (0x8769, LONG, 1, exif0)], ifd1);
            t.root(ifd0)
        };
        // IFD0 (XMP, an Interop pointer) and its Interop IFD: the rewrite
        // would move it under an Exif IFD.
        let misplaced_interop = {
            let mut t = Tiff::new();
            let r98 = t.inline(*b"R98\0");
            let interop = t.ifd(&[(0x0001, ASCII, 4, r98)], 0);
            let xmp = t.blob(b"<x:x/>");
            let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp), (0xA005, LONG, 1, interop)], 0);
            t.root(ifd0)
        };
        for data in [shared, misplaced, shared_interop, misplaced_interop] {
            assert!(kinds(&blocks(&data).unwrap()).contains(&BlockKind::Xmp));
            assert!(matches!(
                retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
                Err(Error::Unsupported { what }) if what.contains("pointer")
            ));
        }
    }

    #[test]
    fn a_tiff_read_cut_short_by_a_limit_is_not_rewritten() {
        // IFD0 chained to IFD1: with one IFD allowed, the read stops before
        // the second page, which a rewrite would lose.
        let mut t = Tiff::new();
        let ifd1 = t.ifd(&[(0x0100, SHORT, 1, 4)], 0);
        let ifd0 = t.ifd(&[(0x0100, SHORT, 1, 8)], ifd1);
        let data = t.root(ifd0);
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
        // IFD0 (XMP, GPS), its GPS IFD holding private tag 0xA005 as a LONG
        // naming IFD0. In a GPS IFD that is GPS data, not an Interop pointer
        // to IFD0: the strip holds.
        let mut t = Tiff::new();
        let xmp = t.blob(b"<x:x/>");
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp), (0x8825, LONG, 1, 0)], 0);
        let gps = t.ifd(&[(0xA005, LONG, 1, ifd0)], 0);
        t.patch(Tiff::field(ifd0, 1), gps);
        let data = t.root(ifd0);
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        let gps = exif.ifd(IfdKind::GPS).unwrap();
        assert!(gps.entries().iter().any(|e| e.tag().id() == 0xA005));
    }

    #[test]
    fn a_pointer_whose_further_offset_reaches_an_ifd_refuses_the_strip() {
        // IFD0 (XMP, an Exif pointer of two offsets) and two IFDs; the
        // pointer's first offset is the first IFD, its second is `second`
        // of the two IFDs' offsets. Only the first is read and written back.
        let with = |second: fn(u32, u32) -> u32| {
            let mut t = Tiff::new();
            let version = t.inline(*b"0232");
            let first = t.ifd(&[(0x9000, UNDEFINED, 4, version)], 0);
            let other = t.ifd(&[(0x9000, UNDEFINED, 4, version)], 0);
            let offsets = t.longs(&[first, second(first, other)]);
            let xmp = t.blob(b"<x:x/>");
            let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp), (0x8769, LONG, 2, offsets)], 0);
            t.root(ifd0)
        };
        assert!(matches!(
            retain_blocks(&with(|_, other| other), |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { what }) if what.contains("pointer")
        ));
        // The same IFD twice, an offset into the header (0, as padding) or
        // one past the file loses nothing.
        let seconds: [fn(u32, u32) -> u32; 4] =
            [|first, _| first, |_, _| 0, |_, _| 4, |_, _| 0xFFFF0];
        for second in seconds {
            let (_, removed) = retain_blocks(&with(second), |b| b.kind != BlockKind::Xmp).unwrap();
            assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        }
    }

    #[test]
    fn a_pointer_whose_value_runs_past_the_file_is_dropped_unscanned() {
        // IFD0 (XMP, an Exif pointer of four offsets) and two IFDs; the
        // pointer's value holds the two IFDs' offsets, and only the 6-byte
        // XMP follows it, so it runs two bytes past the end of the file.
        // The reader rejects it without following it, and the rewrite drops
        // it. Its in-file offsets are not scanned: the second reaches an
        // IFD, and would refuse the strip were the pointer read.
        let mut t = Tiff::new();
        let version = t.inline(*b"0232");
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, 0), (0x8769, LONG, 4, 0)], 0);
        let first = t.ifd(&[(0x9000, UNDEFINED, 4, version)], 0);
        let second = t.ifd(&[(0x9000, UNDEFINED, 4, version)], 0);
        let offsets = t.longs(&[first, second]);
        let xmp = t.blob(b"<x:x/>");
        t.patch(Tiff::field(ifd0, 0), xmp);
        t.patch(Tiff::field(ifd0, 1), offsets);
        let data = t.root(ifd0);
        let (_, diagnostics) = ExifReader::new().read(&data).unwrap();
        assert!(
            diagnostics
                .iter()
                .any(|d| d.kind == crate::diagnostic::DiagnosticKind::OutOfBounds)
        );
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        assert!(exif.ifd(IfdKind::EXIF).is_none());
    }

    #[test]
    fn a_read_cut_short_is_refused_before_its_pointers_are_scanned() {
        // IFD0 (65 SubIFDs, one past the limit; XMP; an Exif pointer of
        // two offsets, to two IFDs). The read stopped at the limit, which
        // is what is reported: the pointers are not read again past what
        // the read did.
        let mut t = Tiff::new();
        let version = t.inline(*b"0232");
        let first = t.ifd(&[(0x9000, UNDEFINED, 4, version)], 0);
        let second = t.ifd(&[(0x9000, UNDEFINED, 4, version)], 0);
        let exif = t.longs(&[first, second]);
        let sub_ifds = t.blob(&[0; 65 * 4]);
        let xmp = t.blob(b"<x:x/>");
        let ifd0 = t.ifd(
            &[
                (0x014A, LONG, 65, sub_ifds),
                (0x02BC, BYTE, 6, xmp),
                (0x8769, LONG, 2, exif),
            ],
            0,
        );
        let data = t.root(ifd0);
        assert!(kinds(&blocks(&data).unwrap()).contains(&BlockKind::Xmp));
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::SubIfds))
        ));
    }

    #[test]
    fn a_pages_own_interop_ifd_is_kept() {
        // IFD0 (XMP) → IFD1 → its Exif IFD → its Interop IFD: each link is
        // where the rewrite puts it.
        let mut t = Tiff::new();
        let r98 = t.inline(*b"R98\0");
        let interop = t.ifd(&[(0x0001, ASCII, 4, r98)], 0);
        let exif = t.ifd(&[(0xA005, LONG, 1, interop)], 0);
        let ifd1 = t.ifd(&[(0x8769, LONG, 1, exif)], 0);
        let xmp = t.blob(b"<x:x/>");
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp)], ifd1);
        let data = t.root(ifd0);
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        let interop = exif.ifd(IfdKind::Interop(Owner::Thumbnail)).unwrap();
        assert!(interop.entry(Tag::INTEROPERABILITY_INDEX).is_some());
    }

    #[test]
    fn an_exif_pointer_out_of_bounds_does_not_refuse_the_strip() {
        // IFD0 (XMP, an Exif pointer past the end): the pointer leads
        // nowhere, so the rewrite drops nothing with it.
        let mut t = Tiff::new();
        let xmp = t.blob(b"<x:x/>");
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp), (0x8769, LONG, 1, 0xFFFF0)], 0);
        let data = t.root(ifd0);
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        assert!(blocks(&out).unwrap().is_empty());
    }

    #[test]
    fn an_ifd_the_model_drops_refuses_the_strip() {
        // IFD0 { SubIFDs, XMP } and a SubIFD with no blocks whose first
        // entry has an invalid type: the model drops it, so would the
        // rewrite.
        let mut t = Tiff::new();
        let sub_ifd = t.ifd(&[(0x0100, 99, 1, 0)], 0);
        let xmp = t.inline(*b"<x>\0");
        let ifd0 = t.ifd(&[(0x014A, LONG, 1, sub_ifd), (0x02BC, BYTE, 3, xmp)], 0);
        let data = t.root(ifd0);
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Xmp]);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn an_exif_pointer_stored_as_bytes_is_listed() {
        // IFD0's Exif pointer as one BYTE, as some writers store it and the
        // model reads it: its Exif IFD is listed, and removed with it.
        let mut t = Tiff::new();
        let empty = t.ifd(&[], 0);
        let pointer = t.inline([u8::try_from(empty).unwrap(), 0, 0, 0]);
        let ifd0 = t.ifd(&[(0x8769, BYTE, 1, pointer)], 0);
        let data = t.root(ifd0);
        assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Exif]);
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Exif]);
        assert!(blocks(&out).unwrap().is_empty());
    }

    #[test]
    fn a_subifd_two_ifds_share_refuses_the_strip() {
        // IFD0 { SubIFDs, XMP } chained to IFD1 { SubIFDs }, both SubIFDs
        // naming one empty IFD: the model keeps one link to it, so the
        // rewrite would drop the other.
        let mut t = Tiff::new();
        let empty = t.ifd(&[], 0);
        let ifd1 = t.ifd(&[(0x014A, LONG, 1, empty)], 0);
        let xmp = t.inline(*b"<x>\0");
        let ifd0 = t.ifd(&[(0x014A, LONG, 1, empty), (0x02BC, BYTE, 3, xmp)], ifd1);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
    }

    /// IFD0 with XMP, chained to IFD1 with JPEGInterchangeFormat twice and
    /// a length of 4: the first offset at a 4-byte thumbnail, the second at
    /// the same thumbnail if `same`, else at four other bytes.
    fn with_two_thumbnail_offsets(same: bool) -> Vec<u8> {
        let mut t = Tiff::new();
        let thumbnail = t.blob(b"\xFF\xD8\xFF\xD9");
        let elsewhere = t.blob(&[0; 4]);
        let second = if same { thumbnail } else { elsewhere };
        let ifd1 = t.ifd(
            &[
                (0x0201, LONG, 1, thumbnail),
                (0x0201, LONG, 1, second),
                (0x0202, LONG, 1, 4),
            ],
            0,
        );
        let xmp = t.blob(b"<x:x/>");
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp)], ifd1);
        t.root(ifd0)
    }

    #[test]
    fn a_removed_block_sharing_bytes_with_a_strip_refuses_the_strip() {
        // IFD0 { XMLPacket, StripOffsets, StripByteCounts }, the XMP value
        // and the one strip the same 6 bytes: the writer would free the
        // strip with the XMP.
        let mut t = Tiff::new();
        let shared = t.blob(b"<x:x/>");
        let ifd0 = t.ifd(
            &[
                (0x02BC, BYTE, 6, shared),
                (0x0111, LONG, 1, shared),
                (0x0117, LONG, 1, 6),
            ],
            0,
        );
        let data = t.root(ifd0);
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
        // and the strip 6 bytes each, one after the other, in either order:
        // they share no bytes, so the XMP goes and the strip stays.
        for xmp_first in [true, false] {
            let mut t = Tiff::new();
            let (xmp_at, strip_at) = if xmp_first {
                let xmp = t.blob(b"<x:x/>");
                (xmp, t.blob(b"PIXELS"))
            } else {
                let strip = t.blob(b"PIXELS");
                (t.blob(b"<x:x/>"), strip)
            };
            let ifd0 = t.ifd(
                &[
                    (0x02BC, BYTE, 6, xmp_at),
                    (0x0111, LONG, 1, strip_at),
                    (0x0117, LONG, 1, 6),
                ],
                0,
            );
            let data = t.root(ifd0);
            let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
            assert_eq!(kinds(&removed), [BlockKind::Xmp]);
            let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
            assert!(exif.entry(Tag::XML_PACKET).is_none());
            let offsets = exif.entry(Tag::STRIP_OFFSETS).unwrap().value();
            let at = usize::try_from(offsets.u32s().next().unwrap()).unwrap();
            assert_eq!(out.get(at..at + 6), Some(&b"PIXELS"[..]), "{xmp_first}");
        }
    }

    #[test]
    fn two_different_thumbnail_offsets_refuse_the_strip() {
        // The second offset points elsewhere: the rewrite would lose it.
        let data = with_two_thumbnail_offsets(false);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn two_equal_thumbnail_offsets_strip() {
        // The same offset twice: nothing is lost, so stripping the XMP works
        // and keeps the thumbnail.
        let data = with_two_thumbnail_offsets(true);
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Xmp).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Xmp]);
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        assert_eq!(exif.thumbnail(), Some(&b"\xFF\xD8\xFF\xD9"[..]));
    }

    #[test]
    fn an_ifd_chained_after_a_subifd_refuses_the_strip() {
        // IFD0 { SubIFDs, XMP }; the SubIFD, empty, chains to another empty
        // IFD, which the model does not follow: the rewrite would make it
        // unreachable.
        let mut t = Tiff::new();
        let chained = t.ifd(&[], 0);
        let sub_ifd = t.ifd(&[], chained);
        let xmp = t.inline(*b"<x>\0");
        let ifd0 = t.ifd(&[(0x014A, LONG, 1, sub_ifd), (0x02BC, BYTE, 3, xmp)], 0);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn an_exif_ifd_two_pages_share_refuses_the_strip() {
        // IFD0 { XMP, Exif } chained to IFD1 { Exif }, both pointing at one
        // Exif IFD: the rewrite keeps only IFD0's pointer, so page 2 would
        // lose its Exif.
        let mut t = Tiff::new();
        let exif = t.ifd(&[], 0);
        let ifd1 = t.ifd(&[(0x8769, LONG, 1, exif)], 0);
        let xmp = t.inline(*b"<x>\0");
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 3, xmp), (0x8769, LONG, 1, exif)], ifd1);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Xmp),
            Err(Error::Unsupported { .. })
        ));
    }

    /// IFD0 (ImageWidth, a strip, Artist, the Exif and GPS pointers, and
    /// `ifd0` besides), an Exif IFD (ExposureTime, a MakerNote and an
    /// Interop pointer), its Interop IFD and a GPS IFD, each value of the
    /// last three its own bytes; and the Exif and GPS IFDs' offsets.
    fn with_exif_and_gps(ifd0: &[Entry]) -> (Vec<u8>, u32, u32) {
        let mut t = Tiff::new();
        let strip = t.blob(PIXELS);
        let artist = t.blob(b"Jane Roe\0");
        let exposure = t.blob(&[1, 0, 0, 0, 250, 0, 0, 0]);
        let maker_note = t.blob(b"maker note!");
        let interop = t.ifd(&[(0x0001, ASCII, 4, t.inline(*b"R98\0"))], 0);
        let exif = t.ifd(
            &[
                (0x829A, 5, 1, exposure),
                (0x927C, UNDEFINED, 11, maker_note),
                (0xA005, LONG, 1, interop),
            ],
            0,
        );
        let latitude = t.blob(b"N\0latitude");
        let gps = t.ifd(&[(0x0001, ASCII, 10, latitude)], 0);
        let mut entries = vec![
            (0x0100, SHORT, 1, 64),
            (0x0111, LONG, 1, strip),
            (0x0117, LONG, 1, PIXELS.len() as u32),
            (0x013B, ASCII, 9, artist),
            (0x8769, LONG, 1, exif),
            (0x8825, LONG, 1, gps),
        ];
        entries.extend_from_slice(ifd0);
        entries.sort_by_key(|e| e.0);
        let ifd0 = t.ifd(&entries, 0);
        (t.root(ifd0), exif, gps)
    }

    /// The strip [`with_exif_and_gps`] holds.
    const PIXELS: &[u8] = b"pixels, not metadata";

    /// The bytes of IFD0's one strip, where `file`'s model says it is.
    fn strip_of(file: &[u8]) -> &[u8] {
        let (exif, _) = ExifReader::new().read(file).unwrap();
        let get = |tag| exif.get_tag::<u32>(tag).unwrap().unwrap() as usize;
        let at = get(Tag::STRIP_OFFSETS);
        &file[at..at + get(Tag::STRIP_BYTE_COUNTS)]
    }

    #[test]
    fn the_exif_and_gps_ifds_go_with_their_interop_ifd_and_maker_note() {
        let (data, _, _) = with_exif_and_gps(&[]);
        let gone: [&[u8]; 3] = [b"maker note!", b"N\0latitude", b"R98"];
        let (out, removed) = strip_checked(&data, rendering, &gone, &[b"Jane Roe"]);
        assert_eq!(kinds(&removed), [BlockKind::Exif, BlockKind::Exif]);
        assert!(blocks(&out).unwrap().is_empty());
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        let kinds: Vec<_> = exif.ifds().iter().map(crate::ifd::Ifd::kind).collect();
        assert_eq!(kinds, [IfdKind::Primary]);
        // IFD0's own tags stay, Artist among them.
        assert!(
            exif.ifd(IfdKind::Primary)
                .unwrap()
                .entry(Tag::ARTIST)
                .is_some()
        );
        assert_eq!(strip_of(&out), PIXELS);
        // Removing Exif is the same strip.
        assert_eq!(crate::container::remove_exif(&data).unwrap(), out);
    }

    #[test]
    fn the_gps_ifd_goes_alone() {
        let (data, exif_ifd, _) = with_exif_and_gps(&[]);
        let keep = |b: &Block| b.kind == BlockKind::Exif && b.range.start == u64::from(exif_ifd);
        let (out, removed) =
            strip_checked(&data, keep, &[b"N\0latitude"], &[b"maker note!", b"R98"]);
        assert_eq!(kinds(&removed), [BlockKind::Exif]);
        assert_eq!(strip_of(&out), PIXELS);
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        assert!(exif.ifd(IfdKind::GPS).is_none());
        assert!(exif.ifd(IfdKind::Interop(Owner::Primary)).is_some());
    }

    #[test]
    fn a_maker_raw_file_keeps_its_exif_ifd() {
        // Raw sensor data in IFD0 (a colour filter array): decoding it can
        // need the MakerNote, so the Exif IFD stays; the GPS IFD can go.
        let cfa = (0x0106, SHORT, 1, 32803);
        let (data, exif_ifd, _) = with_exif_and_gps(&[cfa]);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("raw file")
        ));
        assert!(matches!(
            crate::container::remove_exif(&data),
            Err(Error::Unsupported { what }) if what.contains("raw file")
        ));
        let keep = |b: &Block| b.kind == BlockKind::Exif && b.range.start == u64::from(exif_ifd);
        strip_checked(&data, keep, &[b"N\0latitude"], &[b"maker note!"]);
        // A DNG keeps what rendering needs outside its Exif IFD.
        let dng = (0xC612, BYTE, 4, u32::from_le_bytes([1, 4, 0, 0]));
        let (data, _, _) = with_exif_and_gps(&[cfa, dng]);
        strip_checked(&data, rendering, &[b"maker note!", b"N\0latitude"], &[]);
    }

    #[test]
    fn a_block_only_a_removed_exif_ifd_holds_goes_only_if_rejected() {
        // One XMP packet that IFD0 and the Exif IFD both point at, and an
        // IPTC packet only the Exif IFD holds: the Exif IFD goes only if
        // the IPTC packet does too; the XMP packet stays with IFD0.
        let mut t = Tiff::new();
        let xmp = t.blob(b"<x:x/>");
        let iptc = t.blob(b"iptc!!");
        let exif = t.ifd(&[(0x02BC, BYTE, 6, xmp), (0x83BB, UNDEFINED, 6, iptc)], 0);
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 6, xmp), (0x8769, LONG, 1, exif)], 0);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, |b| b.kind != BlockKind::Exif),
            Err(Error::Unsupported { what }) if what.contains("every block it keeps")
        ));
        let keep = |b: &Block| b.kind == BlockKind::Xmp;
        let (out, removed) = strip_checked(&data, keep, &[b"iptc!!"], &[b"<x:x/>"]);
        assert_eq!(kinds(&removed), [BlockKind::Iptc, BlockKind::Exif]);
        assert_eq!(kinds(&blocks(&out).unwrap()), [BlockKind::Xmp]);
    }

    #[test]
    fn an_icc_profile_only_the_exif_ifd_holds_keeps_it() {
        // Rendering needs the profile, so neither a rendering strip nor
        // removing Exif may take it with the Exif IFD.
        let mut t = Tiff::new();
        let icc = t.blob(b"iccprofile");
        let exif = t.ifd(&[(0x8773, UNDEFINED, 10, icc)], 0);
        let ifd0 = t.ifd(&[(0x0100, SHORT, 1, 64), (0x8769, LONG, 1, exif)], 0);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("every block it keeps")
        ));
        assert!(matches!(
            crate::container::remove_exif(&data),
            Err(Error::Unsupported { what }) if what.contains("every block it keeps")
        ));
    }

    #[test]
    fn an_exif_ifd_referencing_image_data_stays() {
        // A preview JPEG only the Exif IFD points at: the rewrite would
        // lose it with the IFD, while reporting only the IFD removed.
        let mut t = Tiff::new();
        let jpeg = t.blob(b"\xFF\xD8preview!!\xFF\xD9");
        let exif = t.ifd(&[(0x0201, LONG, 1, jpeg), (0x0202, LONG, 1, 13)], 0);
        let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif)], 0);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("references image data")
        ));
    }

    #[test]
    fn a_cr2_header_names_its_raw_ifd_where_it_goes() {
        // A CR2 header extension naming IFD1, the raw IFD, after IFD0 with
        // a GPS IFD: removing the GPS IFD moves the tables, and the
        // extension follows IFD1. A clean write keeps the extension too.
        let mut t = Tiff::new();
        let extension = t.blob(b"CR\x02\0\0\0\0\0");
        assert_eq!(extension, 8);
        let gps = t.ifd(&[(0x0001, ASCII, 2, t.inline(*b"N\0\0\0"))], 0);
        let raw = t.ifd(&[(0x0100, SHORT, 1, 16)], 0);
        let ifd0 = t.ifd(
            &[
                (0x0100, SHORT, 1, 64),
                (0x0101, SHORT, 1, 64),
                (0x8825, LONG, 1, gps),
            ],
            raw,
        );
        t.patch(extension + 4, raw);
        let data = t.root(ifd0);
        let names_raw_ifd = |file: &[u8]| {
            let (exif, _) = ExifReader::new().read(file).unwrap();
            let raw = exif.ifd(IfdKind::Thumbnail).unwrap().offset().unwrap();
            file[8..12] == *b"CR\x02\0" && file[12..16] == raw.to_le_bytes()
        };
        assert!(names_raw_ifd(&data));
        let (out, removed) = retain_blocks(&data, |b| b.kind != BlockKind::Exif).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Exif]);
        assert!(names_raw_ifd(&out));
        assert_ne!(out[12..16], data[12..16], "the raw IFD did not move");
        let (exif, _) = ExifReader::new().read(&data).unwrap();
        let clean = crate::ExifWriter::new().preserve_unreferenced(false);
        assert!(names_raw_ifd(&clean.write(&exif, &data).unwrap()));
    }

    #[test]
    fn an_exif_ifd_with_an_entry_of_unknown_type_stays() {
        // Its data has no known size, so the rewrite would keep it while
        // reporting the IFD removed.
        let mut t = Tiff::new();
        let exif = t.ifd(&[(0x829A, LONG, 1, 1), (0xC000, 99, 1, 0)], 0);
        let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif)], 0);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("unknown type")
        ));
    }

    #[test]
    fn a_gps_value_in_image_data_stays_with_its_ifd() {
        // A GPS value whose bytes a strip references too: the rewrite keeps
        // them, so the GPS IFD cannot be reported removed.
        let mut t = Tiff::new();
        let latitude = t.blob(b"N\0latitude");
        let gps = t.ifd(&[(0x0001, ASCII, 10, latitude)], 0);
        let ifd0 = t.ifd(
            &[
                (0x0111, LONG, 1, latitude),
                (0x0117, LONG, 1, 10),
                (0x8825, LONG, 1, gps),
            ],
            0,
        );
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("image data")
        ));
    }

    #[test]
    fn an_exif_ifd_with_a_second_maker_note_stays() {
        // Only the first MakerNote is tracked, so the rewrite would keep the
        // second one's bytes.
        let mut t = Tiff::new();
        let first = t.blob(b"maker note!");
        let second = t.blob(b"other note!");
        let exif = t.ifd(
            &[
                (0x927C, UNDEFINED, 11, first),
                (0x927C, UNDEFINED, 11, second),
            ],
            0,
        );
        let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif)], 0);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("second MakerNote")
        ));
    }

    #[test]
    fn a_gps_ifd_with_a_value_the_read_dropped_stays() {
        // A 32-byte value whose last 24 bytes are past the end: the read
        // drops it, so the 8 bytes in the file are unaccounted for, and the
        // rewrite would keep them.
        let mut t = Tiff::new();
        let gps = t.ifd(&[(0x0002, ASCII, 32, 0)], 0);
        let ifd0 = t.ifd(&[(0x8825, LONG, 1, gps)], 0);
        let private = t.blob(b"private!");
        t.patch(Tiff::field(gps, 0), private);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("not all in the file")
        ));
    }

    #[test]
    fn an_exif_ifd_with_an_offset_schema_of_unknown_type_stays() {
        // The model leaves out an `OffsetSchema` it cannot read, but its
        // data, of no known size, would stay.
        let mut t = Tiff::new();
        let private = t.blob(b"private!");
        let exif = t.ifd(&[(0x829A, LONG, 1, 1), (0xEA1D, 99, 1, private)], 0);
        let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif)], 0);
        let data = t.root(ifd0);
        assert!(matches!(
            crate::container::remove_exif(&data),
            Err(Error::Unsupported { what }) if what.contains("unknown type")
        ));
    }

    #[test]
    fn a_malformed_offset_schema_in_image_data_stays_with_its_ifd() {
        // Two SLONGs the model drops as no valid `OffsetSchema`, in bytes a
        // strip references: the rewrite keeps them.
        let mut t = Tiff::new();
        let strip = t.blob(b"pixels!!");
        let exif = t.ifd(&[(0xEA1D, 9, 2, strip)], 0);
        let ifd0 = t.ifd(
            &[
                (0x0111, LONG, 1, strip),
                (0x0117, LONG, 1, 8),
                (0x8769, LONG, 1, exif),
            ],
            0,
        );
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("image data")
        ));
    }

    #[test]
    fn an_inline_maker_note_goes_with_its_ifd() {
        // A MakerNote of four bytes is in the Exif IFD's table, not
        // MakerNote data the rewrite keeps.
        let mut t = Tiff::new();
        let exif = t.ifd(&[(0x927C, UNDEFINED, 4, t.inline(*b"note"))], 0);
        let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif)], 0);
        let data = t.root(ifd0);
        let (out, removed) = strip_checked(&data, rendering, &[b"note"], &[]);
        assert_eq!(kinds(&removed), [BlockKind::Exif]);
        assert_eq!(crate::container::remove_exif(&data).unwrap(), out);
    }

    #[test]
    fn a_gps_value_in_the_thumbnail_stays_with_its_ifd() {
        // A GPS value inside IFD1's JPEG: the rewrite keeps the thumbnail,
        // the value's bytes with it.
        let mut t = Tiff::new();
        let jpeg = t.blob(b"\xFF\xD8N\0latitude\xFF\xD9");
        let gps = t.ifd(&[(0x0001, ASCII, 10, jpeg + 2)], 0);
        let ifd1 = t.ifd(&[(0x0201, LONG, 1, jpeg), (0x0202, LONG, 1, 14)], 0);
        let ifd0 = t.ifd(&[(0x8825, LONG, 1, gps)], ifd1);
        let data = t.root(ifd0);
        assert!(
            ExifReader::new()
                .read(&data)
                .unwrap()
                .0
                .thumbnail()
                .is_some()
        );
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("image data")
        ));
    }

    #[test]
    fn a_value_that_looks_like_a_cr2_header_is_a_value() {
        // A plain TIFF whose value at offset 8 starts like a CR2 header
        // extension naming IFD0: the rewrite keeps the value as it was.
        let mut t = Tiff::new();
        let value = t.blob(b"CR\x02\0\0\0\0\0");
        assert_eq!(value, 8);
        let gps = t.ifd(&[(0x0001, ASCII, 2, t.inline(*b"N\0\0\0"))], 0);
        let ifd0 = t.ifd(&[(0x8825, LONG, 1, gps), (0xC000, UNDEFINED, 8, value)], 0);
        t.patch(value + 4, ifd0);
        let data = t.root(ifd0);
        let original = data[8..16].to_vec();
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Exif]);
        let (exif, _) = ExifReader::new().read(&out).unwrap();
        let entry = exif
            .ifd(IfdKind::Primary)
            .unwrap()
            .entry(Tag::new(crate::tag::Namespace::Main, 0xC000));
        assert_eq!(
            entry.unwrap().value(),
            &crate::value::Value::Undefined(original.into())
        );
    }

    #[test]
    fn pixels_that_look_like_a_cr2_header_are_pixels() {
        // A plain TIFF whose strip sits at offset 8 and starts like a CR2
        // header extension naming its Exif IFD: it is no raw file, and a
        // rewrite keeps every pixel.
        let mut t = Tiff::new();
        let strip = t.blob(b"CR\x02\0\0\0\0\0");
        assert_eq!(strip, 8);
        let exif = t.ifd(&[(0x829A, LONG, 1, 1)], 0);
        t.patch(strip + 4, exif);
        let ifd0 = t.ifd(
            &[
                (0x0111, LONG, 1, strip),
                (0x0117, LONG, 1, 8),
                (0x8769, LONG, 1, exif),
            ],
            0,
        );
        let data = t.root(ifd0);
        let pixels = &data[8..16];
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(kinds(&removed), [BlockKind::Exif]);
        assert_eq!(strip_of(&out), pixels);
        let (exif, _) = ExifReader::new().read(&data).unwrap();
        let clean = crate::ExifWriter::new().preserve_unreferenced(false);
        assert_eq!(strip_of(&clean.write(&exif, &data).unwrap()), pixels);
    }

    #[test]
    fn an_exif_ifd_with_an_image_under_it_stays() {
        // An Exif IFD whose SubIFDs hold an image: removing the Exif IFD
        // would leave the image unlinked.
        let mut t = Tiff::new();
        let sub_ifd = t.ifd(&[(0x0100, SHORT, 1, 8)], 0);
        let exif = t.ifd(&[(0x014A, LONG, 1, sub_ifd)], 0);
        let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif)], 0);
        let data = t.root(ifd0);
        assert!(matches!(
            retain_blocks(&data, rendering),
            Err(Error::Unsupported { what }) if what.contains("image under it")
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
        let mut tiff = super::super::Tiff::open(&mut input, crate::Limits::DEFAULT);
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
    use crate::test_util::files::tiff::{BYTE, LONG, Tiff};
    use crate::test_util::streams::{FailingStream, Sparse};

    #[test]
    fn a_subifd_table_crossing_4_gib_is_an_error() {
        // IFD0's SubIFDs: 4 LONGs at 2^32 - 8, in a file 8 bytes past
        // 4 GiB. The last two cannot be read with a TIFF offset.
        let mut t = Tiff::new();
        let ifd0 = t.ifd(&[(0x014A, LONG, 4, 0xFFFF_FFF8)], 0);
        let head = t.root(ifd0);
        let stream = Sparse::new(head, Vec::new(), (1 << 32) + 8);
        assert!(matches!(blocks_from(stream), Err(Error::Malformed { .. })));
    }

    #[test]
    fn a_tiff_of_4_gib_is_not_rewritten() {
        // IFD0 with XMP, in a file 4 GiB long: listing works, but neither a
        // strip nor a write rewrites it.
        let mut t = Tiff::new();
        let xmp = t.inline(*b"<x>\0");
        let ifd0 = t.ifd(&[(0x02BC, BYTE, 3, xmp)], 0);
        let head = t.root(ifd0);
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
        const TABLE: u32 = 8192;
        let mut t = Tiff::new();
        let ifd0 = t.ifd(&[(0x014A, LONG, 2, TABLE)], 0);
        let mut data = t.root(ifd0);
        data.resize(TABLE as usize + 8, 0);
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
    use crate::test_util::files::tiff::{LONG, SHORT, Tiff};
    use crate::value::Value;
    use crate::{Exif, ExifReader, ExifWriter};

    /// A one-row, 8-bit grayscale TIFF holding `pixels` in one strip, its
    /// IFD0 chained to the IFD `ifd1` appends and returns (0 for none);
    /// `ifd1` is given the strip's offset.
    fn tiff_with(pixels: &[u8], ifd1: impl FnOnce(&mut Tiff, u32) -> u32) -> Vec<u8> {
        let mut t = Tiff::new();
        let strip = t.blob(pixels);
        let next = ifd1(&mut t, strip);
        let width = u32::try_from(pixels.len()).unwrap();
        let ifd0 = t.ifd(
            &[
                (0x0100, LONG, 1, width),
                (0x0101, SHORT, 1, 1),
                (0x0102, SHORT, 1, 8),
                (0x0103, SHORT, 1, 1),
                (0x0106, SHORT, 1, 1),
                (0x0111, LONG, 1, strip),
                (0x0115, SHORT, 1, 1),
                (0x0116, SHORT, 1, 1),
                (0x0117, LONG, 1, width),
            ],
            next,
        );
        t.root(ifd0)
    }

    /// [`tiff_with`] and no IFD1.
    fn tiff(pixels: &[u8]) -> Vec<u8> {
        tiff_with(pixels, |_, _| 0)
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

    /// IFD1 holding a JPEG thumbnail for each of `thumbnails`: their
    /// offsets, then as many 4-byte lengths as `lengths` says.
    fn thumbnails(t: &mut Tiff, thumbnails: &[&[u8; 4]], lengths: usize) -> u32 {
        let mut entries: Vec<_> = thumbnails
            .iter()
            .map(|jpeg| (0x0201, LONG, 1, t.blob(*jpeg)))
            .collect();
        entries.extend((0..lengths).map(|_| (0x0202, LONG, 1, 4)));
        t.ifd(&entries, 0)
    }

    /// [`tiff`] with IFD1 holding a 4-byte JPEG thumbnail.
    fn with_thumbnail(pixels: &[u8]) -> Vec<u8> {
        tiff_with(pixels, |t, _| thumbnails(t, &[b"\xFF\xD8\xFF\xD9"], 1))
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
        let data = tiff_with(&[7, 8, 9], |t, strip| {
            t.ifd(&[(0x0201, LONG, 1, strip), (0x0202, LONG, 1, 4)], 0)
        });
        let (mut exif, _) = ExifReader::new().load_thumbnail(false).read(&data).unwrap();
        assert_eq!(exif.strip(crate::Strip::THUMBNAIL), 1);
        let out = ExifWriter::new().write(&exif, &data).unwrap();
        assert_eq!(strip_of(&out), [7, 8, 9]);
    }

    #[test]
    fn every_copy_of_an_unextracted_thumbnail_is_freed() {
        // IFD1 references two thumbnails, by two offset/length pairs.
        let data = tiff_with(&[7, 8, 9], |t, _| {
            thumbnails(t, &[b"\xFF\xD8\x01\xD9", b"\xFF\xD8\x02\xD9"], 2)
        });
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
        let data = tiff_with(&[7, 8, 9], |t, _| {
            thumbnails(
                t,
                &[
                    b"\xFF\xD8\x01\xD9",
                    b"\xFF\xD8\x02\xD9",
                    b"\xFF\xD8\x03\xD9",
                ],
                2,
            )
        });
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
                Value::Undefined(b"vendor".into()),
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
