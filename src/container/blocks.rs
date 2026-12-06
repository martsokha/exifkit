//! Every metadata block a file carries, and stripping those an image does
//! not need to render: XMP, IPTC, comments, text chunks, trailing data and
//! the like, and Exif unless asked to keep it.

use alloc::vec::Vec;
use core::ops::Range;

use super::{Format, Pieces, Slice};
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
    /// profile.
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

/// Options for [`strip`]: which blocks to keep beside those for rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct StripOptions {
    /// Keep the Exif blocks. Default: `false`.
    pub keep_exif: bool,
}

impl StripOptions {
    /// The default options: Exif is removed too.
    pub const DEFAULT: Self = Self { keep_exif: false };

    /// Sets [`StripOptions::keep_exif`].
    #[must_use]
    pub const fn keep_exif(mut self, keep: bool) -> Self {
        self.keep_exif = keep;
        self
    }

    /// Whether [`strip`] keeps a block of this kind.
    fn keeps(self, kind: BlockKind) -> bool {
        (kind == BlockKind::Exif && self.keep_exif) || kind.is_rendering()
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
    let mut input = Slice(data);
    match Format::of(&mut input)? {
        #[cfg(feature = "jpeg")]
        Format::Jpeg => super::jpeg::blocks(&mut input, file_len(data)),
        #[cfg(feature = "png")]
        Format::Png => super::png::blocks(&mut input, file_len(data)),
        #[cfg(feature = "tiff")]
        Format::Tiff => tiff_blocks(data),
        _ => Err(Error::Unsupported {
            what: "listing the metadata blocks of this format (JPEG, PNG and TIFF only)",
        }),
    }
}

/// Removes every metadata block an image does not need to render.
///
/// Returns the new file and the blocks removed, with their ranges in
/// `data`. What stays is the image data, the structure around it, and the
/// blocks for which [`BlockKind::is_rendering`] holds, plus Exif with
/// [`StripOptions::keep_exif`]. A file with nothing to remove is returned
/// unchanged.
///
/// The image's orientation is an Exif tag, so it goes with Exif: a photo
/// taken in portrait can then show sideways. To keep it, keep Exif and
/// reduce it to what you need before writing it back (for example with
/// [`Ifd::retain`](crate::ifd::Ifd::retain) and
/// [`Exif::write_into`](crate::Exif::write_into)).
///
/// JPEG and PNG blocks are cut out byte for byte; nothing else changes,
/// except that a JFIF segment losing its thumbnail gets a thumbnail size of
/// 0×0 and a new length. An MPF segment always goes together with the
/// images after EOI it indexes.
/// In a TIFF file the XMP, IPTC and Photoshop tags are removed from every
/// IFD and the file is rewritten as
/// [`Exif::write_into`](crate::Exif::write_into) does. Its Exif is its
/// structure, so a TIFF file with an Exif or GPS IFD must keep Exif.
///
/// # Errors
///
/// As [`blocks`], plus [`Error::Unsupported`] for a TIFF file with an Exif
/// or GPS IFD and without [`StripOptions::keep_exif`], and the errors of
/// reading and writing a TIFF file's metadata.
pub fn strip(data: &[u8], options: &StripOptions) -> Result<(Vec<u8>, Vec<Block>)> {
    let removed: Vec<Block> = blocks(data)?
        .into_iter()
        .filter(|block| !options.keeps(block.kind))
        .collect();
    if removed.is_empty() {
        return Ok((data.to_vec(), removed));
    }
    #[cfg(feature = "tiff")]
    if Format::of(&mut Slice(data))? == Format::Tiff {
        return Ok((tiff_strip(data, &removed)?, removed));
    }
    let mut out = Pieces::default();
    let mut copied_to = 0u64;
    for block in &removed {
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
            out.bytes((JFIF_SEGMENT_LEN).to_be_bytes());
            out.copy(length_at.saturating_add(2)..size_at);
            out.bytes([0, 0]);
            copied_to = block.range.end;
            continue;
        }
        out.copy(copied_to..block.range.start);
        copied_to = block.range.end;
    }
    out.copy(copied_to..file_len(data));
    Ok((out.to_vec(&mut Slice(data))?, removed))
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

/// SubIFDs tag: offsets of further image IFDs (DNG raw data, previews).
#[cfg(feature = "tiff")]
const SUB_IFDS: u16 = 0x014A;

/// The metadata blocks of a TIFF file: the XMP, IPTC, Photoshop and ICC tags
/// of every IFD that can hold them (the IFD0 chain, so every page, the Exif
/// IFD and SubIFDs), and the Exif and GPS IFDs.
#[cfg(feature = "tiff")]
fn tiff_blocks(data: &[u8]) -> Result<Vec<Block>> {
    use alloc::collections::BTreeSet;

    use crate::tag::Tag;
    use crate::tiff::{Header, RawIfd, Reader};

    let header = Header::parse(data)?;
    let reader = Reader::new(data, header.byte_order);
    if RawIfd::parse(reader, header.ifd0_offset).is_none() {
        return Err(super::malformed(
            u64::from(header.ifd0_offset),
            "IFD0 is out of bounds",
        ));
    }
    let mut blocks = Vec::new();
    let mut queue = alloc::vec![header.ifd0_offset];
    let mut visited = BTreeSet::new();
    while let Some(offset) = queue.pop() {
        if visited.len() >= MAX_IFDS || !visited.insert(offset) {
            continue;
        }
        let Some(ifd) = RawIfd::parse(reader, offset) else {
            continue;
        };
        queue.extend(ifd.next());
        for entry in ifd.entries() {
            let kind = match entry.tag {
                tag if tag == Tag::XML_PACKET.id() => BlockKind::Xmp,
                tag if tag == Tag::IPTC_NAA.id() => BlockKind::Iptc,
                PHOTOSHOP => BlockKind::Photoshop,
                tag if tag == Tag::INTER_COLOR_PROFILE.id() => BlockKind::Icc,
                tag if tag == Tag::EXIF_IFD_POINTER.id()
                    || tag == Tag::GPS_INFO_IFD_POINTER.id() =>
                {
                    let Some(start) = reader.u32(entry.offset().saturating_add(8)) else {
                        continue;
                    };
                    // The Exif IFD can hold the tags above; the GPS IFD cannot.
                    if tag == Tag::EXIF_IFD_POINTER.id() {
                        queue.push(start);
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
                    if let Ok(offsets) = entry.data() {
                        let (offsets, _) = offsets.as_chunks::<4>();
                        queue.extend(offsets.iter().map(|&o| header.byte_order.u32(o)));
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
    blocks.sort_by_key(|block| (block.range.start, block.range.end));
    blocks.dedup();
    Ok(blocks)
}

/// Removes the XMP, IPTC and Photoshop tags from every IFD of a TIFF file
/// and rewrites it.
#[cfg(feature = "tiff")]
fn tiff_strip(data: &[u8], removed: &[Block]) -> Result<Vec<u8>> {
    use crate::tag::{Namespace, Tag};

    if removed.iter().any(|block| block.kind == BlockKind::Exif) {
        return Err(Error::Unsupported {
            what: "removing Exif from a TIFF file (its metadata is the file's structure)",
        });
    }
    let (mut exif, _) = crate::Exif::read(data)?;
    for block in removed {
        let tag = match block.kind {
            BlockKind::Xmp => Tag::XML_PACKET,
            BlockKind::Iptc => Tag::IPTC_NAA,
            BlockKind::Photoshop => Tag::new(Namespace::Main, PHOTOSHOP),
            _ => continue,
        };
        exif.remove(tag);
    }
    exif.write_into(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(feature = "jpeg", feature = "png", feature = "tiff"))]
    fn kinds(blocks: &[Block]) -> Vec<BlockKind> {
        blocks.iter().map(|block| block.kind).collect()
    }

    /// The blocks left in a stripped file are only those it keeps.
    #[cfg(any(feature = "jpeg", feature = "png"))]
    fn assert_clean(out: &[u8], options: StripOptions) {
        let left = blocks(out).unwrap();
        assert!(
            left.iter().all(|block| options.keeps(block.kind)),
            "left: {:?}",
            kinds(&left)
        );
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

            let (out, removed) = strip(&data, &StripOptions::DEFAULT).unwrap();
            assert_eq!(kinds(&removed), [JfifThumbnail, Jfxx]);
            let mut bare = header.to_vec();
            bare.extend_from_slice(&[0, 0]);
            let mut expected = vec![0xFF, 0xD8];
            expected.extend(segment(0xE0, &bare));
            expected.extend_from_slice(SCAN);
            expected.extend_from_slice(&[0xFF, 0xD9]);
            assert_eq!(out, expected);
            assert_eq!(kinds(&blocks(&out).unwrap()), [Jfif]);
        }

        #[test]
        fn strips_all_but_rendering_blocks() {
            let data = sample();
            for options in [StripOptions::DEFAULT, StripOptions::DEFAULT.keep_exif(true)] {
                let (out, removed) = strip(&data, &options).unwrap();
                assert_clean(&out, options);
                assert!(removed.iter().all(|block| !options.keeps(block.kind)));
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
                    options.keep_exif
                );
            }
            // Nothing left to remove: the file comes back as it was.
            let (out, _) = strip(&data, &StripOptions::DEFAULT).unwrap();
            assert_eq!(strip(&out, &StripOptions::DEFAULT).unwrap(), (out, vec![]));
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
            assert_eq!(
                kinds(&blocks(&data).unwrap()),
                [
                    PngChunk(*b"gAMA"),
                    Exif,
                    Xmp,
                    Text,
                    Xmp,
                    Time,
                    PngChunk(*b"vpAg"),
                    Trailer
                ]
            );
            let (out, removed) = strip(&data, &StripOptions::DEFAULT).unwrap();
            assert_eq!(
                kinds(&removed),
                [Exif, Xmp, Text, Xmp, Time, PngChunk(*b"vpAg"), Trailer]
            );
            assert_clean(&out, StripOptions::DEFAULT);
            assert!(out.ends_with(&chunk(b"IEND", &[])));
            let (out, _) = strip(&data, &StripOptions::DEFAULT.keep_exif(true)).unwrap();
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
            let (out, removed) = strip(&data, &StripOptions::DEFAULT).unwrap();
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
        fn every_page_and_the_exif_ifd_are_walked() {
            use BlockKind::*;
            // XMP on page 2 is found and removed.
            let data = chain(&[&[(0x0100, 7, b"width!")], &[(0x02BC, 1, b"<x:x/>")]]);
            assert_eq!(kinds(&blocks(&data).unwrap()), [Xmp]);
            let (out, removed) = strip(&data, &StripOptions::DEFAULT).unwrap();
            assert_eq!(kinds(&removed), [Xmp]);
            assert!(blocks(&out).unwrap().is_empty());
            // An Exif IFD is Exif: it must be kept, and its tags are walked.
            let data = chain(&[&[(0x8769, 4, b"")], &[(0x83BB, 7, b"iptc!!")]]);
            assert_eq!(kinds(&blocks(&data).unwrap()), [Exif, Iptc]);
            assert!(matches!(
                strip(&data, &StripOptions::DEFAULT),
                Err(Error::Unsupported { .. })
            ));
            let (out, _) = strip(&data, &StripOptions::DEFAULT.keep_exif(true)).unwrap();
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
