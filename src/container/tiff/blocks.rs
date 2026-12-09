//! Listing a TIFF file's metadata blocks: the XMP, IPTC, Photoshop and ICC
//! tags of every IFD that can hold them, and the Exif and GPS IFDs, found by
//! walking the raw IFDs from IFD0.

use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use super::{PHOTOSHOP, Tiff, is_exif_or_gps_pointer};
use crate::container::{Block, BlockKind, Input};
use crate::error::{Error, Result};
use crate::tag::Tag;
use crate::tiff::{Header, Paged, RawEntry, RawIfd, Type, View};

/// Most IFDs [`Tiff::metadata_blocks`] visits: a cap against offset loops.
pub(super) const MAX_IFDS: usize = 1024;

/// SubIFDs tag: offsets of further image IFDs (DNG raw data, previews).
const SUB_IFDS: u16 = Tag::SUB_IFDS.id();
/// XMP packet tag.
const XML_PACKET: u16 = Tag::XML_PACKET.id();
/// IPTC-NAA tag.
const IPTC_NAA: u16 = Tag::IPTC_NAA.id();
/// ICC profile tag.
const INTER_COLOR_PROFILE: u16 = Tag::INTER_COLOR_PROFILE.id();
/// Exif IFD pointer tag.
const EXIF_IFD_POINTER: u16 = Tag::EXIF_IFD_POINTER.id();

impl<I: Input> Tiff<'_, I> {
    /// The metadata blocks of the `len`-byte file: the XMP, IPTC, Photoshop
    /// and ICC tags of every IFD that can hold them (the IFD0 chain, so
    /// every page, the Exif IFD and SubIFDs), and the Exif and GPS IFDs.
    pub(super) fn metadata_blocks(&mut self, len: u64) -> Result<Vec<Block>> {
        let mut blocks = Paged::with(self.input, len, |paged| blocks_in(paged, len))?;
        // In file order, each block once: the same block may be listed from
        // several IFDs, with others at the same bytes between (XMP, ICC, XMP),
        // so blocks are sorted by kind too, which makes repeats adjacent.
        blocks.sort_by_key(|block| (block.range.start, block.range.end, block.kind.sort_key()));
        blocks.dedup();
        Ok(blocks)
    }
}

/// The IFDs [`blocks_in`] has still to visit. Offsets are recorded when
/// queued, so each is queued once however often it is pointed to. Past
/// [`MAX_IFDS`] the inventory would be incomplete, which is an error, not a
/// shorter list.
struct IfdQueue {
    /// The offsets still to visit.
    queue: Vec<u32>,
    /// Every offset ever queued.
    seen: BTreeSet<u32>,
    /// The SubIFDs tables read (range and value width).
    tables: BTreeSet<(u32, u32, u8)>,
    /// The total size of the tables read.
    table_bytes: u64,
}

impl IfdQueue {
    /// A queue holding IFD0, at `ifd0`.
    fn new(ifd0: u32) -> Self {
        Self {
            queue: alloc::vec![ifd0],
            seen: BTreeSet::from([ifd0]),
            tables: BTreeSet::new(),
            table_bytes: 0,
        }
    }

    /// The next IFD to visit.
    fn pop(&mut self) -> Option<u32> {
        self.queue.pop()
    }

    /// Queues the IFD at `offset`, unless it was queued before.
    ///
    /// # Errors
    ///
    /// [`Error::LimitExceeded`] past [`MAX_IFDS`].
    fn push(&mut self, offset: u32) -> Result<()> {
        if self.seen.contains(&offset) {
            return Ok(());
        }
        if self.seen.len() >= MAX_IFDS {
            return Err(Error::LimitExceeded(crate::diagnostic::Limit::Ifds));
        }
        self.seen.insert(offset);
        self.queue.push(offset);
        Ok(())
    }

    /// Queues every IFD a SubIFDs `entry` of a `len`-byte file points to.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] for tables that overlap past the file's size, or
    /// one in the file that cannot be read whole, and the errors of
    /// [`IfdQueue::push`].
    fn sub_ifds(&mut self, entry: &RawEntry<'_>, len: u64) -> Result<()> {
        // Read one offset at a time, so memory stays constant however long
        // the table; a table that does not fit in the file is dropped by the
        // model too, so it is skipped.
        if !entry.in_file(len) {
            return Ok(());
        }
        // Each table is read once, however many IFDs share it, and the
        // tables read add up to at most the file: in a well-formed file they
        // do not overlap. Tables that overlap past that make the file
        // malformed, so the work stays bounded by the file's size.
        let (Ok(start), Ok(size)) = (entry.data_offset(), entry.byte_len()) else {
            return Ok(());
        };
        // The same bytes read as SHORT and as LONG offsets are two tables;
        // LONG and IFD read alike.
        let width = match entry.ty() {
            Some(Type::Byte | Type::Undefined) => 1u8,
            Some(Type::Short) => 2,
            Some(Type::Long | Type::Ifd) => 4,
            _ => return Ok(()),
        };
        if !self.tables.insert((start, size, width)) {
            return Ok(());
        }
        self.table_bytes = self.table_bytes.saturating_add(u64::from(size));
        if self.table_bytes > len {
            return Err(Error::malformed(u64::from(start), "SubIFD tables overlap"));
        }
        // The table is in the file, so every offset in it is read; one that
        // cannot be (past 4 GiB, where a TIFF offset cannot reach) is an
        // error, never a shorter list.
        for index in 0..entry.count {
            let Some(offset) = entry.pointer(index) else {
                return Err(Error::malformed(
                    u64::from(start),
                    "SubIFD table cannot be read whole",
                ));
            };
            self.push(offset)?;
        }
        Ok(())
    }
}

/// [`Tiff::metadata_blocks`], over the file read on demand, in the order found. A read
/// that fails ends the walk; [`Paged::with`] then returns its error.
fn blocks_in<'a>(paged: &'a Paged<'a>, len: u64) -> Result<Vec<Block>> {
    let header = Header::parse(&paged.header()?)?;
    let reader = View::paged(paged, header.byte_order);
    if RawIfd::parse(reader, header.ifd0_offset).is_none() {
        return Err(Error::malformed(
            u64::from(header.ifd0_offset),
            "IFD0 is out of bounds",
        ));
    }
    let mut blocks = Vec::new();
    let mut queue = IfdQueue::new(header.ifd0_offset);
    while let Some(offset) = queue.pop() {
        let Some(ifd) = RawIfd::parse(reader, offset) else {
            continue;
        };
        if let Some(next) = ifd.next() {
            queue.push(next)?;
        }
        for entry in ifd.entries() {
            let kind = match entry.tag {
                XML_PACKET => BlockKind::Xmp,
                IPTC_NAA => BlockKind::Iptc,
                PHOTOSHOP => BlockKind::Photoshop,
                INTER_COLOR_PROFILE => BlockKind::Icc,
                tag if is_exif_or_gps_pointer(tag) => {
                    let Some(start) = entry.pointer(0) else {
                        continue;
                    };
                    // The Exif IFD can hold the tags above; the GPS IFD cannot.
                    if tag == EXIF_IFD_POINTER {
                        queue.push(start)?;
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
                    queue.sub_ifds(&entry, len)?;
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
    Ok(blocks)
}
