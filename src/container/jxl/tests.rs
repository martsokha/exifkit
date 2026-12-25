use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::container::{Slice, splice};
use crate::test_util::files::jxl::{BROTLI_EXIF, jxl};
use crate::test_util::files::{EMPTY_TIFF, EMPTY_TIFF_BE, ORIENTED_TIFF, bx};

fn exif(offset: u32, rest: &[u8]) -> Vec<u8> {
    bx(b"Exif", &[&offset.to_be_bytes()[..], rest].concat())
}

fn find(data: &[u8]) -> (Located, Diagnostics) {
    let mut diagnostics = Diagnostics::default();
    let located = Jxl::open(&mut Slice(data), crate::Limits::DEFAULT)
        .locate(&mut diagnostics, ImageDataScan::WhenMissing)
        .unwrap();
    (located, diagnostics)
}

fn tiff_at(data: &[u8], located: &Located) -> Vec<u8> {
    let range = located.exif.clone().unwrap();
    data[range.start as usize..range.end as usize].to_vec()
}

#[test]
fn locates_exif_after_its_offset() {
    let codestream = bx(b"jxlc", &[0xFF, 0x0A, 1, 2]);
    let data = jxl(&[exif(0, EMPTY_TIFF), codestream.clone()]);
    let (located, diagnostics) = find(&data);
    assert_eq!(tiff_at(&data, &located), EMPTY_TIFF);
    assert!(diagnostics.is_empty());
    // An offset skips a header some writers add.
    let data = jxl(&[
        exif(6, &[b"Exif\0\0", EMPTY_TIFF].concat()),
        codestream.clone(),
    ]);
    assert_eq!(tiff_at(&data, &find(&data).0), EMPTY_TIFF);
    // An offset past the end is reported, not followed.
    let data = jxl(&[exif(99, EMPTY_TIFF), codestream.clone()]);
    let (located, diagnostics) = find(&data);
    assert_eq!(located.exif, None);
    let box_at = (SIGNATURE.len() + ftyp().len()) as u64;
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::InvalidExifOffset, Some(box_at))]
    );
    // A second Exif box is reported, at its start.
    let second = (SIGNATURE.len() + ftyp().len() + exif(0, EMPTY_TIFF).len()) as u64;
    let data = jxl(&[exif(0, EMPTY_TIFF), exif(0, EMPTY_TIFF), codestream]);
    assert_eq!(
        find(&data).1.listed(),
        [(DiagnosticKind::DuplicateExif, Some(second))]
    );
    // A bare codestream has no Exif.
    assert_eq!(find(&[0xFF, 0x0A, 0, 0]).0.exif, None);
}

#[test]
fn locates_and_decodes_brotli_exif() {
    let brob = bx(b"brob", &[b"Exif", BROTLI_EXIF].concat());
    let data = jxl(&[brob, bx(b"jxlc", &[0xFF, 0x0A])]);
    let (located, _) = find(&data);
    assert_eq!(located.encoding, Encoding::Brotli);
    let compressed = tiff_at(&data, &located);
    #[cfg(feature = "jxl-brob")]
    assert_eq!(
        decode_brob(&mut Slice(&compressed), 0..compressed.len() as u64, 1 << 20).unwrap(),
        EMPTY_TIFF
    );
    #[cfg(not(feature = "jxl-brob"))]
    assert!(matches!(
        decode_brob(&mut Slice(&compressed), 0..compressed.len() as u64, 1 << 20),
        Err(Error::Unsupported { .. })
    ));
}

#[test]
#[cfg(feature = "jxl-brob")]
fn streamed_brotli_matches_in_memory() {
    let data = [b"junk", BROTLI_EXIF, b"more"].concat();
    let range = 4..4 + BROTLI_EXIF.len() as u64;
    assert_eq!(
        decode_brob(&mut Slice(&data), range.clone(), 1 << 20).unwrap(),
        EMPTY_TIFF
    );
    // The output cap holds when streaming too.
    assert!(matches!(
        decode_brob(&mut Slice(&data), range, 8),
        Err(Error::LimitExceeded(_))
    ));
    // A range past the input is an error, not a hang or a panic.
    assert!(decode_brob(&mut Slice(&data), 4..1 << 40, 1 << 20).is_err());
}

#[test]
#[cfg(feature = "jxl-brob")]
fn brotli_output_is_capped() {
    assert!(matches!(
        decode_brob(&mut Slice(BROTLI_EXIF), 0..BROTLI_EXIF.len() as u64, 8),
        Err(Error::LimitExceeded(_))
    ));
    assert!(matches!(
        decode_brob(
            &mut Slice(b"not brotli at all"),
            0..b"not brotli at all".len() as u64,
            1 << 20
        ),
        Err(Error::Malformed { .. })
    ));
}

#[test]
fn replaces_inserts_and_removes() {
    let codestream = bx(b"jxlc", &[0xFF, 0x0A, 1, 2]);
    let xml = bx(b"xml ", b"<x/>");
    let data = jxl(&[
        xml.clone(),
        exif(6, &[b"Exif\0\0", EMPTY_TIFF].concat()),
        codestream.clone(),
    ]);
    assert_eq!(
        splice(&data, Some(EMPTY_TIFF_BE)).unwrap(),
        jxl(&[xml.clone(), exif(0, EMPTY_TIFF_BE), codestream.clone()])
    );
    // No Exif yet: before the codestream.
    let data = jxl(&[xml.clone(), codestream.clone()]);
    assert_eq!(
        splice(&data, Some(EMPTY_TIFF)).unwrap(),
        jxl(&[xml.clone(), exif(0, EMPTY_TIFF), codestream.clone()])
    );
    // Removing drops every Exif box, compressed or not.
    let brob = bx(b"brob", &[b"Exif", BROTLI_EXIF].concat());
    let data = jxl(&[exif(0, EMPTY_TIFF), xml.clone(), brob, codestream.clone()]);
    assert_eq!(splice(&data, None).unwrap(), jxl(&[xml, codestream]));
}

#[test]
fn bare_codestream_is_wrapped() {
    let codestream = [0xFF, 0x0A, 9, 8, 7];
    let out = splice(&codestream, Some(EMPTY_TIFF)).unwrap();
    assert_eq!(out, jxl(&[exif(0, EMPTY_TIFF), bx(b"jxlc", &codestream)]));
    assert_eq!(tiff_at(&out, &find(&out).0), EMPTY_TIFF);
    // Nothing to remove from a bare codestream.
    assert_eq!(splice(&codestream, None).unwrap(), codestream);
}

#[test]
fn reconstruction_data_pins_the_exif_size() {
    let original = [EMPTY_TIFF, &[0u8; 10]].concat();
    let jbrd = bx(b"jbrd", &jbrd_header(&[2], 4 + original.len() as u32));
    let codestream = bx(b"jxlc", &[0xFF, 0x0A]);
    let data = jxl(&[jbrd.clone(), exif(0, &original), codestream.clone()]);
    // Smaller: padded back to the original size.
    let out = splice(&data, Some(EMPTY_TIFF)).unwrap();
    assert_eq!(
        out,
        jxl(&[jbrd.clone(), exif(0, &original), codestream.clone()])
    );
    // Bigger: refused rather than losing the reconstruction.
    let bigger = [EMPTY_TIFF, &[0u8; 11]].concat();
    assert!(matches!(
        splice(&data, Some(&bigger)),
        Err(Error::TooLarge { max: 24, .. })
    ));
    // Removing writes an empty TIFF block of the same size.
    let out = splice(&data, None).unwrap();
    assert_eq!(out.len(), data.len());
    let tiff = tiff_at(&out, &find(&out).0);
    let (exif, _) = crate::ExifReader::new().read(&tiff).unwrap();
    assert_eq!(exif.entries().count(), 0);
}

#[test]
fn recorded_size_needs_no_decompression() {
    // Found in review: removing a `brob` Exif that the reconstruction
    // records must not need `jxl-brob`; the size comes from `jbrd`.
    let jbrd = bx(b"jbrd", &jbrd_header(&[2], 4 + EMPTY_TIFF.len() as u32));
    let brob = bx(b"brob", &[b"Exif", BROTLI_EXIF].concat());
    let codestream = bx(b"jxlc", &[0xFF, 0x0A]);
    let data = jxl(&[jbrd.clone(), brob, codestream.clone()]);
    let out = splice(&data, None).unwrap();
    assert_eq!(
        out,
        jxl(&[jbrd.clone(), exif(0, EMPTY_TIFF), codestream.clone()])
    );
    // With the Exif box gone (another tool dropped it), a new one is
    // padded to the recorded size, so the reconstruction works again.
    let data = jxl(&[jbrd.clone(), codestream.clone()]);
    let small = &EMPTY_TIFF[..8];
    let padded = [small, &[0u8; 6]].concat();
    assert_eq!(
        splice(&data, Some(small)).unwrap(),
        jxl(&[jbrd, exif(0, &padded), codestream])
    );
}

/// Packs `(value, bits)` fields LSB first, as JPEG XL headers are.
fn pack(fields: &[(u32, usize)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 0usize;
    for &(value, n) in fields {
        for i in 0..n {
            if at / 8 == out.len() {
                out.push(0);
            }
            out[at / 8] |= (((value >> i) & 1) as u8) << (at % 8);
            at += 1;
        }
    }
    out
}

/// A `jbrd` header: SOI, the given APP segment types, then EOI. An Exif
/// segment records an Exif box payload of `exif` bytes; others store 99.
fn jbrd_header(apps: &[u32], exif: u32) -> Vec<u8> {
    let mut fields = vec![(0, 1), (0xD8 - 0xC0, 6)];
    fields.extend(apps.iter().map(|_| (0xE1 - 0xC0, 6)));
    fields.push((0xD9 - 0xC0, 6));
    for &kind in apps {
        match kind {
            0 | 1 => fields.push((kind, 2)),
            2 | 3 => fields.extend([(2, 2), (kind - 2, 1)]),
            _ => fields.extend([(3, 2), (kind - 4, 2)]),
        }
        fields.push((if kind == 2 { exif + 4 } else { 99 }, 16));
    }
    pack(&fields)
}

#[test]
fn reads_what_reconstruction_records() {
    let recorded = |exif, xmp| Some(Recorded { exif, xmp });
    assert_eq!(
        Recorded::parse(&jbrd_header(&[2], 95)),
        recorded(Some(95), false)
    );
    assert_eq!(
        Recorded::parse(&jbrd_header(&[1, 3, 2], 2468)),
        recorded(Some(2468), true)
    );
    assert_eq!(Recorded::parse(&jbrd_header(&[], 0)), recorded(None, false));
    assert_eq!(
        Recorded::parse(&jbrd_header(&[0, 1, 3], 0)),
        recorded(None, true)
    );
    assert_eq!(
        Recorded::parse(&jbrd_header(&[0, 1, 4], 0)),
        recorded(None, false)
    );
    assert_eq!(Recorded::parse(&[]), None);
    assert_eq!(Recorded::parse(&jbrd_header(&[1, 2], 95)[..2]), None);
    // A segment shorter than its own header, as libjxl rejects.
    assert_eq!(Recorded::parse(&jbrd_header(&[2], 0)), None);
}

#[test]
fn exif_added_to_a_transcode_without_exif_can_grow() {
    // Found in review: Exif added after transcoding is not part of the
    // reconstruction, so a later, bigger edit must not be refused.
    let jbrd = bx(b"jbrd", &jbrd_header(&[1], 0));
    let codestream = bx(b"jxlc", &[0xFF, 0x0A]);
    let data = jxl(&[jbrd.clone(), exif(0, EMPTY_TIFF), codestream.clone()]);
    let bigger = [EMPTY_TIFF, &[0u8; 11]].concat();
    assert_eq!(
        splice(&data, Some(&bigger)).unwrap(),
        jxl(&[jbrd, exif(0, &bigger), codestream])
    );
}

#[test]
fn broken_files_are_refused() {
    let mut data = jxl(&[exif(0, EMPTY_TIFF)]);
    data.truncate(data.len() - 3);
    assert!(matches!(
        splice(&data, Some(EMPTY_TIFF)),
        Err(Error::Malformed { .. })
    ));
    let box_at = (SIGNATURE.len() + ftyp().len()) as u64;
    assert_eq!(
        find(&data).1.listed(),
        [(DiagnosticKind::TruncatedContainer, Some(box_at))]
    );
}

#[test]
fn a_cut_exif_box_is_read_as_far_as_it_goes() {
    // IFD0 with one SHORT entry, then the next-IFD offset, cut inside it.
    let data = jxl(&[exif(0, ORIENTED_TIFF)]);
    let at = (SIGNATURE.len() + ftyp().len()) as u64;
    let cut = &data[..data.len() - 2];
    let (located, diagnostics) = find(cut);
    assert_eq!(
        tiff_at(cut, &located),
        &ORIENTED_TIFF[..ORIENTED_TIFF.len() - 2]
    );
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::TruncatedContainer, Some(at))]
    );
    let (exif, diagnostics) = crate::ExifReader::new().read(cut).unwrap();
    assert_eq!(
        exif.get_tag::<u16>(crate::tag::Tag::ORIENTATION).unwrap(),
        Some(6)
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|d| d.kind == DiagnosticKind::TruncatedContainer)
            .count(),
        1
    );
    // The strict walk still refuses it.
    assert!(matches!(
        splice(cut, Some(EMPTY_TIFF)),
        Err(Error::Malformed { .. })
    ));
    // Cut before its TIFF block starts, the truncation is all there is.
    let cut = &data[..at as usize + 10];
    let (located, diagnostics) = find(cut);
    assert_eq!(located.exif, None);
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::TruncatedContainer, Some(at))]
    );
    assert!(matches!(
        crate::ExifReader::new().read(cut),
        Err(Error::NoExif)
    ));
}

#[test]
fn a_cut_brob_box_is_truncation_and_no_exif() {
    let data = jxl(&[bx(b"brob", &[b"Exif", BROTLI_EXIF].concat())]);
    let at = (SIGNATURE.len() + ftyp().len()) as u64;
    let cut = &data[..data.len() - 4];
    // Cut Brotli data does not decode: the truncation is all there is.
    let (located, diagnostics) = find(cut);
    assert_eq!(located.exif, None);
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::TruncatedContainer, Some(at))]
    );
    assert!(matches!(
        crate::ExifReader::new().read(cut),
        Err(Error::NoExif)
    ));
    // A strict read fails on the truncation.
    assert!(matches!(
        crate::ExifReader::new().strict(true).read(cut),
        Err(Error::Malformed { offset, .. }) if offset == at
    ));
    assert_eq!(crate::container::exif(cut).unwrap(), None);
    #[cfg(feature = "std")]
    assert_eq!(
        crate::container::exif_from(std::io::Cursor::new(cut)).unwrap(),
        None
    );
}

#[test]
#[cfg(feature = "jxl-brob")]
fn a_whole_brob_box_with_bad_data_is_malformed() {
    let data = jxl(&[bx(b"brob", b"Exif\xFF\xFF\xFF\xFF")]);
    assert!(find(&data).1.is_empty());
    assert!(matches!(
        crate::ExifReader::new().read(&data),
        Err(Error::Malformed { .. })
    ));
}

#[test]
fn a_cut_brob_xml_box_is_no_xmp() {
    let data = jxl(&[bx(b"brob", b"xml \x01\x02\x03\x04\x05")]);
    assert_eq!(
        crate::container::xmp(&data[..data.len() - 2]).unwrap(),
        None
    );
}

#[test]
fn a_cut_xml_box_is_read_as_far_as_it_goes() {
    let data = jxl(&[bx(b"xml ", b"<x/>")]);
    assert_eq!(
        crate::container::xmp(&data[..data.len() - 1])
            .unwrap()
            .as_deref(),
        Some(&b"<x/"[..])
    );
}

#[test]
fn extracts_xmp() {
    let data = jxl(&[bx(b"xml ", b"<x/>"), bx(b"jxlc", &[0xFF, 0x0A])]);
    assert_eq!(
        crate::container::xmp(&data).unwrap().as_deref(),
        Some(&b"<x/>"[..])
    );
    assert_eq!(crate::container::xmp(&[0xFF, 0x0A]).unwrap(), None);
}

mod blocks {
    use alloc::vec::Vec;

    use super::{exif, jbrd_header};
    use crate::container::blocks::tests::*;
    use crate::container::{Block, BlockKind, blocks, retain_blocks};
    use crate::test_util::files::jxl::{BROTLI_EXIF, jxl};
    use crate::test_util::files::{EMPTY_TIFF, EMPTY_TIFF_BE, bx};

    const JBRD: BlockKind = BlockKind::JxlBox(*b"jbrd");

    /// A JPEG XL file with every kind of block, and reconstruction data
    /// recording `apps` (APP segment types: 2 Exif, 3 XMP).
    fn sample(apps: &[u32]) -> Vec<u8> {
        jxl(&[
            bx(b"jxll", &[5]),
            exif(0, EMPTY_TIFF),
            bx(b"brob", &[&b"Exif"[..], BROTLI_EXIF].concat()),
            bx(b"xml ", b"<x/>"),
            bx(b"brob", b"jumb\x01\x02"),
            bx(b"jbrd", &jbrd_header(apps, EMPTY_TIFF.len() as u32)),
            bx(b"jxlc", &[0xFF, 0x0A]),
        ])
    }

    #[test]
    fn lists_every_box_but_the_image() {
        use BlockKind::*;
        let data = sample(&[2, 3]);
        let found = blocks(&data).unwrap();
        // A `brob` box by the type it compresses.
        assert_eq!(
            kinds(&found),
            [Exif, DuplicateExif, Xmp, JxlBox(*b"jumb"), JBRD]
        );
        assert_eq!(&data[found[0].range.start as usize + 4..][..4], b"Exif");
        // A bare codestream has no boxes.
        assert!(blocks(&[0xFF, 0x0A, 1, 2]).unwrap().is_empty());
    }

    #[test]
    fn strips_all_but_what_renders() {
        use BlockKind::*;
        let data = sample(&[2, 3]);
        let (out, removed) = retain_blocks(&data, rendering).unwrap();
        assert_eq!(
            kinds(&removed),
            [Exif, DuplicateExif, Xmp, JxlBox(*b"jumb"), JBRD]
        );
        assert!(blocks(&out).unwrap().is_empty());
        let image = jxl(&[bx(b"jxll", &[5]), bx(b"jxlc", &[0xFF, 0x0A])]);
        assert_eq!(out, image);
        // Keeping Exif: the XMP going takes the reconstruction data too.
        let (out, removed) = retain_blocks(&data, with_exif).unwrap();
        assert_eq!(
            kinds(&removed),
            [DuplicateExif, Xmp, JxlBox(*b"jumb"), JBRD]
        );
        assert_eq!(kinds(&blocks(&out).unwrap()), [Exif]);
    }

    /// The blocks removed when `keep` keeps the reconstruction data and
    /// whatever `kept` names.
    fn removed(data: &[u8], kept: &[BlockKind]) -> Vec<BlockKind> {
        let keep = |b: &Block| b.kind == JBRD || kept.contains(&b.kind);
        let (out, removed) = retain_blocks(data, keep).unwrap();
        assert!(blocks(&out).unwrap().iter().all(keep));
        kinds(&removed)
    }

    #[test]
    fn reconstruction_data_goes_with_the_boxes_it_needs() {
        use BlockKind::*;
        let jumb = JxlBox(*b"jumb");
        // It records Exif and XMP: either going takes it.
        let both = sample(&[2, 3]);
        assert_eq!(removed(&both, &[Exif, Xmp]), [DuplicateExif, jumb]);
        assert_eq!(removed(&both, &[Xmp]), [Exif, DuplicateExif, jumb, JBRD]);
        assert_eq!(removed(&both, &[Exif]), [DuplicateExif, Xmp, jumb, JBRD]);
        // It records only XMP: Exif can go.
        let xmp = sample(&[3]);
        assert_eq!(removed(&xmp, &[Xmp]), [Exif, DuplicateExif, jumb]);
        assert_eq!(removed(&xmp, &[Exif]), [DuplicateExif, Xmp, jumb, JBRD]);
        // It records neither (metadata added after the transcode).
        assert_eq!(removed(&sample(&[]), &[]), [Exif, DuplicateExif, Xmp, jumb]);
        // It cannot be read: either going takes it.
        let unreadable = jxl(&[
            exif(0, EMPTY_TIFF_BE),
            bx(b"jbrd", &[]),
            bx(b"jxlc", &[0xFF, 0x0A]),
        ]);
        assert_eq!(removed(&unreadable, &[]), [Exif, JBRD]);
        assert_eq!(removed(&unreadable, &[Exif]), Vec::<BlockKind>::new());
    }

    #[test]
    fn an_exif_box_without_a_tiff_block_read_first_is_the_exif() {
        use BlockKind::*;
        // The first Exif box holds only its TIFF header offset.
        let data = jxl(&[
            exif(0, b""),
            exif(0, EMPTY_TIFF),
            bx(b"jxlc", &[0xFF, 0x0A]),
        ]);
        assert_eq!(kinds(&blocks(&data).unwrap()), [Exif, DuplicateExif]);
    }

    #[test]
    fn only_the_first_xmp_box_holds_the_reconstruction_data() {
        use BlockKind::*;
        // Two `xml ` boxes, and reconstruction data recording XMP: libjxl
        // rebuilds the JPEG from the first.
        let data = jxl(&[
            bx(b"xml ", b"<a/>"),
            bx(b"xml ", b"<b/>"),
            bx(b"jbrd", &jbrd_header(&[3], 0)),
            bx(b"jxlc", &[0xFF, 0x0A]),
        ]);
        let listed = blocks(&data).unwrap();
        let (first, second) = (listed[0].range.clone(), listed[1].range.clone());
        // The second going keeps it; the first going takes it.
        let (_, gone) = retain_blocks(&data, |b| b.range != second).unwrap();
        assert_eq!(kinds(&gone), [Xmp]);
        let (_, gone) = retain_blocks(&data, |b| b.range != first).unwrap();
        assert_eq!(kinds(&gone), [Xmp, JBRD]);
    }

    #[cfg(feature = "std")]
    #[test]
    fn streams_as_in_memory() {
        let data = sample(&[2]);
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
