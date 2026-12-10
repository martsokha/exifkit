//! The marker segments of a JPEG, walked from SOI one at a time: only
//! their headers are read, and the first bytes of those whose signature
//! says what they hold. Past the first SOS the walk searches the
//! entropy-coded data for the next marker.

use alloc::vec::Vec;

use super::{ICC_SIGNATURE, Jpeg, XMP_EXTENSION, XMP_SIGNATURE};
use crate::container::blocks::BlockKind;
use crate::container::{Input, InputExt};
use crate::error::{Error, Result};

/// Start of image.
pub(super) const SOI: [u8; 2] = [0xFF, 0xD8];
/// APP0: JFIF and JFXX.
pub(super) const APP0: u8 = 0xE0;
/// APP1: Exif and XMP.
pub(super) const APP1: u8 = 0xE1;
/// APP2: ICC profile and MPF.
pub(super) const APP2: u8 = 0xE2;
/// APP13: Photoshop image resources.
const APP13: u8 = 0xED;
/// APP14: Adobe.
const APP14: u8 = 0xEE;
/// Comment.
const COM: u8 = 0xFE;
/// Start of scan.
pub(super) const SOS: u8 = 0xDA;
/// End of image.
pub(super) const EOI: u8 = 0xD9;
/// How much of the entropy-coded data [`Walk::next_marker`] reads at a time.
pub(super) const SCAN_BLOCK: usize = 64 * 1024;

/// One marker segment: `start` includes any fill bytes before the marker,
/// `marker_at` is the marker's 0xFF, and `end` is one past the payload as
/// its length declares it (possibly past the end of the file).
#[derive(Clone, Copy)]
pub(super) struct Segment {
    pub(super) marker: u8,
    pub(super) start: u64,
    pub(super) marker_at: u64,
    pub(super) end: u64,
    /// Whether it comes after the first SOS.
    pub(super) after_scan: bool,
    /// Its Exif header, if it is an Exif APP1 segment.
    pub(super) exif: Option<ExifHeader>,
}

impl Segment {
    /// Where the payload starts, after the marker and its length.
    pub(super) const fn payload(&self) -> u64 {
        self.marker_at.saturating_add(4)
    }
}

impl<I: Input> Jpeg<'_, I> {
    /// What metadata `segment` holds, or `None` for a structural one.
    /// Reads the first bytes of an application segment's payload, where its
    /// signature is.
    pub(super) fn segment_kind(&mut self, segment: &Segment) -> Result<Option<BlockKind>> {
        if segment.exif.is_some() {
            return Ok(Some(BlockKind::Exif));
        }
        if segment.marker == COM {
            return Ok(Some(BlockKind::Comment));
        }
        let Some(app) = segment.marker.checked_sub(APP0).filter(|&n| n < 16) else {
            return Ok(None);
        };
        let mut buf = [0u8; XMP_EXTENSION.len()];
        let Some(head) = self.input.head(segment.payload()..segment.end, &mut buf)? else {
            return Ok(Some(BlockKind::JpegApp(app)));
        };
        Ok(Some(match segment.marker {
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

    /// Whether `segment` is the MPF APP2 segment.
    pub(super) fn is_mpf(&mut self, segment: &Segment) -> Result<bool> {
        Ok(segment.marker == APP2
            && segment.end >= segment.payload().saturating_add(4)
            && self.input.array::<4>(segment.payload())? == Some(*b"MPF\0"))
    }

    /// Every segment of the `len`-byte JPEG, for rewriting it: up to EOI
    /// with `scan_image_data`, else up to the first SOS. Unlike reading, a
    /// broken structure before the scan is an error. A segment after the
    /// scan that runs past the end of the file is cut there.
    pub(super) fn segments(
        &mut self,
        len: u64,
        scan_image_data: bool,
    ) -> Result<(Vec<Segment>, End)> {
        let mut walk = Walk::new(self.input, scan_image_data);
        let segments = walk
            .by_ref()
            .map(|segment| {
                let mut segment = segment?;
                if segment.end > len {
                    if !segment.after_scan {
                        return Err(Error::malformed(segment.start, "truncated JPEG segment"));
                    }
                    segment.end = len;
                }
                Ok(segment)
            })
            .collect::<Result<Vec<_>>>()?;
        // The walk ran until it ended, so it has an end; `Failed` stands in
        // for one it cannot lack.
        match walk.end.unwrap_or(End::Failed) {
            End::Broken { at, reason, .. } => Err(Error::malformed(at, reason)),
            end => Ok((segments, end)),
        }
    }
}

/// The Exif header at the start of an APP1 payload.
#[derive(Clone, Copy)]
pub(super) struct ExifHeader {
    /// Where the TIFF block starts in the file.
    pub(super) tiff: u64,
    /// Whether the header is one of the non-standard forms
    /// [`ExifHeader::parse`] accepts.
    pub(super) non_standard: bool,
}

impl ExifHeader {
    /// Recognizes the header of the APP1 payload at `payload` from its
    /// first 8 bytes, `head`.
    ///
    /// Standard is `Exif\0\0`. **quirk:** `Exif\0` + any byte, and `Exif`
    /// followed directly by a TIFF header, are accepted too.
    const fn parse(payload: u64, head: [u8; 8]) -> Option<Self> {
        let (header_len, non_standard) = match head {
            [b'E', b'x', b'i', b'f', 0, 0, ..] => (6, false),
            [b'E', b'x', b'i', b'f', b'I', b'I', 42, 0]
            | [b'E', b'x', b'i', b'f', b'M', b'M', 0, 42] => (4, true),
            [b'E', b'x', b'i', b'f', 0, _, ..] => (6, true),
            _ => return None,
        };
        Some(Self {
            tiff: payload.saturating_add(header_len),
            non_standard,
        })
    }
}

/// Why a [`Walk`] stopped.
#[derive(Clone, Copy)]
pub(super) enum End {
    /// At EOI; `end` is where the image ends, after the marker. What
    /// follows (secondary MPF images, say) is not this image's.
    Eoi { end: u64 },
    /// At the first SOS (at `at`), as asked; `truncated` if its header
    /// has no valid length or runs past the end of the file.
    Scan { at: u64, truncated: bool },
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
/// the first SOS, after checking its header.
///
/// Before the scan a broken structure ends the walk ([`End::Broken`]).
/// After it the walk is lenient, as decoders are: bytes that are not a
/// marker are skipped and a marker without a valid length is passed over.
///
/// The iterator yields I/O errors; once it is done, [`Walk::end`] says why.
pub(super) struct Walk<'a, I> {
    input: &'a mut I,
    /// Whether the walk goes on past the first SOS.
    scan_image_data: bool,
    /// Where the next segment, or the search for it, starts.
    at: u64,
    /// Whether the walk is past the first SOS.
    after_scan: bool,
    /// Why the walk ended, once it has.
    end: Option<End>,
    /// The input's length, read once at SOI (`Stream::len` seeks).
    len: Option<u64>,
    block: ScanBlock,
}

impl<'a, I: Input> Walk<'a, I> {
    /// A walk of `input` from SOI, past the first SOS if `scan_image_data`.
    pub(super) const fn new(input: &'a mut I, scan_image_data: bool) -> Self {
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

    /// Stops the walk at the next SOS instead of going on past it: the
    /// image data need not be read.
    pub(super) const fn stop_at_scan(&mut self) {
        self.scan_image_data = false;
    }

    /// Why the walk ended, once it has.
    pub(super) const fn end(&self) -> Option<End> {
        self.end
    }

    /// The Exif header of the `len`-byte APP1 payload at `payload`, if it
    /// has one ([`ExifHeader::parse`]).
    fn exif_header(&mut self, payload: u64, len: u64) -> Result<Option<ExifHeader>> {
        if len < 8 {
            return Ok(None);
        }
        Ok(self
            .input
            .array::<8>(payload)?
            .and_then(|head| ExifHeader::parse(payload, head)))
    }

    /// The byte at `at`, or `None` past the end of the input.
    fn byte(&mut self, at: u64) -> Result<Option<u8>> {
        Ok(self.input.array::<1>(at)?.map(|[b]| b))
    }

    /// Whether the SOS segment whose marker is at `marker_at` has no valid
    /// length field, or one that runs past the end of the file: what the
    /// walk past the scan reports as truncated. Only the header is read,
    /// not the image data.
    fn scan_header_truncated(&mut self, marker_at: u64) -> Result<bool> {
        Ok(match self.input.array::<2>(marker_at.saturating_add(2))? {
            Some(length) if u16::from_be_bytes(length) >= 2 => {
                let end = marker_at
                    .saturating_add(4)
                    .saturating_add(u64::from(u16::from_be_bytes(length) - 2));
                self.len.is_some_and(|len| end > len)
            }
            _ => true,
        })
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
                    Some(len) => self.next_marker(self.at, len)?,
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
                SOS if !self.scan_image_data => {
                    return Ok(Err(End::Scan {
                        at: start,
                        truncated: self.scan_header_truncated(marker_at)?,
                    }));
                }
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
            // The first scan's header runs past the end of the file.
            if marker == SOS && !after_scan && self.len.is_some_and(|len| end > len) {
                return Ok(broken(start, "truncated JPEG segment", true));
            }
            let exif = match marker {
                APP1 => self.exif_header(payload, end.saturating_sub(payload))?,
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
struct ScanBlock {
    /// The bytes read.
    data: Vec<u8>,
    /// Where `data` starts in the file.
    at: u64,
}

impl<I: Input> Walk<'_, I> {
    /// The scan data from `from` on: the bytes the block already holds, or
    /// a new block read there. `None` at the end of the `len`-byte input.
    fn scan_from(&mut self, from: u64, len: u64) -> Result<Option<&[u8]>> {
        let block = &mut self.block;
        let held = from
            .checked_sub(block.at)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|&offset| offset < block.data.len());
        let offset = match held {
            Some(offset) => offset,
            None => {
                let left = len.saturating_sub(from);
                if left == 0 {
                    return Ok(None);
                }
                let n = usize::try_from(left).map_or(SCAN_BLOCK, |n| n.min(SCAN_BLOCK));
                block.data.resize(n, 0);
                block.at = from;
                if !self.input.read_at(from, &mut block.data)? {
                    block.data.clear();
                    return Ok(None);
                }
                0
            }
        };
        Ok(block.data.get(offset..))
    }

    /// Finds the next marker at or after `from` in entropy-coded data: the
    /// first `FF` (or run of `FF` fill bytes) followed by a byte that is not
    /// `00` (a stuffed `FF` data byte) or RST0-7 (which belong to the scan).
    /// Returns where the `FF` run starts, or `None` if the `len`-byte input
    /// ends first.
    ///
    /// Reads the data through the walk's [`ScanBlock`], in blocks, so a
    /// stream is read sequentially and only once. A run of `FF` bytes may
    /// straddle two blocks.
    pub(super) fn next_marker(&mut self, from: u64, len: u64) -> Result<Option<u64>> {
        // Where the current run of `FF` bytes started, if we are in one.
        let mut run: Option<u64> = None;
        let mut at = from;
        while let Some(bytes) = self.scan_from(at, len)? {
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
                        let Some((skip, &next)) =
                            rest.iter().enumerate().find(|&(_, &b)| b != 0xFF)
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
}
