# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `Limits::max_items` caps the items a HEIF file's tables declare (item
  information, locations, references and property associations), 4096 by
  default, reported as `Limit::Items`: a few bytes each in the file but more
  in memory, so a `meta` box within `max_metadata` could still build tables
  many times its size.
- `container::retain_blocks` and `remove_exif` remove a TIFF file's Exif and
  GPS IFDs, which they refused: an Exif IFD goes with its Interop IFD and
  MakerNote, and IFD0, the image's structure, stays with its own tags. A
  camera maker's raw file (NEF, CR2, ARW, ORF, RW2…) still keeps its Exif
  IFD, since decoding its image can need the MakerNote; its GPS IFD can go.
  So `retain_blocks(data, |b| b.kind.is_rendering())` works on TIFF and DNG
  as on any other format.

### Changed

- `Value`'s variants hold a `value::Values<T>` instead of a `Vec<T>`: up
  to 24 bytes of elements inline, without an allocation, which covers
  nearly every entry (a single number, a date, a GPS coordinate). It is a
  slice, and converts from a `Vec`, an array, a slice or an iterator and
  back to a `Vec`: build a value as `Value::Short([1].into())`. Reading a
  file makes about half the allocations it did.
- Reading HEIF and AVIF allocates far less: an item's extents, references
  and property associations are held inline, so a file with many items
  (an iPhone photo's grid tiles) no longer costs several allocations each.

### Fixed

- Rewriting a CR2 file kept its header's raw IFD offset (bytes 12–15) as it
  was while moving that IFD, so the header pointed at the wrong place once
  an edit changed a table's size, and a write with
  `preserve_unreferenced(false)` zeroed the header's `CR` marker. The
  header extension is now written with the raw IFD's new offset.
- The `Limits` of an `ExifReader` or `ExifWriter` now apply to the container
  as well: a HEIF `meta` box and sample tables, a JPEG XL `brob` box and the
  text read telling PNG raw profiles apart were held to the default
  `max_metadata` whatever was set.
- `ExifWriter::write` refused a TIFF or raw file's own model once
  `Exif::remove_unwritable` had removed a data reference past the end of the
  file, such as a truncated raw file's preview. The check that a model was
  read from the file it is written into now leaves such references out on
  both sides, as the writer does.

## [0.3.0] - 2026-12-12

### Added

- `RemovedImages::image_count`: how many images went, each counted once,
  without knowing the container (#61).
- `Exif::remove_unwritable` removes the entries the writer cannot write:
  duplicates, entries of unknown type, and data references past the end of
  the block the model was read from. After it, a model written into the file
  it was read from reads back equal, so comparing it with the model as read
  tells whether writing changes the metadata (#63). `Exif::has_unwritable`
  tells whether it would remove anything, without a copy of the model.

### Removed

- `Ifd::clear_duplicates`: `Exif::remove_unwritable` removes duplicates
  with the rest of what the writer leaves out.

## [0.2.0] - 2026-12-12

### Added

- `Exif::gps_mut` gives a `GpsMut`, which writes what `Exif::gps` reads:
  `set_coordinates(51.5, -0.12)` (degrees, minutes and seconds to a
  ten-thousandth of a second, with the `N`/`S`/`E`/`W` references),
  `set_destination_coordinates`, `set_altitude`, `set_speed`, `set_track`,
  `set_image_direction`, `set_destination_bearing`,
  `set_destination_distance`, `set_status`, `set_measure_mode` and
  `set_differential`, each with a `remove_` counterpart, and `clear` for
  the whole GPS IFD. Each writes IFD0's GPS IFD, a value with its
  reference, and adds the `GPSVersionID` the spec requires if the IFD has
  none (2.4.0.0 from Exif 3.0, 2.3.0.0 before), and one below 2.4.0.0 is
  raised to it where `GPSAltitudeRef` takes its 3.0 meaning: when the
  model is raised across 3.0, or `set_altitude` writes into a 3.0 model. `set_altitude` writes the
  `GPSAltitudeRef` that means its datum under the model's version, and an
  ellipsoidal height raises the model to 3.0, as `set` does. Values out of
  range (a latitude past ±90, a direction of 360, a negative speed, a
  reserved status) are refused, changing nothing. The value types have
  constructors: `Altitude::sea_level` and `ellipsoidal`, `Speed::knots`,
  `kilometers_per_hour` and `miles_per_hour`, `Direction::true_north` and
  `magnetic`, `Distance::kilometers`, `miles` and `nautical_miles`. (#54)
- `Exif::remove_image` removes an image with everything that hangs off it:
  its IFD, its Exif, GPS and Interoperability IFDs, and every SubIFD under
  them, and returns what went as a `RemovedImages`: the IFDs, and the
  thumbnail when IFD1 goes, so a caller can report both. Removing IFD1 or a page moves the
  later pages down one, with their sets, SubIFDs and MakerNotes, so the
  chain stays linked, and a gap an earlier `remove_ifd` left at that page
  closes; removing IFD1 removes the thumbnail too. IFD0 is
  refused. `remove_ifd` still removes one IFD alone. (#56)
- `ExifReader::decode` reads a bare Exif block, with or without its
  `Exif\0\0` header: the counterpart of `ExifWriter::encode`. Unlike
  `read`, it never takes the bytes for a TIFF file, which a block without a
  header is byte for byte, so the model knows its image's pixels are
  elsewhere. `container::exif`'s blocks are for it.
- `Exif::remove_previews` removes every preview of the image the model
  describes, whatever file it came from, and returns what went, as
  `RemovedImages`; `Exif::has_previews` tells whether any is left. The
  model knows from how it was read where the image's pixels are. A JPEG,
  PNG, WebP, HEIF, JPEG XL or CR3 file, a decoded block or a model built
  in code keeps them outside the Exif block, so every image in it is a
  copy: the thumbnail, pages and SubIFDs with their sets, and the strips,
  tiles or JPEG IFD0's set points at. A TIFF or raw file is its own block,
  so only an image it marks reduced-resolution (`NewSubfileType` bit 0, or
  `SubfileType` 2) goes, and the thumbnail; IFD0 stays, even where it is a
  preview, as in most DNG, NEF and ARW files. Written with the source,
  the removed images' bytes go too. A bare block with no `Exif\0\0`
  header is byte for byte a TIFF file, so `read` takes it for one, and
  `remove_previews` then keeps IFD0's data and unmarked images, as a TIFF
  needs: decode blocks, such as what `container::exif` returns, with
  `ExifReader::decode`. `Tag::is_data_reference` is public. (#59)

### Fixed

- A GPS hemisphere reference is one letter, with NUL padding at most, as a
  unit or north reference is: `GPSLatitudeRef = "NJane Roe"` or `"N\0Jane
  Roe"` reads as `ValueError::Invalid`, not north, so a coordinate that
  decodes carries no hidden text. Units, `GPSStatus` and `GPSMeasureMode`
  refuse text after a NUL too. (#58)

- A TIFF file's Exif, GPS or Interop pointer whose value runs past the end
  of the file is dropped, as the reader drops it, rather than scanned
  before a strip: what it leads to is not listed, nor linked into the
  rewritten file. A file with
  one is now stripped rather than refused. (#55)

## [0.1.0] - 2026-12-12

The first release: reading, editing and writing Exif metadata in pure Rust,
`no_std + alloc` compatible, targeting CIPA DC-008-2026 (Exif 3.1) and
TIFF 6.0.

### Added

#### Formats

- Reads and writes Exif in JPEG, TIFF (and TIFF-based raw files such as
  DNG, NEF, CR2, ORF and RW2), PNG, WebP, HEIF/HEIC/AVIF and JPEG XL, and
  reads it from Canon CR3.
- Reads and encodes bare Exif blocks, with or without the `Exif\0\0`
  header.
- Optional: compressed PNG chunks (`inflate`), legacy PNG "Raw profile type
  exif" text chunks (`png-legacy`) and Brotli-compressed JPEG XL boxes
  (`jxl-brob`).

#### Reading

- `ExifReader` reads a file in memory (`read`) or from any `Read + Seek`
  (`read_from`), reading only the metadata: a TIFF or raw file is walked in
  place. A JPEG's image data is scanned for a later Exif segment only when
  no Exif comes before it; `ImageDataScan` can make that always or never.
- Malformed input never panics. Problems come back as `Diagnostics` beside
  a partial result, at offsets into the file (none for a block the file
  keeps compressed or encoded, which has no place in it), and
  `ExifReader::strict` turns errors into an `Error` instead.
- `Limits` caps IFD nesting, IFDs, entries, SubIFDs, allocation and the
  size of any metadata block, so memory use stays bounded on hostile files.
- Diagnostics cover misplaced, mistyped and repeated tags, corrupt and
  cyclic IFDs, values out of bounds, non-standard Exif headers, a second
  Exif block, Exif after the image data, files cut short, and bytes of the
  Exif block nothing references (`Diagnostics::unreferenced`).

#### The model

- `Exif` holds IFDs (`Ifd`, `IfdKind`) of entries (`Entry`) whose `Value`s
  cover every TIFF and Exif type, UTF-8 included. Rationals are exact, and
  entries of an unknown type are kept as `Value::Unknown`.
- A page or a SubIFD, as in a multi-page TIFF or a DNG, can have its own
  Exif, GPS and Interoperability IFDs: `IfdKind::Exif(Owner)` and the like
  name whose they are, and `IfdKind::EXIF`, `GPS` and `INTEROP` are IFD0's.
  Each is read, written under its owner and stripped like IFD0's.
- A model can be built by hand: `Exif::new` or `Exif::with_byte_order`,
  `Exif::insert_ifd` with an `Ifd::new` or an `Ifd::sub_ifd`, and dates as
  `DateTime::date(2026, 12, 12)?.at(14, 30, 0)?`.
- The tag table (`Tag`, `TagInfo`) has the TIFF 6.0, Exif 3.1, GPS and
  Interoperability tags: types, counts, value enums such as `Orientation`,
  units, Annex H ranks, a `Category`, and whether a tag can identify a
  person.
- Typed keys: `tag::ORIENTATION` is a `TagOf<Orientation>`, and there is
  one for every known tag. `Exif::get` and `Exif::set` take them, so a value
  of the wrong type does not compile, and `set` checks the value against
  the tag table. `TagOf::new` makes a key for any other tag.
- Lookups read the IFD the spec places a tag in, IFD0's set of them, where
  `set` writes it. `get_in`, `copies`, `remove_in` and `remove` reach other
  copies, and other pages' and SubIFDs' sets, on purpose.
- Typed values: `DateTime` with its sub-seconds and offset, `Gps`
  (coordinates, altitude, speed, directions and distances, with their
  references and units), `EncodedText` for `UserComment` and the GPS text
  tags (UTF-8 or UTF-16 by Exif version), `Copyright`, `Flash`,
  `ComponentsConfiguration`, `YCbCrSubSampling`, `CfaPattern`, and Exif
  3.1's `LearningPolicy` and `DevelopmentType`.
- `Value::strings` and `EncodedText::strings` return every string a value
  holds, not only the text before the first NUL.
- An entry displays in its unit (`ExposureTime: 1/250 s`, `FNumber: f/7.1`,
  `LensSpecification: 24-70 mm f/2.8`), enumerated values described and
  APEX values converted. `Exif::exposure_time` and `Exif::f_number` fall
  back to the APEX tags.

#### Editing

- `Exif::set`, `insert`, `remove` and `retain`, and editing one IFD
  through `Ifd`.
- `Exif::strip` removes groups of tags named by `Strip` (location, time,
  device, person, rights, every tag that can identify a person, the
  thumbnail and more), and always keeps how the pixels are stored and
  shown.
- `Exif::merge` carries metadata onto a re-encoded image, leaving out what
  belongs to the file holding the pixels and keeping the image's own
  orientation and color.
- `Exif::prepare_for_metadata_edit` and `prepare_for_image_edit` apply
  Exif Annex H after an edit: they record the time and the software, and
  an image edit drops what describes the old pixels.
- Setting UTF-8 text or an Exif 3.0 tag raises `ExifVersion` to 3.0, and
  the model's older UTF-16 text is rewritten as UTF-8.

#### Writing

- `ExifWriter` writes into a file in memory (`write`) or between streams
  (`write_stream`), and encodes bare blocks (`encode`).
- A write is a minimal diff of the file's own Exif block: unchanged values
  and data exifkit does not understand keep their offsets, and so does the
  MakerNote, where it can. ExifTool reads an edited file like the original,
  apart from the edit.
- Removed values, and the data of removed references, are zeroed.
  `ExifWriter::preserve_unreferenced(false)` zeroes every byte the model
  does not reference, for redaction.
- `MakerNotePolicy` decides what happens to the MakerNote: by default it
  keeps its offset if it can and moves otherwise, with `OffsetSchema`
  recording how far, since some readers cannot find a moved MakerNote;
  `RequireAnchored` refuses to move it, and `Drop` leaves it out. A page's
  or a SubIFD's own MakerNote is handled the same, its move recorded in its
  own Exif IFD.
- Every IFD must be linked from IFD0 through IFDs the model holds: a page
  whose predecessor is missing, say, is refused with `Error::UnlinkedIfd`
  rather than linked through made-up empty IFDs. A TIFF file is rewritten
  only from a model read from it in full, so its image data is never copied
  from the wrong offsets.
- Writing in the other byte order converts the numbers inside UNDEFINED
  values too, for the tags whose layout the tag table knows; an unknown
  tag's bytes are copied as they are.
- Each format stays consistent: JPEG's APP1 size limit and MPF index, PNG
  CRCs, WebP's `VP8X` header, JPEG XL's JPEG reconstruction data, and HEIF
  item locations, references and box sizes.

#### Containers

- `container::exif`, `xmp` and `icc_profile` return a file's Exif block,
  XMP packet and ICC profile as stored.
- `container::blocks` lists every metadata block of a JPEG, PNG, WebP,
  JPEG XL, HEIF or TIFF file, and `container::retain_blocks` removes those a
  predicate rejects. `BlockKind::is_rendering` keeps what the image needs
  to render.
- `container::remove_exif` removes only the Exif data, from every format
  but TIFF (whose Exif is its structure) and Canon CR3.
- Each has a stream version that reads only what it needs.

#### Integrations

- `serde`: `Serialize` and `Deserialize` for the model, values, tags,
  diagnostics and blocks. A deserialized model is checked as a read would
  leave it.
- `jiff`: conversions between `DateTime` and `Offset` and `jiff`'s
  `civil::DateTime`, `Timestamp`, `ZonedDateTime` and `tz::Offset`.
- Both work without `std`.

#### Also

- Examples: `dump`, `summary`, `edit`, `redact` and `shift_time`.
- Checked against ExifTool on a corpus of real files, fuzzed, and
  benchmarked against kamadak-exif and little_exif (`bench/`).

[Unreleased]: https://github.com/martsokha/exifkit/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/martsokha/exifkit/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/martsokha/exifkit/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/martsokha/exifkit/releases/tag/v0.1.0
