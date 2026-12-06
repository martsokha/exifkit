mod blocks {
    use alloc::vec::Vec;

    use crate::container::blocks::tests::*;
    use crate::container::{BlockKind, blocks, strip};
    use crate::error::Error;
    use crate::tag::Tag;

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
        let (out, removed) = strip(&data, rendering).unwrap();
        assert_eq!(kinds(&removed), [Xmp, Iptc, Photoshop]);
        assert_eq!(kinds(&blocks(&out).unwrap()), [Icc]);
        let (exif, _) = crate::ExifReader::new().read(&out).unwrap();
        assert_eq!(exif.get::<u32>(Tag::IMAGE_WIDTH), Ok(Some(64)));
        assert_eq!(
            super::super::super::icc_profile(&out).unwrap().as_deref(),
            Some(&b"icc!!!"[..])
        );
    }

    /// A TIFF of IFDs given as `(tag, type, value)` lists, chained in
    /// order. Values of more than 4 bytes follow each IFD; `tag` 0x8769
    /// with `value` empty points to the next IFD as an Exif IFD instead
    /// of chaining it.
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
                out.extend_from_slice(&(value.len() as u32).to_le_bytes());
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
        for n in 0..crate::container::tiff::MAX_IFDS {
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
            strip(&data, rendering),
            Err(Error::LimitExceeded(crate::diagnostic::Limit::SubIfds))
        ));
    }

    #[test]
    fn every_page_and_the_exif_ifd_are_walked() {
        use BlockKind::*;
        // XMP on page 2 is found and removed.
        let data = chain(&[&[(0x0100, 7, b"width!")], &[(0x02BC, 1, b"<x:x/>")]]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [Xmp]);
        let (out, removed) = strip(&data, rendering).unwrap();
        assert_eq!(kinds(&removed), [Xmp]);
        assert!(blocks(&out).unwrap().is_empty());
        // An Exif IFD is Exif: it must be kept, and its tags are walked.
        let data = chain(&[&[(0x8769, 4, b"")], &[(0x83BB, 7, b"iptc!!")]]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [Exif, Iptc]);
        assert!(matches!(
            strip(&data, rendering),
            Err(Error::Unsupported { .. })
        ));
        let (out, _) = strip(&data, with_exif).unwrap();
        assert_eq!(kinds(&blocks(&out).unwrap()), [Exif]);
        // An IFD that points at itself is visited once.
        let mut looped = chain(&[&[(0x02BC, 1, b"<x:x/>")]]);
        let next_at = 8 + 2 + 12;
        looped[next_at..next_at + 4].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(kinds(&blocks(&looped).unwrap()), [Xmp]);
    }
}
