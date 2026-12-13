//! Writing any readable Exif block (bare, or a file's) must succeed or fail
//! cleanly, produce a block that reads back with every writable entry
//! intact, and be stable: writing what was read back gives the same bytes
//! again.

#![no_main]

use exifkit::tag::Tag;
use exifkit::value::Value;
use exifkit::{ExifReader, ExifWriter, MakerNotePolicy};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // The block itself: the source must be the TIFF structure the model was
    // read from, without a file around it or JPEG's `Exif\0\0`.
    let Ok(Some(block)) = exifkit::container::exif(data) else {
        return;
    };
    let data = &*block;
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
        let (back, _) = ExifReader::new()
            .read(&bytes)
            .expect("writer output must be a valid block");

        // Every writable entry survives with its value, in its IFD. With a
        // source, data references that dangled in it are dropped on purpose.
        for ifd in exif.ifds() {
            for entry in ifd.entries() {
                let data_ref = entry
                    .tag()
                    .info()
                    .is_some_and(|i| i.role().is_data_reference());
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

        if with_source {
            // Image data the output references by offset sits there, as in
            // the source: strips and tiles are copied to their offsets.
            for ifd in back.ifds() {
                for (offsets, counts) in [
                    (Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS),
                    (Tag::TILE_OFFSETS, Tag::TILE_BYTE_COUNTS),
                ] {
                    let (Some(offsets), Some(counts)) =
                        (numbers(ifd.entry(offsets)), numbers(ifd.entry(counts)))
                    else {
                        continue;
                    };
                    for (offset, count) in offsets.into_iter().zip(counts) {
                        let range =
                            offset as usize..(offset as usize).saturating_add(count as usize);
                        if let Some(original) = data.get(range.clone()) {
                            assert_eq!(bytes.get(range), Some(original), "image data moved");
                        }
                    }
                }
            }
            // Stable: written again against its own output, it is unchanged.
            assert_eq!(
                ExifWriter::new().source(&bytes).encode(&back).ok(),
                Some(bytes)
            );
        } else {
            // Stable: writing it again changes nothing.
            assert_eq!(options.encode(&back).ok(), Some(bytes));
        }
    }
});

/// The values of a SHORT or LONG entry, as `u32`s.
fn numbers(entry: Option<&exifkit::ifd::Entry>) -> Option<Vec<u32>> {
    match entry?.value() {
        Value::Short(values) => Some(values.iter().map(|&v| u32::from(v)).collect()),
        Value::Long(values) => Some(values.to_vec()),
        _ => None,
    }
}
