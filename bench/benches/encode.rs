//! Encode a model already read into a bare Exif block, from scratch: with
//! no source block to diff against, as kamadak-exif's writer works. Each
//! library encodes its own model of the same file.
//!
//! exifkit needs the source block for a file whose image data the block
//! references (TIFF and raw files), so it skips those here; little_exif
//! has no bare-block writer.

use std::io::Cursor;

use bench::{compare, prepare, samples};
use criterion::{Criterion, criterion_group, criterion_main};
use exifkit::{ExifReader, ExifWriter};

fn encode(c: &mut Criterion) {
    let mut group = c.benchmark_group("encode");
    for sample in &samples() {
        if let Some((exif, _)) = prepare("exifkit", sample, ExifReader::new().read(&sample.data)) {
            compare(&mut group, "exifkit", sample, |_| {
                ExifWriter::new().encode(&exif)
            });
        }
        let read = exif::Reader::new().read_from_container(&mut Cursor::new(&sample.data));
        if let Some(exif) = prepare("kamadak-exif", sample, read) {
            compare(&mut group, "kamadak-exif", sample, |_| {
                let mut writer = exif::experimental::Writer::new();
                for field in exif.fields() {
                    writer.push_field(field);
                }
                let mut out = Cursor::new(Vec::new());
                writer.write(&mut out, exif.little_endian()).map(|()| out)
            });
        }
    }
    group.finish();
}

criterion_group!(benches, encode);
criterion_main!(benches);
