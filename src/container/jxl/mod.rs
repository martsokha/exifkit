//! JPEG XL: Exif lives in an `Exif` box of the ISOBMFF-style container, or
//! Brotli-compressed in a `brob` box whose payload starts with `Exif`. A bare
//! codestream (`FF 0A`) has no boxes and so no Exif.

use alloc::vec::Vec;

use super::blocks::{Block, BlockKind};
use super::bmff::{self, BmffBox, BmffInput, Boxes};
use super::dispatch::Container;
use super::extras::payload::Payload;
use super::pieces::{Edits, Pieces};
use super::{Encoding, Format, Input, Located};
use crate::container::InputExt;
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::read::ImageDataScan;

/// The 12-byte signature box that starts the container form.
const SIGNATURE: [u8; 12] = *b"\0\0\0\x0CJXL \r\n\x87\n";
/// The start of a bare codestream.
const CODESTREAM: [u8; 2] = [0xFF, 0x0A];

/// What an Exif-carrying box holds.
enum Exif {
    /// An `Exif` box.
    Plain,
    /// A `brob` box wrapping an `Exif` box.
    Brotli,
}

impl BmffBox {
    /// Whether this box holds the codestream.
    fn is_codestream(&self) -> bool {
        &self.kind == b"jxlc" || &self.kind == b"jxlp"
    }
}

/// JPEG XL: Exif in an `Exif` box, or a Brotli-compressed `brob` box.
pub(crate) struct Jxl<'a, I> {
    input: &'a mut I,
    limits: crate::Limits,
}

impl<I: Input> Jxl<'_, I> {
    /// How `b` holds Exif, if it does: a plain `Exif` box, or a `brob` box
    /// wrapping one.
    fn exif_kind(&mut self, b: &BmffBox) -> Result<Option<Exif>> {
        Ok(match &b.kind {
            b"Exif" => Some(Exif::Plain),
            b"brob" if self.wrapped(b)? == Some(*b"Exif") => Some(Exif::Brotli),
            _ => None,
        })
    }

    /// The boxes of the container form of a JPEG XL file of `len` bytes, all
    /// of them whole.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] for a file that does not start with the
    /// signature box, or that ends inside a box.
    fn container_boxes(&mut self, len: u64) -> Result<Vec<BmffBox>> {
        if self.input.array::<12>(0)? != Some(SIGNATURE) {
            return Err(Error::malformed(0, "not a JPEG XL file"));
        }
        let (boxes, broken) = Boxes::new(0..len).collect(self.input)?;
        if let Some(at) = broken {
            return Err(Error::malformed(at, "truncated JPEG XL box"));
        }
        Ok(boxes)
    }

    /// What the file's JPEG reconstruction data, among `boxes`, records:
    /// nothing if it has none, `None` if its header cannot be read.
    fn recorded(&mut self, boxes: &[BmffBox]) -> Result<Option<Recorded>> {
        let Some(jbrd) = boxes.iter().find(|b| &b.kind == b"jbrd") else {
            return Ok(Some(Recorded::default()));
        };
        let end = jbrd
            .data
            .end
            .min(jbrd.data.start.saturating_add(JBRD_HEADER_MAX));
        Ok(Recorded::parse(
            &self.input.read_range(jbrd.data.start..end)?,
        ))
    }

    /// The type of the box a `brob` box `b` compresses, if it is long
    /// enough to say.
    fn wrapped(&mut self, b: &BmffBox) -> Result<Option<[u8; 4]>> {
        if b.len() < 4 {
            return Ok(None);
        }
        self.input.array::<4>(b.data.start)
    }

    /// The size of the payload of `b`, an Exif box of `kind` (the u32
    /// offset and the TIFF block), decompressed for a `brob` box.
    fn payload_size(&mut self, b: &BmffBox, kind: &Exif) -> Result<u64> {
        match kind {
            Exif::Plain => Ok(b.len()),
            // Decompressed straight from the box, so only the capped output
            // is ever held.
            Exif::Brotli => {
                let range = b.data.start.saturating_add(4)..b.data.end;
                let payload = decompress(self.input, range, self.limits.max_metadata)?;
                Ok(u64::try_from(payload.len()).unwrap_or(u64::MAX))
            }
        }
    }
}

/// Decompresses the `brob` Exif payload in `range` of `input` and returns
/// the TIFF block inside it. The compressed data is streamed into the
/// decompressor, never held whole (a slice is just another [`Input`]).
pub(super) fn decode_brob(
    input: &mut impl Input,
    range: core::ops::Range<u64>,
    limit: usize,
) -> Result<Vec<u8>> {
    bmff::tiff_of_payload(decompress(input, range, limit)?)
}

/// An `Exif` box holding `tiff`, with a zero TIFF header offset, then
/// `pad` zeros.
fn exif_box(tiff: Vec<u8>, pad: u64) -> Pieces {
    let len = u64::try_from(tiff.len())
        .unwrap_or(u64::MAX)
        .saturating_add(pad)
        .saturating_add(4);
    let mut header = bmff::header(*b"Exif", len);
    header.extend_from_slice(&0u32.to_be_bytes());
    let mut out = Pieces::from(header);
    out.bytes(tiff);
    out.zeros(pad);
    out
}

/// The `ftyp` box of a JPEG XL container.
fn ftyp() -> Vec<u8> {
    let mut out = bmff::header(*b"ftyp", 12);
    out.extend_from_slice(b"jxl \0\0\0\0jxl ");
    out
}

/// Enough of a `jbrd` box for its header: at most 16384 markers of 6 bits,
/// then for each APP marker a type and a 16-bit length.
const JBRD_HEADER_MAX: u64 = 64 * 1024;

/// What JPEG reconstruction data (a `jbrd` box) records of the JPEG it
/// rebuilds: the APP segments whose payloads come from other boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Recorded {
    /// An Exif APP segment: `djxl` rebuilds the JPEG only if the Exif box
    /// payload has exactly this size. Without one, the Exif box is not part
    /// of the reconstruction and may change size freely (a transcode of a
    /// JPEG without Exif).
    exif: Option<u64>,
    /// An XMP APP segment, whose payload is the `xml ` box.
    xmp: bool,
}

impl Recorded {
    /// Reads what JPEG reconstruction data records, or `None` if its header
    /// cannot be read.
    ///
    /// Reads the start of libjxl's `JPEGData` fields (`lib/jxl/jpeg/jpeg_data.cc`,
    /// bits read LSB first): the gray flag, the marker list as 6-bit
    /// `marker - 0xC0` values up to EOI, then each APP segment's type (a U32
    /// with selectors 0, 1, 2 + 1 bit, 4 + 2 bits; Exif is 2, XMP 3) and
    /// 16-bit `size - 1`. The segment size counts the marker byte, the two length
    /// bytes and `Exif\0\0`; the box payload drops those 9 bytes and adds the
    /// 4-byte offset, so it is the stored value minus 4 (libjxl's
    /// `ExifBoxContentSize`).
    fn parse(jbrd: &[u8]) -> Option<Self> {
        let mut bits = Bits { data: jbrd, at: 0 };
        bits.read(1)?; // is_gray
        let mut apps = 0usize;
        for _ in 0..16384 {
            let marker = bits.read(6)?.saturating_add(0xC0);
            if marker & 0xF0 == 0xE0 {
                apps = apps.saturating_add(1);
            }
            if marker != 0xD9 {
                continue;
            }
            let mut recorded = Self::default();
            for _ in 0..apps {
                let kind = match bits.read(2)? {
                    0 => 0,
                    1 => 1,
                    2 => bits.read(1)?.saturating_add(2),
                    _ => bits.read(2)?.saturating_add(4),
                };
                let stored = bits.read(16)?;
                match kind {
                    // The first, as libjxl takes it. Shorter than its own
                    // header: libjxl rejects it too.
                    2 if recorded.exif.is_none() => {
                        let size = stored.checked_sub(4).filter(|_| stored >= 9)?;
                        recorded.exif = Some(u64::from(size));
                    }
                    3 => recorded.xmp = true,
                    _ => {}
                }
            }
            return Some(recorded);
        }
        None
    }
}

/// An LSB-first bit reader, as JPEG XL headers use.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn read(&mut self, n: usize) -> Option<u32> {
        let mut value = 0u32;
        for i in 0..n {
            let byte = *self.data.get(self.at / 8)?;
            let bit = (byte >> (self.at % 8)) & 1;
            value |= u32::from(bit) << i;
            self.at = self.at.checked_add(1)?;
        }
        Some(value)
    }
}

/// The TIFF block to store in a file with JPEG reconstruction data (`jbrd`),
/// whose Exif payload was `size` bytes, and how many zeros pad it.
///
/// `djxl` rebuilds the original JPEG only if the Exif payload has exactly
/// the size the reconstruction data records (checked with libjxl: one byte
/// more or less and it falls back to decoding pixels). So the new block is
/// padded with zeros to that size, which a TIFF block allows, and the
/// rebuilt JPEG then carries the new Exif. Removing Exif writes an empty
/// TIFF block of that size instead of dropping the box.
///
/// # Errors
///
/// [`Error::TooLarge`] if the new block is bigger: storing it would lose
/// the lossless JPEG reconstruction.
fn reconstructable(tiff: Option<Vec<u8>>, size: u64) -> Result<(Vec<u8>, u64)> {
    /// A little-endian TIFF header and an empty IFD0.
    const EMPTY: &[u8] = b"II*\0\x08\0\0\0\0\0\0\0\0\0";
    let max = usize::try_from(size.saturating_sub(4)).unwrap_or(usize::MAX);
    let tiff = tiff.unwrap_or_else(|| EMPTY.to_vec());
    if tiff.len() > max {
        return Err(Error::too_large(tiff.len(), max));
    }
    let pad = u64::try_from(max.saturating_sub(tiff.len())).unwrap_or(u64::MAX);
    Ok((tiff, pad))
}

/// The error for a `brob` box in a build without the `jxl-brob` feature.
pub(super) const fn brotli_unsupported() -> Error {
    Error::Unsupported {
        what: "Brotli-compressed JPEG XL box (enable the `jxl-brob` feature)",
    }
}

/// Decompresses the Brotli data in `range` of `input`, failing past `limit`
/// output bytes. Both sides are streamed: neither the compressed input nor
/// more than `limit + 1` output bytes are ever held, so the cap holds
/// against a Brotli bomb.
pub(super) fn decompress(
    input: &mut impl Input,
    range: core::ops::Range<u64>,
    limit: usize,
) -> Result<Vec<u8>> {
    #[cfg(feature = "jxl-brob")]
    {
        use std::io::Read;

        let reader = RangeReader {
            input,
            at: range.start,
            end: range.end,
        };
        let limit = u64::try_from(limit).unwrap_or(u64::MAX);
        let mut out = Vec::new();
        brotli_decompressor::Decompressor::new(reader, 4096)
            .take(limit.saturating_add(1))
            .read_to_end(&mut out)
            .map_err(|_| {
                Error::malformed(range.start, "invalid Brotli data in JPEG XL brob box")
            })?;
        if u64::try_from(out.len()).unwrap_or(u64::MAX) > limit {
            return Err(Error::LimitExceeded(crate::diagnostic::Limit::Metadata));
        }
        Ok(out)
    }
    #[cfg(not(feature = "jxl-brob"))]
    {
        let _ = (input, range, limit);
        Err(brotli_unsupported())
    }
}

/// A byte range of an [`Input`] as [`std::io::Read`].
#[cfg(feature = "jxl-brob")]
struct RangeReader<'a, I> {
    input: &'a mut I,
    at: u64,
    end: u64,
}

#[cfg(feature = "jxl-brob")]
impl<I: Input> std::io::Read for RangeReader<'_, I> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = usize::try_from(self.end.saturating_sub(self.at)).unwrap_or(usize::MAX);
        let n = buf.len().min(left);
        let Some(chunk) = buf.get_mut(..n).filter(|c| !c.is_empty()) else {
            return Ok(0);
        };
        match self.input.read_at(self.at, chunk) {
            Ok(true) => {
                self.at = self.at.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
                Ok(n)
            }
            Ok(false) => Err(std::io::ErrorKind::UnexpectedEof.into()),
            Err(err) => Err(std::io::Error::other(err)),
        }
    }
}

impl<'a, I: Input> Container<'a, I> for Jxl<'a, I> {
    fn open(input: &'a mut I, limits: crate::Limits) -> Self {
        Self { input, limits }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// Finds the Exif box. A bare codestream has none. A second Exif box is
    /// reported as [`DiagnosticKind::DuplicateExif`]. A box the file ends
    /// inside is reported as truncated, and read as far as it goes if it
    /// holds Exif; if it ends before its TIFF block starts, or is a `brob`
    /// box (cut Brotli data does not decode), the truncation is all that is
    /// reported, and the file has no Exif.
    fn locate(&mut self, diagnostics: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
        if self.input.array::<2>(0)? == Some(CODESTREAM) {
            return Ok(Located::new(Format::Jxl, None, Encoding::Raw));
        }
        let len = self.input.len()?.unwrap_or(u64::MAX);
        let mut walk = Boxes::new(0..len);
        // Reported after the truncation, which is known only at the end.
        let mut found_diagnostics = Diagnostics::default();
        let mut found = None;
        while let Some(b) = walk.next(self.input)? {
            let broken = walk.broken();
            let Some(kind) = self.exif_kind(&b)? else {
                continue;
            };
            if found.is_some() {
                found_diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(b.start));
                continue;
            }
            found = Some(match kind {
                Exif::Plain => match self.input.exif_tiff(b.data.clone())? {
                    Some(tiff) => Located::new(Format::Jxl, Some(tiff), Encoding::Raw),
                    None => {
                        if broken != Some(b.start) {
                            found_diagnostics.push(
                                Diagnostic::new(DiagnosticKind::InvalidExifOffset).at(b.start),
                            );
                        }
                        Located::new(Format::Jxl, None, Encoding::Raw)
                    }
                },
                // Cut Brotli data does not decode: the truncation, reported,
                // is all there is.
                Exif::Brotli if broken == Some(b.start) => {
                    Located::new(Format::Jxl, None, Encoding::Raw)
                }
                // The compressed data after the 4-byte box type.
                Exif::Brotli => Located::new(
                    Format::Jxl,
                    Some(b.data.start.saturating_add(4)..b.data.end),
                    Encoding::Brotli,
                )
                .held_by(b.start),
            });
        }
        if let Some(at) = walk.broken() {
            diagnostics.truncated(at);
        }
        diagnostics.extend(found_diagnostics);
        Ok(found.unwrap_or_else(|| Located::new(Format::Jxl, None, Encoding::Raw)))
    }

    /// Plans replacing the Exif box with one holding `tiff` (always as a plain
    /// `Exif` box: a `brob` one is replaced too), or removing every Exif box when
    /// `tiff` is `None`. A new box goes before the codestream. A bare codestream
    /// is wrapped in a container (signature, `ftyp`, `Exif`, `jxlc`) to carry
    /// Exif, as the format requires. Boxes do not reference each other, so
    /// nothing else changes, except that a file with JPEG reconstruction data
    /// keeps its Exif payload size (see [`reconstructable`]).
    fn splice(&mut self, tiff: Option<Vec<u8>>) -> Result<Pieces> {
        let len = self.input.known_len()?;
        let mut edits = Edits::default();
        if self.input.array::<2>(0)? == Some(CODESTREAM) {
            if let Some(tiff) = tiff {
                let mut head = Pieces::from(SIGNATURE.to_vec());
                head.bytes(ftyp());
                head.extend(exif_box(tiff, 0));
                head.bytes(bmff::header(*b"jxlc", len));
                edits.push(0..0, head);
            }
            return Ok(edits.apply(len));
        }
        let boxes = self.container_boxes(len)?;
        let mut exif = Vec::with_capacity(boxes.len());
        for b in &boxes {
            exif.push(self.exif_kind(b)?);
        }
        let target = exif.iter().position(Option::is_some);
        // With JPEG reconstruction data that records an Exif segment, the Exif
        // payload must keep its size, or the original JPEG can no longer be
        // rebuilt (see `reconstructable`).
        let recorded = self.recorded(&boxes)?;
        let existing = target.and_then(|t| Some((boxes.get(t)?, exif.get(t)?.as_ref()?)));
        let size = match (recorded, existing) {
            (
                Some(Recorded {
                    exif: Some(size), ..
                }),
                _,
            ) => Some(size),
            // Unreadable: keep the box's current size, the safe choice. Only
            // here does a `brob` box need decompressing.
            (None, Some((b, kind))) => Some(self.payload_size(b, kind)?),
            _ => None,
        };
        let new_box = match size {
            // Even with no Exif box left (another tool dropped it), padding a
            // new one to the recorded size makes the reconstruction work again.
            Some(size) if tiff.is_some() || existing.is_some() => {
                let (tiff, pad) = reconstructable(tiff, size)?;
                Some(exif_box(tiff, pad))
            }
            _ => tiff.map(|tiff| exif_box(tiff, 0)),
        };
        for (b, kind) in boxes.iter().zip(&exif) {
            if kind.is_some() {
                edits.remove(b.start..b.end);
            }
        }
        if let Some(new_box) = new_box {
            // Where the old box was, or else before the codestream, or last.
            let at = target
                .and_then(|t| boxes.get(t))
                .or_else(|| boxes.iter().find(|b| b.is_codestream()))
                .map_or(len, |b| b.start);
            edits.push(at..at, new_box);
        }
        Ok(edits.apply(len))
    }

    /// The metadata blocks of a JPEG XL file: its boxes but those that make
    /// up the image (the signature, `ftyp`, `jxll`, `jxli`, `jxlc` and
    /// `jxlp`), a `brob` box by the type it compresses. A bare codestream
    /// has none. Only box headers and the first 4 bytes of a `brob` box's
    /// payload are read.
    fn blocks(&mut self) -> Result<Vec<Block>> {
        if self.input.array::<2>(0)? == Some(CODESTREAM) {
            return Ok(Vec::new());
        }
        let len = self.input.known_len()?;
        let mut blocks = Vec::new();
        for b in self.container_boxes(len)? {
            let kind = match &b.kind {
                b"JXL " | b"ftyp" | b"jxll" | b"jxli" | b"jxlc" | b"jxlp" => continue,
                b"brob" => self.wrapped(&b)?.unwrap_or(*b"brob"),
                kind => *kind,
            };
            blocks.push(Block {
                kind: match &kind {
                    b"Exif" => BlockKind::Exif,
                    b"xml " => BlockKind::Xmp,
                    _ => BlockKind::JxlBox(kind),
                },
                range: b.start..b.end,
            });
        }
        Ok(blocks)
    }

    /// The JPEG reconstruction data (`jbrd`) goes with the Exif or XMP box
    /// whose segment it records, or with either if its header cannot be
    /// read: without that box it can no longer rebuild the JPEG. Only the
    /// first box of each kind counts, as libjxl rebuilds from that one;
    /// removing a later copy keeps it.
    fn dependents(&mut self, listed: &[Block], gone: &mut [bool]) -> Result<()> {
        let jbrd = BlockKind::JxlBox(*b"jbrd");
        if !listed.iter().any(|b| b.kind == jbrd) {
            return Ok(());
        }
        // Whether the first block of `kind` goes.
        let gone_of = |kind: BlockKind, gone: &[bool]| {
            listed
                .iter()
                .zip(gone)
                .find(|(b, _)| b.kind == kind)
                .is_some_and(|(_, &gone)| gone)
        };
        let (exif_gone, xmp_gone) = (
            gone_of(BlockKind::Exif, gone),
            gone_of(BlockKind::Xmp, gone),
        );
        if !exif_gone && !xmp_gone {
            return Ok(());
        }
        let len = self.input.known_len()?;
        let boxes = self.container_boxes(len)?;
        let recorded = self.recorded(&boxes)?;
        let orphaned =
            recorded.is_none_or(|r| (exif_gone && r.exif.is_some()) || (xmp_gone && r.xmp));
        if orphaned {
            for (block, gone) in listed.iter().zip(gone.iter_mut()) {
                *gone |= block.kind == jbrd;
            }
        }
        Ok(())
    }

    /// Where the XMP packet is: the `xml ` box, or a `brob` box whose payload
    /// starts with `xml ` (Brotli-compressed). A bare codestream has no boxes.
    /// As for Exif, a box the file ends inside is read as far as it goes,
    /// but for a `brob` box, whose cut data does not decode: then there is
    /// none.
    fn xmp(&mut self) -> Result<Option<Payload>> {
        let len = self.input.known_len()?;
        if self.input.array::<2>(0)? == Some(CODESTREAM) {
            return Ok(None);
        }
        let mut walk = Boxes::new(0..len);
        while let Some(b) = walk.next(self.input)? {
            match &b.kind {
                b"xml " => return Ok(Some(Payload::plain(b.data))),
                // Cut Brotli data does not decode: none to read.
                b"brob" if walk.broken() == Some(b.start) => {}
                b"brob" if self.input.array::<4>(b.data.start)? == Some(*b"xml ") => {
                    let start = b.data.start.saturating_add(4);
                    return Ok(Some(Payload::Brotli(start..b.data.end)));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    /// The color encoding is in the codestream header, which would need a
    /// codestream decoder to reach.
    fn icc(&mut self) -> Result<Option<Payload>> {
        Err(Error::Unsupported {
            what: "the ICC profile of a JPEG XL file (it is in the codestream)",
        })
    }
}

#[cfg(test)]
mod tests;
