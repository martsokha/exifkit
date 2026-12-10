//! The image data the model references by offset and length: strips,
//! tiles and an unextracted thumbnail. The reader records the ranges they
//! cover, and the writer keeps, copies or frees those ranges.

use alloc::vec::Vec;
use core::ops::Range;

use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::ifd::{Entry, Ifd, IfdKind};
use crate::ranges::merge_ranges;
use crate::tag::Tag;
use crate::tiff::Header;
use crate::value::FromValue;

/// Tag pairs that reference data by offset and length.
const DATA_PAIRS: [(Tag, Tag); 3] = [
    (Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS),
    (Tag::TILE_OFFSETS, Tag::TILE_BYTE_COUNTS),
    (
        Tag::JPEG_INTERCHANGE_FORMAT,
        Tag::JPEG_INTERCHANGE_FORMAT_LENGTH,
    ),
];

/// Which copies of an offset/length pair count, when a tag appears more
/// than once in an IFD.
#[derive(Clone, Copy)]
enum Copies {
    /// Only the kept entries, the pair readers use.
    First,
    /// Every copy, matched up in file order when there are as many offsets
    /// as lengths; else only the first copies, as an unpaired offset has no
    /// known extent.
    Paired,
}

impl Ifd {
    /// Whether the offset/length pair `tag` belongs to references data outside
    /// `source` (or, for an offset without its length, starts outside it).
    pub(crate) fn dangles(&self, tag: Tag, source_len: u64) -> bool {
        let Some((offsets_tag, lengths_tag)) =
            DATA_PAIRS.into_iter().find(|(o, l)| *o == tag || *l == tag)
        else {
            return false;
        };
        let Some(offsets) = self
            .entry(offsets_tag)
            .and_then(|e| Vec::<u32>::from_value(e.value()).ok())
        else {
            return false;
        };
        let lengths = self
            .entry(lengths_tag)
            .and_then(|e| Vec::<u32>::from_value(e.value()).ok());
        offsets.iter().enumerate().any(|(i, &offset)| {
            let length = lengths
                .as_ref()
                .and_then(|l| l.get(i))
                .copied()
                .unwrap_or(0);
            u64::from(offset).saturating_add(u64::from(length)) > source_len
                || u64::from(offset) >= source_len
        })
    }

    /// How many ranges [`Exif::referenced`] can collect from this IFD, at
    /// most: what reading charges before collecting them.
    pub(crate) fn reference_count(&self) -> usize {
        DATA_PAIRS
            .iter()
            .flat_map(|&(offsets_tag, _)| self.copies(offsets_tag))
            .map(|entry| entry.value().u32s().count())
            .sum()
    }
}

impl Exif {
    /// Every offset/length pair of the model whose two tags are both
    /// present, as `(IFD, offsets tag, offsets, lengths)`, with the copies
    /// `copies` picks.
    fn data_pairs(&self, copies: Copies) -> impl Iterator<Item = (IfdKind, Tag, &Entry, &Entry)> {
        self.ifds.iter().flat_map(move |ifd| {
            DATA_PAIRS
                .into_iter()
                .flat_map(move |(offsets_tag, lengths_tag)| {
                    let pairs = match copies {
                        // The kept entry is the first copy, if there is one.
                        Copies::First => usize::from(
                            ifd.entry(offsets_tag).is_some() && ifd.entry(lengths_tag).is_some(),
                        ),
                        Copies::Paired => {
                            let offsets = ifd.copies(offsets_tag).count();
                            if offsets == ifd.copies(lengths_tag).count() {
                                offsets
                            } else {
                                1
                            }
                        }
                    };
                    ifd.copies(offsets_tag)
                        .zip(ifd.copies(lengths_tag))
                        .take(pairs)
                        .map(move |(offsets, lengths)| (ifd.kind(), offsets_tag, offsets, lengths))
                })
        })
    }

    /// The ranges of `source` the model's offset/length pairs reference. A
    /// range running past `source_len` is left out. So is the pair of an
    /// extracted thumbnail: the writer writes the thumbnail itself.
    ///
    /// Fails if a range starts inside the TIFF header: the header is written
    /// anew, and the entry would point into it.
    pub(crate) fn data_ranges(&self, source_len: u64) -> Result<Vec<Range<u64>>> {
        let extracted = self.thumbnail().is_some();
        let mut ranges = Vec::new();
        for (kind, offsets_tag, offsets, lengths) in self.data_pairs(Copies::First) {
            if extracted
                && kind == IfdKind::Thumbnail
                && offsets_tag == Tag::JPEG_INTERCHANGE_FORMAT
            {
                continue;
            }
            let (Ok(offsets), Ok(lengths)) = (
                Vec::<u32>::from_value(offsets.value()),
                Vec::<u32>::from_value(lengths.value()),
            ) else {
                continue;
            };
            for (offset, length) in offsets.into_iter().zip(lengths) {
                let range = u64::from(offset)..u64::from(offset).saturating_add(u64::from(length));
                if range.is_empty() || range.end > source_len {
                    // Dangling in the source too: keep the entry, nothing to copy.
                    continue;
                }
                if range.start < Header::LEN as u64 {
                    return Err(Error::Malformed {
                        offset: range.start,
                        reason: "image data overlaps the TIFF header",
                    });
                }
                ranges.push(range);
            }
        }
        Ok(ranges)
    }

    /// The source ranges the model's offset/length pairs reference,
    /// duplicate tags included, cut to `[Header::LEN, source_len)` (a range
    /// overlapping the header or running past the end keeps the part
    /// within); sorted and merged. Copies of a
    /// pair match up in file order when they are as many, else only the
    /// first copies, the pair readers use, do: an unpaired offset has no
    /// known extent.
    pub(crate) fn referenced(&self, source_len: u32) -> Vec<Range<u32>> {
        let mut ranges = Vec::new();
        for (_, _, offsets, lengths) in self.data_pairs(Copies::Paired) {
            for (at, len) in offsets.value().u32s().zip(lengths.value().u32s()) {
                let start = at.max(Header::LEN as u32);
                let end = at.saturating_add(len).min(source_len);
                if start < end {
                    ranges.push(start..end);
                }
            }
        }
        merge_ranges(ranges)
    }
}
