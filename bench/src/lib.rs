//! What the benchmarks in `benches/` share: the samples, and every
//! operation each library runs on them. The timing benches and `footprint`
//! run the same operations. See `README.md`.

use std::fmt::{Debug, Write as _};
use std::hint::black_box;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use criterion::{BenchmarkId, Criterion};
use exifkit::container::Format;
use exifkit::{ExifReader, ExifWriter, ImageDataScan, Strip, tag};
use little_exif::exif_tag::ExifTag;
use little_exif::filetype::FileExtension;
use little_exif::metadata::Metadata;

/// A file to run the libraries on.
pub struct Sample {
    /// What it is called in the results.
    pub name: String,
    /// The file.
    pub data: Vec<u8>,
    /// Its format.
    pub format: Format,
    /// Its format as little_exif names it, if little_exif handles it.
    pub little_exif: Option<FileExtension>,
}

/// Camera files from the corpus: JPEGs with small, medium and large Exif
/// blocks (each with a MakerNote) and a phone's 2 MB photo, TIFF and raw
/// files, HEIF, AVIF, Canon CR3 and JPEG XL.
const FILES: [(&str, Option<FileExtension>); 12] = [
    (
        "exif-py/tests/resources/jpg/Canon_PowerShot_S40.jpg",
        Some(FileExtension::JPEG),
    ),
    (DONOR, Some(FileExtension::JPEG)),
    (
        "exif-py/tests/resources/jpg/hdr/canon_hdr_NO.jpg",
        Some(FileExtension::JPEG),
    ),
    (
        "exif-py/tests/resources/jpg/mobile/HMD_Nokia_8.3_5G.jpg",
        Some(FileExtension::JPEG),
    ),
    ("exiftool/t/images/ExifTool.tif", Some(FileExtension::TIFF)),
    (
        "exif-py/tests/resources/raw/nikon_z_9_high_efficiency_compressed_dx_cropped_max_overexposed.dng",
        Some(FileExtension::TIFF),
    ),
    (
        "exif-py/tests/resources/raw/sony_alpha_a7iii_raw_image.ARW",
        Some(FileExtension::TIFF),
    ),
    (
        "exif-py/tests/resources/heic/mobile/HMD_Nokia_8.3_5G.heif",
        Some(FileExtension::HEIF),
    ),
    (
        "exif-py/tests/resources/heic/mobile/iphone_13_pro_max.heic",
        Some(FileExtension::HEIF),
    ),
    (
        "exif-py/tests/resources/avif/mountains.avif",
        Some(FileExtension::HEIF),
    ),
    ("nom-exif/testdata/canon-r6.cr3", None),
    (
        "exif-py/tests/resources/jxl/test_0001.jxl",
        Some(FileExtension::JXL),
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
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/external");
        std::fs::read(path.join(file))
            .unwrap_or_else(|err| panic!("{file}: {err}; run `cargo xtask fixtures` first"))
    };
    let sample = |name: String, data: Vec<u8>, little_exif| Sample {
        format: Format::detect(&data).unwrap_or_else(|| panic!("{name}: an unknown format")),
        name,
        data,
        little_exif,
    };
    let mut samples: Vec<_> = FILES
        .iter()
        .map(|&(file, little_exif)| {
            let name = Path::new(file)
                .file_name()
                .map_or_else(|| file.to_owned(), |n| n.to_string_lossy().into_owned());
            sample(name, read(file), little_exif)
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
        samples.push(sample(name.to_owned(), data, Some(kind)));
    }
    samples
}

/// What is measured: one bench target each, and a table each in
/// `footprint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Parse a file in memory into the library's model.
    Read,
    /// Read a file, set `Artist`, and write the whole file back to memory.
    Edit,
    /// Write a model already read, unedited, back into its file.
    Write,
    /// Encode a model already read into a bare Exif block.
    Encode,
    /// Read from and write to a stream rather than a slice.
    Stream,
    /// Read a file, remove what identifies the person and place and every
    /// preview, and write it clean; or keep only the blocks the image needs.
    Redact,
    /// Remove the Exif data from a file.
    Remove,
    /// Format every entry of a model already read for people to read.
    Display,
}

impl Operation {
    /// Every operation, in the order `footprint` reports them.
    pub const ALL: [Self; 8] = [
        Self::Read,
        Self::Edit,
        Self::Write,
        Self::Encode,
        Self::Stream,
        Self::Redact,
        Self::Remove,
        Self::Display,
    ];

    /// Its name: the criterion group's and the bench target's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Encode => "encode",
            Self::Stream => "stream",
            Self::Redact => "redact",
            Self::Remove => "remove",
            Self::Display => "display",
        }
    }
}

/// One library's way of running an operation on one sample, with what it
/// prepared in advance (a model already read) moved in.
pub struct Run<'a> {
    /// The library, or a variant of how it runs: the result's column.
    pub library: &'static str,
    /// Runs it once, its result dropped; an error says why it cannot.
    pub run: Box<dyn Fn() -> Result<(), String> + 'a>,
}

/// The runs of `operation` on `sample`: every library that has it, each in
/// every variant measured. A run that cannot be prepared is left out, with
/// a note on stderr; one that fails is left out by the caller.
#[must_use]
pub fn runs<'a>(operation: Operation, sample: &'a Sample) -> Vec<Run<'a>> {
    let mut runs = Vec::new();
    let mut add = |library, run: Box<dyn Fn() -> Result<(), String> + 'a>| {
        runs.push(Run { library, run });
    };
    // The input, hidden from the optimizer on every run: as a slice, and as
    // the `Vec` little_exif reads from.
    let data = || black_box(&sample.data[..]);
    let vec = || black_box(&sample.data);
    let little = sample.little_exif;
    match operation {
        Operation::Read => {
            add(
                "exifkit",
                Box::new(move || done(ExifReader::new().read(data()))),
            );
            add(
                "exifkit-no-thumbnail",
                Box::new(move || done(ExifReader::new().load_thumbnail(false).read(data()))),
            );
            if sample.format == Format::Jpeg {
                let always = ExifReader::new().scan_image_data(ImageDataScan::Always);
                add(
                    "exifkit-always",
                    Box::new(move || done(always.read(data()))),
                );
            }
            add(
                "kamadak-exif",
                Box::new(move || {
                    done(exif::Reader::new().read_from_container(&mut Cursor::new(data())))
                }),
            );
            // kamadak-exif decodes a value on its first access, exifkit as
            // it reads: this is its read with every value decoded.
            add(
                "kamadak-exif-decoded",
                Box::new(move || {
                    let read = exif::Reader::new().read_from_container(&mut Cursor::new(data()));
                    let exif = read.map_err(debug)?;
                    for field in exif.fields() {
                        black_box(&field.value);
                    }
                    done(Ok::<_, String>(exif))
                }),
            );
            if let Some(kind) = little {
                add(
                    "little_exif",
                    Box::new(move || done(Metadata::new_from_vec(vec(), kind))),
                );
            }
        }
        Operation::Edit => {
            add(
                "exifkit",
                Box::new(move || {
                    let (mut exif, _) = ExifReader::new().read(data()).map_err(debug)?;
                    exif.set(tag::ARTIST, "Jane Doe").map_err(debug)?;
                    done(ExifWriter::new().write(&exif, data()))
                }),
            );
            if let Some(kind) = little {
                add(
                    "little_exif",
                    Box::new(move || {
                        let mut metadata = Metadata::new_from_vec(vec(), kind).map_err(debug)?;
                        metadata.set_tag(ExifTag::Artist("Jane Doe".to_owned()));
                        let mut out = vec().clone();
                        done(metadata.write_to_vec(&mut out, kind).map(|()| out))
                    }),
                );
            }
        }
        Operation::Write => {
            if let Some(exif) = model(sample) {
                let again = exif.clone();
                add(
                    "exifkit",
                    Box::new(move || done(ExifWriter::new().write(&exif, data()))),
                );
                add(
                    "exifkit-clean",
                    Box::new(move || {
                        let clean = ExifWriter::new().preserve_unreferenced(false);
                        done(clean.write(&again, data()))
                    }),
                );
            }
            if let Some(kind) = little
                && let Some(metadata) =
                    prepared("little_exif", sample, Metadata::new_from_vec(vec(), kind))
            {
                add(
                    "little_exif",
                    Box::new(move || {
                        let mut out = vec().clone();
                        done(metadata.write_to_vec(&mut out, kind).map(|()| out))
                    }),
                );
            }
        }
        Operation::Encode => {
            if let Some(exif) = model(sample) {
                let again = exif.clone();
                add(
                    "exifkit",
                    Box::new(move || done(ExifWriter::new().encode(&exif))),
                );
                // Against the block the model was read from: how a TIFF or
                // raw file's block, whose image data it references, encodes.
                let block = exifkit::container::exif(&sample.data)
                    .ok()
                    .flatten()
                    .map(std::borrow::Cow::into_owned);
                if let Some(block) = block {
                    add(
                        "exifkit-source",
                        Box::new(move || done(ExifWriter::new().source(&block).encode(&again))),
                    );
                }
            }
            let read = exif::Reader::new().read_from_container(&mut Cursor::new(&sample.data));
            if let Some(exif) = prepared("kamadak-exif", sample, read) {
                add(
                    "kamadak-exif",
                    Box::new(move || {
                        let mut writer = exif::experimental::Writer::new();
                        for field in exif.fields() {
                            writer.push_field(field);
                        }
                        let mut out = Cursor::new(Vec::new());
                        done(writer.write(&mut out, exif.little_endian()).map(|()| out))
                    }),
                );
            }
        }
        Operation::Stream => {
            add(
                "exifkit-read_from",
                Box::new(move || {
                    let reader = BufReader::new(Counted::new(data()));
                    done(ExifReader::new().read_from(reader))
                }),
            );
            if let Some(exif) = model(sample) {
                add(
                    "exifkit-write_stream",
                    Box::new(move || {
                        let mut out = Vec::new();
                        let reader = BufReader::new(Counted::new(data()));
                        done(ExifWriter::new().write_stream(&exif, reader, &mut out))
                    }),
                );
            }
            add(
                "kamadak-exif",
                Box::new(move || {
                    let mut reader = BufReader::new(Counted::new(data()));
                    done(exif::Reader::new().read_from_container(&mut reader))
                }),
            );
        }
        Operation::Redact => {
            add(
                "exifkit",
                Box::new(move || {
                    let (mut exif, _) = ExifReader::new().read(data()).map_err(debug)?;
                    exif.strip(Strip::LOCATION | Strip::PERSONAL);
                    exif.remove_previews();
                    exif.remove_unwritable();
                    let clean = ExifWriter::new().preserve_unreferenced(false);
                    done(clean.write(&exif, data()))
                }),
            );
            // A camera maker's raw file refuses to lose its Exif IFD, and is
            // skipped.
            add(
                "exifkit-blocks",
                Box::new(move || {
                    done(exifkit::container::retain_blocks(data(), |block| {
                        block.kind.is_rendering()
                    }))
                }),
            );
        }
        Operation::Remove => {
            add(
                "exifkit",
                Box::new(move || done(exifkit::container::remove_exif(data()))),
            );
            if let Some(kind) = little {
                add(
                    "little_exif",
                    Box::new(move || {
                        let mut out = vec().clone();
                        done(Metadata::clear_metadata(&mut out, kind).map(|()| out))
                    }),
                );
            }
        }
        Operation::Display => {
            if let Some(exif) = model(sample) {
                add(
                    "exifkit",
                    Box::new(move || {
                        let mut out = String::new();
                        for (_, entry) in exif.entries() {
                            writeln!(out, "{entry}").map_err(debug)?;
                        }
                        done(Ok::<_, String>(out))
                    }),
                );
            }
            let read = exif::Reader::new().read_from_container(&mut Cursor::new(&sample.data));
            if let Some(exif) = prepared("kamadak-exif", sample, read) {
                add(
                    "kamadak-exif",
                    Box::new(move || {
                        let mut out = String::new();
                        for field in exif.fields() {
                            let value = field.display_value().with_unit(&exif);
                            writeln!(out, "{}: {value}", field.tag).map_err(debug)?;
                        }
                        done(Ok::<_, String>(out))
                    }),
                );
            }
        }
    }
    runs
}

/// Times `operation` on every sample with criterion: each run that
/// succeeds once, the others left out with a note on stderr.
pub fn time(c: &mut Criterion, operation: Operation) {
    let mut group = c.benchmark_group(operation.name());
    for sample in &samples() {
        for Run { library, run } in runs(operation, sample) {
            if let Err(err) = run() {
                skip(library, sample, &err);
                continue;
            }
            let id = BenchmarkId::new(library, &sample.name);
            group.bench_function(id, |b| b.iter(&run));
        }
    }
    group.finish();
}

/// The bytes every [`Counted`] reader has handed out since the last
/// [`take_bytes_read`].
static BYTES_READ: AtomicU64 = AtomicU64::new(0);

/// How many bytes the [`Counted`] readers handed out since the last call,
/// and starts counting again.
pub fn take_bytes_read() -> u64 {
    BYTES_READ.swap(0, Ordering::Relaxed)
}

/// A stream over a sample that counts the bytes read from it: what a
/// streaming read costs in I/O.
struct Counted<'a>(Cursor<&'a [u8]>);

impl<'a> Counted<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self(Cursor::new(data))
    }
}

impl Read for Counted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        BYTES_READ.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Seek for Counted<'_> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

/// A run's result, kept from the optimizer and then dropped.
fn done<T, E: Debug>(result: Result<T, E>) -> Result<(), String> {
    result.map(|value| drop(black_box(value))).map_err(debug)
}

/// An error as the skip note shows it.
fn debug(err: impl Debug) -> String {
    format!("{err:?}")
}

/// What a run needs before it starts (a model read in advance): `None`,
/// with a note on stderr, if it could not be made.
fn prepared<T, E: Debug>(library: &str, sample: &Sample, made: Result<T, E>) -> Option<T> {
    made.map_err(|err| skip(library, sample, &debug(err))).ok()
}

/// exifkit's model of `sample`, read in advance: `None`, with a note on
/// stderr, if it does not read.
fn model(sample: &Sample) -> Option<exifkit::Exif> {
    let read = ExifReader::new().read(&sample.data);
    prepared("exifkit", sample, read).map(|(exif, _)| exif)
}

/// Notes on stderr that `library` is left out of `sample`'s comparison,
/// and why.
pub fn skip(library: &str, sample: &Sample, err: &str) {
    eprintln!("{library} skips {}: {err}", sample.name);
}
