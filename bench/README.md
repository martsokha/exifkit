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

## Reading the results

Criterion writes reports to `target/criterion`. Run on an otherwise idle
machine: background load changes the times by more than the differences
between the libraries.
