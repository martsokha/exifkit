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
    #[cfg(any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "jxl",
        feature = "heif",
        feature = "cr3"
    ))]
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
mod tests;
