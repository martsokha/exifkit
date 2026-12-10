//! A rewritten file as a list of pieces: byte ranges copied from the
//! original and new bytes. The container writers build one as [`Edits`] to
//! the original, found by walking the structure through [`Input`], reading
//! only headers and the small chunks they must inspect, so the same plan
//! serves an in-memory file and a stream, and image data is never held in
//! memory when streaming.

use alloc::vec::Vec;
use core::ops::Range;

use super::input::STEP;
use super::{Input, Slice};
use crate::error::{Error, Result};

/// One piece of the output.
pub(crate) enum Piece {
    /// Bytes copied from the original.
    Copy(Range<u64>),
    /// Zero bytes.
    Zeros(u64),
    /// New bytes.
    Bytes(Vec<u8>),
    /// A JPEG's MPF segment from its marker, copied with the offsets of the
    /// images it indexes moved by `moved` and the primary image's size
    /// grown by `grown` as it is written (see
    /// [`patch_mpf`](super::jpeg::patch_mpf)): a plan then holds the
    /// change, never the patched bytes, so many patched segments cost no
    /// memory until each is written, one at a time. The segment keeps its
    /// length; one that cannot be parsed is copied as it is.
    #[cfg(feature = "jpeg")]
    Mpf {
        range: Range<u64>,
        moved: i64,
        grown: i64,
    },
}

/// Changes to the original, each the bytes of a range replaced by pieces:
/// a removal replaces them with none, an insertion replaces an empty range,
/// and a patch replaces bytes with as many. Every byte no change covers is
/// copied.
#[cfg(feature = "container")]
#[derive(Default)]
pub(crate) struct Edits(Vec<(Range<u64>, Pieces)>);

#[cfg(feature = "container")]
impl Edits {
    /// Replaces the bytes at `range` with `with`.
    pub(crate) fn push(&mut self, range: Range<u64>, with: Pieces) {
        self.0.push((range, with));
    }

    /// Removes the bytes at `range`.
    pub(crate) fn remove(&mut self, range: Range<u64>) {
        self.push(range, Pieces::default());
    }

    /// Where each change starts and how much it changes the length.
    #[cfg(any(feature = "jpeg", feature = "webp"))]
    pub(crate) fn changes(&self) -> impl Iterator<Item = (u64, i64)> {
        let size = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        self.0.iter().map(move |(range, with)| {
            let old = range.end.saturating_sub(range.start);
            (range.start, size(with.len).saturating_sub(size(old)))
        })
    }

    /// How much the changes starting before `at` change the length,
    /// counting only the changes pushed so far: a change that depends on
    /// the shift (WebP's RIFF header) is pushed after it is taken.
    #[cfg(feature = "webp")]
    pub(crate) fn shift(&self, at: u64) -> i64 {
        self.changes()
            .filter(|&(start, _)| start < at)
            .fold(0, |sum, (_, delta)| sum.saturating_add(delta))
    }

    /// Where the byte of the original at `at`, outside every change, ends
    /// up: moved by every change that ends at or before it (an insertion at
    /// `at` goes before it). Adding before subtracting cannot underflow: the
    /// changes before `at` replace no more than `at` bytes.
    #[cfg(feature = "heif")]
    pub(crate) fn moved(&self, at: u64) -> u64 {
        self.0
            .iter()
            .filter(|(range, _)| range.end <= at)
            .fold(at, |at, (range, with)| {
                at.saturating_add(with.len)
                    .saturating_sub(range.end.saturating_sub(range.start))
            })
    }

    /// The length of `range` of the original once the changes inside it
    /// (each a non-empty range within it) are made.
    #[cfg(feature = "heif")]
    pub(crate) fn grown(&self, range: &Range<u64>) -> u64 {
        self.0
            .iter()
            .filter(|(r, _)| !r.is_empty() && range.start <= r.start && r.end <= range.end)
            .fold(range.end.saturating_sub(range.start), |len, (r, with)| {
                len.saturating_add(with.len)
                    .saturating_sub(r.end.saturating_sub(r.start))
            })
    }

    /// The pieces of the `len`-byte original with the changes made. The
    /// changes must not overlap, but for a removal inside another, which
    /// adds nothing. They are made in order of where they start, an
    /// insertion before a change that starts where it goes, and two
    /// insertions at one place in the order they were added.
    pub(crate) fn apply(mut self, len: u64) -> Pieces {
        self.0.sort_by_key(|(range, _)| (range.start, range.end));
        let mut out = Pieces::default();
        let mut copied_to = 0u64;
        for (range, with) in self.0 {
            debug_assert!(range.end <= len, "a change past the end");
            debug_assert!(
                range.start >= copied_to || (with.len == 0 && range.end <= copied_to),
                "changes that overlap, but for a removal inside another"
            );
            out.copy(copied_to..range.start);
            out.extend(with);
            copied_to = copied_to.max(range.end);
        }
        out.copy(copied_to..len);
        out
    }
}

/// Pieces and their total length.
#[derive(Default)]
pub(crate) struct Pieces {
    list: Vec<Piece>,
    len: u64,
}

impl From<Vec<u8>> for Pieces {
    fn from(bytes: Vec<u8>) -> Self {
        let mut out = Self::default();
        out.bytes(bytes);
        out
    }
}

impl From<Piece> for Pieces {
    fn from(piece: Piece) -> Self {
        let mut out = Self::default();
        out.push(piece);
        out
    }
}

impl Pieces {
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

    /// Appends `piece`.
    pub(crate) fn push(&mut self, piece: Piece) {
        match piece {
            Piece::Copy(range) => self.copy(range),
            Piece::Bytes(bytes) => self.bytes(bytes),
            Piece::Zeros(len) => self.zeros(len),
            #[cfg(feature = "jpeg")]
            Piece::Mpf {
                range,
                moved,
                grown,
            } => {
                self.len = self
                    .len
                    .saturating_add(range.end.saturating_sub(range.start));
                self.list.push(Piece::Mpf {
                    range,
                    moved,
                    grown,
                });
            }
        }
    }

    /// Appends another list.
    #[cfg(feature = "container")]
    pub(crate) fn extend(&mut self, other: Self) {
        for piece in other.list {
            self.push(piece);
        }
    }

    /// The total output length.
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

    /// Writes the pieces to `sink`, taking copied ranges from `input`: a
    /// slice's are passed on as they are, a stream's read in steps of at
    /// most [`STEP`] bytes.
    pub(crate) fn emit(
        &self,
        input: &mut impl Input,
        sink: &mut impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        // The step buffer for reads, allocated at the first.
        let mut buf = Vec::new();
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
                Piece::Copy(range) => copy(input, range.clone(), &mut buf, sink)?,
                #[cfg(feature = "jpeg")]
                Piece::Mpf {
                    range,
                    moved,
                    grown,
                } => {
                    // One segment held at a time.
                    let bytes = input.bytes(range.clone())?;
                    match super::jpeg::patch_mpf(&bytes, *moved, *grown) {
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

/// Writes the bytes in `range` of `input` to `sink`: at once if `input` is
/// a slice that holds them, else read through `buf` in [`STEP`]s.
fn copy(
    input: &mut impl Input,
    range: Range<u64>,
    buf: &mut Vec<u8>,
    sink: &mut impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    if let Some(data) = input.as_slice()
        && let Ok(bytes) = Slice(data).get(range.clone())
    {
        return sink(bytes);
    }
    buf.resize(STEP, 0);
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
    Ok(())
}

#[cfg(feature = "container")]
#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::ops::Range;

    use super::{Edits, Pieces};
    use crate::container::Slice;

    const ORIGINAL: &[u8] = b"0123456789";

    /// `ORIGINAL` with `edits`, each a range and the bytes put there.
    fn edited(edits: &[(Range<u64>, &[u8])]) -> Vec<u8> {
        let mut list = Edits::default();
        for (range, with) in edits {
            list.push(range.clone(), Pieces::from(with.to_vec()));
        }
        let pieces = list.apply(ORIGINAL.len() as u64);
        let out = pieces.to_vec(&mut Slice(ORIGINAL)).unwrap();
        assert_eq!(pieces.len(), out.len() as u64);
        out
    }

    #[test]
    fn an_insertion_at_either_end_of_a_removal_is_made_once() {
        // In either order: the removal must not be copied back.
        assert_eq!(edited(&[(2..5, b""), (2..2, b"ab")]), b"01ab56789");
        assert_eq!(edited(&[(2..2, b"ab"), (2..5, b"")]), b"01ab56789");
        assert_eq!(edited(&[(5..5, b"ab"), (2..5, b"")]), b"01ab56789");
    }

    #[test]
    fn insertions_at_the_ends_of_the_file() {
        assert_eq!(edited(&[(0..0, b"ab")]), b"ab0123456789");
        assert_eq!(edited(&[(10..10, b"ab")]), b"0123456789ab");
        assert_eq!(edited(&[(0..0, b"a"), (0..2, b"")]), b"a23456789");
    }

    #[test]
    fn two_insertions_at_one_place_keep_their_order() {
        assert_eq!(edited(&[(4..4, b"a"), (4..4, b"b")]), b"0123ab456789");
    }

    #[test]
    fn adjacent_edits_and_patches() {
        assert_eq!(
            edited(&[(6..8, b"x"), (2..4, b""), (4..6, b"yz")]),
            b"01yzx89"
        );
        assert_eq!(edited(&[(9..10, b"!"), (0..1, b"?")]), b"?12345678!");
    }

    #[test]
    fn a_removal_inside_another_adds_nothing() {
        assert_eq!(edited(&[(2..8, b""), (4..6, b"")]), b"0189");
        assert_eq!(edited(&[(2..8, b""), (4..8, b"")]), b"0189");
    }

    #[cfg(feature = "webp")]
    #[test]
    fn a_shift_counts_the_changes_before_it() {
        let mut edits = Edits::default();
        edits.remove(2..5);
        edits.push(7..7, Pieces::from(b"ab".to_vec()));
        assert_eq!(edits.shift(2), 0);
        assert_eq!(edits.shift(3), -3);
        assert_eq!(edits.shift(7), -3);
        assert_eq!(edits.shift(u64::MAX), -1);
    }
}
