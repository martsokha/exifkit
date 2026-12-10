//! The new Exif block for a file that keeps Exif as one payload: built
//! against the file's own block, decoded as the reader decodes it, so that
//! it is a minimal diff of the old one.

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
        let mut options = *self;
        options.source = options.source.or(own.as_deref());
        options.encode(exif)
    }

    /// The file's own Exif block, read by the reader's own function, to serve
    /// as the writer's source (`None` if the file has none or the caller gave a
    /// source). So the source is exactly the block the model was read from:
    /// decoded the same way, without the same `Exif\0\0` quirk, and cut short
    /// where the file is. Both write paths take it from here, so they agree.
    ///
    /// Memory stays bounded by the metadata: a block this build cannot decode
    /// fails before it is read; one stored over its share of
    /// [`Limits::max_metadata`](field@crate::Limits::max_metadata) is refused;
    /// a compressed one is decompressed as it is read, output capped the same
    /// way.
    ///
    /// # Errors
    ///
    /// When the block cannot serve, the write fails rather than silently giving
    /// a different file: [`Error::Unsupported`](crate::Error::Unsupported) if
    /// this build cannot decode it,
    /// [`Error::LimitExceeded`](crate::Error::LimitExceeded) past the cap, or
    /// the decoding error.
    fn own_source(&self, input: &mut impl Input, located: &Located) -> Result<Option<Vec<u8>>> {
        if self.source.is_some() || located.exif.is_none() {
            return Ok(None);
        }
        let limits = &self.limits;
        let len = input.len()?;
        let file_len = len
            .and_then(|len| usize::try_from(len).ok())
            .unwrap_or(usize::MAX);
        let budget = limits.metadata_budget(file_len);
        let mut diagnostics = Diagnostics::default();
        let block = located.read_tiff(input, len, budget, limits.max_metadata, &mut diagnostics)?;
        Ok(block.map(|block| block.bytes.into_owned()))
    }
}
