//! TIFF blocks and container files, as bytes.

/// An empty little-endian TIFF block: the header and an IFD0 with no
/// entries.
#[cfg(feature = "container")]
pub(crate) const EMPTY_TIFF: &[u8] = b"II*\0\x08\0\0\0\0\0\0\0\0\0";

/// [`EMPTY_TIFF`], big-endian.
pub(crate) const EMPTY_TIFF_BE: &[u8] = b"MM\0*\0\0\0\x08\0\0\0\0\0\0";

/// A little-endian TIFF block whose IFD0 holds one entry: Orientation 6.
#[cfg(feature = "container")]
pub(crate) const ORIENTED_TIFF: &[u8] = &[
    b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
];

/// Whether `bytes` occur in `data`.
pub(crate) fn contains(data: &[u8], bytes: &[u8]) -> bool {
    data.windows(bytes.len()).any(|w| w == bytes)
}

/// JPEG segments and files.
#[cfg(feature = "jpeg")]
pub(crate) mod jpeg {
    use alloc::vec::Vec;

    /// A segment with `marker` and `payload`, after its length.
    pub(crate) fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = alloc::vec![0xFF, marker];
        out.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// SOI, an APP1 segment holding `app1`, an empty scan and EOI.
    pub(crate) fn jpeg_with(app1: &[u8]) -> Vec<u8> {
        let mut out = alloc::vec![0xFF, 0xD8];
        out.extend(segment(0xE1, app1));
        out.extend_from_slice(&[0xFF, 0xDA, 0, 2, 0xFF, 0xD9]);
        out
    }
}

/// PNG chunks and files.
#[cfg(feature = "png")]
pub(crate) mod png {
    use alloc::vec::Vec;

    /// A chunk of `kind` holding `data`, with its length and CRC.
    pub(crate) fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(kind, data).to_be_bytes());
        out
    }

    /// The signature, `chunks`, then IEND.
    pub(crate) fn png(chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for c in chunks {
            out.extend_from_slice(c);
        }
        out.extend(chunk(b"IEND", b""));
        out
    }

    /// The CRC-32 (ISO 3309) of `kind` then `data`, computed apart from the
    /// crate's own.
    fn crc32(kind: &[u8], data: &[u8]) -> u32 {
        const TABLE: [u32; 256] = {
            let mut table = [0; 256];
            let mut n = 0;
            while n < 256 {
                let mut c = n as u32;
                let mut k = 0;
                while k < 8 {
                    c = if c & 1 == 1 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                    k += 1;
                }
                table[n] = c;
                n += 1;
            }
            table
        };
        let mut c = 0xFFFF_FFFFu32;
        for &b in kind.iter().chain(data) {
            c = TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
        }
        !c
    }
}

/// WebP chunks and files.
#[cfg(feature = "webp")]
pub(crate) mod webp {
    use alloc::vec::Vec;

    /// A chunk of `fourcc` holding `data`, padded to an even length.
    pub(crate) fn chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = fourcc.to_vec();
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    /// The RIFF header, then `chunks`.
    pub(crate) fn webp(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body = chunks.concat();
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&u32::try_from(body.len() + 4).unwrap().to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend(body);
        out
    }
}

/// JPEG XL boxes and files.
#[cfg(feature = "jxl")]
pub(crate) mod jxl {
    use alloc::vec::Vec;

    /// `brotli -q 11` of `00000000` and [`EMPTY_TIFF`]: a compressed Exif
    /// payload.
    ///
    /// [`EMPTY_TIFF`]: super::EMPTY_TIFF
    pub(crate) const BROTLI_EXIF: &[u8] = &[
        0xa1, 0x88, 0x00, 0xc0, 0x3f, 0x0d, 0x90, 0xa4, 0x82, 0x30, 0x0c, 0x0a, 0x04, 0x80, 0xba,
        0x01,
    ];

    /// A box of `kind` holding `payload`, with a 32-bit size.
    pub(crate) fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(payload.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    /// The signature and `ftyp` boxes, then `boxes`.
    pub(crate) fn jxl(boxes: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ".to_vec();
        for b in boxes {
            out.extend_from_slice(b);
        }
        out
    }
}
