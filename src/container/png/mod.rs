//! PNG: Exif lives in the `eXIf` chunk (PNG 3rd edition), or in older files
//! in a "Raw profile type exif" text chunk written by ImageMagick.

use alloc::vec::Vec;
use core::ops::Range;

use super::blocks::{Block, BlockKind};
use super::dispatch::Container;
use super::extras::payload::Payload;
use super::pieces::{Pieces, Splice};
use super::{Encoding, Format, Input, Located};
use crate::container::InputExt;
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::read::ImageDataScan;

mod crc;
#[cfg(feature = "png-legacy")]
mod profile;
mod text;

use self::crc::{Crc32, crc32};
/// Decodes an ImageMagick raw profile: optional zlib, then
/// `"\n<name>\n<spaces><decimal length>\n<hex, any whitespace>"`.
#[cfg(feature = "png-legacy")]
pub(super) use self::profile::decode as decode_raw_profile;
pub(crate) use self::text::raw_profile_text_cap;
use self::text::text_start;

const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
/// Largest chunk length the PNG spec allows.
const MAX_CHUNK: u32 = 0x7FFF_FFFF;

/// A chunk's type and data (without length, type and CRC): what the
/// lenient walk of [`locate`] and the strict one of [`spans`] both give, the
/// latter through [`Span::chunk`].
struct Chunk {
    kind: [u8; 4],
    data: Range<u64>,
}

impl Chunk {
    /// Verifies a chunk's CRC against `crc`, the one the file stores, if it
    /// has one, reporting a mismatch as a warning.
    fn check_crc(
        &self,
        crc: Option<u32>,
        input: &mut impl Input,
        diagnostics: &mut Diagnostics,
    ) -> Result<()> {
        let Some(expected) = crc else {
            return Ok(());
        };
        // Read in fixed steps, so a chunk of any size is checked in bounded
        // memory, before (and whether or not) its payload is read.
        const STEP: u64 = 64 * 1024;
        let mut crc = Crc32::new();
        crc.update(&self.kind);
        let len = self.data.end.saturating_sub(self.data.start);
        let mut buf = alloc::vec![0u8; usize::try_from(len.min(STEP)).unwrap_or(0)];
        let mut at = self.data.start;
        while at < self.data.end {
            let n = usize::try_from(self.data.end.saturating_sub(at).min(STEP)).unwrap_or(0);
            let step = buf.get_mut(..n).unwrap_or_default();
            // A chunk cut short is reported by the walk; there is no CRC to check.
            if !input.read_at(at, step)? {
                return Ok(());
            }
            crc.update(step);
            at = at.saturating_add(STEP);
        }
        if crc.finish() != expected {
            diagnostics.push(Diagnostic::new(DiagnosticKind::CrcMismatch).at(self.data.start));
        }
        Ok(())
    }
}

/// Finds the Exif payload. `eXIf` wins over a legacy raw profile, and a
/// `Raw profile type exif` over a `Raw profile type APP1` one; any further
/// Exif source is reported as [`DiagnosticKind::DuplicateExif`].
///
/// An APP1 profile may hold XMP, which only decoding its first bytes tells
/// apart, and decoding can fail. So the walk only notes APP1 profiles: the
/// first whose payload is Exif is taken only if nothing else is found, and
/// its decoding errors stand then; otherwise APP1 profiles are checked only
/// to report duplicates, and one that cannot be decoded is not reported.
/// A limit reached telling an APP1 profile's kind leaves it unknown: it is
/// taken, and the reader's own budget decides.
///
/// A `Raw profile type exif` whose header (name and length) is malformed
/// is taken only if nothing else is found, so its error stands then.
pub(super) fn locate(input: &mut impl Input, diagnostics: &mut Diagnostics) -> Result<Located> {
    locate_with_cap(input, diagnostics, text::PROBE_CAP)
}

/// [`locate`], reading at most `cap` bytes of a raw profile's text to tell
/// what it is.
fn locate_with_cap(
    input: &mut impl Input,
    diagnostics: &mut Diagnostics,
    cap: usize,
) -> Result<Located> {
    let mut found: Option<(Range<u64>, Encoding)> = None;
    let mut named: Option<(Range<u64>, Encoding)> = None;
    // The first `Raw profile type exif` whose header is malformed.
    let mut malformed: Option<(Range<u64>, Encoding)> = None;
    // The APP1 raw profiles, with their stored CRCs, in file order.
    let mut app1: Vec<(Chunk, Option<u32>, Encoding)> = Vec::new();
    let mut seen_idat = false;
    let mut at: u64 = 8;
    if input.array::<8>(0)? != Some(SIGNATURE) {
        return Ok(Located::new(Format::Png, None, Encoding::Raw));
    }
    while let Some((chunk, crc)) = next_chunk(input, &mut at, diagnostics)? {
        match &chunk.kind {
            b"IDAT" => seen_idat = true,
            b"IEND" => break,
            b"eXIf" => {
                chunk.check_crc(crc, input, diagnostics)?;
                if found.is_some() {
                    diagnostics
                        .push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(chunk.data.start));
                    continue;
                }
                if seen_idat {
                    // **quirk:** allowed since PNG 3rd edition, but some readers miss it.
                    diagnostics.push(
                        Diagnostic::new(DiagnosticKind::ExifAfterImageData).at(chunk.data.start),
                    );
                }
                found = Some((chunk.data, Encoding::Raw));
            }
            b"tEXt" | b"zTXt" | b"iTXt" => {
                if let Some(encoding) = chunk.exif_profile(input)? {
                    if named.is_some() {
                        diagnostics.push(
                            Diagnostic::new(DiagnosticKind::DuplicateExif).at(chunk.data.start),
                        );
                        continue;
                    }
                    chunk.check_crc(crc, input, diagnostics)?;
                    if chunk.profile_header_is_malformed(input, encoding, cap)? {
                        malformed = malformed.or(Some((chunk.data, encoding)));
                        continue;
                    }
                    named = Some((chunk.data, encoding));
                } else if let Some(encoding) = chunk.app1_profile(input)? {
                    app1.push((chunk, crc, encoding));
                }
            }
            _ => {}
        }
    }
    let mut legacy = named;
    for (chunk, crc, encoding) in app1 {
        if found.is_none() && legacy.is_none() {
            let exif = match chunk.app1_is_exif(input, encoding, cap) {
                Err(Error::LimitExceeded(_)) => true,
                exif => exif?,
            };
            if exif {
                chunk.check_crc(crc, input, diagnostics)?;
                legacy = Some((chunk.data, encoding));
            }
        } else if chunk.app1_is_exif(input, encoding, cap).unwrap_or(false) {
            diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(chunk.data.start));
        }
    }
    let legacy = legacy.or(malformed);
    if found.is_some() && legacy.is_some() {
        diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif));
    }
    Ok(match found.or(legacy) {
        Some((range, encoding)) => Located::new(Format::Png, Some(range), encoding),
        None => Located::new(Format::Png, None, Encoding::Raw),
    })
}

/// The header of the chunk at `at`: its type and its data length. `None`
/// if the file ends first.
fn chunk_header(input: &mut impl Input, at: u64) -> Result<Option<([u8; 4], u32)>> {
    let Some([l0, l1, l2, l3, k0, k1, k2, k3]) = input.array::<8>(at)? else {
        return Ok(None);
    };
    Ok(Some((
        [k0, k1, k2, k3],
        u32::from_be_bytes([l0, l1, l2, l3]),
    )))
}

/// Reads the chunk header at `*at` and advances past the chunk. Returns the
/// chunk and its stored CRC, `None` if the file ends before it.
fn next_chunk(
    input: &mut impl Input,
    at: &mut u64,
    diagnostics: &mut Diagnostics,
) -> Result<Option<(Chunk, Option<u32>)>> {
    let Some((kind, len)) = chunk_header(input, *at)? else {
        // A clean end of file (no IEND) is common enough to not report;
        // a partial header is a truncation.
        if input.array::<1>(*at)?.is_some() {
            diagnostics.truncated(*at);
        }
        return Ok(None);
    };
    if len > MAX_CHUNK {
        diagnostics.truncated(*at);
        return Ok(None);
    }
    let start = at.saturating_add(8);
    let end = start.saturating_add(u64::from(len));
    let crc = input.array::<4>(end)?.map(u32::from_be_bytes);
    if crc.is_none() {
        diagnostics.truncated(*at);
    }
    let mut data = start..end;
    if let Some(file_len) = input.len()? {
        data.end = data.end.min(file_len);
    }
    *at = end.saturating_add(4);
    Ok(Some((Chunk { kind, data }, crc)))
}

/// Inflates zlib data, failing past `limit` output bytes.
#[cfg(feature = "inflate")]
pub(super) fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, limit).map_err(|e| {
        if e.status == miniz_oxide::inflate::TINFLStatus::HasMoreOutput {
            Error::LimitExceeded(crate::diagnostic::Limit::Metadata)
        } else {
            Error::Malformed {
                offset: 0,
                reason: "invalid zlib data in PNG chunk",
            }
        }
    })
}

/// A chunk as byte offsets into the file: `start..end` covers length,
/// type, data and CRC.
struct Span {
    kind: [u8; 4],
    start: u64,
    end: u64,
}

impl Span {
    /// The chunk's data range (without length, type and CRC).
    fn data(&self) -> Range<u64> {
        self.start.saturating_add(8)..self.end.saturating_sub(4)
    }

    /// The chunk's type and data.
    fn chunk(&self) -> Chunk {
        Chunk {
            kind: self.kind,
            data: self.data(),
        }
    }
}

/// Splits a PNG into its chunks, through IEND, reading only chunk headers.
/// Returns them and where the bytes after IEND (copied verbatim) start.
fn spans(input: &mut impl Input, len: u64) -> Result<(Vec<Span>, u64)> {
    if input.array::<8>(0)? != Some(SIGNATURE) {
        return Err(Error::malformed(0, "not a PNG"));
    }
    let mut spans = Vec::new();
    let mut at = 8u64;
    while at < len {
        let Some((kind, length)) = chunk_header(input, at)? else {
            return Err(Error::malformed(at, "truncated PNG chunk"));
        };
        if length > MAX_CHUNK {
            return Err(Error::malformed(at, "invalid PNG chunk length"));
        }
        let end = at.saturating_add(12).saturating_add(u64::from(length));
        if end > len {
            return Err(Error::malformed(at, "truncated PNG chunk"));
        }
        spans.push(Span {
            kind,
            start: at,
            end,
        });
        at = end;
        if &kind == b"IEND" {
            break;
        }
    }
    Ok((spans, at))
}

impl Span {
    /// What metadata this chunk holds, or `None` for a critical chunk (the
    /// image itself). Reads a text chunk's keyword.
    fn kind(&self, input: &mut impl Input) -> Result<Option<BlockKind>> {
        // Critical chunks have an upper-case first letter.
        if self.kind.first().is_some_and(u8::is_ascii_uppercase) {
            return Ok(None);
        }
        Ok(Some(match &self.kind {
            b"eXIf" => BlockKind::Exif,
            b"iCCP" => BlockKind::Icc,
            b"tIME" => BlockKind::Time,
            b"tEXt" | b"zTXt" | b"iTXt" => self.text_kind(input)?,
            kind => BlockKind::PngChunk(*kind),
        }))
    }
}

/// An `eXIf` chunk holding `tiff`.
fn exif_chunk(tiff: &[u8]) -> Result<Vec<u8>> {
    let len = u32::try_from(tiff.len())
        .ok()
        .filter(|&len| len <= MAX_CHUNK)
        .ok_or(Error::TooLarge {
            size: tiff.len(),
            max: MAX_CHUNK as usize,
        })?;
    let mut chunk = Vec::with_capacity(tiff.len().saturating_add(12));
    chunk.extend_from_slice(&len.to_be_bytes());
    chunk.extend_from_slice(b"eXIf");
    chunk.extend_from_slice(tiff);
    chunk.extend_from_slice(&crc32(&[b"eXIf", tiff]).to_be_bytes());
    Ok(chunk)
}

/// PNG: Exif in an `eXIf` chunk, or a legacy raw-profile text chunk.
pub(crate) struct Png;

impl Container for Png {
    fn locate(
        input: &mut impl Input,
        diagnostics: &mut Diagnostics,
        _: ImageDataScan,
    ) -> Result<Located> {
        locate(input, diagnostics)
    }

    /// Plans replacing the `eXIf` chunk with one holding `tiff` (inserting it
    /// before the first IDAT if there is none), or removing it when `tiff` is
    /// `None`. PNG allows one `eXIf`, so extra ones are removed, and legacy
    /// raw-profile Exif text chunks are removed too: left in place they would
    /// contradict the new data. Everything else is copied verbatim. Chunk
    /// headers and text-chunk keywords are read; with `png-legacy`, so is
    /// the start of a `Raw profile type APP1` payload, decoded to tell Exif
    /// from other data, which fails with [`Error::LimitExceeded`] if that
    /// start lies past the default
    /// [`Limits::max_metadata`](field@crate::Limits::max_metadata)'s cap on
    /// a profile's text. Without it, such a chunk is kept.
    fn plan(input: &mut impl Input, tiff: Option<&[u8]>) -> Result<Pieces> {
        let len = input.known_len()?;
        let (spans, rest) = spans(input, len)?;
        let new_chunk = tiff.map(exif_chunk).transpose()?;
        let target = spans.iter().position(|s| &s.kind == b"eXIf");
        let insert_at = match (target, &new_chunk) {
            (None, Some(_)) => Some(
                spans
                    .iter()
                    .position(|s| &s.kind == b"IDAT" || &s.kind == b"IEND")
                    .unwrap_or(spans.len()),
            ),
            _ => None,
        };
        let mut splice = Splice::new(target.or(insert_at), new_chunk);
        let mut out = Pieces::default();
        out.bytes(SIGNATURE);
        for (index, span) in spans.iter().enumerate() {
            splice.at(index, &mut out);
            // The target is an `eXIf` chunk too.
            if &span.kind == b"eXIf" || span.chunk().is_raw_profile(input)? {
                continue;
            }
            out.copy(span.start..span.end);
        }
        splice.rest(&mut out);
        out.copy(rest..len);
        Ok(out)
    }

    /// The metadata blocks of a PNG: its ancillary chunks through IEND,
    /// then the bytes after IEND.
    fn blocks(input: &mut impl Input) -> Result<Vec<Block>> {
        let len = input.known_len()?;
        let (spans, rest) = spans(input, len)?;
        let mut blocks = Vec::new();
        for span in &spans {
            if let Some(kind) = span.kind(input)? {
                blocks.push(Block {
                    kind,
                    range: span.start..span.end,
                });
            }
        }
        if rest < len {
            blocks.push(Block {
                kind: BlockKind::Trailer,
                range: rest..len,
            });
        }
        Ok(blocks)
    }

    /// Where the XMP packet is: the `iTXt` chunk with keyword
    /// `XML:com.adobe.xmp`, or with `png-legacy` an ImageMagick
    /// `Raw profile type xmp` text chunk when there is none.
    fn xmp(input: &mut impl Input) -> Result<Option<Payload>> {
        let len = input.known_len()?;
        const KEYWORD: &[u8] = b"XML:com.adobe.xmp\0";
        let (spans, _) = spans(input, len)?;
        for span in spans.iter().filter(|s| &s.kind == b"iTXt") {
            // Keyword, NUL, compression flag and method, language, NUL,
            // translated keyword, NUL, then the text.
            let mut buf = [0u8; KEYWORD.len() + 2];
            let head = input.head(span.data(), &mut buf)?.unwrap_or_default();
            let Some(&[flag, _method]) = head.strip_prefix(KEYWORD) else {
                continue;
            };
            let data = span.data();
            let fields = data.start.saturating_add(KEYWORD.len() as u64 + 2);
            let Some(start) = text_start(input, fields, data.end)? else {
                continue;
            };
            let range = start..data.end;
            return Ok(Some(match flag {
                0 => Payload::plain(range),
                _ => Payload::Zlib {
                    range,
                    what: "compressed PNG XMP (enable the `inflate` feature)",
                },
            }));
        }
        // **quirk:** ImageMagick stores XMP as a hex raw profile, like its
        // legacy Exif profiles.
        #[cfg(feature = "png-legacy")]
        for span in spans
            .iter()
            .filter(|s| matches!(&s.kind, b"tEXt" | b"zTXt" | b"iTXt"))
        {
            let chunk = span.chunk();
            if let Some(Encoding::PngRawProfile {
                compressed,
                text_offset,
            }) = chunk.raw_profile_with(input, &[b"Raw profile type xmp"])?
            {
                let start = chunk.data.start.saturating_add(u64::from(text_offset));
                return Ok(Some(Payload::RawProfile {
                    range: start..chunk.data.end,
                    compressed,
                }));
            }
        }
        Ok(None)
    }

    /// Where the ICC profile is: the `iCCP` chunk, zlib-compressed.
    fn icc(input: &mut impl Input) -> Result<Option<Payload>> {
        let len = input.known_len()?;
        let (spans, _) = spans(input, len)?;
        let Some(span) = spans.iter().find(|s| &s.kind == b"iCCP") else {
            return Ok(None);
        };
        // Profile name (1 to 79 bytes), NUL, compression method (0 = zlib),
        // then the data.
        let mut buf = [0u8; 81];
        let head = input.head(span.data(), &mut buf)?.unwrap_or_default();
        let Some(name) = head
            .iter()
            .position(|&b| b == 0)
            .filter(|&nul| head.get(nul.saturating_add(1)) == Some(&0))
        else {
            return Err(Error::malformed(span.start, "invalid iCCP chunk"));
        };
        let start = span
            .data()
            .start
            .saturating_add(u64::try_from(name.saturating_add(2)).unwrap_or(u64::MAX));
        Ok(Some(Payload::Zlib {
            range: start..span.data().end,
            what: "PNG ICC profile (enable the `inflate` feature)",
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests;
