//! The block the writer copies from: the TIFF block the model was read
//! from, in memory or as a stream.

use alloc::borrow::Cow;
use core::ops::Range;

/// The TIFF block the model was read from, as the writer reads it: a slice in
/// memory, or a [`View`] of a file, which may be read on demand. The writer
/// only needs its length and a few small reads; image data is copied by range,
/// never read into the plan.
///
/// [`View`]: crate::tiff::View
pub(crate) trait Source {
    /// The length of the block.
    fn len(&self) -> u64;
    /// The bytes in `range`, or `None` past the end.
    fn get(&self, range: Range<u64>) -> Option<Cow<'_, [u8]>>;
}

impl Source for &[u8] {
    fn len(&self) -> u64 {
        u64::try_from(<[u8]>::len(self)).unwrap_or(u64::MAX)
    }

    fn get(&self, range: Range<u64>) -> Option<Cow<'_, [u8]>> {
        let start = usize::try_from(range.start).ok()?;
        let end = usize::try_from(range.end).ok()?;
        <[u8]>::get(self, start..end).map(Cow::Borrowed)
    }
}

impl Source for crate::tiff::View<'_> {
    fn len(&self) -> u64 {
        u64::try_from(crate::tiff::View::len(self)).unwrap_or(u64::MAX)
    }

    fn get(&self, range: Range<u64>) -> Option<Cow<'_, [u8]>> {
        crate::tiff::View::get(self, range)
    }
}
