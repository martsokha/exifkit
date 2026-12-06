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
        assert!(before == after, "bytes outside the Exif data changed");
    }
});
