//! `Read + Seek` streams that count, fail or hold more than memory.

use alloc::vec::Vec;
use std::io::{Read, Seek, SeekFrom};

#[cfg(any(
    feature = "jpeg",
    feature = "tiff",
    feature = "heif",
    feature = "png-legacy",
    all(feature = "png", not(feature = "inflate"))
))]
pub(crate) use self::counted::CountedStream;

#[cfg(any(
    feature = "jpeg",
    feature = "tiff",
    feature = "heif",
    feature = "png-legacy",
    all(feature = "png", not(feature = "inflate"))
))]
mod counted {
    use std::io::{Read, Seek, SeekFrom};

    /// A stream over `data` that counts the bytes read from it.
    pub(crate) struct CountedStream<'a> {
        inner: std::io::Cursor<&'a [u8]>,
        read: alloc::rc::Rc<core::cell::Cell<usize>>,
    }

    impl<'a> CountedStream<'a> {
        /// A stream adding to `read`, which outlives it.
        pub(crate) fn sharing(
            data: &'a [u8],
            read: &alloc::rc::Rc<core::cell::Cell<usize>>,
        ) -> Self {
            Self {
                inner: std::io::Cursor::new(data),
                read: read.clone(),
            }
        }
    }

    #[cfg(any(feature = "jpeg", feature = "heif", feature = "png-legacy"))]
    impl<'a> CountedStream<'a> {
        /// A stream with a count of its own.
        pub(crate) fn new(data: &'a [u8]) -> Self {
            Self::sharing(data, &alloc::rc::Rc::default())
        }

        /// The bytes read so far.
        pub(crate) fn bytes_read(&self) -> usize {
            self.read.get()
        }
    }

    impl Read for CountedStream<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read.set(self.read.get() + n);
            Ok(n)
        }
    }

    impl Seek for CountedStream<'_> {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(to)
        }
    }
}

/// A stream over `data` whose reads at or past `fail_from` fail, and whose
/// reads before it stop there.
#[cfg(feature = "tiff")]
pub(crate) struct FailingStream<'a> {
    inner: std::io::Cursor<&'a [u8]>,
    fail_from: u64,
}

#[cfg(feature = "tiff")]
impl<'a> FailingStream<'a> {
    pub(crate) fn new(data: &'a [u8], fail_from: u64) -> Self {
        Self {
            inner: std::io::Cursor::new(data),
            fail_from,
        }
    }
}

#[cfg(feature = "tiff")]
impl Read for FailingStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.fail_from.saturating_sub(self.inner.position());
        if left == 0 {
            return Err(std::io::Error::other("disk gone"));
        }
        let n = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        self.inner.read(&mut buf[..n])
    }
}

#[cfg(feature = "tiff")]
impl Seek for FailingStream<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

/// A stream of `len` bytes, zeros but for `head` at the start and `tail` at
/// the end, so files of 4 GiB and more need not be stored.
pub(crate) struct Sparse {
    head: Vec<u8>,
    tail: Vec<u8>,
    len: u64,
    at: u64,
}

impl Sparse {
    pub(crate) fn new(head: Vec<u8>, tail: Vec<u8>, len: u64) -> Self {
        Self {
            head,
            tail,
            len,
            at: 0,
        }
    }
}

impl Read for Sparse {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.len.saturating_sub(self.at);
        let n = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let tail_at = self.len - self.tail.len() as u64;
        for (i, byte) in buf[..n].iter_mut().enumerate() {
            let at = self.at + i as u64;
            *byte = if at < self.head.len() as u64 {
                self.head[at as usize]
            } else if at >= tail_at {
                self.tail[(at - tail_at) as usize]
            } else {
                0
            };
        }
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Sparse {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => at,
            SeekFrom::End(back) => self.len.saturating_add_signed(back),
            SeekFrom::Current(by) => self.at.saturating_add_signed(by),
        };
        Ok(self.at)
    }
}
