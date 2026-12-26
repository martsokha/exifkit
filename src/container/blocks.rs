//! Every metadata block a file carries, and stripping those an image does
//! not need to render: XMP, IPTC, comments, text chunks, trailing data and
//! the like, and Exif unless asked to keep it.

use alloc::vec::Vec;
use core::ops::Range;

#[cfg(feature = "container")]
use super::dispatch::Container;
#[cfg(feature = "std")]
use super::dispatch::rewrite_stream;
use super::dispatch::{Op, dispatch, rewrite};
use super::{Format, Input, Slice};
#[cfg(feature = "container")]
use super::{InputExt, Pieces};
use crate::error::Result;

/// One metadata block in a file: what it holds, and the bytes it occupies.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Block {
    /// What the block holds: Exif, XMP, an ICC profile and so on.
    pub kind: BlockKind,
    /// The bytes the block occupies in the file.
    ///
    /// That is a whole JPEG segment (marker and fill bytes included), PNG chunk
    /// (length, type and CRC included), WebP chunk (header and padding
    /// included) or JPEG XL box, an extent of a HEIF item's data (or its `infe`
    /// box, for an item without data in the file), a HEIF `colr` property, a
    /// TIFF tag's value, the entry table of a TIFF Exif or GPS IFD, the bytes
    /// after EOI, IEND or the RIFF payload, or a thumbnail within its JFIF
    /// segment.
    pub range: Range<u64>,
}

/// What a metadata [`Block`] holds: Exif, XMP, ICC, a comment and so on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum BlockKind {
    /// Exif data: the block a reader takes it from.
    ///
    /// It is a JPEG APP1 Exif segment, a PNG `eXIf` chunk or legacy raw-profile
    /// text chunk, a WebP `EXIF` chunk, a JPEG XL `Exif` box (or `brob` box
    /// compressing one), a HEIF Exif item's data, or a TIFF Exif or GPS IFD.
    /// Only the block a reader takes is listed as Exif; the others are
    /// [`DuplicateExif`].
    ///
    /// [`DuplicateExif`]: Self::DuplicateExif
    Exif,
    /// An Exif block a reader does not take, beside the one it does.
    ///
    /// It is a second JPEG Exif segment (before or after the scan), a PNG Exif
    /// chunk or raw profile other than the one read, a second WebP `EXIF` chunk
    /// or JPEG XL Exif box, or a HEIF Exif item other than the one read. A
    /// reader reports it as [`DiagnosticKind::DuplicateExif`], and writing Exif
    /// removes it.
    ///
    /// [`DiagnosticKind::DuplicateExif`]: crate::diagnostic::DiagnosticKind::DuplicateExif
    DuplicateExif,
    /// An XMP packet: metadata as RDF/XML.
    ///
    /// It is a JPEG APP1 XMP segment, a PNG `iTXt` `XML:com.adobe.xmp` chunk or
    /// legacy raw profile, a WebP `XMP ` chunk, a JPEG XL `xml ` box (or `brob`
    /// box compressing one), a HEIF `mime` item of type `application/rdf+xml`,
    /// or TIFF tag 0x02BC.
    Xmp,
    /// A JPEG APP1 Extended XMP segment, holding part of a large packet.
    ExtendedXmp,
    /// An ICC color profile, needed to render the colors.
    ///
    /// It is JPEG APP2 `ICC_PROFILE`, PNG `iCCP`, WebP `ICCP`, a HEIF `colr`
    /// property of type `prof` or `rICC`, or TIFF tag 0x8773. (A JPEG XL file's
    /// is in its codestream, not a block of its own.)
    Icc,
    /// IPTC-NAA data: TIFF tag 0x83BB, or a PNG legacy raw profile.
    Iptc,
    /// Photoshop image resources, which usually carry IPTC too.
    ///
    /// They are a JPEG APP13 `Photoshop 3.0` segment, TIFF tag 0x8649, or a PNG
    /// legacy raw profile.
    Photoshop,
    /// A JPEG APP2 MPF segment, the index of the images after EOI.
    Mpf,
    /// A JPEG COM segment: a comment, usually text.
    Comment,
    /// A JPEG APP0 JFIF segment: pixel density and aspect ratio.
    ///
    /// JFIF readers need it first in the file. Its thumbnail, if any, is a
    /// [`JfifThumbnail`] block of its own.
    ///
    /// [`JfifThumbnail`]: Self::JfifThumbnail
    Jfif,
    /// The thumbnail inside a JPEG JFIF segment: the bytes after its header.
    ///
    /// It shows the image as it was before any edit to the pixels.
    JfifThumbnail,
    /// A JPEG APP0 JFXX segment: the JFIF extension that holds a thumbnail.
    Jfxx,
    /// A JPEG APP14 Adobe segment: the color transform.
    ///
    /// Decoders need it for CMYK and YCCK images.
    Adobe,
    /// Another JPEG application segment, APP*n* (0 to 15).
    JpegApp(u8),
    /// A PNG text chunk (`tEXt`, `zTXt`, `iTXt`) other than XMP or a raw
    /// profile.
    ///
    /// Also a `Raw profile type APP1` this build cannot decode (it may hold
    /// Exif or XMP; see the `png-legacy` feature).
    Text,
    /// A PNG `tIME` chunk: when the image was last modified.
    Time,
    /// Another PNG ancillary chunk, by type.
    ///
    /// Some are needed to render the image; see [`BlockKind::is_rendering`].
    PngChunk([u8; 4]),
    /// Another WebP chunk, by FourCC: one the spec does not define.
    ///
    /// Readers ignore it.
    WebPChunk([u8; 4]),
    /// Another JPEG XL box, by type; a `brob` box by the type it compresses.
    ///
    /// The type is `jumb` (JUMBF, such as C2PA content credentials), `jbrd`
    /// (the data that rebuilds the JPEG the file was transcoded from, which
    /// holds that JPEG's other metadata too), or one the spec does not define.
    JxlBox([u8; 4]),
    /// Another HEIF metadata item, by item type.
    ///
    /// It is a `mime` item other than XMP (such as C2PA content credentials),
    /// or a `uri ` item.
    HeifItem([u8; 4]),
    /// Bytes after the end of the image.
    ///
    /// That is, after JPEG EOI, PNG IEND or the RIFF payload of a WebP: the
    /// secondary images an MPF segment indexes, an appended video, or other
    /// data.
    Trailer,
}

impl Block {
    /// The bytes after the end of a `len`-byte file's image, from `end`,
    /// if there are any.
    #[cfg(any(feature = "jpeg", feature = "png", feature = "webp"))]
    pub(crate) const fn trailer(end: u64, len: u64) -> Option<Self> {
        if end < len {
            Some(Self {
                kind: BlockKind::Trailer,
                range: end..len,
            })
        } else {
            None
        }
    }

    /// A total order on blocks: by where they sit, then by kind, so equal
    /// blocks end up next to each other.
    #[cfg(feature = "tiff")]
    pub(crate) const fn sort_key(&self) -> (u64, u64, (u8, u32)) {
        (self.range.start, self.range.end, self.kind.sort_key())
    }
}

impl BlockKind {
    /// A total order on kinds, for sorting blocks; not part of the API, so
    /// a new kind only needs a place here.
    #[cfg(feature = "tiff")]
    pub(crate) const fn sort_key(self) -> (u8, u32) {
        match self {
            Self::Exif => (0, 0),
            Self::DuplicateExif => (1, 0),
            Self::Xmp => (2, 0),
            Self::ExtendedXmp => (3, 0),
            Self::Icc => (4, 0),
            Self::Iptc => (5, 0),
            Self::Photoshop => (6, 0),
            Self::Mpf => (7, 0),
            Self::Comment => (8, 0),
            Self::Jfif => (9, 0),
            Self::JfifThumbnail => (10, 0),
            Self::Jfxx => (11, 0),
            Self::Adobe => (12, 0),
            Self::JpegApp(n) => (13, n as u32),
            Self::Text => (14, 0),
            Self::Time => (15, 0),
            Self::PngChunk(fourcc) => (16, u32::from_be_bytes(fourcc)),
            Self::WebPChunk(fourcc) => (17, u32::from_be_bytes(fourcc)),
            Self::JxlBox(kind) => (18, u32::from_be_bytes(kind)),
            Self::HeifItem(kind) => (19, u32::from_be_bytes(kind)),
            Self::Trailer => (20, 0),
        }
    }
}

/// PNG ancillary chunks a decoder uses to render the image: transparency,
/// color, pixel size and animation.
const PNG_RENDERING: &[&[u8; 4]] = &[
    b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"sBIT", b"bKGD", b"pHYs", b"cICP", b"mDCv", b"cLLi",
    b"acTL", b"fcTL", b"fdAT",
];

impl BlockKind {
    /// Whether the image needs this block to render as intended.
    ///
    /// These are the blocks [`retain_blocks`] keeps: the ICC profile, JPEG JFIF
    /// (without its thumbnail) and Adobe segments, and the PNG chunks for
    /// transparency, color, pixel size and animation (`tRNS gAMA cHRM sRGB
    /// sBIT bKGD pHYs cICP mDCv cLLi acTL fcTL fdAT`). Exif is not among
    /// them, though it holds the orientation; see [`retain_blocks`].
    #[must_use]
    pub fn is_rendering(&self) -> bool {
        match self {
            Self::Icc | Self::Jfif | Self::Adobe => true,
            Self::PngChunk(kind) => PNG_RENDERING.contains(&kind),
            _ => false,
        }
    }
}

/// Lists every metadata block of a file, changing nothing.
///
/// The file is a JPEG, PNG, WebP, JPEG XL, HEIF or TIFF file. The blocks come
/// in file order. What counts as one:
///
/// - **JPEG:** every application segment (APP0 to APP15) and COM segment,
///   before the scan and between the scans of a progressive JPEG, and the
///   bytes after EOI.
/// - **PNG:** every ancillary chunk (critical chunks are the image itself),
///   and the bytes after IEND.
/// - **WebP:** every chunk but those that make up the image (`VP8X`, the
///   `VP8 ` or `VP8L` bitstream, `ALPH`, `ANIM` and `ANMF`), and the bytes
///   after the RIFF payload.
/// - **JPEG XL:** every box but those that make up the image (the
///   signature, `ftyp`, `jxll`, `jxli`, `jxlc` and `jxlp`); a bare
///   codestream has none.
/// - **HEIF** (HEIC, AVIF): each metadata item's data, one block per
///   extent: the Exif and XMP items and the other `mime` and `uri ` items
///   (image items are the image), and each ICC profile, a `colr` property.
/// - **TIFF:** the XMP, IPTC, Photoshop and ICC tags of every page, the
///   Exif IFD and the SubIFDs, and the Exif and GPS IFDs.
///
/// Everything [`retain_blocks`] can remove is listed, so checking that a file has
/// nothing left but rendering blocks (and Exif, if kept) is a check of this
/// list:
///
/// ```no_run
/// # fn main() -> exifkit::Result<()> {
/// # let data = std::fs::read("photo.jpg")?;
/// use exifkit::container::blocks;
///
/// let clean = blocks(&data)?
///     .iter()
///     .all(|block| block.kind.is_rendering());
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// [`Error::UnknownFormat`], [`Error::Unsupported`] for Canon CR3, a minimized
/// HEIF file (`mini` box) and formats whose feature is disabled, or
/// [`Error::Malformed`] if the container cannot be walked (a file cut short, or
/// a TIFF file whose SubIFD tables overlap). With `png-legacy`, a PNG `Raw
/// profile type APP1` chunk is Exif or XMP by the start of its payload, read
/// for all such chunks within one budget of what the default
/// [`Limits::max_metadata`] allows one profile's text: one that cannot be told
/// within it (whitespace before its hex, say) is listed as text.
///
/// [`Error::UnknownFormat`]: crate::Error::UnknownFormat
/// [`Error::Unsupported`]: crate::Error::Unsupported
/// [`Error::Malformed`]: crate::Error::Malformed
/// [`Limits::max_metadata`]: field@crate::Limits::max_metadata
pub fn blocks(data: &[u8]) -> Result<Vec<Block>> {
    blocks_in(&mut Slice(data))
}

/// Lists every metadata block of a file read from a stream, as [`blocks`].
///
/// Only what telling the blocks apart needs is read: segment and chunk
/// headers and the first bytes of their payloads (in a JPEG, the scan data
/// too, searched for markers; in a JPEG XL file, the first 4 bytes of a
/// `brob` box's), a TIFF file's IFDs, with `png-legacy` a
/// PNG `Raw profile type APP1` chunk, decoded to tell Exif from XMP, and
/// in a file with more than one Exif block, the one a reader takes.
///
/// # Errors
///
/// As [`blocks`], plus [`Error::Io`].
///
/// [`Error::Io`]: crate::Error::Io
#[cfg(feature = "std")]
pub fn blocks_from<R: std::io::Read + std::io::Seek>(reader: R) -> Result<Vec<Block>> {
    blocks_in(&mut super::Stream::new(reader))
}

/// [`blocks`] over any [`Input`].
fn blocks_in(input: &mut impl Input) -> Result<Vec<Block>> {
    let format = Format::of(input)?;
    let limits = crate::Limits::DEFAULT;
    dispatch!(format, input, limits, c => listed(&mut c, &limits))
}

/// Every metadata block of `container`'s file, read within `limits`, each Exif
/// block but the one a reader takes marked [`BlockKind::DuplicateExif`]. Which
/// one that is, the reader decides: the block it reads from (a PNG raw profile
/// that turns out malformed gives way to another), or where its format finds
/// Exif if reading fails. A block decoded is the one that starts where it was
/// decoded from; one stored as is, the one that holds it, an Exif header past
/// it included. A TIFF file's Exif is all of it, so its Exif and GPS IFDs stay
/// Exif. Without Exif to read, none is a duplicate. Only a file with more than
/// one Exif block is read for it: a lone one is the one read.
#[cfg(feature = "container")]
fn listed<'a, I: Input + 'a>(
    container: &mut impl Container<'a, I>,
    limits: &crate::Limits,
) -> Result<Vec<Block>> {
    use super::TiffBlock;
    use crate::diagnostic::Diagnostics;
    use crate::read::ImageDataScan;

    let mut blocks = container.blocks()?;
    if container.marks_duplicate_exif()
        || blocks.iter().filter(|b| b.kind == BlockKind::Exif).count() < 2
    {
        return Ok(blocks);
    }
    let located = container.locate(&mut Diagnostics::default(), ImageDataScan::WhenMissing)?;
    let decoded = match located.read_block(container.input(), limits, &mut Diagnostics::default()) {
        Ok(None) => return Ok(blocks),
        Ok(Some(TiffBlock::Decoded { at, .. })) => Some(at),
        Ok(Some(TiffBlock::InFile(_))) | Err(_) => None,
    };
    // Where the format finds Exif, not what is left of it past an Exif
    // header: that can be nothing.
    let Some(exif) = located.exif else {
        return Ok(blocks);
    };
    let taken = |block: &Range<u64>| match decoded {
        Some(at) => block.start == at,
        // A block with no TIFF bytes (an empty WebP `EXIF` chunk, say)
        // gives an empty range where its payload ends: the block it ends,
        // not the one that starts there.
        None if exif.is_empty() => block.start < exif.start && exif.start <= block.end,
        None => crate::ranges::overlaps(block, &exif),
    };
    for block in blocks.iter_mut().filter(|b| b.kind == BlockKind::Exif) {
        if !taken(&block.range) {
            block.kind = BlockKind::DuplicateExif;
        }
    }
    Ok(blocks)
}

/// Removes every metadata block that `keep` rejects, and returns the rest.
///
/// `keep` sees every block [`blocks`] lists, in order, and returns `true`
/// for those to keep. Returns the new file and the blocks removed, with their ranges in
/// `data`; a file with nothing to remove comes back unchanged. The image
/// data and the structure around it always stay.
///
/// [`BlockKind::is_rendering`] is the usual policy: it keeps what the image
/// needs to render and removes the rest, Exif included.
///
/// ```no_run
/// # fn main() -> exifkit::Result<()> {
/// # let data = std::fs::read("photo.jpg")?;
/// use exifkit::container::{BlockKind, retain_blocks};
///
/// // Everything but what the image needs to render.
/// let (clean, removed) = retain_blocks(&data, |block| block.kind.is_rendering())?;
/// // The same, keeping Exif.
/// let (clean, removed) = retain_blocks(&data, |block| {
///     block.kind.is_rendering() || block.kind == BlockKind::Exif
/// })?;
/// # Ok(())
/// # }
/// ```
///
/// Keeping [`BlockKind::Exif`] keeps the Exif a reader takes. A copy it
/// does not take, such as a second JPEG Exif segment, is
/// [`BlockKind::DuplicateExif`], and goes unless `keep` keeps that too.
///
/// In a JPEG or PNG file the image's orientation is an Exif tag, so it goes
/// with Exif: a photo taken in portrait can then show sideways. To keep it,
/// keep Exif and reduce it to what you need before writing it back (for example
/// with [`Ifd::retain`] and [`ExifWriter::write`]). In a TIFF file it is in
/// IFD0, the file's structure, and always stays.
///
/// A TIFF file's Exif blocks are its Exif and GPS IFDs: an Exif IFD goes
/// with its Interop IFD and MakerNote. An XMP, IPTC, Photoshop or ICC tag
/// only an Exif IFD that goes holds must go too: keeping it is refused. IFD0
/// holds the image structure and stays, with its own tags (such as `Make`,
/// `Artist` or `Copyright`); to remove those, edit the model with
/// [`Exif::strip`] and write it back. A camera maker's raw file (NEF, CR2,
/// ARW, ORF, RW2…) keeps its Exif IFD: decoding its image can need the
/// MakerNote (Nikon's linearization curve, Canon's colour data), so removing
/// it is refused. A DNG or plain TIFF keeps what rendering needs in IFD0 and
/// its SubIFDs, so it can lose its Exif IFD, and any file its GPS IFD.
///
/// Some blocks depend on others, and go with them whatever `keep` says;
/// they are reported as removed:
///
/// - A JFIF thumbnail, when its JFIF segment goes.
/// - A JPEG's MPF segments, when the trailer holding the images they
///   index goes, so none points past the end of the file.
/// - The other extents of a HEIF item, when one of its blocks goes: an
///   item goes whole.
/// - A JPEG XL file's JPEG reconstruction data (`jbrd`), when the Exif or XMP
///   box whose segment it records goes: it can no longer rebuild the JPEG
///   without it. (Removing Exif alone with [`remove_exif`] keeps the JPEG
///   rebuildable instead, by leaving an empty block of the same size.)
///
/// JPEG, PNG, WebP and JPEG XL blocks are cut out byte for byte. Only
/// bookkeeping changes besides: a JFIF segment losing its thumbnail gets a
/// thumbnail size of 0×0 and a new length, every kept MPF segment gets the new
/// offsets of the images it indexes and the primary image's new size, and a
/// WebP's RIFF header gets its new size and its `VP8X` header loses the flag of
/// a kind of chunk (ICC, Exif, XMP) none of which is left. A HEIF item goes as
/// removing Exif takes an Exif item: its `iinf`, `iloc`, `iref` and `ipma`
/// entries and its data, every offset and box size past a change moved with it.
/// A HEIF ICC profile is a property, which items share by index, so it stays:
/// rejecting it is refused. In a TIFF file the entries behind the removed
/// blocks are removed from their IFDs (another page's copy of the same tag
/// stays), and the removed Exif and GPS IFDs from the model, and the file is
/// rewritten as [`ExifWriter::write`] does.
///
/// A TIFF strip never loses more than the blocks it reports. A file the rewrite
/// cannot keep whole is refused instead: one of 4 GiB or more (past what a TIFF
/// offset reaches), one with an Exif, GPS or Interop pointer the model places
/// elsewhere (a GPS pointer in an Exif IFD, which the model hangs off the Exif
/// IFD's owner) or does not hold (a page's pointer to IFD0's Exif IFD, or two
/// Exif IFDs' to one Interop IFD, which the model holds once) or reads only in
/// part (a further offset to an IFD: only the first is read), an IFD chained
/// after a SubIFD, Exif, GPS or Interop IFD (the model follows only IFD0's
/// chain), an IFD too corrupt to read, an IFD reached twice (a SubIFD two IFDs
/// share, or a loop), an entry of an unknown type (whose size is unknown), a
/// tag repeated in one IFD with different values (an IFD holds each tag once),
/// an Exif IFD going with an image under it (SubIFDs it points to), or an
/// Exif or GPS IFD going with image data it references (strips, tiles or a
/// JPEG).
/// A data reference pointing outside the file is dropped, as its data was never
/// there.
///
/// # Errors
///
/// As [`blocks`], plus [`Error::Unsupported`] for a camera maker's raw file
/// whose Exif IFD `keep` would remove, a TIFF block `keep` would keep that
/// only a removed Exif IFD holds, a TIFF file the rewrite cannot keep
/// whole, a HEIF ICC profile `keep` would remove, or HEIF item data the file
/// shares with another item or keeps elsewhere (as for writing Exif), and the
/// errors of reading and writing a TIFF file's metadata.
///
/// [`Exif::strip`]: crate::Exif::strip
/// [`Ifd::retain`]: crate::ifd::Ifd::retain
/// [`ExifWriter::write`]: crate::ExifWriter::write
/// [`remove_exif`]: crate::container::remove_exif
/// [`Error::Unsupported`]: crate::Error::Unsupported
pub fn retain_blocks(
    data: &[u8],
    mut keep: impl FnMut(&Block) -> bool,
) -> Result<(Vec<u8>, Vec<Block>)> {
    rewrite(data, Op::Retain(&mut keep))
}

/// Removes every metadata block that `keep` rejects, between two streams.
///
/// The file read from `src` is written to `dst` without those blocks, as
/// [`retain_blocks`] would, and the removed blocks are returned.
///
/// Only what planning the cut needs is read: what [`blocks_from`] reads, and
/// the fill bytes before a JPEG's MPF markers. The rest is copied through in 64
/// KiB blocks, an MPF segment patched as it is copied. A TIFF file is read and
/// rewritten as [`ExifReader::read_from`] and [`ExifWriter::write_stream`] do.
/// `dst` must not be the file `src` reads from.
///
/// # Errors
///
/// As [`retain_blocks`], plus [`Error::Io`] from either stream. On an error,
/// `dst` may hold a partial file.
///
/// [`ExifReader::read_from`]: crate::ExifReader::read_from
/// [`ExifWriter::write_stream`]: crate::ExifWriter::write_stream
/// [`Error::Io`]: crate::Error::Io
#[cfg(feature = "std")]
pub fn retain_blocks_stream<R, W>(
    src: R,
    dst: W,
    mut keep: impl FnMut(&Block) -> bool,
) -> Result<Vec<Block>>
where
    R: std::io::Read + std::io::Seek,
    W: std::io::Write,
{
    rewrite_stream(src, dst, Op::Retain(&mut keep))
}

/// The pieces of the file `container` holds, read within `limits`, stripped
/// with `keep`, and the blocks removed. `keep` sees every block, in order;
/// the blocks that go with those it rejects ([`Container::dependents`]) go
/// whatever it says. A file with nothing to remove is copied as it is.
#[cfg(feature = "container")]
pub(super) fn strip<'a, I: Input + 'a>(
    container: &mut impl Container<'a, I>,
    limits: &crate::Limits,
    keep: &mut dyn FnMut(&Block) -> bool,
) -> Result<(Pieces, Vec<Block>)> {
    let listed = listed(container, limits)?;
    let mut gone: Vec<bool> = listed.iter().map(|block| !keep(block)).collect();
    container.dependents(&listed, &mut gone)?;
    let removed: Vec<Block> = listed
        .iter()
        .zip(gone)
        .filter(|(_, gone)| *gone)
        .map(|(block, _)| block.clone())
        .collect();
    if removed.is_empty() {
        let mut pieces = Pieces::default();
        pieces.copy(0..container.input().known_len()?);
        return Ok((pieces, removed));
    }
    Ok((container.remove_blocks(&listed, &removed)?, removed))
}

/// Helpers for the format modules' tests of [`blocks`] and [`retain_blocks`].
#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::error::Error;

    #[cfg(any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "jxl",
        feature = "heif",
        feature = "tiff"
    ))]
    pub(in crate::container) fn kinds(blocks: &[Block]) -> Vec<BlockKind> {
        blocks.iter().map(|block| block.kind).collect()
    }

    /// The usual policy: what the image needs to render.
    #[cfg(any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "jxl",
        feature = "heif",
        feature = "tiff"
    ))]
    pub(in crate::container) fn rendering(block: &Block) -> bool {
        block.kind.is_rendering()
    }

    /// The usual policy, keeping Exif.
    #[cfg(any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "jxl",
        feature = "heif",
        feature = "tiff"
    ))]
    pub(in crate::container) fn with_exif(block: &Block) -> bool {
        block.kind.is_rendering() || block.kind == BlockKind::Exif
    }

    /// The blocks left in a stripped file are only those `keep` keeps.
    #[cfg(any(feature = "jpeg", feature = "png"))]
    pub(in crate::container) fn assert_clean(out: &[u8], keep: fn(&Block) -> bool) {
        let left = blocks(out).unwrap();
        assert!(left.iter().all(keep), "left: {:?}", kinds(&left));
    }

    #[test]
    fn other_formats_are_unsupported() {
        let cr3 = b"\0\0\0\x10ftypcrx \0\0\0\0";
        assert!(matches!(blocks(cr3), Err(Error::Unsupported { .. })));
        assert!(matches!(blocks(b"GIF89a"), Err(Error::UnknownFormat)));
    }
}
