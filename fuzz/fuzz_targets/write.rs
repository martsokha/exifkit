//! Writing Exif back into any readable file must succeed or fail cleanly,
//! give the same bytes in memory and streamed,
//! keep every writable entry, and leave every byte outside the Exif data
//! unchanged: stripping Exif from the rewrite equals stripping it from the
//! original.

#![no_main]

use exifkit::container::remove_exif;
use exifkit::value::Value;
use exifkit::{ExifReader, ExifWriter};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok((exif, _)) = ExifReader::new().read(data) else {
        return;
    };
    let Ok(out) = ExifWriter::new().write(&exif, data) else {
        return;
    };
    let mut streamed = Vec::new();
    ExifWriter::new()
        .write_stream(&exif, std::io::Cursor::new(data), &mut streamed)
        .expect("write_stream must succeed where write does");
    assert!(streamed == out, "write_stream and write disagree");
    let (back, _) = ExifReader::new()
        .read(&out)
        .expect("a written file must read back");
    for ifd in exif.ifds() {
        for entry in ifd.entries() {
            let data_ref = entry
                .tag()
                .info()
                .is_some_and(|i| i.role().is_data_reference());
            if matches!(entry.value(), Value::Unknown { .. }) || data_ref {
                continue;
            }
            let found = back.ifd(ifd.kind()).and_then(|i| i.entry(entry.tag()));
            assert_eq!(found, Some(entry), "{:?} {}", ifd.kind(), entry.tag());
        }
    }
    if let (Ok(before), Ok(after)) = (remove_exif(data), remove_exif(&out)) {
        // A simple WebP file gains a `VP8X` chunk, which removing Exif keeps
        // (the RIFF size grows with it). Only that generated chunk is left
        // out: an existing `VP8X` chunk and every other chunk must match.
        match (webp_chunks(&before), webp_chunks(&after)) {
            (Some((before, trailer)), Some((mut after, kept))) => {
                // Bytes after the RIFF payload are kept as they are.
                assert!(trailer == kept, "bytes after the RIFF payload changed");
                let had_vp8x = before.iter().any(|chunk| chunk.fourcc == b"VP8X");
                if !had_vp8x {
                    after.retain(|chunk| chunk.fourcc != b"VP8X");
                }
                assert!(
                    before.len() == after.len()
                        && before.iter().zip(&after).all(|(b, a)| a.keeps(b)),
                    "chunks outside the Exif data changed"
                );
            }
            _ => assert!(before == after, "bytes outside the Exif data changed"),
        }
    }
});

/// A WebP chunk: its fourcc, its body, and the padding byte an odd-sized
/// body is followed by, or `None` if the file ends without it.
struct Chunk<'a> {
    fourcc: &'a [u8],
    body: &'a [u8],
    padding: Option<u8>,
}

impl Chunk<'_> {
    /// Whether this chunk, after a write, keeps `before`: the same fourcc
    /// and body, and the same padding byte. The writer may add a padding
    /// byte the original lacked (a repair), but never drop or change one.
    fn keeps(&self, before: &Chunk<'_>) -> bool {
        self.fourcc == before.fourcc
            && self.body == before.body
            && match (before.padding, self.padding) {
                (Some(was), Some(now)) => was == now,
                (Some(_), None) => false,
                (None, _) => true,
            }
    }
}

/// A WebP file's chunks, up to the end the RIFF header declares, and the
/// bytes after it. `None` if `data` is not a well-formed WebP file; only
/// the last chunk may lack its padding byte, where the payload ends.
fn webp_chunks(data: &[u8]) -> Option<(Vec<Chunk<'_>>, &[u8])> {
    if data.get(..4)? != b"RIFF" || data.get(8..12)? != b"WEBP" {
        return None;
    }
    let riff = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    let riff_end = usize::try_from(riff).ok()?.checked_add(8)?.min(data.len());
    let payload = data.get(..riff_end)?;
    let mut chunks = Vec::new();
    let mut at = 12usize;
    while at < payload.len() {
        let fourcc = payload.get(at..at.checked_add(4)?)?;
        let size = u32::from_le_bytes(payload.get(at + 4..at.checked_add(8)?)?.try_into().ok()?);
        let size = usize::try_from(size).ok()?;
        let end = at.checked_add(8)?.checked_add(size)?;
        let body = payload.get(at + 8..end)?;
        let padding = if size & 1 == 1 {
            match payload.get(end) {
                Some(&byte) => Some(byte),
                None if end == payload.len() => None,
                None => return None,
            }
        } else {
            None
        };
        chunks.push(Chunk {
            fourcc,
            body,
            padding,
        });
        at = end + usize::from(padding.is_some());
    }
    Some((chunks, data.get(riff_end..)?))
}
