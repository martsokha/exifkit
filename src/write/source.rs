//! The new Exif block for a file that keeps Exif as one payload: built
//! against the file's own block, decoded as the reader decodes it, so that
//! it is a minimal diff of the old one.

use alloc::vec::Vec;

use super::ExifWriter;
use crate::container::{self, Input, Located};
use crate::diagnostic::Diagnostics;
use crate::error::Result;
use crate::exif::Exif;

/// The new TIFF block for a file whose Exif payload is at `located`, built
/// against the file's own block (or `options.source`), so that it is a
/// minimal diff of the old one.
pub(crate) fn block_for(
    exif: &Exif,
    input: &mut impl Input,
    located: &Located,
    options: &ExifWriter<'_>,
) -> Result<Vec<u8>> {
    let own = source_in(input, located, options)?;
    let mut options = *options;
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
fn source_in(
    input: &mut impl Input,
    located: &Located,
    options: &ExifWriter<'_>,
) -> Result<Option<Vec<u8>>> {
    if options.source.is_some() {
        return Ok(None);
    }
    let limits = &options.limits;
    let file_len = input
        .len()?
        .and_then(|len| usize::try_from(len).ok())
        .unwrap_or(usize::MAX);
    let budget = limits.metadata_budget(file_len);
    let mut diagnostics = Diagnostics::default();
    let block = container::read_tiff(
        input,
        located,
        budget,
        limits.max_metadata,
        &mut diagnostics,
    )?;
    Ok(block.map(|block| block.bytes.into_owned()))
}
