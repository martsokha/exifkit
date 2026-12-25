//! One trait for every container format, and the one place a runtime
//! [`Format`] is mapped to the type that handles it.
//!
//! Each format implements [`Container`]: where its Exif payload is, how a
//! new one is written in or the old one removed, which metadata blocks it
//! has, and where its XMP and ICC payloads are. The defaults fit formats
//! that keep Exif as one segment, chunk or box spliced in and out; TIFF,
//! whose Exif is its own structure, overrides what differs. Every entry
//! point that rewrites a file runs one [`Op`] through [`rewrite`] or
//! [`rewrite_stream`]: they detect the format, get a plan of [`Pieces`]
//! from its container, and then build a `Vec` or stream the pieces out.

use alloc::vec::Vec;

#[cfg(feature = "container")]
use super::Located;
#[cfg(feature = "container")]
use super::extras::payload::Payload;
#[cfg(feature = "container")]
use super::pieces::Edits;
use super::{Block, Format, Input, Pieces, Slice};
use crate::ExifWriter;
#[cfg(feature = "container")]
use crate::container::InputExt;
#[cfg(feature = "container")]
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::limits::Limits;
#[cfg(feature = "container")]
use crate::read::ImageDataScan;

/// What every container format does, over the file it holds: built from
/// the input by [`Container::open`], once per operation. Each reads the
/// input's length itself ([`InputExt::known_len`]) where it needs it.
#[cfg(feature = "container")]
pub(crate) trait Container<'a, I: Input + 'a>: Sized {
    /// The file behind `input`, read within `limits`.
    fn open(input: &'a mut I, limits: Limits) -> Self;

    /// The input the file is read from.
    fn input(&mut self) -> &mut I;

    /// Where the Exif payload is, and how it is stored. Non-fatal problems
    /// go to `diagnostics`. `scan` says whether a JPEG walk goes on past
    /// the scan; other formats ignore it.
    fn locate(&mut self, diagnostics: &mut Diagnostics, scan: ImageDataScan) -> Result<Located>;

    /// Plans the file with its Exif payload replaced by the TIFF block
    /// `tiff`, or removed when `tiff` is `None`.
    fn splice(&mut self, tiff: Option<Vec<u8>>) -> Result<Pieces>;

    /// Plans the file with `exif` written into it. The default locates the
    /// old payload, builds the new block against it (so it is a minimal
    /// diff), and plans the splice.
    fn write(&mut self, exif: &Exif, options: &ExifWriter<'_>) -> Result<Pieces> {
        let located = self.locate(&mut Diagnostics::default(), ImageDataScan::WhenMissing)?;
        let tiff = options.block_for(exif, self.input(), &located)?;
        self.splice(Some(tiff))
    }

    /// Whether [`Self::write`] copies from the writer's source, when it has
    /// one, instead of from the file: TIFF's does.
    fn writes_from_source(&self) -> bool {
        false
    }

    /// Every metadata block, in file order.
    fn blocks(&mut self) -> Result<Vec<Block>> {
        Err(Error::Unsupported {
            what: "listing the metadata blocks of this format (JPEG, PNG, WebP, JPEG XL, HEIF and TIFF only)",
        })
    }

    /// Whether [`Self::blocks`] already marks every Exif block but the one a
    /// reader takes [`BlockKind::DuplicateExif`], as HEIF's does: its Exif
    /// items are chosen as the reader chooses, and one item's data can be
    /// several blocks.
    ///
    /// [`BlockKind::DuplicateExif`]: super::BlockKind::DuplicateExif
    fn marks_duplicate_exif(&self) -> bool {
        false
    }

    /// Marks in `gone` the blocks that go with those it already marks,
    /// out of the `listed` ones [`Self::blocks`] gave, whatever the strip's
    /// `keep` says: a block that depends on another, or one the file no
    /// longer needs without it. The default marks none.
    fn dependents(&mut self, _listed: &[Block], _gone: &mut [bool]) -> Result<()> {
        Ok(())
    }

    /// Plans the file without the `removed` blocks, out of the `listed` ones
    /// [`Self::blocks`] gave. The default cuts them out byte for byte.
    fn remove_blocks(&mut self, _listed: &[Block], removed: &[Block]) -> Result<Pieces> {
        let mut edits = Edits::default();
        for block in removed {
            edits.remove(block.range.clone());
        }
        Ok(edits.apply(self.input().known_len()?))
    }

    /// Where the XMP packet is.
    fn xmp(&mut self) -> Result<Option<Payload>>;

    /// Where the ICC profile is.
    fn icc(&mut self) -> Result<Option<Payload>>;
}

/// Runs `$body` with `$container` bound to the [`Container`] of `$format`
/// opened on `$input` (a `&mut` to an [`Input`]) within `$limits`, or
/// returns the error for a format this build cannot handle.
macro_rules! dispatch {
    ($format:expr, $input:expr, $limits:expr, $container:ident => $body:expr) => {{
        let input = $input;
        let limits: $crate::Limits = $limits;
        match $format {
            #[cfg(feature = "jpeg")]
            $crate::container::Format::Jpeg => {
                use $crate::container::dispatch::Container as _;
                let mut $container = $crate::container::jpeg::Jpeg::open(input, limits);
                $body
            }
            #[cfg(feature = "png")]
            $crate::container::Format::Png => {
                use $crate::container::dispatch::Container as _;
                let mut $container = $crate::container::png::Png::open(input, limits);
                $body
            }
            #[cfg(feature = "webp")]
            $crate::container::Format::WebP => {
                use $crate::container::dispatch::Container as _;
                let mut $container = $crate::container::webp::WebP::open(input, limits);
                $body
            }
            #[cfg(feature = "jxl")]
            $crate::container::Format::Jxl => {
                use $crate::container::dispatch::Container as _;
                let mut $container = $crate::container::jxl::Jxl::open(input, limits);
                $body
            }
            #[cfg(feature = "heif")]
            $crate::container::Format::Heif => {
                use $crate::container::dispatch::Container as _;
                let mut $container = $crate::container::heif::Heif::open(input, limits);
                $body
            }
            #[cfg(feature = "cr3")]
            $crate::container::Format::Cr3 => {
                use $crate::container::dispatch::Container as _;
                let mut $container = $crate::container::cr3::Cr3::open(input, limits);
                $body
            }
            #[cfg(feature = "tiff")]
            $crate::container::Format::Tiff => {
                use $crate::container::dispatch::Container as _;
                let mut $container = $crate::container::tiff::Tiff::open(input, limits);
                $body
            }
            #[allow(unreachable_patterns, reason = "every format may be enabled")]
            format => {
                let _ = (input, limits);
                Err(format.unsupported())
            }
        }
    }};
}
pub(crate) use dispatch;

/// What an entry point does to a file, run by [`rewrite`] or
/// [`rewrite_stream`].
#[cfg_attr(
    not(feature = "container"),
    allow(dead_code, reason = "without a container every format is unsupported")
)]
pub(crate) enum Op<'o, 'w> {
    /// Writes the model with the writer's options.
    Write(&'o Exif, &'o ExifWriter<'w>),
    /// Replaces the Exif payload with a raw TIFF block, as tests do.
    #[cfg(all(
        test,
        any(
            feature = "jpeg",
            feature = "png",
            feature = "webp",
            feature = "jxl",
            feature = "heif"
        )
    ))]
    Splice(Vec<u8>),
    /// Removes the Exif payload.
    RemoveExif,
    /// Removes the metadata blocks the function rejects.
    Retain(&'o mut dyn FnMut(&Block) -> bool),
}

/// The plan of an [`Op`]: the pieces of the new file, the caller's source
/// they copy from instead of the file (a TIFF written against
/// [`ExifWriter::source`]), and the blocks a strip removes.
type Planned<'w> = (Pieces, Option<&'w [u8]>, Vec<Block>);

/// Plans `op` on the file behind `input`, in the format it starts with.
#[cfg_attr(
    not(feature = "container"),
    allow(
        unused_variables,
        reason = "without a container every format is unsupported"
    )
)]
fn plan<'w>(input: &mut impl Input, op: Op<'_, 'w>) -> Result<Planned<'w>> {
    let format = Format::of(input)?;
    // The writer's limits; the others have none to set.
    let limits = match op {
        Op::Write(_, options) => options.limits,
        _ => Limits::DEFAULT,
    };
    dispatch!(format, input, limits, c => match op {
        Op::Write(exif, options) => {
            let pieces = c.write(exif, options)?;
            let source = options.source.filter(|_| c.writes_from_source());
            Ok((pieces, source, Vec::new()))
        }
        #[cfg(all(
            test,
            any(
            feature = "jpeg",
            feature = "png",
            feature = "webp",
            feature = "jxl",
            feature = "heif"
        )
        ))]
        Op::Splice(tiff) => Ok((c.splice(Some(tiff))?, None, Vec::new())),
        Op::RemoveExif => Ok((c.splice(None)?, None, Vec::new())),
        Op::Retain(keep) => {
            let (pieces, removed) = super::blocks::strip(&mut c, &limits, keep)?;
            Ok((pieces, None, removed))
        }
    })
}

/// Runs `op` on the file `data`: the new file, and the blocks a strip
/// removed.
pub(crate) fn rewrite(data: &[u8], op: Op<'_, '_>) -> Result<(Vec<u8>, Vec<Block>)> {
    let mut input = Slice(data);
    let (pieces, source, removed) = plan(&mut input, op)?;
    let out = match source {
        Some(source) => pieces.to_vec(&mut Slice(source))?,
        None => pieces.to_vec(&mut input)?,
    };
    Ok((out, removed))
}

/// Runs `op` on the file read from `src`, writing the new file to `dst`:
/// the blocks a strip removed.
#[cfg(feature = "std")]
pub(crate) fn rewrite_stream<R, W>(src: R, mut dst: W, op: Op<'_, '_>) -> Result<Vec<Block>>
where
    R: std::io::Read + std::io::Seek,
    W: std::io::Write,
{
    let mut input = super::Stream::new(src);
    let (pieces, source, removed) = plan(&mut input, op)?;
    let mut sink = |bytes: &[u8]| Ok(dst.write_all(bytes)?);
    match source {
        Some(source) => pieces.emit(&mut Slice(source), &mut sink)?,
        None => pieces.emit(&mut input, &mut sink)?,
    }
    Ok(removed)
}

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
                Format::Heif => "HEIF (enable the `heif` feature)",
                Format::Cr3 => "Canon CR3 (enable the `cr3` feature)",
            },
        }
    }
}
