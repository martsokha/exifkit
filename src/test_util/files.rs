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

/// An ISOBMFF box of `kind` holding `payload`, with a 32-bit size.
#[cfg(any(feature = "jxl", feature = "heif", feature = "cr3"))]
pub(crate) fn bx(kind: &[u8; 4], payload: &[u8]) -> alloc::vec::Vec<u8> {
    let mut out = u32::try_from(payload.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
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

    pub(crate) use super::bx;

    /// The signature and `ftyp` boxes, then `boxes`.
    pub(crate) fn jxl(boxes: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ".to_vec();
        for b in boxes {
            out.extend_from_slice(b);
        }
        out
    }
}

/// HEIF files built from a list of items.
#[cfg(feature = "heif")]
pub(crate) mod heif {
    use alloc::vec::Vec;

    use super::bx;

    /// A full box of `kind`: version, flags, then `payload`.
    pub(crate) fn full(kind: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
        let mut body = ((u32::from(version) << 24) | flags).to_be_bytes().to_vec();
        body.extend_from_slice(payload);
        bx(kind, &body)
    }

    /// An item: its id, type, data and where the data is stored.
    #[derive(Clone)]
    pub(crate) struct Item {
        pub(crate) id: u32,
        pub(crate) kind: [u8; 4],
        /// For a `mime` item.
        pub(crate) content_type: &'static [u8],
        pub(crate) content_encoding: &'static [u8],
        pub(crate) data: Vec<u8>,
        /// The construction method: 0 for data in `mdat`, 1 in `idat`.
        pub(crate) method: u16,
        /// How many extents the data is split into.
        pub(crate) extents: usize,
    }

    impl Item {
        pub(crate) fn new(id: u32, kind: &[u8; 4], data: &[u8]) -> Self {
            Self {
                id,
                kind: *kind,
                content_type: b"",
                content_encoding: b"",
                data: data.to_vec(),
                method: 0,
                extents: 1,
            }
        }

        /// An Exif item holding `tiff` behind a TIFF header offset of 0.
        pub(crate) fn exif(id: u32, tiff: &[u8]) -> Self {
            let mut data = 0u32.to_be_bytes().to_vec();
            data.extend_from_slice(tiff);
            Self::new(id, b"Exif", &data)
        }

        /// An XMP item holding `packet`.
        pub(crate) fn xmp(id: u32, packet: &[u8]) -> Self {
            Self {
                content_type: b"application/rdf+xml",
                ..Self::new(id, b"mime", packet)
            }
        }

        pub(crate) fn in_idat(self) -> Self {
            Self { method: 1, ..self }
        }

        pub(crate) fn split(self, extents: usize) -> Self {
            Self { extents, ..self }
        }
    }

    /// A HEIF file: `ftyp`, `meta` describing the items, an `mdat` holding
    /// their data, then the boxes in `after`.
    pub(crate) struct File {
        pub(crate) items: Vec<Item>,
        pub(crate) primary: u32,
        /// Item references: type, from, to.
        pub(crate) refs: Vec<([u8; 4], u32, Vec<u32>)>,
        pub(crate) iloc_version: u8,
        pub(crate) offset_size: u8,
        pub(crate) length_size: u8,
        /// With a base offset, each item's extents count from its first.
        pub(crate) base_offset_size: u8,
        /// Item properties, in order, and which items have them (indexes
        /// from 1).
        pub(crate) properties: Vec<Vec<u8>>,
        pub(crate) associations: Vec<(u32, Vec<u8>)>,
        pub(crate) after: Vec<Vec<u8>>,
    }

    impl File {
        /// The items, the first primary, in an `iloc` of version 1 with
        /// 32-bit offsets and lengths.
        pub(crate) fn new(items: Vec<Item>) -> Self {
            Self {
                primary: items.first().map_or(1, |i| i.id),
                items,
                refs: Vec::new(),
                iloc_version: 1,
                offset_size: 4,
                length_size: 4,
                base_offset_size: 0,
                properties: Vec::new(),
                associations: Vec::new(),
                after: Vec::new(),
            }
        }

        /// The file.
        pub(crate) fn build(&self) -> Vec<u8> {
            let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
            // The meta box's length does not depend on the offsets in it.
            let probe = self.meta(0);
            let mdat_data = (ftyp.len() + probe.len() + 8) as u64;
            let mut out = ftyp;
            out.extend(self.meta(mdat_data));
            let mut mdat = Vec::new();
            for item in self.items.iter().filter(|i| i.method != 1) {
                mdat.extend_from_slice(&item.data);
            }
            out.extend(bx(b"mdat", &mdat));
            for b in &self.after {
                out.extend_from_slice(b);
            }
            out
        }

        /// Pushes `value` in `size` bytes.
        fn sized(out: &mut Vec<u8>, value: u64, size: u8) {
            match size {
                0 => {}
                4 => out.extend_from_slice(&u32::try_from(value).unwrap().to_be_bytes()),
                _ => out.extend_from_slice(&value.to_be_bytes()),
            }
        }

        /// The `meta` box, with item data in `mdat` from `mdat_data` on.
        fn meta(&self, mdat_data: u64) -> Vec<u8> {
            let mut hdlr = 0u32.to_be_bytes().to_vec();
            hdlr.extend_from_slice(b"pict");
            hdlr.extend_from_slice(&[0; 13]);
            let mut body = full(b"hdlr", 0, 0, &hdlr);
            body.extend(full(
                b"pitm",
                0,
                0,
                &u16::try_from(self.primary).unwrap().to_be_bytes(),
            ));
            let mut iinf = u16::try_from(self.items.len())
                .unwrap()
                .to_be_bytes()
                .to_vec();
            for item in &self.items {
                let mut infe = u16::try_from(item.id).unwrap().to_be_bytes().to_vec();
                infe.extend_from_slice(&[0, 0]);
                infe.extend_from_slice(&item.kind);
                infe.push(0);
                if &item.kind == b"mime" {
                    infe.extend_from_slice(item.content_type);
                    infe.push(0);
                    if !item.content_encoding.is_empty() {
                        infe.extend_from_slice(item.content_encoding);
                        infe.push(0);
                    }
                }
                iinf.extend(full(b"infe", 2, 0, &infe));
            }
            body.extend(full(b"iinf", 0, 0, &iinf));
            let mut iloc = alloc::vec![
                (self.offset_size << 4) | self.length_size,
                self.base_offset_size << 4,
            ];
            iloc.extend_from_slice(&u16::try_from(self.items.len()).unwrap().to_be_bytes());
            let (mut in_mdat, mut in_idat) = (mdat_data, 0u64);
            let mut idat = Vec::new();
            for item in &self.items {
                iloc.extend_from_slice(&u16::try_from(item.id).unwrap().to_be_bytes());
                if self.iloc_version >= 1 {
                    iloc.extend_from_slice(&item.method.to_be_bytes());
                }
                iloc.extend_from_slice(&[0, 0]);
                let at = if item.method == 1 {
                    &mut in_idat
                } else {
                    &mut in_mdat
                };
                let base = if self.base_offset_size > 0 { *at } else { 0 };
                Self::sized(&mut iloc, base, self.base_offset_size);
                iloc.extend_from_slice(&u16::try_from(item.extents).unwrap().to_be_bytes());
                let step = item.data.len().div_ceil(item.extents);
                for chunk in item.data.chunks(step.max(1)) {
                    Self::sized(&mut iloc, *at - base, self.offset_size);
                    Self::sized(&mut iloc, chunk.len() as u64, self.length_size);
                    *at += chunk.len() as u64;
                }
                if item.method == 1 {
                    idat.extend_from_slice(&item.data);
                }
            }
            body.extend(full(b"iloc", self.iloc_version, 0, &iloc));
            if !self.refs.is_empty() {
                let mut iref = Vec::new();
                for (kind, from, to) in &self.refs {
                    let mut r = u16::try_from(*from).unwrap().to_be_bytes().to_vec();
                    r.extend_from_slice(&u16::try_from(to.len()).unwrap().to_be_bytes());
                    for id in to {
                        r.extend_from_slice(&u16::try_from(*id).unwrap().to_be_bytes());
                    }
                    iref.extend(bx(kind, &r));
                }
                body.extend(full(b"iref", 0, 0, &iref));
            }
            if !idat.is_empty() {
                body.extend(bx(b"idat", &idat));
            }
            if !self.properties.is_empty() {
                let mut ipma = u32::try_from(self.associations.len())
                    .unwrap()
                    .to_be_bytes()
                    .to_vec();
                for (item, associations) in &self.associations {
                    ipma.extend_from_slice(&u16::try_from(*item).unwrap().to_be_bytes());
                    ipma.push(u8::try_from(associations.len()).unwrap());
                    ipma.extend_from_slice(associations);
                }
                let mut iprp = bx(b"ipco", &self.properties.concat());
                iprp.extend(full(b"ipma", 0, 0, &ipma));
                body.extend(bx(b"iprp", &iprp));
            }
            full(b"meta", 0, 0, &body)
        }
    }
}
