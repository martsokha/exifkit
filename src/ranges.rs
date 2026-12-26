//! Sorted byte ranges: merging, subtracting and overlap tests, shared by
//! the reader (the ranges it accounts for) and the writer (the ranges it
//! keeps, copies or steps over).

use alloc::vec::Vec;
use core::ops::Range;

/// Sorts `ranges` and merges the ones that overlap or touch, in place: the
/// result holds no more memory than its ranges need.
pub(crate) fn merge_ranges<T: Copy + Ord>(mut ranges: Vec<Range<T>>) -> Vec<Range<T>> {
    ranges.sort_by_key(|r| r.start);
    let mut kept: usize = 0;
    for i in 0..ranges.len() {
        let Some(&Range { start, end }) = ranges.get(i) else {
            break;
        };
        match kept.checked_sub(1).and_then(|last| ranges.get_mut(last)) {
            Some(last) if start <= last.end => last.end = last.end.max(end),
            _ => {
                if let Some(slot) = ranges.get_mut(kept) {
                    *slot = start..end;
                }
                kept += 1;
            }
        }
    }
    ranges.truncate(kept);
    ranges.shrink_to_fit();
    ranges
}

/// The parts of `within` not in `minus`, which is sorted and merged.
pub(crate) fn complement<T: Copy + Ord>(within: Range<T>, minus: &[Range<T>]) -> Vec<Range<T>> {
    subtract(core::slice::from_ref(&within), minus)
}

/// The parts of `from` not in `minus`; both sorted and merged.
pub(crate) fn subtract<T: Copy + Ord>(from: &[Range<T>], minus: &[Range<T>]) -> Vec<Range<T>> {
    let mut out = Vec::new();
    let mut cut = minus.iter().peekable();
    for range in from {
        let mut start = range.start;
        while let Some(m) = cut.peek() {
            if m.end <= start {
                cut.next();
                continue;
            }
            if m.start >= range.end {
                break;
            }
            if m.start > start {
                out.push(start..m.start);
            }
            start = start.max(m.end);
            if m.end >= range.end {
                break;
            }
            cut.next();
        }
        if start < range.end {
            out.push(start..range.end);
        }
    }
    out
}

/// Whether `a` and `b` share a byte. Ranges that only touch do not.
pub(crate) fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Whether `range` shares a byte with one of `sorted`, which is sorted and
/// merged ([`merge_ranges`]). An empty `range` strictly inside one counts.
pub(crate) fn any_overlap(sorted: &[Range<u64>], range: &Range<u64>) -> bool {
    // The first range ending past `range.start` is the only one that can
    // overlap it.
    let first = sorted.partition_point(|r| r.end <= range.start);
    sorted.get(first).is_some_and(|r| overlaps(r, range))
}

/// `range` as a range of `u64`, as the writer's ranges are: the reader
/// records ranges of a block, which is at most 4 GiB.
pub(crate) fn widen(range: &Range<u32>) -> Range<u64> {
    u64::from(range.start)..u64::from(range.end)
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::ops::Range;

    use super::subtract;

    /// `subtract`, with ranges written as `(start, end)`.
    fn cut(from: &[(u32, u32)], minus: &[(u32, u32)]) -> Vec<(u32, u32)> {
        let ranges = |pairs: &[(u32, u32)]| -> Vec<Range<u32>> {
            pairs.iter().map(|&(start, end)| start..end).collect()
        };
        subtract(&ranges(from), &ranges(minus))
            .into_iter()
            .map(|r| (r.start, r.end))
            .collect()
    }

    #[test]
    fn subtract_cuts_what_overlaps() {
        // No overlap, and nothing to cut.
        assert_eq!(cut(&[(10, 20)], &[(0, 5), (30, 40)]), [(10, 20)]);
        assert_eq!(cut(&[(10, 20)], &[]), [(10, 20)]);
        // Touching ends are not an overlap.
        assert_eq!(cut(&[(10, 20)], &[(5, 10), (20, 25)]), [(10, 20)]);
        // Partial overlap at either end, and a cut in the middle.
        assert_eq!(cut(&[(10, 20)], &[(5, 12)]), [(12, 20)]);
        assert_eq!(cut(&[(10, 20)], &[(18, 25)]), [(10, 18)]);
        assert_eq!(cut(&[(10, 20)], &[(13, 15)]), [(10, 13), (15, 20)]);
        // Covered whole.
        assert!(cut(&[(10, 20)], &[(10, 20)]).is_empty());
        assert!(cut(&[(10, 20)], &[(0, 30)]).is_empty());
        // One cut across several ranges, and several cuts in one.
        assert_eq!(
            cut(&[(0, 10), (20, 30), (40, 50)], &[(5, 45)]),
            [(0, 5), (45, 50)]
        );
        assert_eq!(
            cut(&[(0, 30)], &[(2, 4), (10, 12), (28, 40)]),
            [(0, 2), (4, 10), (12, 28)]
        );
    }
}
