//! Every metadata block a file carries, and stripping those an image does
//! not need to render: XMP, IPTC, comments, text chunks, trailing data and
//! the like, and Exif unless asked to keep it.

use alloc::vec::Vec;
use core::ops::Range;

use super::{Format, Input, Pieces, Slice};
use crate::error::{Error, Result};

/// One metadata block in a file: what it holds, and the bytes it occupies.
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// PNG ancillary chunks a decoder uses to render the image: transparency,
/// color, pixel size and animation.
const PNG_RENDERING: &[&[u8; 4]] = &[
    b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"sBIT", b"bKGD", b"pHYs", b"cICP", b"mDCv", b"cLLi",
    b"acTL", b"fcTL", b"fdAT",
];

impl BlockKind {
    /// Whether the image needs this block to render as intended.
    ///
    /// These are the blocks [`strip`] keeps: the ICC profile, JPEG JFIF
    /// (without its thumbnail) and Adobe segments, and the PNG chunks for
    /// transparency, color, pixel size and animation (`tRNS gAMA cHRM sRGB
    /// sBIT bKGD pHYs cICP mDCv cLLi acTL fcTL fdAT`). Exif is not among
    /// them, though it holds the orientation; see [`strip`].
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
/// Everything [`strip`] can remove is listed, so checking that a file has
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
/// [`Error::UnknownFormat`], [`Error::Unsupported`] for WebP, JPEG XL,
/// HEIF and formats whose feature is disabled, or [`Error::Malformed`] if
/// the container cannot be walked.
pub fn blocks(data: &[u8]) -> Result<Vec<Block>> {
    blocks_in(&mut Slice(data))
}

/// Lists every metadata block of a file read from a stream, as [`blocks`].
///
/// Only the headers of segments and chunks are read, and in a JPEG the scan
/// data, searched for markers.
///
/// # Errors
///
/// As [`blocks`], plus [`Error::Io`].
#[cfg(feature = "std")]
pub fn blocks_from<R: std::io::Read + std::io::Seek>(reader: R) -> Result<Vec<Block>> {
    blocks_in(&mut super::Stream(reader))
}

/// [`blocks`] over any [`Input`].
fn blocks_in(input: &mut impl Input) -> Result<Vec<Block>> {
    let format = Format::of(input)?;
    let len = input.len()?;
    let _ = len;
    match format {
        #[cfg(feature = "jpeg")]
        Format::Jpeg => super::jpeg::blocks(input, known(len)?),
        #[cfg(feature = "png")]
        Format::Png => super::png::blocks(input, known(len)?),
        #[cfg(feature = "tiff")]
        Format::Tiff => tiff_blocks(input),
        _ => Err(Error::Unsupported {
            what: "listing the metadata blocks of this format (JPEG, PNG and TIFF only)",
        }),
    }
}

/// The input's length, which a walk needs.
#[cfg(any(feature = "jpeg", feature = "png"))]
fn known(len: Option<u64>) -> Result<u64> {
    len.ok_or(Error::Unsupported {
        what: "stream of unknown length",
    })
}

/// Removes every metadata block that `keep` rejects, and returns the rest.
///
/// `keep` sees each block [`blocks`] lists, and returns `true` for those to
/// keep. Returns the new file and the blocks removed, with their ranges in
/// `data`; a file with nothing to remove comes back unchanged. The image
/// data and the structure around it always stay.
///
/// [`BlockKind::is_rendering`] is the usual policy: it keeps what the image
/// needs to render and removes the rest, Exif included.
///
/// ```no_run
/// # fn main() -> exifkit::Result<()> {
/// # let data = std::fs::read("photo.jpg")?;
/// use exifkit::container::{BlockKind, strip};
///
/// // Everything but what the image needs to render.
/// let (clean, removed) = strip(&data, |block| block.kind.is_rendering())?;
/// // The same, keeping Exif.
/// let (clean, removed) = strip(&data, |block| {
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
/// [`Exif::write_into`](crate::Exif::write_into)). In a TIFF file it is in
/// IFD0, the file's structure, and always stays.
///
/// JPEG and PNG blocks are cut out byte for byte; nothing else changes,
/// except that a JFIF segment losing its thumbnail gets a thumbnail size of
/// 0×0 and a new length. A block inside a removed one (a JFIF thumbnail in
/// its segment) goes with it, and is reported as removed. In a TIFF file
/// the XMP, IPTC and Photoshop tags are removed from every IFD and the file
/// is rewritten as [`Exif::write_into`](crate::Exif::write_into) does; its
/// Exif is its structure, so a TIFF file with an Exif or GPS IFD must keep
/// Exif.
///
/// # Errors
///
/// As [`blocks`], plus [`Error::Unsupported`] for a TIFF file whose Exif
/// or GPS IFD `keep` would remove, and the errors of reading and writing a
/// TIFF file's metadata.
pub fn strip(data: &[u8], keep: impl FnMut(&Block) -> bool) -> Result<(Vec<u8>, Vec<Block>)> {
    let mut input = Slice(data);
    let (format, removed) = removed_in(&mut input, keep)?;
    if removed.is_empty() {
        return Ok((data.to_vec(), removed));
    }
    #[cfg(feature = "tiff")]
    if format == Format::Tiff {
        let (mut exif, diagnostics) = crate::Exif::read(data)?;
        tiff_reduce(&mut exif, &diagnostics, &removed)?;
        return Ok((exif.write_into(data)?, removed));
    }
    let _ = format;
    let out = cut(&removed, file_len(data)).to_vec(&mut input)?;
    Ok((out, removed))
}

/// Removes every metadata block that `keep` rejects, between two streams.
///
/// The file read from `src` is written to `dst` without those blocks, as
/// [`strip`] would, and the removed blocks are returned.
///
/// Only headers (and, in a JPEG, the scan data searched for markers) are
/// read to plan the cut; the rest is copied through in 64 KiB blocks. A
/// TIFF file is read and rewritten as [`Exif::read_from`](crate::Exif::read_from)
/// and [`Exif::write_stream`](crate::Exif::write_stream) do. `dst` must not
/// be the file `src` reads from.
///
/// # Errors
///
/// As [`strip`], plus [`Error::Io`] from either stream. On an error, `dst`
/// may hold a partial file.
#[cfg(feature = "std")]
pub fn strip_stream<R, W>(
    mut src: R,
    mut dst: W,
    keep: impl FnMut(&Block) -> bool,
) -> Result<Vec<Block>>
where
    R: std::io::Read + std::io::Seek,
    W: std::io::Write,
{
    let (format, removed) = removed_in(&mut super::Stream(&mut src), keep)?;
    #[cfg(feature = "tiff")]
    if format == Format::Tiff && !removed.is_empty() {
        let (mut exif, diagnostics) = crate::Exif::read_from(&mut src)?;
        tiff_reduce(&mut exif, &diagnostics, &removed)?;
        exif.write_stream(&mut src, &mut dst)?;
        return Ok(removed);
    }
    let _ = format;
    let mut input = super::Stream(&mut src);
    let len = input.len()?.unwrap_or(0);
    cut(&removed, len).emit(&mut input, &mut |bytes| Ok(dst.write_all(bytes)?))?;
    Ok(removed)
}

/// The format of `input`, and the blocks a strip with `keep` removes. A
/// block inside a removed one goes with it, whatever `keep` says.
fn removed_in(
    input: &mut impl Input,
    mut keep: impl FnMut(&Block) -> bool,
) -> Result<(Format, Vec<Block>)> {
    let blocks = blocks_in(input)?;
    let format = Format::of(input)?;
    let mut removed: Vec<Block> = Vec::new();
    for block in blocks {
        let inside_removed = removed
            .last()
            .is_some_and(|outer| block.range.end <= outer.range.end);
        if inside_removed || !keep(&block) {
            removed.push(block);
        }
    }
    Ok((format, removed))
}

/// The pieces of a `len`-byte JPEG or PNG file without the `removed`
/// blocks. A JFIF segment losing its thumbnail keeps its bare header.
fn cut(removed: &[Block], len: u64) -> Pieces {
    let mut out = Pieces::default();
    let mut copied_to = 0u64;
    for block in removed {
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
    out.copy(copied_to..len);
    out
}

/// The length field of a JFIF segment without a thumbnail: the header and
/// the 2 bytes of the field itself.
#[cfg(feature = "jpeg")]
const JFIF_SEGMENT_LEN: u16 = 16;

/// The length of a file held in memory.
fn file_len(data: &[u8]) -> u64 {
    u64::try_from(data.len()).unwrap_or(u64::MAX)
}

/// Photoshop image resources in IFD0, which the tag table does not list.
#[cfg(feature = "tiff")]
const PHOTOSHOP: u16 = 0x8649;

/// Most IFDs [`tiff_blocks`] visits: a cap against offset loops.
#[cfg(feature = "tiff")]
const MAX_IFDS: usize = 1024;

/// The offsets an IFD pointer entry holds, decoded by its type: LONG and
/// IFD, or SHORT, which some writers use and the model accepts.
#[cfg(feature = "tiff")]
fn pointers(entry: &crate::tiff::RawEntry<'_>, order: crate::tiff::ByteOrder) -> Vec<u32> {
    use crate::tiff::Type;

    let Ok(data) = entry.data() else {
        return Vec::new();
    };
    match entry.ty() {
        Some(Type::Short) => {
            let (values, _) = data.as_chunks::<2>();
            values.iter().map(|&v| u32::from(order.u16(v))).collect()
        }
        Some(Type::Long | Type::Ifd) => {
            let (values, _) = data.as_chunks::<4>();
            values.iter().map(|&v| order.u32(v)).collect()
        }
        _ => Vec::new(),
    }
}

/// SubIFDs tag: offsets of further image IFDs (DNG raw data, previews).
#[cfg(feature = "tiff")]
const SUB_IFDS: u16 = 0x014A;

/// The metadata blocks of a TIFF file: the XMP, IPTC, Photoshop and ICC tags
/// of every IFD that can hold them (the IFD0 chain, so every page, the Exif
/// IFD and SubIFDs), and the Exif and GPS IFDs.
#[cfg(feature = "tiff")]
fn tiff_blocks(input: &mut impl Input) -> Result<Vec<Block>> {
    use alloc::collections::BTreeSet;

    use crate::tag::Tag;
    use crate::tiff::{Header, Paged, RawIfd, Reader};

    let len = input.len()?.unwrap_or(0);
    let paged = Paged::new(input, len);
    let header = Header::parse(&paged.header()?)?;
    let reader = Reader::paged(&paged, header.byte_order);
    if RawIfd::parse(reader, header.ifd0_offset).is_none() {
        if let Some(err) = paged.take_error() {
            return Err(err);
        }
        return Err(super::malformed(
            u64::from(header.ifd0_offset),
            "IFD0 is out of bounds",
        ));
    }
    let mut blocks = Vec::new();
    // Offsets are recorded when queued, so each is queued once however
    // often it is pointed to. Past MAX_IFDS the inventory would be
    // incomplete, which is an error, not a shorter list.
    let mut queue = alloc::vec![header.ifd0_offset];
    let mut seen = BTreeSet::from([header.ifd0_offset]);
    let mut enqueue = |offset: u32, queue: &mut Vec<u32>| -> Result<()> {
        if seen.contains(&offset) {
            return Ok(());
        }
        if seen.len() >= MAX_IFDS {
            return Err(Error::LimitExceeded(crate::options::Limit::Ifds));
        }
        seen.insert(offset);
        queue.push(offset);
        Ok(())
    };
    while let Some(offset) = queue.pop() {
        let Some(ifd) = RawIfd::parse(reader, offset) else {
            continue;
        };
        if let Some(next) = ifd.next() {
            enqueue(next, &mut queue)?;
        }
        for entry in ifd.entries() {
            let kind = match entry.tag {
                tag if tag == Tag::XML_PACKET.id() => BlockKind::Xmp,
                tag if tag == Tag::IPTC_NAA.id() => BlockKind::Iptc,
                PHOTOSHOP => BlockKind::Photoshop,
                tag if tag == Tag::INTER_COLOR_PROFILE.id() => BlockKind::Icc,
                tag if tag == Tag::EXIF_IFD_POINTER.id()
                    || tag == Tag::GPS_INFO_IFD_POINTER.id() =>
                {
                    let Some(&start) = pointers(&entry, header.byte_order).first() else {
                        continue;
                    };
                    // The Exif IFD can hold the tags above; the GPS IFD cannot.
                    if tag == Tag::EXIF_IFD_POINTER.id() {
                        enqueue(start, &mut queue)?;
                    }
                    // The IFD's entry table: count, entries, next-IFD offset.
                    if let Some(count) = reader.u16(start) {
                        let start = u64::from(start);
                        let len = 2 + 12 * u64::from(count) + 4;
                        blocks.push(Block {
                            kind: BlockKind::Exif,
                            range: start..start.saturating_add(len),
                        });
                    }
                    continue;
                }
                SUB_IFDS => {
                    for offset in pointers(&entry, header.byte_order) {
                        enqueue(offset, &mut queue)?;
                    }
                    continue;
                }
                _ => continue,
            };
            let (Ok(start), Ok(len)) = (entry.data_offset(), entry.byte_len()) else {
                continue;
            };
            let start = u64::from(start);
            blocks.push(Block {
                kind,
                range: start..start.saturating_add(u64::from(len)),
            });
        }
    }
    if let Some(err) = paged.take_error() {
        return Err(err);
    }
    blocks.sort_by_key(|block| (block.range.start, block.range.end));
    blocks.dedup();
    Ok(blocks)
}

/// Removes the XMP, IPTC and Photoshop tags from every IFD of a TIFF file's
/// model, refusing to remove its Exif.
///
/// The model must hold every copy the inventory found: a model read that
/// stopped at a limit, or holds fewer copies of a tag than were listed,
/// would leave bytes behind that the strip reports as removed (the writer
/// keeps data it does not account for), so it is an error instead.
#[cfg(feature = "tiff")]
fn tiff_reduce(
    exif: &mut crate::Exif,
    diagnostics: &crate::diagnostic::Diagnostics,
    removed: &[Block],
) -> Result<()> {
    use crate::diagnostic::DiagnosticKind;
    use crate::tag::{Namespace, Tag};

    if removed.iter().any(|block| block.kind == BlockKind::Exif) {
        return Err(Error::Unsupported {
            what: "removing Exif from a TIFF file (its metadata is the file's structure)",
        });
    }
    if let Some(limit) = diagnostics.iter().find_map(|d| match d.kind {
        DiagnosticKind::LimitExceeded(limit) => Some(limit),
        _ => None,
    }) {
        return Err(Error::LimitExceeded(limit));
    }
    for (kind, tag) in [
        (BlockKind::Xmp, Tag::XML_PACKET),
        (BlockKind::Iptc, Tag::IPTC_NAA),
        (BlockKind::Photoshop, Tag::new(Namespace::Main, PHOTOSHOP)),
    ] {
        let listed = removed.iter().filter(|block| block.kind == kind).count();
        if listed == 0 {
            continue;
        }
        let held: usize = exif
            .ifds()
            .iter()
            .map(|ifd| {
                ifd.entries()
                    .iter()
                    .chain(ifd.duplicates())
                    .filter(|entry| entry.tag() == tag)
                    .count()
            })
            .sum();
        if held < listed {
            return Err(Error::Unsupported {
                what: "stripping a TIFF file whose model does not hold every IFD it lists",
            });
        }
        exif.remove(tag);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(feature = "jpeg", feature = "png", feature = "tiff"))]
    fn kinds(blocks: &[Block]) -> Vec<BlockKind> {
        blocks.iter().map(|block| block.kind).collect()
    }

    /// The usual policy: what the image needs to render.
    #[cfg(any(feature = "jpeg", feature = "png", feature = "tiff"))]
    fn rendering(block: &Block) -> bool {
        block.kind.is_rendering()
    }

    /// The usual policy, keeping Exif.
    #[cfg(any(feature = "jpeg", feature = "png", feature = "tiff"))]
    fn with_exif(block: &Block) -> bool {
        block.kind.is_rendering() || block.kind == BlockKind::Exif
    }

    /// The blocks left in a stripped file are only those `keep` keeps.
    #[cfg(any(feature = "jpeg", feature = "png"))]
    fn assert_clean(out: &[u8], keep: fn(&Block) -> bool) {
        let left = blocks(out).unwrap();
        assert!(left.iter().all(keep), "left: {:?}", kinds(&left));
    }

    #[cfg(feature = "jpeg")]
    mod jpeg {
        use alloc::vec;

        use super::*;

        fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
            let mut out = vec![0xFF, marker];
            out.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
            out.extend_from_slice(payload);
            out
        }

        const SCAN: &[u8] = &[0xFF, 0xDA, 0, 3, 1, 0x12, 0xFF, 0x00, 0x34];

        /// Every kind of block, before the scan, between two scans, and
        /// after EOI.
        fn sample() -> Vec<u8> {
            let mut out = vec![0xFF, 0xD8];
            for (marker, payload) in [
                (0xE0, &b"JFIF\0\x01\x02"[..]),
                (0xE1, b"Exif\0\0II*\0\x08\0\0\0"),
                (0xE1, b"http://ns.adobe.com/xap/1.0/\0<x/>"),
                (0xE1, b"http://ns.adobe.com/xmp/extension/\0part"),
                (0xE2, b"ICC_PROFILE\0\x01\x01icc"),
                (0xE2, b"MPF\0MM\0*"),
                (0xEC, b"Ducky\0\0"),
                (0xED, b"Photoshop 3.0\08BIM"),
                (0xEE, b"Adobe\0\x64\0\0\0\0\x01"),
                (0xFE, b"a comment"),
                (0xDB, &[0; 5]),
            ] {
                out.extend(segment(marker, payload));
            }
            out.extend_from_slice(SCAN);
            out.extend(segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<y/>"));
            out.extend_from_slice(SCAN);
            out.extend_from_slice(&[0xFF, 0xD9]);
            out.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xD9]); // a secondary image
            out
        }

        #[test]
        fn lists_every_block_in_order() {
            use BlockKind::*;
            let data = sample();
            let found = blocks(&data).unwrap();
            assert_eq!(
                kinds(&found),
                [
                    Jfif,
                    Exif,
                    Xmp,
                    ExtendedXmp,
                    Icc,
                    Mpf,
                    JpegApp(12),
                    Photoshop,
                    Adobe,
                    Comment,
                    Xmp,
                    Trailer
                ]
            );
            assert_eq!(found[0].range.start, 2);
            assert_eq!(found.last().unwrap().range.end, data.len() as u64);
        }

        #[test]
        fn jfif_thumbnails_and_jfxx_go_but_jfif_stays() {
            use BlockKind::*;
            // JFIF 1.02, 72×72 dpi, a 2×1 RGB thumbnail; then a JFXX segment.
            let header = b"JFIF\0\x01\x02\x01\0\x48\0\x48";
            let mut jfif = header.to_vec();
            jfif.extend_from_slice(&[2, 1, 10, 20, 30, 40, 50, 60]);
            let mut data = vec![0xFF, 0xD8];
            data.extend(segment(0xE0, &jfif));
            data.extend(segment(0xE0, b"JFXX\0\x13\xFF\xD8\xFF\xD9"));
            data.extend_from_slice(SCAN);
            data.extend_from_slice(&[0xFF, 0xD9]);
            let found = blocks(&data).unwrap();
            assert_eq!(kinds(&found), [Jfif, JfifThumbnail, Jfxx]);
            // The thumbnail is its 2×1 pixels, inside the JFIF segment.
            assert_eq!(found[1].range.end - found[1].range.start, 6);
            assert!(found[0].range.start < found[1].range.start);
            assert_eq!(found[0].range.end, found[1].range.end);

            let (out, removed) = strip(&data, rendering).unwrap();
            assert_eq!(kinds(&removed), [JfifThumbnail, Jfxx]);
            let mut bare = header.to_vec();
            bare.extend_from_slice(&[0, 0]);
            let mut expected = vec![0xFF, 0xD8];
            expected.extend(segment(0xE0, &bare));
            expected.extend_from_slice(SCAN);
            expected.extend_from_slice(&[0xFF, 0xD9]);
            assert_eq!(out, expected);
            assert_eq!(kinds(&blocks(&out).unwrap()), [Jfif]);

            // Dropping the JFIF segment takes its thumbnail with it, even if
            // `keep` keeps the thumbnail; the segment is cut once.
            let mut without = vec![0xFF, 0xD8];
            without.extend_from_slice(SCAN);
            without.extend_from_slice(&[0xFF, 0xD9]);
            for keep_thumbnail in [true, false] {
                let (out, removed) =
                    strip(&data, |block| block.kind == JfifThumbnail && keep_thumbnail).unwrap();
                assert_eq!(kinds(&removed), [Jfif, JfifThumbnail, Jfxx]);
                assert_eq!(out, without);
            }
        }

        #[test]
        fn strips_all_but_rendering_blocks() {
            let data = sample();
            for (keep, keeps_exif) in [(rendering as fn(&Block) -> bool, false), (with_exif, true)]
            {
                let (out, removed) = strip(&data, keep).unwrap();
                assert_clean(&out, keep);
                assert!(removed.iter().all(|block| !keep(block)));
                let removed_len: u64 = removed.iter().map(|b| b.range.end - b.range.start).sum();
                assert_eq!(out.len() as u64, data.len() as u64 - removed_len);
                // The scans and the structure are untouched.
                assert_eq!(out.windows(SCAN.len()).filter(|w| *w == SCAN).count(), 2);
                assert!(out.ends_with(&[0xFF, 0xD9]));
                assert_eq!(
                    blocks(&out)
                        .unwrap()
                        .iter()
                        .any(|b| b.kind == BlockKind::Exif),
                    keeps_exif
                );
            }
            // Nothing left to remove: the file comes back as it was.
            let (out, _) = strip(&data, rendering).unwrap();
            assert_eq!(strip(&out, rendering).unwrap(), (out, vec![]));
        }
    }

    #[cfg(feature = "png")]
    mod png {
        use super::*;
        use crate::container::png::crc32;

        fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
            let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
            out
        }

        fn sample() -> Vec<u8> {
            let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
            for (kind, data) in [
                (b"IHDR", &[0u8; 13][..]),
                (b"gAMA", &[0, 0, 0xB1, 0x8F]),
                (b"eXIf", b"II*\0\x08\0\0\0"),
                (b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x/>"),
                (b"tEXt", b"Comment\0hello"),
                (
                    b"tEXt",
                    b"Raw profile type APP1\0\nAPP1\n      4\n3c782f3e\n",
                ),
                (b"tIME", &[7, 0xE9, 1, 1, 0, 0, 0]),
                (b"vpAg", &[0; 9]),
                (b"IDAT", &[1, 2, 3]),
                (b"IEND", &[]),
            ] {
                out.extend(chunk(kind, data));
            }
            out.extend_from_slice(b"trailing");
            out
        }

        #[test]
        fn lists_and_strips_ancillary_chunks() {
            use BlockKind::*;
            let data = sample();
            // `Raw profile type APP1` is XMP once decoded; without
            // `png-legacy` it cannot be, and is just text.
            let app1 = if cfg!(feature = "png-legacy") {
                Xmp
            } else {
                Text
            };
            assert_eq!(
                kinds(&blocks(&data).unwrap()),
                [
                    PngChunk(*b"gAMA"),
                    Exif,
                    Xmp,
                    Text,
                    app1,
                    Time,
                    PngChunk(*b"vpAg"),
                    Trailer
                ]
            );
            let (out, removed) = strip(&data, rendering).unwrap();
            assert_eq!(
                kinds(&removed),
                [Exif, Xmp, Text, app1, Time, PngChunk(*b"vpAg"), Trailer]
            );
            assert_clean(&out, rendering);
            assert!(out.ends_with(&chunk(b"IEND", &[])));
            let (out, _) = strip(&data, with_exif).unwrap();
            assert_eq!(kinds(&blocks(&out).unwrap()), [PngChunk(*b"gAMA"), Exif]);
        }
    }

    #[cfg(feature = "tiff")]
    mod tiff {
        use super::*;
        use crate::tag::Tag;

        /// IFD0 with ImageWidth, XMLPacket, IPTCNAA, Photoshop and
        /// InterColorProfile, each value 6 bytes after the IFD.
        fn sample() -> Vec<u8> {
            let tags: [(u16, u16); 5] = [
                (0x0100, 3),
                (0x02BC, 1),
                (0x83BB, 7),
                (0x8649, 1),
                (0x8773, 7),
            ];
            let mut out = b"II*\0\x08\0\0\0".to_vec();
            out.extend_from_slice(&(tags.len() as u16).to_le_bytes());
            let values = 8 + 2 + 12 * tags.len() as u32 + 4;
            for (i, (tag, ty)) in tags.iter().enumerate() {
                out.extend_from_slice(&tag.to_le_bytes());
                out.extend_from_slice(&ty.to_le_bytes());
                if *tag == 0x0100 {
                    out.extend_from_slice(&1u32.to_le_bytes());
                    out.extend_from_slice(&64u32.to_le_bytes());
                } else {
                    out.extend_from_slice(&6u32.to_le_bytes());
                    out.extend_from_slice(&(values + 6 * i as u32).to_le_bytes());
                }
            }
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&[0; 6]); // ImageWidth's slot, unused
            for value in [b"<x:x/>", b"iptc!!", b"8BIM!!", b"icc!!!"] {
                out.extend_from_slice(value);
            }
            out
        }

        #[test]
        fn lists_ifd0_blocks_and_strips_them() {
            use BlockKind::*;
            let data = sample();
            assert_eq!(kinds(&blocks(&data).unwrap()), [Xmp, Iptc, Photoshop, Icc]);
            // No Exif IFD here, so there is no Exif to keep or refuse.
            let (out, removed) = strip(&data, rendering).unwrap();
            assert_eq!(kinds(&removed), [Xmp, Iptc, Photoshop]);
            assert_eq!(kinds(&blocks(&out).unwrap()), [Icc]);
            let (exif, _) = crate::Exif::read(&out).unwrap();
            assert_eq!(exif.get::<u32>(Tag::IMAGE_WIDTH), Ok(Some(64)));
            assert_eq!(
                super::super::super::icc_profile(&out).unwrap().as_deref(),
                Some(&b"icc!!!"[..])
            );
        }

        /// A TIFF of IFDs given as `(tag, type, value)` lists, chained in
        /// order. Values of more than 4 bytes follow each IFD; `tag` 0x8769
        /// with `value` empty points to the next IFD as an Exif IFD instead
        /// of chaining it.
        fn chain(ifds: &[&[(u16, u16, &[u8])]]) -> Vec<u8> {
            let mut out = b"II*\0\x08\0\0\0".to_vec();
            for (index, entries) in ifds.iter().enumerate() {
                let start = out.len() as u32;
                let table = 2 + 12 * entries.len() as u32 + 4;
                let mut values = Vec::new();
                out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
                let mut exif_at = None;
                for (tag, ty, value) in entries.iter() {
                    out.extend_from_slice(&tag.to_le_bytes());
                    out.extend_from_slice(&ty.to_le_bytes());
                    if *tag == 0x8769 {
                        out.extend_from_slice(&1u32.to_le_bytes());
                        exif_at = Some(out.len());
                        out.extend_from_slice(&[0; 4]);
                        continue;
                    }
                    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
                    out.extend_from_slice(&(start + table + values.len() as u32).to_le_bytes());
                    values.extend_from_slice(value);
                }
                let next_at = out.len();
                out.extend_from_slice(&[0; 4]);
                out.extend_from_slice(&values);
                let next = out.len() as u32;
                if index + 1 < ifds.len() {
                    let field = exif_at.unwrap_or(next_at);
                    out[field..field + 4].copy_from_slice(&next.to_le_bytes());
                }
            }
            out
        }

        #[test]
        fn short_pointers_are_followed() {
            // Big-endian IFD0 with a GPS pointer stored as SHORT, to a GPS
            // IFD with one entry (GPSVersionID).
            let mut data = b"MM\0*\0\0\0\x08".to_vec();
            data.extend_from_slice(&[0, 1, 0x88, 0x25, 0, 3, 0, 0, 0, 1, 0, 26, 0, 0, 0, 0, 0, 0]);
            data.extend_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0, 0, 4, 2, 3, 0, 0, 0, 0, 0, 0]);
            let found = blocks(&data).unwrap();
            assert_eq!(kinds(&found), [BlockKind::Exif]);
            assert_eq!(found[0].range, 26..26 + 2 + 12 + 4);
        }

        #[test]
        fn too_many_ifds_is_an_error_not_a_shorter_list() {
            // 1,025 empty IFDs in a chain, the last holding XMP.
            let mut data = b"II*\0\x08\0\0\0".to_vec();
            for n in 0..MAX_IFDS {
                let next = 8 + 6 * (n as u32 + 1);
                data.extend_from_slice(&0u16.to_le_bytes());
                data.extend_from_slice(&next.to_le_bytes());
            }
            data.extend(&chain(&[&[(0x02BC, 1, b"<x:x/>")]])[8..]);
            assert!(matches!(
                blocks(&data),
                Err(Error::LimitExceeded(crate::options::Limit::Ifds))
            ));
        }

        #[test]
        fn repeated_sub_ifd_offsets_are_queued_once() {
            // IFD0 whose SubIFDs list one empty IFD 100,000 times.
            const COUNT: u32 = 100_000;
            let mut data = b"II*\0\x08\0\0\0".to_vec();
            data.extend_from_slice(&1u16.to_le_bytes());
            data.extend_from_slice(&[0x4A, 0x01, 4, 0]);
            data.extend_from_slice(&COUNT.to_le_bytes());
            data.extend_from_slice(&26u32.to_le_bytes());
            data.extend_from_slice(&0u32.to_le_bytes());
            let target = 26 + 4 * COUNT;
            for _ in 0..COUNT {
                data.extend_from_slice(&target.to_le_bytes());
            }
            data.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
            assert!(blocks(&data).unwrap().is_empty());
        }

        #[test]
        fn a_model_missing_ifds_is_not_stripped() {
            // IFD0 with 65 SubIFDs, the last holding XMP: the model reads
            // 64, so it could not remove that XMP.
            const COUNT: u32 = 65;
            let mut data = b"II*\0\x08\0\0\0".to_vec();
            data.extend_from_slice(&1u16.to_le_bytes());
            data.extend_from_slice(&[0x4A, 0x01, 4, 0]);
            data.extend_from_slice(&COUNT.to_le_bytes());
            data.extend_from_slice(&26u32.to_le_bytes());
            data.extend_from_slice(&0u32.to_le_bytes());
            let first = 26 + 4 * COUNT;
            for n in 0..COUNT {
                data.extend_from_slice(&(first + 6 * n).to_le_bytes());
            }
            for _ in 0..COUNT - 1 {
                data.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
            }
            // The last SubIFD: XMLPacket, 6 bytes right after it.
            let at = first + 6 * (COUNT - 1);
            data.extend_from_slice(&1u16.to_le_bytes());
            data.extend_from_slice(&[0xBC, 0x02, 1, 0, 6, 0, 0, 0]);
            data.extend_from_slice(&(at + 18).to_le_bytes());
            data.extend_from_slice(&0u32.to_le_bytes());
            data.extend_from_slice(b"<x:x/>");
            assert_eq!(kinds(&blocks(&data).unwrap()), [BlockKind::Xmp]);
            assert!(matches!(
                strip(&data, rendering),
                Err(Error::LimitExceeded(crate::options::Limit::SubIfds))
            ));
        }

        #[test]
        fn every_page_and_the_exif_ifd_are_walked() {
            use BlockKind::*;
            // XMP on page 2 is found and removed.
            let data = chain(&[&[(0x0100, 7, b"width!")], &[(0x02BC, 1, b"<x:x/>")]]);
            assert_eq!(kinds(&blocks(&data).unwrap()), [Xmp]);
            let (out, removed) = strip(&data, rendering).unwrap();
            assert_eq!(kinds(&removed), [Xmp]);
            assert!(blocks(&out).unwrap().is_empty());
            // An Exif IFD is Exif: it must be kept, and its tags are walked.
            let data = chain(&[&[(0x8769, 4, b"")], &[(0x83BB, 7, b"iptc!!")]]);
            assert_eq!(kinds(&blocks(&data).unwrap()), [Exif, Iptc]);
            assert!(matches!(
                strip(&data, rendering),
                Err(Error::Unsupported { .. })
            ));
            let (out, _) = strip(&data, with_exif).unwrap();
            assert_eq!(kinds(&blocks(&out).unwrap()), [Exif]);
            // An IFD that points at itself is visited once.
            let mut looped = chain(&[&[(0x02BC, 1, b"<x:x/>")]]);
            let next_at = 8 + 2 + 12;
            looped[next_at..next_at + 4].copy_from_slice(&8u32.to_le_bytes());
            assert_eq!(kinds(&blocks(&looped).unwrap()), [Xmp]);
        }
    }

    #[test]
    fn other_formats_are_unsupported() {
        let webp = b"RIFF\x04\0\0\0WEBP";
        assert!(matches!(blocks(webp), Err(Error::Unsupported { .. })));
        assert!(matches!(blocks(b"GIF89a"), Err(Error::UnknownFormat)));
    }
}
