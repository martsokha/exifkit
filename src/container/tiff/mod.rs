//! TIFF and TIFF-based raw files: the file is the TIFF structure the Exif
//! data lives in, so the Exif data is not a block but most of the tags.
//!
//! Reading, writing and stripping go through the model: the IFDs and values
//! are read on demand through a page cache ([`Paged`]), and the image data
//! (strips and tiles) is copied through by range, never held.

use alloc::vec::Vec;

use super::dispatch::Container;
use super::extras::payload::Payload;
use super::{Block, BlockKind, Format, Input, Located, Pieces};
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::exif::Exif;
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
    /// copied through. A caller's source replaces it, image data included:
    /// the pieces then copy from that source, not from the file.
    fn write(exif: &Exif, input: &mut impl Input, options: &ExifWriter<'_>) -> Result<Pieces> {
        let magic = magic(input)?;
        if let Some(source) = options.source {
            return exif
                .tiff_pieces(options, &source, magic)
                .map(Pieces::reading_source);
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

    /// The entries behind the removed blocks (XMP, IPTC, Photoshop, ICC) are
    /// removed from the model, and the file is rewritten as [`Tiff::write`]
    /// does.
    fn strip(input: &mut impl Input, listed: &[Block], removed: &[Block]) -> Result<Pieces> {
        let len = input.known_len()?;
        let paged = Paged::new(input, len);
        let pieces = (|| {
            let header = Header::parse(&paged.header()?)?;
            let reader = View::paged(&paged, header.byte_order);
            let (mut exif, diagnostics) = ExifReader::new().walk(reader, header.ifd0_offset);
            reduce(&mut exif, &diagnostics, removed)?;
            keeps_every_block(&exif, listed, removed)?;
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

/// The offset at `index` of an IFD pointer entry, decoded by its type:
/// LONG and IFD, or SHORT, which some writers use and the model accepts.
/// Read on its own from the view, so a long table is never held. `None` for
/// another type, or an offset past the end.
fn pointer(entry: &crate::tiff::RawEntry<'_>, reader: View<'_>, index: u32) -> Option<u32> {
    use crate::tiff::Type;

    let start = entry.data_offset().ok()?;
    match entry.ty()? {
        Type::Short => reader
            .u16(start.checked_add(index.checked_mul(2)?)?)
            .map(u32::from),
        Type::Long | Type::Ifd => reader.u32(start.checked_add(index.checked_mul(4)?)?),
        _ => None,
    }
}

/// Whether an entry's value lies inside the `len`-byte file.
fn in_file(entry: &crate::tiff::RawEntry<'_>, len: u64) -> bool {
    let (Ok(start), Ok(size)) = (entry.data_offset(), entry.byte_len()) else {
        return false;
    };
    u64::from(start).saturating_add(u64::from(size)) <= len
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
    // The SubIFDs tables read (range and value width), and their total size.
    let mut tables = BTreeSet::new();
    let mut table_bytes = 0u64;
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
                    let Some(start) = pointer(&entry, reader, 0) else {
                        continue;
                    };
                    // The Exif IFD can hold the tags above; the GPS IFD cannot.
                    if tag == Tag::EXIF_IFD_POINTER.id() {
                        enqueue(start, &mut queue)?;
                    }
                    // The IFD's entry table: count, entries, next-IFD offset,
                    // as far as the file goes (the model reads the entries
                    // that fit).
                    if let Some(count) = reader.u16(start) {
                        let start = u64::from(start);
                        let size = 2 + 12 * u64::from(count) + 4;
                        blocks.push(Block {
                            kind: BlockKind::Exif,
                            range: start..start.saturating_add(size).min(len),
                        });
                    }
                    continue;
                }
                SUB_IFDS => {
                    // Read one offset at a time, so memory stays constant
                    // however long the table; a table that does not fit in
                    // the file is dropped by the model too, so it is skipped.
                    if !in_file(&entry, len) {
                        continue;
                    }
                    // Each table is read once, however many IFDs share it,
                    // and the tables read add up to at most the file: in a
                    // well-formed file they do not overlap. Tables that
                    // overlap past that make the file malformed, so the
                    // work stays bounded by the file's size.
                    let (Ok(start), Ok(size)) = (entry.data_offset(), entry.byte_len()) else {
                        continue;
                    };
                    // The same bytes read as SHORT and as LONG offsets are
                    // two tables; LONG and IFD read alike.
                    let width = match entry.ty() {
                        Some(crate::tiff::Type::Short) => 2u8,
                        Some(crate::tiff::Type::Long | crate::tiff::Type::Ifd) => 4,
                        _ => continue,
                    };
                    if !tables.insert((start, size, width)) {
                        continue;
                    }
                    table_bytes = table_bytes.saturating_add(u64::from(size));
                    if table_bytes > len {
                        return Err(super::malformed(u64::from(start), "SubIFD tables overlap"));
                    }
                    for index in 0..entry.count {
                        if let Some(offset) = pointer(&entry, reader, index) {
                            enqueue(offset, &mut queue)?;
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            // A value outside the file is not there; the model drops it too.
            let (Ok(start), Ok(size)) = (entry.data_offset(), entry.byte_len()) else {
                continue;
            };
            if !in_file(&entry, len) {
                continue;
            }
            let start = u64::from(start);
            blocks.push(Block {
                kind,
                range: start..start.saturating_add(u64::from(size)),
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

/// Removes from a TIFF file's model the entries behind the `removed`
/// blocks, and only those: another page's copy of the same tag stays.
/// Refuses to remove its Exif.
///
/// Each block must match an entry the model holds. A model read that
/// stopped at a limit, or misses an IFD the inventory listed, would leave
/// bytes behind that the strip reports as removed (the writer keeps data it
/// does not account for), so it is an error instead.
fn reduce(
    exif: &mut crate::Exif,
    diagnostics: &crate::diagnostic::Diagnostics,
    removed: &[Block],
) -> Result<()> {
    use crate::diagnostic::DiagnosticKind;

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
    for block in removed {
        let tag = match block.kind {
            BlockKind::Xmp => BLOCK_TAGS[0],
            BlockKind::Iptc => BLOCK_TAGS[1],
            BlockKind::Photoshop => BLOCK_TAGS[2],
            BlockKind::Icc => BLOCK_TAGS[3],
            // The inventory lists nothing else in a TIFF file.
            _ => continue,
        };
        if !remove_entry(exif, tag, &block.range) {
            return Err(Error::Unsupported {
                what: "stripping a TIFF file whose model does not hold every block it lists",
            });
        }
    }
    keep_one_copy(exif)
}

/// Makes sure the rewrite keeps every listed block the strip keeps. The
/// file is rewritten from the model, so a kept block the model does not
/// hold (in an IFD it dropped, or of a type the writer cannot write) would
/// vanish while being reported as kept: that is an error. A kept Exif
/// block is an Exif or GPS IFD the model holds at that offset; any other
/// is an entry with exactly that range.
fn keeps_every_block(exif: &crate::Exif, listed: &[Block], removed: &[Block]) -> Result<()> {
    use alloc::collections::BTreeSet;

    use crate::ifd::IfdKind;
    use crate::value::Value;

    let held: BTreeSet<(u16, u64, u64)> = exif
        .ifds()
        .iter()
        .flat_map(|ifd| ifd.entries())
        .filter(|e| !matches!(e.value(), Value::Unknown { .. }))
        .filter_map(|e| Some((e.tag().id(), e.at.as_ref()?.start, e.at.as_ref()?.end)))
        .collect();
    let ifds: BTreeSet<u64> = exif
        .ifds()
        .iter()
        .filter(|ifd| matches!(ifd.kind(), IfdKind::Exif | IfdKind::Gps))
        .filter_map(|ifd| ifd.offset().map(u64::from))
        .collect();
    // `removed` is a subsequence of `listed`, both in file order.
    let mut removed = removed.iter().peekable();
    for block in listed {
        if removed.next_if(|r| *r == block).is_some() {
            continue;
        }
        let (start, end) = (block.range.start, block.range.end);
        let kept = match block.kind {
            BlockKind::Exif => ifds.contains(&start),
            BlockKind::Xmp => held.contains(&(BLOCK_TAGS[0].id(), start, end)),
            BlockKind::Iptc => held.contains(&(BLOCK_TAGS[1].id(), start, end)),
            BlockKind::Photoshop => held.contains(&(BLOCK_TAGS[2].id(), start, end)),
            BlockKind::Icc => held.contains(&(BLOCK_TAGS[3].id(), start, end)),
            _ => true,
        };
        if !kept {
            return Err(Error::Unsupported {
                what: "stripping a TIFF file whose model does not hold every block it keeps",
            });
        }
    }
    Ok(())
}

/// The tags a TIFF file's blocks are, other than its Exif.
const BLOCK_TAGS: [Tag; 4] = [
    Tag::XML_PACKET,
    Tag::IPTC_NAA,
    Tag::new(crate::tag::Namespace::Main, PHOTOSHOP),
    Tag::INTER_COLOR_PROFILE,
];

/// Makes sure every block a strip keeps survives the rewrite. A TIFF IFD
/// holds each tag once, and the writer drops the copies after the first:
/// where the first copy was removed, the next one takes its place. A copy
/// left over with the same bytes as the one kept loses nothing; one with
/// other bytes (a malformed file) would vanish while being reported as
/// kept, so it is an error.
fn keep_one_copy(exif: &mut crate::Exif) -> Result<()> {
    for ifd in &mut exif.ifds {
        for tag in BLOCK_TAGS {
            if ifd.entry(tag).is_none()
                && let Some(index) = ifd.duplicates.iter().position(|e| e.tag() == tag)
            {
                let entry = ifd.duplicates.remove(index);
                let at = ifd
                    .entries
                    .binary_search_by_key(&tag, |e| e.tag())
                    .unwrap_or_else(|at| at);
                ifd.entries.insert(at, entry);
            }
            let kept = ifd.entry(tag).and_then(|e| e.at.clone());
            if ifd
                .duplicates
                .iter()
                .any(|e| e.tag() == tag && e.at != kept)
            {
                return Err(Error::Unsupported {
                    what: "stripping a TIFF IFD that keeps two different copies of a tag",
                });
            }
        }
    }
    Ok(())
}

/// Removes the entries for `tag` whose value sat exactly in `range` of the
/// file, as the walker recorded it: every entry with that range goes, since
/// the block is their shared bytes; one that only starts there stays.
/// Returns whether any was found.
fn remove_entry(exif: &mut crate::Exif, tag: Tag, range: &core::ops::Range<u64>) -> bool {
    let mut found = false;
    for ifd in &mut exif.ifds {
        for list in [&mut ifd.entries, &mut ifd.duplicates] {
            list.retain(|e| {
                let matches = e.tag() == tag && e.at.as_ref() == Some(range);
                found |= matches;
                !matches
            });
        }
    }
    found
}

/// Where the value of a tag in IFD0 of a TIFF file is. `None` if the file
/// has no such tag, or its header or IFD0 is malformed; an I/O error fails.
fn tag(input: &mut impl Input, tag: u16) -> Result<Option<Payload>> {
    use crate::tiff::{Header, Paged, RawIfd, View};

    let len = input.len()?.unwrap_or(0);
    let paged = Paged::new(input, len);
    let header = match paged.header() {
        Ok(header) => header,
        Err(Error::InvalidHeader) => return Ok(None),
        Err(err) => return Err(err),
    };
    let found = (|| {
        let header = Header::parse(&header).ok()?;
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

#[cfg(test)]
mod tests;
