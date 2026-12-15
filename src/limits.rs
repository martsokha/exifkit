//! Resource caps that bound memory and work on untrusted input.
//!
//! [`Limits`] caps sizes, counts and nesting depth while parsing, so a hostile
//! file cannot make exifkit allocate or loop without bound. Going past one is
//! an error or a diagnostic that names the [`Limit`].
//!
//! [`Limit`]: crate::diagnostic::Limit

/// Resource caps applied while parsing untrusted input: sizes, counts, depth.
///
/// The defaults are generous enough for any real camera file and keep memory
/// use linear in the input size. Start from [`Limits::DEFAULT`] and change
/// what you need:
///
/// ```
/// use exifkit::{ExifReader, Limits};
///
/// let limits = Limits::DEFAULT.max_metadata(1 << 20).max_alloc(Some(16 << 20));
/// let reader = ExifReader::new().limits(limits);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// Maximum nesting depth of IFD pointers (IFD0 → Exif → Interop is 3).
    pub max_depth: u8,
    /// Maximum number of IFDs visited in total.
    pub max_ifds: u16,
    /// Maximum number of entries in a single IFD.
    pub max_entries: u16,
    /// Maximum number of SubIFDs one IFD references.
    ///
    /// Counted across all of its SubIFDs tags (a duplicate tag adds to the same
    /// IFD's list).
    pub max_sub_ifds: u16,
    /// Maximum number of bytes allocated while building the model.
    ///
    /// `None` derives it from the input: 4 × input length + 64 KiB.
    pub max_alloc: Option<usize>,
    /// Maximum size of a metadata block, a single value or a thumbnail.
    ///
    /// That covers an Exif block (a TIFF file, walked in place, excepted) read
    /// or used as the writer's source, decompressed Exif or XMP (JPEG XL
    /// `brob`, legacy PNG text), inflated PNG chunks, any single value or
    /// thumbnail in the TIFF structure, and the HEIF tables read: a `meta`
    /// box's item tables together, and each sample table a write moves. A
    /// block stored in a longer form is allowed what that form takes for a
    /// block this size: a legacy PNG raw profile, as hex text, about three
    /// times it. Fixed rather than scaled
    /// with the file, so neither a small compressed box nor one bogus entry in
    /// a large image can make memory use grow with the image. Default 64 MiB.
    pub max_metadata: usize,
    /// Maximum number of items a HEIF file's item tables declare: item
    /// information, locations, references and property associations.
    ///
    /// Each takes a few bytes in the file but more in memory, so this keeps
    /// the tables small whatever the `meta` box declares. Default 4096.
    pub max_items: u32,
}

impl Limits {
    /// Limits for untrusted input, generous enough for real files.
    ///
    /// 8 levels of IFD nesting, 256 IFDs, 4096 entries per IFD, 64 SubIFDs per
    /// IFD, an allocation budget of 4 × the input's length + 64 KiB, 64 MiB
    /// for a metadata block, and 4096 HEIF items.
    pub const DEFAULT: Self = Self {
        max_depth: 8,
        max_ifds: 256,
        max_entries: 4096,
        max_sub_ifds: 64,
        max_alloc: None,
        max_metadata: 64 * 1024 * 1024,
        max_items: 4096,
    };

    /// Sets [`max_depth`]: how deeply IFD pointers may nest.
    ///
    /// [`max_depth`]: field@Limits::max_depth
    #[must_use]
    pub const fn max_depth(mut self, max_depth: u8) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Sets [`max_ifds`]: how many IFDs are visited in total.
    ///
    /// [`max_ifds`]: field@Limits::max_ifds
    #[must_use]
    pub const fn max_ifds(mut self, max_ifds: u16) -> Self {
        self.max_ifds = max_ifds;
        self
    }

    /// Sets [`max_entries`]: how many entries one IFD may have.
    ///
    /// [`max_entries`]: field@Limits::max_entries
    #[must_use]
    pub const fn max_entries(mut self, max_entries: u16) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// Sets [`max_sub_ifds`]: how many SubIFDs one IFD may reference.
    ///
    /// [`max_sub_ifds`]: field@Limits::max_sub_ifds
    #[must_use]
    pub const fn max_sub_ifds(mut self, max_sub_ifds: u16) -> Self {
        self.max_sub_ifds = max_sub_ifds;
        self
    }

    /// Sets [`max_alloc`]: the allocation cap, or `None` to derive it.
    ///
    /// [`max_alloc`]: field@Limits::max_alloc
    #[must_use]
    pub const fn max_alloc(mut self, max_alloc: Option<usize>) -> Self {
        self.max_alloc = max_alloc;
        self
    }

    /// Sets [`max_metadata`]: the largest decoded metadata block.
    ///
    /// [`max_metadata`]: field@Limits::max_metadata
    #[must_use]
    pub const fn max_metadata(mut self, max_metadata: usize) -> Self {
        self.max_metadata = max_metadata;
        self
    }

    /// Sets [`max_items`]: how many items a HEIF file's tables may declare.
    ///
    /// [`max_items`]: field@Limits::max_items
    #[must_use]
    pub const fn max_items(mut self, max_items: u32) -> Self {
        self.max_items = max_items;
        self
    }

    /// The cap for decoding a metadata block of a file of `input_len` bytes:
    /// the allocation budget, but never more than [`Limits::max_metadata`].
    ///
    /// [`Limits::max_metadata`]: field@Limits::max_metadata
    #[must_use]
    pub(crate) const fn metadata_budget(&self, input_len: usize) -> usize {
        let budget = self.alloc_budget(input_len);
        if budget < self.max_metadata {
            budget
        } else {
            self.max_metadata
        }
    }

    /// Returns the allocation budget for an input of `input_len` bytes.
    #[must_use]
    pub(crate) const fn alloc_budget(&self, input_len: usize) -> usize {
        match self.max_alloc {
            Some(max) => max,
            None => input_len.saturating_mul(4).saturating_add(64 * 1024),
        }
    }
}

/// Refuses a metadata block or payload of `len` bytes over `max`: one
/// that would not even fit in memory, or that is longer than allowed.
///
/// # Errors
///
/// [`Error::LimitExceeded`] with [`Limit::Metadata`] if it is over.
///
/// [`Error::LimitExceeded`]: crate::Error::LimitExceeded
/// [`Limit::Metadata`]: crate::diagnostic::Limit::Metadata
pub(crate) fn check_metadata_len(len: u64, max: usize) -> crate::error::Result<()> {
    if usize::try_from(len).ok().is_none_or(|len| len > max) {
        return Err(crate::error::Error::LimitExceeded(
            crate::diagnostic::Limit::Metadata,
        ));
    }
    Ok(())
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_budget_takes_the_smaller_cap() {
        assert_eq!(Limits::DEFAULT.metadata_budget(0), 64 * 1024);
        assert_eq!(
            Limits::DEFAULT.metadata_budget(usize::MAX),
            64 * 1024 * 1024
        );
        let tight = Limits {
            max_metadata: 1000,
            ..Limits::DEFAULT
        };
        assert_eq!(tight.metadata_budget(1 << 20), 1000);
    }

    #[test]
    fn alloc_budget_saturates() {
        assert_eq!(Limits::DEFAULT.alloc_budget(usize::MAX), usize::MAX);
        assert_eq!(Limits::DEFAULT.alloc_budget(0), 64 * 1024);
    }
}
