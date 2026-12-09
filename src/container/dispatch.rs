//! One trait for every container format, and the one place a runtime
//! [`Format`] is mapped to the type that handles it.
//!
//! Each format implements [`Container`]: where its Exif payload is, how a
//! new one is written in or the old one removed, which metadata blocks it
//! has, and where its XMP and ICC payloads are. The defaults fit formats
//! that keep Exif as one segment, chunk or box spliced in and out; TIFF,
//! whose Exif is its own structure, overrides what differs. Every public
//! entry point runs the same steps for a slice and a stream: it dispatches
//! on the format, gets a plan of [`Pieces`], and then builds a `Vec` or
//! streams the pieces out.

#[cfg(feature = "container")]
use alloc::vec::Vec;

use super::Format;
#[cfg(feature = "container")]
use super::extras::payload::Payload;
#[cfg(feature = "container")]
use super::{Block, Input, Located, Pieces};
#[cfg(feature = "container")]
use crate::ExifWriter;
#[cfg(feature = "container")]
use crate::container::InputExt;
#[cfg(feature = "container")]
use crate::diagnostic::Diagnostics;
use crate::error::Error;
#[cfg(feature = "container")]
use crate::error::Result;
#[cfg(feature = "container")]
use crate::exif::Exif;
#[cfg(feature = "container")]
use crate::read::ImageDataScan;

/// What every container format does. Each reads the input's length itself
/// ([`InputExt::known_len`]) where it needs it.
#[cfg(feature = "container")]
pub(crate) trait Container {
    /// Where the Exif payload is, and how it is stored. Non-fatal problems
    /// go to `diagnostics`. `scan` says whether a JPEG walk goes on past
    /// the scan; other formats ignore it.
    fn locate(
        input: &mut impl Input,
        diagnostics: &mut Diagnostics,
        scan: ImageDataScan,
    ) -> Result<Located>;

    /// Plans the file with its Exif payload replaced by the TIFF block
    /// `tiff`, or removed when `tiff` is `None`.
    fn plan(input: &mut impl Input, tiff: Option<&[u8]>) -> Result<Pieces>;

    /// Plans the file with `exif` written into it. The default locates the
    /// old payload, builds the new block against it (so it is a minimal
    /// diff), and plans the splice.
    fn write(exif: &Exif, input: &mut impl Input, options: &ExifWriter<'_>) -> Result<Pieces> {
        let located = Self::locate(
            input,
            &mut Diagnostics::default(),
            ImageDataScan::WhenMissing,
        )?;
        let tiff = options.block_for(exif, input, &located)?;
        Self::plan(input, Some(&tiff))
    }

    /// Plans the file without its Exif data.
    fn remove_exif(input: &mut impl Input) -> Result<Pieces> {
        Self::plan(input, None)
    }

    /// Every metadata block, in file order.
    fn blocks(input: &mut impl Input) -> Result<Vec<Block>> {
        let _ = input;
        Err(Error::Unsupported {
            what: "listing the metadata blocks of this format (JPEG, PNG and TIFF only)",
        })
    }

    /// Plans the file without the `removed` blocks, out of the `listed` ones
    /// [`Self::blocks`] gave. The default cuts them out byte for byte.
    fn remove_blocks(
        input: &mut impl Input,
        _listed: &[Block],
        removed: &[Block],
    ) -> Result<Pieces> {
        Ok(super::blocks::cut(removed, input.known_len()?, Vec::new()))
    }

    /// Where the XMP packet is.
    fn xmp(input: &mut impl Input) -> Result<Option<Payload>>;

    /// Where the ICC profile is.
    fn icc(input: &mut impl Input) -> Result<Option<Payload>>;
}

/// Runs `$body` with `$container` naming the [`Container`] type of
/// `$format`, or returns the error for a format this build cannot handle.
macro_rules! dispatch {
    ($format:expr, $container:ident => $body:expr) => {
        match $format {
            #[cfg(feature = "jpeg")]
            $crate::container::Format::Jpeg => {
                use $crate::container::dispatch::Container as _;
                type $container = $crate::container::jpeg::Jpeg;
                $body
            }
            #[cfg(feature = "png")]
            $crate::container::Format::Png => {
                use $crate::container::dispatch::Container as _;
                type $container = $crate::container::png::Png;
                $body
            }
            #[cfg(feature = "webp")]
            $crate::container::Format::WebP => {
                use $crate::container::dispatch::Container as _;
                type $container = $crate::container::webp::WebP;
                $body
            }
            #[cfg(feature = "jxl")]
            $crate::container::Format::Jxl => {
                use $crate::container::dispatch::Container as _;
                type $container = $crate::container::jxl::Jxl;
                $body
            }
            #[cfg(feature = "tiff")]
            $crate::container::Format::Tiff => {
                use $crate::container::dispatch::Container as _;
                type $container = $crate::container::tiff::Tiff;
                $body
            }
            #[allow(unreachable_patterns, reason = "every format may be enabled")]
            format => Err(format.unsupported()),
        }
    };
}
pub(crate) use dispatch;

impl Format {
    /// The error for a format this build cannot handle.
    pub(crate) const fn unsupported(self) -> Error {
        Error::Unsupported {
            what: match self {
                Format::Jpeg => "JPEG (enable the `jpeg` feature)",
                Format::Tiff => "TIFF (enable the `tiff` feature)",
                Format::Png => "PNG (enable the `png` feature)",
                Format::WebP => "WebP (enable the `webp` feature)",
                Format::Jxl => "JPEG XL (enable the `jxl` feature)",
                Format::Heif => "HEIF is not supported yet",
            },
        }
    }
}
