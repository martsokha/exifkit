//! PNG: Exif lives in the `eXIf` chunk (PNG 3rd edition), or in older files
//! in a "Raw profile type exif" text chunk written by ImageMagick.

use alloc::vec::Vec;
use core::ops::Range;

use super::blocks::{Block, BlockKind};
use super::dispatch::Container;
use super::extras::payload::Payload;
use super::pieces::Pieces;
use super::{Encoding, Format, Input, Located};
use crate::container::InputExt;
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};

const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
/// Largest chunk length the PNG spec allows.
const MAX_CHUNK: u32 = 0x7FFF_FFFF;
/// Text-chunk keywords that carry Exif as a hex "raw profile".
const RAW_PROFILE_KEYWORDS: &[&[u8]] = &[b"Raw profile type exif", b"Raw profile type APP1"];

/// CRC-32 (ISO 3309), as PNG uses it. The table is built at compile time.
// Indexing runs during const evaluation: an out-of-range index would be a
// compile error, never a runtime panic.
#[allow(clippy::indexing_slicing)]
pub(crate) const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

/// A CRC-32 computed as bytes arrive.
struct Crc32(u32);

impl Crc32 {
    const fn new() -> Self {
        Self(0xFFFF_FFFF)
    }

    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            let index = usize::from((self.0 as u8) ^ byte);
            self.0 = CRC_TABLE.get(index).copied().unwrap_or(0) ^ (self.0 >> 8);
        }
    }

    const fn finish(&self) -> u32 {
        self.0 ^ 0xFFFF_FFFF
    }
}

/// Computes the CRC-32 of the given byte runs, as one stream.
pub(crate) fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = Crc32::new();
    for part in parts {
        crc.update(part);
    }
    crc.finish()
}

struct Chunk {
    kind: [u8; 4],
    data: Range<u64>,
    crc: Option<u32>,
}

impl Chunk {
    /// Verifies a chunk's CRC, reporting a mismatch as a warning.
    fn check_crc(&self, input: &mut impl Input, diagnostics: &mut Diagnostics) -> Result<()> {
        let Some(expected) = self.crc else {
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

    /// If a text chunk carries an Exif raw profile, returns how to decode it.
    fn raw_profile(&self, input: &mut impl Input) -> Result<Option<Encoding>> {
        self.raw_profile_with(input, RAW_PROFILE_KEYWORDS)
    }

    /// If a text chunk is a raw profile under one of `keywords`, returns how to
    /// decode it.
    fn raw_profile_with(
        &self,
        input: &mut impl Input,
        keywords: &[&[u8]],
    ) -> Result<Option<Encoding>> {
        let longest = keywords.iter().map(|k| k.len()).max().unwrap_or(0);
        let mut head = [0u8; 32];
        let available = usize::try_from(self.data.end.saturating_sub(self.data.start)).unwrap_or(0);
        let head = head.get_mut(..available.min(32)).unwrap_or_default();
        if head.len() <= longest || !input.read_at(self.data.start, head)? {
            return Ok(None);
        }
        let Some(keyword) = keywords
            .iter()
            .find(|k| head.starts_with(k) && head.get(k.len()) == Some(&0))
        else {
            return Ok(None);
        };
        let after = keyword.len().saturating_add(1);
        Ok(match &self.kind {
            b"tEXt" => Some((false, after)),
            // compression method byte (0 = zlib)
            b"zTXt" => Some((true, after.saturating_add(1))),
            // compression flag, method, then language and translated keyword (NUL-terminated)
            b"iTXt" => {
                let flag = head.get(after).copied().unwrap_or(0) == 1;
                let fields = self
                    .data
                    .start
                    .saturating_add(u64::try_from(after).unwrap_or(u64::MAX))
                    .saturating_add(2);
                text_start(input, fields, self.data.end)?.map(|start| {
                    let offset = start.saturating_sub(self.data.start);
                    (flag, usize::try_from(offset).unwrap_or(usize::MAX))
                })
            }
            _ => None,
        }
        .map(|(compressed, text_offset)| Encoding::PngRawProfile {
            compressed,
            text_offset: u32::try_from(text_offset).unwrap_or(u32::MAX),
        }))
    }

    /// Whether a raw profile's payload is Exif: `Some(true)` or
    /// `Some(false)` once its first bytes are decoded, `None` if they
    /// cannot be. Only the start of the profile is read and decoded, enough
    /// for `Exif\0\0` and a TIFF header, so telling a chunk's kind costs
    /// a bounded amount of work, however large the chunk.
    #[cfg(feature = "png-legacy")]
    fn is_exif_payload(&self, input: &mut impl Input, encoding: Encoding) -> Result<Option<bool>> {
        // The profile's header lines and its first hex digits fit well
        // within this, compressed or not.
        const PREFIX: u64 = 64 * 1024;
        let Encoding::PngRawProfile {
            compressed,
            text_offset,
        } = encoding
        else {
            return Ok(None);
        };
        let start = self.data.start.saturating_add(u64::from(text_offset));
        if start >= self.data.end {
            return Ok(None);
        }
        let end = self.data.end.min(start.saturating_add(PREFIX));
        let text = input.read_range(start..end)?;
        Ok(peek_raw_profile(&text, compressed, 10)
            .filter(|head| head.len() >= 4)
            .map(|head| {
                let tiff = head.strip_prefix(b"Exif\0\0").unwrap_or(&head);
                tiff.starts_with(b"II*\0") || tiff.starts_with(b"MM\0*")
            }))
    }

    #[cfg(not(feature = "png-legacy"))]
    fn is_exif_payload(&self, _: &mut impl Input, _: Encoding) -> Result<Option<bool>> {
        Ok(None)
    }
}

/// Finds the Exif payload. `eXIf` wins over a legacy raw profile; any
/// further Exif source is reported as [`DiagnosticKind::DuplicateExif`].
pub(super) fn locate(input: &mut impl Input, diagnostics: &mut Diagnostics) -> Result<Located> {
    let mut found: Option<(Range<u64>, Encoding)> = None;
    let mut legacy: Option<(Range<u64>, Encoding)> = None;
    let mut seen_idat = false;
    let mut at: u64 = 8;
    if input.array::<8>(0)? != Some(SIGNATURE) {
        return Ok(located(None));
    }
    while let Some(chunk) = next_chunk(input, &mut at, diagnostics)? {
        match &chunk.kind {
            b"IDAT" => seen_idat = true,
            b"IEND" => break,
            b"eXIf" => {
                chunk.check_crc(input, diagnostics)?;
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
                if let Some(encoding) = chunk.raw_profile(input)? {
                    if legacy.is_some() {
                        diagnostics.push(
                            Diagnostic::new(DiagnosticKind::DuplicateExif).at(chunk.data.start),
                        );
                    } else {
                        chunk.check_crc(input, diagnostics)?;
                        legacy = Some((chunk.data, encoding));
                    }
                }
            }
            _ => {}
        }
    }
    if found.is_some() && legacy.is_some() {
        diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif));
    }
    Ok(located(found.or(legacy)))
}

fn located(found: Option<(Range<u64>, Encoding)>) -> Located {
    match found {
        Some((range, encoding)) => Located {
            format: Format::Png,
            exif: Some(range),
            encoding,
        },
        None => Located {
            format: Format::Png,
            exif: None,
            encoding: Encoding::Raw,
        },
    }
}

/// Reads the chunk header at `*at` and advances past the chunk.
fn next_chunk(
    input: &mut impl Input,
    at: &mut u64,
    diagnostics: &mut Diagnostics,
) -> Result<Option<Chunk>> {
    let Some([l0, l1, l2, l3, k0, k1, k2, k3]) = input.array::<8>(*at)? else {
        // A clean end of file (no IEND) is common enough to not report;
        // a partial header is a truncation.
        if input.array::<1>(*at)?.is_some() {
            diagnostics.truncated(*at);
        }
        return Ok(None);
    };
    let len = u32::from_be_bytes([l0, l1, l2, l3]);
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
    Ok(Some(Chunk {
        kind: [k0, k1, k2, k3],
        data,
        crc,
    }))
}

/// Where an `iTXt` chunk's text starts, given where its language tag does:
/// past the language tag and the translated keyword, each NUL-terminated
/// and of any length. `None` if the chunk ends first.
fn text_start(input: &mut impl Input, fields: u64, end: u64) -> Result<Option<u64>> {
    let Some(keyword) = past_nul(input, fields, end)? else {
        return Ok(None);
    };
    past_nul(input, keyword, end)
}

/// Just past the first NUL in `from..end`, read in small steps so a field
/// of any length is found in bounded memory. `None` if there is none.
fn past_nul(input: &mut impl Input, from: u64, end: u64) -> Result<Option<u64>> {
    const STEP: u64 = 256;
    let mut buf = [0u8; STEP as usize];
    let mut at = from;
    while at < end {
        let n = usize::try_from(end.saturating_sub(at).min(STEP)).unwrap_or(0);
        let step = buf.get_mut(..n).unwrap_or_default();
        if !input.read_at(at, step)? {
            return Ok(None);
        }
        if let Some(nul) = step.iter().position(|&b| b == 0) {
            return Ok(Some(
                at.saturating_add(u64::try_from(nul).unwrap_or(0))
                    .saturating_add(1),
            ));
        }
        at = at.saturating_add(STEP);
    }
    Ok(None)
}

/// Decodes an ImageMagick raw profile: optional zlib, then
/// `"\n<name>\n<spaces><decimal length>\n<hex, any whitespace>"`.
#[cfg(feature = "png-legacy")]
pub(super) fn decode_raw_profile(
    text: &[u8],
    compressed: bool,
    limit: usize,
) -> Result<alloc::vec::Vec<u8>> {
    use crate::diagnostic::Limit;
    use crate::error::Error;

    let malformed = |reason| Error::Malformed { offset: 0, reason };
    let inflated;
    let text = if compressed {
        inflated = inflate(text, limit)?;
        &inflated[..]
    } else {
        text
    };
    // Skip "\n<name>\n", then read the decimal length.
    let mut lines = text.splitn(4, |&b| b == b'\n');
    let (Some(_), Some(_), Some(len_line), Some(hex)) =
        (lines.next(), lines.next(), lines.next(), lines.next())
    else {
        return Err(malformed("malformed PNG raw profile"));
    };
    let len: usize = core::str::from_utf8(len_line)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| malformed("malformed PNG raw profile length"))?;
    if len > limit {
        return Err(Error::LimitExceeded(Limit::Metadata));
    }
    let mut out = alloc::vec::Vec::with_capacity(len);
    let mut digits = hex.iter().filter(|b| !b.is_ascii_whitespace());
    while out.len() < len {
        let (Some(hi), Some(lo)) = (digits.next(), digits.next()) else {
            return Err(malformed("PNG raw profile shorter than its length"));
        };
        let nibble = |b: u8| char::from(b).to_digit(16);
        let (Some(hi), Some(lo)) = (nibble(*hi), nibble(*lo)) else {
            return Err(malformed("invalid hex in PNG raw profile"));
        };
        out.push(u8::try_from(hi * 16 + lo).unwrap_or(0));
    }
    Ok(out)
}

/// The first `n` bytes of an ImageMagick raw profile, decoded from the
/// start of its text (`text` need not be all of it): for a compressed
/// profile, what inflating that start gives. `None` if the start is not a
/// raw profile; fewer than `n` bytes if it ends sooner.
#[cfg(feature = "png-legacy")]
fn peek_raw_profile(text: &[u8], compressed: bool, n: usize) -> Option<Vec<u8>> {
    // Enough inflated text for the header lines and `n` bytes as hex.
    const INFLATED: usize = 4096;
    let inflated;
    let text = if compressed {
        inflated = match miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(text, INFLATED) {
            Ok(all) => all,
            // A prefix of the stream, or more than the limit: what came out.
            Err(partial) => partial.output,
        };
        &inflated[..]
    } else {
        text
    };
    // Skip "\n<name>\n" and the length line, then decode hex digits.
    let mut lines = text.splitn(4, |&b| b == b'\n');
    let (Some(_), Some(_), Some(_), Some(hex)) =
        (lines.next(), lines.next(), lines.next(), lines.next())
    else {
        return None;
    };
    let nibble = |b: &u8| char::from(*b).to_digit(16);
    let digits: Vec<u32> = hex
        .iter()
        .filter(|b| !b.is_ascii_whitespace())
        .take(n.saturating_mul(2))
        .map(nibble)
        .collect::<Option<_>>()?;
    let (pairs, _) = digits.as_chunks::<2>();
    Some(
        pairs
            .iter()
            .filter_map(|&[hi, lo]| u8::try_from(hi * 16 + lo).ok())
            .collect(),
    )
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

/// Where the XMP packet is: the `iTXt` chunk with keyword
/// `XML:com.adobe.xmp`, or with `png-legacy` an ImageMagick
/// `Raw profile type xmp` text chunk when there is none.
pub(super) fn xmp(input: &mut impl Input, len: u64) -> Result<Option<Payload>> {
    const KEYWORD: &[u8] = b"XML:com.adobe.xmp\0";
    let (spans, _) = spans(input, len)?;
    for span in spans.iter().filter(|s| &s.kind == b"iTXt") {
        // Keyword, NUL, compression flag and method, language, NUL,
        // translated keyword, NUL, then the text.
        let head = span.head(input, KEYWORD.len() + 2)?;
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
        let chunk = Chunk {
            kind: span.kind,
            data: span.data(),
            crc: None,
        };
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
pub(super) fn icc(input: &mut impl Input, len: u64) -> Result<Option<Payload>> {
    let (spans, _) = spans(input, len)?;
    let Some(span) = spans.iter().find(|s| &s.kind == b"iCCP") else {
        return Ok(None);
    };
    // Profile name (1 to 79 bytes), NUL, compression method (0 = zlib),
    // then the data.
    let head = span.head(input, 81)?;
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

/// A chunk as byte offsets into the file: `start..end` covers length,
/// type, data and CRC.
struct Span {
    kind: [u8; 4],
    start: u64,
    end: u64,
}

impl Span {
    /// The first bytes of a chunk's data, up to `max`.
    fn head(&self, input: &mut impl Input, max: usize) -> Result<Vec<u8>> {
        let data = self.data();
        let len = usize::try_from(data.end.saturating_sub(data.start)).unwrap_or(usize::MAX);
        let mut buf = alloc::vec![0u8; len.min(max)];
        Ok(if input.read_at(data.start, &mut buf)? {
            buf
        } else {
            Vec::new()
        })
    }

    /// Whether a text chunk carries an Exif raw profile. `Raw profile type exif`
    /// always does. `Raw profile type APP1` is a generic APP1 container that
    /// can hold XMP too, so it counts only if its payload decodes to Exif;
    /// without `png-legacy` it cannot be decoded and is kept.
    fn is_raw_profile(&self, input: &mut impl Input) -> Result<bool> {
        const EXIF: &[u8; 22] = b"Raw profile type exif\0";
        if !matches!(&self.kind, b"tEXt" | b"zTXt" | b"iTXt") {
            return Ok(false);
        }
        let chunk = Chunk {
            kind: self.kind,
            data: self.data(),
            crc: None,
        };
        let Some(encoding) = chunk.raw_profile(input)? else {
            return Ok(false);
        };
        if input.array::<22>(chunk.data.start)?.as_ref() == Some(EXIF) {
            return Ok(true);
        }
        Ok(chunk.is_exif_payload(input, encoding)? == Some(true))
    }

    /// The chunk's data range (without length, type and CRC).
    fn data(&self) -> Range<u64> {
        self.start.saturating_add(8)..self.end.saturating_sub(4)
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
        let Some([l0, l1, l2, l3, k0, k1, k2, k3]) = input.array::<8>(at)? else {
            return Err(Error::malformed(at, "truncated PNG chunk"));
        };
        let length = u32::from_be_bytes([l0, l1, l2, l3]);
        if length > MAX_CHUNK {
            return Err(Error::malformed(at, "invalid PNG chunk length"));
        }
        let end = at.saturating_add(12).saturating_add(u64::from(length));
        if end > len {
            return Err(Error::malformed(at, "truncated PNG chunk"));
        }
        let kind = [k0, k1, k2, k3];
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

    /// What a text chunk holds, by its keyword.
    fn text_kind(&self, input: &mut impl Input) -> Result<BlockKind> {
        let chunk = Chunk {
            kind: self.kind,
            data: self.data(),
            crc: None,
        };
        // `Raw profile type APP1` holds Exif or XMP, which only decoding
        // tells apart. One this build cannot decode is just text.
        if let Some(encoding) = chunk.raw_profile_with(input, &[b"Raw profile type APP1"])? {
            return Ok(match chunk.is_exif_payload(input, encoding)? {
                Some(true) => BlockKind::Exif,
                Some(false) => BlockKind::Xmp,
                None => BlockKind::Text,
            });
        }
        if self.is_raw_profile(input)? {
            return Ok(BlockKind::Exif);
        }
        // Keywords are 1 to 79 bytes, then NUL.
        let mut head = [0u8; 80];
        let available = usize::try_from(self.end.saturating_sub(self.data().start)).unwrap_or(0);
        let head = head.get_mut(..available.min(80)).unwrap_or_default();
        if !input.read_at(self.data().start, head)? {
            return Ok(BlockKind::Text);
        }
        let keyword = head.split(|&b| b == 0).next().unwrap_or_default();
        Ok(match keyword {
            b"XML:com.adobe.xmp" | b"Raw profile type xmp" => BlockKind::Xmp,
            b"Raw profile type iptc" => BlockKind::Iptc,
            b"Raw profile type 8bim" => BlockKind::Photoshop,
            _ => BlockKind::Text,
        })
    }
}

/// The metadata blocks of a PNG, `len` bytes long: its ancillary chunks
/// through IEND, then the bytes after IEND.
pub(super) fn blocks(input: &mut impl Input, len: u64) -> Result<Vec<Block>> {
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

/// Plans replacing the `eXIf` chunk with one holding `tiff` (inserting it
/// before the first IDAT if there is none), or removing it when `tiff` is
/// `None`. PNG allows one `eXIf`, so extra ones are removed, and legacy
/// raw-profile Exif text chunks are removed too: left in place they would
/// contradict the new data. Everything else is copied verbatim. Only chunk
/// headers and text-chunk keywords are read.
pub(super) fn plan(input: &mut impl Input, len: u64, tiff: Option<&[u8]>) -> Result<Pieces> {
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
    let mut out = Pieces::default();
    out.bytes(SIGNATURE);
    for (index, span) in spans.iter().enumerate() {
        if Some(index) == insert_at
            && let Some(new) = &new_chunk
        {
            out.bytes(new.clone());
        }
        if Some(index) == target {
            if let Some(new) = &new_chunk {
                out.bytes(new.clone());
            }
            continue;
        }
        if &span.kind == b"eXIf" || span.is_raw_profile(input)? {
            continue;
        }
        out.copy(span.start..span.end);
    }
    if insert_at == Some(spans.len())
        && let Some(new) = &new_chunk
    {
        out.bytes(new.clone());
    }
    out.copy(rest..len);
    Ok(out)
}

/// PNG: Exif in an `eXIf` chunk, or a legacy raw-profile text chunk.
pub(crate) struct Png;

impl Container for Png {
    fn locate(input: &mut impl Input, diagnostics: &mut Diagnostics, _: bool) -> Result<Located> {
        locate(input, diagnostics)
    }

    fn plan(input: &mut impl Input, tiff: Option<&[u8]>) -> Result<Pieces> {
        let len = input.known_len()?;
        plan(input, len, tiff)
    }

    fn blocks(input: &mut impl Input) -> Result<Vec<Block>> {
        let len = input.known_len()?;
        blocks(input, len)
    }

    fn xmp(input: &mut impl Input) -> Result<Option<Payload>> {
        let len = input.known_len()?;
        xmp(input, len)
    }

    fn icc(input: &mut impl Input) -> Result<Option<Payload>> {
        let len = input.known_len()?;
        icc(input, len)
    }
}

#[cfg(test)]
pub(crate) mod tests;
