//! Options for reading and writing, and the resource limits both apply.
//!
//! [`ReadOptions`] and [`WriteOptions`] are passed to the `_with` variants
//! of [`Exif::read`](crate::Exif::read) and
//! [`Exif::write_into`](crate::Exif::write_into). Both carry [`Limits`],
//! which cap sizes, counts and nesting depth so a hostile file cannot make
//! exifkit allocate or loop without bound; going past one is an error or a
//! diagnostic that names the [`Limit`].

pub use crate::limits::{Limit, Limits};
pub use crate::model::ReadOptions;
pub use crate::write::{MakerNotePolicy, WriteOptions};
