//! WebP: Exif lives in the `EXIF` chunk of the RIFF container.

use alloc::vec::Vec;
use core::ops::Range;

use super::dispatch::Container;
use super::extras::payload::Payload;
use super::pieces::{Pieces, Splice};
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
}

/// `VP8X` flag bits.
const FLAG_EXIF: u8 = 0x08;
const FLAG_ALPHA: u8 = 0x10;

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
        let Some([f0, f1, f2, f3, l0, l1, l2, l3]) = input.array::<8>(at)? else {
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
        let Some(riff_end) = self.riff_end()? else {
            return Err(Error::malformed(0, "not a WebP"));
        };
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

    /// Where the data of the first chunk with this FourCC (`XMP `, `ICCP`) is.
    /// As for Exif, a truncated file is read as far as it goes.
    fn chunk_range(&mut self, fourcc: &[u8; 4]) -> Result<Option<Range<u64>>> {
        let len = self.input.known_len()?;
        let Some(riff_end) = self.riff_end()? else {
            return Err(Error::malformed(0, "not a WebP"));
        };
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

fn chunk(fourcc: &[u8; 4], payload: &[u8]) -> Result<Vec<u8>> {
    let len = u32::try_from(payload.len()).map_err(|_| Error::TooLarge {
        size: payload.len(),
        max: u32::MAX as usize,
    })?;
    let mut out = Vec::with_capacity(payload.len().saturating_add(9));
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    Ok(out)
}

impl<'a, I: Input> Container<'a, I> for WebP<'a, I> {
    fn open(input: &'a mut I) -> Self {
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
    fn plan(&mut self, tiff: Option<&[u8]>) -> Result<Pieces> {
        let len = self.input.known_len()?;
        let (spans, rest) = self.spans(len)?;
        let new_chunk = tiff.map(|t| chunk(b"EXIF", t)).transpose()?;
        let target = spans.iter().position(|s| &s.fourcc == b"EXIF");
        let has_vp8x = spans.iter().any(|s| &s.fourcc == b"VP8X");

        // A simple file has to become extended to carry Exif.
        let new_vp8x = match (&new_chunk, has_vp8x) {
            (Some(_), false) => {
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
                Some(chunk(
                    b"VP8X",
                    &[flags, 0, 0, 0, w[0], w[1], w[2], h[0], h[1], h[2]],
                )?)
            }
            _ => None,
        };
        let insert_at = match (target, &new_chunk) {
            (None, Some(_)) => Some(
                spans
                    .iter()
                    .position(|s| &s.fourcc == b"XMP ")
                    .unwrap_or(spans.len()),
            ),
            _ => None,
        };

        let writing = new_chunk.is_some();
        let mut splice = Splice::new(target.or(insert_at), new_chunk).padded();
        let mut body = Pieces::default();
        if let Some(vp8x) = new_vp8x {
            body.bytes(vp8x);
        }
        for (index, span) in spans.iter().enumerate() {
            splice.at(index, &mut body);
            // The target is an `EXIF` chunk too.
            if &span.fourcc == b"EXIF" {
                continue;
            }
            let flags_at = span.start.saturating_add(8);
            match self.input.array::<1>(flags_at)? {
                Some([flags]) if &span.fourcc == b"VP8X" && flags_at < span.end => {
                    let flags = if writing {
                        flags | FLAG_EXIF
                    } else {
                        flags & !FLAG_EXIF
                    };
                    body.copy(span.start..flags_at);
                    body.bytes([flags]);
                    body.copy(flags_at.saturating_add(1)..span.end);
                }
                _ => body.copy(span.start..span.end),
            }
        }
        splice.rest(&mut body);

        let riff_size =
            u32::try_from(body.len().saturating_add(4)).map_err(|_| Error::TooLarge {
                size: usize::try_from(body.len()).unwrap_or(usize::MAX),
                max: u32::MAX as usize,
            })?;
        let mut out = Pieces::default();
        let mut header = b"RIFF".to_vec();
        header.extend_from_slice(&riff_size.to_le_bytes());
        header.extend_from_slice(b"WEBP");
        out.bytes(header);
        out.extend(body);
        out.copy(rest..len);
        Ok(out)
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
