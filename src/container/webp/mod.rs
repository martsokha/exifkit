//! WebP: Exif lives in the `EXIF` chunk of the RIFF container.

use alloc::vec::Vec;
use core::ops::Range;

use super::blocks::{Block, BlockKind};
use super::dispatch::Container;
use super::extras::payload::Payload;
use super::pieces::{Edits, Pieces};
use super::{Encoding, Format, Input, Located};
use crate::container::InputExt;
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::read::ImageDataScan;

/// WebP: Exif in an `EXIF` chunk.
pub(crate) struct WebP<'a, I> {
    input: &'a mut I,
}

impl<I: Input> WebP<'_, I> {
    /// Where the RIFF payload ends: 8 bytes (`RIFF` and the size) plus the
    /// size the header declares, which may be past the end of the file. `None`
    /// if the file does not start with a WebP RIFF header.
    fn riff_end(&mut self) -> Result<Option<u64>> {
        let Some(
            [
                b'R',
                b'I',
                b'F',
                b'F',
                s0,
                s1,
                s2,
                s3,
                b'W',
                b'E',
                b'B',
                b'P',
            ],
        ) = self.input.array::<12>(0)?
        else {
            return Ok(None);
        };
        Ok(Some(
            u64::from(u32::from_le_bytes([s0, s1, s2, s3])).saturating_add(8),
        ))
    }

    /// [`WebP::riff_end`], for a walk that needs a WebP.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] if the file does not start with a WebP RIFF
    /// header.
    fn checked_riff_end(&mut self) -> Result<u64> {
        self.riff_end()?.ok_or(Error::malformed(0, "not a WebP"))
    }
}

/// `VP8X` flag bits.
const FLAG_XMP: u8 = 0x04;
const FLAG_EXIF: u8 = 0x08;
const FLAG_ALPHA: u8 = 0x10;
const FLAG_ICC: u8 = 0x20;

/// The metadata chunks the `VP8X` flags announce, and their flags.
const FLAGGED: [(&[u8; 4], u8); 3] = [
    (b"ICCP", FLAG_ICC),
    (b"EXIF", FLAG_EXIF),
    (b"XMP ", FLAG_XMP),
];

/// The chunks that make up the image (its header, bitstreams, alpha and
/// animation), which are not metadata blocks.
const IMAGE: [&[u8; 4]; 6] = [b"VP8X", b"VP8 ", b"VP8L", b"ALPH", b"ANIM", b"ANMF"];

/// A RIFF chunk as byte offsets: `start..end` covers the header, data and
/// padding byte.
struct Span {
    fourcc: [u8; 4],
    start: u64,
    data: Range<u64>,
    end: u64,
}

/// The chunks of a WebP's RIFF payload up to `end`, one header at a time,
/// for the lenient and the strict walks alike. A chunk's data may end past
/// `end`.
struct Chunks {
    /// Where the next chunk starts.
    at: u64,
    end: u64,
    /// Where the walk stopped at a header the file ends inside.
    cut: Option<u64>,
}

impl Chunks {
    /// A walk from the first chunk, up to `end`.
    const fn new(end: u64) -> Self {
        Self {
            at: 12,
            end,
            cut: None,
        }
    }

    /// The next chunk of `input`, its span cut at `end`, or `None` once the
    /// walk has ended.
    fn next(&mut self, input: &mut impl Input) -> Result<Option<Span>> {
        let at = self.at;
        if self.cut.is_some() || at >= self.end {
            return Ok(None);
        }
        // A header must fit before the RIFF payload ends, not only the file.
        let fits = at.checked_add(8).is_some_and(|header| header <= self.end);
        let header = if fits { input.array::<8>(at)? } else { None };
        let Some([f0, f1, f2, f3, l0, l1, l2, l3]) = header else {
            self.cut = Some(at);
            return Ok(None);
        };
        let length = u64::from(u32::from_le_bytes([l0, l1, l2, l3]));
        let data = at.saturating_add(8)..at.saturating_add(8).saturating_add(length);
        // Chunks are padded to an even length.
        self.at = data.end.saturating_add(length & 1);
        Ok(Some(Span {
            fourcc: [f0, f1, f2, f3],
            start: at,
            end: self.at.min(self.end),
            data,
        }))
    }
}

impl<I: Input> WebP<'_, I> {
    /// Canvas size and alpha of a simple-format image, from the first bytes of
    /// its bitstream, `span`.
    fn canvas(&mut self, span: &Span) -> Result<Option<(u32, u32, bool)>> {
        Ok(match &span.fourcc {
            // Lossy: 3-byte frame tag (bit 0 clear on a key frame), start code
            // 9D 01 2A, then 14-bit width and height.
            b"VP8 " => match self.input.array::<10>(span.data.start)? {
                Some([tag, _, _, 0x9D, 0x01, 0x2A, w0, w1, h0, h1])
                    if tag & 1 == 0 && span.data.end.saturating_sub(span.data.start) >= 10 =>
                {
                    let width = u32::from(u16::from_le_bytes([w0, w1]) & 0x3FFF);
                    let height = u32::from(u16::from_le_bytes([h0, h1]) & 0x3FFF);
                    Some((width, height, false))
                }
                _ => None,
            },
            // Lossless: signature 0x2F, then width-1 and height-1 (14 bits each)
            // and the alpha hint.
            b"VP8L" => match self.input.array::<5>(span.data.start)? {
                Some([0x2F, b0, b1, b2, b3])
                    if span.data.end.saturating_sub(span.data.start) >= 5 =>
                {
                    let packed = u32::from_le_bytes([b0, b1, b2, b3]);
                    let width = (packed & 0x3FFF).saturating_add(1);
                    let height = ((packed >> 14) & 0x3FFF).saturating_add(1);
                    Some((width, height, packed >> 28 & 1 == 1))
                }
                _ => None,
            },
            _ => None,
        })
    }

    /// Splits a WebP of `len` bytes into its chunks, reading only chunk
    /// headers. Returns them and where the bytes after the RIFF payload (copied
    /// verbatim) start.
    fn spans(&mut self, len: u64) -> Result<(Vec<Span>, u64)> {
        let riff_end = self.checked_riff_end()?;
        if riff_end > len {
            return Err(Error::malformed(4, "truncated WebP"));
        }
        let mut spans = Vec::new();
        let mut chunks = Chunks::new(riff_end);
        while let Some(span) = chunks.next(self.input)? {
            if span.data.end > riff_end {
                return Err(Error::malformed(span.start, "truncated WebP chunk"));
            }
            spans.push(span);
        }
        if let Some(at) = chunks.cut {
            return Err(Error::malformed(at, "truncated WebP chunk"));
        }
        Ok((spans, riff_end))
    }

    /// Pushes onto `edits` the headers kept in step with them: the `VP8X`
    /// flags, with `set` set and `clear` cleared, and the RIFF size of the
    /// chunks with every change pushed so far made. Changes after the RIFF
    /// payload, which its size does not count, go after this.
    fn headers(
        &mut self,
        spans: &[Span],
        rest: u64,
        edits: &mut Edits,
        set: u8,
        clear: u8,
    ) -> Result<()> {
        for span in spans.iter().filter(|s| &s.fourcc == b"VP8X") {
            let flags_at = span.start.saturating_add(8);
            if flags_at < span.end
                && let Some([flags]) = self.input.array::<1>(flags_at)?
            {
                edits.push(
                    flags_at..flags_at.saturating_add(1),
                    Pieces::from(alloc::vec![(flags | set) & !clear]),
                );
            }
        }
        // The RIFF header, with the size of what follows it: the chunks
        // with every change made (a header cut short has none).
        let body = rest
            .max(12)
            .saturating_sub(12)
            .saturating_add_signed(edits.shift(u64::MAX));
        let riff_size =
            u32::try_from(body.saturating_add(4)).map_err(|_| Error::too_large(body, u32::MAX))?;
        let mut header = b"RIFF".to_vec();
        header.extend_from_slice(&riff_size.to_le_bytes());
        header.extend_from_slice(b"WEBP");
        edits.push(0..rest.min(12), Pieces::from(header));
        Ok(())
    }

    /// Where the data of the first chunk with this FourCC (`XMP `, `ICCP`) is.
    /// As for Exif, a truncated file is read as far as it goes.
    fn chunk_range(&mut self, fourcc: &[u8; 4]) -> Result<Option<Range<u64>>> {
        let len = self.input.known_len()?;
        let riff_end = self.checked_riff_end()?;
        let end = riff_end.min(len);
        let mut chunks = Chunks::new(end);
        while let Some(span) = chunks.next(self.input)? {
            if &span.fourcc == fourcc {
                return Ok(Some(span.data.start.min(end)..span.data.end.min(end)));
            }
        }
        Ok(None)
    }
}

/// A chunk holding `payload`, padded to an even length.
fn chunk(fourcc: &[u8; 4], payload: Vec<u8>) -> Result<Pieces> {
    let len =
        u32::try_from(payload.len()).map_err(|_| Error::too_large(payload.len(), u32::MAX))?;
    let odd = len % 2 == 1;
    let mut header = fourcc.to_vec();
    header.extend_from_slice(&len.to_le_bytes());
    let mut chunk = Pieces::from(header);
    chunk.bytes(payload);
    if odd {
        chunk.bytes([0]);
    }
    Ok(chunk)
}

impl<'a, I: Input> Container<'a, I> for WebP<'a, I> {
    fn open(input: &'a mut I, _: crate::Limits) -> Self {
        Self { input }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// Finds the payload of the first `EXIF` chunk.
    ///
    /// A file shorter than its RIFF size, or a chunk running past the RIFF
    /// payload, is reported as truncated once: at the chunk the payload
    /// ends inside, or where the file ends if that is between two chunks.
    fn locate(&mut self, diagnostics: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
        let Some(mut end) = self.riff_end()? else {
            return Ok(Located::new(Format::WebP, None, Encoding::Raw));
        };
        // The RIFF size counts from offset 8. Trust the smaller of it and the file.
        let mut short = None;
        if let Some(len) = self.input.len()?
            && len < end
        {
            short = Some(len);
            end = len;
        }
        let mut found: Option<Range<u64>> = None;
        let mut cut = None;
        let mut chunks = Chunks::new(end);
        while let Some(span) = chunks.next(self.input)? {
            if span.data.end > end {
                cut = Some(span.start);
            }
            if &span.fourcc != b"EXIF" {
                continue;
            }
            if found.is_none() {
                found = Some(span.data.start..span.data.end.min(end));
            } else {
                diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(span.start));
            }
        }
        if let Some(at) = cut.or(chunks.cut).or(short) {
            diagnostics.truncated(at);
        }
        Ok(Located::new(Format::WebP, found, Encoding::Raw))
    }

    /// Plans replacing the `EXIF` chunk with one holding `tiff`, or removing it
    /// when `tiff` is `None`, keeping the `VP8X` EXIF flag in step. A
    /// simple-format file (a bare `VP8 ` or `VP8L` chunk) gains a `VP8X`
    /// header with the canvas size read from the bitstream, since only the
    /// extended format can carry Exif. A new `EXIF` chunk goes before `XMP `,
    /// or last. Everything else is copied verbatim. Only chunk headers, the
    /// `VP8X` flags and the first bytes of the bitstream are read.
    fn splice(&mut self, tiff: Option<Vec<u8>>) -> Result<Pieces> {
        let len = self.input.known_len()?;
        let (spans, rest) = self.spans(len)?;
        let writing = tiff.is_some();
        let new_chunk = tiff.map(|t| chunk(b"EXIF", t)).transpose()?;
        let mut edits = Edits::default();

        // A simple file has to become extended to carry Exif.
        if writing && !spans.iter().any(|s| &s.fourcc == b"VP8X") {
            // A simple file starts with its bitstream chunk. Anything else
            // without VP8X is not a layout we can extend safely.
            let first = match spans.first() {
                Some(span) => self.canvas(span)?,
                None => None,
            };
            let (width, height, alpha) = first.ok_or(Error::Unsupported {
                what: "WebP without VP8X whose first chunk is not an image bitstream with a canvas size",
            })?;
            let flags = FLAG_EXIF | if alpha { FLAG_ALPHA } else { 0 };
            let w = width.saturating_sub(1).to_le_bytes();
            let h = height.saturating_sub(1).to_le_bytes();
            let payload = alloc::vec![flags, 0, 0, 0, w[0], w[1], w[2], h[0], h[1], h[2]];
            edits.push(12..12, chunk(b"VP8X", payload)?);
        }
        for span in spans.iter().filter(|s| &s.fourcc == b"EXIF") {
            edits.remove(span.start..span.end);
        }
        if let Some(new_chunk) = new_chunk {
            // Where the old `EXIF` chunk was, or else before `XMP `, or last.
            let at = spans
                .iter()
                .find(|s| &s.fourcc == b"EXIF")
                .or_else(|| spans.iter().find(|s| &s.fourcc == b"XMP "))
                .map_or(rest, |s| s.start);
            // A chunk starts at an even offset: after a zero byte if the
            // output before it is of odd length.
            let mut unit = Pieces::default();
            if at.saturating_add_signed(edits.shift(at)) % 2 == 1 {
                unit.bytes([0]);
            }
            unit.extend(new_chunk);
            edits.push(at..at, unit);
        }
        let (set, clear) = if writing {
            (FLAG_EXIF, 0)
        } else {
            (0, FLAG_EXIF)
        };
        self.headers(&spans, rest, &mut edits, set, clear)?;
        Ok(edits.apply(len))
    }

    /// The metadata blocks of a WebP: its chunks but those that make up the
    /// image (`VP8X`, the bitstreams, `ALPH`, `ANIM` and `ANMF`), then the
    /// bytes after the RIFF payload. Only chunk headers are read.
    fn blocks(&mut self) -> Result<Vec<Block>> {
        let len = self.input.known_len()?;
        let (spans, rest) = self.spans(len)?;
        let mut blocks: Vec<Block> = spans
            .iter()
            .filter(|span| !IMAGE.contains(&&span.fourcc))
            .map(|span| Block {
                kind: match &span.fourcc {
                    b"EXIF" => BlockKind::Exif,
                    b"XMP " => BlockKind::Xmp,
                    b"ICCP" => BlockKind::Icc,
                    other => BlockKind::WebPChunk(*other),
                },
                range: span.start..span.end,
            })
            .collect();
        blocks.extend(Block::trailer(rest, len));
        Ok(blocks)
    }

    /// Cuts the `removed` chunks out with their padding, clears the `VP8X`
    /// flag of a kind of chunk (ICC, Exif, XMP) none of which is left, and
    /// gives the RIFF header its new size. Bytes after the RIFF payload go
    /// last, as its size does not count them.
    fn remove_blocks(&mut self, _listed: &[Block], removed: &[Block]) -> Result<Pieces> {
        let len = self.input.known_len()?;
        let (spans, rest) = self.spans(len)?;
        // Looked up by start, sorted, so stripping many chunks stays
        // linearithmic.
        let mut starts: Vec<u64> = removed.iter().map(|b| b.range.start).collect();
        starts.sort_unstable();
        let gone = |span: &Span| starts.binary_search(&span.start).is_ok();
        let mut edits = Edits::default();
        for span in spans.iter().filter(|s| gone(s)) {
            edits.remove(span.start..span.end);
        }
        let mut clear = 0;
        for (fourcc, flag) in FLAGGED {
            let mut of_kind = spans.iter().filter(|s| &s.fourcc == fourcc);
            if of_kind.clone().any(gone) && of_kind.all(gone) {
                clear |= flag;
            }
        }
        self.headers(&spans, rest, &mut edits, 0, clear)?;
        if let Some(trailer) = removed.iter().find(|b| b.kind == BlockKind::Trailer) {
            edits.remove(trailer.range.clone());
        }
        Ok(edits.apply(len))
    }

    fn xmp(&mut self) -> Result<Option<Payload>> {
        Ok(self.chunk_range(b"XMP ")?.map(Payload::plain))
    }

    fn icc(&mut self) -> Result<Option<Payload>> {
        Ok(self.chunk_range(b"ICCP")?.map(Payload::plain))
    }
}

#[cfg(test)]
mod tests;
