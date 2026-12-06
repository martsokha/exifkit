//! Random-access input shared by the container scanners.

#[cfg(feature = "container")]
use crate::error::Error;
use crate::error::Result;

/// Random-access reads, implemented for byte slices and (with `std`) for
/// `Read + Seek` streams.
pub(crate) trait Input {
    /// Fills `buf` with the bytes at `offset`. Returns `Ok(false)` if the
    /// input ends first.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool>;

    /// The total length, if known.
    fn len(&mut self) -> Result<Option<u64>>;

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

    /// The bytes in `range`, failing if the input ends first: borrowed from
    /// a slice, read into memory from a stream.
    fn bytes(&mut self, range: core::ops::Range<u64>) -> Result<alloc::borrow::Cow<'_, [u8]>>
    where
        Self: Sized,
    {
        super::read_range(self, range).map(alloc::borrow::Cow::Owned)
    }

    /// Reads `N` bytes at `offset`, or `None` past the end.
    #[cfg(any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl"))]
    fn array<const N: usize>(&mut self, offset: u64) -> Result<Option<[u8; N]>>
    where
        Self: Sized,
    {
        let mut buf = [0u8; N];
        Ok(self.read_at(offset, &mut buf)?.then_some(buf))
    }
}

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
}
