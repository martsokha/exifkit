#![no_std]
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc = include_str!("../README.md")]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod edit;
mod error;
mod exif;
mod limits;
mod ranges;
mod read;
mod references;
mod strip;
#[cfg(test)]
mod test_util;
mod write;

pub mod container;
pub mod diagnostic;
pub mod ifd;
pub mod tag;
pub mod tiff;
pub mod value;

pub use crate::edit::ImageEdit;
pub use crate::error::{Error, Result};
pub use crate::exif::Exif;
pub use crate::limits::Limits;
pub use crate::read::{ExifReader, ImageDataScan};
pub use crate::strip::Strip;
pub use crate::write::{ExifWriter, MakerNotePolicy};
