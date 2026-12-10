//! Random-access input shared by the container scanners.

#[cfg(feature = "container")]
use crate::error::Error;
use crate::error::Result;

/// The step a long range is read in: what copying, CRC checks and
/// [`InputExt::read_range`] hold of it at a time.
pub(super) const STEP: usize = 64 * 1024;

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

    /// All of the input, if it is in memory.
    fn as_slice(&self) -> Option<&[u8]> {
        None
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
    /// buffer grows by at most [`STEP`] bytes at a time as bytes arrive, so
    /// a range claiming more than the input holds fails before allocating
    /// it.
    fn read_range(&mut self, range: core::ops::Range<u64>) -> Result<alloc::vec::Vec<u8>> {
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
            let n = range
                .end
                .saturating_sub(at)
                .min(u64::try_from(STEP).unwrap_or(u64::MAX));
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
        let mut found = None;
        self.for_each_step(range, &mut [0u8; 256], |at, step| {
            found = step
                .iter()
                .position(|&b| matches(b))
                .map(|i| at.saturating_add(u64::try_from(i).unwrap_or(0)));
            found.is_none()
        })?;
        Ok(found)
    }

    /// Passes the bytes in `range` to `f` in steps of `buf.len()` bytes, each
    /// with where it starts, while `f` returns `true`, so a range of any
    /// length is read in bounded memory. Returns `false` if the input ends
    /// first (or `buf` is empty).
    #[cfg(any(feature = "jpeg", feature = "png"))]
    fn for_each_step(
        &mut self,
        range: core::ops::Range<u64>,
        buf: &mut [u8],
        mut f: impl FnMut(u64, &[u8]) -> bool,
    ) -> Result<bool> {
        let step = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        let mut at = range.start;
        while at < range.end {
            let n = usize::try_from(range.end.saturating_sub(at).min(step)).unwrap_or(0);
            let bytes = buf.get_mut(..n).unwrap_or_default();
            if bytes.is_empty() || !self.read_at(at, bytes)? {
                return Ok(false);
            }
            if !f(at, bytes) {
                break;
            }
            at = at.saturating_add(step);
        }
        Ok(true)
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
        self.get(range).map(alloc::borrow::Cow::Borrowed)
    }

    fn as_slice(&self) -> Option<&[u8]> {
        Some(self.0)
    }
}

impl<'a> Slice<'a> {
    /// The bytes in `range`, borrowed from the slice itself (so for longer
    /// than [`Input::bytes`] lends them), failing if it ends first.
    pub(crate) fn get(&self, range: core::ops::Range<u64>) -> Result<&'a [u8]> {
        // An empty range is empty wherever it starts, as `read_range` has it.
        if range.start >= range.end {
            return Ok(&[]);
        }
        let start = usize::try_from(range.start).ok();
        let end = usize::try_from(range.end).ok();
        start
            .zip(end)
            .and_then(|(start, end)| self.0.get(start..end))
            .ok_or(crate::error::Error::Malformed {
                offset: range.start,
                reason: "truncated chunk",
            })
    }
}

/// A `Read + Seek` stream as [`Input`], read through a read-ahead window so
/// that the small reads of a walk cost a system call per window. Its
/// position is kept, so a read where the last one ended does not seek, and
/// its length is measured once. Reads of a window or more bypass it.
#[cfg(feature = "std")]
pub(crate) struct Stream<R> {
    inner: R,
    /// Where `inner` is, if known: unknown at first, and after an error.
    pos: Option<u64>,
    /// The stream's length, once measured.
    len: Option<u64>,
    /// The bytes read ahead (`WINDOW` of them once allocated), the first
    /// `held` of which are those at `window_at`.
    window: alloc::vec::Vec<u8>,
    window_at: u64,
    held: usize,
}

/// The size of a [`Stream`]'s read-ahead window.
#[cfg(feature = "std")]
const WINDOW: usize = 16 * 1024;

#[cfg(feature = "std")]
impl<R> Stream<R> {
    /// Wraps `inner`, wherever it is positioned: the first read seeks.
    pub(crate) const fn new(inner: R) -> Self {
        Self {
            inner,
            pos: None,
            len: None,
            window: alloc::vec::Vec::new(),
            window_at: 0,
            held: 0,
        }
    }
}

#[cfg(feature = "std")]
impl<R: std::io::Read + std::io::Seek> Stream<R> {
    /// Moves the stream to `offset`, unless it is there.
    fn seek_to(&mut self, offset: u64) -> Result<()> {
        if self.pos != Some(offset) {
            self.pos = None;
            self.inner.seek(std::io::SeekFrom::Start(offset))?;
            self.pos = Some(offset);
        }
        Ok(())
    }

    /// Fills `buf` with the bytes at `offset`, straight from the stream.
    fn read_direct(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool> {
        self.seek_to(offset)?;
        // Where a failed read leaves the stream is unspecified.
        self.pos = None;
        match self.inner.read_exact(buf) {
            Ok(()) => {
                self.pos = offset.checked_add(u64::try_from(buf.len()).unwrap_or(u64::MAX));
                Ok(true)
            }
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// Refills the window from `offset`, reading until it holds at least
    /// `need` bytes or the stream ends. Returns how many it holds.
    fn fill(&mut self, offset: u64, need: usize) -> Result<usize> {
        self.window.resize(WINDOW, 0);
        self.held = 0;
        self.window_at = offset;
        self.seek_to(offset)?;
        let mut held = 0;
        while held < need {
            let Some(rest) = self.window.get_mut(held..).filter(|rest| !rest.is_empty()) else {
                break;
            };
            match self.inner.read(rest) {
                Ok(0) => break,
                Ok(n) => held = held.saturating_add(n).min(WINDOW),
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => {
                    self.pos = None;
                    return Err(err.into());
                }
            }
        }
        self.held = held;
        self.pos = offset.checked_add(u64::try_from(held).unwrap_or(u64::MAX));
        Ok(held)
    }

    /// The window's bytes from `offset` on, if it holds that offset.
    fn held_from(&self, offset: u64) -> &[u8] {
        let held = self.window.get(..self.held).unwrap_or_default();
        offset
            .checked_sub(self.window_at)
            .and_then(|skip| usize::try_from(skip).ok())
            .and_then(|skip| held.get(skip..))
            .unwrap_or_default()
    }
}

#[cfg(feature = "std")]
impl<R: std::io::Read + std::io::Seek> Input for Stream<R> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool> {
        // What the window holds of the read, then the rest.
        let held = self.held_from(offset);
        let n = held.len().min(buf.len());
        let (head, rest) = buf.split_at_mut(n);
        head.copy_from_slice(held.get(..n).unwrap_or_default());
        if rest.is_empty() {
            return Ok(true);
        }
        let Some(at) = offset.checked_add(u64::try_from(n).unwrap_or(u64::MAX)) else {
            return Ok(false);
        };
        if rest.len() >= WINDOW {
            return self.read_direct(at, rest);
        }
        if self.fill(at, rest.len())? < rest.len() {
            return Ok(false);
        }
        rest.copy_from_slice(self.window.get(..rest.len()).unwrap_or_default());
        Ok(true)
    }

    fn len(&mut self) -> Result<Option<u64>> {
        if self.len.is_none() {
            self.pos = None;
            let len = self.inner.seek(std::io::SeekFrom::End(0))?;
            self.pos = Some(len);
            self.len = Some(len);
        }
        Ok(self.len)
    }
}

/// An [`Input`] seen from `by` bytes in: what a bare Exif block looks like
/// after the Exif header it starts with in a JPEG.
pub(crate) struct Skip<'a, I: ?Sized> {
    inner: &'a mut I,
    by: u64,
}

impl<'a, I: Input + ?Sized> Skip<'a, I> {
    pub(crate) const fn new(inner: &'a mut I, by: u64) -> Self {
        Self { inner, by }
    }
}

impl<I: Input + ?Sized> Input for Skip<'_, I> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool> {
        match offset.checked_add(self.by) {
            Some(offset) => self.inner.read_at(offset, buf),
            None => Ok(false),
        }
    }

    fn len(&mut self) -> Result<Option<u64>> {
        Ok(self.inner.len()?.map(|len| len.saturating_sub(self.by)))
    }

    fn as_slice(&self) -> Option<&[u8]> {
        let by = usize::try_from(self.by).ok()?;
        self.inner.as_slice()?.get(by..)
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
        let mut stream = Stream::new(std::io::Cursor::new(&data[..]));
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

    /// A stream that counts its seeks, and fails the read it is told to.
    #[cfg(feature = "std")]
    struct Watched {
        inner: std::io::Cursor<Vec<u8>>,
        seeks: usize,
        reads: usize,
        fail_read: Option<usize>,
    }

    #[cfg(feature = "std")]
    impl Watched {
        fn new(data: &[u8]) -> Stream<Self> {
            Stream::new(Self {
                inner: std::io::Cursor::new(data.to_vec()),
                seeks: 0,
                reads: 0,
                fail_read: None,
            })
        }
    }

    #[cfg(feature = "std")]
    impl std::io::Read for Watched {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            if self.fail_read == Some(self.reads) {
                // Move the stream, as a failed read may.
                self.inner.set_position(3);
                return Err(std::io::Error::other("failed read"));
            }
            self.inner.read(buf)
        }
    }

    #[cfg(feature = "std")]
    impl std::io::Seek for Watched {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            self.seeks += 1;
            self.inner.seek(to)
        }
    }

    #[test]
    #[cfg(feature = "std")]
    fn stream_reads_agree_with_slice_reads() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let mut stream = Watched::new(&data);
        let mut slice = Slice(&data);
        // A fixed xorshift sequence of offsets and lengths, around the end
        // and the window's size too.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        for _ in 0..5_000 {
            let offset = next(110_000);
            let len = 1 + match next(3) {
                0 => next(16),
                1 => next(4096),
                _ => next(3 * WINDOW as u64),
            } as usize;
            let (mut a, mut b) = (alloc::vec![0; len], alloc::vec![0; len]);
            let read = slice.read_at(offset, &mut a).unwrap();
            assert_eq!(
                stream.read_at(offset, &mut b).unwrap(),
                read,
                "{offset}+{len}"
            );
            if read {
                assert_eq!(a, b, "{offset}+{len}");
            }
        }
    }

    #[test]
    #[cfg(feature = "std")]
    fn sequential_stream_reads_do_not_seek() {
        let data: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        let mut stream = Watched::new(&data);
        let mut at = 0u64;
        // Small reads, reads across the window's end, and reads larger than
        // the window, each starting where the last one ended.
        for len in [2, 2, 100, WINDOW - 50, 100, WINDOW, 4, 3 * WINDOW, 2, 1] {
            let mut buf = alloc::vec![0; len];
            assert!(stream.read_at(at, &mut buf).unwrap());
            assert_eq!(buf, data[at as usize..at as usize + len]);
            at += len as u64;
        }
        // The first read seeks, as the stream may be anywhere.
        assert_eq!(stream.inner.seeks, 1);
        // Reading back within the window does not seek either.
        let mut buf = [0u8; 4];
        assert!(stream.read_at(at - 3, &mut buf[..3]).unwrap());
        assert_eq!(stream.inner.seeks, 1);
        // Measuring the stream seeks once, however often it is asked.
        assert_eq!(stream.len().unwrap(), Some(200_000));
        assert_eq!(stream.len().unwrap(), Some(200_000));
        assert_eq!(stream.inner.seeks, 2);
        // Then a read elsewhere seeks back, and reads what is there.
        assert!(stream.read_at(0, &mut buf).unwrap());
        assert_eq!(buf, data[..4]);
        assert_eq!(stream.inner.seeks, 3);
    }

    #[test]
    #[cfg(feature = "std")]
    fn stream_reads_past_the_end_fail_cleanly() {
        let data: Vec<u8> = (0..10u8).collect();
        let mut stream = Watched::new(&data);
        let mut four = [0u8; 4];
        assert!(!stream.read_at(8, &mut four).unwrap());
        assert!(!stream.read_at(10, &mut four[..1]).unwrap());
        assert!(!stream.read_at(u64::from(u32::MAX), &mut four).unwrap());
        assert!(!stream.read_at(0, &mut alloc::vec![0; WINDOW + 1]).unwrap());
        assert!(stream.read_at(6, &mut four).unwrap());
        assert_eq!(four, [6, 7, 8, 9]);
        // Partly in the window and partly past the end.
        assert!(!stream.read_at(9, &mut [0u8; 2]).unwrap());
        assert_eq!(stream.len().unwrap(), Some(10));
        assert!(stream.read_at(0, &mut four).unwrap());
        assert_eq!(four, [0, 1, 2, 3]);
    }

    #[test]
    #[cfg(feature = "std")]
    fn a_failed_stream_read_does_not_trust_the_position() {
        let data: Vec<u8> = (0..100u8).collect();
        let mut stream = Watched::new(&data);
        stream.inner.fail_read = Some(1);
        let mut four = [0u8; 4];
        assert!(stream.read_at(20, &mut four).is_err());
        // The failed read moved the stream: the next read seeks back.
        assert!(stream.read_at(24, &mut four).unwrap());
        assert_eq!(four, [24, 25, 26, 27]);
        assert_eq!(stream.inner.seeks, 2);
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
