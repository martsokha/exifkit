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
use crate::container::InputExt;
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::read::ImageDataScan;
use crate::tag::Tag;
use crate::tiff::{Header, Paged, View};
use crate::{ExifReader, ExifWriter};

/// TIFF, including the raw formats built on it (DNG, NEF, CR2, ORF, RW2…).
pub(crate) struct Tiff;

impl Container for Tiff {
    /// The whole file is the TIFF block.
    fn locate(input: &mut impl Input, _: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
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
        // Checked on what the rewrite copies from: the caller's source, or
        // the file itself.
        if let Some(source) = options.source {
            addressable(u64::try_from(source.len()).unwrap_or(u64::MAX))?;
            let header = Header::parse(source.get(..8).unwrap_or_default())?;
            check_own_file(
                View::new(source, header.byte_order),
                header.ifd0_offset,
                exif,
                &options.limits,
            )?;
            return exif
                .tiff_pieces(options, &source, magic)
                .map(Pieces::reading_source);
        }
        let len = input.known_len()?;
        addressable(len)?;
        let paged = Paged::new(input, len);
        let pieces = (|| {
            let header = Header::parse(&paged.header()?)?;
            let view = View::paged(&paged, header.byte_order);
            check_own_file(view, header.ifd0_offset, exif, &options.limits)?;
            exif.tiff_pieces(options, &paged, magic)
        })();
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
    fn remove_blocks(
        input: &mut impl Input,
        listed: &[Block],
        removed: &[Block],
    ) -> Result<Pieces> {
        let len = input.known_len()?;
        addressable(len)?;
        let paged = Paged::new(input, len);
        let pieces = (|| {
            let header = Header::parse(&paged.header()?)?;
            let reader = View::paged(&paged, header.byte_order);
            let (exif, diagnostics) = ExifReader::new().walk(reader, header.ifd0_offset);
            check_links(reader, &exif)?;
            // Where IFD0 itself points for Exif and GPS: the only Exif and
            // GPS IFDs the rewrite keeps where they were.
            let ifd0_pointers = crate::tiff::RawIfd::parse(reader, header.ifd0_offset)
                .into_iter()
                .flat_map(|ifd| ifd.entries())
                .filter(|e| {
                    e.tag == Tag::EXIF_IFD_POINTER.id() || e.tag == Tag::GPS_INFO_IFD_POINTER.id()
                })
                .filter_map(|e| e.pointer(0).map(u64::from))
                .collect();
            let strip = Strip {
                exif,
                listed,
                removed,
                ifd0_pointers,
            };
            strip
                .apply(&diagnostics)?
                .tiff_pieces(&ExifWriter::new(), &paged, header.magic)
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

/// Refuses to rewrite a TIFF file of 4 GiB or more. A TIFF offset cannot
/// reach past 4 GiB, and the rewrite keeps the bytes it does not account
/// for (vendor data a private tag points at) only within that reach, so
/// such a file would lose them.
///
/// # Errors
///
/// [`Error::Unsupported`] for a file of `len` bytes over that.
fn addressable(len: u64) -> Result<()> {
    if len > u64::from(u32::MAX) {
        return Err(Error::Unsupported {
            what: "rewriting a TIFF file of 4 GiB or more",
        });
    }
    Ok(())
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
        return Err(Error::malformed(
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
                    let Some(start) = entry.pointer(0) else {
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
                    if !entry.in_file(len) {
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
                        Some(crate::tiff::Type::Byte | crate::tiff::Type::Undefined) => 1u8,
                        Some(crate::tiff::Type::Short) => 2,
                        Some(crate::tiff::Type::Long | crate::tiff::Type::Ifd) => 4,
                        _ => continue,
                    };
                    if !tables.insert((start, size, width)) {
                        continue;
                    }
                    table_bytes = table_bytes.saturating_add(u64::from(size));
                    if table_bytes > len {
                        return Err(Error::malformed(u64::from(start), "SubIFD tables overlap"));
                    }
                    // The table is in the file, so every offset in it is
                    // read; one that cannot be (past 4 GiB, where a TIFF
                    // offset cannot reach) is an error, never a shorter list.
                    for index in 0..entry.count {
                        let Some(offset) = entry.pointer(index) else {
                            if let Some(err) = paged.take_error() {
                                return Err(err);
                            }
                            return Err(Error::malformed(
                                u64::from(start),
                                "SubIFD table cannot be read whole",
                            ));
                        };
                        enqueue(offset, &mut queue)?;
                    }
                    continue;
                }
                _ => continue,
            };
            // A value outside the file is not there; the model drops it too.
            let (Ok(start), Ok(size)) = (entry.data_offset(), entry.byte_len()) else {
                continue;
            };
            if !entry.in_file(len) {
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
    // In file order, each block once: the same block may be listed from
    // several IFDs, with others at the same bytes between (XMP, ICC, XMP),
    // so blocks are sorted by kind too, which makes repeats adjacent.
    blocks.sort_by_key(|block| (block.range.start, block.range.end, block.kind.sort_key()));
    blocks.dedup();
    Ok(blocks)
}

/// The tags a TIFF file's blocks are, other than its Exif.
const BLOCK_TAGS: [Tag; 4] = [
    Tag::XML_PACKET,
    Tag::IPTC_NAA,
    Tag::new(crate::tag::Namespace::Main, PHOTOSHOP),
    Tag::INTER_COLOR_PROFILE,
];

impl BlockKind {
    /// The tag a TIFF file's block of this kind is, other than its Exif.
    const fn tiff_tag(self) -> Option<Tag> {
        match self {
            Self::Xmp => Some(BLOCK_TAGS[0]),
            Self::Iptc => Some(BLOCK_TAGS[1]),
            Self::Photoshop => Some(BLOCK_TAGS[2]),
            Self::Icc => Some(BLOCK_TAGS[3]),
            _ => None,
        }
    }
}

/// Makes sure `exif` was read from the file it is written into: the rewrite
/// copies the image data by the model's strip and tile offsets, so a model
/// read from another file (or built from scratch) would fill the image with
/// unrelated bytes.
///
/// Checked against the raw IFDs, so the options the model was read with
/// (thumbnail extraction, limits) do not matter: IFD0 must sit at the file's
/// IFD0 offset with the same image data references, and every other IFD of
/// the model that holds references must find each one, equal, in the file's
/// IFD at the same offset (a thumbnail the reader extracted is no longer a
/// reference in the model).
///
/// A reference array is read only within `limits`' metadata budget, as the
/// reader reads it: a model cannot hold a larger one.
///
/// # Errors
///
/// [`Error::Unsupported`] if it was not, or
/// [`Error::LimitExceeded`] for a reference array past the budget.
fn check_own_file(view: View<'_>, ifd0: u32, exif: &Exif, limits: &crate::Limits) -> Result<()> {
    use crate::diagnostic::Limit;
    use crate::ifd::{Ifd, IfdKind};
    use crate::tag::Namespace;
    use crate::tiff::RawIfd;
    use crate::value::Value;

    // The file's references in the IFD at `offset`, sorted by tag; the first
    // of a repeated tag, as the reader keeps it. `None` if there is no IFD.
    let file_refs = |offset: u32| -> Result<Option<Vec<(u16, Value)>>> {
        let Some(raw) = RawIfd::parse(view, offset) else {
            return Ok(None);
        };
        let mut refs: Vec<(u16, Value)> = Vec::new();
        for entry in raw.entries() {
            if !Tag::new(Namespace::Main, entry.tag).is_data_reference()
                || refs.iter().any(|(tag, _)| *tag == entry.tag)
            {
                continue;
            }
            if entry
                .byte_len()
                .is_ok_and(|len| usize::try_from(len).unwrap_or(usize::MAX) > limits.max_metadata)
            {
                return Err(Error::LimitExceeded(Limit::Metadata));
            }
            if let (Some(ty), Ok(data)) = (entry.ty(), entry.data()) {
                refs.push((entry.tag, Value::decode(ty, &data, view.byte_order())));
            }
        }
        refs.sort_by_key(|(tag, _)| *tag);
        Ok(Some(refs))
    };
    let model_refs = |ifd: &Ifd| -> Vec<(u16, Value)> {
        ifd.entries()
            .iter()
            .filter(|e| e.tag().is_data_reference())
            .map(|e| (e.tag().id(), e.value().clone()))
            .collect()
    };
    let primary = match exif.ifd(IfdKind::Primary) {
        Some(ifd) if ifd.offset() == Some(ifd0) => {
            file_refs(ifd0)?.is_some_and(|theirs| theirs == model_refs(ifd))
        }
        _ => false,
    };
    let mut others = true;
    for ifd in exif.ifds() {
        let mine = model_refs(ifd);
        if mine.is_empty() {
            continue;
        }
        let theirs = match ifd.offset() {
            Some(offset) => file_refs(offset)?,
            None => None,
        };
        if !theirs.is_some_and(|theirs| mine.iter().all(|m| theirs.contains(m))) {
            others = false;
            break;
        }
    }
    if primary && others {
        Ok(())
    } else {
        Err(Error::Unsupported {
            what: "writing into a TIFF file metadata not read from it (read the file and \
                   `Exif::merge` the metadata into its own)",
        })
    }
}

/// Makes sure the file has no link the model drops, which the rewrite would
/// lose without a block to report: the rewrite puts the Exif and GPS
/// pointers in IFD0 only, and gives an IFD outside the IFD0 chain no next
/// IFD. Read from the file, IFD by IFD, since the model keeps neither.
///
/// # Errors
///
/// [`Error::Unsupported`] for an Exif or GPS pointer outside IFD0 (shared
/// with IFD0's or not), or an IFD that a SubIFD, Exif, GPS or Interop IFD
/// chains to.
fn check_links(view: View<'_>, exif: &Exif) -> Result<()> {
    use crate::ifd::IfdKind;
    use crate::tiff::RawIfd;

    for ifd in exif.ifds() {
        let Some(raw) = ifd.offset().and_then(|offset| RawIfd::parse(view, offset)) else {
            continue;
        };
        if ifd.kind() != IfdKind::Primary
            && raw.entries().any(|e| {
                e.tag == Tag::EXIF_IFD_POINTER.id() || e.tag == Tag::GPS_INFO_IFD_POINTER.id()
            })
        {
            return Err(Error::Unsupported {
                what: "stripping a TIFF file with an Exif or GPS pointer outside IFD0",
            });
        }
        let in_chain = matches!(
            ifd.kind(),
            IfdKind::Primary | IfdKind::Thumbnail | IfdKind::Chain(_)
        );
        if !in_chain
            && raw
                .next()
                .is_some_and(|next| RawIfd::parse(view, next).is_some())
        {
            return Err(Error::Unsupported {
                what: "stripping a TIFF file with an IFD chained after a SubIFD, Exif, GPS or Interop IFD",
            });
        }
    }
    Ok(())
}

/// Makes sure the model read every IFD of the file, so a rewrite from it
/// loses none, whatever blocks it holds. A read that stopped at a limit
/// missed the IFDs past it ([`Error::LimitExceeded`]); one that dropped an
/// IFD (too corrupt to read, or a second Exif or GPS IFD) lost it, and one
/// that reached an IFD twice (a SubIFD two IFDs share, or a loop) keeps
/// only one way to it ([`Error::Unsupported`]).
fn holds_the_whole_file(diagnostics: &crate::diagnostic::Diagnostics) -> Result<()> {
    use crate::diagnostic::DiagnosticKind;

    for diagnostic in diagnostics {
        match diagnostic.kind {
            DiagnosticKind::LimitExceeded(limit) => return Err(Error::LimitExceeded(limit)),
            DiagnosticKind::CorruptIfd | DiagnosticKind::DuplicateIfd | DiagnosticKind::Cycle => {
                return Err(Error::Unsupported {
                    what: "stripping a TIFF file with an IFD the rewrite would drop",
                });
            }
            _ => {}
        }
    }
    Ok(())
}

/// A strip of a TIFF file: the model it is rewritten from, the blocks the
/// inventory listed, and those the strip removes (a subsequence of them, in
/// file order). The file is rewritten from the model, so the strip holds
/// only if the model removes exactly the removed blocks and keeps every
/// other one.
struct Strip<'a> {
    exif: crate::Exif,
    listed: &'a [Block],
    removed: &'a [Block],
    /// Where IFD0 points for its Exif and GPS IFDs, read from the file.
    ifd0_pointers: alloc::collections::BTreeSet<u64>,
}

impl Strip<'_> {
    /// The model without the removed blocks, ready to write.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] if the strip would remove the file's Exif, or
    /// cannot hold: a block it removes or keeps the model does not hold, or
    /// two different kept copies of a tag in one IFD;
    /// [`Error::LimitExceeded`] if the model's read stopped at a limit.
    fn apply(mut self, diagnostics: &crate::diagnostic::Diagnostics) -> Result<crate::Exif> {
        if self
            .removed
            .iter()
            .any(|block| block.kind == BlockKind::Exif)
        {
            return Err(Error::Unsupported {
                what: "removing Exif from a TIFF file (its metadata is the file's structure)",
            });
        }
        holds_the_whole_file(diagnostics)?;
        self.remove_blocks()?;
        self.keep_one_copy()?;
        self.check_kept()?;
        self.check_writable()?;
        Ok(self.exif)
    }

    /// Makes sure the rewrite keeps every entry that is not a removed
    /// block. The writer cannot write an entry of an unknown type (its size
    /// is unknown), and keeps one copy of a repeated tag: such an entry
    /// would vanish while the strip reports only the blocks it removed, so
    /// it is an error. A repeated copy with the same value loses nothing.
    /// A data reference pointing outside the file is dropped too, but its
    /// data was never there.
    fn check_writable(&self) -> Result<()> {
        use crate::value::{FromValue, Value};

        // An extracted thumbnail's references are no entries: the model
        // keeps the thumbnail, and the offset it was read from.
        let extracted = |tag: Tag| match tag {
            Tag::JPEG_INTERCHANGE_FORMAT => self.exif.layout.as_ref()?.thumbnail,
            Tag::JPEG_INTERCHANGE_FORMAT_LENGTH => u32::try_from(self.exif.thumbnail()?.len()).ok(),
            _ => None,
        };
        for ifd in self.exif.ifds() {
            let unknown = ifd
                .entries()
                .iter()
                .any(|e| matches!(e.value(), Value::Unknown { .. }));
            let lost_copy = ifd
                .duplicates()
                .iter()
                .any(|copy| match ifd.entry(copy.tag()) {
                    Some(kept) => kept.value() != copy.value(),
                    None => extracted(copy.tag())
                        .is_none_or(|kept| u32::from_value(copy.value()).ok() != Some(kept)),
                });
            if unknown || lost_copy {
                return Err(Error::Unsupported {
                    what: "stripping a TIFF file with an entry the rewrite cannot keep (of an unknown type, or a repeated tag)",
                });
            }
        }
        Ok(())
    }

    /// Removes the entries behind the removed blocks, and only those:
    /// another page's copy of the same tag stays. Each block must match an
    /// entry the model holds, or its bytes would be left behind (the writer
    /// keeps data it does not account for) while reported as removed.
    fn remove_blocks(&mut self) -> Result<()> {
        for block in self.removed {
            let Some(tag) = block.kind.tiff_tag() else {
                continue;
            };
            if !self.remove_entries(tag, &block.range) {
                return Err(Error::Unsupported {
                    what: "stripping a TIFF file whose model does not hold every block it lists",
                });
            }
        }
        Ok(())
    }

    /// Removes the entries for `tag` whose value sat exactly in `range` of
    /// the file, as the walker recorded it: every entry with that range
    /// goes, since the block is their shared bytes; one that only starts
    /// there stays. Returns whether any was found.
    fn remove_entries(&mut self, tag: Tag, range: &core::ops::Range<u64>) -> bool {
        let mut found = false;
        for ifd in &mut self.exif.ifds {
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

    /// Makes sure every copy the strip keeps survives the rewrite. A TIFF
    /// IFD holds each tag once, and the writer drops the copies after the
    /// first: where the first copy was removed, the next one takes its
    /// place. A copy left over with the same bytes as the one kept loses
    /// nothing; one with other bytes (a malformed file) would vanish while
    /// being reported as kept, so it is an error.
    fn keep_one_copy(&mut self) -> Result<()> {
        for ifd in &mut self.exif.ifds {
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

    /// Makes sure the model holds every listed block the strip keeps. A
    /// kept block the model does not hold (in an IFD it dropped, or of a
    /// type the writer cannot write) would vanish while being reported as
    /// kept: that is an error. A kept Exif block is an Exif or GPS IFD the
    /// model holds at that offset, which IFD0 points to (the model gives an
    /// Exif IFD found elsewhere IFD0 as parent, so the rewrite would move
    /// it); any other is an entry with exactly that range.
    fn check_kept(&self) -> Result<()> {
        use alloc::collections::BTreeSet;

        use crate::ifd::IfdKind;
        use crate::value::Value;

        let held: BTreeSet<(u16, u64, u64)> = self
            .exif
            .ifds()
            .iter()
            .flat_map(|ifd| ifd.entries())
            .filter(|e| !matches!(e.value(), Value::Unknown { .. }))
            .filter_map(|e| Some((e.tag().id(), e.at.as_ref()?.start, e.at.as_ref()?.end)))
            .collect();
        let ifds: BTreeSet<u64> = self
            .exif
            .ifds()
            .iter()
            .filter(|ifd| matches!(ifd.kind(), IfdKind::Exif | IfdKind::Gps))
            .filter_map(|ifd| ifd.offset().map(u64::from))
            .collect();
        let mut removed = self.removed.iter().peekable();
        for block in self.listed {
            if removed.next_if(|r| *r == block).is_some() {
                continue;
            }
            let (start, end) = (block.range.start, block.range.end);
            let kept = match (block.kind, block.kind.tiff_tag()) {
                (BlockKind::Exif, _) => {
                    ifds.contains(&start) && self.ifd0_pointers.contains(&start)
                }
                (_, Some(tag)) => held.contains(&(tag.id(), start, end)),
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
}

/// Where the value of a tag in IFD0 of a TIFF file is. `None` if the file
/// has no such tag, or its header or IFD0 is malformed; an I/O error fails.
fn tag(input: &mut impl Input, tag: u16) -> Result<Option<Payload>> {
    use crate::tiff::{Header, Paged, RawIfd, View};

    let len = input.known_len()?;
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
