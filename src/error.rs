//! The crate's error type, and the `Result` alias that uses it.

use core::fmt;

use crate::diagnostic::Limit;

/// A [`Result`] whose error defaults to this crate's [`Error`].
///
/// [`Result`]: core::result::Result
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
    /// The container is valid but holds no Exif data.
    ///
    /// It has no Exif block, or none left that can be read (a truncation that
    /// cut it away, reported in strict mode as its own error). Where a file
    /// without Exif is normal, such as freshly encoded output, treat this as an
    /// empty [`Exif`], as [`Exif::merge`] shows.
    ///
    /// [`Exif`]: crate::Exif
    /// [`Exif::merge`]: crate::Exif::merge
    NoExif,
    /// The TIFF header (byte order, magic or IFD0 offset) is invalid.
    InvalidHeader,
    /// The input is structurally broken in a way that cannot be recovered.
    Malformed {
        /// Byte offset of the problem, with the same base as
        /// [`Diagnostic::offset`].
        ///
        /// [`Diagnostic::offset`]: crate::diagnostic::Diagnostic::offset
        offset: u64,
        /// A short description of what is wrong.
        reason: &'static str,
    },
    /// A configured resource limit was exceeded.
    LimitExceeded(Limit),
    /// An entry cannot be stored where it was put.
    InvalidEntry {
        /// The tag of the entry that was rejected.
        tag: crate::tag::Tag,
        /// Why it was rejected, e.g. `"tag is computed by the writer"`.
        reason: &'static str,
    },
    /// A value does not fit its tag, as the tag table defines it.
    ///
    /// Its type, count or enumeration value is one the tag table does not
    /// allow. See [`Exif::set`], and [`ValueError::with_tag`] for a value read.
    ///
    /// [`Exif::set`]: crate::Exif::set
    /// [`ValueError::with_tag`]: crate::value::ValueError::with_tag
    InvalidValue {
        /// The tag the value was set, or read, for.
        tag: crate::tag::Tag,
        /// What is wrong with the value, such as a type the tag does not allow.
        error: crate::value::ValueError,
    },
    /// An IFD of the model hangs off one the model does not hold.
    ///
    /// The writer links every IFD from IFD0, so it refuses a page whose
    /// predecessor is missing, an Exif, GPS or Interoperability IFD whose
    /// page, IFD1 or SubIFD is, and a SubIFD whose parent is, rather than
    /// write an empty one in its place: an empty page is a broken TIFF. Such
    /// a model is built by hand, as with [`Exif::ifd_mut`] or
    /// [`Exif::remove_ifd`].
    ///
    /// [`Exif::ifd_mut`]: crate::Exif::ifd_mut
    /// [`Exif::remove_ifd`]: crate::Exif::remove_ifd
    UnlinkedIfd {
        /// The IFD the writer cannot link.
        kind: crate::ifd::IfdKind,
    },
    /// A value could not be read as the requested type.
    ///
    /// This is the error of a typed getter such as [`Exif::get`], converted so
    /// `?` works in a function returning [`Result`].
    ///
    /// [`Exif::get`]: crate::Exif::get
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
            Self::UnlinkedIfd { kind } => write!(f, "{kind} is not linked from IFD0"),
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
            Ok(exif.get_tag::<u16>(Tag::ORIENTATION)?)
        }
        let mut exif = Exif::new();
        exif.set_tag(Tag::ORIENTATION, 6u16).unwrap();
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
        assert_eq!(err.to_string(), "invalid value: wrong number of values: 2");
    }
}
