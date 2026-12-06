//! JPEG: Exif lives in an APP1 segment, after an `Exif\0\0` header.

use alloc::vec::Vec;
use core::ops::Range;

use super::blocks::{Block, BlockKind};
use super::dispatch::Container;
use super::extras::payload::Payload;
use super::pieces::{Pieces, read_range};
use super::{Format, Input, Located, malformed, truncated};
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::tiff::{ByteOrder, Header as TiffHeader, RawIfd, View};

const SOI: [u8; 2] = [0xFF, 0xD8];
const APP0: u8 = 0xE0;
const APP1: u8 = 0xE1;
const APP2: u8 = 0xE2;
const APP13: u8 = 0xED;
const APP14: u8 = 0xEE;
const COM: u8 = 0xFE;
const SOS: u8 = 0xDA;
const EOI: u8 = 0xD9;
/// MP Entry tag of the MP Index IFD.
const MP_ENTRY: u16 = 0xB002;
/// Largest TIFF block an APP1 segment can hold: the u16 length counts
/// itself (2) and the `Exif\0\0` header (6).
pub(crate) const MAX_TIFF: usize = u16::MAX as usize - 2 - 6;
/// How much of the entropy-coded data [`next_marker`] reads at a time.
const SCAN_BLOCK: usize = 64 * 1024;

/// Finds the TIFF block in the first Exif APP1 segment.
///
/// With `scan_image_data` the walk goes on past the scan (see [`Walk`]): an
/// Exif APP1 there is reported as [`DiagnosticKind::ExifAfterImageData`]
/// and used only if there is no Exif before the scan. Every Exif APP1 after
/// the first is reported as [`DiagnosticKind::DuplicateExif`].
pub(super) fn locate(
    input: &mut impl Input,
    diagnostics: &mut Diagnostics,
    scan_image_data: bool,
) -> Result<Option<Range<u64>>> {
    let file_len = input.len()?;
    let mut found: Option<Range<u64>> = None;
    let mut walk = Walk::new(input, scan_image_data);
    while let Some(segment) = walk.next().transpose()? {
        let Some(exif) = segment.exif else {
            continue;
        };
        if exif.non_standard {
            let at = segment.payload();
            diagnostics.push(Diagnostic::new(DiagnosticKind::NonStandardExifHeader).at(at));
        }
        if segment.after_scan {
            let at = segment.start;
            diagnostics.push(Diagnostic::new(DiagnosticKind::ExifAfterImageData).at(at));
        }
        let mut range = exif.tiff..segment.end;
        if let Some(file_len) = file_len
            && segment.end > file_len
        {
            truncated(diagnostics, segment.start);
            range.end = file_len.max(range.start);
        }
        if found.is_none() {
            found = Some(range);
        } else {
            diagnostics.push(Diagnostic::new(DiagnosticKind::DuplicateExif).at(segment.start));
        }
    }
    if let Some(
        End::Eof {
            at,
            after_scan: false,
        }
        | End::Broken {
            at,
            truncated: true,
            ..
        },
    ) = walk.end
    {
        truncated(diagnostics, at);
    }
    Ok(found)
}

/// One marker segment: `start` includes any fill bytes before the marker,
/// `marker_at` is the marker's 0xFF, and `end` is one past the payload as
/// its length declares it (possibly past the end of the file).
#[derive(Clone, Copy)]
struct Segment {
    marker: u8,
    start: u64,
    marker_at: u64,
    end: u64,
    /// Whether it comes after the first SOS.
    after_scan: bool,
    /// Its Exif header, if it is an Exif APP1 segment.
    exif: Option<ExifHeader>,
}

impl Segment {
    /// Where the payload starts, after the marker and its length.
    const fn payload(&self) -> u64 {
        self.marker_at.saturating_add(4)
    }

    /// What metadata this segment holds, or `None` for a structural one.
    /// Reads the first bytes of an application segment's payload, where its
    /// signature is.
    fn kind(&self, input: &mut impl Input) -> Result<Option<BlockKind>> {
        if self.exif.is_some() {
            return Ok(Some(BlockKind::Exif));
        }
        if self.marker == COM {
            return Ok(Some(BlockKind::Comment));
        }
        let Some(app) = self.marker.checked_sub(APP0).filter(|&n| n < 16) else {
            return Ok(None);
        };
        let mut head = [0u8; XMP_EXTENSION.len()];
        let available = usize::try_from(self.end.saturating_sub(self.payload())).unwrap_or(0);
        let head = head
            .get_mut(..available.min(XMP_EXTENSION.len()))
            .unwrap_or_default();
        if !input.read_at(self.payload(), head)? {
            return Ok(Some(BlockKind::JpegApp(app)));
        }
        let head = &*head;
        Ok(Some(match self.marker {
            APP0 if head.starts_with(b"JFIF\0") => BlockKind::Jfif,
            APP0 if head.starts_with(b"JFXX\0") => BlockKind::Jfxx,
            APP1 if head.starts_with(XMP_SIGNATURE) => BlockKind::Xmp,
            APP1 if head.starts_with(XMP_EXTENSION) => BlockKind::ExtendedXmp,
            APP2 if head.starts_with(ICC_SIGNATURE) => BlockKind::Icc,
            APP2 if head.starts_with(b"MPF\0") => BlockKind::Mpf,
            APP13 if head.starts_with(b"Photoshop 3.0\0") => BlockKind::Photoshop,
            APP14 if head.starts_with(b"Adobe") => BlockKind::Adobe,
            _ => BlockKind::JpegApp(app),
        }))
    }

    /// Whether this is the MPF APP2 segment.
    fn is_mpf(&self, input: &mut impl Input) -> Result<bool> {
        Ok(self.marker == APP2
            && self.end >= self.payload().saturating_add(4)
            && input.array::<4>(self.payload())? == Some(*b"MPF\0"))
    }
}

/// The Exif header at the start of an APP1 payload.
#[derive(Clone, Copy)]
struct ExifHeader {
    /// Where the TIFF block starts in the file.
    tiff: u64,
    non_standard: bool,
}

impl ExifHeader {
    /// Recognizes the header of the `len`-byte APP1 payload at `payload`.
    ///
    /// Standard is `Exif\0\0`. **quirk:** `Exif\0` + any byte, and `Exif`
    /// followed directly by a TIFF header, are accepted too.
    fn parse(input: &mut impl Input, payload: u64, len: u64) -> Result<Option<Self>> {
        if len < 8 {
            return Ok(None);
        }
        let Some(head) = input.array::<8>(payload)? else {
            return Ok(None);
        };
        let (header_len, non_standard) = match head {
            [b'E', b'x', b'i', b'f', 0, 0, ..] => (6, false),
            [b'E', b'x', b'i', b'f', b'I', b'I', 42, 0]
            | [b'E', b'x', b'i', b'f', b'M', b'M', 0, 42] => (4, true),
            [b'E', b'x', b'i', b'f', 0, _, ..] => (6, true),
            _ => return Ok(None),
        };
        Ok(Some(Self {
            tiff: payload.saturating_add(header_len),
            non_standard,
        }))
    }
}

/// Why a [`Walk`] stopped.
#[derive(Clone, Copy)]
enum End {
    /// At EOI; `end` is where the image ends, after the marker. What
    /// follows (secondary MPF images, say) is not this image's.
    Eoi { end: u64 },
    /// At the first SOS, as asked.
    Scan,
    /// The file ends where a marker could start: a truncated file before
    /// the scan, a scan running to the end of the file after it.
    Eof { at: u64, after_scan: bool },
    /// Reading the input failed; the error was returned.
    Failed,
    /// Before the scan, a structure that cannot be walked past;
    /// `truncated` if the file ends inside it.
    Broken {
        at: u64,
        reason: &'static str,
        truncated: bool,
    },
}

/// The marker segments of a JPEG from SOI, read one at a time: only marker
/// headers, and the Exif header of each APP1. With `scan_image_data`, the
/// walk goes on past SOS through the entropy-coded data, and the segments
/// between the scans of a progressive JPEG, up to EOI. Otherwise it stops at
/// the first SOS.
///
/// Before the scan a broken structure ends the walk ([`End::Broken`]).
/// After it the walk is lenient, as decoders are: bytes that are not a
/// marker are skipped and a marker without a valid length is passed over.
///
/// The iterator yields I/O errors; once it is done, [`Walk::end`] says why.
struct Walk<'a, I> {
    input: &'a mut I,
    scan_image_data: bool,
    at: u64,
    after_scan: bool,
    end: Option<End>,
    /// The input's length, read once at SOI (`Stream::len` seeks).
    len: Option<u64>,
    block: ScanBlock,
}

impl<'a, I: Input> Walk<'a, I> {
    const fn new(input: &'a mut I, scan_image_data: bool) -> Self {
        Self {
            input,
            scan_image_data,
            at: 0,
            after_scan: false,
            end: None,
            len: None,
            block: ScanBlock {
                data: Vec::new(),
                at: 0,
            },
        }
    }

    fn byte(&mut self, at: u64) -> Result<Option<u8>> {
        Ok(self.input.array::<1>(at)?.map(|[b]| b))
    }

    /// The next segment, or why the walk ends.
    fn step(&mut self) -> Result<core::result::Result<Segment, End>> {
        let broken = |at, reason, truncated| {
            Err(End::Broken {
                at,
                reason,
                truncated,
            })
        };
        if self.at == 0 {
            if self.input.array::<2>(0)? != Some(SOI) {
                return Ok(broken(0, "not a JPEG", false));
            }
            self.len = self.input.len()?;
            self.at = 2;
        }
        loop {
            let after_scan = self.after_scan;
            if after_scan {
                let next = match self.len {
                    Some(len) => next_marker(self.input, &mut self.block, self.at, len)?,
                    // A scan of unknown length cannot be searched.
                    None => None,
                };
                match next {
                    Some(next) => self.at = next,
                    None => {
                        return Ok(Err(End::Eof {
                            at: self.at,
                            after_scan,
                        }));
                    }
                }
            }
            let start = self.at;
            match self.byte(start)? {
                None => {
                    return Ok(Err(End::Eof {
                        at: start,
                        after_scan,
                    }));
                }
                Some(0xFF) => {}
                Some(_) => return Ok(broken(start, "expected a JPEG marker", false)),
            }
            // Fill bytes: any number of 0xFF before a marker.
            let mut marker_at = start;
            while self.byte(marker_at.saturating_add(1))? == Some(0xFF) {
                marker_at = marker_at.saturating_add(1);
            }
            let Some(marker) = self.byte(marker_at.saturating_add(1))? else {
                return Ok(broken(start, "truncated JPEG marker", true));
            };
            match marker {
                EOI => {
                    return Ok(Err(End::Eoi {
                        end: marker_at.saturating_add(2),
                    }));
                }
                SOS if !self.scan_image_data => return Ok(Err(End::Scan)),
                _ => {}
            }
            let payload = marker_at.saturating_add(4);
            let end = if is_standalone(marker) {
                marker_at.saturating_add(2)
            } else {
                match self.input.array::<2>(marker_at.saturating_add(2))? {
                    Some(length) if u16::from_be_bytes(length) >= 2 => {
                        payload.saturating_add(u64::from(u16::from_be_bytes(length) - 2))
                    }
                    // Past the scan, this is not a segment: search on.
                    _ if after_scan => {
                        self.at = marker_at.saturating_add(2);
                        continue;
                    }
                    None => return Ok(broken(start, "truncated JPEG segment", true)),
                    Some(_) => return Ok(broken(start, "invalid JPEG segment length", true)),
                }
            };
            let exif = match marker {
                APP1 => ExifHeader::parse(self.input, payload, end.saturating_sub(payload))?,
                _ => None,
            };
            self.after_scan |= marker == SOS;
            self.at = end;
            return Ok(Ok(Segment {
                marker,
                start,
                marker_at,
                end,
                after_scan,
                exif,
            }));
        }
    }
}

impl<I: Input> Iterator for Walk<'_, I> {
    type Item = Result<Segment>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.end.is_some() {
            return None;
        }
        match self.step() {
            Ok(Ok(segment)) => Some(Ok(segment)),
            Ok(Err(end)) => {
                self.end = Some(end);
                None
            }
            Err(err) => {
                self.end = Some(End::Failed);
                Some(Err(err))
            }
        }
    }
}

/// Markers without a length field: TEM, RST0-7, and a stray SOI.
const fn is_standalone(marker: u8) -> bool {
    matches!(marker, 0x01 | 0xD0..=0xD8)
}

/// The scan data a [`Walk`] read last. A search for the next marker starts
/// where the previous segment ended, usually inside this block, so keeping
/// it means each byte of the scan is read once, however many segments sit
/// between the scans.
#[derive(Default)]
struct ScanBlock {
    data: Vec<u8>,
    /// Where `data` starts in the file.
    at: u64,
}

impl ScanBlock {
    /// The bytes from `from` on: those already held, or a new block read
    /// there. `None` at the end of the `len`-byte input.
    fn from(&mut self, input: &mut impl Input, from: u64, len: u64) -> Result<Option<&[u8]>> {
        let held = from
            .checked_sub(self.at)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|&offset| offset < self.data.len());
        let offset = match held {
            Some(offset) => offset,
            None => {
                let left = len.saturating_sub(from);
                if left == 0 {
                    return Ok(None);
                }
                let n = usize::try_from(left).map_or(SCAN_BLOCK, |n| n.min(SCAN_BLOCK));
                self.data.resize(n, 0);
                self.at = from;
                if !input.read_at(from, &mut self.data)? {
                    self.data.clear();
                    return Ok(None);
                }
                0
            }
        };
        Ok(self.data.get(offset..))
    }
}

/// Finds the next marker at or after `from` in entropy-coded data: the
/// first `FF` (or run of `FF` fill bytes) followed by a byte that is not
/// `00` (a stuffed `FF` data byte) or RST0-7 (which belong to the scan).
/// Returns where the `FF` run starts, or `None` if the `len`-byte input
/// ends first.
///
/// Reads the data through `block`, in blocks, so a stream is read
/// sequentially and only once. A run of `FF` bytes may straddle two blocks.
fn next_marker(
    input: &mut impl Input,
    block: &mut ScanBlock,
    from: u64,
    len: u64,
) -> Result<Option<u64>> {
    // Where the current run of `FF` bytes started, if we are in one.
    let mut run: Option<u64> = None;
    let mut at = from;
    while let Some(bytes) = block.from(input, at, len)? {
        let offset = |i: usize| at.saturating_add(u64::try_from(i).unwrap_or(u64::MAX));
        let mut i = 0;
        while let Some(rest) = bytes.get(i..).filter(|rest| !rest.is_empty()) {
            match run {
                None => {
                    let Some(ff) = rest.iter().position(|&b| b == 0xFF) else {
                        break;
                    };
                    run = Some(offset(i.saturating_add(ff)));
                    i = i.saturating_add(ff).saturating_add(1);
                }
                Some(start) => {
                    let Some((skip, &next)) = rest.iter().enumerate().find(|&(_, &b)| b != 0xFF)
                    else {
                        break;
                    };
                    if !matches!(next, 0x00 | 0xD0..=0xD7) {
                        return Ok(Some(start));
                    }
                    run = None;
                    i = i.saturating_add(skip).saturating_add(1);
                }
            }
        }
        at = offset(bytes.len());
    }
    Ok(None)
}

/// Every segment of a JPEG, for rewriting it: up to EOI with
/// `scan_image_data`, else up to the first SOS. Unlike reading, a broken
/// structure before the scan is an error. A segment after the scan that runs
/// past the end of the file is cut there.
fn segments(
    input: &mut impl Input,
    len: u64,
    scan_image_data: bool,
) -> Result<(Vec<Segment>, End)> {
    let mut walk = Walk::new(input, scan_image_data);
    let segments = walk
        .by_ref()
        .map(|segment| {
            let mut segment = segment?;
            if segment.end > len {
                if !segment.after_scan {
                    return Err(malformed(segment.start, "truncated JPEG segment"));
                }
                segment.end = len;
            }
            Ok(segment)
        })
        .collect::<Result<Vec<_>>>()?;
    match walk.end {
        Some(End::Broken { at, reason, .. }) => Err(malformed(at, reason)),
        Some(end) => Ok((segments, end)),
        // The walk runs until it ends.
        None => Ok((segments, End::Failed)),
    }
}

/// Length of a JFIF APP0 payload without a thumbnail: `JFIF\0`, version,
/// units, X and Y density, thumbnail width and height.
pub(super) const JFIF_HEADER: u64 = 14;

/// The metadata blocks of a JPEG, `len` bytes long: its application and
/// comment segments up to EOI, then the bytes after EOI. A thumbnail inside
/// a JFIF segment is a block of its own, within the segment's range.
pub(super) fn blocks(input: &mut impl Input, len: u64) -> Result<Vec<Block>> {
    let (segments, end) = segments(input, len, true)?;
    let mut blocks = Vec::new();
    for segment in &segments {
        let Some(kind) = segment.kind(input)? else {
            continue;
        };
        blocks.push(Block {
            kind,
            range: segment.start..segment.end,
        });
        // Anything after the JFIF header is the thumbnail: width × height
        // RGB pixels (and, in a malformed file, whatever follows them).
        let thumbnail = segment.payload().saturating_add(JFIF_HEADER);
        if kind == BlockKind::Jfif && thumbnail < segment.end {
            blocks.push(Block {
                kind: BlockKind::JfifThumbnail,
                range: thumbnail..segment.end,
            });
        }
    }
    if let End::Eoi { end } = end
        && end < len
    {
        blocks.push(Block {
            kind: BlockKind::Trailer,
            range: end..len,
        });
    }
    Ok(blocks)
}

/// A JPEG walked once for rewriting, to EOI: its segments and its MPF
/// segment. Both the writer's source block ([`Layout::exif`]) and the plan
/// ([`Layout::plan`]) come from it, so the file is walked only once.
pub(crate) struct Layout {
    segments: Vec<Segment>,
    /// Index of the MPF segment, before the scan.
    mpf: Option<usize>,
    len: u64,
}

/// What a write does with one segment.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    Keep,
    /// Replaced, where it is, by the new Exif segment.
    Replace,
    Drop,
}

impl Layout {
    /// Walks `input`, `len` bytes long.
    pub(crate) fn new(input: &mut impl Input, len: u64) -> Result<Self> {
        let (segments, _) = segments(input, len, true)?;
        let mut mpf = None;
        for (index, segment) in segments.iter().enumerate() {
            if !segment.after_scan && segment.is_mpf(input)? {
                mpf = Some(index);
                break;
            }
        }
        Ok(Self { segments, mpf, len })
    }

    /// The TIFF block of the first Exif APP1 segment, the one a write
    /// replaces: what [`locate`] finds.
    pub(crate) fn exif(&self) -> Option<Range<u64>> {
        self.segments
            .iter()
            .find_map(|segment| Some(segment.exif?.tiff..segment.end))
    }

    /// Plans replacing the Exif APP1 segment with one holding `tiff`,
    /// inserting it after any JFIF/JFXX APP0 segments if there is none, or
    /// removing every Exif APP1 segment when `tiff` is `None`, including those
    /// after the scan. An Exif block found only after the scan is replaced by
    /// one in the usual place, before it. Everything else is copied verbatim;
    /// MPF offsets are adjusted when the change sits behind them. Only the MPF
    /// segment is read, besides the bytes copied.
    pub(crate) fn plan(&self, input: &mut impl Input, tiff: Option<&[u8]>) -> Result<Pieces> {
        let segments = &self.segments;
        let new_segment = tiff.map(exif_segment).transpose()?;
        let target = segments.iter().position(|s| s.exif.is_some());
        let fates: Vec<Fate> = segments
            .iter()
            .enumerate()
            .map(|(index, segment)| match (segment.exif, &new_segment) {
                (None, _) => Fate::Keep,
                (Some(_), None) => Fate::Drop,
                // The target is rewritten where it is only before the scan.
                (Some(_), Some(_)) if Some(index) == target => {
                    if segment.after_scan {
                        Fate::Drop
                    } else {
                        Fate::Replace
                    }
                }
                // Writing keeps the other Exif segments as they are.
                (Some(_), Some(_)) => Fate::Keep,
            })
            .collect();
        let insert_at = match new_segment {
            Some(_) if !fates.contains(&Fate::Replace) => Some(
                segments
                    .iter()
                    .position(|s| s.marker != APP0)
                    .unwrap_or(segments.len()),
            ),
            _ => None,
        };
        let new_len = new_segment
            .as_ref()
            .map_or(0, |s| u64::try_from(s.len()).unwrap_or(u64::MAX));

        // How each segment changes size; the new segment, if inserted, adds
        // its length at `insert_at`.
        let size = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let changes: Vec<i64> = segments
            .iter()
            .zip(&fates)
            .map(|(segment, fate)| {
                let original = segment.end.saturating_sub(segment.start);
                let now = match fate {
                    Fate::Keep => original,
                    Fate::Replace => new_len,
                    Fate::Drop => 0,
                };
                size(now).saturating_sub(size(original))
            })
            .collect();
        let growth = |from: usize| {
            let inserted = match insert_at {
                Some(at) if at >= from => size(new_len),
                _ => 0,
            };
            changes
                .iter()
                .skip(from)
                .fold(inserted, |sum, &change| sum.saturating_add(change))
        };
        // The MPF segment records where the secondary images are, relative to
        // itself (they move by what changes behind it), and the primary
        // image's size (which changes by everything up to EOI).
        let patched_mpf = match self.mpf {
            Some(m) => {
                let (moved, grown) = (growth(m.saturating_add(1)), growth(0));
                match segments.get(m).filter(|_| moved != 0 || grown != 0) {
                    Some(s) => patch_mpf(&read_range(input, s.marker_at..s.end)?, moved, grown)
                        .map(|patched| (m, patched)),
                    None => None,
                }
            }
            None => None,
        };

        let mut out = Pieces::default();
        out.bytes(SOI);
        // Where the last segment ended: the bytes up to the next one are
        // scan data, copied as they are.
        let mut copied_to = 2u64;
        for (index, (segment, fate)) in segments.iter().zip(&fates).enumerate() {
            out.copy(copied_to..segment.start);
            copied_to = segment.end;
            if Some(index) == insert_at
                && let Some(new) = &new_segment
            {
                out.bytes(new.clone());
            }
            match (fate, &new_segment, &patched_mpf) {
                (Fate::Replace, Some(new), _) => out.bytes(new.clone()),
                (Fate::Replace | Fate::Drop, ..) => {}
                (Fate::Keep, _, Some((m, patched))) if *m == index => {
                    out.copy(segment.start..segment.marker_at);
                    out.bytes(patched.clone());
                }
                (Fate::Keep, ..) => out.copy(segment.start..segment.end),
            }
        }
        if insert_at == Some(segments.len())
            && let Some(new) = &new_segment
        {
            out.bytes(new.clone());
        }
        out.copy(copied_to..self.len);
        Ok(out)
    }
}

/// The MPF segment `mpf` (as listed: a whole segment, fill bytes included)
/// rewritten for a strip that cuts `removed`: the secondary images' offsets
/// move by what is cut between it and EOI, and the primary image's size by
/// what is cut before EOI, as [`Layout::plan`] does for a write. Returns the
/// range to replace and its new bytes, or `None` if nothing it records
/// changes or it cannot be parsed (it is then copied unchanged, as a write
/// does).
fn mpf_after_cut(
    input: &mut impl Input,
    mpf: &Block,
    removed: &[Block],
) -> Result<Option<(Range<u64>, Vec<u8>)>> {
    let (mut grown, mut moved) = (0i64, 0i64);
    let mut cut_to = 0u64;
    for block in removed {
        // Inside a block already counted, or after EOI.
        if block.range.end <= cut_to || block.kind == BlockKind::Trailer {
            continue;
        }
        let size =
            i64::try_from(block.range.end.saturating_sub(block.range.start)).unwrap_or(i64::MAX);
        grown = grown.saturating_sub(size);
        if block.range.start >= mpf.range.end {
            moved = moved.saturating_sub(size);
        }
        cut_to = block.range.end;
    }
    if grown == 0 && moved == 0 {
        return Ok(None);
    }
    // Fill bytes (0xFF) may precede the marker; the segment starts at the
    // last 0xFF before the marker byte.
    let bytes = read_range(input, mpf.range.clone())?;
    let Some(marker) = bytes
        .iter()
        .position(|&b| b != 0xFF)
        .and_then(|k| k.checked_sub(1))
    else {
        return Ok(None);
    };
    let at = mpf
        .range
        .start
        .saturating_add(u64::try_from(marker).unwrap_or(u64::MAX));
    Ok(bytes
        .get(marker..)
        .and_then(|segment| patch_mpf(segment, moved, grown))
        .map(|patched| (at..mpf.range.end, patched)))
}

/// An APP1 segment holding `tiff`.
fn exif_segment(tiff: &[u8]) -> Result<Vec<u8>> {
    let too_large = Error::TooLarge {
        size: tiff.len(),
        max: MAX_TIFF,
    };
    if tiff.len() > MAX_TIFF {
        return Err(too_large);
    }
    let len = u16::try_from(tiff.len().saturating_add(8)).map_err(|_| too_large)?;
    let mut segment = Vec::with_capacity(tiff.len().saturating_add(10));
    segment.extend_from_slice(&[0xFF, APP1]);
    segment.extend_from_slice(&len.to_be_bytes());
    segment.extend_from_slice(b"Exif\0\0");
    segment.extend_from_slice(tiff);
    Ok(segment)
}

/// Rewrites the MP Entries of an MPF segment after a write: the offsets
/// of the secondary images move by `moved`, the bytes that changed between
/// the MPF segment and them (MPF offsets are relative to the MPF header),
/// and the primary image's size (its entry has offset 0) by `grown`, the
/// bytes that changed between its SOI and EOI. Returns `None` if the MPF
/// data cannot be parsed; the segment is then copied unchanged.
fn patch_mpf(segment: &[u8], moved: i64, grown: i64) -> Option<Vec<u8>> {
    // FF E2 len(2) "MPF\0" then a TIFF structure.
    let mp_start = 8usize;
    let mp = segment.get(mp_start..)?;
    let header = TiffHeader::parse(mp).ok()?;
    let order = header.byte_order;
    let reader = View::new(mp, order);
    let ifd = RawIfd::parse(reader, header.ifd0_offset)?;
    let entry = ifd.entries().find(|e| e.tag == MP_ENTRY)?;
    let at = usize::try_from(entry.data_offset().ok()?).ok()?;
    let len = usize::try_from(entry.byte_len().ok()?).ok()?;
    let mut out = segment.to_vec();
    // Adds `delta` to the u32 at `field`.
    let mut shift = |field: usize, delta: i64| -> Option<()> {
        let bytes = out.get_mut(field..field.checked_add(4)?)?;
        let value = order.u32(<[u8; 4]>::try_from(&*bytes).ok()?);
        let value = u32::try_from(i64::from(value).checked_add(delta)?).ok()?;
        bytes.copy_from_slice(&match order {
            ByteOrder::LittleEndian => value.to_le_bytes(),
            ByteOrder::BigEndian => value.to_be_bytes(),
        });
        Some(())
    };
    for index in 0..len / 16 {
        // Each 16-byte MP Entry: attributes, size, offset, two dependents.
        let size = mp_start
            .checked_add(at)?
            .checked_add(index.checked_mul(16)?)?
            .checked_add(4)?;
        let offset = size.checked_add(4)?;
        let primary = segment
            .get(offset..offset.checked_add(4)?)
            .is_some_and(|bytes| bytes == [0; 4]);
        if primary {
            // A size that would go out of range was wrong to begin with:
            // it stays as it was, and the offsets are still fixed.
            let _ = shift(size, grown);
        } else {
            shift(offset, moved)?;
        }
    }
    Some(out)
}

const XMP_SIGNATURE: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const XMP_EXTENSION: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const ICC_SIGNATURE: &[u8] = b"ICC_PROFILE\0";

/// Where the standard XMP packet is: the first APP1 segment with the XMP
/// signature. Extended XMP (`http://ns.adobe.com/xmp/extension/`) is not
/// merged in.
pub(super) fn xmp(input: &mut impl Input, len: u64) -> Result<Option<Payload>> {
    let (segments, _) = segments(input, len, false)?;
    for segment in &segments {
        if segment.kind(input)? == Some(BlockKind::Xmp) {
            let start = segment.payload().saturating_add(XMP_SIGNATURE.len() as u64);
            return Ok(Some(Payload::plain(start..segment.end)));
        }
    }
    Ok(None)
}

/// Where the ICC profile is: APP2 `ICC_PROFILE` segments, each with a
/// 1-based sequence number and the total count, joined in sequence order.
pub(super) fn icc(input: &mut impl Input, len: u64) -> Result<Option<Payload>> {
    let (segments, _) = segments(input, len, false)?;
    let mut chunks: Vec<(u8, u8, Range<u64>, u64)> = Vec::new();
    for segment in &segments {
        if segment.kind(input)? != Some(BlockKind::Icc) {
            continue;
        }
        let at = segment.payload().saturating_add(ICC_SIGNATURE.len() as u64);
        let header = match at.saturating_add(2) <= segment.end {
            true => input.array::<2>(at)?,
            false => None,
        };
        let Some([seq, count]) = header else {
            return Err(malformed(segment.start, "truncated ICC_PROFILE segment"));
        };
        chunks.push((seq, count, at.saturating_add(2)..segment.end, segment.start));
    }
    let Some(&(_, count, _, first)) = chunks.first() else {
        return Ok(None);
    };
    chunks.sort_by_key(|&(seq, ..)| seq);
    // Every segment must agree on the count, and the sequence must run 1..=count.
    let complete = usize::from(count) == chunks.len()
        && chunks
            .iter()
            .enumerate()
            .all(|(i, &(seq, c, ..))| usize::from(seq) == i.saturating_add(1) && c == count);
    if !complete {
        return Err(malformed(
            first,
            "ICC_PROFILE segments are missing or inconsistent",
        ));
    }
    Ok(Some(Payload::Plain(
        chunks.into_iter().map(|(_, _, body, _)| body).collect(),
    )))
}

/// JPEG: Exif in an APP1 segment.
pub(crate) struct Jpeg;

impl Container for Jpeg {
    fn locate(
        input: &mut impl Input,
        diagnostics: &mut Diagnostics,
        scan_image_data: bool,
    ) -> Result<Located> {
        locate(input, diagnostics, scan_image_data).map(|exif| Located::raw(Format::Jpeg, exif))
    }

    fn plan(input: &mut impl Input, tiff: Option<&[u8]>) -> Result<Pieces> {
        let len = input.known_len()?;
        Layout::new(input, len)?.plan(input, tiff)
    }

    /// The file is walked once, to EOI: the same walk gives the old Exif
    /// block (the writer's source) and the plan.
    fn write(
        exif: &crate::Exif,
        input: &mut impl Input,
        options: &crate::ExifWriter<'_>,
    ) -> Result<Pieces> {
        let len = input.known_len()?;
        let layout = Layout::new(input, len)?;
        let located = Located::raw(Format::Jpeg, layout.exif());
        let tiff = crate::write::block_for(exif, input, &located, options)?;
        layout.plan(input, Some(&tiff))
    }

    fn blocks(input: &mut impl Input) -> Result<Vec<Block>> {
        let len = input.known_len()?;
        blocks(input, len)
    }

    /// The blocks are cut out byte for byte, and a kept MPF index is
    /// patched for what the cut moves. The MPF segment is found among the
    /// listed blocks, so only it is read; the file is not walked again.
    fn strip(input: &mut impl Input, listed: &[Block], removed: &[Block]) -> Result<Pieces> {
        let len = input.known_len()?;
        let mpf = listed
            .iter()
            .find(|block| block.kind == BlockKind::Mpf)
            .filter(|mpf| !removed.contains(mpf));
        let patched = match mpf {
            Some(mpf) => mpf_after_cut(input, mpf, removed)?,
            None => None,
        };
        Ok(super::blocks::cut(removed, len, patched))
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
mod tests;
