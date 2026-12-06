//! Writing Exif back into any readable file must succeed or fail cleanly,
//! give the same bytes in memory and streamed,
//! keep every writable entry, and leave every byte outside the Exif data
//! unchanged: stripping Exif from the rewrite equals stripping it from the
//! original.

#![no_main]

use exifkit::tag::Role;
use exifkit::{ExifReader, ExifWriter};
use exifkit::Exif;
use exifkit::value::Value;
use exifkit::container::remove_exif;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok((exif, _)) = ExifReader::new().read(data) else {
        return;
    };
    let Ok(out) = ExifWriter::new().write(&exif, data) else {
        return;
    };
    let mut streamed = Vec::new();
    ExifWriter::new().write_stream(&exif, std::io::Cursor::new(data), &mut streamed)
        .expect("write_stream must succeed where write does");
    assert!(streamed == out, "write_stream and write disagree");
    let (back, _) = ExifReader::new().read(&out).expect("a written file must read back");
    for ifd in exif.ifds() {
        for entry in ifd.entries() {
            let data_ref = entry
                .tag()
                .info()
                .is_some_and(|i| matches!(i.role, Role::DataOffset | Role::DataLength));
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
            (Some(before), Some(mut after)) => {
                let had_vp8x = before.iter().any(|(fourcc, _)| *fourcc == b"VP8X");
                if !had_vp8x {
                    after.retain(|(fourcc, _)| *fourcc != b"VP8X");
                }
                assert!(before == after, "chunks outside the Exif data changed");
            }
            _ => assert!(before == after, "bytes outside the Exif data changed"),
        }
    }
});

/// A WebP file's chunks, as fourcc and body. `None` if `data` is not a
/// well-formed WebP file.
fn webp_chunks(data: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    if data.get(..4)? != b"RIFF" || data.get(8..12)? != b"WEBP" {
        return None;
    }
    let mut chunks = Vec::new();
    let mut at = 12usize;
    while at < data.len() {
        let fourcc = data.get(at..at + 4)?;
        let size = u32::from_le_bytes(data.get(at + 4..at + 8)?.try_into().ok()?) as usize;
        let body = data.get(at + 8..(at + 8).checked_add(size)?)?;
        chunks.push((fourcc, body));
        at = at + 8 + size + (size & 1);
    }
    Some(chunks)
}
