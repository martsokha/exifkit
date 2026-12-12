# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

The first release. The crate root holds the model, `Exif`, the reader and
writer, `ExifReader` and `ExifWriter`, their settings (`MakerNotePolicy`,
`Limits`), and `Error` and `Result`. Everything else sits in six
modules: `container`, `diagnostic`, `ifd`, `tag`, `tiff` and `value`.

#### Reading

- `ExifReader` reads JPEG, TIFF (including TIFF-based raw files such as DNG,
  Olympus ORF and Panasonic RW2), PNG, WebP, HEIF/HEIC/AVIF, JPEG XL and
  Canon CR3 files, and bare Exif blocks with or without the `Exif\0\0`
  header. `read` takes a file in memory. `read_from` takes a `Read + Seek`
  and reads only the metadata: a TIFF is walked in place through a small
  page cache, and a compressed JPEG XL block is decompressed as it is read.
  (#15)
- Reading is lenient and never panics on malformed input. Problems are
  returned as `Diagnostics` beside a partial result, and
  `ExifReader::strict` turns errors into `Error`s. The IFD walk detects cycles
  and matches ExifTool on corrupt IFDs: an invalid type in the first entry
  drops the IFD, more than 10 bad entries stop it, and zero padding is
  skipped.
- `Limits` caps depth, IFDs, entries, SubIFDs, total allocation and the size
  of any one metadata block, stored or decoded (`max_metadata`, 64 MiB by
  default), so a hostile file cannot make memory use grow with its size.
- JPEG: an Exif segment after the scan, or between the scans of a
  progressive JPEG, is found and reported as `ExifAfterImageData`.
  `ExifReader::scan_image_data` takes an `ImageDataScan`: by default
  (`WhenMissing`) the image data is read only when there is no Exif before
  it, so a typical file is read from its headers alone; `Always` reports
  every later segment, and `Never` reads only the headers. (#13, #16)
- PNG: the `eXIf` chunk, and with `png-legacy` the ImageMagick "Raw profile
  type exif" text chunks. JPEG XL: the `Exif` box, and with `jxl-brob`
  Brotli-compressed `brob` boxes.
- HEIF: the `Exif` item that describes the primary image (`cdsc`), else
  the first; others are reported as `DuplicateExif`. Its data may be in
  `mdat` or `idat` (construction methods 0 and 1) and in several extents,
  joined; data built from other items, or kept in another file, is
  `Unsupported`, and so is a minimized file (AVIF's `mini` box). (#15)
- Canon CR3: the four TIFF blocks in Canon's `uuid` box become one model:
  IFD0 (`CMT1`), the Exif IFD (`CMT2`), the GPS IFD (`CMT4`), and the
  MakerNote (`CMT3`), whose offsets count from its block's header, so a
  writer keeps it at that offset, or records how far it moved in
  `OffsetSchema`; copied into a JPEG, ExifTool decodes every Canon tag as
  in the CR3. The `THMB` JPEG is the thumbnail. (#15)
- Every format, and a bare block, takes the same Exif headers before the
  TIFF block: `Exif\0\0`, and `Exif\0` with any byte or `Exif` followed
  directly by a TIFF header, reported as `NonStandardExifHeader`. In a PNG,
  WebP or JPEG XL payload any of them is reported, as those formats have
  none. A JPEG APP1 holding a TIFF block with no header before it is Exif
  too, reported the same way, and read, listed, replaced and removed like
  any other (#35). One rule tells TIFF, ORF and RW2 headers apart
  everywhere: ORF `IIRS` and RW2 only little-endian, as cameras write them.
- A JPEG, PNG, WebP, HEIF, JPEG XL or CR3 file cut short is read as far as
  it goes, a JPEG XL `Exif` box included, and the truncation is reported
  once; in a
  TIFF, each value past the end is dropped and reported as `OutOfBounds`. A
  cut `brob` box
  cannot be decompressed, so it is reported as truncated and the file has no
  Exif (or XMP, for one holding XMP); in strict mode the truncation fails the
  read.
- Diagnostic offsets follow one rule, which `Diagnostic::offset` states: a
  container problem is at the start of the segment, chunk or box concerned
  (where the file ends, if it ends between two), a non-standard Exif header
  where it starts (a bare block's has none, as the block has no place in a
  file). Diagnostics inside a decoded block (a `brob` box, a PNG
  raw profile) have no offset, as those bytes have no place in the file; a
  strict read failing on one reports the start of the box or chunk it was
  decoded from.
- Bytes of the Exif block that nothing references (not the header, an
  IFD, a value, the MakerNote, strips, tiles or the thumbnail) are
  reported as `UnreferencedData { len }`, one warning per run, at its
  first non-zero byte: leftovers of an old value, stale IFDs, data hidden
  between IFDs. Zeros and alignment-padding bytes are not reported, so
  the output of `ExifWriter::preserve_unreferenced(false)` reports none,
  and `Diagnostics::unreferenced` gives the total, to check a strip or
  skip a rewrite with nothing to clear: `None` when a limit cut the read
  short, as what it skipped is unknown. Telling zeros from data reads at
  most `max_metadata` bytes, and what is left unread is reported: a TIFF
  with a larger zero gap reports it even after a clean write. (#46)

#### The model

- `Exif`: IFDs (`Ifd`, `IfdKind`) of entries (`Entry`) holding `Value`s of
  every TIFF and Exif type, including UTF-8 (129), with exact rationals and
  `Value::Unknown` for unknown types. Equality compares content, not layout.
  SubIFDs are numbered canonically, so the numbers survive a write. A model is
  built with `Exif::new` or `Exif::with_byte_order`, and an IFD put in with
  `Exif::insert_ifd`, the counterpart of `remove_ifd`: one of `Ifd::new`, or a
  SubIFD under another IFD than IFD0 from `Ifd::sub_ifd`. A page or a SubIFD
  can have its own Exif, GPS and Interoperability IFDs, as in a multi-page
  TIFF or a DNG: `IfdKind::Exif(Owner)` and the like name whose they are, and
  `IfdKind::EXIF`, `GPS` and `INTEROP` are IFD0's. Each is read, written under
  its owner and stripped like IFD0's. `Exif::get` and the typed accessors read
  IFD0's set; `Exif::get_in` reads another's, as
  `get_in(IfdKind::Exif(Owner::Chain(2)), tag::DATE_TIME_ORIGINAL)`, and
  `Exif::copies` and `Exif::remove` cover every set. A set's `UNICODE` text is
  read and converted as its own `ExifVersion` says, else IFD0's (raising
  IFD0's across 3.0 converts a set that follows it, as it does IFD0's), and a
  MakerNote's `OffsetSchema` is kept in its own set's Exif IFD. (#19)
- `Tag`, `Namespace` and `TagInfo`, generated from `data/tags.toml`: the
  IFD0/IFD1, Exif, GPS and Interoperability tags up to Exif 3.1, checked
  against CIPA DC-008-2026, and the TIFF 6.0 tags that describe how pixels
  are stored, with value enums such as `Orientation`. Each tag has a
  `Category` (layout, image, capture, device, time, location, person,
  rights, description, embedded, vendor, structure), and
  `TagInfo::is_personal` marks the tags that can identify a person. `TagInfo`
  is read through methods, so its representation can change. (#14)
- Standard traits: `Tag` parses from its name (`FromStr`, `UnknownTag`);
  `IfdKind`, `DiagnosticKind` and `Version` display (`IFD0`, `GPS IFD`,
  `Exif IFD of IFD2`; `3.1`), and diagnostics name IFDs that way; `Type`
  converts from and to its `u16` id, and `DevelopmentType` from and to its
  SHORT. `Version`'s minor is in hundredths, as `ExifVersion` writes it (2.3
  is `Version::new(2, 30)`), so versions order as decimals.
  `container::Format::detect` tells a file's format from its first bytes.
  (#16)
- Typed access through typed keys: the `tag` module has a `TagOf<T>` for
  every known tag, named as its `Tag` constant, with the type its value
  reads and writes as
  (`tag::ORIENTATION` is an `Orientation`, `tag::USER_COMMENT` an
  `EncodedText`, `tag::LENS_SPECIFICATION` a `[Rational; 4]`), generated
  from the tag table. `Exif::get` and `Exif::set` take one, so a value of
  the wrong type does not compile, and `TagOf::new` makes one for any other
  tag. Values decode and encode with the model's `value::Context` (byte
  order, `UNICODE` form) through `Decode` and `Encode`, which every
  `FromValue` and `IntoValue` type gets, so encoded text, `Copyright`,
  `CfaPattern` and `LearningPolicy` are read like any value. `Exif::set`
  picks the field type from the tag table and checks the value, and takes
  what stands for one (`&str` for text, a whole number for a rational).
  UTF-8 text and Exif 3.0+ tags raise `ExifVersion` to `"0300"`. A
  getter's `ValueError` converts to `Error::Value`, so `?` works in a
  function returning `exifkit::Result`, and `ValueError::with_tag` makes
  it an `Error::InvalidValue` naming the tag. (#16, #48)
- Every lookup names where it looks, so what is read is what is edited:
  `Exif::get` and `Exif::entry` read the IFD the spec places a tag in,
  where `Exif::set` and `Exif::insert` write it, and never another IFD.
  A misplaced copy, or another image's (IFD1, a later page), is read with
  `Exif::get_in`, or found with `Exif::copies` and read with
  `Exif::decode`. `Exif::remove` removes every copy, as `copies` lists
  them, and `Exif::remove_in` one IFD's, without creating it. Lookups and
  removals take a `Tag` or a typed key alike (`exif.entry(tag::ARTIST)`). The values made of several tags (`DateTime`, `Gps`,
  `Exif::exposure_time` and `f_number`) read the main image: IFD0 and the
  Exif IFD. (#48)
- `Value::strings` returns every string an ASCII or UTF-8 value holds,
  where TIFF lets one value hold several separated by NUL
  (`"Jane Roe\0Ann Lee\0"`); `Value::text` returns only the first. Empty
  strings (the terminator, padding, runs of NULs) are skipped, and bytes
  that are not UTF-8 are replaced, so no string is lost. A text value's
  `Display`, and so `Entry::display_value`, shows every string, separated
  by `, `, with control characters escaped (`\u{1b}`), since bytes after
  the first NUL are often junk. `Entry::display_value` shows `Copyright` as
  its parts (`Jane Roe; editor: Ann Lee`). (#31) `EncodedText::strings`
  does the same for `UserComment` and the GPS text tags, whose `text`
  stops at the first NUL too: every string, `UNICODE` text split on
  U+0000, trailing blanks trimmed; `None` for JIS. (#45)
- `DateTime`, `Offset` and `SubSec`, merged from and written to the sub-second
  and offset tags; a `DateTime` is built in two checked steps,
  `DateTime::date(2026, 12, 12)` then `at(14, 30, 0)`, each `None`
  out of range, with `with_subsec` and `with_offset` for the rest; `Gps` with
  latitude, longitude and altitude, and the measurements their ASCII
  references qualify: `speed` (`Speed`, `SpeedUnit`), `track`,
  `image_direction` and `destination_bearing` (`Direction`, `NorthReference`),
  `destination_distance` (`Distance`, `DistanceUnit`), `destination_latitude`,
  `destination_longitude` and `destination_coordinates`, `status`
  (`GpsStatus`), `measure_mode` (`GpsMeasureMode`) and `differential`. A
  coordinate reference is read by its first letter, and a missing, empty or
  non-text one is taken as north or east; the destination's references have no
  default in the spec, so they are taken the same way. A unit or north
  reference must be one letter: missing or empty, it is the spec's default
  (kilometers, true north); not text, a `ValueError::WrongType`; another
  letter or longer text (`"km"`), `ValueError::Invalid`. A status or
  measurement mode the spec reserves is kept as `Other`. Types whose name
  alone would be vague take a `Gps` prefix (`GpsStatus`, `GpsMeasureMode`,
  `GpsDifferential`); `EncodedText` for `UserComment` and the GPS text tags;
  `Copyright`. `UNICODE` text is UTF-8 in a model declaring Exif 3.0 or higher
  (as Exif 3.0 defines it; UTF-16 written by older tools is still read) and
  UTF-16 below (`UnicodeForm`). `EncodedText::new` builds a value with
  non-ASCII text as UTF-8; setting it, or non-ASCII text, on an encoded-text
  tag with `Exif::set` raises the model to 3.0 (inserting the value with
  `Exif::insert` does not). Raising a model across 3.0, by `set`, by setting
  `ExifVersion` or by `merge`, rewrites its UTF-16 `UNICODE` text as UTF-8;
  text a NUL would cut short is refused.
- Exif 3.1's typed values: `LearningPolicy` for `LearningOptOutIn`
  (`LearningUsage`, `LearningIntention`), its SHORTs in the block's byte
  order, and `DevelopmentType`
  (`DevelopmentCharacteristic`, `DevelopmentDifference`). A
  `LearningOptOutIn` that breaks the spec's rules is reported as
  `DiagnosticKind::InvalidValue` and kept. (#16)
- Typed values for tags packed into bits, bytes or SHORTs, each keeping
  the values the spec does not define so it writes back as read: `Flash`
  (whether it fired, `FlashReturn`, `FlashMode`, no flash function,
  red-eye reduction, and the reserved bits), `ComponentsConfiguration`
  (`ColorComponent` per byte), `YCbCrSubSampling` (4:2:2, 4:2:0 or the
  two numbers) and `CfaPattern` (`CfaColor` per filter), its sizes in
  the block's byte order (sizes written in the other byte order, as Nikon
  does, are read too, and setting the pattern again writes them in the
  block's order). A `Flash` entry displays decoded (`Flash: Flash fired;
  Auto mode`).
- `GPSDifferential` has the value enum `GpsDifferential`, so, as for every
  tag with one (`GPSAltitudeRef`, say), `Exif::set` refuses the values the
  spec reserves and its entries display decoded (`GPSDifferential:
  Differential correction applied`).
- Units: `TagInfo::unit` gives a tag's `Unit`, and `Entry::display_value`
  (and so an entry's `Display`) shows its value in it (`ExposureTime: 1/250
  s`, `FNumber: f/7.1`, `LensSpecification: 24-70 mm f/2.8`), APEX values
  converted, and the values the spec reserves shown as what they mean
  (`SubjectDistance: infinity`, `Humidity: unknown`). `value::apex`
  converts APEX time and aperture values; `Exif::exposure_time` and
  `Exif::f_number` fall back to them. (#16)
- Exif Annex H: `TagInfo::rank` gives each tag its post-processing `Rank`
  (Tables 64-67), and `Exif::prepare_for_metadata_edit` and
  `prepare_for_image_edit` (with an `ImageEdit`) apply the rules after an
  edit: the time of the last edit and the editing software are recorded,
  and an image edit drops what describes the old pixels (dimensions,
  subject area, thumbnail). (#16)
- Editing: `Exif::insert`, `remove`, `ifd_mut`, `remove_ifd` and
  `set_thumbnail`; `Ifd::insert`, `remove`, `retain` and `clear_duplicates`.
  Tags the writer computes (pointers, data offsets, `OffsetSchema`) are
  refused.
- `Exif::retain` filters entries across every IFD and returns how many it
  removed; image data offsets and lengths are always kept. `Exif::strip`
  removes groups named by `Strip` (`LOCATION`, `TIME`, `DEVICE`, `PERSON`,
  `RIGHTS`, `DESCRIPTION`, `CAPTURE`, `EMBEDDED` (XMP, IPTC and Photoshop
  image resources in TIFF tags), `MAKER_NOTE`, `PERSONAL`, `THUMBNAIL`,
  `UNKNOWN`, `ALL`), never how the pixels are stored and shown. A thumbnail that was not extracted goes too, its bytes zeroed
  where IFD1 gives its offset and length. A raw file needs its Make, Model
  and MakerNote to decode, so strip one with
  `Strip::ALL - Strip::DEVICE - Strip::MAKER_NOTE`. (#14)
- `Exif::merge` copies another model's metadata in, leaving out what
  belongs to the file holding the pixels (layout tags, IFD1 and later
  IFDs, the MakerNote, unknown IFD0 tags), keeping the target's own
  orientation, color and resolution, and never lowering its `ExifVersion`
  (a copied UTF-8 value raises it, as `set` does): read a re-encoded file,
  merge the original's metadata into it, and write. A tag of IFD0 or the
  Exif IFD goes where the spec places it, as `set` puts it, so `get` reads
  it, and the target's misplaced copy goes. (#14, #48)

#### Writing

- `ExifWriter` writes into JPEG, TIFF, PNG, WebP, HEIF and JPEG XL files, in memory
  (`write`) or streamed (`write_stream`, which copies image data through
  without holding it), and encodes bare Exif blocks (`encode`,
  `encoded_len`). Only the Exif data changes, as a minimal diff of the
  file's own block: unchanged values, the MakerNote and data the model does
  not understand keep their offsets. On 122 real files, ExifTool reads an
  edited file exactly like the original apart from the edit.
- Removed values are zeroed, and so is the data of a removed reference (an
  unextracted thumbnail, strips), however it was removed. Where an IFD
  repeats a reference with more offsets than lengths, only the first pair
  has a known extent, so the other offsets' data stays.
  `ExifWriter::preserve_unreferenced(false)` zeroes that too, and every
  other byte of the old block the model does not reference, such as data
  an earlier tool unlinked but left behind: for redaction. It also loses
  vendor data that only the MakerNote's own offsets reach, so drop the
  MakerNote when redacting. (#25)
- Writing in the other byte order (`ExifWriter::byte_order`,
  `ByteOrder::opposite`), or merging from a model in it, converts the
  numbers inside UNDEFINED values too: `LearningOptOutIn`, `OECF`,
  `SpatialFrequencyResponse`, `CFAPattern`, `DeviceSettingDescription`,
  `SourceExposureTimesOfCompositeImage`, and UCS-2 `UserComment`,
  `GPSProcessingMethod` and `GPSAreaInformation`, that text stored as BYTE
  too, as some writers do. A value that does not follow its tag's layout is
  kept as stored. (#16)
- `MakerNotePolicy` (`Anchor`, `RequireAnchored`, `Move`, `Drop`): the
  MakerNote keeps its offset; when it moves, `OffsetSchema` records how far.
  Each image's MakerNote (IFD0's, a page's, a SubIFD's) is tracked apart:
  kept in place, or moved with the move recorded in its own Exif IFD. Of
  two whose bytes overlap, IFD0's keeps its place. (#53) One that overlaps
  image data cannot keep its place over it.
- Every IFD is linked from IFD0 through IFDs the model holds: a model
  built by hand with a page whose predecessor is missing, an Exif, GPS or
  Interoperability IFD whose page, IFD1 or SubIFD is, or a SubIFD whose
  parent is, is refused with `Error::UnlinkedIfd` naming it, rather than
  written with empty IFDs made up to link it (an empty page is a broken
  TIFF). Only IFD0, IFD1 for a thumbnail and an Interoperability IFD's Exif
  IFD are made up when missing. (#49)
- A TIFF file is rewritten only from metadata read from it: a model from
  another file, or without the file's image data references, is refused
  rather than copying the image from the wrong offsets. So is one whose read
  stopped at a limit (`Error::LimitExceeded`), which lacks what lay past it,
  a later page or a SubIFD's image among them.
- JPEG checks the 64 KiB APP1 limit, keeps the MPF index valid, and
  removes every Exif segment but the one it writes: a later copy, which
  readers do not take, would keep what the model no longer holds. (#33) PNG
  recomputes CRCs. WebP converts simple files to VP8X. A raw format keeps its
  magic number. A JPEG XL file with JPEG reconstruction data keeps its Exif
  size, so `djxl` can still rebuild the original JPEG.
- HEIF: the new payload takes the Exif item's place, and every offset past
  it moves with the data: the other items' `iloc` entries (widened when an
  offset outgrows its field), a track's `stco`/`co64` chunk offsets (an
  animated AVIF), and the size of every box around it. A file without Exif
  gets a new item, linked to the primary image, its data in a new `mdat`
  at the end; removing Exif removes the item, its references and its data,
  so adding and then removing it gives back the original file, byte for
  byte but for two things a removal does not undo: an `iref` box that held
  no references before goes with the last one, and an `iloc` widened for
  the new item (an item id past 65535, say) stays wide. Data another item
  or a track also uses is never freed or overwritten: such a write is
  refused, as is a fragmented file (`moof`), whose offsets are outside
  `moov`. Edited
  files keep their pixels (libheif), open in Apple's ImageIO with the new
  values, and get no new `exiftool -validate` warnings. (#15)

#### Containers

- `container::exif`, `xmp` and `icc_profile` return a file's Exif block, XMP
  packet and ICC profile: for HEIF, the XMP `mime` item and the primary
  image's `colr` profile, and for CR3 the XMP `uuid` box (its Exif data is
  in several blocks, so `container::exif` refuses it). From a JPEG, PNG,
  WebP or JPEG XL file cut short
  they read a payload as far as it goes; a compressed one (a JPEG XL `brob`
  box, a PNG `iCCP` or compressed text chunk) cut short cannot be inflated
  and gives none, as does a TIFF value cut short.
- `container::blocks` lists every metadata block of a JPEG, PNG, WebP,
  JPEG XL, HEIF or TIFF file, and `container::retain_blocks` removes every
  block a predicate does not keep. A WebP's chunks and a JPEG XL file's
  boxes are listed but those that make up the image; a chunk or box the
  spec does not name is `BlockKind::WebPChunk` or `BlockKind::JxlBox`, a
  `brob` box listed by the type it compresses. Stripping a WebP keeps its
  RIFF size and `VP8X` flags in step; a JPEG XL file's JPEG reconstruction
  data (`jbrd`) goes with the first Exif or XMP box, whose segment it
  records. A HEIF file's metadata items are listed one block per extent
  (Exif, XMP, and other `mime` and `uri ` items as `BlockKind::HeifItem`),
  and an item goes whole, with its `iinf`, `iloc`, `iref` and `ipma`
  entries and its data, as removing Exif takes an Exif item; its ICC
  profile, a `colr` property, is listed but stays. (#40, #41)
  Only the Exif block a reader takes is `BlockKind::Exif`; another, such as a
  second JPEG Exif segment, is `BlockKind::DuplicateExif`, so keeping Exif
  keeps no stale copy. (#33)
  `BlockKind::is_rendering` keeps what the image needs to render: ICC, JFIF
  without its thumbnail, Adobe, and the PNG color, transparency and animation
  chunks. A JPEG's MPF segments go with the images they index, or are
  updated when they stay; in a TIFF file only the rejected copy of a tag goes. (#14)
- `container::remove_exif` removes only the Exif data, from every format
  but TIFF and CR3.
- Each has a stream version (`exif_from`, `blocks_from`, `retain_blocks_stream`, …)
  that reads only what the slice version would.

#### Integrations

- `serde`: `Serialize` and `Deserialize` for the model (`Exif`, `Ifd`,
  `Entry`, `IfdKind`), values (`Value`, rationals, `DateTime`, `Altitude`,
  the other GPS measurements (their unit, north, status and mode enums as
  variant names, not the letters the tags hold), `EncodedText`,
  `Copyright`, `Flash` (as its SHORT), `ComponentsConfiguration`,
  `YCbCrSubSampling` (as its two SHORTs), `CfaPattern` (checked) and the
  value enums such as `Orientation`, as the numbers the tags hold),
  tags (`Tag`, `Namespace`, `Category`), diagnostics and container blocks.
  A model serializes its content, not where things sat in the source. One
  deserialized is refused if a read could not give it and the writer could
  not place it (two IFDs of a kind, a tag in another IFD's namespace, an IFD
  with a parent it cannot have, one the writer refuses as unlinked, such as
  an Exif, GPS or Interoperability IFD whose owner it lacks or a SubIFD
  whose parents loop), and is sorted as a read leaves it. `Offset` and
  `SubSec` are the text the tags hold (`"+09:00"`, `"05"`), and only that
  exact text is read back. In a text format a NaN or infinite float is its bit
  pattern in hex, so it survives with its payload; a binary format carries the
  float itself. An `EncodedText`'s encoding must match the prefix its bytes
  would carry; the text itself is not checked, since a read keeps bytes its
  encoding does not allow (an `Ascii` comment with byte 255, say).
- `jiff`: conversions between `DateTime` and `jiff`'s `civil::DateTime`,
  `Timestamp` and `ZonedDateTime` (the last two need the offset, else
  `ValueError::NoOffset`), and between `Offset` and `tz::Offset`. A
  conversion that would lose something fails (a year past 9999 with
  `ValueError::OutOfRange`), except that `civil::DateTime`, having no
  offset, leaves it out, a `ZonedDateTime`'s time-zone name is not
  recorded (only its offset), and a leap second becomes 59, as in `jiff`.
  `SubSec::from_nanos` gives the fewest digits.
- Both build without `std`.

#### Tooling

- Fuzz targets (`read_any`, `tiff_parse`, `roundtrip`, `write`,
  `tag_lookup`), a `no_std` build, and CI for every feature alone.
- A real-world sample corpus (`data/fixtures.toml`, downloaded by
  `cargo xtask fixtures`) with ExifTool goldens: exifkit matches ExifTool on
  every compared tag, every sample survives a write, bytes outside the Exif
  data are unchanged, and `exiftool -validate` reports no new warnings after
  an edit.
- Examples: `dump`, `summary`, `edit`, `redact` and `shift_time`, with
  `anyhow` for errors. (#16)
- Benchmarks against kamadak-exif and little_exif (`bench/`): reading,
  editing, encoding, removing and displaying Exif, on JPEG, TIFF, raw,
  PNG, WebP and JPEG XL samples. (#16)
