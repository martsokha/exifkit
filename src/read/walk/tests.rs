use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::{MAX_BAD_ENTRIES, *};
use crate::diagnostic::{Limit, Severity};
use crate::error::Error;
use crate::ifd::Owner;
use crate::tag::Orientation;
use crate::test_util::files::tiff::{
    ASCII, BYTE, LONG, RATIONAL, SHORT, SLONG, Tiff, UNDEFINED, UTF8,
};
use crate::tiff::{ByteOrder, Type};
use crate::value::Rational;
use crate::{ExifReader, ExifWriter, Limits, tag};

fn read(data: &[u8]) -> (Exif, Diagnostics) {
    ExifReader::new().read(data).expect("header is valid")
}

fn kinds(diagnostics: &Diagnostics) -> Vec<DiagnosticKind> {
    diagnostics.iter().map(|d| d.kind).collect()
}

/// IFD0 (Make, Orientation, Exif and GPS pointers) → Exif IFD and GPS IFD.
fn camera() -> Vec<u8> {
    let mut t = Tiff::new();
    let make = t.blob(b"Canon\0");
    let exposure = t.blob(&[1, 0, 0, 0, 250, 0, 0, 0]);
    let exif = t.ifd(
        &[
            (0x829A, RATIONAL, 1, exposure),
            (0x9000, UNDEFINED, 4, t.inline(*b"0300")),
        ],
        0,
    );
    let gps = t.ifd(&[(0x0001, ASCII, 2, t.inline(*b"N\0\0\0"))], 0);
    let ifd0 = t.ifd(
        &[
            (0x010F, ASCII, 6, make),
            (0x0112, SHORT, 1, 6),
            (0x8769, LONG, 1, exif),
            (0x8825, LONG, 1, gps),
        ],
        0,
    );
    t.root(ifd0)
}

#[test]
fn reads_a_well_formed_block() {
    let (exif, diagnostics) = read(&camera());
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(exif.byte_order(), ByteOrder::LittleEndian);
    let kinds: Vec<_> = exif.ifds().iter().map(Ifd::kind).collect();
    assert_eq!(kinds, [IfdKind::Primary, IfdKind::EXIF, IfdKind::GPS]);

    assert_eq!(exif.get_tag::<String>(Tag::MAKE), Ok(Some("Canon".into())));
    assert_eq!(
        exif.get_tag::<Orientation>(Tag::ORIENTATION),
        Ok(Some(Orientation::Rotate90))
    );
    assert_eq!(
        exif.get_tag::<Rational>(Tag::EXPOSURE_TIME),
        Ok(Some(Rational::new(1, 250)))
    );
    assert_eq!(
        exif.get_tag::<String>(Tag::GPS_LATITUDE_REF),
        Ok(Some("N".into()))
    );
    assert_eq!(exif.get_tag::<u16>(Tag::FLASH), Ok(None));

    // Pointer tags are structure, not entries.
    assert!(exif.entry(Tag::EXIF_IFD_POINTER).is_none());
    assert_eq!(exif.entries().count(), 5);

    let orientation = exif.entry(Tag::ORIENTATION).unwrap();
    assert_eq!(orientation.to_string(), "Orientation: Rotate 90 CW");
    let version = exif.entry(Tag::EXIF_VERSION).unwrap();
    assert_eq!(version.to_string(), "ExifVersion: 0300");
}

#[test]
fn big_endian() {
    // IFD0 at 8 with one SHORT entry: Orientation = 3.
    let data = [
        b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 3, 0, 0, 0, 0, 0, 0,
    ];
    let (exif, diagnostics) = read(&data);
    assert!(diagnostics.is_empty());
    assert_eq!(exif.get_tag::<u16>(Tag::ORIENTATION), Ok(Some(3)));
}

#[test]
fn chain_cycle_terminates() {
    let mut t = Tiff::new();
    let ifd0 = t.pos();
    t.ifd(&[(0x0112, SHORT, 1, 1)], ifd0); // next → itself
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::Cycle]);
    assert_eq!(exif.ifds().len(), 1);
}

#[test]
fn pointer_cycle_terminates() {
    let mut t = Tiff::new();
    let exif_at = t.pos();
    // The Exif IFD's Interop pointer points back at the Exif IFD itself.
    t.ifd(&[(0xA005, LONG, 1, exif_at)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_at)], 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::Cycle]);
    assert!(exif.ifd(IfdKind::EXIF).is_some());
    assert!(exif.ifd(IfdKind::INTEROP).is_none());
}

/// IFD0 → Exif IFD (version 0300), IFD1, and IFD2 (a page) → its own Exif
/// IFD (version 0231) and GPS IFD.
fn pages_with_their_own_exif() -> Vec<u8> {
    let mut t = Tiff::new();
    let exif0 = t.ifd(&[(0x9000, UNDEFINED, 4, t.inline(*b"0300"))], 0);
    let exif2 = t.ifd(&[(0x9000, UNDEFINED, 4, t.inline(*b"0231"))], 0);
    let gps2 = t.ifd(&[(0x0001, ASCII, 2, t.inline(*b"S\0\0\0"))], 0);
    let ifd2 = t.ifd(
        &[
            (0x0100, SHORT, 1, 8),
            (0x8769, LONG, 1, exif2),
            (0x8825, LONG, 1, gps2),
        ],
        0,
    );
    let ifd1 = t.ifd(&[(0x0100, SHORT, 1, 16)], ifd2);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif0)], ifd1);
    t.root(ifd0)
}

#[test]
fn each_page_reads_its_own_exif_and_gps() {
    // A second Exif IFD used to be a `DuplicateIfd`, dropped with its tags.
    let (exif, diagnostics) = read(&pages_with_their_own_exif());
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let page = Owner::Chain(2);
    let kinds: Vec<_> = exif.ifds().iter().map(Ifd::kind).collect();
    assert_eq!(
        kinds,
        [
            IfdKind::Primary,
            IfdKind::Thumbnail,
            IfdKind::Chain(2),
            IfdKind::EXIF,
            IfdKind::Exif(page),
            IfdKind::Gps(page),
        ]
    );
    let version = |kind| {
        Some(
            exif.ifd(kind)?
                .entry(Tag::EXIF_VERSION)?
                .value()
                .to_string(),
        )
    };
    assert_eq!(version(IfdKind::EXIF).as_deref(), Some("0300"));
    assert_eq!(version(IfdKind::Exif(page)).as_deref(), Some("0231"));
    let parent = |kind| exif.ifd(kind).and_then(Ifd::parent);
    assert_eq!(parent(IfdKind::Exif(page)), Some(IfdKind::Chain(2)));
    assert_eq!(parent(IfdKind::Gps(page)), Some(IfdKind::Chain(2)));

    // Written back, each page points at its own.
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert!(back.1.is_empty(), "{:?}", back.1);
    assert_eq!(back.0, exif);
}

#[test]
fn a_page_exif_alone_is_not_the_main_one() {
    // Only IFD2 has an Exif IFD: it used to be read as IFD0's, and written
    // back under IFD0.
    let mut t = Tiff::new();
    let exif2 = t.ifd(&[(0x9000, UNDEFINED, 4, t.inline(*b"0231"))], 0);
    let ifd2 = t.ifd(&[(0x8769, LONG, 1, exif2)], 0);
    let ifd1 = t.ifd(&[(0x0100, SHORT, 1, 16)], ifd2);
    let ifd0 = t.ifd(&[(0x0100, SHORT, 1, 8)], ifd1);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(exif.ifd(IfdKind::EXIF).is_none());
    assert!(exif.ifd(IfdKind::Exif(Owner::Chain(2))).is_some());
    let back = read(&ExifWriter::new().encode(&exif).unwrap()).0;
    assert_eq!(back, exif);
}

#[test]
fn a_sub_ifd_has_its_own_exif_and_sub_ifds_under_it() {
    // IFD0 → SubIFD → its Exif IFD → a SubIFD of that Exif IFD, as a DNG
    // may nest them. The first SubIFDs pointer is invalid, so numbering
    // has to be redone and must follow the set's owner too.
    let mut t = Tiff::new();
    let inner = t.ifd(&[(0x0100, SHORT, 1, 4)], 0);
    let exif_sub = t.ifd(
        &[
            (0x014A, LONG, 1, inner),
            (0x9000, UNDEFINED, 4, t.inline(*b"0232")),
        ],
        0,
    );
    let sub = t.ifd(&[(0x0100, SHORT, 1, 2), (0x8769, LONG, 1, exif_sub)], 0);
    let mut offsets = vec![0xFFu8, 0xFF, 0, 0];
    offsets.extend_from_slice(&sub.to_le_bytes());
    let list = t.blob(&offsets);
    let ifd0 = t.ifd(&[(0x014A, LONG, 2, list)], 0);
    let (exif, _) = read(&t.root(ifd0));
    let set = IfdKind::Exif(Owner::SubIfd(0));
    let parent = |kind| exif.ifd(kind).and_then(Ifd::parent);
    assert_eq!(parent(IfdKind::SubIfd(0)), Some(IfdKind::Primary));
    assert_eq!(parent(set), Some(IfdKind::SubIfd(0)));
    assert_eq!(parent(IfdKind::SubIfd(1)), Some(set));
    assert!(exif.ifd(IfdKind::EXIF).is_none());
    let back = read(&ExifWriter::new().encode(&exif).unwrap());
    assert!(back.1.is_empty(), "{:?}", back.1);
    assert_eq!(back.0, exif);
}

#[test]
fn diagnostics_name_sub_ifds_as_renumbered() {
    // The first SubIFDs pointer is invalid, so the SubIFD read as SubIFD 1
    // is SubIFD 0 once renumbered, and so is its Exif IFD. A tag misplaced
    // there is reported in the IFDs the model holds.
    let mut t = Tiff::new();
    let exif_sub = t.ifd(
        &[
            (0x0112, SHORT, 1, 6),
            (0x9000, UNDEFINED, 4, t.inline(*b"0232")),
        ],
        0,
    );
    let sub = t.ifd(&[(0x0100, SHORT, 1, 2), (0x8769, LONG, 1, exif_sub)], 0);
    let mut offsets = vec![0xFFu8, 0xFF, 0, 0];
    offsets.extend_from_slice(&sub.to_le_bytes());
    let list = t.blob(&offsets);
    let ifd0 = t.ifd(&[(0x014A, LONG, 2, list)], 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    let set = IfdKind::Exif(Owner::SubIfd(0));
    assert!(exif.ifd(set).is_some());
    let misplaced: Vec<_> = diagnostics
        .iter()
        .filter(|d| matches!(d.kind, DiagnosticKind::MisplacedTag { .. }))
        .map(|d| (d.ifd, d.kind))
        .collect();
    assert_eq!(
        misplaced,
        [(
            Some(set),
            DiagnosticKind::MisplacedTag {
                expected: IfdKind::SubIfd(0)
            }
        )]
    );
}

#[test]
fn an_ifds_own_exif_ifd_is_its_own_whatever_its_entry_order() {
    // IFD0 stores its Exif pointer before its SubIFDs (unsorted), and its
    // SubIFD points at the same Exif IFD. That Exif IFD is IFD0's.
    let mut t = Tiff::new();
    let exif_ifd = t.ifd(&[(0x9000, UNDEFINED, 4, t.inline(*b"0232"))], 0);
    let sub = t.ifd(&[(0x0100, SHORT, 1, 2), (0x8769, LONG, 1, exif_ifd)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_ifd), (0x014A, LONG, 1, sub)], 0);
    let (exif, _) = read(&t.root(ifd0));
    assert!(exif.ifd(IfdKind::EXIF).is_some());
    assert!(exif.ifd(IfdKind::Exif(Owner::SubIfd(0))).is_none());
    // Read where the spec places it, as `get` reads it.
    let declared = exif.get(tag::EXIF_VERSION).unwrap();
    assert_eq!(
        declared.as_ref().map(<[u8; 4]>::as_slice),
        Some(&b"0232"[..])
    );
}

#[test]
fn an_exif_ifd_two_sets_share_is_read_once() {
    // IFD1 points at IFD0's Exif IFD: a shared link, not a cycle.
    let mut t = Tiff::new();
    let exif_ifd = t.ifd(&[(0x9000, UNDEFINED, 4, t.inline(*b"0232"))], 0);
    let ifd1 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], ifd1);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(exif.ifd(IfdKind::EXIF).is_some());
    assert!(exif.ifd(IfdKind::Exif(Owner::Thumbnail)).is_none());
    // A GPS pointer to that IFD is still a cycle.
    let mut t = Tiff::new();
    let exif_ifd = t.ifd(&[(0x9000, UNDEFINED, 4, t.inline(*b"0232"))], 0);
    let ifd1 = t.ifd(&[(0x8825, LONG, 1, exif_ifd)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], ifd1);
    let (_, diagnostics) = read(&t.root(ifd0));
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::Cycle]);
}

#[test]
fn a_page_misplaced_tag_belongs_in_its_own_set() {
    // An Exif tag in IFD2 belongs in IFD2's Exif IFD, and an IFD0 tag in
    // IFD2's Exif IFD belongs in IFD2.
    let mut t = Tiff::new();
    let exposure = t.blob(&[1, 0, 0, 0, 60, 0, 0, 0]);
    let exif2 = t.ifd(&[(0x0112, SHORT, 1, 1)], 0);
    let ifd2 = t.ifd(
        &[(0x829A, RATIONAL, 1, exposure), (0x8769, LONG, 1, exif2)],
        0,
    );
    let ifd1 = t.ifd(&[(0x0100, SHORT, 1, 16)], ifd2);
    let ifd0 = t.ifd(&[(0x0100, SHORT, 1, 8)], ifd1);
    let (_, diagnostics) = read(&t.root(ifd0));
    let mut expected: Vec<_> = diagnostics.iter().map(|d| (d.ifd, d.kind)).collect();
    expected.sort_by_key(|&(ifd, _)| ifd);
    let misplaced = |expected| DiagnosticKind::MisplacedTag { expected };
    assert_eq!(
        expected,
        [
            (
                Some(IfdKind::Chain(2)),
                misplaced(IfdKind::Exif(Owner::Chain(2)))
            ),
            (
                Some(IfdKind::Exif(Owner::Chain(2))),
                misplaced(IfdKind::Chain(2))
            ),
        ]
    );
}

#[test]
fn deep_sub_ifd_nesting_is_capped() {
    // Each SubIFD points to a fresh SubIFD: depth grows until the limit.
    let mut t = Tiff::new();
    let mut child = t.ifd(&[], 0);
    for _ in 0..20 {
        child = t.ifd(&[(0x014A, LONG, 1, child)], 0);
    }
    let (exif, diagnostics) = read(&t.root(child));
    // At the first SubIFD past the limit, nine below IFD0. The innermost
    // (6 bytes) follows the header, then each parent (18 bytes), IFD0 last.
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::LimitExceeded(Limit::Depth), Some(194))]
    );
    assert_eq!(
        exif.ifds().len(),
        usize::from(Limits::DEFAULT.max_depth) + 1
    );
}

#[test]
fn out_of_bounds_value_is_dropped() {
    let mut t = Tiff::new();
    let ifd0 = t.ifd(&[(0x010F, ASCII, 100, 10_000), (0x0112, SHORT, 1, 1)], 0);
    let data = t.root(ifd0);
    let (exif, diagnostics) = read(&data);
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::OutOfBounds]);
    assert_eq!(
        diagnostics.iter().next().unwrap().severity(),
        Severity::Error
    );
    assert!(exif.entry(Tag::MAKE).is_none());
    assert_eq!(exif.get_tag::<u16>(Tag::ORIENTATION), Ok(Some(1)));

    let strict = ExifReader::new().strict(true).read(&data);
    assert!(matches!(
        strict,
        Err(Error::Malformed { offset: 10_000, .. })
    ));
}

#[test]
fn huge_count_does_not_allocate() {
    let mut t = Tiff::new();
    let ifd0 = t.ifd(&[(0x9286, UNDEFINED, u32::MAX, 8)], 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::OutOfBounds]);
    assert!(exif.ifd(IfdKind::Primary).unwrap().is_empty());
}

#[test]
fn unknown_type_is_kept_and_does_not_abort() {
    let mut t = Tiff::new();
    let ifd0 = t.ifd(&[(0x0112, SHORT, 1, 1), (0xC000, 99, 3, 0xDEAD_BEEF)], 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::UnknownType(99)]);
    assert_eq!(exif.get_tag::<u16>(Tag::ORIENTATION), Ok(Some(1)));
    let unknown = exif.entry(Tag::new(Namespace::Main, 0xC000)).unwrap();
    assert!(matches!(
        unknown.value(),
        Value::Unknown {
            type_id: 99,
            count: 3,
            ..
        }
    ));
}

#[test]
fn invalid_first_entry_means_a_corrupt_ifd() {
    let mut t = Tiff::new();
    // Not an IFD: the "first entry" has type 0x1B00.
    let gps = t.ifd(
        &[
            (0x0000, 0x1B00, 1, 0),
            (0x0001, ASCII, 2, t.inline(*b"N\0\0\0")),
        ],
        0,
    );
    let ifd0 = t.ifd(&[(0x0112, SHORT, 1, 1), (0x8825, LONG, 1, gps)], 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::CorruptIfd]);
    assert!(exif.ifd(IfdKind::GPS).is_none());
    assert_eq!(exif.get_tag::<u16>(Tag::ORIENTATION), Ok(Some(1)));
}

#[test]
fn zero_padding_is_skipped_silently() {
    let mut t = Tiff::new();
    let ifd0 = t.ifd(&[(0x0112, SHORT, 1, 1), (0, 0, 0, 0), (0, 0, 0, 0)], 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(exif.ifd(IfdKind::Primary).unwrap().len(), 1);
}

#[test]
fn too_many_bad_entries_stop_the_ifd() {
    let mut t = Tiff::new();
    let mut entries = vec![(0x0112, SHORT, 1, 1)];
    entries.extend((1..=20).map(|i| (0xC000 + i, 99, 1, 0)));
    let ifd0 = t.ifd(&entries, 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    // Each bad entry up to the cap, at its 12 bytes after IFD0's count and
    // the good entry; then the IFD itself.
    let expected: Vec<_> = (0..=MAX_BAD_ENTRIES as u64)
        .map(|i| (DiagnosticKind::UnknownType(99), Some(8 + 2 + 12 + 12 * i)))
        .chain([(DiagnosticKind::CorruptIfd, Some(8))])
        .collect();
    assert_eq!(diagnostics.listed(), expected);
    let read = exif.ifd(IfdKind::Primary).unwrap().len();
    assert_eq!(read, 1 + MAX_BAD_ENTRIES + 1);
}

#[test]
fn utf8_type_is_supported() {
    let mut t = Tiff::new();
    let text = t.blob("Ünïcode\0".as_bytes());
    let exif_ifd = t.ifd(&[(0xA40E, UTF8, 10, text)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let value = exif.get_tag::<String>(Tag::DEVELOPMENT_TYPE_DESCRIPTION);
    assert_eq!(value, Ok(Some("Ünïcode".into())));
}

#[test]
fn thumbnail_is_extracted() {
    let mut t = Tiff::new();
    let jpeg = t.blob(&[0xFF, 0xD8, 0xFF, 0xD9]);
    let ifd1 = t.ifd(&[(0x0201, LONG, 1, jpeg), (0x0202, LONG, 1, 4)], 0);
    let ifd0 = t.ifd(&[(0x0112, SHORT, 1, 1)], ifd1);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(exif.thumbnail(), Some(&[0xFF, 0xD8, 0xFF, 0xD9][..]));
    assert!(exif.ifd(IfdKind::Thumbnail).unwrap().is_empty());
}

#[test]
fn thumbnail_over_a_limit_keeps_its_tags() {
    // Found in review: when the thumbnail cannot be taken for budget or size
    // reasons, its reference tags must stay, as for a bad thumbnail.
    let mut t = Tiff::new();
    let jpeg = t.blob(&[0xFF, 0xD8, 0, 0, 0, 0, 0xFF, 0xD9]);
    let ifd1 = t.ifd(&[(0x0201, LONG, 1, jpeg), (0x0202, LONG, 1, 8)], 0);
    let ifd0 = t.ifd(&[(0x0112, SHORT, 1, 1)], ifd1);
    let data = t.root(ifd0);
    for (limits, over) in [
        // Enough for IFD0 and IFD1's entries, not the 4-byte thumbnail.
        (
            Limits {
                // Three entries (each charged its size) and their values
                // (Orientation 2, the two references 4 + 4): nothing left over.
                max_alloc: Some(3 * core::mem::size_of::<Entry>() + 2 + 4 + 4),
                ..Limits::DEFAULT
            },
            (DiagnosticKind::LimitExceeded(Limit::Alloc), None),
        ),
        // The references (4 bytes each) fit, the 8-byte thumbnail (at 8)
        // does not.
        (
            Limits {
                max_metadata: 4,
                ..Limits::DEFAULT
            },
            (DiagnosticKind::LimitExceeded(Limit::Metadata), Some(8)),
        ),
    ] {
        let options = ExifReader::new().limits(limits);
        let (exif, diagnostics) = options.read(&data).unwrap();
        assert_eq!(exif.thumbnail(), None);
        let ifd1 = exif.ifd(IfdKind::Thumbnail).unwrap();
        assert!(
            ifd1.entry(Tag::JPEG_INTERCHANGE_FORMAT).is_some(),
            "{limits:?}"
        );
        assert!(ifd1.entry(Tag::JPEG_INTERCHANGE_FORMAT_LENGTH).is_some());
        assert_eq!(diagnostics.listed(), [over], "{limits:?}");
    }
}

#[test]
fn a_value_over_max_metadata_is_skipped_before_it_is_read() {
    let mut t = Tiff::new();
    let blob = t.blob(&[7; 64]);
    let ifd0 = t.ifd(&[(0x9286, UNDEFINED, 64, blob), (0x0112, SHORT, 1, 1)], 0);
    let options = ExifReader::new().limits(Limits {
        max_metadata: 32,
        ..Limits::DEFAULT
    });
    let (exif, diagnostics) = options.read(&t.root(ifd0)).unwrap();
    assert!(exif.entry(Tag::USER_COMMENT).is_none());
    assert!(
        exif.entry(Tag::ORIENTATION).is_some(),
        "the rest is still read"
    );
    // At the skipped entry, after IFD0's count; the entries are out of order
    // too.
    assert_eq!(
        diagnostics.listed(),
        [
            (DiagnosticKind::LimitExceeded(Limit::Metadata), Some(74)),
            (DiagnosticKind::UnsortedEntries, Some(72))
        ]
    );
    // The skipped value's bytes are not reported as unreferenced: with a
    // limit hit, how many there are is unknown.
    assert_eq!(diagnostics.unreferenced(), None);
}

#[test]
fn bad_thumbnail_keeps_its_tags() {
    let mut t = Tiff::new();
    let ifd1 = t.ifd(&[(0x0201, LONG, 1, 5000), (0x0202, LONG, 1, 4)], 0);
    let ifd0 = t.ifd(&[], ifd1);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::InvalidThumbnail]);
    assert_eq!(exif.thumbnail(), None);
    assert_eq!(exif.ifd(IfdKind::Thumbnail).unwrap().len(), 2);
}

#[test]
fn unsorted_and_duplicate_entries() {
    let mut t = Tiff::new();
    let ifd0 = t.ifd(
        &[
            (0x0112, SHORT, 1, 1),
            (0x0100, SHORT, 1, 64),
            (0x0112, SHORT, 1, 8),
        ],
        0,
    );
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert_eq!(
        kinds(&diagnostics),
        [
            DiagnosticKind::UnsortedEntries,
            DiagnosticKind::DuplicateTag
        ]
    );
    let ifd0 = exif.ifd(IfdKind::Primary).unwrap();
    let ids: Vec<u16> = ifd0.entries().iter().map(|e| e.tag().id()).collect();
    assert_eq!(ids, [0x0100, 0x0112]);
    assert_eq!(exif.get_tag::<u16>(Tag::ORIENTATION), Ok(Some(1)));
    assert_eq!(ifd0.duplicates().len(), 1);
}

#[test]
fn misplaced_tag_is_kept_where_it_was_found() {
    let mut t = Tiff::new();
    let exposure = t.blob(&[1, 0, 0, 0, 60, 0, 0, 0]);
    let ifd0 = t.ifd(&[(0x829A, RATIONAL, 1, exposure)], 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert_eq!(
        kinds(&diagnostics),
        [DiagnosticKind::MisplacedTag {
            expected: IfdKind::EXIF
        }]
    );
    // Not where the spec places it, so not read as if it were: it is read
    // where it is.
    assert_eq!(exif.get(tag::EXPOSURE_TIME), Ok(None));
    assert_eq!(
        exif.get_in(IfdKind::Primary, tag::EXPOSURE_TIME),
        Ok(Some(Rational::new(1, 60)))
    );
    let copies: Vec<_> = exif.copies(Tag::EXPOSURE_TIME).map(|(k, _)| k).collect();
    assert_eq!(copies, [IfdKind::Primary]);
}

#[test]
fn type_and_count_mismatches_keep_the_value() {
    let mut t = Tiff::new();
    let ifd0 = t.ifd(
        &[
            (0x0112, LONG, 1, 6),
            (0x0132, ASCII, 2, t.inline(*b"x\0\0\0")),
        ],
        0,
    );
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert_eq!(
        kinds(&diagnostics),
        [
            DiagnosticKind::TypeMismatch { found: Type::Long },
            DiagnosticKind::CountMismatch { found: 2 },
        ]
    );
    // A LONG orientation still converts losslessly.
    assert_eq!(
        exif.get_tag::<Orientation>(Tag::ORIENTATION),
        Ok(Some(Orientation::Rotate90))
    );
}

#[test]
fn shared_pointer_is_not_a_duplicate() {
    let mut t = Tiff::new();
    let exif_ifd = t.ifd(&[(0x9000, UNDEFINED, 4, t.inline(*b"0232"))], 0);
    let ifd1 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], ifd1);
    let (_, diagnostics) = read(&t.root(ifd0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn allocation_budget_stops_the_walk() {
    let mut t = Tiff::new();
    let blob = t.blob(&[0; 512]);
    let ifd0 = t.ifd(&[(0x9286, UNDEFINED, 512, blob), (0x0112, SHORT, 1, 1)], 0);
    let mut limits = Limits::DEFAULT;
    limits.max_alloc = Some(256);
    let options = ExifReader::new().limits(limits);
    let (_, diagnostics) = options.read(&t.root(ifd0)).unwrap();
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::LimitExceeded(Limit::Alloc), None)]
    );
    let strict = options.strict(true).read(&camera());
    assert!(matches!(strict, Err(Error::LimitExceeded(Limit::Alloc))));
}

#[test]
fn reserved_entries_are_charged_to_the_budget() {
    // One 512-byte value, then zero padding (type 0, skipped): room
    // reserved for every entry counts against the budget with the value.
    let mut t = Tiff::new();
    let blob = t.blob(&[0; 512]);
    let mut entries = vec![(0x9286, UNDEFINED, 512, blob)];
    entries.extend((0..64).map(|_| (0, 0, 0, 0)));
    let ifd0 = t.ifd(&entries, 0);
    let mut limits = Limits::DEFAULT;
    limits.max_alloc = Some(core::mem::size_of::<Entry>() + 512);
    let (_, diagnostics) = ExifReader::new()
        .limits(limits)
        .read(&t.root(ifd0))
        .unwrap();
    assert!(diagnostics.contains(DiagnosticKind::LimitExceeded(Limit::Alloc)));
}

#[test]
fn padding_is_not_charged_past_the_room_reserved() {
    // Two values with zero padding between: the room for two, and their
    // bytes, are all the budget they need.
    let mut t = Tiff::new();
    let ifd0 = t.ifd(
        &[(0xC001, BYTE, 1, 7), (0, 0, 0, 0), (0xC002, BYTE, 1, 8)],
        0,
    );
    let mut limits = Limits::DEFAULT;
    limits.max_alloc = Some(2 * core::mem::size_of::<Entry>() + 2);
    let (exif, diagnostics) = ExifReader::new()
        .limits(limits)
        .read(&t.root(ifd0))
        .unwrap();
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(exif.ifd(IfdKind::Primary).unwrap().len(), 2);
}

#[test]
fn thumbnail_references_are_charged_like_entries() {
    // IFD1's thumbnail references (one out of bounds, so they stay as
    // entries) and two values: four records, room for two.
    let mut t = Tiff::new();
    let ifd1 = t.ifd(
        &[
            (0x0201, LONG, 1, u32::MAX),
            (0x0202, LONG, 1, 4),
            (0xC001, BYTE, 1, 7),
            (0xC002, BYTE, 1, 8),
        ],
        0,
    );
    let ifd0 = t.ifd(&[], ifd1);
    let mut limits = Limits::DEFAULT;
    limits.max_alloc = Some(2 * core::mem::size_of::<Entry>() + 10);
    let (exif, diagnostics) = ExifReader::new()
        .limits(limits)
        .read(&t.root(ifd0))
        .unwrap();
    assert!(diagnostics.contains(DiagnosticKind::LimitExceeded(Limit::Alloc)));
    let ifd1 = exif.ifd(IfdKind::Thumbnail).unwrap();
    assert_eq!(ifd1.len() + ifd1.duplicates().len(), 2);
}

#[test]
fn a_corrupt_ifd_takes_none_of_the_budget() {
    // IFD0 → a GPS IFD of `entries` entries, the first of an invalid type,
    // so no IFD at all, read before an Exif IFD.
    let block = |entries: usize| {
        let mut t = Tiff::new();
        let corrupt: Vec<_> = (0..entries).map(|_| (0x0001, 99, 1, 0)).collect();
        let gps = t.ifd(&corrupt, 0);
        let exif = t.ifd(&[(0x9000, UNDEFINED, 4, t.inline(*b"0300"))], 0);
        let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif), (0x8825, LONG, 1, gps)], 0);
        t.root(ifd0)
    };
    let read = |data: &[u8], max_alloc: usize| {
        let mut limits = Limits::DEFAULT;
        limits.max_alloc = Some(max_alloc);
        let (_, diagnostics) = ExifReader::new().limits(limits).read(data).unwrap();
        kinds(&diagnostics)
    };
    let over = |data: &[u8], max_alloc: usize| {
        read(data, max_alloc).contains(&DiagnosticKind::LimitExceeded(Limit::Alloc))
    };
    // The smallest budget the walk fits in with a one-entry corrupt IFD.
    let small = block(1);
    let (mut low, mut high) = (0, 1 << 20);
    while low < high {
        let mid = (low + high) / 2;
        if over(&small, mid) {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    // However many entries it declares, the Exif IFD read after it fits.
    assert_eq!(read(&block(200), low), [DiagnosticKind::CorruptIfd]);
}

#[test]
fn reference_tracking_is_charged_to_the_budget() {
    // IFD0 holding two 256-value LONG arrays: as strip offsets and lengths,
    // or under private tags, which walk the same but reference nothing.
    let block = |offsets: u16, lengths: u16| {
        let mut t = Tiff::new();
        let values: Vec<u8> = (0..256u32).flat_map(|v| (v * 4).to_le_bytes()).collect();
        let a = t.blob(&values);
        let b = t.blob(&values);
        let ifd0 = t.ifd(&[(offsets, LONG, 256, a), (lengths, LONG, 256, b)], 0);
        t.root(ifd0)
    };
    let over = |data: &[u8], max_alloc: usize| {
        let mut limits = Limits::DEFAULT;
        limits.max_alloc = Some(max_alloc);
        let (_, diagnostics) = ExifReader::new().limits(limits).read(data).unwrap();
        diagnostics.contains(DiagnosticKind::LimitExceeded(Limit::Alloc))
    };
    let private = block(0xC000, 0xC001);
    let strips = block(0x0111, 0x0117);
    // The smallest budget the walk itself fits in.
    let (mut low, mut high) = (0, 1 << 20);
    while low < high {
        let mid = (low + high) / 2;
        if over(&private, mid) {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    assert!(over(&strips, low), "the references were not charged");
    let ranges = 256 * core::mem::size_of::<core::ops::Range<u32>>();
    assert!(!over(&strips, low + ranges));
}

#[test]
fn invalid_ifd0_is_lenient_by_default() {
    let data = Tiff::new().root(1000); // IFD0 past the end of the data
    let (exif, diagnostics) = read(&data);
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::InvalidIfdOffset]);
    assert!(exif.ifds().is_empty());
    assert!(ExifReader::new().strict(true).read(&data).is_err());
    // An IFD0 overlapping the header is a broken header, not a broken IFD.
    assert!(matches!(
        ExifReader::new().read(&Tiff::new().root(4)),
        Err(Error::InvalidHeader)
    ));
}

#[test]
fn invalid_header_is_an_error() {
    // Data that starts like a TIFF structure but whose header is broken.
    for data in [&b"II*\0"[..], b"MM\0*\0\0", b"Exif\0\0", b"Exif\0\0nope"] {
        assert!(
            matches!(ExifReader::new().read(data), Err(Error::InvalidHeader)),
            "{data:?}"
        );
    }
    // Anything else is not a format exifkit knows.
    for data in [&b"nope"[..], b""] {
        assert!(
            matches!(ExifReader::new().read(data), Err(Error::UnknownFormat)),
            "{data:?}"
        );
    }
}

#[test]
fn diagnostics_display() {
    let mut t = Tiff::new();
    let ifd0 = t.ifd(&[(0x010F, ASCII, 100, 10_000)], 0);
    let (_, diagnostics) = read(&t.root(ifd0));
    let text: Vec<String> = diagnostics.iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        vec!["value out of bounds, tag Make, in IFD0, at offset 10000"]
    );
}

/// A cheap, deterministic stand-in for fuzzing: every single-byte mutation
/// and every truncation of a realistic block must read without panicking,
/// and strict mode must agree with the lenient diagnostics.
#[test]
fn survives_every_single_byte_mutation_and_truncation() {
    let original = camera();
    let check = |data: &[u8]| {
        if let Ok((exif, diagnostics)) = ExifReader::new().read(data) {
            for (_, entry) in exif.entries() {
                let _ = entry.to_string();
            }
            for diagnostic in &diagnostics {
                let _ = diagnostic.to_string();
            }
            let strict = ExifReader::new().strict(true).read(data);
            assert_eq!(strict.is_ok(), diagnostics.first_error().is_none());
        }
    };
    for len in 0..original.len() {
        check(&original[..len]);
    }
    let mut data = original.clone();
    for i in 0..data.len() {
        for byte in [0x00, 0x01, 0x07, 0x0D, 0x81, 0xFE, 0xFF] {
            data[i] = byte;
            check(&data);
        }
        data[i] = original[i];
    }
}

#[test]
fn sub_ifds_are_numbered_canonically() {
    // A SubIFDs list whose first two pointers are invalid: the reader used to
    // hand out numbers 0 and 1 to them and call the real one SubIfd(2).
    let mut t = Tiff::new();
    let sub = t.ifd(&[(0x0100, SHORT, 1, 16)], 0);
    let mut offsets = vec![0xFFu8, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0];
    offsets.extend_from_slice(&sub.to_le_bytes());
    let list = t.blob(&offsets);
    let ifd0 = t.ifd(&[(0x014A, LONG, 3, list)], 0);
    let (exif, _) = read(&t.root(ifd0));
    let subs: Vec<IfdKind> = exif
        .ifds()
        .iter()
        .map(Ifd::kind)
        .filter(|k| matches!(k, IfdKind::SubIfd(_)))
        .collect();
    assert_eq!(subs, [IfdKind::SubIfd(0)]);
    let back = read(&ExifWriter::new().encode(&exif).unwrap()).0;
    assert_eq!(back, exif);
}

#[test]
fn only_the_kept_maker_note_is_tracked() {
    // An inline MakerNote, then a long duplicate that is not kept. The
    // tracked offset must not come from the duplicate (found by fuzzing:
    // it made the writer invent an OffsetSchema).
    let mut t = Tiff::new();
    let long = t.blob(&[1; 10]);
    let exif_ifd = t.ifd(
        &[
            (0x927C, UNDEFINED, 4, t.inline(*b"abcd")),
            (0x927C, UNDEFINED, 10, long),
        ],
        0,
    );
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], 0);
    let (exif, _) = read(&t.root(ifd0));
    assert_eq!(exif.maker_note_offset(), None);
    let once = ExifWriter::new().encode(&exif).unwrap();
    let back = read(&once).0;
    assert_eq!(back.offset_schema(), None);
    assert_eq!(ExifWriter::new().encode(&back).unwrap(), once);
}

#[test]
fn tracked_maker_note_follows_sub_ifd_renumbering() {
    // A MakerNote in a SubIFD whose number changes when SubIFDs are
    // renumbered (the first pointer is invalid). Found by fuzzing: the
    // tracking pointed at the old number, so a moved MakerNote got no
    // OffsetSchema on the first write but one on the second.
    let mut t = Tiff::new();
    let note = t.blob(&[7; 9]);
    let sub = t.ifd(&[(0x927C, UNDEFINED, 9, note)], 0);
    let mut offsets = vec![0xFFu8, 0xFF, 0, 0];
    offsets.extend_from_slice(&sub.to_le_bytes());
    let list = t.blob(&offsets);
    let ifd0 = t.ifd(&[(0x014A, LONG, 2, list)], 0);
    let (exif, _) = read(&t.root(ifd0));
    let options = crate::ExifWriter::new().maker_note(crate::MakerNotePolicy::Move);
    let once = options.encode(&exif).unwrap();
    let back = read(&once).0;
    assert!(back.offset_schema().is_some(), "the move is recorded");
    assert_eq!(
        options.encode(&back).unwrap(),
        once,
        "and writing again is stable"
    );
}

#[test]
fn each_set_keeps_its_own_offset_schema() {
    // IFD0's Exif IFD has the MakerNote and its schema; the page's Exif
    // IFD, read after it, has a schema of its own, which must not take the
    // place of IFD0's.
    let mut t = Tiff::new();
    let note = t.blob(&[7; 9]);
    let exif0 = t.ifd(&[(0x927C, UNDEFINED, 9, note), (0xEA1D, SLONG, 1, 100)], 0);
    let exif1 = t.ifd(&[(0xEA1D, SLONG, 1, 200)], 0);
    let ifd1 = t.ifd(&[(0x8769, LONG, 1, exif1)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif0)], ifd1);
    let (exif, diagnostics) = read(&t.root(ifd0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(exif.offset_schema(), Some(100));
}

/// IFD0 → its Exif IFD, and IFD1 → its own Exif IFD, each with a MakerNote
/// and an `OffsetSchema` (100 and 200). With `shared`, both MakerNotes
/// point at the same bytes.
fn two_maker_notes(shared: bool) -> Vec<u8> {
    let mut t = Tiff::new();
    let note0 = t.blob(&[7; 9]);
    let note1 = if shared { note0 } else { t.blob(&[8; 9]) };
    let exif0 = t.ifd(&[(0x927C, UNDEFINED, 9, note0), (0xEA1D, SLONG, 1, 100)], 0);
    let exif1 = t.ifd(&[(0x927C, UNDEFINED, 9, note1), (0xEA1D, SLONG, 1, 200)], 0);
    let ifd1 = t.ifd(&[(0x8769, LONG, 1, exif1)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif0)], ifd1);
    t.root(ifd0)
}

/// Each tracked MakerNote's IFD, source offset and `OffsetSchema`, by set.
fn tracked(exif: &Exif) -> Vec<(Owner, IfdKind, u32, Option<i32>)> {
    exif.maker_notes
        .iter()
        .map(|(&owner, o)| (owner, o.ifd, o.range.start, o.offset_schema))
        .collect()
}

/// The `OffsetSchema` written in IFD `kind` of `data`, as `back` (read from
/// it) places that IFD, from the bytes: the reader keeps it out of the model.
fn written_schema(data: &[u8], back: &Exif, kind: IfdKind) -> Option<i32> {
    let view = crate::tiff::View::new(data, ByteOrder::LittleEndian);
    let raw = crate::tiff::RawIfd::parse(view, back.ifd(kind)?.offset()?)?;
    let entry = raw.entries().find(|e| e.tag == 0xEA1D)?;
    let at = usize::try_from(entry.offset()).ok()? + 8;
    Some(i32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

#[test]
fn each_set_tracks_its_own_maker_note() {
    let (exif, diagnostics) = read(&two_maker_notes(false));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let [(o0, k0, _, s0), (o1, k1, _, s1)] = tracked(&exif)[..] else {
        panic!("{:?}", tracked(&exif));
    };
    assert_eq!((o0, k0, s0), (Owner::Primary, IfdKind::EXIF, Some(100)));
    assert_eq!(
        (o1, k1, s1),
        (Owner::Thumbnail, IfdKind::Exif(Owner::Thumbnail), Some(200))
    );
}

#[test]
fn an_edit_in_place_keeps_every_maker_note_and_schema() {
    let data = two_maker_notes(false);
    let (mut exif, _) = read(&data);
    exif.set(tag::ARTIST, "exifkit").unwrap();
    let out = ExifWriter::new().source(&data).encode(&exif).unwrap();
    let (back, _) = read(&out);
    assert_eq!(tracked(&back), tracked(&exif));
    // Each set's schema is written in its own Exif IFD.
    let page = IfdKind::Exif(Owner::Thumbnail);
    assert_eq!(written_schema(&out, &back, IfdKind::EXIF), Some(100));
    assert_eq!(written_schema(&out, &back, page), Some(200));
}

#[test]
fn moved_maker_notes_each_record_their_own_move() {
    let (exif, _) = read(&two_maker_notes(false));
    let options = ExifWriter::new().maker_note(crate::MakerNotePolicy::Move);
    let once = options.encode(&exif).unwrap();
    let (back, diagnostics) = read(&once);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let before = tracked(&exif);
    let after = tracked(&back);
    assert_eq!(after.len(), 2);
    for ((owner, kind, from, base), (owner2, kind2, to, schema)) in before.into_iter().zip(after) {
        assert_eq!((owner, kind), (owner2, kind2));
        let moved = i64::from(to) - i64::from(from);
        assert_eq!(
            schema.map(i64::from),
            Some(i64::from(base.unwrap()) + moved),
            "{owner:?}"
        );
    }
    assert_eq!(options.encode(&back).unwrap(), once, "and is stable");
}

#[test]
fn of_two_maker_notes_sharing_bytes_the_first_sets_keeps_its_place() {
    let data = two_maker_notes(true);
    let (exif, _) = read(&data);
    let out = ExifWriter::new().source(&data).encode(&exif).unwrap();
    let (back, _) = read(&out);
    let before = tracked(&exif);
    let after = tracked(&back);
    // IFD0's keeps its offset and schema; IFD1's moves, and says so.
    assert_eq!(after[0], before[0]);
    let (_, _, from, base) = before[1];
    let (_, _, to, schema) = after[1];
    assert_ne!(to, from);
    let moved = i64::from(to) - i64::from(from);
    assert_eq!(
        schema.map(i64::from),
        Some(i64::from(base.unwrap()) + moved)
    );
    // Required to keep its place, IFD1's cannot.
    let strict = ExifWriter::new()
        .source(&data)
        .maker_note(crate::MakerNotePolicy::RequireAnchored);
    assert!(matches!(
        strict.encode(&exif),
        Err(Error::Unsupported { .. })
    ));
}

#[test]
fn a_maker_note_over_image_data_is_not_anchored_there() {
    // The MakerNote's bytes are also IFD0's strip. Replaced, it cannot keep
    // its place without writing over the pixels: it moves.
    let mut t = Tiff::new();
    let pixels = t.blob(&[7; 9]);
    let exif_ifd = t.ifd(&[(0x927C, UNDEFINED, 9, pixels)], 0);
    let ifd0 = t.ifd(
        &[
            (0x0111, LONG, 1, pixels),
            (0x0117, LONG, 1, 9),
            (0x8769, LONG, 1, exif_ifd),
        ],
        0,
    );
    let data = t.root(ifd0);
    let (mut exif, _) = read(&data);
    exif.ifd_mut(IfdKind::EXIF)
        .insert(Entry::new(
            Tag::MAKER_NOTE,
            Value::Undefined(vec![9; 9].into()),
        ))
        .unwrap();
    let out = ExifWriter::new().source(&data).encode(&exif).unwrap();
    let (back, _) = read(&out);
    let at = back
        .ifd(IfdKind::Primary)
        .and_then(|ifd| ifd.entry(Tag::STRIP_OFFSETS))
        .and_then(|e| u32::from_value(e.value()).ok())
        .unwrap();
    let at = usize::try_from(at).unwrap();
    assert_eq!(out[at..at + 9], [7; 9], "the pixels are as they were");
    let note = back
        .ifd(IfdKind::EXIF)
        .and_then(|ifd| ifd.entry(Tag::MAKER_NOTE));
    assert_eq!(
        note.map(Entry::value),
        Some(&Value::Undefined(vec![9; 9].into()))
    );
}

#[test]
fn a_pages_maker_note_has_its_schema_in_the_pages_exif_ifd() {
    // The only MakerNote is the page's: moved, its schema goes in the
    // page's Exif IFD, not in an IFD0 Exif IFD made up for it.
    let mut t = Tiff::new();
    let note = t.blob(&[7; 9]);
    let exif1 = t.ifd(&[(0x927C, UNDEFINED, 9, note)], 0);
    let ifd1 = t.ifd(&[(0x8769, LONG, 1, exif1)], 0);
    let ifd0 = t.ifd(&[(0x0112, SHORT, 1, 1)], ifd1);
    let (exif, _) = read(&t.root(ifd0));
    let options = ExifWriter::new().maker_note(crate::MakerNotePolicy::Move);
    let once = options.encode(&exif).unwrap();
    let (back, diagnostics) = read(&once);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(back.ifd(IfdKind::EXIF).is_none());
    assert!(back.offset_schema().is_some(), "the move is recorded");
    assert_eq!(options.encode(&back).unwrap(), once, "and is stable");
}

#[test]
fn sub_ifd_limit_is_per_parent_across_duplicate_tags() {
    // Found by fuzzing: two SubIFDs tags each under the limit gave one IFD
    // more children than the limit; the writer merges them into one tag,
    // which then read back truncated.
    let mut t = Tiff::new();
    let children: Vec<u32> = (1..=3)
        .map(|w| t.ifd(&[(0x0100, SHORT, 1, w)], 0))
        .collect();
    let first = t.blob(&[children[0], children[1]].map(u32::to_le_bytes).concat());
    let ifd0 = t.ifd(
        &[(0x014A, LONG, 2, first), (0x014A, LONG, 1, children[2])],
        0,
    );
    let mut limits = Limits::DEFAULT;
    limits.max_sub_ifds = 2;
    let options = ExifReader::new().limits(limits);
    let (exif, diagnostics) = options.read(&t.root(ifd0)).unwrap();
    // Reported for the tag, without an offset.
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::LimitExceeded(Limit::SubIfds), None)]
    );
    let subs = exif
        .ifds()
        .iter()
        .filter(|i| matches!(i.kind(), IfdKind::SubIfd(_)))
        .count();
    assert_eq!(subs, 2);
    let (back, _) = options
        .read(&ExifWriter::new().encode(&exif).unwrap())
        .unwrap();
    assert_eq!(back, exif);
}

#[test]
fn byte_sub_ifd_pointers_are_read_in_place() {
    // A SubIFDs value stored as UNDEFINED holds one offset a byte. Only the
    // first `max_sub_ifds` are followed, read from the value in place: the
    // value is charged, but a list of its offsets widened to `u32` (four
    // times its size) never was, so it is never built.
    let mut t = Tiff::new();
    let children: Vec<u8> = (1..=5)
        .map(|w| u8::try_from(t.ifd(&[(0x0100, SHORT, 1, w)], 0)).unwrap())
        .collect();
    let mut offsets = children.clone();
    offsets.resize(64 * 1024, 0);
    let table = t.blob(&offsets);
    let ifd0 = t.ifd(&[(0x014A, UNDEFINED, 64 * 1024, table)], 0);
    let mut limits = Limits::DEFAULT;
    limits.max_sub_ifds = 4;
    let (exif, diagnostics) = ExifReader::new()
        .limits(limits)
        .read(&t.root(ifd0))
        .unwrap();
    assert_eq!(
        kinds(&diagnostics),
        [DiagnosticKind::LimitExceeded(Limit::SubIfds)]
    );
    let offsets: Vec<Option<u32>> = exif
        .ifds()
        .iter()
        .filter(|i| matches!(i.kind(), IfdKind::SubIfd(_)))
        .map(Ifd::offset)
        .collect();
    let expected: Vec<Option<u32>> = children
        .iter()
        .take(4)
        .map(|&at| Some(u32::from(at)))
        .collect();
    assert_eq!(offsets, expected);
}

#[test]
fn duplicate_sub_ifd_pointers_number_by_discovery() {
    // Two SubIFDs tags in IFD0; the second one's children must not tie with
    // the first one's (found by fuzzing: the writer merges both lists).
    let mut t = Tiff::new();
    let a = t.ifd(&[(0x0100, SHORT, 1, 1)], 0);
    let b = t.ifd(&[(0x0100, SHORT, 1, 2)], 0);
    let c = t.ifd(&[(0x0100, SHORT, 1, 3)], 0);
    let ifd0 = t.ifd(
        &[
            (0x014A, LONG, 1, a),
            (0x014A, LONG, 1, b),
            (0x014A, LONG, 1, c),
        ],
        0,
    );
    let (exif, _) = read(&t.root(ifd0));
    let widths: Vec<u16> = (0..3)
        .filter_map(|n| exif.ifd(IfdKind::SubIfd(n))?.entry(Tag::IMAGE_WIDTH))
        .filter_map(|e| u16::from_value(e.value()).ok())
        .collect();
    assert_eq!(widths, [1, 2, 3]);
    let back = read(&ExifWriter::new().encode(&exif).unwrap()).0;
    assert_eq!(back, exif);
}

#[test]
fn malformed_offset_schema_is_dropped() {
    // Several SLONGs instead of one (found by fuzzing: kept as an entry, it
    // was silently lost on write, since the writer owns OffsetSchema).
    let mut t = Tiff::new();
    let values = t.blob(&[1, 0, 0, 0, 2, 0, 0, 0]);
    let exif_ifd = t.ifd(&[(0xEA1D, SLONG, 2, values)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], 0);
    let (exif, diagnostics) = read(&t.root(ifd0));
    // Reported for the tag, without an offset.
    assert_eq!(
        diagnostics.listed(),
        [(DiagnosticKind::CountMismatch { found: 2 }, None)]
    );
    assert_eq!(exif.offset_schema(), None);
    assert!(exif.ifd(IfdKind::EXIF).unwrap().is_empty());
}

#[test]
#[cfg(feature = "std")]
fn a_value_ending_past_4_gib_records_its_range() {
    // IFD0 { XMLPacket: 8 bytes at 2^32 - 8 }, the value at the very end.
    let mut head = b"II*\0\x08\0\0\0\x01\0".to_vec();
    head.extend_from_slice(&[0xBC, 0x02, 1, 0, 8, 0, 0, 0, 0xF8, 0xFF, 0xFF, 0xFF]);
    head.extend_from_slice(&[0, 0, 0, 0]);
    let stream = crate::test_util::streams::Sparse::new(head, b"<x:x/>!!".to_vec(), 1 << 32);
    let (exif, diagnostics) = ExifReader::new().read_from(stream).unwrap();
    let entry = exif.entry(Tag::XML_PACKET).unwrap();
    assert_eq!(entry.value(), &Value::Byte(b"<x:x/>!!".into()));
    assert_eq!(entry.at, Some(0xFFFF_FFF8..1 << 32));
    // The gap is read only up to the metadata cap; the rest cannot be
    // shown to be zeros, so it is reported.
    let max = Limits::DEFAULT.max_metadata as u64;
    let gap = 26..0xFFFF_FFF8u64;
    assert_eq!(
        diagnostics.listed(),
        [(
            DiagnosticKind::UnreferencedData {
                len: u32::try_from(gap.end - gap.start - max).unwrap()
            },
            Some(gap.start + max)
        )]
    );
}

#[test]
fn alignment_padding_is_not_unreferenced_whatever_follows() {
    // Make at 8..13, a junk padding byte at 13, then `gap`, then IFD0.
    let block = |gap: &[u8]| {
        let mut data = b"II*\0\0\0\0\0Canon!".to_vec();
        data.extend_from_slice(gap);
        let ifd0 = u32::try_from(data.len()).unwrap();
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&[0x0F, 0x01, 2, 0, 5, 0, 0, 0, 8, 0, 0, 0]);
        data.extend_from_slice(&[0; 4]);
        data[4..8].copy_from_slice(&ifd0.to_le_bytes());
        read(&data).1.listed()
    };
    assert_eq!(block(b""), []);
    assert_eq!(block(&[0; 4]), []);
    // What follows the padding byte is reported, the byte itself not.
    assert_eq!(
        block(b"XY"),
        [(DiagnosticKind::UnreferencedData { len: 2 }, Some(14))]
    );
}

#[test]
fn a_truncated_ifd_covers_its_partial_entry() {
    // IFD0 declares two entries: Orientation, then 11 bytes of a second.
    let mut data = b"II*\0\x08\0\0\0\x02\0".to_vec();
    data.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
    data.extend_from_slice(&[0x0F, 0x01, 2, 0, 9, 0, 0, 0, 0x40, 0, 0]);
    let (exif, diagnostics) = read(&data);
    assert!(exif.entry(Tag::ORIENTATION).is_some());
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::Truncated]);
}

#[test]
fn unreferenced_data_is_reported() {
    // Hidden bytes, a zero run, the Make value with a junk padding byte,
    // IFD0, then junk after it.
    let mut t = Tiff::new();
    let secret = t.blob(b"\0\0Jane Roe\0\0");
    t.blob(&[0; 6]);
    // The odd-length value, padded with junk rather than a zero.
    let make = t.raw(b"Canon!");
    let ifd0 = t.ifd(&[(0x010F, ASCII, 5, make)], 0);
    let junk = t.blob(b"!!");
    let data = t.root(ifd0);
    let (exif, diagnostics) = read(&data);
    // The secret, cut to its non-zero bytes, and the junk; not the zeros,
    // nor the padding byte after the odd-length value.
    assert_eq!(
        diagnostics.listed(),
        [
            (
                DiagnosticKind::UnreferencedData { len: 8 },
                Some(u64::from(secret) + 2)
            ),
            (
                DiagnosticKind::UnreferencedData { len: 2 },
                Some(u64::from(junk))
            ),
        ]
    );
    assert_eq!(diagnostics.unreferenced(), Some(10));
    assert_eq!(diagnostics.first_error(), None);
    assert_eq!(
        diagnostics.iter().next().unwrap().to_string(),
        "data no tag references (8 bytes), at offset 10"
    );
    // Writing without unreferenced bytes clears them.
    let clean = ExifWriter::new().preserve_unreferenced(false);
    let (_, after) = read(&clean.source(&data).encode(&exif).unwrap());
    assert!(after.is_empty(), "{after:?}");
}

#[test]
fn a_repeated_thumbnail_offset_keeps_the_first() {
    // IFD0 (empty) chained to IFD1 with JPEGInterchangeFormat twice (at 8,
    // then at 0) and JPEGInterchangeFormatLength 4: the first is used, the
    // second kept as a duplicate.
    let mut data = b"II*\0\x08\0\0\0\0\0\x0E\0\0\0".to_vec();
    data.extend_from_slice(&3u16.to_le_bytes());
    data.extend_from_slice(&[0x01, 0x02, 4, 0, 1, 0, 0, 0, 8, 0, 0, 0]);
    data.extend_from_slice(&[0x01, 0x02, 4, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    data.extend_from_slice(&[0x02, 0x02, 4, 0, 1, 0, 0, 0, 4, 0, 0, 0]);
    data.extend_from_slice(&[0, 0, 0, 0]);
    let (exif, diagnostics) = read(&data);
    assert_eq!(exif.thumbnail(), Some(&data[8..12]));
    // Reported for the tag, without an offset.
    assert_eq!(diagnostics.listed(), [(DiagnosticKind::DuplicateTag, None)]);
    let ifd1 = exif.ifd(IfdKind::Thumbnail).unwrap();
    assert_eq!(ifd1.duplicates().len(), 1);
}

#[test]
fn an_invalid_learning_policy_is_reported_and_kept() {
    // One set, but for usage 2: the first must be for all usages.
    let payload = [1, 0, 2, 0, 1, 0];
    let mut t = Tiff::new();
    let at = t.blob(&payload);
    let exif_ifd = t.ifd(&[(0x9287, UNDEFINED, 6, at)], 0);
    let ifd0 = t.ifd(&[(0x8769, LONG, 1, exif_ifd)], 0);
    let data = t.root(ifd0);
    let (exif, diagnostics) = read(&data);
    assert_eq!(kinds(&diagnostics), [DiagnosticKind::InvalidValue]);
    assert_eq!(
        exif.entry(Tag::LEARNING_OPT_OUT_IN).unwrap().value(),
        &Value::Undefined(payload.into())
    );
}
