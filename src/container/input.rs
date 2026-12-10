//! Random-access input shared by the container scanners.

#[cfg(feature = "container")]
use crate::error::Error;
use crate::error::Result;

/// Random-access reads, implemented for byte slices and (with `std`) for
/// `Read + Seek` streams. Implementers provide the reads; the helpers built
/// on them are [`InputExt`]'s, for every input alike.
pub(crate) trait Input {
    /// Fills `buf` with the bytes at `offset`. Returns `Ok(false)` if the
    /// input ends first.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool>;

    /// The total length, if known.
    fn len(&mut self) -> Result<Option<u64>>;

    /// The bytes in `range`, failing if the input ends first: read into
    /// memory by default, borrowed where the input is a slice.
    fn bytes(&mut self, range: core::ops::Range<u64>) -> Result<alloc::borrow::Cow<'_, [u8]>> {
        self.read_range(range).map(alloc::borrow::Cow::Owned)
    }
}

/// Helpers built on [`Input`]'s reads, for every input: not meant to be
/// overridden, and usable on `dyn Input` too.
pub(crate) trait InputExt: Input {
    /// The total length, which every container walk needs up front.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a stream of unknown length.
    #[cfg(feature = "container")]
    fn known_len(&mut self) -> Result<u64> {
        self.len()?.ok_or(Error::Unsupported {
            what: "stream of unknown length",
        })
    }

    /// Reads `range` into memory, failing if the input ends first. The
    /// buffer grows in 64 KiB steps as bytes arrive, so a range claiming
    /// more than the input holds fails before allocating it.
    fn read_range(&mut self, range: core::ops::Range<u64>) -> Result<alloc::vec::Vec<u8>> {
        const STEP: u64 = 64 * 1024;
        let len = range.end.saturating_sub(range.start);
        // A range longer than memory can address (on 32-bit targets).
        if usize::try_from(len).is_err() {
            return Err(crate::error::Error::LimitExceeded(
                crate::diagnostic::Limit::Alloc,
            ));
        }
        let mut out = alloc::vec::Vec::new();
        let mut at = range.start;
        while at < range.end {
            let n = range.end.saturating_sub(at).min(STEP);
            let start = out.len();
            out.resize(start.saturating_add(usize::try_from(n).unwrap_or(0)), 0);
            if !self.read_at(at, out.get_mut(start..).unwrap_or_default())? {
                return Err(crate::error::Error::Malformed {
                    offset: at,
                    reason: "truncated chunk",
                });
            }
            at = at.saturating_add(n);
        }
        Ok(out)
    }

    /// Reads `N` bytes at `offset`, or `None` past the end.
    #[cfg(any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl"))]
    fn array<const N: usize>(&mut self, offset: u64) -> Result<Option<[u8; N]>> {
        let mut buf = [0u8; N];
        Ok(self.read_at(offset, &mut buf)?.then_some(buf))
    }

    /// The first bytes of `range`, as many as fit in `buf` (fewer if the
    /// range is shorter), read into it. `None` if the input ends first.
    #[cfg(any(feature = "jpeg", feature = "png"))]
    fn head<'b>(
        &mut self,
        range: core::ops::Range<u64>,
        buf: &'b mut [u8],
    ) -> Result<Option<&'b [u8]>> {
        let available = usize::try_from(range.end.saturating_sub(range.start)).unwrap_or(0);
        let head = buf.get_mut(..available.min(buf.len())).unwrap_or_default();
        Ok(self.read_at(range.start, head)?.then_some(&*head))
    }

    /// Where the first byte in `range` that `matches` accepts is, read in
    /// small steps so a range of any length is searched in bounded memory.
    /// `None` if there is none, or the input ends first.
    #[cfg(any(feature = "jpeg", feature = "png"))]
    fn find_in(
        &mut self,
        range: core::ops::Range<u64>,
        mut matches: impl FnMut(u8) -> bool,
    ) -> Result<Option<u64>> {
        const STEP: u64 = 256;
        let mut buf = [0u8; STEP as usize];
        let mut at = range.start;
        while at < range.end {
            let n = usize::try_from(range.end.saturating_sub(at).min(STEP)).unwrap_or(0);
            let step = buf.get_mut(..n).unwrap_or_default();
            if !self.read_at(at, step)? {
                return Ok(None);
            }
            if let Some(found) = step.iter().position(|&b| matches(b)) {
                return Ok(Some(at.saturating_add(u64::try_from(found).unwrap_or(0))));
            }
            at = at.saturating_add(STEP);
        }
        Ok(None)
    }
}

impl<I: Input + ?Sized> InputExt for I {}

/// A byte slice as [`Input`].
pub(crate) struct Slice<'a>(pub(crate) &'a [u8]);

impl Input for Slice<'_> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool> {
        let source = usize::try_from(offset)
            .ok()
            .and_then(|start| self.0.get(start..start.checked_add(buf.len())?));
        Ok(source.is_some_and(|source| {
            buf.copy_from_slice(source);
            true
        }))
    }

    fn len(&mut self) -> Result<Option<u64>> {
        Ok(u64::try_from(self.0.len()).ok())
    }

    fn bytes(&mut self, range: core::ops::Range<u64>) -> Result<alloc::borrow::Cow<'_, [u8]>> {
        // An empty range is empty wherever it starts, as `read_range` has it.
        if range.start >= range.end {
            return Ok(alloc::borrow::Cow::Borrowed(&[]));
        }
        let start = usize::try_from(range.start).ok();
        let end = usize::try_from(range.end).ok();
        match start
            .zip(end)
            .and_then(|(start, end)| self.0.get(start..end))
        {
            Some(bytes) => Ok(alloc::borrow::Cow::Borrowed(bytes)),
            None => Err(crate::error::Error::Malformed {
                offset: range.start,
                reason: "truncated chunk",
            }),
        }
    }
}

/// A `Read + Seek` stream as [`Input`].
#[cfg(feature = "std")]
pub(crate) struct Stream<R>(pub(crate) R);

#[cfg(feature = "std")]
impl<R: std::io::Read + std::io::Seek> Input for Stream<R> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool> {
        use std::io::{ErrorKind, SeekFrom};
        self.0.seek(SeekFrom::Start(offset))?;
        match self.0.read_exact(buf) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == ErrorKind::UnexpectedEof => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn len(&mut self) -> Result<Option<u64>> {
        Ok(Some(self.0.seek(std::io::SeekFrom::End(0))?))
    }
}

/// An [`Input`] seen from `by` bytes in: what a bare Exif block looks like
/// after the `Exif\0\0` it starts with in a JPEG.
#[cfg(feature = "std")]
pub(crate) struct Skip<I> {
    inner: I,
    by: u64,
}

#[cfg(feature = "std")]
impl<I: Input> Skip<I> {
    pub(crate) const fn new(inner: I, by: u64) -> Self {
        Self { inner, by }
    }
}

#[cfg(feature = "std")]
impl<I: Input> Input for Skip<I> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool> {
        match offset.checked_add(self.by) {
            Some(offset) => self.inner.read_at(offset, buf),
            None => Ok(false),
        }
    }

    fn len(&mut self) -> Result<Option<u64>> {
        Ok(self.inner.len()?.map(|len| len.saturating_sub(self.by)))
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    #[test]
    fn slice_reads_are_bounds_checked() {
        let mut input = Slice(&[1, 2, 3]);
        let mut two = [0u8; 2];
        assert!(input.read_at(1, &mut two).unwrap());
        assert_eq!(two, [2, 3]);
        assert!(!input.read_at(2, &mut two).unwrap());
        assert!(!input.read_at(u64::MAX, &mut [0u8; 1]).unwrap());
        assert_eq!(input.len().unwrap(), Some(3));
    }

    #[test]
    #[cfg(feature = "std")]
    fn bytes_agree_on_slices_and_streams() {
        let data = [1u8, 2, 3];
        let mut stream = Stream(std::io::Cursor::new(&data[..]));
        let inverted = core::ops::Range { start: 3, end: 1 };
        for range in [1..3, 2..2, 9..9, inverted] {
            let from_slice = Slice(&data).bytes(range.clone()).unwrap().into_owned();
            let from_stream = stream.bytes(range).unwrap().into_owned();
            assert_eq!(from_slice, from_stream);
        }
        // Past the end, both fail.
        assert!(Slice(&data).bytes(2..5).is_err());
        assert!(stream.bytes(2..5).is_err());
    }

    #[test]
    fn read_range_reads_in_steps_and_refuses_past_the_end() {
        // A length that cannot fit in memory is refused before any read.
        #[cfg(target_pointer_width = "32")]
        assert!(matches!(
            Slice(&[]).read_range(0..u64::MAX),
            Err(crate::error::Error::LimitExceeded(
                crate::diagnostic::Limit::Alloc
            ))
        ));
        let data: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        assert_eq!(
            Slice(&data).read_range(10..150_000).unwrap(),
            &data[10..150_000]
        );
        assert_eq!(Slice(&data).read_range(5..5).unwrap(), Vec::<u8>::new());
        // Claiming far more than the input holds fails without allocating
        // it: as a length memory cannot address on 32-bit targets, at the
        // first step past the input's end on 64-bit ones.
        let expected = |err: &crate::error::Error| {
            if cfg!(target_pointer_width = "32") {
                matches!(
                    err,
                    crate::error::Error::LimitExceeded(crate::diagnostic::Limit::Alloc)
                )
            } else {
                matches!(err, crate::error::Error::Malformed { .. })
            }
        };
        assert!(
            Slice(&data)
                .read_range(0..u64::MAX)
                .is_err_and(|e| expected(&e))
        );
    }
}
