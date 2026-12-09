//! Read a file, set `Artist`, and write the whole file back to memory.
//!
//! kamadak-exif writes only bare TIFF blocks, not files, so it is left out.

use bench::{compare, samples};
use criterion::{Criterion, criterion_group, criterion_main};
use exifkit::tag::Tag;
use exifkit::{ExifReader, ExifWriter};
use little_exif::exif_tag::ExifTag;
use little_exif::metadata::Metadata;

fn edit(c: &mut Criterion) {
    let mut group = c.benchmark_group("edit");
    for sample in &samples() {
        compare(&mut group, "exifkit", sample, |s| {
            let (mut exif, _) = ExifReader::new().read(&s.data)?;
            exif.set(Tag::ARTIST, "Jane Doe")?;
            ExifWriter::new().write(&exif, &s.data)
        });
        compare(&mut group, "little_exif", sample, |s| {
            let mut metadata = Metadata::new_from_vec(&s.data, s.kind)?;
            metadata.set_tag(ExifTag::Artist("Jane Doe".to_owned()));
            let mut out = s.data.clone();
            metadata.write_to_vec(&mut out, s.kind).map(|()| out)
        });
    }
    group.finish();
}

criterion_group!(benches, edit);
criterion_main!(benches);
