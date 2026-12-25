# Benchmarks

exifkit against [kamadak-exif](https://crates.io/crates/kamadak-exif) and
[little_exif](https://crates.io/crates/little_exif), with
[criterion](https://crates.io/crates/criterion). Not published; it lives in
the workspace so it builds against the exifkit next to it.

```bash
cargo xtask fixtures                          # download the sample corpus, once
cargo bench -p bench                          # every operation, and footprint
cargo bench -p bench --bench read             # one operation
cargo bench -p bench --bench footprint        # allocations and bytes read
cargo bench -p bench --bench footprint -- read stream  # some operations
cargo bench -p bench -- --test                # run each once, to check they work
```

## Operations

Defined once, in `src/lib.rs` (`Operation` and `runs`); one file in
`benches/` times each:

| Bench     | What it measures                                                                                     | Runs                                                                                           |
|-----------|------------------------------------------------------------------------------------------------------|------------------------------------------------------------------------------------------------|
| `read`    | Parse a file in memory into the library's model                                                      | exifkit, exifkit-no-thumbnail, exifkit-always, kamadak-exif, kamadak-exif-decoded, little_exif |
| `edit`    | Read, set `Artist`, write the whole file back to memory                                              | exifkit, little_exif                                                                           |
| `write`   | Write a model already read, unedited, back into its file                                             | exifkit, exifkit-clean, little_exif                                                            |
| `encode`  | Encode a model already read into a bare Exif block                                                   | exifkit, exifkit-source, kamadak-exif                                                          |
| `stream`  | Read from, and write through, a buffered stream rather than a slice                                  | exifkit-read_from, exifkit-write_stream, kamadak-exif                                          |
| `redact`  | Remove location, personal data and previews and write clean; or keep only the blocks the image needs | exifkit, exifkit-blocks                                                                        |
| `remove`  | Remove the Exif data from a file                                                                     | exifkit, little_exif                                                                           |
| `display` | Format every entry for people to read (units, enumerated values)                                     | exifkit, kamadak-exif                                                                          |

The variants:

- `exifkit-no-thumbnail`: `load_thumbnail(false)`, the thumbnail not copied.
- `exifkit-always`: `ImageDataScan::Always`, which reads a JPEG's whole
  image data to report any Exif block after it; by default exifkit reads
  the image data only when there is no Exif before it. JPEG only.
- `kamadak-exif-decoded`: kamadak-exif's read, then every field accessed.
  kamadak-exif decodes a value on its first access, so its plain read leaves
  that work out; exifkit and little_exif decode as they read. This is the
  like-for-like comparison.
- `exifkit-clean`: `preserve_unreferenced(false)`, the source block's
  unreferenced bytes not carried over.
- `exifkit-source`: encodes against the block the model was read from, as a
  TIFF or raw file's block, which references its image data, must be.
- `exifkit-read_from`, `exifkit-write_stream`: exifkit's stream API over a
  `BufReader`, as kamadak-exif reads.
- `exifkit-blocks`: `container::retain_blocks` keeping what
  `BlockKind::is_rendering`.

kamadak-exif writes only bare TIFF blocks, and little_exif has neither a
bare-block writer, a stream API nor a display of its own.

`footprint` runs the same operations once each, after a first run, under a
counting allocator, and prints a Markdown table per operation: allocations,
bytes allocated (a reallocation counts its new size), the peak held at
once, and for a stream the bytes read from it.

## Samples

From the corpus (`data/fixtures.toml`), in `src/lib.rs`:

- Four camera JPEGs: small, medium and large Exif blocks, each with a
  MakerNote (a Canon PowerShot S40, a Nikon with GPS, a recent Canon), and
  a phone's 2 MB photo.
- A TIFF file, a Nikon Z 9 DNG and a Sony A7 III ARW.
- Two phones' HEIF files and an AVIF file.
- A Canon CR3 and a JPEG XL file.
- A PNG and a WebP file built when the benchmarks start: small corpus
  files that get the Nikon JPEG's metadata merged in, so every format is
  measured on the same camera Exif rather than on a tag or two.

A library runs on a sample only if it handles it: each run is tried once,
and one that fails is left out of that sample's comparison with a note on
stderr. On these samples:

- kamadak-exif cannot read the ARW (a truncated field), the CR3 or JPEG XL.
- little_exif cannot read the ARW, the JPEG XL file or the AVIF, nor the
  phone JPEG's GPS (signed rationals), and cannot write the DNG; it does
  not handle CR3.
- exifkit does not write CR3, encodes a TIFF or raw file's block only
  against its source (`exifkit-source`), and does not remove the Exif or
  GPS IFD of a TIFF file, which `remove` and `exifkit-blocks` would.

## Results

These predate the `write`, `stream` and `redact` operations and the HEIF,
AVIF, CR3 and phone JPEG samples, and are to be rerun.

Mean times on an Apple M1 Max, Rust 1.99.1, kamadak-exif 0.6.2 and
little_exif 0.6.23, on 2026-12-09. A dash: the library does not do this on
that sample (see above).

### read

| Sample                  | exifkit  | exifkit-always | kamadak-exif | little_exif |
|-------------------------|---------:|---------------:|-------------:|------------:|
| Canon_PowerShot_S40.jpg |  9.16 µs |       25.41 µs |      3.77 µs |     9.57 µs |
| DSCN0038.jpg            | 10.68 µs |       75.72 µs |      4.04 µs |    14.21 µs |
| canon_hdr_NO.jpg        |  8.96 µs |      320.82 µs |      3.76 µs |    14.78 µs |
| ExifTool.tif            |  3.19 µs |              – |      1.52 µs |     7.33 µs |
| nikon_z_9.dng           | 21.19 µs |              – |      9.03 µs |   195.61 µs |
| sony_alpha_a7iii.ARW    |  7.61 µs |              – |            – |           – |
| test_0001.jxl           |  4.01 µs |              – |            – |           – |
| DSCN0038.png            | 10.78 µs |              – |      3.33 µs |    47.89 µs |
| DSCN0038.webp           |  7.33 µs |              – |      3.12 µs |     8.17 µs |

### edit

| Sample                  |   exifkit | little_exif |
|-------------------------|----------:|------------:|
| Canon_PowerShot_S40.jpg |  40.60 µs |    44.61 µs |
| DSCN0038.jpg            | 142.07 µs |   161.29 µs |
| canon_hdr_NO.jpg        | 613.03 µs |   556.27 µs |
| ExifTool.tif            |  17.71 µs |    60.25 µs |
| nikon_z_9.dng           | 129.12 µs |           – |
| sony_alpha_a7iii.ARW    |  28.09 µs |           – |
| test_0001.jxl           |  16.77 µs |           – |
| DSCN0038.png            |  32.76 µs |   252.93 µs |
| DSCN0038.webp           |  21.18 µs |    21.44 µs |

### encode

| Sample                  |  exifkit | kamadak-exif |
|-------------------------|---------:|-------------:|
| Canon_PowerShot_S40.jpg |  9.11 µs |      3.54 µs |
| DSCN0038.jpg            | 12.52 µs |      5.26 µs |
| canon_hdr_NO.jpg        | 11.57 µs |      6.51 µs |
| ExifTool.tif            |        – |      2.62 µs |
| nikon_z_9.dng           |        – |     49.66 µs |
| test_0001.jxl           | 10.39 µs |            – |
| DSCN0038.png            | 17.69 µs |      5.88 µs |
| DSCN0038.webp           | 19.29 µs |      5.81 µs |

### remove

| Sample                  |   exifkit | little_exif |
|-------------------------|----------:|------------:|
| Canon_PowerShot_S40.jpg |  12.47 µs |    13.21 µs |
| DSCN0038.jpg            |  72.20 µs |    78.41 µs |
| canon_hdr_NO.jpg        | 348.10 µs |   417.98 µs |
| ExifTool.tif            |         – |    12.13 µs |
| test_0001.jxl           |   5.03 µs |     4.08 µs |
| DSCN0038.png            |   1.78 µs |    42.21 µs |
| DSCN0038.webp           |   1.66 µs |     1.79 µs |

### display

| Sample                  |  exifkit | kamadak-exif |
|-------------------------|---------:|-------------:|
| Canon_PowerShot_S40.jpg |  6.61 µs |     13.98 µs |
| DSCN0038.jpg            |  7.88 µs |     55.27 µs |
| canon_hdr_NO.jpg        |  7.41 µs |     81.83 µs |
| ExifTool.tif            |  3.33 µs |     48.15 µs |
| nikon_z_9.dng           | 23.53 µs |      2.93 ms |
| sony_alpha_a7iii.ARW    |  6.96 µs |            – |
| test_0001.jxl           |  2.93 µs |            – |
| DSCN0038.png            |  6.56 µs |      7.66 µs |
| DSCN0038.webp           |  6.17 µs |      5.27 µs |

## Reading the results

Criterion writes reports to `target/criterion`. Run on an otherwise idle
machine: background load changes the times by more than the differences
between the libraries. `nikon_z_9.dng` stands for the Nikon Z 9 DNG and
`sony_alpha_a7iii.ARW` for the Sony A7 III ARW, whose file names are
longer.
