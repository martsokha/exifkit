//! The crate's error type, and the `Result` alias that uses it.

use core::fmt;

use crate::diagnostic::Limit;

/// A [`Result`](core::result::Result) whose error defaults to this crate's
/// [`Error`].
pub type Result<T, E = Error> = core::result::Result<T, E>;

/// Every error this crate returns, from an unknown format to a broken file.
///
/// Variants carry no `String` payloads, so the type is cheap, matchable and
/// usable without `std`.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// An I/O error from the underlying reader or writer.
    #[cfg(feature = "std")]
    Io(std::io::Error),
    /// The container format was not recognized.
    UnknownFormat,
    /// The input uses a feature this crate does not support.
    Unsupported {
        /// What is unsupported, e.g. `"BigTIFF"`.
        what: &'static str,
    },
    /// The container is valid but holds no Exif data: no Exif block, or
    /// none left that can be read (a truncation that cut it away, reported
    /// in strict mode as its own error). Where a file without Exif is
    /// normal, such as freshly encoded output, treat this as an empty
    /// [`Exif`](crate::Exif), as [`Exif::merge`](crate::Exif::merge) shows.
    NoExif,
    /// The TIFF header (byte order, magic or IFD0 offset) is invalid.
    InvalidHeader,
    /// The input is structurally broken in a way that cannot be recovered.
    Malformed {
        /// Byte offset of the problem, with the same base as
        /// [`Diagnostic::offset`](crate::diagnostic::Diagnostic::offset).
        offset: u64,
        /// A short description of what is wrong.
        reason: &'static str,
    },
    /// A configured resource limit was exceeded.
    LimitExceeded(Limit),
    /// An entry cannot be stored where it was put.
    InvalidEntry {
        /// The entry's tag.
        tag: crate::tag::Tag,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// A value does not fit its tag: a type, count or enumeration value
    /// the tag table does not allow. See [`Exif::set`](crate::Exif::set).
    InvalidValue {
        /// The tag being set.
        tag: crate::tag::Tag,
        /// What is wrong with the value.
        error: crate::value::ValueError,
    },
    /// A value could not be read as the requested type: the error of a
    /// typed getter such as [`Exif::get`](crate::Exif::get), converted so
    /// `?` works in a function returning [`Result`].
    Value(crate::value::ValueError),
    /// The encoded Exif block does not fit in the target container.
    TooLarge {
        /// Size of the encoded block, in bytes.
        size: usize,
        /// Largest size the container allows, in bytes.
        max: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(feature = "std")]
            Self::Io(err) => write!(f, "i/o error: {err}"),
            Self::UnknownFormat => f.write_str("unrecognized container format"),
            Self::Unsupported { what } => write!(f, "unsupported: {what}"),
            Self::NoExif => f.write_str("no exif data found"),
            Self::InvalidHeader => f.write_str("invalid tiff header"),
            Self::Malformed { offset, reason } => {
                write!(f, "malformed data at offset {offset}: {reason}")
            }
            Self::LimitExceeded(limit) => write!(f, "limit exceeded: {limit}"),
            Self::InvalidEntry { tag, reason } => write!(f, "invalid entry {tag}: {reason}"),
            Self::InvalidValue { tag, error } => write!(f, "invalid value for {tag}: {error}"),
            Self::Value(error) => write!(f, "invalid value: {error}"),
            Self::TooLarge { size, max } => {
                write!(
                    f,
                    "exif block is {size} bytes, container allows at most {max}"
                )
            }
        }
    }
}

impl Error {
    /// [`Error::TooLarge`] for `size` bytes where at most `max` fit, either
    /// saturating at `usize::MAX`.
    pub(crate) fn too_large(size: impl TryInto<usize>, max: impl TryInto<usize>) -> Self {
        Self::TooLarge {
            size: size.try_into().unwrap_or(usize::MAX),
            max: max.try_into().unwrap_or(usize::MAX),
        }
    }

    /// The error for a layout the writer planned inconsistently: a bug in
    /// this crate, not in the input, reported instead of panicking.
    pub(crate) const fn internal() -> Self {
        Self::Unsupported {
            what: "a block layout the writer planned inconsistently (an internal error)",
        }
    }
}

impl core::error::Error for Error {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            #[cfg(feature = "std")]
            Self::Io(err) => Some(err),
            Self::InvalidValue { error, .. } | Self::Value(error) => Some(error),
            _ => None,
        }
    }
}

impl From<crate::value::ValueError> for Error {
    fn from(error: crate::value::ValueError) -> Self {
        Self::Value(error)
    }
}

#[cfg(feature = "std")]
impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;
    use crate::Exif;
    use crate::tag::Tag;
    use crate::value::ValueError;

    #[test]
    fn a_getter_error_converts_with_question_mark() {
        fn orientation(exif: &Exif) -> Result<Option<u16>> {
            Ok(exif.get::<u16>(Tag::ORIENTATION)?)
        }
        let mut exif = Exif::new();
        exif.set(Tag::ORIENTATION, 6u16).unwrap();
        assert!(matches!(orientation(&exif), Ok(Some(6))));
        // Two values, inserted unchecked: the getter refuses them.
        exif.insert(crate::ifd::Entry::new(
            Tag::ORIENTATION,
            crate::value::Value::Short(alloc::vec![1, 2]),
        ))
        .unwrap();
        let err = orientation(&exif).unwrap_err();
        assert!(matches!(
            err,
            Error::Value(ValueError::WrongCount { found: 2 })
        ));
        assert!(core::error::Error::source(&err).is_some());
        assert_eq!(err.to_string(), "invalid value: expected 1 value, found 2");
    }
}
