//! Reading Exif from image files and bare blocks, in memory or streamed:
//! finding the block, then walking its IFDs into the model.

pub(crate) use self::walk::Budget;
use crate::container::{self, Slice, TiffBlock};
use crate::diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
use crate::error::{Error, Result};
use crate::exif::Exif;
use crate::ifd::IfdKind;
use crate::limits::Limits;
use crate::tiff::View;

mod walk;

// The tests build JPEG files, and JPEG XL files read as streams.
#[cfg(test)]
#[cfg(any(
    feature = "jpeg",
    feature = "tiff",
    all(feature = "jxl", feature = "std")
))]
mod tests;

/// When [`ExifReader`] scans a JPEG's image data for a later Exif segment.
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
    /// Never: read only the marker headers before the scan.
    ///
    /// Fast on any file, but misses an Exif segment after it.
    Never,
    /// Only when there is no Exif before the scan.
    ///
    /// A file with Exif in the usual place is read as fast as with [`Never`],
    /// and one with it only after the image data is still read. A second, later
    /// segment in a file that has one before the scan goes unreported.
    ///
    /// [`Never`]: Self::Never
    #[default]
    WhenMissing,
    /// Always, to report every Exif segment after the scan.
    ///
    /// Each is reported ([`DiagnosticKind::ExifAfterImageData`],
    /// [`DiagnosticKind::DuplicateExif`]) even when one comes before it.
    Always,
}

/// Reads Exif data from image files, or from bare Exif blocks.
///
/// It reads JPEG, TIFF, PNG, WebP, HEIF, JPEG XL and Canon CR3 files,
/// detecting the format, and bare Exif blocks. It finds the Exif block in
/// the file and decodes it into an [`Exif`]; a CR3 file's four blocks (IFD0,
/// the Exif IFD, the MakerNote and the GPS IFD) and its thumbnail become
/// one model. Problems that do not stop it are returned as
/// [`Diagnostics`] beside a partial result. Configure it once and read any
/// number of files with it.
///
/// ```no_run
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use exifkit::{ExifReader, tag};
///
/// let reader = ExifReader::new().strict(true);
/// let (exif, diagnostics) = reader.read(&std::fs::read("photo.jpg")?)?;
/// let artist: Option<String> = exif.get(tag::ARTIST)?;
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
    /// A lenient reader with the default limits.
    ///
    /// It loads the thumbnail and searches a JPEG's image data for Exif too.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            strict: false,
            limits: Limits::DEFAULT,
            load_thumbnail: true,
            scan_image_data: ImageDataScan::WhenMissing,
        }
    }

    /// Fail on the first error diagnostic instead of returning a partial
    /// result.
    ///
    /// The diagnostic is the first of [`Severity::Error`], or [`Error::NoExif`]
    /// when such a problem (a truncation, say) left no Exif to read. Default:
    /// `false`.
    ///
    /// [`Severity::Error`]: crate::diagnostic::Severity::Error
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

    /// When to look for a JPEG's Exif segment past the start of the image data.
    ///
    /// The search runs up to EOI. Default: [`ImageDataScan::WhenMissing`].
    /// Other formats ignore it.
    #[must_use]
    pub const fn scan_image_data(mut self, scan: ImageDataScan) -> Self {
        self.scan_image_data = scan;
        self
    }

    /// Reads the Exif data of an image file in memory.
    ///
    /// A bare Exif block that starts with the `Exif\0\0` it has in a JPEG
    /// (or a non-standard form of it, reported as
    /// [`DiagnosticKind::NonStandardExifHeader`]) is read as a block, as
    /// [`ExifReader::decode`] reads it. Without one, a block is the same
    /// bytes as a TIFF file, and is read as one: decode a block, such as
    /// what [`container::exif`] returns, with [`ExifReader::decode`], so
    /// the model knows its image's pixels are elsewhere (see
    /// [`Exif::remove_previews`]).
    ///
    /// Offsets in diagnostics are as [`Diagnostic::offset`] says: relative
    /// to the start of `data`, or for a bare block to the TIFF structure
    /// after its header.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownFormat`] or [`Error::Unsupported`] for a file this build
    /// cannot read, [`Error::NoExif`] if it has no Exif data (an empty model,
    /// to a caller for whom that is normal), [`Error::InvalidHeader`] for a
    /// block whose TIFF header is invalid, [`Error::LimitExceeded`] for an Exif
    /// block stored or decoded over [`Limits::max_metadata`], or in strict mode
    /// the first diagnostic of [`Severity::Error`].
    ///
    /// [`Limits::max_metadata`]: field@Limits::max_metadata
    /// [`Severity::Error`]: crate::diagnostic::Severity::Error
    /// [`container::exif`]: crate::container::exif
    /// [`Exif::remove_previews`]: crate::Exif::remove_previews
    pub fn read(&self, data: &[u8]) -> Result<(Exif, Diagnostics)> {
        self.read_input(&mut Slice(data))
    }

    /// Decodes a bare Exif block: the TIFF structure, with or without a header.
    ///
    /// The header is the `Exif\0\0` a block starts with in a JPEG, or a
    /// non-standard form of it, reported as
    /// [`DiagnosticKind::NonStandardExifHeader`].
    ///
    /// The counterpart of [`ExifWriter::encode`]. Unlike
    /// [`ExifReader::read`], it never takes the bytes for a TIFF file: a
    /// block holds the metadata of an image whose pixels are elsewhere, so
    /// any image it describes is a preview of them, as
    /// [`Exif::remove_previews`] removes them.
    ///
    /// Offsets in diagnostics are relative to the TIFF structure, after any
    /// header.
    ///
    /// ```
    /// use exifkit::{Exif, ExifReader, ExifWriter, tag};
    ///
    /// let mut exif = Exif::new();
    /// exif.set(tag::ARTIST, "Jane Roe")?;
    /// let block = ExifWriter::new().encode(&exif)?;
    /// let (decoded, _) = ExifReader::new().decode(&block)?;
    /// assert_eq!(decoded, exif);
    /// # Ok::<(), exifkit::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidHeader`] if `block` starts with neither an Exif nor
    /// a TIFF header, and as [`ExifReader::read`] otherwise.
    ///
    /// [`ExifWriter::encode`]: crate::ExifWriter::encode
    /// [`Exif::remove_previews`]: crate::Exif::remove_previews
    pub fn decode(&self, block: &[u8]) -> Result<(Exif, Diagnostics)> {
        let head = block.get(..8).unwrap_or(block);
        let skip = crate::tiff::tiff_start(head).ok_or(Error::InvalidHeader)?;
        self.read_block(&mut Slice(block), head, skip)
    }

    /// Reads the Exif data of an image file from a stream.
    ///
    /// Only the parts that hold metadata are read. A TIFF or TIFF-based raw
    /// file is walked in place: its IFDs, values and thumbnail are read on
    /// demand (through a small page cache), never its image data.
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
        self.read_input(&mut container::Stream::new(reader))
    }
}

impl ExifReader {
    /// [`ExifReader::read`] and [`ExifReader::read_from`]: tells what
    /// `input` holds from its first bytes. A bare Exif block, or a TIFF file,
    /// which is one, is walked in place: borrowed if `input` is in memory,
    /// else read on demand, never its image data.
    fn read_input(&self, input: &mut impl container::Input) -> Result<(Exif, Diagnostics)> {
        let (head, len) = container::head(input)?;
        let head = head.get(..len).unwrap_or_default();
        // A bare block starts with an Exif header, standard if it is JPEG's;
        // a TIFF header alone is a TIFF file, read below.
        if let Some(skip) = crate::tiff::tiff_start(head).filter(|&skip| skip > 0) {
            return self.read_block(input, head, skip);
        }
        match container::Format::detect(head) {
            Some(container::Format::Tiff) => {
                let (mut exif, diagnostics) = self.walk_input(input)?;
                self.check_strict(&diagnostics, 0)?;
                // A TIFF file is its own block: its image data is the pixels.
                exif.pixels = crate::exif::Pixels::InBlock;
                Ok((exif, diagnostics))
            }
            Some(format) => self.read_file(input, format),
            None => Err(Error::UnknownFormat),
        }
    }

    /// Reads a bare Exif block whose TIFF structure starts `skip` bytes into
    /// `input`, after a header if `skip` is not 0; `head` is its first
    /// bytes. A block's image is elsewhere, as the model's default says.
    fn read_block(
        &self,
        input: &mut impl container::Input,
        head: &[u8],
        skip: usize,
    ) -> Result<(Exif, Diagnostics)> {
        let non_standard = skip > 0 && !head.get(..skip).is_some_and(crate::tiff::is_exif_header);
        let mut block = container::Skip::new(input, u64::try_from(skip).unwrap_or(u64::MAX));
        self.check_block_len(container::Input::len(&mut block)?.unwrap_or(0))?;
        let (exif, walked) = self.walk_input(&mut block)?;
        // The block's offsets start after its header, so the header's
        // diagnostic has none.
        let mut diagnostics = Diagnostics::default();
        if non_standard {
            diagnostics.push(Diagnostic::new(DiagnosticKind::NonStandardExifHeader));
        }
        diagnostics.extend(walked);
        self.check_strict(&diagnostics, 0)?;
        Ok((exif, diagnostics))
    }

    /// Reads the Exif data of a file of `format` that keeps it in a
    /// container: finds the payload, reads only it, and decodes it. Both
    /// entry points take this path, so they agree.
    fn read_file(
        &self,
        input: &mut impl container::Input,
        format: container::Format,
    ) -> Result<(Exif, Diagnostics)> {
        let mut diagnostics = Diagnostics::default();
        let located = container::locate_in(
            input,
            format,
            self.limits,
            &mut diagnostics,
            self.scan_image_data,
        )?;
        let Some(block) = located.read_block(input, &self.limits, &mut diagnostics)? else {
            // What made the Exif unreadable (a truncation, say) fails a
            // strict read first.
            self.check_strict(&diagnostics, 0)?;
            return Err(Error::NoExif);
        };
        // IFD offsets are relative to the TIFF block; report them relative to
        // the file, like container offsets. A decoded block has no position
        // in the file, so its offsets are dropped, and an error inside it
        // fails at the structure it was decoded from.
        let (start, at) = match &block {
            TiffBlock::InFile(range) => (Some(range.start), range.start),
            TiffBlock::Decoded { at, .. } => (None, *at),
        };
        // One budget for the file's Exif data, a CR3's parts included.
        let len = match &block {
            TiffBlock::InFile(range) => range.end.saturating_sub(range.start),
            TiffBlock::Decoded { bytes, .. } => u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        };
        #[cfg(feature = "cr3")]
        let len = located.parts.iter().fold(len, |len, (_, r)| {
            len.saturating_add(r.end.saturating_sub(r.start))
        });
        let mut budget = Budget::new(self, usize::try_from(len).unwrap_or(usize::MAX));
        #[cfg_attr(not(feature = "cr3"), allow(unused_mut, reason = "only CR3 has parts"))]
        let (mut exif, mut more) = self.walk_within(
            &mut Slice(&block.bytes(input)?),
            IfdKind::Primary,
            &mut budget,
        )?;
        more.rebase(start);
        diagnostics.extend(more);
        #[cfg(feature = "cr3")]
        if !located.parts.is_empty() {
            let parts = &located.parts;
            container::cr3::join(self, input, &mut exif, parts, &mut budget, &mut diagnostics)?;
        }
        self.check_strict(&diagnostics, at)?;
        Ok((exif, diagnostics))
    }

    /// Refuses a bare Exif block longer than [`Limits::max_metadata`], as a
    /// block in a container is. Only a block with an Exif header is known to be
    /// one: without it, it cannot be told from a TIFF file, which is walked in
    /// place and exempt.
    ///
    /// [`Limits::max_metadata`]: field@Limits::max_metadata
    pub(crate) fn check_block_len(&self, len: u64) -> Result<()> {
        crate::limits::check_metadata_len(len, self.limits.max_metadata)
    }

    /// Walks the TIFF structure that is all of `input`, from IFD0, ignoring
    /// [`ExifReader::strict`].
    fn walk_input(&self, input: &mut dyn container::Input) -> Result<(Exif, Diagnostics)> {
        let len = input.len()?.unwrap_or(0);
        let mut budget = Budget::new(self, usize::try_from(len).unwrap_or(usize::MAX));
        self.walk_within(input, IfdKind::Primary, &mut budget)
    }

    /// [`ExifReader::walk_input`], spending from `budget`: what is left of
    /// it stays there, for the next walk of the same file's Exif data.
    pub(crate) fn walk_within(
        &self,
        input: &mut dyn container::Input,
        root: IfdKind,
        budget: &mut Budget,
    ) -> Result<(Exif, Diagnostics)> {
        let len = input.len()?.unwrap_or(0);
        View::with(input, len, |view, header| {
            let (exif, diagnostics, left) =
                walk::Walker::new(view, self, *budget).run(header.ifd0_offset, root);
            *budget = left;
            Ok((exif, diagnostics))
        })
    }

    /// Walks the IFDs behind `view`, starting at IFD0, ignoring
    /// [`ExifReader::strict`].
    #[cfg(feature = "tiff")]
    pub(crate) fn walk(&self, view: View<'_>, ifd0: u32) -> (Exif, Diagnostics) {
        let budget = Budget::new(self, view.len());
        let (exif, diagnostics, _) =
            walk::Walker::new(view, self, budget).run(ifd0, IfdKind::Primary);
        (exif, diagnostics)
    }

    /// In strict mode, turns the first error diagnostic into an [`Error`],
    /// at `unplaced` if it has no offset of its own (the structure a
    /// decoded block came from).
    fn check_strict(&self, diagnostics: &Diagnostics, unplaced: u64) -> Result<()> {
        if !self.strict {
            return Ok(());
        }
        match diagnostics.first_error() {
            None => Ok(()),
            Some(first) => Err(match first.kind {
                DiagnosticKind::LimitExceeded(limit) => Error::LimitExceeded(limit),
                kind => Error::Malformed {
                    offset: first.offset.unwrap_or(unplaced),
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
