//! The new Exif block for a file that keeps Exif as one payload: built
//! against the file's own block, decoded as the reader decodes it, so that
//! it is a minimal diff of the old one.

use alloc::borrow::Cow;
use alloc::vec::Vec;

use super::ExifWriter;
use crate::container::{Input, Located};
use crate::diagnostic::Diagnostics;
use crate::error::Result;
use crate::exif::Exif;

impl ExifWriter<'_> {
    /// The new TIFF block for a file whose Exif payload is at `located`,
    /// built against the file's own block (or the caller's source), so that
    /// it is a minimal diff of the old one.
    pub(crate) fn block_for(
        &self,
        exif: &Exif,
        input: &mut impl Input,
        located: &Located,
    ) -> Result<Vec<u8>> {
        let own = self.own_source(input, located)?;
        let source = self.source.or(own.as_deref());
        ExifWriter { source, ..*self }.encode(exif)
    }

    /// The file's own Exif block, read by the reader's own function, to serve
    /// as the writer's source (`None` if the file has none or the caller gave a
    /// source): borrowed only where the block is stored as it is in a file held
    /// in memory, and owned where it is read from a stream or decoded. So the
    /// source is exactly the block the model was read from: decoded the same
    /// way, without the same Exif header quirk, and cut short where the file
    /// is. Both write paths take it from here, so they agree.
    ///
    /// Memory stays bounded by the metadata: a block this build cannot decode
    /// fails before it is read; one stored over its share of
    /// [`Limits::max_metadata`] is refused; a compressed one is decompressed as
    /// it is read, output capped the same way.
    ///
    /// # Errors
    ///
    /// When the block cannot serve, the write fails rather than silently giving
    /// a different file: [`Error::Unsupported`] if this build cannot decode it,
    /// [`Error::LimitExceeded`] past the cap, or the decoding error.
    ///
    /// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
    /// [`Error::Unsupported`]: crate::Error::Unsupported
    /// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
    fn own_source<'i>(
        &self,
        input: &'i mut impl Input,
        located: &Located,
    ) -> Result<Option<Cow<'i, [u8]>>> {
        if self.source.is_some() {
            return Ok(None);
        }
        let block = located.read_block(input, &self.limits, &mut Diagnostics::default())?;
        block.map(|block| block.bytes(input)).transpose()
    }
}
