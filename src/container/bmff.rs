//! ISOBMFF boxes (ISO/IEC 14496-12), as JPEG XL, HEIF and Canon CR3 use
//! them.
//! Only box headers are read here; the format decides what to do with the
//! payloads.

use alloc::vec::Vec;
use core::ops::Range;

use super::Input;
use crate::container::InputExt;
use crate::error::{Error, Result};

/// Most boxes walked in one container level. Each box is at least 8 bytes,
/// so this only bounds the header list for a hostile file of tiny boxes.
const MAX_BOXES: usize = 1 << 16;

/// A box as byte offsets: `start..end` covers the header and payload,
/// `data` the payload alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BmffBox {
    pub(super) kind: [u8; 4],
    pub(super) start: u64,
    pub(super) data: Range<u64>,
    pub(super) end: u64,
}

impl BmffBox {
    /// The payload length.
    #[cfg(any(feature = "jxl", feature = "heif"))]
    pub(super) const fn len(&self) -> u64 {
        self.data.end.saturating_sub(self.data.start)
    }
}

/// A walk of the boxes in a range of an [`Input`], one at a time, so a
/// format reads only the headers it needs and holds none it does not.
///
/// Size 1 means a 64-bit size follows the type; size 0 means the box runs
/// to the end of the range. A `uuid` box's 16-byte extended type is part of
/// its header. The walk stops at the first box that is malformed or runs
/// past the range, and [`Boxes::broken`] then says where. A box whose
/// header is whole but which runs past the range is still given, last, cut
/// at the end of the range, for a lenient reader to read as far as it goes;
/// a strict one refuses the file on the offset.
pub(super) struct Boxes {
    /// Where the next box starts.
    at: u64,
    /// Where the range ends.
    end: u64,
    /// How many boxes were given.
    count: usize,
    /// Where the walk stopped at a broken box, if it did.
    broken: Option<u64>,
}

impl Boxes {
    /// A walk of the boxes in `range`.
    pub(super) const fn new(range: Range<u64>) -> Self {
        Self {
            at: range.start,
            end: range.end,
            count: 0,
            broken: None,
        }
    }

    /// Where the walk stopped at a box that is malformed or runs past the
    /// range, once it has.
    pub(super) const fn broken(&self) -> Option<u64> {
        self.broken
    }

    /// The next box of `input`, or `None` once the walk is over.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] past [`MAX_BOXES`] boxes, and any error reading
    /// `input`.
    pub(super) fn next(&mut self, input: &mut (impl Input + ?Sized)) -> Result<Option<BmffBox>> {
        if self.at >= self.end {
            return Ok(None);
        }
        let at = self.at;
        if self.count >= MAX_BOXES {
            return Err(Error::Malformed {
                offset: at,
                reason: "too many ISOBMFF boxes",
            });
        }
        let Some(header) = Self::header(input, at, self.end)? else {
            self.stop(at);
            return Ok(None);
        };
        let (kind, size, header) = header;
        self.count = self.count.saturating_add(1);
        let end = at.saturating_add(size);
        if end > self.end {
            self.stop(at);
            let data = at.saturating_add(header).min(self.end)..self.end;
            return Ok(Some(BmffBox {
                kind,
                start: at,
                data,
                end: self.end,
            }));
        }
        self.at = end;
        Ok(Some(BmffBox {
            kind,
            start: at,
            data: at.saturating_add(header)..end,
            end,
        }))
    }

    /// The first box of kind `kind` in what is left of the walk.
    #[cfg(any(feature = "heif", feature = "cr3"))]
    pub(super) fn find(
        &mut self,
        input: &mut (impl Input + ?Sized),
        kind: &[u8; 4],
    ) -> Result<Option<BmffBox>> {
        while let Some(b) = self.next(input)? {
            if &b.kind == kind {
                return Ok(Some(b));
            }
        }
        Ok(None)
    }

    /// Every box left in the walk, and where it stopped at a broken one, if
    /// it did: for a format that must see them all to plan a rewrite.
    pub(super) fn collect(
        mut self,
        input: &mut (impl Input + ?Sized),
    ) -> Result<(Vec<BmffBox>, Option<u64>)> {
        let mut boxes = Vec::new();
        while let Some(b) = self.next(input)? {
            boxes.push(b);
        }
        Ok((boxes, self.broken))
    }

    /// Ends the walk at the broken box at `at`.
    const fn stop(&mut self, at: u64) {
        self.at = self.end;
        self.broken = Some(at);
    }

    /// The type, size and header length of the box at `at`, in a range
    /// ending at `end`, or `None` if its header is cut or its size smaller
    /// than its header.
    fn header(
        input: &mut (impl Input + ?Sized),
        at: u64,
        end: u64,
    ) -> Result<Option<([u8; 4], u64, u64)>> {
        let Some([s0, s1, s2, s3, k0, k1, k2, k3]) = input.array::<8>(at)? else {
            return Ok(None);
        };
        let kind = [k0, k1, k2, k3];
        let (size, mut header) = match u32::from_be_bytes([s0, s1, s2, s3]) {
            0 => (end.saturating_sub(at), 8u64),
            1 => match input.array::<8>(at.saturating_add(8))? {
                Some(large) => (u64::from_be_bytes(large), 16),
                None => return Ok(None),
            },
            size => (u64::from(size), 8),
        };
        if &kind == b"uuid" {
            header = header.saturating_add(16);
        }
        Ok((size >= header).then_some((kind, size, header)))
    }
}

#[cfg(any(feature = "jxl", feature = "heif"))]
/// Box helpers over any [`Input`], shared by the formats built on ISOBMFF:
/// not meant to be overridden.
pub(super) trait BmffInput: Input {
    /// The TIFF block inside an `Exif` item or box payload: a u32 BE offset,
    /// then that many bytes to skip (usually nothing, sometimes `Exif\0\0`),
    /// then the TIFF header. Returns the TIFF block's range, or `None` if the
    /// offset points past the payload.
    fn exif_tiff(&mut self, payload: Range<u64>) -> Result<Option<Range<u64>>> {
        let Some(offset) = self.array::<4>(payload.start)? else {
            return Ok(None);
        };
        let start = payload
            .start
            .saturating_add(4)
            .saturating_add(u64::from(u32::from_be_bytes(offset)));
        Ok(
            (start <= payload.end && payload.end.saturating_sub(payload.start) >= 4)
                .then_some(start..payload.end),
        )
    }
}

#[cfg(any(feature = "jxl", feature = "heif"))]
impl<I: Input + ?Sized> BmffInput for I {}

/// The TIFF block of an `Exif` box or item payload held in memory (decoded
/// or joined): a u32 offset, then the TIFF block.
///
/// # Errors
///
/// [`Error::Malformed`] if the offset points past the payload.
#[cfg(any(feature = "jxl", feature = "heif"))]
pub(super) fn tiff_of_payload(mut out: Vec<u8>) -> Result<Vec<u8>> {
    let len = u64::try_from(out.len()).unwrap_or(u64::MAX);
    let tiff = super::Slice(&out)
        .exif_tiff(0..len)?
        .ok_or(Error::malformed(0, "Exif TIFF header offset out of bounds"))?;
    let skip = usize::try_from(tiff.start).map_or(out.len(), |n| n.min(out.len()));
    out.drain(..skip);
    Ok(out)
}

#[cfg(any(feature = "jxl", feature = "heif"))]
/// Encodes a box header for a payload of `len` bytes, with a 64-bit size
/// when it does not fit 32 bits.
pub(super) fn header(kind: [u8; 4], len: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    match u32::try_from(len.saturating_add(8)) {
        Ok(size) if size > 1 => {
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(&kind);
        }
        _ => {
            out.extend_from_slice(&1u32.to_be_bytes());
            out.extend_from_slice(&kind);
            out.extend_from_slice(&len.saturating_add(16).to_be_bytes());
        }
    }
    out
}

#[cfg(all(test, any(feature = "jxl", feature = "heif")))]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::container::Slice;

    fn bmff(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = header(*kind, payload.len() as u64);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn walks_boxes_of_every_size_form() {
        let mut data = bmff(b"ftyp", b"jxl \0\0\0\0");
        // 64-bit size.
        data.extend_from_slice(&1u32.to_be_bytes());
        data.extend_from_slice(b"Exif");
        data.extend_from_slice(&20u64.to_be_bytes());
        data.extend_from_slice(&[1, 2, 3, 4]);
        // uuid with its extended type, then a box running to the end.
        data.extend(bmff(b"uuid", &[9; 18]));
        data.extend_from_slice(&0u32.to_be_bytes());
        data.extend_from_slice(b"jxlc");
        data.extend_from_slice(b"codestream");
        let len = data.len() as u64;
        let (found, broken) = Boxes::new(0..len).collect(&mut Slice(&data)).unwrap();
        assert_eq!(broken, None);
        let kinds: Vec<_> = found.iter().map(|b| &b.kind).collect();
        assert_eq!(kinds, [b"ftyp", b"Exif", b"uuid", b"jxlc"]);
        let payload = |b: &BmffBox| &data[b.data.start as usize..b.data.end as usize];
        assert_eq!(payload(&found[1]), &[1, 2, 3, 4]);
        assert_eq!(payload(&found[2]), &[9, 9]);
        assert_eq!(payload(&found[3]), b"codestream");
    }

    #[test]
    fn stops_at_a_broken_box() {
        let mut data = bmff(b"ftyp", b"jxl ");
        let good = data.len() as u64;
        data.extend_from_slice(&100u32.to_be_bytes());
        data.extend_from_slice(b"Exif\0\0");
        let (found, broken) = Boxes::new(0..data.len() as u64)
            .collect(&mut Slice(&data))
            .unwrap();
        assert_eq!(broken, Some(good));
        // The cut box is listed, its payload as far as the range goes.
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].kind, *b"Exif");
        assert_eq!(found[1].data, good + 8..data.len() as u64);
        assert_eq!(found[1].end, data.len() as u64);
        // A size smaller than the header.
        let data = [0, 0, 0, 4, b'b', b'a', b'd', b'!'];
        assert_eq!(
            Boxes::new(0..8).collect(&mut Slice(&data)).unwrap().1,
            Some(0)
        );
    }

    #[test]
    fn exif_payload_offset() {
        let mut payload = 6u32.to_be_bytes().to_vec();
        payload.extend_from_slice(b"Exif\0\0II*\0");
        let data = bmff(b"Exif", &payload);
        let (found, _) = Boxes::new(0..data.len() as u64)
            .collect(&mut Slice(&data))
            .unwrap();
        let tiff = Slice(&data)
            .exif_tiff(found[0].data.clone())
            .unwrap()
            .unwrap();
        assert_eq!(&data[tiff.start as usize..tiff.end as usize], b"II*\0");
        let bad = bmff(b"Exif", &[0, 0, 1, 0, 1, 2]);
        let (found, _) = Boxes::new(0..bad.len() as u64)
            .collect(&mut Slice(&bad))
            .unwrap();
        assert_eq!(Slice(&bad).exif_tiff(found[0].data.clone()).unwrap(), None);
    }

    #[test]
    fn large_payloads_get_64_bit_headers() {
        assert_eq!(
            header(*b"Exif", 4),
            vec![0, 0, 0, 12, b'E', b'x', b'i', b'f']
        );
        let big = header(*b"jxlc", u64::from(u32::MAX));
        assert_eq!(&big[..8], &[0, 0, 0, 1, b'j', b'x', b'l', b'c']);
        assert_eq!(
            u64::from_be_bytes(big[8..].try_into().unwrap()),
            u64::from(u32::MAX) + 16
        );
    }
}
