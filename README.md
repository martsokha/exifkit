# exifkit

[![Build](https://img.shields.io/github/actions/workflow/status/martsokha/exifkit/build.yml?branch=main&label=build%20%26%20test&style=flat-square)](https://github.com/martsokha/exifkit/actions/workflows/build.yml)
[![Crate](https://img.shields.io/crates/v/exifkit.svg?style=flat-square)](https://crates.io/crates/exifkit)
[![Docs](https://img.shields.io/docsrs/exifkit?style=flat-square)](https://docs.rs/exifkit)

Read, edit and write Exif metadata in pure Rust.

> **Status:** pre-1.0, so the API may still change between minor versions.
> Reading, editing and writing work for JPEG, TIFF (including DNG, NEF, CR2,
> ORF, RW2 and other TIFF-based raw files), PNG, WebP, HEIF/HEIC/AVIF and
> JPEG XL; Canon CR3 is read.

## Features

- **Spec-faithful**: targets CIPA DC-008-2026 (Exif 3.1) and TIFF 6.0,
  including the Exif 3.0 UTF-8 type. Real-world deviations are handled explicitly.
- **Robust on hostile input**: never panics, terminates on cyclic IFDs and
  caps memory use. Malformed data produces diagnostics and a partial
  result, not a failed parse.
- **Read and write in every common container**: JPEG, TIFF, PNG, WebP,
  HEIF/HEIC/AVIF and JPEG XL, and read Canon CR3. Only the metadata is
  rewritten.
- **Typed and checked**: every tag has a typed key, so
  `exif.set(tag::ORIENTATION, Orientation::Rotate90)` takes only an
  `Orientation`, picks the field type from the tag table and rejects values
  the spec does not allow; text becomes ASCII or Exif 3.0 UTF-8 as needed.
  Reads and writes address the IFD the spec places a tag in, so what is read
  is what is edited, and other copies are reached on purpose. Exif 3.1's
  `LearningOptOutIn` and `DevelopmentType` have types of their own
  (`LearningPolicy`, `DevelopmentType`), checked against the spec's rules,
  and so do the packed values `Flash`, `ComponentsConfiguration`,
  `YCbCrSubSampling` and `CfaPattern`. `exif.gps()` gives
  coordinates, altitude, speed, directions and distances with the units
  and references their tags give, and `exif.gps_mut()` writes them back,
  references included: `set_coordinates(51.5, -0.12)`,
  `set_altitude(Altitude::sea_level(35.0))`.
- **Readable**: an entry prints with its unit, as `ExposureTime: 1/250 s`,
  `FNumber: f/7.1` or `LensSpecification: 24-70 mm f/2.8`, and APEX values
  are converted: `exif.exposure_time()` and `exif.f_number()` fall back to
  `ShutterSpeedValue` and `ApertureValue`.
- **Edits as the spec asks**: `exif.prepare_for_image_edit(&ImageEdit::new(now))`
  and `prepare_for_metadata_edit` apply Exif Annex H after an edit: they
  update the time of the last edit, record the editing software, and drop
  what describes the old pixels, leaving capture data alone. Every tag
  carries its Annex H rank.
- **Lossless edits**: only the Exif data is rewritten, as a minimal diff:
  unchanged values, MakerNotes and data exifkit does not understand keep
  their offsets, so vendor MakerNotes still decode. Removed data is zeroed,
  not left behind, and `ExifWriter::preserve_unreferenced(false)` zeroes
  every other byte the model does not reference, for redaction. That also
  loses vendor data only the MakerNote's own offsets reach, so vendor tools
  may no longer read the MakerNote: redact with `MakerNotePolicy::Drop`.
  Rationals are stored exactly.
- **Files or bare blocks**: `ExifReader::read` reads image files and
  `decode` bare Exif blocks; `ExifWriter::write` writes into files and
  `encode` makes a bare block. Both are configured once and reused.
- **Streaming**: `ExifReader::read_from` reads only the metadata from any
  `Read + Seek`, and `ExifWriter::write_stream` copies image data through
  without holding it in memory. A TIFF or raw file is walked in place.
- **Exif, XMP and ICC as stored**: `container::exif`, `xmp` and
  `icc_profile` return the raw blocks. Writing Exif preserves the others
  byte for byte.
- **Metadata stripping**: list every metadata block of a JPEG, PNG, WebP,
  JPEG XL, HEIF or TIFF file, and remove all but those the image needs to
  render. A TIFF file loses its Exif and GPS IFDs but keeps IFD0, the
  image's structure; a camera maker's raw file keeps its Exif IFD, which
  decoding it can need. A strip that cannot rewrite a TIFF file whole
  refuses rather than lose data.
- **Privacy presets**: every tag has a category (location, time, device,
  person and so on), so `exif.strip(Strip::LOCATION | Strip::PERSONAL)`
  removes a whole group, and `Exif::retain` filters by any rule. The presets
  keep how the pixels are stored and shown (layout, orientation, color) and
  the structure. A raw file also needs its Make, Model and MakerNote to
  decode: strip one with `Strip::ALL - Strip::DEVICE - Strip::MAKER_NOTE`.
  `Exif::remove_unwritable` also drops what the writer leaves out
  (duplicate tags among them), so the model is what gets written.
- **Small**: one dependency by default (`libm`, for floating-point math
  without `std`), and `no_std + alloc` compatible.

## Installation

```bash
cargo add exifkit
```

Every container format is on by default. To build only what you need, turn
the defaults off and pick formats (see [Feature flags](#feature-flags)):

```toml
[dependencies]
exifkit = { version = "0.3", default-features = false, features = ["std", "jpeg", "png", "webp"] }
```

## Usage

```rust,no_run
use exifkit::{ExifReader, ExifWriter, Strip, tag};
use exifkit::tag::Orientation;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // JPEG, TIFF, PNG, WebP, HEIF or JPEG XL; the format is detected. (Canon
    // CR3 is read too, but not written.)
    // `ExifReader::read_from` takes any `Read + Seek` and reads only the metadata.
    let data = std::fs::read("photo.jpg")?;
    let (exif, diagnostics) = ExifReader::new().read(&data)?;

    let orientation: Option<Orientation> = exif.get(tag::ORIENTATION)?;
    let taken = exif.date_time_original()?; // DateTimeOriginal + sub-seconds + offset
    let position = exif.gps().coordinates()?; // decimal degrees

    println!("{orientation:?} {taken:?} {position:?}");
    for entry in exif.entries().map(|(_, entry)| entry) {
        println!("{entry}"); // e.g. "Orientation: Rotate 90 CW", "FNumber: f/7.1"
    }
    // Malformed data never panics; problems are reported here instead.
    for diagnostic in &diagnostics {
        eprintln!("warning: {diagnostic}");
    }

    // Edit and write back. Only the Exif data changes: image data, the
    // MakerNote and everything exifkit does not understand stay as they were.
    let mut exif = exif;
    exif.set(tag::ARTIST, "Jane Doe")?; // checked against the tag table
    exif.set(tag::ORIENTATION, Orientation::Normal)?;
    exif.strip(Strip::LOCATION | Strip::PERSONAL); // the GPS IFD, names, serial numbers
    std::fs::write("photo-edited.jpg", ExifWriter::new().write(&exif, &data)?)?;
    Ok(())
}
```

`ExifReader` and `ExifWriter` are settings, not handles to a file: build one
once and use it for any number of files, or for bare Exif blocks.

```rust,no_run
use exifkit::container;
use exifkit::tiff::ByteOrder;
use exifkit::{ExifReader, ExifWriter, Limits};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Fail on the first error instead of returning a partial result, and
    // cap memory use tighter than the default.
    let limits = Limits::DEFAULT.max_metadata(1 << 20);
    let reader = ExifReader::new().strict(true).limits(limits);
    let writer = ExifWriter::new().byte_order(ByteOrder::BigEndian);

    for path in ["a.jpg", "b.png", "c.webp"] {
        let data = std::fs::read(path)?;
        let (exif, _) = reader.read(&data)?;
        // The Exif block on its own: the TIFF structure, as stored in the
        // file. (A TIFF file is its own block, image data included.)
        let Some(block) = container::exif(&data)? else {
            continue;
        };
        assert_eq!(reader.read(&block)?.0, exif);
        // A new block, for a format exifkit does not write itself: encoded
        // against the old one, it is a minimal diff of it.
        let new: Vec<u8> = writer.source(&block).encode(&exif)?;
        println!("{path}: {} bytes of Exif", new.len());
    }
    Ok(())
}
```

To remove metadata, list a file's blocks and keep only those the image
needs to render: its ICC profile, JFIF and Adobe segments, and the PNG
color and transparency chunks.

```rust,no_run
use exifkit::container;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read("photo.jpg")?;
    for block in container::blocks(&data)? {
        println!("{:?} at {:?}", block.kind, block.range);
    }
    let (clean, removed) = container::retain_blocks(&data, |block| block.kind.is_rendering())?;
    println!("removed {} blocks", removed.len());
    std::fs::write("photo-clean.jpg", clean)?;
    Ok(())
}
```

More in [`examples/`](https://github.com/martsokha/exifkit/tree/main/examples): `dump` and `summary` print a file's Exif,
`edit` rewrites a file in place through a stream, `redact` cleans a photo
for sharing, and `shift_time` fixes a camera clock with `jiff`.

## Performance

[`bench/`](https://github.com/martsokha/exifkit/tree/main/bench) compares
exifkit with kamadak-exif and little_exif reading, editing, encoding,
removing and displaying Exif in camera JPEGs, TIFF and raw files, PNG, WebP
and JPEG XL. A JPEG is read from its headers alone unless it has no Exif
before the image data; `scan_image_data(ImageDataScan::Always)` reads the
whole file to report every Exif block after it.

## Specification

exifkit targets **CIPA DC-008-2026 (Exif 3.1)**, also published as JEITA
CP-3451H, and reads every earlier Exif version. The standard is free to
download from [CIPA's standards page](https://www.cipa.jp/e/std/std-sec.html).
It is copyrighted, so it is not included in this repository.

## Feature flags

| Feature      | Default | Enables                                              |
|--------------|---------|------------------------------------------------------|
| `std`        | yes     | `Read + Seek` APIs and `std::error::Error`           |
| `jpeg`       | yes     | JPEG container                                       |
| `tiff`       | yes     | Writing, listing and stripping TIFF and TIFF-based raw files (DNG, ORF, RW2…); reading them needs no feature |
| `png`        | yes     | PNG container                                        |
| `webp`       | yes     | WebP container                                       |
| `heif`       | yes     | HEIF/HEIC/AVIF container                             |
| `jxl`        | yes     | JPEG XL container                                    |
| `cr3`        | yes     | Canon CR3 raw files, read only                       |
| `inflate`    | no      | zlib, for PNG ICC profiles and compressed XMP        |
| `png-legacy` | no      | Legacy PNG text-chunk "Raw profile type exif" (and `xmp`) |
| `jxl-brob`   | no      | Brotli-compressed JPEG XL `brob` boxes (needs `std`) |
| `serde`      | no      | `Serialize`/`Deserialize` for the model, values, tags, diagnostics and blocks |
| `jiff`       | no      | Conversions between `DateTime`/`Offset` and `jiff`'s `civil::DateTime`, `Timestamp`, `ZonedDateTime` and `tz::Offset` |

## Minimum supported Rust version

exifkit builds on Rust 1.95 and later, checked in CI. Raising the minimum
is done in a minor release, never in a patch release.

## Changelog

See [CHANGELOG.md](https://github.com/martsokha/exifkit/blob/main/CHANGELOG.md)
for release notes and version history.

## License

Licensed under the [MIT License](https://github.com/martsokha/exifkit/blob/main/LICENSE).
