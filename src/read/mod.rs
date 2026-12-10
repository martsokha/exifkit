//! Reading Exif from image files and bare blocks, in memory or streamed:
//! finding the block, then walking its IFDs into the model.

use crate::container::{self, Slice};
use crate::diagnostic::{DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::limits::Limits;
use crate::tiff::{Header, View};

/// What precedes the TIFF structure of an Exif block in a JPEG APP1 segment.
const EXIF_HEADER: &[u8; 6] = b"Exif\0\0";

mod walk;

// The tests build JPEG files, and JPEG XL files read as streams.
#[cfg(test)]
#[cfg(any(
    feature = "jpeg",
    feature = "tiff",
    all(feature = "jxl", feature = "std")
))]
mod tests;

/// When [`ExifReader`] reads a JPEG's image data, looking for an Exif
/// segment after it.
///
/// Metadata usually comes before the scan, but an Exif APP1 segment may
/// also follow it (or sit between the scans of a progressive JPEG), and
/// other readers find it there. Such a segment is reported as
/// [`DiagnosticKind::ExifAfterImageData`], and read if the file has no Exif
/// before the scan. Looking for it means reading the whole file, which
/// costs time in proportion to its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum ImageDataScan {
    /// Never: read only the marker headers before the scan. Fast on any
    /// file, but misses an Exif segment after it.
    Never,
    /// Only when there is no Exif before the scan: a file with Exif in the
    /// usual place is read as fast as with [`Never`](Self::Never), and one
    /// with it only after the image data is still read. A second, later
    /// segment in a file that has one before the scan goes unreported.
    #[default]
    WhenMissing,
    /// Always, to report every Exif segment after the scan
    /// ([`DiagnosticKind::ExifAfterImageData`],
    /// [`DiagnosticKind::DuplicateExif`]) even when one comes before it.
    Always,
}

/// Reads Exif data from image files, or from bare Exif blocks.
///
/// It reads JPEG, TIFF, PNG, WebP and JPEG XL files, detecting the format,
/// and bare Exif blocks. It finds the Exif block in the file and
/// decodes it into an [`Exif`]. Problems that do not stop it are returned as
/// [`Diagnostics`] beside a partial result. Configure it once and read any
/// number of files with it.
///
/// ```no_run
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use exifkit::ExifReader;
/// use exifkit::tag::Tag;
///
/// let reader = ExifReader::new().strict(true);
/// let (exif, diagnostics) = reader.read(&std::fs::read("photo.jpg")?)?;
/// let artist: Option<String> = exif.get(Tag::ARTIST)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExifReader {
    pub(crate) strict: bool,
    pub(crate) limits: Limits,
    pub(crate) load_thumbnail: bool,
    pub(crate) scan_image_data: ImageDataScan,
}

impl ExifReader {
    /// A lenient reader with the default limits, which loads the thumbnail
    /// and searches a JPEG's image data for Exif too.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            strict: false,
            limits: Limits::DEFAULT,
            load_thumbnail: true,
            scan_image_data: ImageDataScan::WhenMissing,
        }
    }

    /// Fail on the first diagnostic of
    /// [`Severity::Error`](crate::diagnostic::Severity::Error) instead of
    /// returning a partial result. Default: `false`.
    #[must_use]
    pub const fn strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    /// The resource caps. Default: [`Limits::DEFAULT`].
    #[must_use]
    pub const fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Extract the IFD1 JPEG thumbnail. Default: `true`.
    #[must_use]
    pub const fn load_thumbnail(mut self, load: bool) -> Self {
        self.load_thumbnail = load;
        self
    }

    /// When to look for a JPEG's Exif segment past the start of the image
    /// data, up to EOI. Default: [`ImageDataScan::WhenMissing`]. Other
    /// formats ignore it.
    #[must_use]
    pub const fn scan_image_data(mut self, scan: ImageDataScan) -> Self {
        self.scan_image_data = scan;
        self
    }

    /// Reads the Exif data of an image file held in memory, or of a bare
    /// Exif block: the TIFF structure, with or without the `Exif\0\0` it
    /// starts with in a JPEG.
    ///
    /// Offsets in diagnostics are relative to the start of `data`, or of
    /// the block after `Exif\0\0`.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownFormat`] or [`Error::Unsupported`] for a file this
    /// build cannot read, [`Error::NoExif`] if it has no Exif data,
    /// [`Error::InvalidHeader`] for a block whose TIFF header is invalid,
    /// [`Error::LimitExceeded`] for an Exif block stored or decoded over
    /// [`Limits::max_metadata`](field@Limits::max_metadata), or
    /// in strict mode the first diagnostic of
    /// [`Severity::Error`](crate::diagnostic::Severity::Error).
    pub fn read(&self, data: &[u8]) -> Result<(Exif, Diagnostics)> {
        // A bare Exif block, or a TIFF file, which is one: decoded as it is.
        if let Some(block) = data.strip_prefix(EXIF_HEADER) {
            self.check_block_len(u64::try_from(block.len()).unwrap_or(u64::MAX))?;
            return self.decode(block);
        }
        if container::Format::detect(data) == Some(container::Format::Tiff) {
            return self.decode(data);
        }
        self.read_file(&mut Slice(data))
    }

    /// Reads the Exif data of an image file from a stream, reading only
    /// the parts that hold metadata. A TIFF or TIFF-based raw file is walked
    /// in place: its IFDs, values and thumbnail are read on demand (through
    /// a small page cache), never its image data.
    ///
    /// A JPEG's image data is read only as [`ExifReader::scan_image_data`]
    /// says: by default ([`ImageDataScan::WhenMissing`]) only the marker
    /// headers before the scan are read when they hold Exif, and the rest
    /// of the file, to find an Exif segment after the image data, only when
    /// they do not; [`ImageDataScan::Always`] reads to the end to report
    /// every such segment, and [`ImageDataScan::Never`] reads only the
    /// headers.
    ///
    /// # Errors
    ///
    /// As [`ExifReader::read`], plus [`Error::Io`].
    #[cfg(feature = "std")]
    pub fn read_from<R: std::io::Read + std::io::Seek>(
        &self,
        reader: R,
    ) -> Result<(Exif, Diagnostics)> {
        let mut stream = container::Stream(reader);
        // A bare Exif block, or a TIFF file, which is one: walked in place,
        // reading only the IFDs, values and thumbnail, never the image data.
        // A stream shorter than the detection window is detected from what
        // it holds, as `read` detects a short slice.
        let mut head = [0u8; container::DETECT_LEN];
        let len = container::Input::len(&mut stream)?.map_or(head.len(), |len| {
            usize::try_from(len).map_or(head.len(), |len| len.min(head.len()))
        });
        let head = head.get_mut(..len).unwrap_or_default();
        if !container::Input::read_at(&mut stream, 0, head)? {
            head.fill(0);
        }
        if head.starts_with(EXIF_HEADER) {
            let mut block = container::Skip::new(stream, 6);
            self.check_block_len(container::Input::len(&mut block)?.unwrap_or(0))?;
            return self.read_block(&mut block);
        }
        if container::Format::detect(head) == Some(container::Format::Tiff) {
            return self.read_block(&mut stream);
        }
        self.read_file(&mut stream)
    }
}

impl ExifReader {
    /// Reads the Exif data of a file that keeps it in a container: finds
    /// the payload, reads only it, and decodes it. Both entry points take
    /// this path, so they agree.
    fn read_file(&self, input: &mut impl container::Input) -> Result<(Exif, Diagnostics)> {
        let mut diagnostics = Diagnostics::default();
        let located = container::locate_in(input, &mut diagnostics, self.scan_image_data)?;
        if located.exif.is_none() {
            return Err(Error::NoExif);
        }
        let len = input.len()?;
        let file_len = len.and_then(|len| usize::try_from(len).ok());
        let limit = self.limits.metadata_budget(file_len.unwrap_or(usize::MAX));
        // A payload stored in more bytes than a block of `max_metadata` takes
        // is refused before it is read, whether the file is in memory or
        // streamed, so both agree.
        let block = located
            .read_tiff(
                input,
                len,
                limit,
                self.limits.max_metadata,
                &mut diagnostics,
            )?
            .ok_or(Error::NoExif)?;
        let (exif, mut more) = self.decode_lenient(&block.bytes)?;
        // IFD offsets are relative to the TIFF block; report them relative to
        // the file, like container offsets (a decoded block has no position).
        if let Some(start) = block.start {
            more.rebase(start);
        }
        diagnostics.extend(more);
        self.check_strict(&diagnostics)?;
        Ok((exif, diagnostics))
    }

    /// Refuses a bare Exif block longer than
    /// [`Limits::max_metadata`](field@Limits::max_metadata), as a block in a
    /// container is. Only a block with the `Exif\0\0` prefix is known to be
    /// one: without it, it cannot be told from a TIFF file, which is walked
    /// in place and exempt.
    fn check_block_len(&self, len: u64) -> Result<()> {
        crate::limits::check_metadata_len(len, self.limits.max_metadata)
    }

    /// Decodes a TIFF structure held in memory.
    fn decode(&self, block: &[u8]) -> Result<(Exif, Diagnostics)> {
        let (exif, diagnostics) = self.decode_lenient(block)?;
        self.check_strict(&diagnostics)?;
        Ok((exif, diagnostics))
    }

    /// Reads a TIFF structure in place, through a page cache: its IFDs,
    /// values and thumbnail are read on demand, never its image data.
    #[cfg(feature = "std")]
    fn read_block(&self, input: &mut impl container::Input) -> Result<(Exif, Diagnostics)> {
        let len = input.len()?.unwrap_or(0);
        let (exif, diagnostics) = crate::tiff::Paged::with(input, len, |paged| {
            let header = Header::parse(&paged.header()?)?;
            let view = View::paged(paged, header.byte_order);
            Ok(self.walk(view, header.ifd0_offset))
        })?;
        self.check_strict(&diagnostics)?;
        Ok((exif, diagnostics))
    }
}

impl ExifReader {
    /// Decodes a TIFF structure, ignoring [`ExifReader::strict`].
    pub(crate) fn decode_lenient(&self, data: &[u8]) -> Result<(Exif, Diagnostics)> {
        let header = Header::parse(data)?;
        let view = View::new(data, header.byte_order);
        Ok(self.walk(view, header.ifd0_offset))
    }

    /// Walks the IFDs behind `view`, starting at IFD0, ignoring
    /// [`ExifReader::strict`].
    pub(crate) fn walk(&self, view: View<'_>, ifd0: u32) -> (Exif, Diagnostics) {
        walk::Walker::new(view, self).run(ifd0)
    }

    /// In strict mode, turns the first error diagnostic into an [`Error`].
    fn check_strict(&self, diagnostics: &Diagnostics) -> Result<()> {
        if !self.strict {
            return Ok(());
        }
        match diagnostics.first_error() {
            None => Ok(()),
            Some(first) => Err(match first.kind {
                DiagnosticKind::LimitExceeded(limit) => Error::LimitExceeded(limit),
                kind => Error::Malformed {
                    offset: first.offset.unwrap_or(0),
                    reason: kind.reason(),
                },
            }),
        }
    }
}

impl Default for ExifReader {
    fn default() -> Self {
        Self::new()
    }
}
