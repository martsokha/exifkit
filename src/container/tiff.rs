//! TIFF and TIFF-based raw files: the file is the TIFF structure the Exif
//! data lives in, so the Exif data is not a block but most of the tags.
//!
//! Reading, writing and stripping go through the model: the IFDs and values
//! are read on demand through a page cache ([`Paged`]), and the image data
//! (strips and tiles) is copied through by range, never held.

use alloc::vec::Vec;

use super::dispatch::Container;
use super::extras::payload::Payload;
use super::{Block, BlockKind, Format, Input, Located, Pieces, Slice};
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::model::Exif;
use crate::tag::Tag;
use crate::tiff::{Header, Paged, View};
use crate::{ExifReader, ExifWriter};

/// TIFF, including the raw formats built on it (DNG, NEF, CR2, ORF, RW2…).
pub(crate) struct Tiff;

impl Container for Tiff {
    /// The whole file is the TIFF block.
    fn locate(input: &mut impl Input, _: &mut Diagnostics, _: bool) -> Result<Located> {
        let len = input.len()?.ok_or(Error::Unsupported {
            what: "TIFF stream of unknown length",
        })?;
        Ok(Located::raw(Format::Tiff, Some(0..len)))
    }

    /// Removing a TIFF file's Exif would remove its structure.
    fn plan(_: &mut impl Input, _: Option<&[u8]>) -> Result<Pieces> {
        Err(Error::Unsupported {
            what: "removing Exif from a TIFF file (its metadata is the file's structure)",
        })
    }

    /// The file is rewritten through the model, with itself as the source:
    /// unchanged values keep their offsets and the strips and tiles are
    /// copied through. A caller's source replaces it, image data included.
    fn write(exif: &Exif, input: &mut impl Input, options: &ExifWriter<'_>) -> Result<Pieces> {
        let magic = magic(input)?;
        if let Some(source) = options.source {
            let bytes = exif
                .tiff_pieces(options, &source, magic)?
                .to_vec(&mut Slice(source))?;
            let mut pieces = Pieces::default();
            pieces.bytes(bytes);
            return Ok(pieces);
        }
        let len = input.known_len()?;
        let paged = Paged::new(input, len);
        let pieces = exif.tiff_pieces(options, &paged, magic);
        if let Some(err) = paged.take_error() {
            return Err(err);
        }
        pieces
    }

    fn blocks(input: &mut impl Input) -> Result<Vec<Block>> {
        let len = input.known_len()?;
        blocks(input, len)
    }

    /// The XMP, IPTC and Photoshop tags are removed from every IFD of the
    /// model, and the file is rewritten as [`Tiff::write`] does.
    fn strip(input: &mut impl Input, removed: &[Block]) -> Result<Pieces> {
        let len = input.known_len()?;
        let paged = Paged::new(input, len);
        let pieces = (|| {
            let header = Header::parse(&paged.header()?)?;
            let reader = View::paged(&paged, header.byte_order);
            let (mut exif, diagnostics) =
                Exif::from_reader(reader, header.ifd0_offset, &ExifReader::new());
            reduce(&mut exif, &diagnostics, removed)?;
            exif.tiff_pieces(&ExifWriter::new(), &paged, header.magic)
        })();
        if let Some(err) = paged.take_error() {
            return Err(err);
        }
        pieces
    }

    fn xmp(input: &mut impl Input) -> Result<Option<Payload>> {
        tag(input, Tag::XML_PACKET.id())
    }

    fn icc(input: &mut impl Input) -> Result<Option<Payload>> {
        tag(input, Tag::INTER_COLOR_PROFILE.id())
    }
}

/// The magic number of the TIFF file behind `input`: 42, or a raw format's.
fn magic(input: &mut impl Input) -> Result<u16> {
    let mut header = [0u8; 8];
    Ok(if input.read_at(0, &mut header)? {
        Header::parse(&header).map_or(Header::TIFF, |h| h.magic)
    } else {
        Header::TIFF
    })
}

/// Photoshop image resources in IFD0, which the tag table does not list.
const PHOTOSHOP: u16 = 0x8649;

/// Most IFDs [`blocks`] visits: a cap against offset loops.
pub(crate) const MAX_IFDS: usize = 1024;

/// The offsets an IFD pointer entry holds, decoded by its type: LONG and
/// IFD, or SHORT, which some writers use and the model accepts.
fn pointers(entry: &crate::tiff::RawEntry<'_>, order: crate::tiff::ByteOrder) -> Vec<u32> {
    use crate::tiff::Type;

    let Ok(data) = entry.data() else {
        return Vec::new();
    };
    match entry.ty() {
        Some(Type::Short) => {
            let (values, _) = data.as_chunks::<2>();
            values.iter().map(|&v| u32::from(order.u16(v))).collect()
        }
        Some(Type::Long | Type::Ifd) => {
            let (values, _) = data.as_chunks::<4>();
            values.iter().map(|&v| order.u32(v)).collect()
        }
        _ => Vec::new(),
    }
}

/// SubIFDs tag: offsets of further image IFDs (DNG raw data, previews).
const SUB_IFDS: u16 = 0x014A;

/// The metadata blocks of a TIFF file: the XMP, IPTC, Photoshop and ICC tags
/// of every IFD that can hold them (the IFD0 chain, so every page, the Exif
/// IFD and SubIFDs), and the Exif and GPS IFDs.
fn blocks(input: &mut impl Input, len: u64) -> Result<Vec<Block>> {
    use alloc::collections::BTreeSet;

    use crate::tag::Tag;
    use crate::tiff::{Header, Paged, RawIfd, View};

    let paged = Paged::new(input, len);
    let header = Header::parse(&paged.header()?)?;
    let reader = View::paged(&paged, header.byte_order);
    if RawIfd::parse(reader, header.ifd0_offset).is_none() {
        if let Some(err) = paged.take_error() {
            return Err(err);
        }
        return Err(super::malformed(
            u64::from(header.ifd0_offset),
            "IFD0 is out of bounds",
        ));
    }
    let mut blocks = Vec::new();
    // Offsets are recorded when queued, so each is queued once however
    // often it is pointed to. Past MAX_IFDS the inventory would be
    // incomplete, which is an error, not a shorter list.
    let mut queue = alloc::vec![header.ifd0_offset];
    let mut seen = BTreeSet::from([header.ifd0_offset]);
    let mut enqueue = |offset: u32, queue: &mut Vec<u32>| -> Result<()> {
        if seen.contains(&offset) {
            return Ok(());
        }
        if seen.len() >= MAX_IFDS {
            return Err(Error::LimitExceeded(crate::diagnostic::Limit::Ifds));
        }
        seen.insert(offset);
        queue.push(offset);
        Ok(())
    };
    while let Some(offset) = queue.pop() {
        let Some(ifd) = RawIfd::parse(reader, offset) else {
            continue;
        };
        if let Some(next) = ifd.next() {
            enqueue(next, &mut queue)?;
        }
        for entry in ifd.entries() {
            let kind = match entry.tag {
                tag if tag == Tag::XML_PACKET.id() => BlockKind::Xmp,
                tag if tag == Tag::IPTC_NAA.id() => BlockKind::Iptc,
                PHOTOSHOP => BlockKind::Photoshop,
                tag if tag == Tag::INTER_COLOR_PROFILE.id() => BlockKind::Icc,
                tag if tag == Tag::EXIF_IFD_POINTER.id()
                    || tag == Tag::GPS_INFO_IFD_POINTER.id() =>
                {
                    let Some(&start) = pointers(&entry, header.byte_order).first() else {
                        continue;
                    };
                    // The Exif IFD can hold the tags above; the GPS IFD cannot.
                    if tag == Tag::EXIF_IFD_POINTER.id() {
                        enqueue(start, &mut queue)?;
                    }
                    // The IFD's entry table: count, entries, next-IFD offset.
                    if let Some(count) = reader.u16(start) {
                        let start = u64::from(start);
                        let len = 2 + 12 * u64::from(count) + 4;
                        blocks.push(Block {
                            kind: BlockKind::Exif,
                            range: start..start.saturating_add(len),
                        });
                    }
                    continue;
                }
                SUB_IFDS => {
                    for offset in pointers(&entry, header.byte_order) {
                        enqueue(offset, &mut queue)?;
                    }
                    continue;
                }
                _ => continue,
            };
            let (Ok(start), Ok(len)) = (entry.data_offset(), entry.byte_len()) else {
                continue;
            };
            let start = u64::from(start);
            blocks.push(Block {
                kind,
                range: start..start.saturating_add(u64::from(len)),
            });
        }
    }
    if let Some(err) = paged.take_error() {
        return Err(err);
    }
    blocks.sort_by_key(|block| (block.range.start, block.range.end));
    blocks.dedup();
    Ok(blocks)
}

/// Removes the XMP, IPTC and Photoshop tags from every IFD of a TIFF file's
/// model, refusing to remove its Exif.
///
/// The model must hold every copy the inventory found: a model read that
/// stopped at a limit, or holds fewer copies of a tag than were listed,
/// would leave bytes behind that the strip reports as removed (the writer
/// keeps data it does not account for), so it is an error instead.
fn reduce(
    exif: &mut crate::Exif,
    diagnostics: &crate::diagnostic::Diagnostics,
    removed: &[Block],
) -> Result<()> {
    use crate::diagnostic::DiagnosticKind;
    use crate::tag::{Namespace, Tag};

    if removed.iter().any(|block| block.kind == BlockKind::Exif) {
        return Err(Error::Unsupported {
            what: "removing Exif from a TIFF file (its metadata is the file's structure)",
        });
    }
    if let Some(limit) = diagnostics.iter().find_map(|d| match d.kind {
        DiagnosticKind::LimitExceeded(limit) => Some(limit),
        _ => None,
    }) {
        return Err(Error::LimitExceeded(limit));
    }
    for (kind, tag) in [
        (BlockKind::Xmp, Tag::XML_PACKET),
        (BlockKind::Iptc, Tag::IPTC_NAA),
        (BlockKind::Photoshop, Tag::new(Namespace::Main, PHOTOSHOP)),
    ] {
        let listed = removed.iter().filter(|block| block.kind == kind).count();
        if listed == 0 {
            continue;
        }
        let held: usize = exif
            .ifds()
            .iter()
            .map(|ifd| {
                ifd.entries()
                    .iter()
                    .chain(ifd.duplicates())
                    .filter(|entry| entry.tag() == tag)
                    .count()
            })
            .sum();
        if held < listed {
            return Err(Error::Unsupported {
                what: "stripping a TIFF file whose model does not hold every IFD it lists",
            });
        }
        exif.remove(tag);
    }
    Ok(())
}

/// Where the value of a tag in IFD0 of a TIFF file is. `None` if the file
/// has no such tag, or its header or IFD0 cannot be read.
fn tag(input: &mut impl Input, tag: u16) -> Result<Option<Payload>> {
    use crate::tiff::{Header, Paged, RawIfd, View};

    let len = input.len()?.unwrap_or(0);
    let paged = Paged::new(input, len);
    let found = (|| {
        let header = Header::parse(&paged.header().ok()?).ok()?;
        let reader = View::paged(&paged, header.byte_order);
        let entry = RawIfd::parse(reader, header.ifd0_offset)?
            .entries()
            .find(|e| e.tag == tag)?;
        let start = u64::from(entry.data_offset().ok()?);
        let end = start.checked_add(u64::from(entry.byte_len().ok()?))?;
        (end <= len).then_some(Payload::plain(start..end))
    })();
    if let Some(err) = paged.take_error() {
        return Err(err);
    }
    Ok(found)
}
