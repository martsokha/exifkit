#![no_std]
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc = include_str!("../README.md")]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod error;
mod limits;
mod model;
mod read;
mod write;

pub mod container;
pub mod diagnostic;
pub mod ifd;
pub mod tag;
pub mod tiff;
pub mod value;

pub use crate::error::{Error, Result};
pub use crate::limits::Limits;
pub use crate::model::Exif;
pub use crate::read::ExifReader;
pub use crate::write::{ExifWriter, MakerNotePolicy};
