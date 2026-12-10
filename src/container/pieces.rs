//! A rewritten file as a list of pieces: byte ranges copied from the
//! original and new bytes. The container writers build one by walking the
//! structure through [`Input`], reading only headers and the small chunks
//! they must inspect, so the same plan serves an in-memory file and a
//! stream, and image data is never held in memory when streaming.

use alloc::vec::Vec;
use core::ops::Range;

use super::Input;
#[cfg(feature = "jpeg")]
use super::InputExt;
use crate::error::{Error, Result};

/// One piece of the output.
pub(crate) enum Piece {
    /// Bytes copied from the original.
    Copy(Range<u64>),
    /// Zero bytes.
    Zeros(u64),
    /// New bytes.
    Bytes(Vec<u8>),
    /// Bytes copied from the original with `patch` applied as they are
    /// written: a plan then holds the patch, never the patched bytes, so
    /// many patched ranges cost no memory until each is written, one at a
    /// time. The range keeps its length; a patch that gives `None` (bytes
    /// it cannot parse) leaves them as they are. Only JPEG patches pieces
    /// today, its MPF segments.
    #[cfg(feature = "jpeg")]
    Patched { range: Range<u64>, patch: Patch },
}

/// A patch to bytes copied from the original: the patched bytes, of the
/// same length, or `None` to keep them.
#[cfg(feature = "jpeg")]
pub(crate) type Patch = alloc::boxed::Box<dyn Fn(&[u8]) -> Option<Vec<u8>>>;

/// The new unit of a rewrite (an Exif segment, chunk or box), held once
/// and written once: in place of the old unit or before the unit it is
/// inserted before, at index `at` of the original's units, or after the
/// last one when `at` is their count. The plan then holds the new bytes
/// once, never a copy.
#[cfg(any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl"))]
pub(crate) struct Splice {
    at: Option<usize>,
    new: Option<Vec<u8>>,
    /// Whether the unit starts at an even offset, after a zero byte when
    /// the output so far is of odd length: a RIFF chunk.
    even: bool,
}

#[cfg(any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl"))]
impl Splice {
    /// The unit `new`, if there is one, going at index `at`; with no index,
    /// after the original's last unit, as [`rest`](Self::rest) writes it.
    pub(crate) const fn new(at: Option<usize>, new: Option<Vec<u8>>) -> Self {
        Self {
            at,
            new,
            even: false,
        }
    }

    /// The same unit, started at an even offset, after a zero byte when the
    /// output so far is of odd length: a RIFF chunk.
    #[cfg(feature = "webp")]
    pub(crate) fn padded(self) -> Self {
        Self { even: true, ..self }
    }

    /// Writes the unit to `out` if it goes at `index`: call before writing
    /// (or skipping) the original's unit at `index`.
    pub(crate) fn at(&mut self, index: usize, out: &mut Pieces) {
        if self.at == Some(index)
            && let Some(new) = self.new.take()
        {
            self.put(new, out);
        }
    }

    /// Writes the unit to `out` if it is still to be written: it goes after
    /// the original's last unit. Call after the last unit.
    pub(crate) fn rest(mut self, out: &mut Pieces) {
        if let Some(new) = self.new.take() {
            self.put(new, out);
        }
    }

    fn put(&self, new: Vec<u8>, out: &mut Pieces) {
        if self.even && out.len % 2 == 1 {
            out.bytes([0]);
        }
        out.bytes(new);
    }
}

/// Pieces and their total length.
#[derive(Default)]
pub(crate) struct Pieces {
    list: Vec<Piece>,
    len: u64,
    /// Whether the copied ranges are of the writer's source rather than the
    /// file: a TIFF file rewritten against a caller's source.
    #[cfg(feature = "tiff")]
    reads_source: bool,
}

impl Pieces {
    /// Marks the copied ranges as ranges of the writer's source.
    #[cfg(feature = "tiff")]
    pub(crate) fn reading_source(mut self) -> Self {
        self.reads_source = true;
        self
    }

    /// Whether the copied ranges are of the writer's source.
    #[cfg(feature = "tiff")]
    pub(crate) const fn reads_source(&self) -> bool {
        self.reads_source
    }

    pub(crate) fn bytes(&mut self, bytes: impl Into<Vec<u8>>) {
        let bytes = bytes.into();
        self.len = self
            .len
            .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        if !bytes.is_empty() {
            self.list.push(Piece::Bytes(bytes));
        }
    }

    pub(crate) fn copy(&mut self, range: Range<u64>) {
        self.len = self
            .len
            .saturating_add(range.end.saturating_sub(range.start));
        if range.start < range.end {
            // Merge with a directly preceding copy: fewer, larger reads.
            if let Some(Piece::Copy(last)) = self.list.last_mut()
                && last.end == range.start
            {
                last.end = range.end;
                return;
            }
            self.list.push(Piece::Copy(range));
        }
    }

    pub(crate) fn zeros(&mut self, len: u64) {
        if len > 0 {
            self.len = self.len.saturating_add(len);
            self.list.push(Piece::Zeros(len));
        }
    }

    /// Bytes at `range` of the original, copied with `patch` applied as
    /// they are written. Their length does not change.
    #[cfg(feature = "jpeg")]
    pub(crate) fn patched(&mut self, range: Range<u64>, patch: Patch) {
        self.len = self
            .len
            .saturating_add(range.end.saturating_sub(range.start));
        self.list.push(Piece::Patched { range, patch });
    }

    /// Appends another list.
    #[cfg(feature = "container")]
    pub(crate) fn extend(&mut self, other: Self) {
        for piece in other.list {
            match piece {
                Piece::Copy(range) => self.copy(range),
                Piece::Bytes(bytes) => self.bytes(bytes),
                Piece::Zeros(len) => self.zeros(len),
                #[cfg(feature = "jpeg")]
                Piece::Patched { range, patch } => self.patched(range, patch),
            }
        }
    }

    /// The total output length.
    #[cfg(feature = "webp")]
    pub(crate) const fn len(&self) -> u64 {
        self.len
    }

    /// How many new bytes the plan holds, beyond what it copies.
    #[cfg(all(test, feature = "jpeg"))]
    pub(crate) fn held(&self) -> usize {
        self.list
            .iter()
            .map(|piece| match piece {
                Piece::Bytes(bytes) => bytes.len(),
                _ => 0,
            })
            .sum()
    }

    /// Writes the pieces to `sink`, reading copied ranges from `input` in
    /// blocks of at most 64 KiB.
    pub(crate) fn emit(
        &self,
        input: &mut impl Input,
        sink: &mut impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut buf = alloc::vec![0u8; 64 * 1024];
        for piece in &self.list {
            match piece {
                Piece::Bytes(bytes) => sink(bytes)?,
                Piece::Zeros(len) => {
                    let zero = [0u8; 4096];
                    let mut left = *len;
                    while left > 0 {
                        let n = usize::try_from(left.min(zero.len() as u64)).unwrap_or(zero.len());
                        sink(zero.get(..n).unwrap_or_default())?;
                        left = left.saturating_sub(n as u64);
                    }
                }
                Piece::Copy(range) => {
                    let mut at = range.start;
                    while at < range.end {
                        let n = usize::try_from(range.end.saturating_sub(at))
                            .unwrap_or(usize::MAX)
                            .min(buf.len());
                        let chunk = buf.get_mut(..n).unwrap_or_default();
                        if !input.read_at(at, chunk)? {
                            return Err(Error::Malformed {
                                offset: at,
                                reason: "the file changed or ended while it was copied",
                            });
                        }
                        sink(chunk)?;
                        at = at.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
                    }
                }
                #[cfg(feature = "jpeg")]
                Piece::Patched { range, patch } => {
                    // One patched range held at a time.
                    let bytes = input.read_range(range.clone())?;
                    match patch(&bytes) {
                        Some(patched) => sink(&patched)?,
                        None => sink(&bytes)?,
                    }
                }
            }
        }
        Ok(())
    }

    /// Assembles the pieces in memory.
    pub(crate) fn to_vec(&self, input: &mut impl Input) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(usize::try_from(self.len).unwrap_or(0));
        self.emit(input, &mut |bytes| {
            out.extend_from_slice(bytes);
            Ok(())
        })?;
        Ok(out)
    }
}
