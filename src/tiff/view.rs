//! Bounds-checked reads from a TIFF block, held in memory or read on demand
//! from a stream.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt;
use core::ops::Range;

use super::{ByteOrder, Header};
use crate::container::Input;
use crate::error::{Error, Result};

/// Bounds-checked access to a TIFF block, in memory or read from a stream.
///
/// Every read takes a TIFF-relative offset and returns `None` instead of
/// panicking when it would run past the end of the data. Reads from a block
/// in memory borrow from it (no copy); reads from a stream return owned
/// bytes.
#[derive(Clone, Copy)]
pub(crate) struct View<'a> {
    data: Data<'a>,
    order: ByteOrder,
}

#[derive(Clone, Copy)]
enum Data<'a> {
    Slice(&'a [u8]),
    /// Read on demand: streams, and the TIFF block walks.
    Paged(&'a Paged<'a>),
}

impl fmt::Debug for View<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("View")
            .field("len", &self.len())
            .field("order", &self.order)
            .finish_non_exhaustive()
    }
}

impl<'a> View<'a> {
    /// Creates a reader over a whole TIFF block (header included).
    #[must_use]
    pub(crate) const fn new(data: &'a [u8], order: ByteOrder) -> Self {
        Self {
            data: Data::Slice(data),
            order,
        }
    }

    /// Creates a reader over a TIFF block read on demand from a stream.
    pub(crate) const fn paged(source: &'a Paged<'a>, order: ByteOrder) -> Self {
        Self {
            data: Data::Paged(source),
            order,
        }
    }

    /// Returns the byte order.
    #[must_use]
    pub(crate) const fn byte_order(&self) -> ByteOrder {
        self.order
    }

    /// Returns the length of the block, in bytes.
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        match self.data {
            Data::Slice(data) => data.len(),
            Data::Paged(paged) => usize::try_from(paged.len()).unwrap_or(usize::MAX),
        }
    }

    /// Returns whether `span` lies within the block.
    #[must_use]
    pub(crate) fn contains(&self, span: &Range<u64>) -> bool {
        span.start <= span.end && span.end <= u64::try_from(self.len()).unwrap_or(u64::MAX)
    }

    /// Returns the bytes in `span`, or `None` if they are out of bounds (or,
    /// for a stream, cannot be read: the caller then gets the I/O error).
    #[must_use]
    pub(crate) fn get(&self, span: Range<u64>) -> Option<Cow<'a, [u8]>> {
        match self.data {
            Data::Slice(data) => {
                let start = usize::try_from(span.start).ok()?;
                let end = usize::try_from(span.end).ok()?;
                data.get(start..end).map(Cow::Borrowed)
            }
            Data::Paged(paged) => paged
                .get(span.start, span.end.checked_sub(span.start)?)
                .map(Cow::Owned),
        }
    }

    /// Returns `N` bytes at `offset` as an array.
    #[must_use]
    pub(crate) fn array<const N: usize>(&self, offset: u32) -> Option<[u8; N]> {
        match self.data {
            Data::Slice(data) => {
                let start = usize::try_from(offset).ok()?;
                data.get(start..start.checked_add(N)?)?.try_into().ok()
            }
            Data::Paged(paged) => {
                let mut out = [0u8; N];
                paged.read_into(u64::from(offset), &mut out).then_some(out)
            }
        }
    }

    /// Reads a `u16` at `offset`.
    #[must_use]
    pub(crate) fn u16(&self, offset: u32) -> Option<u16> {
        self.array(offset).map(|b| self.order.u16(b))
    }

    /// Reads a `u32` at `offset`.
    #[must_use]
    pub(crate) fn u32(&self, offset: u32) -> Option<u32> {
        self.array(offset).map(|b| self.order.u32(b))
    }
}

/// Size of a cached page.
const PAGE: u64 = 4096;
/// Most pages cached at once (1 MiB). The cache is dropped when full: IFD
/// walks read in clusters, so a simple reset is enough.
const MAX_PAGES: usize = 256;

/// A TIFF block read on demand from a stream, through a small page cache.
///
/// Only the bytes the parser or writer asks for are read: IFDs, values and
/// the thumbnail, never the image data in between. Reads larger than a page
/// bypass the cache. The first I/O error is kept for [`Paged::take_error`],
/// and the failed read reports out of bounds, so parsing stops cleanly.
pub(crate) struct Paged<'a> {
    len: u64,
    state: RefCell<State<'a>>,
}

/// The mutable part of a [`Paged`]: the input, the page cache and the first
/// error.
struct State<'a> {
    input: &'a mut dyn Input,
    pages: BTreeMap<u64, Vec<u8>>,
    error: Option<Error>,
}

impl<'a> Paged<'a> {
    /// Wraps the first `len` bytes of `input`.
    fn new(input: &'a mut dyn Input, len: u64) -> Self {
        Self {
            len,
            state: RefCell::new(State {
                input,
                pages: BTreeMap::new(),
                error: None,
            }),
        }
    }

    /// The length of the block.
    pub(crate) const fn len(&self) -> u64 {
        self.len
    }

    /// Returns the first I/O error a read hit, if any.
    fn take_error(&self) -> Option<Error> {
        self.state.borrow_mut().error.take()
    }

    /// Reads `len` bytes at `offset`, or `None` if out of bounds or failed.
    pub(crate) fn get(&self, offset: u64, len: u64) -> Option<Vec<u8>> {
        if offset.checked_add(len)? > self.len {
            return None;
        }
        let mut out = alloc::vec![0u8; usize::try_from(len).ok()?];
        self.read_into(offset, &mut out).then_some(out)
    }

    /// Fills `out` with the bytes at `offset`; `false` if they are out of
    /// bounds or the read failed. Does not allocate unless a page is loaded.
    pub(crate) fn read_into(&self, offset: u64, out: &mut [u8]) -> bool {
        let Some(len) = u64::try_from(out.len()).ok() else {
            return false;
        };
        match offset.checked_add(len) {
            Some(end) if end <= self.len => {}
            _ => return false,
        }
        let mut state = self.state.borrow_mut();
        if len > PAGE {
            return state.read(offset, out);
        }
        self.read_cached(&mut state, offset, out).is_some()
    }

    /// Fills `out` from the page cache, loading pages as needed. The caller
    /// has checked the bounds.
    fn read_cached(&self, state: &mut State<'_>, offset: u64, out: &mut [u8]) -> Option<()> {
        let mut at = offset;
        let mut rest = out;
        while !rest.is_empty() {
            let page = at / PAGE;
            let page_start = page * PAGE;
            if !state.pages.contains_key(&page) {
                if state.pages.len() >= MAX_PAGES {
                    state.pages.clear();
                }
                let page_len =
                    usize::try_from(self.len.min(page_start + PAGE) - page_start).ok()?;
                let mut bytes = alloc::vec![0u8; page_len];
                if !state.read(page_start, &mut bytes) {
                    return None;
                }
                state.pages.insert(page, bytes);
            }
            let cached = state.pages.get(&page)?;
            let start = usize::try_from(at - page_start).ok()?;
            let take = rest.len().min(cached.len().checked_sub(start)?);
            if take == 0 {
                return None;
            }
            let (head, tail) = rest.split_at_mut(take);
            head.copy_from_slice(cached.get(start..start.checked_add(take)?)?);
            rest = tail;
            at = at.checked_add(u64::try_from(take).ok()?)?;
        }
        Some(())
    }

    /// Reads the TIFF header at the start of the block.
    ///
    /// # Errors
    ///
    /// The I/O error, if reading failed; [`Error::InvalidHeader`] if the
    /// block is shorter than a header.
    pub(crate) fn header(&self) -> Result<[u8; 8]> {
        let mut header = [0u8; 8];
        if self.read_into(0, &mut header) {
            Ok(header)
        } else {
            Err(self.take_error().unwrap_or(Error::InvalidHeader))
        }
    }
}

impl View<'_> {
    /// Runs `f` over the TIFF block that is the first `len` bytes of
    /// `input`, with its header: borrowed if `input` is in memory, else read
    /// on demand through a [`Paged`] cache. An I/O error a read hit wins over
    /// `f`'s result, whatever it is: a failed read looks out of bounds, which
    /// `f` may have taken for a malformed file.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidHeader`] if the block does not start with a TIFF
    /// header, an I/O error a read hit, or `f`'s error.
    pub(crate) fn with<T>(
        input: &mut dyn Input,
        len: u64,
        f: impl for<'v> FnOnce(View<'v>, Header) -> Result<T>,
    ) -> Result<T> {
        if let Some(data) = input.as_slice() {
            let data = usize::try_from(len)
                .ok()
                .and_then(|len| data.get(..len))
                .unwrap_or(data);
            let header = Header::parse(data)?;
            return f(View::new(data, header.byte_order), header);
        }
        let paged = Paged::new(input, len);
        let result = Header::parse(&paged.header()?)
            .and_then(|header| f(View::paged(&paged, header.byte_order), header));
        match paged.take_error() {
            Some(err) => Err(err),
            None => result,
        }
    }
}

impl State<'_> {
    /// Reads `buf` at `offset` from the input, keeping the first error.
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> bool {
        match self.input.read_at(offset, buf) {
            Ok(true) => true,
            Ok(false) => {
                self.keep(Error::Malformed {
                    offset,
                    reason: "the file ended early while it was read",
                });
                false
            }
            Err(err) => {
                self.keep(err);
                false
            }
        }
    }

    fn keep(&mut self, err: Error) {
        if self.error.is_none() {
            self.error = Some(err);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "std")]
    use crate::container::Slice;

    #[test]
    fn reads_are_bounds_checked() {
        let r = View::new(&[1, 0, 2, 0], ByteOrder::LittleEndian);
        assert_eq!(r.u16(0), Some(1));
        assert_eq!(r.u16(2), Some(2));
        assert_eq!(r.u16(3), None);
        assert_eq!(r.u32(1), None);
        assert_eq!(r.get(u64::MAX - 1..u64::MAX), None);
        assert_eq!(r.get(4..4).as_deref(), Some(&[][..]));
        assert!(r.contains(&(0..4)));
        assert!(!r.contains(&(2..5)));
    }

    #[cfg(feature = "std")]
    /// An input whose reads fail.
    struct Broken;

    #[cfg(feature = "std")]
    impl Input for Broken {
        fn read_at(&mut self, _: u64, _: &mut [u8]) -> Result<bool> {
            Err(Error::Unsupported {
                what: "broken input",
            })
        }

        fn len(&mut self) -> Result<Option<u64>> {
            Ok(Some(100))
        }
    }

    #[test]
    #[cfg(feature = "std")]
    fn a_failed_header_read_reports_the_failure() {
        // Found in review: not `InvalidHeader`, which would hide it.
        let mut input = Broken;
        let paged = Paged::new(&mut input, 100);
        assert!(matches!(paged.header(), Err(Error::Unsupported { .. })));
        // A block shorter than a header is still `InvalidHeader`.
        let mut short = Slice(&[b'I', b'I', 42, 0]);
        let paged = Paged::new(&mut short, 4);
        assert!(matches!(paged.header(), Err(Error::InvalidHeader)));
    }

    #[test]
    #[cfg(feature = "std")]
    fn paged_reads_match_slice_reads() {
        let data: Vec<u8> = (0..20_000u32).map(|i| (i * 7) as u8).collect();
        let mut input = Slice(&data);
        let paged = Paged::new(&mut input, data.len() as u64);
        let a = View::new(&data, ByteOrder::BigEndian);
        let b = View::paged(&paged, ByteOrder::BigEndian);
        for (offset, len) in [
            (0, 8),
            (4090, 12),
            (4095, 2),
            (8000, 9000),
            (19_990, 10),
            (19_995, 10),
            (0, 0),
        ] {
            let span = offset..offset + len;
            assert_eq!(a.get(span.clone()), b.get(span), "{offset}+{len}");
        }
        assert_eq!(a.u32(4094), b.u32(4094));
        assert_eq!(b.len(), data.len());
        assert!(paged.take_error().is_none());
    }
}
