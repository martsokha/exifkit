//! The new Exif block for a file that keeps Exif as one payload: built
//! against the file's own block, decoded as the reader decodes it, so that
//! it is a minimal diff of the old one.

use alloc::borrow::Cow;
use alloc::vec::Vec;

use super::Encoder;
use crate::codec::Limit;
use crate::container::{self, Input, Located};
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::model::Exif;

/// The new TIFF block for a file whose Exif payload is at `located`, built
/// against the file's own block (or `options.source`), so that it is a
/// minimal diff of the old one.
pub(crate) fn block_for(
    exif: &Exif,
    input: &mut impl Input,
    located: &Located,
    options: &Encoder<'_>,
) -> Result<Vec<u8>> {
    let own = source_in(input, located, options)?;
    let mut options = *options;
    options.source = options.source.or(own.as_deref());
    options.encode(exif)
}

/// The file's own Exif block, decoded as the reader decodes it, to serve as
/// the writer's source (`None` if the file has none or the caller gave a
/// source). Both write paths take it from here, so they agree.
///
/// Memory stays bounded by the metadata: a block this build cannot decode
/// fails before it is read; a raw block over
/// [`Limits::max_metadata`](crate::codec::Limits::max_metadata) is refused; a
/// compressed one is decompressed as it is read, output capped the same way.
///
/// # Errors
///
/// When the block cannot serve, the write fails rather than silently giving
/// a different file: [`Error::Unsupported`] if this build cannot decode it,
/// [`Error::LimitExceeded`] past the cap, or the decoding error.
fn source_in(
    input: &mut impl Input,
    located: &Located,
    options: &Encoder<'_>,
) -> Result<Option<Vec<u8>>> {
    let (Some(range), None) = (&located.exif, options.source) else {
        return Ok(None);
    };
    let limits = &options.limits;
    let file_len = input
        .len()?
        .and_then(|len| usize::try_from(len).ok())
        .unwrap_or(usize::MAX);
    let budget = limits.metadata_budget(file_len);
    let mut diagnostics = Diagnostics::default();
    if !container::decodable(located.encoding) {
        // Fails with the reason (a disabled feature), before reading.
        container::tiff_payload(Cow::Borrowed(&[]), located.encoding, 0, &mut diagnostics)?;
    }
    #[cfg(feature = "jxl-brob")]
    if located.encoding == container::Encoding::Brotli {
        return container::decode_brob(input, range.clone(), budget).map(Some);
    }
    let max = u64::try_from(limits.max_metadata).unwrap_or(u64::MAX);
    if range.end.saturating_sub(range.start) > max {
        return Err(Error::LimitExceeded(Limit::Metadata));
    }
    let payload = container::read_range(input, range.clone())?;
    let (block, _) = container::tiff_payload(
        Cow::Owned(payload),
        located.encoding,
        budget,
        &mut diagnostics,
    )?;
    Ok(Some(block.into_owned()))
}
