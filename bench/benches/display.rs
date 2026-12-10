//! Format every entry of a model already read, with its value for people
//! to read: units, and enumerated values described. little_exif has no
//! display of its own, so it is left out.

use std::fmt::Write as _;
use std::io::Cursor;

use bench::{compare, prepare, samples};
use criterion::{Criterion, criterion_group, criterion_main};
use exifkit::ExifReader;

fn display(c: &mut Criterion) {
    let mut group = c.benchmark_group("display");
    for sample in &samples() {
        if let Some((exif, _)) = prepare("exifkit", sample, ExifReader::new().read(&sample.data)) {
            compare(&mut group, "exifkit", sample, |_| {
                let mut out = String::new();
                for (_, entry) in exif.entries() {
                    writeln!(out, "{entry}")?;
                }
                Ok::<_, std::fmt::Error>(out)
            });
        }
        let read = exif::Reader::new().read_from_container(&mut Cursor::new(&sample.data));
        if let Some(exif) = prepare("kamadak-exif", sample, read) {
            compare(&mut group, "kamadak-exif", sample, |_| {
                let mut out = String::new();
                for field in exif.fields() {
                    let value = field.display_value().with_unit(&exif);
                    writeln!(out, "{}: {value}", field.tag)?;
                }
                Ok::<_, std::fmt::Error>(out)
            });
        }
    }
    group.finish();
}

criterion_group!(benches, display);
criterion_main!(benches);
