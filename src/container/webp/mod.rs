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

    /// The header of the chunk at `at`: its FourCC and its data length
    /// (without the padding byte). `None` if the file ends first.
    fn chunk_header(&mut self, at: u64) -> Result<Option<([u8; 4], u64)>> {
        let Some([f0, f1, f2, f3, l0, l1, l2, l3]) = self.input.array::<8>(at)? else {
            return Ok(None);
        };
        Ok(Some((
            [f0, f1, f2, f3],
            u64::from(u32::from_le_bytes([l0, l1, l2, l3])),
        )))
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
        let mut at = 12u64;
        while at < riff_end {
            let Some((fourcc, length)) = self.chunk_header(at)? else {
                return Err(Error::malformed(at, "truncated WebP chunk"));
            };
            let data_start = at.saturating_add(8);
            let data_end = data_start.saturating_add(length);
            let end = data_end.saturating_add(length & 1).min(riff_end);
            if data_end > riff_end {
                return Err(Error::malformed(at, "truncated WebP chunk"));
            }
            spans.push(Span {
                fourcc,
                start: at,
                data: data_start..data_end,
                end,
            });
            at = end.max(data_end);
        }
        Ok((spans, riff_end))
    }

    /// Where the data of the first chunk with this FourCC (`XMP `, `ICCP`) is.
    fn chunk_range(&mut self, fourcc: &[u8; 4]) -> Result<Option<Range<u64>>> {
        let len = self.input.known_len()?;
        let (spans, _) = self.spans(len)?;
        Ok(spans
            .iter()
            .find(|s| &s.fourcc == fourcc)
            .map(|s| s.data.clone()))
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
    fn locate(&mut self, diagnostics: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
        let Some(mut end) = self.riff_end()? else {
            return Ok(Located::new(Format::WebP, None, Encoding::Raw));
        };
        // The RIFF size counts from offset 8. Trust the smaller of it and the file.
        if let Some(len) = self.input.len()?
            && len < end
        {
            diagnostics.truncated(len);
            end = len;
        }
        let mut at: u64 = 12;
        let mut found: Option<Range<u64>> = None;
        while at < end {
            let Some((fourcc, len)) = self.chunk_header(at)? else {
                diagnostics.truncated(at);
                break;
            };
            let data = at.saturating_add(8);
            let data_end = data.saturating_add(len);
            if &fourcc == b"EXIF" {
                let range = data..data_end.min(end);
                if data_end > end {
                    diagnostics.truncated(at);
                }
                if found.is_none() {
                    found = Some(range);
                } else {
                    diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(at));
                }
            }
            // Chunks are padded to an even length.
            at = data_end.saturating_add(len & 1);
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
