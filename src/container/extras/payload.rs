//! Where an XMP packet or ICC profile is stored in a file, and decoding it:
//! what each format's walk finds, and what turns it into bytes.

use alloc::borrow::Cow;
use alloc::vec::Vec;
use core::ops::Range;

use crate::Limits;
use crate::container::{Input, InputExt, Slice};
use crate::diagnostic::Limit;
use crate::error::{Error, Result};

/// Most bytes a payload may decode to: [`Limits::max_metadata`](field@Limits::max_metadata)'s default.
const LIMIT: usize = Limits::DEFAULT.max_metadata;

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
        let index = |o: u64| usize::try_from(o).unwrap_or(usize::MAX);
        match self {
            Self::Plain(ranges) => match ranges.as_slice() {
                [range] => data.get(index(range.start)..index(range.end)),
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

    /// Reads and decodes the payload, up to [`LIMIT`] bytes.
    fn decode(self, input: &mut impl Input) -> Result<Vec<u8>> {
        match self {
            Self::Plain(ranges) => {
                let total = ranges.iter().fold(0u64, |sum, r| {
                    sum.saturating_add(r.end.saturating_sub(r.start))
                });
                check(total, LIMIT)?;
                let mut out = Vec::new();
                for range in ranges {
                    out.extend(input.read_range(range)?);
                }
                Ok(out)
            }
            // Without `inflate` it fails before anything is read.
            #[cfg(feature = "png")]
            Self::Zlib { range, what } => {
                #[cfg(feature = "inflate")]
                {
                    let _ = what;
                    crate::container::png::inflate(&read(input, range, LIMIT)?, LIMIT)
                }
                #[cfg(not(feature = "inflate"))]
                {
                    let _ = range;
                    Err(Error::Unsupported { what })
                }
            }
            // Decompressed as it is read, output capped at LIMIT.
            #[cfg(feature = "jxl")]
            Self::Brotli(range) => crate::container::jxl::decompress(input, range, LIMIT),
            #[cfg(feature = "png-legacy")]
            // The text, hex, takes more than the packet it holds.
            Self::RawProfile { range, compressed } => {
                let cap = crate::container::png::raw_profile_text_cap(LIMIT);
                let text = read(input, range, cap)?;
                crate::container::png::decode_raw_profile(&text, compressed, LIMIT)
            }
        }
    }
}

/// A found payload, from a file held in memory: borrowed when it is stored
/// as is in one range.
pub(crate) fn from_slice(data: &[u8], payload: Option<Payload>) -> Result<Option<Cow<'_, [u8]>>> {
    let Some(payload) = payload else {
        return Ok(None);
    };
    if let Some(bytes) = payload.stored_as_is(data) {
        return Ok(Some(Cow::Borrowed(bytes)));
    }
    payload
        .decode(&mut Slice(data))
        .map(|bytes| Some(Cow::Owned(bytes)))
}

/// A found payload, read from any [`Input`].
#[cfg(feature = "std")]
pub(crate) fn from_input(
    input: &mut impl Input,
    payload: Option<Payload>,
) -> Result<Option<Vec<u8>>> {
    payload.map(|payload| payload.decode(input)).transpose()
}

/// The bytes in `range`, borrowed from a slice, refusing more than `max`.
#[cfg(any(feature = "inflate", feature = "png-legacy"))]
fn read(input: &mut impl Input, range: Range<u64>, max: usize) -> Result<Cow<'_, [u8]>> {
    check(range.end.saturating_sub(range.start), max)?;
    input.bytes(range)
}

/// Refuses a payload over `max` bytes.
fn check(len: u64, max: usize) -> Result<()> {
    if usize::try_from(len).map_or(true, |len| len > max) {
        return Err(Error::LimitExceeded(Limit::Metadata));
    }
    Ok(())
}
