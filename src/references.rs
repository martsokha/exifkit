//! The image data the model references by offset and length: strips,
//! tiles and an unextracted thumbnail. The reader records the ranges they
//! cover, and the writer keeps, copies or frees those ranges.

use alloc::vec::Vec;
use core::ops::Range;

use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::ifd::{Entry, Ifd, IfdKind};
use crate::ranges::{merge_ranges, overlaps, widen};
use crate::tag::Tag;
use crate::tiff::Header;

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

/// The ranges of an offsets entry and its lengths entry, matched by
/// position. A missing length is 0: an offset without one has no known
/// extent.
fn spans<'a>(
    offsets: &'a Entry,
    lengths: Option<&'a Entry>,
) -> impl Iterator<Item = Range<u64>> + 'a {
    let mut lengths = lengths.into_iter().flat_map(|e| e.value().u32s());
    offsets.value().u32s().map(move |offset| {
        let offset = u64::from(offset);
        offset..offset + u64::from(lengths.next().unwrap_or(0))
    })
}

impl Ifd {
    /// Whether the data `tag`'s offset/length pair references runs past the
    /// end of a source of `source_len` bytes. An offset without a length, or
    /// with a length of 0, references nothing to copy, so it never dangles:
    /// whether it did would depend on the source's length, which writing
    /// changes, and writing the output again would then drop what the first
    /// write kept.
    pub(crate) fn dangles(&self, tag: Tag, source_len: u64) -> bool {
        let Some((offsets, lengths)) = DATA_PAIRS.into_iter().find(|(o, l)| *o == tag || *l == tag)
        else {
            return false;
        };
        let Some(offsets) = self.entry(offsets) else {
            return false;
        };
        spans(offsets, self.entry(lengths)).any(|r| !r.is_empty() && r.end > source_len)
    }

    /// Whether the `len` bytes at `at` (its first byte if `len` is 0)
    /// overlap the bytes of this IFD's own strips or tiles. Strips or tiles
    /// without lengths could be anywhere, so they count as overlapping; an
    /// empty strip or tile overlaps nothing.
    pub(crate) fn image_data_overlaps(&self, at: u32, len: u32) -> bool {
        let range = u64::from(at)..u64::from(at) + u64::from(len.max(1));
        [
            (Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS),
            (Tag::TILE_OFFSETS, Tag::TILE_BYTE_COUNTS),
        ]
        .into_iter()
        .filter_map(|(offsets, lengths)| Some((self.entry(offsets)?, self.entry(lengths))))
        .any(|(offsets, lengths)| {
            lengths.is_none()
                || spans(offsets, lengths).any(|r| !r.is_empty() && overlaps(&r, &range))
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
    /// Whether `tag` in IFD `kind` is one of the thumbnail references the
    /// writer manages: the offset and length of an extracted thumbnail,
    /// which it writes itself. Strips and tiles in IFD1 are the model's.
    pub(crate) fn is_managed_thumbnail(&self, kind: IfdKind, tag: Tag) -> bool {
        self.thumbnail().is_some()
            && kind == IfdKind::Thumbnail
            && (tag == Tag::JPEG_INTERCHANGE_FORMAT || tag == Tag::JPEG_INTERCHANGE_FORMAT_LENGTH)
    }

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
        let mut ranges = Vec::new();
        for (kind, offsets_tag, offsets, lengths) in self.data_pairs(Copies::First) {
            if self.is_managed_thumbnail(kind, offsets_tag) {
                continue;
            }
            for range in spans(offsets, Some(lengths)) {
                if range.is_empty() || range.end > source_len {
                    // Empty, or dangling in the source: nothing to copy. The
                    // writer drops a dangling entry (`Ifd::dangles`).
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

    /// Whether `extension`, bytes 8 to 16 of the `len`-byte file this model
    /// was read from ([`Header::CR2`]), is a CR2 header extension: `CR` and
    /// version 2, before IFD0 and in no image data the model references.
    /// Image data there (a strip at offset 8) can start with the same bytes.
    pub(crate) fn is_cr2_extension(&self, extension: &[u8], len: u32) -> bool {
        let at = Header::CR2;
        extension.starts_with(b"CR\x02")
            && self
                .ifd(IfdKind::Primary)
                .and_then(Ifd::offset)
                .is_some_and(|ifd0| u64::from(ifd0) >= at.end)
            && !self
                .referenced(len)
                .iter()
                .any(|range| overlaps(&widen(range), &at))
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
            for range in spans(offsets, Some(lengths)) {
                // Cut to `source_len`, so both ends fit a u32.
                let start = range.start.max(Header::LEN as u64);
                let end = range.end.min(u64::from(source_len));
                if let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end))
                    && start < end
                {
                    ranges.push(start..end);
                }
            }
        }
        merge_ranges(ranges)
    }
}
