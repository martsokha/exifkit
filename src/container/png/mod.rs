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

/// The [`Error::Unsupported`] for a raw profile without `png-legacy`.
pub(super) const RAW_PROFILE_DISABLED: &str =
    "legacy PNG Exif text chunk (enable the `png-legacy` feature)";

/// [`decode_raw_profile`] without `png-legacy`: always unsupported.
#[cfg(not(feature = "png-legacy"))]
pub(super) const fn decode_raw_profile(_: &[u8], _: bool, _: usize) -> Result<Vec<u8>> {
    Err(Error::Unsupported {
        what: RAW_PROFILE_DISABLED,
    })
}

const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
/// Largest chunk length the PNG spec allows.
const MAX_CHUNK: u32 = 0x7FFF_FFFF;

/// PNG: Exif in an `eXIf` chunk, or a legacy raw-profile text chunk.
pub(crate) struct Png<'a, I> {
    input: &'a mut I,
}

/// A chunk's type, data (without length, type and CRC), and where it
/// starts: where its diagnostics are reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chunk {
    kind: [u8; 4],
    data: Range<u64>,
    start: u64,
}

impl Chunk {
    /// Checks the chunk in `input` against `stored`, its CRC as the file
    /// has it, reporting a mismatch as a warning. The chunk is read in
    /// fixed steps, so one of any size is checked in bounded memory; one cut
    /// short (reported by the walk) has no CRC to check.
    pub(crate) fn check_crc(
        &self,
        stored: Option<u32>,
        input: &mut impl Input,
        diagnostics: &mut Diagnostics,
    ) -> Result<()> {
        const STEP: u64 = 64 * 1024;
        let Some(stored) = stored else {
            return Ok(());
        };
        let mut crc = Crc32::new();
        crc.update(&self.kind);
        let len = self.data.end.saturating_sub(self.data.start);
        let mut buf = alloc::vec![0u8; usize::try_from(len.min(STEP)).unwrap_or(0)];
        let read = input.for_each_step(self.data.clone(), &mut buf, |_, step| {
            crc.update(step);
            true
        })?;
        if read && crc.finish() != stored {
            diagnostics.push(Diagnostic::new(DiagnosticKind::CrcMismatch).at(self.start));
        }
        Ok(())
    }
}

/// Telling raw profiles apart within one budget of text read, for one
/// operation: made by [`Png::probe`], it reads the PNG's input, and every
/// profile it decodes takes its text from the same budget, none read once
/// the budget is spent. However many profiles a file has, telling them
/// apart costs at most one profile's worth.
struct Probe<'a, I> {
    png: Png<'a, I>,
    /// How much more text may be read.
    #[cfg_attr(
        not(feature = "png-legacy"),
        allow(dead_code, reason = "only `png-legacy` decodes raw profiles")
    )]
    budget: usize,
}

/// An Exif `Raw profile type APP1`, read if the chosen
/// `Raw profile type exif` turns out malformed; its CRC is checked then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fallback {
    /// The profile's payload.
    pub(crate) located: Located,
    /// Its chunk, and the CRC the file stores for it, if any.
    pub(crate) chunk: Chunk,
    pub(crate) crc: Option<u32>,
    /// Where the chunk of the chosen profile starts: where the
    /// [`DiagnosticKind::DuplicateExif`] is reported if this one is read.
    pub(crate) chosen_at: u64,
}

/// A raw profile noted by [`Png::locate_with_cap`]'s walk: the chunk, its
/// stored CRC, and how to decode it.
type Noted = (Chunk, Option<u32>, Encoding);

impl<I: Input> Png<'_, I> {
    /// Finds the Exif payload. `eXIf` wins over a legacy raw profile, and a
    /// `Raw profile type exif` over a `Raw profile type APP1` one. Further
    /// sources known to be Exif without decoding them, `eXIf` chunks and
    /// `Raw profile type exif` ones, are reported as
    /// [`DiagnosticKind::DuplicateExif`].
    ///
    /// The walk only notes raw profiles; they are decoded only if there is
    /// no `eXIf` chunk, and only until one is chosen, never to report a
    /// duplicate. All of them share one budget of `cap` bytes of text read
    /// ([`PROBE_CAP`] for [`Png::locate`](Container::locate)), so however
    /// many a file has, choosing costs at most one profile's worth.
    ///
    /// A `Raw profile type exif` whose header (name and length) is malformed
    /// is taken only if nothing else is found, so its error stands then; one
    /// not proven malformed within the budget is taken.
    ///
    /// An APP1 profile may hold XMP, which only decoding its first bytes
    /// tells apart, and decoding can fail. So the first whose payload is
    /// Exif is taken only if no `Raw profile type exif` is, and its decoding
    /// errors stand then. A limit reached telling an APP1 profile's kind
    /// leaves it unknown: it is taken, and the reader's own budget decides.
    ///
    /// [`PROBE_CAP`]: text::PROBE_CAP
    fn locate_with_cap(&mut self, diagnostics: &mut Diagnostics, cap: usize) -> Result<Located> {
        let mut found: Option<Range<u64>> = None;
        // The raw profiles, in file order.
        let mut named: Vec<Noted> = Vec::new();
        let mut app1: Vec<Noted> = Vec::new();
        let mut seen_idat = false;
        if self.input.array::<8>(0)? != Some(SIGNATURE) {
            return Ok(Located::new(Format::Png, None, Encoding::Raw));
        }
        let mut chunks = Chunks::new(self.input.len()?);
        while let Some(span) = chunks.next(self.input)? {
            let crc = self
                .input
                .array::<4>(span.crc_at())?
                .map(u32::from_be_bytes);
            if crc.is_none() {
                diagnostics.truncated(span.start);
            }
            // The data as far as the file goes.
            let mut chunk = span.chunk();
            if let Some(len) = chunks.len {
                chunk.data.end = chunk.data.end.min(len);
            }
            match &chunk.kind {
                b"IDAT" => seen_idat = true,
                b"eXIf" => {
                    chunk.check_crc(crc, self.input, diagnostics)?;
                    if found.is_some() {
                        diagnostics
                            .push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(chunk.start));
                        continue;
                    }
                    if seen_idat {
                        // **quirk:** allowed since PNG 3rd edition, but some readers miss it.
                        diagnostics.push(
                            Diagnostic::new(DiagnosticKind::ExifAfterImageData).at(chunk.start),
                        );
                    }
                    found = Some(chunk.data);
                }
                b"tEXt" | b"zTXt" | b"iTXt" => {
                    if let Some(encoding) = self.raw_profile(&chunk, &[text::EXIF_KEYWORD])? {
                        named.push((chunk, crc, encoding));
                    } else if let Some(encoding) =
                        self.raw_profile(&chunk, &[text::APP1_KEYWORD])?
                    {
                        app1.push((chunk, crc, encoding));
                    }
                }
                _ => {}
            }
        }
        // A clean end of file (no IEND) is common enough to not report; a
        // partial header, or a length the spec does not allow, is a
        // truncation.
        if let Some(End::Broken { at, .. }) = chunks.end {
            diagnostics.truncated(at);
        }
        if let Some(range) = found {
            for (chunk, ..) in &named {
                diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(chunk.start));
            }
            return Ok(Located::new(Format::Png, Some(range), Encoding::Raw));
        }
        Ok(self
            .probe(cap)
            .choose_profile(diagnostics, named, app1)?
            .unwrap_or(Located::new(Format::Png, None, Encoding::Raw)))
    }
}

impl<I: Input> Probe<'_, I> {
    /// Chooses among the raw profiles of a PNG with no `eXIf` chunk,
    /// decoding them in order, `named` (`Raw profile type exif`) first,
    /// until one is chosen. Returns where its payload is, having checked its
    /// CRC, with, for a `Raw profile type exif` (whose header alone was
    /// checked), the first `Raw profile type APP1` told Exif within the same
    /// budget (or not told apart by its end) as the
    /// [`fallback`](Located::fallback), to read should the chosen one turn
    /// out malformed.
    fn choose_profile(
        &mut self,
        diagnostics: &mut Diagnostics,
        named: Vec<Noted>,
        app1: Vec<Noted>,
    ) -> Result<Option<Located>> {
        let mut named = named.into_iter();
        // The first `Raw profile type exif` whose header is malformed.
        let mut malformed: Option<Noted> = None;
        let mut chosen: Option<Noted> = None;
        for (chunk, crc, encoding) in named.by_ref() {
            if self.profile_header_is_malformed(&chunk, encoding)? {
                malformed = malformed.or(Some((chunk, crc, encoding)));
                continue;
            }
            chosen = Some((chunk, crc, encoding));
            break;
        }
        if chosen.is_some() {
            for (chunk, ..) in named {
                diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(chunk.start));
            }
        }
        // The first APP1 profile told Exif: the choice without a named one,
        // else the fallback should the named one turn out malformed.
        let mut exif_app1 = None;
        for (chunk, crc, encoding) in app1 {
            let exif = match self.is_exif_payload(&chunk, encoding) {
                Err(Error::LimitExceeded(_)) => true,
                // Beside a chosen profile, an APP1 one is only a fallback:
                // failing to tell it does not fail the read.
                Err(_) if chosen.is_some() => break,
                // Without `png-legacy` it cannot be decoded, and counts as
                // Exif, as it always has.
                exif => exif?.unwrap_or(!cfg!(feature = "png-legacy")),
            };
            if exif {
                exif_app1 = Some((chunk, crc, encoding));
                break;
            }
        }
        let fallback = if let Some((chosen, ..)) = &chosen {
            exif_app1.map(|(chunk, crc, encoding)| Fallback {
                located: Located::new(Format::Png, Some(chunk.data.clone()), encoding)
                    .held_by(chunk.start),
                chunk,
                crc,
                chosen_at: chosen.start,
            })
        } else {
            chosen = exif_app1;
            None
        };
        let Some((chunk, crc, encoding)) = chosen.or(malformed) else {
            return Ok(None);
        };
        chunk.check_crc(crc, self.png.input, diagnostics)?;
        Ok(Some(Located {
            fallback: fallback.map(alloc::boxed::Box::new),
            ..Located::new(Format::Png, Some(chunk.data), encoding).held_by(chunk.start)
        }))
    }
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
            start: self.start,
        }
    }

    /// Where the chunk's CRC is.
    const fn crc_at(&self) -> u64 {
        self.end.saturating_sub(4)
    }
}

/// Why a [`Chunks`] walk stopped.
#[derive(Clone, Copy)]
enum End {
    /// After IEND, or where the file ends between two chunks.
    Done,
    /// At a chunk header the file ends inside, or with a length the spec
    /// does not allow.
    Broken { at: u64, reason: &'static str },
}

/// The chunks of a PNG after its signature, through IEND, one header at a
/// time, for the lenient and the strict walks alike. A chunk may end past
/// the end of the file.
struct Chunks {
    /// Where the next chunk starts.
    at: u64,
    /// The input's length, if known.
    len: Option<u64>,
    end: Option<End>,
}

impl Chunks {
    /// A walk of an input of `len` bytes, if known.
    const fn new(len: Option<u64>) -> Self {
        Self {
            at: 8,
            len,
            end: None,
        }
    }

    /// The next chunk of `input`, or `None` once the walk has ended.
    fn next(&mut self, input: &mut impl Input) -> Result<Option<Span>> {
        if self.end.is_some() {
            return Ok(None);
        }
        let at = self.at;
        let end = if self.len.is_some_and(|len| at >= len) {
            End::Done
        } else if let Some([l0, l1, l2, l3, k0, k1, k2, k3]) = input.array::<8>(at)? {
            match u32::from_be_bytes([l0, l1, l2, l3]) {
                length if length > MAX_CHUNK => End::Broken {
                    at,
                    reason: "invalid PNG chunk length",
                },
                length => {
                    let span = Span {
                        kind: [k0, k1, k2, k3],
                        start: at,
                        end: at.saturating_add(12).saturating_add(u64::from(length)),
                    };
                    self.at = span.end;
                    if &span.kind == b"IEND" {
                        self.end = Some(End::Done);
                    }
                    return Ok(Some(span));
                }
            }
        } else if input.array::<1>(at)?.is_some() {
            End::Broken {
                at,
                reason: "truncated PNG chunk",
            }
        } else {
            End::Done
        };
        self.end = Some(end);
        Ok(None)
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

impl<I: Input> Png<'_, I> {
    /// Splits a PNG of `len` bytes into its chunks, through IEND, reading
    /// only chunk headers. Returns them and where the bytes after IEND
    /// (copied verbatim) start.
    fn spans(&mut self, len: u64) -> Result<(Vec<Span>, u64)> {
        if self.input.array::<8>(0)? != Some(SIGNATURE) {
            return Err(Error::malformed(0, "not a PNG"));
        }
        let mut spans = Vec::new();
        let mut chunks = Chunks::new(Some(len));
        while let Some(span) = chunks.next(self.input)? {
            if span.end > len {
                return Err(Error::malformed(span.start, "truncated PNG chunk"));
            }
            spans.push(span);
        }
        match chunks.end {
            Some(End::Broken { at, reason }) => Err(Error::malformed(at, reason)),
            _ => Ok((spans, chunks.at)),
        }
    }

    /// The chunks of a PNG of `len` bytes, read leniently, as Exif is: data
    /// cut at the end of the file, and the walk stopped at a broken header.
    fn readable_chunks(&mut self, len: u64) -> Result<Vec<Chunk>> {
        if self.input.array::<8>(0)? != Some(SIGNATURE) {
            return Err(Error::malformed(0, "not a PNG"));
        }
        let mut found = Vec::new();
        let mut chunks = Chunks::new(Some(len));
        while let Some(span) = chunks.next(self.input)? {
            let mut chunk = span.chunk();
            chunk.data.end = chunk.data.end.min(len);
            found.push(chunk);
        }
        Ok(found)
    }

    /// [`Png::plan`](Container::plan), reading at most `cap` bytes of raw
    /// profile text in all to tell the profiles apart.
    fn plan_with_cap(&mut self, tiff: Option<&[u8]>, cap: usize) -> Result<Pieces> {
        let len = self.input.known_len()?;
        let (spans, rest) = self.spans(len)?;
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
        let mut probe = self.probe(cap);
        out.bytes(SIGNATURE);
        for (index, span) in spans.iter().enumerate() {
            splice.at(index, &mut out);
            // The target is an `eXIf` chunk too.
            if &span.kind == b"eXIf" || probe.is_raw_profile(&span.chunk())? {
                continue;
            }
            out.copy(span.start..span.end);
        }
        splice.rest(&mut out);
        out.copy(rest..len);
        Ok(out)
    }

    /// [`Png::blocks`](Container::blocks), reading at most `cap` bytes of
    /// raw profile text in all to tell the profiles apart.
    fn blocks_with_cap(&mut self, cap: usize) -> Result<Vec<Block>> {
        let len = self.input.known_len()?;
        let (spans, rest) = self.spans(len)?;
        let mut blocks = Vec::new();
        let mut probe = self.probe(cap);
        for span in &spans {
            if let Some(kind) = probe.kind(span)? {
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
}

impl<'a, I: Input> Container<'a, I> for Png<'a, I> {
    fn open(input: &'a mut I) -> Self {
        Self { input }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// [`Png::locate_with_cap`], within [`PROBE_CAP`](text::PROBE_CAP).
    fn locate(&mut self, diagnostics: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
        self.locate_with_cap(diagnostics, text::PROBE_CAP)
    }

    /// Plans replacing the `eXIf` chunk with one holding `tiff` (inserting it
    /// before the first IDAT if there is none), or removing it when `tiff` is
    /// `None`. PNG allows one `eXIf`, so extra ones are removed, and legacy
    /// raw-profile Exif text chunks are removed too: left in place they would
    /// contradict the new data. Everything else is copied verbatim. Chunk
    /// headers and text-chunk keywords are read; with `png-legacy`, so is
    /// the start of a `Raw profile type APP1` payload, decoded to tell Exif
    /// from other data. All such profiles share one budget of text read,
    /// [`PROBE_CAP`](text::PROBE_CAP); spending it before a profile is told
    /// apart fails with [`Error::LimitExceeded`], so Exif is never left
    /// behind unknown. Without `png-legacy` such chunks are kept.
    fn plan(&mut self, tiff: Option<&[u8]>) -> Result<Pieces> {
        self.plan_with_cap(tiff, text::PROBE_CAP)
    }

    /// The metadata blocks of a PNG: its ancillary chunks through IEND,
    /// then the bytes after IEND. With `png-legacy`, a `Raw profile type
    /// APP1` chunk is Exif or XMP by the start of its payload, all of them
    /// within one budget of text read, [`PROBE_CAP`](text::PROBE_CAP); one
    /// that cannot be told within what is left of it is text.
    fn blocks(&mut self) -> Result<Vec<Block>> {
        self.blocks_with_cap(text::PROBE_CAP)
    }

    /// Where the XMP packet is: the `iTXt` chunk with keyword
    /// `XML:com.adobe.xmp`, or with `png-legacy` an ImageMagick
    /// `Raw profile type xmp` text chunk when there is none. As for Exif, a
    /// truncated file is read as far as it goes.
    fn xmp(&mut self) -> Result<Option<Payload>> {
        let len = self.input.known_len()?;
        const KEYWORD: &[u8] = b"XML:com.adobe.xmp\0";
        let chunks = self.readable_chunks(len)?;
        for chunk in chunks.iter().filter(|c| &c.kind == b"iTXt") {
            // Keyword, NUL, compression flag and method, language, NUL,
            // translated keyword, NUL, then the text.
            let mut buf = [0u8; KEYWORD.len() + 2];
            let head = self
                .input
                .head(chunk.data.clone(), &mut buf)?
                .unwrap_or_default();
            let Some(&[flag, _method]) = head.strip_prefix(KEYWORD) else {
                continue;
            };
            let data = chunk.data.clone();
            let fields = data.start.saturating_add(KEYWORD.len() as u64 + 2);
            let Some(start) = self.text_start(fields, data.end)? else {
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
        for chunk in chunks
            .iter()
            .filter(|c| matches!(&c.kind, b"tEXt" | b"zTXt" | b"iTXt"))
        {
            if let Some(Encoding::PngRawProfile {
                compressed,
                text_offset,
            }) = self.raw_profile(chunk, &[b"Raw profile type xmp"])?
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

    /// Where the ICC profile is: the `iCCP` chunk, zlib-compressed. As for
    /// Exif, a truncated file is read as far as it goes.
    fn icc(&mut self) -> Result<Option<Payload>> {
        let len = self.input.known_len()?;
        let chunks = self.readable_chunks(len)?;
        let Some(chunk) = chunks.iter().find(|c| &c.kind == b"iCCP") else {
            return Ok(None);
        };
        // Profile name (1 to 79 bytes), NUL, compression method (0 = zlib),
        // then the data.
        let mut buf = [0u8; 81];
        let head = self
            .input
            .head(chunk.data.clone(), &mut buf)?
            .unwrap_or_default();
        let Some(name) = head
            .iter()
            .position(|&b| b == 0)
            .filter(|&nul| head.get(nul.saturating_add(1)) == Some(&0))
        else {
            return Err(Error::malformed(chunk.start, "invalid iCCP chunk"));
        };
        let start = chunk
            .data
            .start
            .saturating_add(u64::try_from(name.saturating_add(2)).unwrap_or(u64::MAX));
        Ok(Some(Payload::Zlib {
            range: start..chunk.data.end,
            what: "PNG ICC profile (enable the `inflate` feature)",
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests;
