//! Where an XMP packet or ICC profile is stored in a file, and decoding it:
//! what each format's walk finds, and what turns it into bytes.

use alloc::borrow::Cow;
use alloc::vec::Vec;
use core::ops::Range;

use crate::Limits;
use crate::container::{Input, Slice};
use crate::error::Result;
use crate::limits::check_metadata_len;

/// Where a metadata payload is stored, and how.
pub(crate) enum Payload {
    /// Ranges stored as is, joined in order: one, or the JPEG ICC profile's
    /// segments.
    Plain(Vec<Range<u64>>),
    /// One zlib-compressed range. `what` names it for the error when this
    /// build cannot inflate it.
    #[cfg(feature = "png")]
    Zlib {
        range: Range<u64>,
        what: &'static str,
    },
    /// One Brotli-compressed range: a JPEG XL `brob` box.
    #[cfg(feature = "jxl")]
    Brotli(Range<u64>),
    /// A PNG legacy hex raw profile, zlib-compressed or not.
    #[cfg(feature = "png-legacy")]
    RawProfile { range: Range<u64>, compressed: bool },
}

impl Payload {
    /// One range, stored as is.
    pub(crate) fn plain(range: Range<u64>) -> Self {
        Self::Plain(alloc::vec![range])
    }

    /// The bytes, if they are one range of `data` stored as is.
    fn stored_as_is<'a>(&self, data: &'a [u8]) -> Option<&'a [u8]> {
        match self {
            Self::Plain(ranges) => match ranges.as_slice() {
                [range] => Slice(data).get(range.clone()).ok(),
                _ => None,
            },
            #[cfg(feature = "png")]
            Self::Zlib { .. } => None,
            #[cfg(feature = "jxl")]
            Self::Brotli(_) => None,
            #[cfg(feature = "png-legacy")]
            Self::RawProfile { .. } => None,
        }
    }

    /// The payload's bytes in `data`: borrowed if they are stored as is, else
    /// decoded, up to the default [`Limits::max_metadata`] bytes.
    ///
    /// [`Limits::max_metadata`]: field@Limits::max_metadata
    pub(crate) fn read_slice(self, data: &[u8]) -> Result<Cow<'_, [u8]>> {
        if let Some(bytes) = self.stored_as_is(data) {
            return Ok(Cow::Borrowed(bytes));
        }
        self.decode(&mut Slice(data)).map(Cow::Owned)
    }

    /// Reads and decodes the payload, up to the default
    /// [`Limits::max_metadata`] bytes.
    ///
    /// [`Limits::max_metadata`]: field@Limits::max_metadata
    pub(crate) fn decode(self, input: &mut impl Input) -> Result<Vec<u8>> {
        let max = Limits::DEFAULT.max_metadata;
        match self {
            Self::Plain(ranges) => join(input, &ranges, max),
            // Without `inflate` it fails before anything is read.
            #[cfg(feature = "png")]
            Self::Zlib { range, what } => {
                #[cfg(feature = "inflate")]
                {
                    let _ = what;
                    crate::container::png::inflate(&read(input, range, max)?, max)
                }
                #[cfg(not(feature = "inflate"))]
                {
                    let _ = range;
                    Err(crate::error::Error::Unsupported { what })
                }
            }
            // Decompressed as it is read, output capped at `max`.
            #[cfg(feature = "jxl")]
            Self::Brotli(range) => crate::container::jxl::decompress(input, range, max),
            #[cfg(feature = "png-legacy")]
            // The text, hex, takes more than the packet it holds.
            Self::RawProfile { range, compressed } => {
                let cap = crate::container::png::raw_profile_text_cap(max);
                let text = read(input, range, cap)?;
                crate::container::png::decode_raw_profile(&text, compressed, max)
            }
        }
    }
}

/// The bytes of `ranges` of `input`, joined in order.
///
/// # Errors
///
/// [`Error::LimitExceeded`] past `max` bytes, before anything is read.
///
/// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
pub(crate) fn join(input: &mut impl Input, ranges: &[Range<u64>], max: usize) -> Result<Vec<u8>> {
    let total = ranges.iter().fold(0u64, |sum, r| {
        sum.saturating_add(r.end.saturating_sub(r.start))
    });
    check_metadata_len(total, max)?;
    let mut out = Vec::new();
    for range in ranges {
        out.extend_from_slice(&input.bytes(range.clone())?);
    }
    Ok(out)
}

#[cfg(all(feature = "png", feature = "inflate"))]
fn read(input: &mut impl Input, range: Range<u64>, max: usize) -> Result<Cow<'_, [u8]>> {
    check_metadata_len(range.end.saturating_sub(range.start), max)?;
    input.bytes(range)
}
