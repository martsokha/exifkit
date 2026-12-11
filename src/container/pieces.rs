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
    /// images it indexes moved by `moved` and the primary image's size grown by
    /// `grown` as it is written (see [`patch_mpf`]): a plan then holds the
    /// change, never the patched bytes, so many patched segments cost no memory
    /// until each is written, one at a time. The segment keeps its length; one
    /// that cannot be parsed is copied as it is.
    ///
    /// [`patch_mpf`]: super::jpeg::patch_mpf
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

    /// Puts the changes in the order they are made, by where they start
    /// (two insertions at one place in the order they were added), and
    /// drops a removal inside another, which adds nothing. [`Self::apply`]
    /// and [`Self::relocation`] both work from it, so they agree.
    fn normalize(&mut self) {
        self.0.sort_by_key(|(range, _)| (range.start, range.end));
        let mut covered = 0u64;
        self.0.retain(|(range, with)| {
            let inside = with.len == 0 && range.start < covered && range.end <= covered;
            if !inside {
                covered = covered.max(range.end);
            }
            !inside
        });
    }

    /// Where the bytes of the original end up once the changes are made,
    /// indexed for many queries.
    #[cfg(feature = "heif")]
    pub(crate) fn relocation(&mut self) -> Relocation {
        self.normalize();
        let change = |(range, with): &(Range<u64>, Pieces)| {
            i128::from(with.len) - i128::from(range.end.saturating_sub(range.start))
        };
        let mut by_end: Vec<_> = self.0.iter().map(|e| (e.0.end, change(e))).collect();
        by_end.sort_by_key(|&(end, _)| end);
        let mut shift = 0i128;
        let ends = by_end
            .into_iter()
            .map(|(end, delta)| {
                shift += delta;
                (end, shift)
            })
            .collect();
        let mut spans: Vec<_> = self
            .0
            .iter()
            .filter(|(range, _)| !range.is_empty())
            .map(|e| (e.0.clone(), change(e)))
            .collect();
        spans.sort_by_key(|(range, _)| range.start);
        let mut grown = 0i128;
        let spans = spans
            .into_iter()
            .map(|(range, delta)| {
                grown += delta;
                (range, grown)
            })
            .collect();
        Relocation { ends, spans }
    }

    /// The pieces of the `len`-byte original with the changes made. The
    /// changes must not overlap, but for a removal inside another, which
    /// adds nothing. They are made in order of where they start, an
    /// insertion before a change that starts where it goes, and two
    /// insertions at one place in the order they were added.
    pub(crate) fn apply(mut self, len: u64) -> Pieces {
        self.normalize();
        let mut out = Pieces::default();
        let mut copied_to = 0u64;
        for (range, with) in self.0 {
            debug_assert!(range.end <= len, "a change past the end");
            debug_assert!(
                range.start >= copied_to,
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

/// Where the bytes of a `len`-byte original end up once [`Edits`] are
/// made: each query a binary search.
#[cfg(feature = "heif")]
pub(crate) struct Relocation {
    /// Each change's end, in order, and how far the changes that end there
    /// or before move what follows.
    ends: Vec<(u64, i128)>,
    /// Each non-empty change, in order (they do not overlap), and how much
    /// it and those before it change the length.
    spans: Vec<(Range<u64>, i128)>,
}

#[cfg(feature = "heif")]
impl Relocation {
    /// Where the byte of the original at `at`, outside every change, ends
    /// up: moved by every change that ends at or before it (an insertion at
    /// `at` goes before it).
    pub(crate) fn moved(&self, at: u64) -> u64 {
        let before = self.ends.partition_point(|&(end, _)| end <= at);
        let shift = before
            .checked_sub(1)
            .and_then(|i| self.ends.get(i))
            .map_or(0, |&(_, shift)| shift);
        u64::try_from(i128::from(at) + shift).unwrap_or(0)
    }

    /// The length of `range` of the original once the changes inside it
    /// (each a non-empty range within it) are made.
    pub(crate) fn grown(&self, range: &Range<u64>) -> u64 {
        let total = |n: usize| {
            n.checked_sub(1)
                .and_then(|i| self.spans.get(i))
                .map_or(0, |(_, grown)| *grown)
        };
        let first = self.spans.partition_point(|(r, _)| r.start < range.start);
        let past = self.spans.partition_point(|(r, _)| r.end <= range.end);
        let delta = if first < past {
            total(past) - total(first)
        } else {
            0
        };
        let len = i128::from(range.end.saturating_sub(range.start));
        u64::try_from(len + delta).unwrap_or(0)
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
    #[cfg(feature = "heif")]
    fn relocation_agrees_with_every_change() {
        // Removals, a growth, a patch, an insertion inside and one at the end.
        let changes: [(Range<u64>, &[u8]); 6] = [
            (10..14, b""),
            (20..22, b"abcdef"),
            (30..30, b"xy"),
            (40..43, b"123"),
            (50..60, b""),
            (100..100, b"tail"),
        ];
        let mut list = Edits::default();
        for (range, with) in &changes {
            list.push(range.clone(), Pieces::from(with.to_vec()));
        }
        let index = list.relocation();
        let delta = |(range, with): &(Range<u64>, &[u8])| {
            with.len() as i64 - (range.end - range.start) as i64
        };
        for at in 0..=100u64 {
            let moved: i64 = changes.iter().filter(|(r, _)| r.end <= at).map(delta).sum();
            assert_eq!(index.moved(at), (at as i64 + moved) as u64, "at {at}");
        }
        for (start, end) in [(0, 100), (5, 25), (14, 20), (25, 45), (45, 100), (60, 100)] {
            let inside: i64 = changes
                .iter()
                .filter(|(r, _)| !r.is_empty() && start <= r.start && r.end <= end)
                .map(delta)
                .sum();
            let expected = ((end - start) as i64 + inside) as u64;
            assert_eq!(index.grown(&(start..end)), expected, "{start}..{end}");
        }
    }

    #[test]
    #[cfg(feature = "heif")]
    fn a_removal_inside_another_counts_once() {
        // The same removal twice and one inside it, as `apply` makes them:
        // once.
        let mut list = Edits::default();
        for range in [4..8, 4..8, 5..7] {
            list.remove(range);
        }
        list.push(9..9, Pieces::from(b"xy".to_vec()));
        let index = list.relocation();
        assert_eq!(index.moved(8), 4);
        assert_eq!(index.moved(9), 7);
        // An insertion is not inside a range, removals are.
        assert_eq!(index.grown(&(0..10)), 6);
        let changes: [(Range<u64>, &[u8]); 4] =
            [(4..8, b""), (4..8, b""), (5..7, b""), (9..9, b"xy")];
        assert_eq!(edited(&changes), b"01238xy9");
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
