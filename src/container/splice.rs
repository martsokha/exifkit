//! Writing a new Exif payload into a file, or removing it: dispatch to each
//! format's plan of copied ranges and new bytes.

use super::pieces::Pieces;
use super::{Format, Input, Located, Slice};
use crate::diagnostic::Diagnostics;
use crate::error::{Error, Result};

/// A file walked once for writing: where its Exif data is, the writer's
/// source, and what the plan needs, so that writing does not walk the
/// file a second time. That matters for JPEG, where finding every Exif
/// segment means searching the whole scan for markers.
pub(crate) struct Prepared {
    /// Where the file keeps its Exif data.
    pub(crate) located: Located,
    layout: Layout,
}

/// What a format's plan keeps from the walk.
enum Layout {
    #[cfg(feature = "jpeg")]
    Jpeg(super::jpeg::Layout),
    /// Walked again by the plan: only headers, which is cheap.
    Other,
}

impl Prepared {
    /// Detects the format of `input` and walks it.
    pub(crate) fn new(input: &mut impl Input) -> Result<Self> {
        let format = Format::of(input)?;
        #[cfg(feature = "jpeg")]
        if format == Format::Jpeg {
            let len = length(input)?;
            let layout = super::jpeg::Layout::new(input, len)?;
            return Ok(Self {
                located: Located::raw(format, layout.exif()),
                layout: Layout::Jpeg(layout),
            });
        }
        Ok(Self {
            located: format.locate(input, &mut Diagnostics::default(), true)?,
            layout: Layout::Other,
        })
    }

    /// Plans putting a new TIFF block into the file, or removing its Exif
    /// data when `tiff` is `None`. Only the Exif segment, chunk or box (and
    /// the container fields that depend on it) changes; everything else is
    /// a range copied from the original.
    pub(crate) fn plan(&self, input: &mut impl Input, tiff: Option<&[u8]>) -> Result<Pieces> {
        let _ = (&input, tiff);
        match (&self.layout, self.located.format) {
            #[cfg(feature = "jpeg")]
            (Layout::Jpeg(layout), _) => layout.plan(input, tiff),
            #[cfg(feature = "png")]
            (Layout::Other, Format::Png) => {
                let len = length(input)?;
                super::png::plan(input, len, tiff)
            }
            #[cfg(feature = "webp")]
            (Layout::Other, Format::WebP) => {
                let len = length(input)?;
                super::webp::plan(input, len, tiff)
            }
            #[cfg(feature = "jxl")]
            (Layout::Other, Format::Jxl) => {
                let len = length(input)?;
                super::jxl::plan(input, len, tiff)
            }
            (_, Format::Tiff) => Err(Error::Unsupported {
                what: "removing Exif from a TIFF file (its metadata is the file's structure)",
            }),
            _ => Err(Error::Unsupported {
                what: "writing this format (not supported, or its feature is disabled)",
            }),
        }
    }
}

/// The input's length, which a plan needs up front.
#[cfg(any(feature = "jpeg", feature = "png", feature = "webp", feature = "jxl"))]
fn length(input: &mut impl Input) -> Result<u64> {
    input.len()?.ok_or(Error::Unsupported {
        what: "stream of unknown length",
    })
}

/// Removes the Exif data from a JPEG, PNG, WebP or JPEG XL file.
///
/// What goes: the Exif APP1 segments, the `eXIf` chunk (and legacy
/// raw-profile text chunks), the `EXIF` chunk (clearing the `VP8X` flag), or
/// the `Exif` and Exif `brob` boxes. Everything else is copied byte for
/// byte. A file without Exif is returned unchanged.
///
/// # Errors
///
/// [`Error::UnknownFormat`], [`Error::Unsupported`] for TIFF (its metadata is
/// the file's structure) and HEIF, or [`Error::Malformed`] if the
/// file is too broken to rewrite safely.
pub fn remove_exif(original: &[u8]) -> Result<alloc::vec::Vec<u8>> {
    splice(original, None)
}

/// Removes the Exif data from a file read from a stream, as [`remove_exif`].
///
/// The file read from `src` is written to `dst` without it. Only headers
/// are read to plan the cut (in a JPEG, the scan data too, searched for
/// markers); the rest is copied through in 64 KiB blocks. `dst` must not be
/// the file `src` reads from.
///
/// # Errors
///
/// As [`remove_exif`], plus [`Error::Io`] from either stream. On an error,
/// `dst` may hold a partial file.
#[cfg(feature = "std")]
pub fn remove_exif_stream<R, W>(src: R, mut dst: W) -> Result<()>
where
    R: std::io::Read + std::io::Seek,
    W: std::io::Write,
{
    let mut input = super::Stream(src);
    let prepared = Prepared::new(&mut input)?;
    prepared
        .plan(&mut input, None)?
        .emit(&mut input, &mut |bytes| Ok(dst.write_all(bytes)?))
}

/// [`Prepared::plan`] applied to a file held in memory.
pub(crate) fn splice(data: &[u8], tiff: Option<&[u8]>) -> Result<alloc::vec::Vec<u8>> {
    let mut input = Slice(data);
    Prepared::new(&mut input)?
        .plan(&mut input, tiff)?
        .to_vec(&mut input)
}
