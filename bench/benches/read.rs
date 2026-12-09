//! Parse a file in memory into each library's model.
//!
//! exifkit also runs with `ImageDataScan::Always`, which reads a JPEG's
//! whole image data to report any Exif block after it; by default it reads
//! the image data only when there is no Exif before it.

use std::io::Cursor;

use bench::{compare, samples};
use criterion::{Criterion, criterion_group, criterion_main};
use exifkit::{ExifReader, ImageDataScan};
use little_exif::filetype::FileExtension;
use little_exif::metadata::Metadata;

fn read(c: &mut Criterion) {
    let mut group = c.benchmark_group("read");
    let always = ExifReader::new().scan_image_data(ImageDataScan::Always);
    for sample in &samples() {
        compare(&mut group, "exifkit", sample, |s| {
            ExifReader::new().read(&s.data)
        });
        if sample.kind == FileExtension::JPEG {
            compare(&mut group, "exifkit-always", sample, |s| {
                always.read(&s.data)
            });
        }
        compare(&mut group, "kamadak-exif", sample, |s| {
            exif::Reader::new().read_from_container(&mut Cursor::new(&s.data))
        });
        compare(&mut group, "little_exif", sample, |s| {
            Metadata::new_from_vec(&s.data, s.kind)
        });
    }
    group.finish();
}

criterion_group!(benches, read);
criterion_main!(benches);
