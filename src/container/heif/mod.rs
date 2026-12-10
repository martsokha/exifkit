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

use self::meta::{Infe, Meta};
use super::bmff::{BmffInput, Boxes};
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

/// HEIF: Exif and XMP as items, the ICC profile as a property.
pub(crate) struct Heif<'a, I> {
    input: &'a mut I,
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
                    let (meta, broken) = Meta::read(self.input, b)?;
                    let broken = [broken, walk.broken()].into_iter().flatten().min();
                    return Ok((Some(meta), broken));
                }
                b"mini" => {
                    return Err(Error::Unsupported {
                        what: "a minimized HEIF file (mini box)",
                    });
                }
                _ => {}
            }
        }
        Ok((None, walk.broken()))
    }
}

impl<'a, I: Input> Container<'a, I> for Heif<'a, I> {
    fn open(input: &'a mut I) -> Self {
        Self { input }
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
        match extents.as_slice() {
            [] => invalid(diagnostics),
            [one] => match self.input.exif_tiff(one.clone())? {
                Some(tiff) => Ok(Located::new(Format::Heif, Some(tiff), Encoding::Raw)),
                None => invalid(diagnostics),
            },
            [first, .., last] => {
                let mut located =
                    Located::new(Format::Heif, Some(first.start..last.end), Encoding::Joined)
                        .held_by(item.b.start);
                located.extents = extents;
                Ok(located)
            }
        }
    }

    fn splice(&mut self, tiff: Option<Vec<u8>>) -> Result<Pieces> {
        write::splice(self.input, tiff)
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
        let mut first = None;
        for (index, property) in iprp.properties.iter().enumerate() {
            let is_profile = &property.kind == b"colr"
                && property.len() >= 4
                && matches!(
                    self.input.array::<4>(property.data.start)?.as_ref(),
                    Some(b"prof" | b"rICC")
                );
            if !is_profile {
                continue;
            }
            let profile = property.data.start.saturating_add(4)..property.data.end;
            if meta.primary.is_some_and(|id| iprp.has(id, index)) {
                return Ok(Some(Payload::plain(profile)));
            }
            first.get_or_insert(profile);
        }
        Ok(first.map(Payload::plain))
    }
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
    let chosen = found
        .iter()
        .position(|e| meta.describes_primary(e.id))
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
