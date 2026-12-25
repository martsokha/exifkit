//! Stripping a TIFF file's metadata blocks: the model, read from the file,
//! loses the entries behind the removed blocks and is written back, once
//! checked to lose nothing else.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::ops::Range;

use crate::ExifReader;
use crate::container::{Block, BlockKind};
use crate::diagnostic::{DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::ifd::{Ifd, IfdKind};
use crate::ranges::{any_overlap, widen};
use crate::tag::Tag;
use crate::tiff::{Header, RawIfd, View};
use crate::value::{FromValue, Value};

/// The model of the TIFF file `reader` reads, with `header`, without the
/// `removed` blocks of those `listed`, ready to write.
///
/// # Errors
///
/// As [`Diagnostics::check_whole_read`], [`check_links`] and [`Strip::apply`].
pub(super) fn stripped(
    reader: View<'_>,
    header: Header,
    listed: &[Block],
    removed: &[Block],
) -> Result<Exif> {
    let (exif, diagnostics) = ExifReader::new().walk(reader, header.ifd0_offset);
    // First: a read that stopped at a limit is refused whatever else holds,
    // and one that did not has read every pointer's values within the
    // limits, which bounds what `check_links` reads of them again.
    diagnostics.check_whole_read()?;
    check_links(reader, &exif)?;
    let strip = Strip {
        maker_raw: exif.is_maker_raw(reader, header),
        exif,
        listed,
        removed,
        dropped: diagnostics.ifds_with_dropped_values(),
        freed: Vec::new(),
    };
    strip.apply()
}

/// The tags a TIFF file's blocks are, other than its Exif.
const BLOCK_TAGS: [Tag; 4] = [
    Tag::XML_PACKET,
    Tag::IPTC_NAA,
    Tag::PHOTOSHOP,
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

/// Makes sure the file has no link the model drops, which the rewrite would
/// lose without a block to report: the rewrite writes an Exif or GPS
/// pointer only in the IFD that owns the Exif or GPS IFD (IFD0, a page or
/// a SubIFD), an Interop pointer only in that set's Exif IFD, each only to
/// the IFD the model holds there, and gives an IFD outside the IFD0 chain
/// no next IFD. Read from the file, IFD by IFD, since the model keeps
/// neither.
///
/// # Errors
///
/// [`Error::Unsupported`] for an Exif, GPS or Interop pointer to an IFD the
/// model holds, in another IFD than that one (a GPS pointer in an Exif IFD,
/// say) or to another IFD than the model's there (one another image's set
/// holds, shared with it), one with a further offset to an IFD (only the
/// first is read), or an IFD that a SubIFD, Exif, GPS or Interop IFD chains
/// to. A pointer to no IFD the model holds (out of bounds) is dropped,
/// losing nothing, and so is one whose value runs past the end of the file,
/// which the reader rejected without following it.
fn check_links(view: View<'_>, exif: &Exif) -> Result<()> {
    let held: BTreeMap<u32, IfdKind> = exif
        .ifds()
        .iter()
        .filter_map(|ifd| Some((ifd.offset()?, ifd.kind())))
        .collect();
    for ifd in exif.ifds() {
        let Some(raw) = ifd.offset().and_then(|offset| RawIfd::parse(view, offset)) else {
            continue;
        };
        let owner = ifd.kind().owner();
        // A pointer that reaches no IFD the model holds leads nowhere, so
        // the rewrite drops nothing with it. A tag is one in the IFD's own
        // namespace, as the reader takes it: 0xA005 in a GPS IFD is GPS
        // data, not an Interop pointer.
        let lost = raw.entries().any(|e| {
            let target = match Tag::new(ifd.namespace(), e.tag) {
                Tag::EXIF_IFD_POINTER => IfdKind::Exif(owner),
                Tag::GPS_INFO_IFD_POINTER => IfdKind::Gps(owner),
                Tag::INTEROPERABILITY_IFD_POINTER => IfdKind::Interop(owner),
                _ => return false,
            };
            // Only a pointer the reader read: one whose whole value is in
            // the file, as the reader tests it. It dropped any other as
            // broken, without following it, and so does the rewrite: an IFD
            // only such a pointer reaches was never read, so nothing is
            // lost. Every value scanned below is then one the read decoded
            // and charged, which bounds the scan whatever the file holds.
            if !e.span().is_ok_and(|span| view.contains(&span)) {
                return false;
            }
            let first = e.pointer(0);
            let moved = first.and_then(|at| held.get(&at)).is_some_and(|&reached| {
                reached != target || target.default_parent() != Some(ifd.kind())
            });
            // Only the first offset is read and written back: another that
            // reaches an IFD, as the reader would take one (past the header,
            // in bounds), would lose it.
            let dropped = (1..e.count).map_while(|i| e.pointer(i)).any(|at| {
                Some(at) != first && at >= Header::LEN as u32 && RawIfd::parse(view, at).is_some()
            });
            moved || dropped
        });
        if lost {
            return Err(Error::Unsupported {
                what: "stripping a TIFF file with an Exif, GPS or Interop pointer the rewrite would move or drop",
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

impl Diagnostics {
    /// Makes sure the read these diagnostics come from holds every IFD of
    /// the file, so a rewrite from its model loses none, whatever blocks it
    /// holds. A read that stopped at a limit missed the IFDs past it
    /// ([`Error::LimitExceeded`]); one that dropped an IFD (too corrupt to
    /// read, or a second Exif or GPS IFD in one set) lost it, and one that
    /// reached an IFD twice (a SubIFD two IFDs share, or a loop) keeps only
    /// one way to it ([`Error::Unsupported`]).
    fn check_whole_read(&self) -> Result<()> {
        for diagnostic in self {
            match diagnostic.kind {
                DiagnosticKind::LimitExceeded(limit) => return Err(Error::LimitExceeded(limit)),
                DiagnosticKind::CorruptIfd
                | DiagnosticKind::DuplicateIfd
                | DiagnosticKind::Cycle => {
                    return Err(Error::Unsupported {
                        what: "stripping a TIFF file with an IFD the rewrite would drop",
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The IFDs the read dropped a value of: out of bounds, or too large.
    fn ifds_with_dropped_values(&self) -> BTreeSet<IfdKind> {
        self.iter()
            .filter(|d| {
                matches!(
                    d.kind,
                    DiagnosticKind::OutOfBounds | DiagnosticKind::ValueTooLarge
                )
            })
            .filter_map(|d| d.ifd)
            .collect()
    }
}

/// The error for a strip whose model does not hold every block the
/// inventory lists: the rewrite would leave a removed one's bytes, or lose
/// a kept one.
const fn model_lacks_a_block() -> Error {
    Error::Unsupported {
        what: "stripping a TIFF file whose model does not hold every block it lists",
    }
}

/// A strip of a TIFF file: the model it is rewritten from, the blocks the
/// inventory listed, and those the strip removes (a subsequence of them, in
/// file order). The file is rewritten from the model, so the strip holds
/// only if the model removes exactly the removed blocks and keeps every
/// other one.
struct Strip<'a> {
    exif: Exif,
    listed: &'a [Block],
    removed: &'a [Block],
    /// Whether the file is a camera maker's raw format.
    maker_raw: bool,
    /// The IFDs the read dropped a value of (out of bounds, or too large):
    /// what of it is in the file the model does not account for, so the
    /// rewrite would keep it.
    dropped: BTreeSet<IfdKind>,
    /// Where the values of the IFDs removed sat.
    freed: Vec<Range<u64>>,
}

impl Strip<'_> {
    /// The model without the removed blocks, ready to write.
    ///
    /// # Errors
    ///
    /// As [`Strip::remove_ifds`], and [`Error::Unsupported`] if the strip
    /// cannot hold: a block it removes or keeps the model does not hold, or
    /// two different kept copies of a tag in one IFD.
    fn apply(mut self) -> Result<Exif> {
        self.remove_blocks()?;
        self.remove_ifds()?;
        self.check_shared_data()?;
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
        // An extracted thumbnail's references are no entries: the model
        // keeps the thumbnail, and the offset it was read from.
        let extracted = |kind: IfdKind, tag: Tag| {
            if !self.exif.is_managed_thumbnail(kind, tag) {
                return None;
            }
            if tag == Tag::JPEG_INTERCHANGE_FORMAT {
                self.exif.layout.as_ref()?.thumbnail
            } else {
                u32::try_from(self.exif.thumbnail()?.len()).ok()
            }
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
                    None => extracted(ifd.kind(), copy.tag())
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

    /// Removes the entries behind the removed blocks, and only those, in
    /// one pass over the model: an entry goes if its tag and the range its
    /// value sat in, as the walker recorded it, are a removed block's. Every
    /// entry with that range goes, since the block is their shared bytes;
    /// one that only starts there, or another page's copy of the same tag,
    /// stays. Each block must match an entry the model holds, or its bytes
    /// would be left behind (the writer keeps data it does not account for)
    /// while reported as removed.
    fn remove_blocks(&mut self) -> Result<()> {
        // Each removed block's tag and range, and whether an entry matched.
        let mut matched: BTreeMap<(Tag, u64, u64), bool> = self
            .removed
            .iter()
            .filter_map(|block| {
                let tag = block.kind.tiff_tag()?;
                Some(((tag, block.range.start, block.range.end), false))
            })
            .collect();
        for ifd in &mut self.exif.ifds {
            for list in [&mut ifd.entries, &mut ifd.duplicates] {
                list.retain(|e| {
                    let key = e.at.as_ref().map(|at| (e.tag(), at.start, at.end));
                    match key.and_then(|key| matched.get_mut(&key)) {
                        Some(found) => {
                            *found = true;
                            false
                        }
                        None => true,
                    }
                });
            }
        }
        if matched.values().all(|&found| found) {
            Ok(())
        } else {
            Err(model_lacks_a_block())
        }
    }

    /// Removes the Exif and GPS IFDs that are removed Exif blocks, an Exif
    /// IFD with its Interop IFD: the writer writes no pointer to an IFD the
    /// model does not hold. Entries in them that are removed blocks are gone
    /// already ([`Strip::remove_blocks`]). A MakerNote's origin stays: the
    /// writer frees its bytes by it, and writes no MakerNote without the
    /// IFD.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for the Exif IFD of a camera maker's raw file,
    /// whose image can need its MakerNote to decode, as [`Strip::remove_ifd`]
    /// refuses an IFD, for an IFD that would be left unlinked (a SubIFD under
    /// a removed Exif IFD), or a block the model does not hold.
    fn remove_ifds(&mut self) -> Result<()> {
        let mut any = false;
        for block in self.removed.iter().filter(|b| b.kind == BlockKind::Exif) {
            let Some(kind) = self
                .exif
                .ifds()
                .iter()
                .filter(|ifd| matches!(ifd.kind(), IfdKind::Exif(_) | IfdKind::Gps(_)))
                .find(|ifd| ifd.offset().map(u64::from) == Some(block.range.start))
                .map(Ifd::kind)
            else {
                return Err(model_lacks_a_block());
            };
            if let IfdKind::Exif(owner) = kind {
                if self.maker_raw {
                    return Err(Error::Unsupported {
                        what: "removing the Exif IFD of a camera maker's raw file (decoding its image can need the MakerNote)",
                    });
                }
                self.remove_ifd(IfdKind::Interop(owner))?;
            }
            self.remove_ifd(kind)?;
            any = true;
        }
        if any && self.exif.unlinked().is_some() {
            return Err(Error::Unsupported {
                what: "removing a TIFF file's Exif IFD with an image under it",
            });
        }
        Ok(())
    }

    /// Removes the IFD of `kind` from the model, if it holds one, noting
    /// where its values sat.
    ///
    /// The rewrite keeps the bytes the model does not account for, so an IFD
    /// is removed only if all of its values' bytes go with it.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for an IFD holding an entry of an unknown type
    /// (its data has no known size), a value the read dropped (out of bounds
    /// or too large: what of it is in the file is unaccounted for), or a
    /// MakerNote other than the one tracked (a second copy, whose bytes the
    /// rewrite keeps as MakerNote data).
    fn remove_ifd(&mut self, kind: IfdKind) -> Result<()> {
        let Some(ifd) = self.exif.ifd(kind) else {
            return Ok(());
        };
        let tracked = self
            .exif
            .maker_notes
            .values()
            .find(|origin| origin.ifd == kind)
            .map(|origin| widen(&origin.range));
        let all = || ifd.entries().iter().chain(ifd.duplicates());
        let unknown = all().any(|e| matches!(e.value(), Value::Unknown { .. }));
        let untracked_maker_note =
            all().any(|e| e.tag() == Tag::MAKER_NOTE && e.at.is_some() && e.at != tracked);
        if unknown || untracked_maker_note || self.dropped.contains(&kind) {
            return Err(Error::Unsupported {
                what: "removing an Exif, GPS or Interop IFD with a value the rewrite would keep (of an unknown type, dropped by the read, or a second MakerNote)",
            });
        }
        self.freed.extend(all().filter_map(|e| e.at.clone()));
        self.exif.remove_ifd(kind);
        Ok(())
    }

    /// Makes sure no removed block, nor any value of a removed IFD, shares
    /// bytes with image data the model still references (strips, tiles or
    /// an unextracted thumbnail). The rewrite keeps those bytes, so the
    /// metadata in them would stay while being reported removed. Blocks
    /// overlapping only each other (copies of the same metadata) are fine.
    fn check_shared_data(&self) -> Result<()> {
        let len = self
            .exif
            .layout
            .as_ref()
            .map_or(u32::MAX, |layout| layout.len);
        let data: Vec<_> = self.exif.referenced(len).iter().map(widen).collect();
        // An empty range shares nothing.
        let shared = self
            .removed
            .iter()
            .map(|block| &block.range)
            .chain(&self.freed)
            .any(|range| !range.is_empty() && any_overlap(&data, range));
        if shared {
            return Err(Error::Unsupported {
                what: "stripping a TIFF file whose removed metadata shares bytes with image data",
            });
        }
        Ok(())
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
    /// model holds at that offset (under the IFD that points to it, which
    /// [`check_links`] made sure of); any other is an entry with exactly
    /// that range.
    fn check_kept(&self) -> Result<()> {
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
            .filter(|ifd| matches!(ifd.kind(), IfdKind::Exif(_) | IfdKind::Gps(_)))
            .filter_map(|ifd| ifd.offset().map(u64::from))
            .collect();
        let mut removed = self.removed.iter().peekable();
        for block in self.listed {
            if removed.next_if(|r| *r == block).is_some() {
                continue;
            }
            let (start, end) = (block.range.start, block.range.end);
            let kept = match (block.kind, block.kind.tiff_tag()) {
                (BlockKind::Exif, _) => ifds.contains(&start),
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

#[cfg(test)]
mod tests {
    use super::Strip;
    use crate::ExifReader;
    use crate::ifd::{Entry, IfdKind};
    use crate::tag::Tag;
    use crate::test_util::files::tiff::{LONG, Tiff};
    use crate::tiff::{Header, View};
    use crate::value::Value;

    #[test]
    fn thumbnail_references_repeated_outside_ifd1_are_entries() {
        // A copy of the extracted thumbnail's offset or length outside IFD1
        // is an entry of its own, which the rewrite would drop: the
        // thumbnail's values do not stand in for it, as they do in IFD1.
        // An empty IFD0, chained to IFD1 with a 4-byte thumbnail.
        let mut t = Tiff::new();
        let jpeg = t.blob(b"\xFF\xD8\xFF\xD9");
        let ifd1 = t.ifd(&[(0x0201, LONG, 1, jpeg), (0x0202, LONG, 1, 4)], 0);
        let ifd0 = t.ifd(&[], ifd1);
        let data = t.root(ifd0);
        let header = Header::parse(&data).unwrap();
        let view = View::new(&data, header.byte_order);
        for (tag, value) in [
            (Tag::JPEG_INTERCHANGE_FORMAT, jpeg),
            (Tag::JPEG_INTERCHANGE_FORMAT_LENGTH, 4),
        ] {
            let (mut exif, _) = ExifReader::new().walk(view, header.ifd0_offset);
            assert!(exif.thumbnail().is_some());
            let copy = Entry::new(tag, Value::Long([value].into()));
            exif.ifd_mut(IfdKind::Thumbnail)
                .duplicates
                .push(copy.clone());
            let strip = |exif| Strip {
                exif,
                listed: &[],
                removed: &[],
                maker_raw: false,
                dropped: alloc::collections::BTreeSet::new(),
                freed: alloc::vec::Vec::new(),
            };
            strip(exif.clone()).check_writable().unwrap();
            exif.ifd_mut(IfdKind::Thumbnail).duplicates.clear();
            exif.ifd_mut(IfdKind::Primary).duplicates.push(copy);
            assert!(strip(exif).check_writable().is_err(), "{tag:?}");
        }
    }
}
