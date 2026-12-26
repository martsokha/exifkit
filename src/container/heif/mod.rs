//! HEIF, HEIC and AVIF (ISO/IEC 23008-12): Exif, XMP and the ICC profile
//! are items of the `meta` box, or properties of the primary item.
//!
//! An item's data is wherever its `iloc` entry says: extents of the file,
//! or of the `idat` box inside `meta`. The Exif item (type `Exif`) holds a
//! u32 offset to the TIFF header, then the block; XMP is a `mime` item of
//! content type `application/rdf+xml`; the ICC profile is a `colr`
//! property of type `prof` or `rICC`.

mod meta;
mod write;

use alloc::vec::Vec;
use core::ops::Range;

use self::meta::{Infe, Meta};
use super::blocks::{Block, BlockKind};
use super::bmff::{BmffBox, Boxes};
use super::dispatch::Container;
use super::extras::payload::Payload;
use super::pieces::Pieces;
use super::{Encoding, Format, Input, Located};
use crate::container::InputExt;
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::read::ImageDataScan;

/// The content type of an XMP item.
const XMP_CONTENT_TYPE: &[u8] = b"application/rdf+xml";

/// A metadata item, as [`Heif::items`] lists it.
struct Item {
    id: u32,
    kind: BlockKind,
    /// The file ranges of its data, or of its `infe` box when its data is
    /// not in the file (built from other items, or in another file) or
    /// empty.
    ranges: Vec<Range<u64>>,
}

/// HEIF: Exif and XMP as items, the ICC profile as a property.
pub(crate) struct Heif<'a, I> {
    input: &'a mut I,
    limits: crate::Limits,
}

impl<I: Input> Heif<'_, I> {
    /// The file's `meta` box, parsed, and where a walk stopped at a broken
    /// box, if one did: of the top-level boxes before it, or of its
    /// children.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a file whose items are in a `mini` box
    /// (minimized HEIF, AVIF 1.2) instead.
    fn meta(&mut self) -> Result<(Option<Meta>, Option<u64>)> {
        let len = self.input.len()?.unwrap_or(u64::MAX);
        let mut walk = Boxes::new(0..len);
        while let Some(b) = walk.next(self.input)? {
            match &b.kind {
                // The `meta` box itself may run past the end of the file:
                // the earlier break is reported.
                b"meta" => {
                    let (meta, broken) = Meta::read(self.input, b, &self.limits)?;
                    let broken = [broken, walk.broken()].into_iter().flatten().min();
                    return Ok((Some(meta), broken));
                }
                b"mini" => return Err(Error::minimized_heif()),
                _ => {}
            }
        }
        Ok((None, walk.broken()))
    }

    /// The file's `meta` box, or `None` without one.
    ///
    /// # Errors
    ///
    /// As [`Self::meta`], and [`Error::Malformed`] for a file cut short
    /// or a broken box.
    fn whole_meta(&mut self) -> Result<Option<Meta>> {
        match self.meta()? {
            (_, Some(at)) => Err(Error::truncated_heif(at)),
            (meta, None) => Ok(meta),
        }
    }

    /// The metadata items of `meta`, in `iinf` order: the Exif items (the
    /// one a reader takes [`BlockKind::Exif`], the others
    /// [`BlockKind::DuplicateExif`]), the XMP items, and the other `mime`
    /// and `uri ` items. Image items and the like make up the image, so
    /// they are not listed.
    fn items(&mut self, meta: &Meta) -> Result<Vec<Item>> {
        let len = self.input.known_len()?;
        let (taken, _) = choose(meta, |e| &e.kind == b"Exif");
        let taken = taken.map(|e| e.id);
        let mut items = Vec::new();
        for e in meta.iinf.iter().flat_map(|iinf| &iinf.entries) {
            let kind = match &e.kind {
                b"Exif" if Some(e.id) == taken => BlockKind::Exif,
                b"Exif" => BlockKind::DuplicateExif,
                b"mime" if e.content_type == XMP_CONTENT_TYPE => BlockKind::Xmp,
                b"mime" | b"uri " => BlockKind::HeifItem(e.kind),
                _ => continue,
            };
            let mut ranges: Vec<Range<u64>> = meta
                .location(e.id)
                .and_then(|location| meta.extents(location, len).ok())
                .unwrap_or_default();
            ranges.retain(|r| !r.is_empty());
            if ranges.is_empty() {
                ranges.push(e.b.start..e.b.end);
            }
            items.push(Item {
                id: e.id,
                kind,
                ranges,
            });
        }
        Ok(items)
    }

    /// The ICC profiles of `meta`: every `colr` property of type `prof` or
    /// `rICC`, whole.
    fn profiles(&mut self, meta: &Meta) -> Result<Vec<Range<u64>>> {
        let mut out = Vec::new();
        for property in meta.iprp.iter().flat_map(|iprp| &iprp.properties) {
            if self.is_profile(property)? {
                out.push(property.start..property.end);
            }
        }
        Ok(out)
    }

    /// Whether `property` is an ICC profile: a `colr` property of type
    /// `prof` or `rICC`.
    fn is_profile(&mut self, property: &BmffBox) -> Result<bool> {
        Ok(&property.kind == b"colr"
            && property.len() >= 4
            && matches!(
                self.input.array::<4>(property.data.start)?.as_ref(),
                Some(b"prof" | b"rICC")
            ))
    }
}

impl<'a, I: Input> Container<'a, I> for Heif<'a, I> {
    fn open(input: &'a mut I, limits: crate::Limits) -> Self {
        Self { input, limits }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// Finds the Exif item: the one that describes the primary item, else
    /// the first. Every other is reported as
    /// [`DiagnosticKind::DuplicateExif`]. Data the file ends inside is
    /// reported as truncated and read as far as it goes; an item whose TIFF
    /// header offset points past its data, as
    /// [`DiagnosticKind::InvalidExifOffset`], and the file then has no Exif.
    fn locate(&mut self, diagnostics: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
        let none = Located::new(Format::Heif, None, Encoding::Raw);
        let len = self.input.len()?.unwrap_or(u64::MAX);
        let (meta, broken) = self.meta()?;
        if let Some(at) = broken {
            diagnostics.truncated(at);
        }
        let Some(meta) = meta else {
            return Ok(none);
        };
        let (item, others) = choose(&meta, |e| &e.kind == b"Exif");
        for other in others {
            diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(other.b.start));
        }
        let Some(item) = item else {
            return Ok(none);
        };
        let Some(location) = meta.location(item.id) else {
            diagnostics.push(Diagnostic::new(DiagnosticKind::InvalidExifOffset).at(item.b.start));
            return Ok(none);
        };
        let extents = meta.extents(location, len)?;
        let cut = meta.cut_at(location, len);
        if let Some(at) = cut {
            diagnostics.truncated(at);
        }
        let invalid = |diagnostics: &mut Diagnostics| {
            if cut.is_none() {
                diagnostics
                    .push(Diagnostic::new(DiagnosticKind::InvalidExifOffset).at(item.b.start));
            }
            Ok(Located::new(Format::Heif, None, Encoding::Raw))
        };
        // The payload is a TIFF header offset, then the bytes it skips and
        // the TIFF block: what is read, and limited, is the block.
        let len_of = |r: &Range<u64>| r.end.saturating_sub(r.start);
        let total = extents.iter().map(len_of).fold(0u64, u64::saturating_add);
        let offset = super::extras::payload::join(self.input, &slice(&extents, 0..4), 4)?;
        let Ok(offset) = <[u8; 4]>::try_from(offset) else {
            return invalid(diagnostics);
        };
        let start = 4u64.saturating_add(u64::from(u32::from_be_bytes(offset)));
        if start > total {
            return invalid(diagnostics);
        }
        let tiff = slice(&extents, start..total);
        Ok(match tiff.as_slice() {
            // An empty block, where the payload ends.
            [] => {
                let end = extents.last().map_or(0, |e| e.end);
                Located::new(Format::Heif, Some(end..end), Encoding::Raw)
            }
            [one] => Located::new(Format::Heif, Some(one.clone()), Encoding::Raw),
            [first, .., last] => {
                let mut located =
                    Located::new(Format::Heif, Some(first.start..last.end), Encoding::Joined)
                        .held_by(item.b.start);
                located.extents = tiff;
                located
            }
        })
    }

    fn splice(&mut self, tiff: Option<Vec<u8>>) -> Result<Pieces> {
        write::splice(self.input, &self.limits, tiff, true)
    }

    /// As the default, but for the bytes an old payload's TIFF header
    /// offset skips, which are zeroed when writing does not keep what the
    /// model does not reference.
    fn write(&mut self, exif: &crate::Exif, options: &crate::ExifWriter<'_>) -> Result<Pieces> {
        let located = self.locate(&mut Diagnostics::default(), ImageDataScan::WhenMissing)?;
        let tiff = options.block_for(exif, self.input, &located)?;
        write::splice(
            self.input,
            &self.limits,
            Some(tiff),
            options.preserve_unreferenced,
        )
    }

    /// The metadata blocks of a HEIF file: each metadata item's data, one
    /// block per extent ([`Heif::items`]), and each ICC profile, a `colr`
    /// property. Only the `meta` box is read.
    fn blocks(&mut self) -> Result<Vec<Block>> {
        let Some(meta) = self.whole_meta()? else {
            return Ok(Vec::new());
        };
        let mut blocks: Vec<Block> = self
            .items(&meta)?
            .into_iter()
            .flat_map(|item| {
                let kind = item.kind;
                item.ranges
                    .into_iter()
                    .map(move |range| Block { kind, range })
            })
            .collect();
        blocks.extend(self.profiles(&meta)?.into_iter().map(|range| Block {
            kind: BlockKind::Icc,
            range,
        }));
        blocks.sort_by_key(|b| (b.range.start, b.range.end));
        Ok(blocks)
    }

    fn marks_duplicate_exif(&self) -> bool {
        true
    }

    /// An item goes whole: every block of an item one of whose blocks goes.
    fn dependents(&mut self, listed: &[Block], gone: &mut [bool]) -> Result<()> {
        let Some(meta) = self.whole_meta()? else {
            return Ok(());
        };
        // The listed blocks by range, sorted, so each extent is found
        // without a scan of them all.
        let mut by_range: Vec<(u64, u64, usize)> = listed
            .iter()
            .enumerate()
            .map(|(i, b)| (b.range.start, b.range.end, i))
            .collect();
        by_range.sort_unstable();
        let indexes = |r: &Range<u64>| {
            let key = (r.start, r.end);
            let from = by_range.partition_point(|&(s, e, _)| (s, e) < key);
            by_range
                .get(from..)
                .unwrap_or_default()
                .iter()
                .take_while(move |&&(s, e, _)| (s, e) == key)
                .map(|&(_, _, i)| i)
        };
        for item in self.items(&meta)? {
            let goes = item
                .ranges
                .iter()
                .flat_map(indexes)
                .any(|i| gone.get(i).copied().unwrap_or(false));
            if goes {
                for i in item.ranges.iter().flat_map(indexes) {
                    if let Some(g) = gone.get_mut(i) {
                        *g = true;
                    }
                }
            }
        }
        Ok(())
    }

    /// Removes the items whose blocks are `removed`, with their entries and
    /// their data, as removing Exif does.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for an ICC profile, a property the items share
    /// through `ipma` indexes, which the image needs to render; and the
    /// errors of [`write::remove_items`].
    fn remove_blocks(&mut self, _listed: &[Block], removed: &[Block]) -> Result<Pieces> {
        if removed.iter().any(|b| b.kind == BlockKind::Icc) {
            return Err(Error::Unsupported {
                what: "removing a HEIF ICC profile (a colr property)",
            });
        }
        let Some(meta) = self.whole_meta()? else {
            return Ok(super::pieces::Edits::default().apply(self.input.known_len()?));
        };
        let mut gone: Vec<(u64, u64)> = removed
            .iter()
            .map(|b| (b.range.start, b.range.end))
            .collect();
        gone.sort_unstable();
        let ids = self
            .items(&meta)?
            .into_iter()
            .filter(|item| {
                item.ranges
                    .iter()
                    .any(|r| gone.binary_search(&(r.start, r.end)).is_ok())
            })
            .map(|item| item.id)
            .collect();
        write::remove_items(self.input, &self.limits, ids)
    }

    /// Where the XMP packet is: the `mime` item of content type
    /// `application/rdf+xml` that describes the primary item, else the
    /// first. Its extents are joined.
    fn xmp(&mut self) -> Result<Option<Payload>> {
        let len = self.input.known_len()?;
        let (Some(meta), _) = self.meta()? else {
            return Ok(None);
        };
        let (item, _) = choose(&meta, |e| {
            &e.kind == b"mime" && e.content_type == XMP_CONTENT_TYPE
        });
        let Some(item) = item else {
            return Ok(None);
        };
        if !item.content_encoding.is_empty() {
            return Err(Error::Unsupported {
                what: "a content-encoded HEIF XMP item",
            });
        }
        let Some(location) = meta.location(item.id) else {
            return Ok(None);
        };
        Ok(Some(Payload::Plain(meta.extents(location, len)?)))
    }

    /// Where the ICC profile is: the `colr` property of type `prof` or
    /// `rICC` the primary item has, else the first in the file.
    fn icc(&mut self) -> Result<Option<Payload>> {
        let (Some(meta), _) = self.meta()? else {
            return Ok(None);
        };
        let Some(iprp) = &meta.iprp else {
            return Ok(None);
        };
        let primary = meta
            .primary
            .map(|id| iprp.associations(id))
            .unwrap_or_default();
        let mut first = None;
        for (index, property) in iprp.properties.iter().enumerate() {
            if !self.is_profile(property)? {
                continue;
            }
            let profile = property.data.start.saturating_add(4)..property.data.end;
            if primary.binary_search(&index).is_ok() {
                return Ok(Some(Payload::plain(profile)));
            }
            first.get_or_insert(profile);
        }
        Ok(first.map(Payload::plain))
    }
}

impl Error {
    /// For a minimized HEIF file (AVIF 1.2): its items are in a `mini` box,
    /// which this crate does not read.
    const fn minimized_heif() -> Self {
        Self::Unsupported {
            what: "a minimized HEIF file (mini box)",
        }
    }

    /// For a HEIF file cut short, or a broken box, at `at`.
    fn truncated_heif(at: u64) -> Self {
        Self::malformed(at, "truncated HEIF box")
    }
}

/// The file ranges that hold bytes `range` of a payload stored in
/// `extents`, joined in order.
fn slice(extents: &[Range<u64>], range: Range<u64>) -> Vec<Range<u64>> {
    let mut out = Vec::new();
    let mut at = 0u64;
    for e in extents {
        let len = e.end.saturating_sub(e.start);
        let (from, to) = (range.start.max(at), range.end.min(at.saturating_add(len)));
        if from < to {
            let at_e = |n: u64| e.start.saturating_add(n.saturating_sub(at));
            out.push(at_e(from)..at_e(to));
        }
        at = at.saturating_add(len);
    }
    out
}

/// The item to read among those `matches` accepts, and the others: the
/// first that describes the primary item (`cdsc`), else the first.
fn choose(meta: &Meta, mut matches: impl FnMut(&Infe) -> bool) -> (Option<&Infe>, Vec<&Infe>) {
    let found: Vec<&Infe> = meta
        .iinf
        .iter()
        .flat_map(|iinf| &iinf.entries)
        .filter(|e| matches(e))
        .collect();
    let describing = meta.describing_primary();
    let chosen = found
        .iter()
        .position(|e| describing.binary_search(&e.id).is_ok())
        .or((!found.is_empty()).then_some(0));
    let Some(chosen) = chosen else {
        return (None, Vec::new());
    };
    let mut others = found;
    let item = others.remove(chosen);
    (Some(item), others)
}

#[cfg(test)]
mod tests;
