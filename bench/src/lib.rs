//! What the benchmarks in `benches/` share: the samples, and a helper that
//! runs a library on a sample only if it handles it. See `README.md`.

use std::fmt::Debug;
use std::hint::black_box;
use std::path::{Path, PathBuf};

use criterion::measurement::WallTime;
use criterion::{BenchmarkGroup, BenchmarkId};
use exifkit::{ExifReader, ExifWriter};
use little_exif::filetype::FileExtension;

/// A file to run the libraries on.
pub struct Sample {
    /// What it is called in the results.
    pub name: String,
    /// The file.
    pub data: Vec<u8>,
    /// Its format, as little_exif needs it named.
    pub kind: FileExtension,
}

/// Camera files from the corpus: JPEGs with small, medium and large Exif
/// blocks (each with a MakerNote), TIFF and raw files, and JPEG XL.
const FILES: [(&str, FileExtension); 7] = [
    (
        "exif-py/tests/resources/jpg/Canon_PowerShot_S40.jpg",
        FileExtension::JPEG,
    ),
    (DONOR, FileExtension::JPEG),
    (
        "exif-py/tests/resources/jpg/hdr/canon_hdr_NO.jpg",
        FileExtension::JPEG,
    ),
    ("exiftool/t/images/ExifTool.tif", FileExtension::TIFF),
    (
        "exif-py/tests/resources/raw/nikon_z_9_high_efficiency_compressed_dx_cropped_max_overexposed.dng",
        FileExtension::TIFF,
    ),
    (
        "exif-py/tests/resources/raw/sony_alpha_a7iii_raw_image.ARW",
        FileExtension::TIFF,
    ),
    (
        "exif-py/tests/resources/jxl/test_0001.jxl",
        FileExtension::JXL,
    ),
];

/// The camera JPEG whose metadata the built PNG and WebP samples carry.
const DONOR: &str = "exif-py/tests/resources/jpg/gps/DSCN0038.jpg";

/// Small PNG and WebP files that get the donor's metadata, so each format
/// is measured on the same camera Exif rather than on a tag or two.
const CARRIERS: [(&str, &str, FileExtension); 2] = [
    (
        "little_exif/issue_tests/resources/issue_000052/test2.png",
        "DSCN0038.png",
        FileExtension::PNG {
            as_zTXt_chunk: false,
        },
    ),
    (
        "little_exif/tests/read_sample.webp",
        "DSCN0038.webp",
        FileExtension::WEBP,
    ),
];

fn corpus(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/external")
        .join(file)
}

/// The samples: the corpus files, then the PNG and WebP carriers with the
/// donor's metadata merged in (all but its MakerNote and thumbnail, which
/// `Exif::merge` leaves out).
///
/// # Panics
///
/// If the corpus is missing: run `cargo xtask fixtures` first.
#[must_use]
pub fn samples() -> Vec<Sample> {
    let read = |file: &str| {
        std::fs::read(corpus(file))
            .unwrap_or_else(|err| panic!("{file}: {err}; run `cargo xtask fixtures` first"))
    };
    let mut samples: Vec<_> = FILES
        .iter()
        .map(|&(file, kind)| Sample {
            name: Path::new(file)
                .file_name()
                .map_or_else(|| file.to_owned(), |n| n.to_string_lossy().into_owned()),
            data: read(file),
            kind,
        })
        .collect();
    let (donor, _) = ExifReader::new()
        .read(&read(DONOR))
        .expect("the donor reads");
    for (file, name, kind) in CARRIERS {
        let carrier = read(file);
        let (mut exif, _) = ExifReader::new().read(&carrier).expect("the carrier reads");
        exif.merge(&donor, |_, _| true);
        let data = ExifWriter::new()
            .write(&exif, &carrier)
            .expect("the carrier takes the donor's metadata");
        samples.push(Sample {
            name: name.to_owned(),
            data,
            kind,
        });
    }
    samples
}

/// Benchmarks `run` on `sample` as `library`, if a first run succeeds; if
/// not, the library is left out of that sample's comparison, with a note
/// on stderr.
pub fn compare<T, E: Debug>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    library: &str,
    sample: &Sample,
    run: impl Fn(&Sample) -> Result<T, E>,
) {
    if let Err(err) = run(sample) {
        skip(library, sample, &err);
        return;
    }
    let id = BenchmarkId::new(library, &sample.name);
    group.bench_with_input(id, sample, |b, sample| b.iter(|| run(black_box(sample))));
}

/// What a benchmark needs before it runs `library` on `sample` (a model
/// read in advance): `None`, with a note on stderr as [`compare`] gives,
/// if it could not be made.
pub fn prepare<T, E: Debug>(library: &str, sample: &Sample, made: Result<T, E>) -> Option<T> {
    made.map_err(|err| skip(library, sample, &err)).ok()
}

/// Notes on stderr that `library` is left out of `sample`'s comparison,
/// and why.
fn skip(library: &str, sample: &Sample, err: &impl Debug) {
    eprintln!("{library} skips {}: {err:?}", sample.name);
}
