//! The IFDs of the Exif model, their entries, and which IFD is which.
//!
//! An [`Exif`](crate::Exif) is a tree of [`Ifd`]s: IFD0 and IFD1 for the image
//! and its thumbnail, the Exif, GPS and Interoperability IFDs, further pages
//! and SubIFDs. [`IfdKind`] names each, and each holds [`Entry`]s sorted by
//! tag id.

pub use crate::model::{Entry, Ifd};

/// Which IFD in the Exif graph an entry lives in: IFD0, Exif, GPS and so on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum IfdKind {
    /// IFD0: the primary image.
    Primary,
    /// IFD1: the thumbnail.
    Thumbnail,
    /// IFD2 and later in the IFD0 chain (multi-page TIFF). Holds the chain index.
    Chain(u16),
    /// The Exif IFD, pointed to by `ExifIFDPointer` (0x8769).
    Exif,
    /// The GPS IFD, pointed to by `GPSInfoIFDPointer` (0x8825).
    Gps,
    /// The Interoperability IFD, pointed to by `InteroperabilityIFDPointer` (0xA005).
    Interop,
    /// A SubIFD, pointed to by `SubIFDs` (0x014A). Holds its index.
    SubIfd(u16),
}
