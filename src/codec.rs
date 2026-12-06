//! Decoding and encoding the Exif block, the TIFF structure Exif is stored as.
//!
//! A [`Decoder`] turns the bytes of an Exif block into an
//! [`Exif`](crate::Exif), and an [`Encoder`] writes one back. Both apply
//! [`Limits`], which cap sizes, counts and nesting depth so a hostile block
//! cannot make exifkit allocate or loop without bound. Reading and writing
//! whole image files goes through the
//! [`Reader`](crate::container::Reader) and
//! [`Writer`](crate::container::Writer), which use a decoder and an encoder.

pub use crate::limits::{Limit, Limits};
pub use crate::model::Decoder;
pub use crate::write::{Encoder, MakerNotePolicy};
