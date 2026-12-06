//! Writing any readable TIFF block must succeed or fail cleanly, produce a
//! block that reads back with every writable entry intact, and be stable:
//! writing what was read back gives the same bytes again.

#![no_main]

use exifkit::tag::Role;
use exifkit::ExifReader;
use exifkit::Exif;
use exifkit::value::Value;
use exifkit::{MakerNotePolicy, ExifWriter};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok((exif, _)) = ExifReader::new().read(data) else {
        return;
    };
    // Each encoder, and whether it writes against the source block.
    let options = [
        (ExifWriter::new(), false),
        (ExifWriter::new().source(data), true),
        (ExifWriter::new().maker_note(MakerNotePolicy::Move), false),
    ];
    for (options, with_source) in options {
        let Ok(bytes) = options.encode(&exif) else {
            continue;
        };
        assert_eq!(options.encoded_len(&exif).ok(), Some(bytes.len()));
        let (back, _) = ExifReader::new().read(&bytes).expect("writer output must be a valid block");

        // Every writable entry survives with its value, in its IFD. With a
        // source, data references that dangled in it are dropped on purpose.
        for ifd in exif.ifds() {
            for entry in ifd.entries() {
                let data_ref = entry
                    .tag()
                    .info()
                    .is_some_and(|i| matches!(i.role, Role::DataOffset | Role::DataLength));
                if matches!(entry.value(), Value::Unknown { .. }) || (data_ref && with_source) {
                    continue;
                }
                let found = back.ifd(ifd.kind()).and_then(|i| i.entry(entry.tag()));
                assert_eq!(found, Some(entry), "{:?} {}", ifd.kind(), entry.tag());
            }
        }
        if exif.thumbnail().is_some() {
            assert_eq!(back.thumbnail(), exif.thumbnail());
        }

        // Stable: writing it again changes nothing.
        if !with_source {
            assert_eq!(options.encode(&back).ok(), Some(bytes));
        }
    }
});
