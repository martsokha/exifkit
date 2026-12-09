# Benchmarks

exifkit against [kamadak-exif](https://crates.io/crates/kamadak-exif) and
[little_exif](https://crates.io/crates/little_exif), with
[criterion](https://crates.io/crates/criterion). Not published; it lives in
the workspace so it builds against the exifkit next to it.

```bash
cargo xtask fixtures              # download the sample corpus, once
cargo bench -p bench              # every operation
cargo bench -p bench --bench read # one operation
cargo bench -p bench -- --test    # run each once, to check they work
```

## Operations

One file in `benches/` each:

| Bench     | What it measures                                                         | Libraries                          |
|-----------|--------------------------------------------------------------------------|------------------------------------|
| `read`    | Parse a file in memory into the library's model                          | all three                          |
| `edit`    | Read, set `Artist`, write the whole file back to memory                  | exifkit, little_exif               |
| `encode`  | Encode a model already read into a bare Exif block, from scratch         | exifkit, kamadak-exif              |
| `remove`  | Remove the Exif data from a file                                         | exifkit, little_exif               |
| `display` | Format every entry for people to read (units, enumerated values)         | exifkit, kamadak-exif              |

kamadak-exif writes only bare TIFF blocks, and little_exif has neither a
bare-block writer nor a display of its own. `read` also runs exifkit with
`ImageDataScan::Always`, which reads a JPEG's whole image data to report
any Exif block after it; by default exifkit reads the image data only when
there is no Exif before it.

## Samples

From the corpus (`data/fixtures.toml`), in `src/lib.rs`:

- Three camera JPEGs with small, medium and large Exif blocks, each with a
  MakerNote: a Canon PowerShot S40, a Nikon with GPS, and a recent Canon.
- A TIFF file, a Nikon Z 9 DNG and a Sony A7 III ARW.
- A JPEG XL file.
- A PNG and a WebP file built when the benchmarks start: small corpus
  files that get the Nikon JPEG's metadata merged in, so every format is
  measured on the same camera Exif rather than on a tag or two.

A library runs on a sample only if it handles it: each run is tried once,
and one that fails is left out of that sample's comparison with a note on
stderr. On these samples, kamadak-exif cannot read the ARW (a truncated
field) or JPEG XL, and little_exif cannot read the ARW or the JPEG XL file
(their Exif IFDs) or write the DNG. exifkit encodes a TIFF or raw file's
block only against its source, which this bench does not give, and does
not remove a TIFF file's Exif, which is the file's structure.

## Results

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
