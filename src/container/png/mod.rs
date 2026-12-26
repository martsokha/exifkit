//! PNG: Exif lives in the `eXIf` chunk (PNG 3rd edition), or in older files
//! in a "Raw profile type exif" text chunk written by ImageMagick.

use alloc::vec::Vec;
use core::ops::Range;

use super::blocks::Block;
use super::dispatch::Container;
use super::extras::payload::Payload;
use super::input::STEP;
use super::pieces::{Edits, Pieces};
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

/// The error for a raw profile in a build without the `png-legacy`
/// feature.
pub(super) const fn raw_profile_unsupported() -> Error {
    Error::Unsupported {
        what: "legacy PNG Exif text chunk (enable the `png-legacy` feature)",
    }
}

/// [`decode_raw_profile`] without `png-legacy`: always unsupported.
#[cfg(not(feature = "png-legacy"))]
pub(super) const fn decode_raw_profile(_: &[u8], _: bool, _: usize) -> Result<Vec<u8>> {
    Err(raw_profile_unsupported())
}

const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
/// Largest chunk length the PNG spec allows.
const MAX_CHUNK: u32 = 0x7FFF_FFFF;

/// PNG: Exif in an `eXIf` chunk, or a legacy raw-profile text chunk.
pub(crate) struct Png<'a, I> {
    input: &'a mut I,
    /// The most text telling raw profiles apart reads, in all: what
    /// [`Limits::max_metadata`] allows a profile's text.
    ///
    /// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
    probe_cap: usize,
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
        let Some(stored) = stored else {
            return Ok(());
        };
        let mut crc = Crc32::new();
        crc.update(&self.kind);
        let len = self.data.end.saturating_sub(self.data.start);
        let mut buf = alloc::vec![0u8; usize::try_from(len).map_or(STEP, |len| len.min(STEP))];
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
/// operation: made by [`Probe::new`], it reads the PNG's input, and every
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

/// A raw profile noted by [`Png::locate_with_cap`]'s walk.
struct Noted {
    chunk: Chunk,
    /// Its stored CRC; `None` past the end of the file.
    crc: Option<u32>,
    /// How to decode it.
    encoding: Encoding,
}

impl<I: Input> Png<'_, I> {
    /// Finds the Exif payload. `eXIf` wins over a legacy raw profile, and a
    /// `Raw profile type exif` over a `Raw profile type APP1` one. Further
    /// sources known to be Exif without decoding them, `eXIf` chunks and
    /// `Raw profile type exif` ones, are reported as
    /// [`DiagnosticKind::DuplicateExif`].
    ///
    /// The walk only notes raw profiles; they are decoded only if there is no
    /// `eXIf` chunk, and only until one is chosen, never to report a duplicate.
    /// All of them share one budget of `cap` bytes of text read
    /// ([`Png::probe_cap`] for [`Png::locate`]), so however many a file has,
    /// choosing costs at most one profile's worth.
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
    /// [`Png::locate`]: Container::locate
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
                        named.push(Noted {
                            chunk,
                            crc,
                            encoding,
                        });
                    } else if let Some(encoding) =
                        self.raw_profile(&chunk, &[text::APP1_KEYWORD])?
                    {
                        app1.push(Noted {
                            chunk,
                            crc,
                            encoding,
                        });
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
            for noted in &named {
                diagnostics
                    .push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(noted.chunk.start));
            }
            return Ok(Located::new(Format::Png, Some(range), Encoding::Raw));
        }
        Ok(Probe::new(self.input, cap)
            .choose_profile(diagnostics, named, app1)?
            .unwrap_or(Located::new(Format::Png, None, Encoding::Raw)))
    }
}

impl<I: Input> Probe<'_, I> {
    /// Chooses among the raw profiles of a PNG with no `eXIf` chunk, decoding
    /// them in order, `named` (`Raw profile type exif`) first, until one is
    /// chosen. Returns where its payload is, having checked its CRC, with, for
    /// a `Raw profile type exif` (whose header alone was checked), the first
    /// `Raw profile type APP1` told Exif within the same budget (or not told
    /// apart by its end) as the [`fallback`], to read should the chosen one
    /// turn out malformed.
    ///
    /// [`fallback`]: Located::fallback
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
        for noted in named.by_ref() {
            if self.profile_header_is_malformed(&noted.chunk, noted.encoding)? {
                malformed = malformed.or(Some(noted));
                continue;
            }
            chosen = Some(noted);
            break;
        }
        if chosen.is_some() {
            for noted in named {
                diagnostics
                    .push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(noted.chunk.start));
            }
        }
        // The first APP1 profile told Exif: the choice without a named one,
        // else the fallback should the named one turn out malformed.
        let mut exif_app1 = None;
        for noted in app1 {
            let exif = match self.is_exif_payload(&noted.chunk, noted.encoding) {
                Err(Error::LimitExceeded(_)) => true,
                // Beside a chosen profile, an APP1 one is only a fallback:
                // failing to tell it does not fail the read.
                Err(_) if chosen.is_some() => break,
                // Without `png-legacy` it cannot be decoded, and counts as
                // Exif, as it always has.
                exif => exif?.unwrap_or(!cfg!(feature = "png-legacy")),
            };
            if exif {
                exif_app1 = Some(noted);
                break;
            }
        }
        let fallback = if let Some(chosen) = &chosen {
            exif_app1.map(|noted| Fallback {
                located: Located::new(Format::Png, Some(noted.chunk.data.clone()), noted.encoding)
                    .held_by(noted.chunk.start),
                chunk: noted.chunk,
                crc: noted.crc,
                chosen_at: chosen.chunk.start,
            })
        } else {
            chosen = exif_app1;
            None
        };
        let Some(Noted {
            chunk,
            crc,
            encoding,
        }) = chosen.or(malformed)
        else {
            return Ok(None);
        };
        chunk.check_crc(crc, self.png.input, diagnostics)?;
        Ok(Some(Located {
            #[cfg(feature = "heif")]
            extents: Vec::new(),
            #[cfg(feature = "cr3")]
            parts: Vec::new(),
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
            Error::invalid_zlib()
        }
    })
}

impl Error {
    /// For a PNG chunk's zlib data that does not inflate.
    #[cfg(feature = "inflate")]
    const fn invalid_zlib() -> Self {
        Self::Malformed {
            offset: 0,
            reason: "invalid zlib data in PNG chunk",
        }
    }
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
fn exif_chunk(tiff: Vec<u8>) -> Result<Pieces> {
    let len = u32::try_from(tiff.len())
        .ok()
        .filter(|&len| len <= MAX_CHUNK)
        .ok_or(Error::too_large(tiff.len(), MAX_CHUNK))?;
    let crc = crc32(&[b"eXIf", &tiff]);
    let mut header = len.to_be_bytes().to_vec();
    header.extend_from_slice(b"eXIf");
    let mut chunk = Pieces::from(header);
    chunk.bytes(tiff);
    chunk.bytes(crc.to_be_bytes());
    Ok(chunk)
}

impl<I: Input> Png<'_, I> {
    /// Makes sure the file starts with the PNG signature.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] if it does not.
    fn check_signature(&mut self) -> Result<()> {
        if self.input.array::<8>(0)? != Some(SIGNATURE) {
            return Err(Error::malformed(0, "not a PNG"));
        }
        Ok(())
    }

    /// Splits a PNG of `len` bytes into its chunks, through IEND, reading
    /// only chunk headers. Returns them and where the bytes after IEND
    /// (copied verbatim) start.
    fn spans(&mut self, len: u64) -> Result<(Vec<Span>, u64)> {
        self.check_signature()?;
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
    /// Each comes with whether the file ended inside its data.
    fn readable_chunks(&mut self, len: u64) -> Result<Vec<(Chunk, bool)>> {
        self.check_signature()?;
        let mut found = Vec::new();
        let mut chunks = Chunks::new(Some(len));
        while let Some(span) = chunks.next(self.input)? {
            let mut chunk = span.chunk();
            let cut = chunk.data.end > len;
            chunk.data.end = chunk.data.end.min(len);
            found.push((chunk, cut));
        }
        Ok(found)
    }

    /// [`Png::splice`], reading at most `cap` bytes of raw profile text in all
    /// to tell the profiles apart.
    ///
    /// [`Png::splice`]: Container::splice
    fn plan_with_cap(&mut self, tiff: Option<Vec<u8>>, cap: usize) -> Result<Pieces> {
        let len = self.input.known_len()?;
        let (spans, rest) = self.spans(len)?;
        let new_chunk = tiff.map(exif_chunk).transpose()?;
        let mut edits = Edits::default();
        let mut probe = Probe::new(self.input, cap);
        for span in &spans {
            if &span.kind == b"eXIf" || probe.is_raw_profile(&span.chunk())? {
                edits.remove(span.start..span.end);
            }
        }
        if let Some(chunk) = new_chunk {
            // Where the old `eXIf` chunk was, or else before IDAT or IEND, or last.
            let at = spans
                .iter()
                .find(|s| &s.kind == b"eXIf")
                .or_else(|| {
                    spans
                        .iter()
                        .find(|s| &s.kind == b"IDAT" || &s.kind == b"IEND")
                })
                .map_or(rest, |s| s.start);
            edits.push(at..at, chunk);
        }
        Ok(edits.apply(len))
    }

    /// [`Png::blocks`], reading at most `cap` bytes of raw profile text in all
    /// to tell the profiles apart.
    ///
    /// [`Png::blocks`]: Container::blocks
    fn blocks_with_cap(&mut self, cap: usize) -> Result<Vec<Block>> {
        let len = self.input.known_len()?;
        let (spans, rest) = self.spans(len)?;
        let mut blocks = Vec::new();
        let mut probe = Probe::new(self.input, cap);
        for span in &spans {
            if let Some(kind) = probe.kind(span)? {
                blocks.push(Block {
                    kind,
                    range: span.start..span.end,
                });
            }
        }
        blocks.extend(Block::trailer(rest, len));
        Ok(blocks)
    }
}

impl<'a, I: Input> Container<'a, I> for Png<'a, I> {
    fn open(input: &'a mut I, limits: crate::Limits) -> Self {
        Self {
            input,
            probe_cap: raw_profile_text_cap(limits.max_metadata),
        }
    }

    fn input(&mut self) -> &mut I {
        self.input
    }

    /// [`Png::locate_with_cap`], within [`Png::probe_cap`].
    fn locate(&mut self, diagnostics: &mut Diagnostics, _: ImageDataScan) -> Result<Located> {
        self.locate_with_cap(diagnostics, self.probe_cap)
    }

    /// Plans replacing the `eXIf` chunk with one holding `tiff` (inserting it
    /// before the first IDAT if there is none), or removing it when `tiff` is
    /// `None`. PNG allows one `eXIf`, so extra ones are removed, and legacy
    /// raw-profile Exif text chunks are removed too: left in place they would
    /// contradict the new data. Everything else is copied verbatim. Chunk
    /// headers and text-chunk keywords are read; with `png-legacy`, so is the
    /// start of a `Raw profile type APP1` payload, decoded to tell Exif from
    /// other data. All such profiles share one budget of text read,
    /// [`Png::probe_cap`]; spending it before a profile is told apart fails
    /// with [`Error::LimitExceeded`], so Exif is never left behind unknown.
    /// Without `png-legacy` such chunks are kept.
    fn splice(&mut self, tiff: Option<Vec<u8>>) -> Result<Pieces> {
        self.plan_with_cap(tiff, self.probe_cap)
    }

    /// The metadata blocks of a PNG: its ancillary chunks through IEND, then
    /// the bytes after IEND. With `png-legacy`, a `Raw profile type APP1` chunk
    /// is Exif or XMP by the start of its payload, all of them within one
    /// budget of text read, [`Png::probe_cap`]; one that cannot be told within
    /// what is left of it is text.
    fn blocks(&mut self) -> Result<Vec<Block>> {
        self.blocks_with_cap(self.probe_cap)
    }

    /// Where the XMP packet is: the `iTXt` chunk with keyword
    /// `XML:com.adobe.xmp`, or with `png-legacy` an ImageMagick
    /// `Raw profile type xmp` text chunk when there is none. As for Exif, a
    /// truncated file is read as far as it goes; but compressed text cut
    /// short cannot be inflated in any build, so such a packet is none, as a
    /// cut JPEG XL `brob` box is.
    fn xmp(&mut self) -> Result<Option<Payload>> {
        let len = self.input.known_len()?;
        const KEYWORD: &[u8] = b"XML:com.adobe.xmp\0";
        let chunks = self.readable_chunks(len)?;
        for (chunk, cut) in chunks.iter().filter(|(c, _)| &c.kind == b"iTXt") {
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
            return Ok(match (flag, cut) {
                (0, _) => Some(Payload::plain(range)),
                (_, true) => None,
                _ => Some(Payload::Zlib {
                    range,
                    what: "compressed PNG XMP (enable the `inflate` feature)",
                }),
            });
        }
        // **quirk:** ImageMagick stores XMP as a hex raw profile, like its
        // legacy Exif profiles.
        #[cfg(feature = "png-legacy")]
        for (chunk, cut) in chunks
            .iter()
            .filter(|(c, _)| matches!(&c.kind, b"tEXt" | b"zTXt" | b"iTXt"))
        {
            if let Some(Encoding::PngRawProfile {
                compressed,
                text_offset,
            }) = self.raw_profile(chunk, &[b"Raw profile type xmp"])?
            {
                if compressed && *cut {
                    return Ok(None);
                }
                let start = chunk.data.start.saturating_add(u64::from(text_offset));
                return Ok(Some(Payload::RawProfile {
                    range: start..chunk.data.end,
                    compressed,
                }));
            }
        }
        Ok(None)
    }

    /// Where the ICC profile is: the `iCCP` chunk, zlib-compressed. A
    /// profile cut short by the end of the file cannot be inflated in any
    /// build, so it is none, as a cut JPEG XL `brob` box is.
    fn icc(&mut self) -> Result<Option<Payload>> {
        let len = self.input.known_len()?;
        let chunks = self.readable_chunks(len)?;
        let Some((chunk, cut)) = chunks.iter().find(|(c, _)| &c.kind == b"iCCP") else {
            return Ok(None);
        };
        if *cut {
            return Ok(None);
        }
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
mod tests;
