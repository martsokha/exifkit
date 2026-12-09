//! Every metadata block a file carries, and stripping those an image does
//! not need to render: XMP, IPTC, comments, text chunks, trailing data and
//! the like, and Exif unless asked to keep it.

use alloc::vec::Vec;
use core::ops::Range;

use super::dispatch::dispatch;
use super::{Format, Input, Pieces, Slice};
use crate::error::Result;

/// One metadata block in a file: what it holds, and the bytes it occupies.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Block {
    /// What the block holds.
    pub kind: BlockKind,
    /// The bytes it occupies: a whole JPEG segment (marker and fill bytes
    /// included) or PNG chunk (length, type and CRC included), a TIFF tag's
    /// value, the entry table of a TIFF Exif or GPS IFD, the bytes after EOI
    /// or IEND, or a thumbnail within its JFIF segment.
    pub range: Range<u64>,
}

/// What a metadata [`Block`] holds: Exif, XMP, ICC, a comment and so on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum BlockKind {
    /// Exif: a JPEG APP1 Exif segment, a PNG `eXIf` chunk or legacy
    /// raw-profile text chunk, or a TIFF Exif or GPS IFD.
    Exif,
    /// An XMP packet: a JPEG APP1 XMP segment, a PNG `iTXt`
    /// `XML:com.adobe.xmp` chunk or legacy raw profile, TIFF tag 0x02BC.
    Xmp,
    /// A JPEG APP1 Extended XMP segment, holding part of a large packet.
    ExtendedXmp,
    /// An ICC color profile: JPEG APP2 `ICC_PROFILE`, PNG `iCCP`, TIFF tag
    /// 0x8773. Needed to render the colors.
    Icc,
    /// IPTC-NAA data: TIFF tag 0x83BB, or a PNG legacy raw profile.
    Iptc,
    /// Photoshop image resources, which usually carry IPTC too: a JPEG
    /// APP13 `Photoshop 3.0` segment, TIFF tag 0x8649, or a PNG legacy raw
    /// profile.
    Photoshop,
    /// A JPEG APP2 MPF segment, the index of the images after EOI.
    Mpf,
    /// A JPEG COM segment.
    Comment,
    /// A JPEG APP0 JFIF segment: pixel density and aspect ratio. JFIF
    /// readers need it first in the file. Its thumbnail, if any, is a
    /// [`JfifThumbnail`](Self::JfifThumbnail) block of its own.
    Jfif,
    /// The thumbnail inside a JPEG JFIF segment: the bytes after its header.
    /// It shows the image as it was before any edit to the pixels.
    JfifThumbnail,
    /// A JPEG APP0 JFXX segment: the JFIF extension that holds a thumbnail.
    Jfxx,
    /// A JPEG APP14 Adobe segment: the color transform, which decoders need
    /// for CMYK and YCCK images.
    Adobe,
    /// Another JPEG application segment, APP*n* (0 to 15).
    JpegApp(u8),
    /// A PNG text chunk (`tEXt`, `zTXt`, `iTXt`) other than XMP or a raw
    /// profile, or a `Raw profile type APP1` this build cannot decode (it
    /// may hold Exif or XMP; see the `png-legacy` feature).
    Text,
    /// A PNG `tIME` chunk: when the image was last modified.
    Time,
    /// Another PNG ancillary chunk, by type. Some are needed to render the
    /// image; see [`BlockKind::is_rendering`].
    PngChunk([u8; 4]),
    /// Bytes after the end of the image (JPEG EOI, PNG IEND): the secondary
    /// images an MPF segment indexes, an appended video, or other data.
    Trailer,
}

impl BlockKind {
    /// A total order on kinds, for sorting blocks; not part of the API, so
    /// a new kind only needs a place here.
    #[cfg(feature = "tiff")]
    pub(crate) const fn sort_key(self) -> (u8, u32) {
        match self {
            Self::Exif => (0, 0),
            Self::Xmp => (1, 0),
            Self::ExtendedXmp => (2, 0),
            Self::Icc => (3, 0),
            Self::Iptc => (4, 0),
            Self::Photoshop => (5, 0),
            Self::Mpf => (6, 0),
            Self::Comment => (7, 0),
            Self::Jfif => (8, 0),
            Self::JfifThumbnail => (9, 0),
            Self::Jfxx => (10, 0),
            Self::Adobe => (11, 0),
            Self::JpegApp(n) => (12, n as u32),
            Self::Text => (13, 0),
            Self::Time => (14, 0),
            Self::PngChunk(fourcc) => (15, u32::from_be_bytes(fourcc)),
            Self::Trailer => (16, 0),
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

/// Lists every metadata block of a JPEG, PNG or TIFF file, changing nothing.
///
/// The blocks come in file order. What counts as one:
///
/// - **JPEG:** every application segment (APP0 to APP15) and COM segment,
///   before the scan and between the scans of a progressive JPEG, and the
///   bytes after EOI.
/// - **PNG:** every ancillary chunk (critical chunks are the image itself),
///   and the bytes after IEND.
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
/// [`Error::UnknownFormat`](crate::Error::UnknownFormat), [`Error::Unsupported`](crate::Error::Unsupported) for WebP, JPEG XL,
/// HEIF and formats whose feature is disabled, or [`Error::Malformed`](crate::Error::Malformed) if
/// the container cannot be walked (a TIFF file whose SubIFD tables overlap
/// included). With `png-legacy`, [`Error::LimitExceeded`](crate::Error::LimitExceeded) for a PNG
/// `Raw profile type APP1` chunk whose payload cannot be told Exif or not
/// within the default [`Limits::max_metadata`](field@crate::Limits::max_metadata) (whitespace
/// before its hex, say): it is never taken for text, or for Exif, unread.
pub fn blocks(data: &[u8]) -> Result<Vec<Block>> {
    blocks_in(&mut Slice(data))
}

/// Lists every metadata block of a file read from a stream, as [`blocks`].
///
/// Only what telling the blocks apart needs is read: segment and chunk
/// headers and the first bytes of their payloads (in a JPEG, the scan data
/// too, searched for markers), a TIFF file's IFDs, and with `png-legacy` a
/// PNG `Raw profile type APP1` chunk, decoded to tell Exif from XMP.
///
/// # Errors
///
/// As [`blocks`], plus [`Error::Io`](crate::Error::Io).
#[cfg(feature = "std")]
pub fn blocks_from<R: std::io::Read + std::io::Seek>(reader: R) -> Result<Vec<Block>> {
    blocks_in(&mut super::Stream(reader))
}

/// [`blocks`] over any [`Input`].
fn blocks_in(input: &mut impl Input) -> Result<Vec<Block>> {
    let format = Format::of(input)?;
    #[cfg(not(feature = "container"))]
    let _ = &input;
    dispatch!(format, C => C::blocks(input))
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
/// In a JPEG or PNG file the image's orientation is an Exif tag, so it
/// goes with Exif: a photo taken in portrait can then show sideways. To
/// keep it, keep Exif and reduce it to what you need before writing it back
/// (for example with [`Ifd::retain`](crate::ifd::Ifd::retain) and
/// [`ExifWriter::write`](crate::ExifWriter::write)). In a TIFF file it is in
/// IFD0, the file's structure, and always stays.
///
/// Some blocks depend on others, and go with them whatever `keep` says;
/// they are reported as removed:
///
/// - A JFIF thumbnail, when its JFIF segment goes.
/// - A JPEG's MPF segments, when the trailer holding the images they
///   index goes, so none points past the end of the file.
///
/// JPEG and PNG blocks are cut out byte for byte. Only bookkeeping changes
/// besides: a JFIF segment losing its thumbnail gets a thumbnail size of
/// 0×0 and a new length, and every kept MPF segment gets the new offsets of
/// the images it indexes and the primary image's new size. In a TIFF file the
/// entries behind the removed blocks are removed from their IFDs (another
/// page's copy of the same tag stays) and the file is rewritten as
/// [`ExifWriter::write`](crate::ExifWriter::write) does; its Exif is its
/// structure, so a TIFF file with an Exif or GPS IFD must keep Exif.
///
/// A TIFF strip never loses more than the blocks it reports. A file the
/// rewrite cannot keep whole is refused instead: one of 4 GiB or more
/// (past what a TIFF offset reaches), one with an Exif or GPS pointer
/// outside IFD0, even to IFD0's own (the model holds one of each, under
/// IFD0), an IFD chained after a SubIFD, Exif, GPS or Interop IFD (the model
/// follows only IFD0's chain), an IFD too corrupt to read, an IFD reached
/// twice (a SubIFD two IFDs share, or a loop), an entry of an unknown type
/// (whose size is unknown), or a tag repeated in one IFD with different
/// values (an IFD holds each tag once). A data reference
/// pointing outside the file is dropped, as its data was never there.
///
/// # Errors
///
/// As [`blocks`], plus [`Error::Unsupported`](crate::Error::Unsupported) for a TIFF file whose Exif
/// or GPS IFD `keep` would remove, or that the rewrite cannot keep whole,
/// and the errors of reading and writing a TIFF file's metadata.
pub fn retain_blocks(
    data: &[u8],
    keep: impl FnMut(&Block) -> bool,
) -> Result<(Vec<u8>, Vec<Block>)> {
    let mut input = Slice(data);
    let (removed, pieces) = plan_strip(&mut input, keep)?;
    Ok((pieces.to_vec(&mut input)?, removed))
}

/// Removes every metadata block that `keep` rejects, between two streams.
///
/// The file read from `src` is written to `dst` without those blocks, as
/// [`retain_blocks`] would, and the removed blocks are returned.
///
/// Only what planning the cut needs is read: what [`blocks_from`] reads,
/// and the fill bytes before a JPEG's MPF markers. The rest is copied
/// through in 64 KiB blocks, an MPF segment patched as it is copied. A TIFF file is read and rewritten as
/// [`ExifReader::read_from`](crate::ExifReader::read_from) and
/// [`ExifWriter::write_stream`](crate::ExifWriter::write_stream) do. `dst` must not be the
/// file `src` reads from.
///
/// # Errors
///
/// As [`retain_blocks`], plus [`Error::Io`](crate::Error::Io) from either stream. On an error, `dst`
/// may hold a partial file.
#[cfg(feature = "std")]
pub fn retain_blocks_stream<R, W>(
    src: R,
    mut dst: W,
    keep: impl FnMut(&Block) -> bool,
) -> Result<Vec<Block>>
where
    R: std::io::Read + std::io::Seek,
    W: std::io::Write,
{
    let mut input = super::Stream(src);
    let (removed, pieces) = plan_strip(&mut input, keep)?;
    pieces.emit(&mut input, &mut |bytes| Ok(dst.write_all(bytes)?))?;
    Ok(removed)
}

/// The blocks a strip with `keep` removes, and the pieces of the new file.
/// `keep` sees every block, in order. A JFIF thumbnail goes with its JFIF
/// segment, whatever `keep` says, and so do a JPEG's MPF segments when the
/// trailer holding their images goes. A file with nothing to remove is copied as it
/// is.
fn plan_strip(
    input: &mut impl Input,
    mut keep: impl FnMut(&Block) -> bool,
) -> Result<(Vec<Block>, Pieces)> {
    let listed = blocks_in(input)?;
    let mut gone = Vec::with_capacity(listed.len());
    // A JFIF thumbnail lies inside its JFIF segment and goes with it. That
    // is the only block that is part of another: two TIFF values that
    // overlap are separate entries, each decided on its own.
    let mut jfif_gone: Option<&Range<u64>> = None;
    for block in &listed {
        let rejected = !keep(block);
        let with_parent = block.kind == BlockKind::JfifThumbnail
            && jfif_gone.is_some_and(|jfif| block.range.end <= jfif.end);
        if block.kind == BlockKind::Jfif {
            jfif_gone = rejected.then_some(&block.range);
        }
        gone.push(rejected || with_parent);
    }
    let trailer_gone = listed
        .iter()
        .zip(&gone)
        .any(|(block, &gone)| gone && block.kind == BlockKind::Trailer);
    let removed: Vec<Block> = listed
        .iter()
        .zip(gone)
        .filter(|(block, gone)| *gone || (trailer_gone && block.kind == BlockKind::Mpf))
        .map(|(block, _)| block.clone())
        .collect();
    let format = Format::of(input)?;
    let len = input.len()?.unwrap_or(0);
    if removed.is_empty() {
        let mut pieces = Pieces::default();
        pieces.copy(0..len);
        return Ok((removed, pieces));
    }
    let pieces = dispatch!(format, C => C::remove_blocks(input, &listed, &removed))?;
    Ok((removed, pieces))
}

#[cfg(feature = "container")]
impl Pieces {
    /// The pieces of a `len`-byte JPEG or PNG file without the `removed`
    /// blocks. A JFIF segment losing its thumbnail keeps its bare header.
    /// `replace` lists ranges, in file order and overlapping no removed block,
    /// written by the pieces given instead: a JPEG's MPF segments patched for what the
    /// cut moves.
    pub(crate) fn cut(removed: &[Block], len: u64, replace: Vec<(Range<u64>, Pieces)>) -> Pieces {
        let mut out = Pieces::default();
        let mut copied_to = 0u64;
        let mut replace = replace.into_iter().peekable();
        let mut put = |out: &mut Pieces, copied_to: &mut u64, before: u64| {
            while let Some((range, piece)) = replace.next_if(|(range, _)| range.start < before) {
                out.copy(*copied_to..range.start);
                out.extend(piece);
                *copied_to = range.end;
            }
        };
        for block in removed {
            put(&mut out, &mut copied_to, block.range.start);
            // Already cut, as part of the block it lies in.
            if block.range.end <= copied_to {
                continue;
            }
            #[cfg(feature = "jpeg")]
            if block.kind == BlockKind::JfifThumbnail {
                // The JFIF segment stays, as its bare header: its length field
                // (16 bytes before the thumbnail) and thumbnail width and height
                // (the 2 bytes before it) change.
                let header = super::jpeg::JFIF_HEADER;
                let thumbnail = block.range.start;
                let length_at = thumbnail.saturating_sub(header).saturating_sub(2);
                let size_at = thumbnail.saturating_sub(2);
                out.copy(copied_to..length_at);
                out.bytes(JFIF_SEGMENT_LEN.to_be_bytes());
                out.copy(length_at.saturating_add(2)..size_at);
                out.bytes([0, 0]);
                copied_to = block.range.end;
                continue;
            }
            out.copy(copied_to..block.range.start);
            copied_to = block.range.end;
        }
        put(&mut out, &mut copied_to, u64::MAX);
        out.copy(copied_to..len);
        out
    }
}

/// The length field of a JFIF segment without a thumbnail: the header and
/// the 2 bytes of the field itself.
#[cfg(feature = "jpeg")]
const JFIF_SEGMENT_LEN: u16 = 16;

/// Helpers for the format modules' tests of [`blocks`] and [`retain_blocks`].
#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::error::Error;

    #[cfg(any(feature = "jpeg", feature = "png", feature = "tiff"))]
    pub(in crate::container) fn kinds(blocks: &[Block]) -> Vec<BlockKind> {
        blocks.iter().map(|block| block.kind).collect()
    }

    /// The usual policy: what the image needs to render.
    #[cfg(any(feature = "jpeg", feature = "png", feature = "tiff"))]
    pub(in crate::container) fn rendering(block: &Block) -> bool {
        block.kind.is_rendering()
    }

    /// The usual policy, keeping Exif.
    #[cfg(any(feature = "jpeg", feature = "png", feature = "tiff"))]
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
        let webp = b"RIFF\x04\0\0\0WEBP";
        assert!(matches!(blocks(webp), Err(Error::Unsupported { .. })));
        assert!(matches!(blocks(b"GIF89a"), Err(Error::UnknownFormat)));
    }
}
