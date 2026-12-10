//! Models and inputs built with crate-private items.

#[cfg(any(feature = "std", feature = "jpeg", feature = "png-legacy"))]
use crate::container::{Input, Slice};
#[cfg(any(feature = "std", feature = "jpeg", feature = "png-legacy"))]
use crate::error::Result;
use crate::exif::Exif;
use crate::ifd::{Entry, IfdKind};
use crate::tag::Tag;
use crate::value::Value;

/// An [`Exif`] holding each value in the IFD the spec places its tag in.
pub(crate) fn exif_with(values: &[(Tag, Value)]) -> Exif {
    let mut exif = Exif::new();
    for (tag, value) in values {
        let kind = tag.info().map_or(IfdKind::Primary, |i| i.ifd());
        let ifd = exif.ifd_mut(kind);
        ifd.entries.push(Entry::new(*tag, value.clone()));
        ifd.normalize();
    }
    exif
}

/// A slice that counts the bytes read through it.
#[cfg(any(feature = "jpeg", feature = "png-legacy"))]
pub(crate) struct CountedInput<'a> {
    data: Slice<'a>,
    /// The bytes read so far.
    pub(crate) read: usize,
}

#[cfg(any(feature = "jpeg", feature = "png-legacy"))]
impl<'a> CountedInput<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data: Slice(data),
            read: 0,
        }
    }
}

#[cfg(any(feature = "jpeg", feature = "png-legacy"))]
impl Input for CountedInput<'_> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool> {
        self.read += buf.len();
        self.data.read_at(offset, buf)
    }

    fn len(&mut self) -> Result<Option<u64>> {
        self.data.len()
    }
}

/// A slice whose reads touching `failing` fail.
#[cfg(any(feature = "std", feature = "png-legacy"))]
pub(crate) struct FailingInput<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) failing: core::ops::Range<u64>,
}

#[cfg(any(feature = "std", feature = "png-legacy"))]
impl Input for FailingInput<'_> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<bool> {
        let end = offset + buf.len() as u64;
        if offset < self.failing.end && self.failing.start < end {
            return Err(crate::error::Error::Unsupported {
                what: "a failing read",
            });
        }
        Slice(self.data).read_at(offset, buf)
    }

    fn len(&mut self) -> Result<Option<u64>> {
        Ok(Some(self.data.len() as u64))
    }
}
