//! Remove the Exif data from a file in memory.
//!
//! little_exif's `clear_metadata` removes its other metadata too. exifkit
//! refuses to remove a TIFF file's Exif, which is the file's structure.

use bench::{compare, samples};
use criterion::{Criterion, criterion_group, criterion_main};
use little_exif::metadata::Metadata;

fn remove(c: &mut Criterion) {
    let mut group = c.benchmark_group("remove");
    for sample in &samples() {
        compare(&mut group, "exifkit", sample, |s| {
            exifkit::container::remove_exif(&s.data)
        });
        compare(&mut group, "little_exif", sample, |s| {
            let mut out = s.data.clone();
            Metadata::clear_metadata(&mut out, s.kind).map(|()| out)
        });
    }
    group.finish();
}

criterion_group!(benches, remove);
criterion_main!(benches);
