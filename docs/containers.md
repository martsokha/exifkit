# Containers

Status: draft

How each format stores Exif, how we find it and how we replace it. The
same rule applies to every format: **change only what you must, and
copy every other byte through untouched.**

All container code obeys the [safety model](architecture.md#safety-model).
Every length read from the file is checked against the remaining input,
and every loop has an upper bound.

## Implementation status

Reading and writing are implemented for JPEG, TIFF, PNG (reading includes
`png-legacy`), WebP and JPEG XL in `src/container/`; `Exif::write_into` and
`remove_exif` are the entry points (`src/write/file.rs`). HEIF is detected but
returns `Error::Unsupported` until the rest of M3. Each scanner works over an internal
`Input` trait, implemented for byte slices and for `Read + Seek` streams,
so `Exif::read` and `Exif::read_from` share one code path and fuzzing
checks that they agree. `container::locate` exposes where the payload is
(`Located { format, exif: Option<Range<u64>>, encoding }`) for callers
who want the raw bytes.

What we do differently from this design:

- **JPEG:** an APP1 that declares more bytes than the file has is read up
  to the end of the file, with `TruncatedContainer` (Severity::Error).
- **PNG:** CRCs are checked only for the chunk that carries Exif, which
  is a warning on mismatch. When an `eXIf` chunk and a legacy raw profile
  are both present, the `eXIf` chunk wins (`DuplicateExif`).
- **TIFF streams:** the TIFF parser reads through `tiff::Reader`, which is
  backed by a slice (zero-copy) or by `Paged`, a stream read on demand
  through a 1 MiB page cache. `read_from` walks a TIFF file in place,
  reading only IFDs, values and the thumbnail, and charging the allocation
  budget before each read. The writer's plan reads its source through the
  same `Source` view and emits strips and tiles as copy ranges, so
  `write_stream` never holds a TIFF's image data either.
- **Writing TIFF** doesn't use a separate append strategy. A TIFF file is
  its own TIFF block, so the writer's minimal-diff layout (with the file
  as the source) keeps image data in place and only rewrites metadata.
  This works for TIFF-based raw files too, and is verified on DNG.
  `remove_exif` refuses TIFF, since its metadata is the file's structure.
- **JPEG:** an Exif block over 65,527 bytes is `Error::TooLarge`. We never
  shrink it silently. Duplicate Exif APP1 segments are kept on write (only
  the first is replaced) and removed by `remove_exif`, including those
  after the scan or between the scans of a progressive JPEG (up to EOI). MPF offsets are
  patched only when the Exif segment changes size behind the MPF
  segment.
- **PNG:** writing keeps a single `eXIf`. Extra `eXIf` chunks and the
  legacy raw-profile Exif chunks are removed, because they would
  contradict the new data.
- **WebP:** a simple file is converted to VP8X with the canvas size from
  the bitstream. If the bitstream gives no canvas size, the result is
  `Error::Unsupported`. `remove_exif` clears the flag but keeps VP8X.
- **Streaming:** each format's writer builds a list of pieces (ranges
  copied from the original, plus new bytes) by walking the structure
  through the same `Input` trait the reader uses. `write_into` and
  `remove_exif` run it over a slice, `write_stream` over a `Read + Seek`,
  so both give identical output (checked on the corpus and by the
  `write_into` fuzz target). Planning reads only marker and chunk headers,
  Exif headers, the MPF segment, text-chunk keywords, the `VP8X` flags and
  the first bytes of a WebP bitstream, except in a JPEG: there it also
  searches the scan data for the markers after it, up to EOI, reading each
  byte once (in 64 KiB blocks). So `write_stream` reads a JPEG twice, once
  to plan and once to copy it, and other formats about once. The plan is
  made in a single walk, which also finds the writer's source block. The
  file's own Exif block is read as
  the writer's source only if this build can decode it, at most 64 MiB of
  it (`Limits::max_metadata`), growing as bytes arrive rather than preallocated
  from a length field. A `brob` block is decompressed straight from the
  stream, output capped at the same limit. A TIFF file is its own Exif
  block, read on demand (see "TIFF streams").
- **Raw formats:** Olympus ORF (`IIRO`, `MMOR`, `IIRS`) and Panasonic RW2
  (`IIU\0`) are TIFF structures under their own magic number. They are
  detected as `Format::Tiff`, and `write_into` keeps the file's magic.
  RW2 also embeds a full JPEG preview (`JpgFromRaw`) with its own Exif;
  exifkit reads the file's own IFDs, not the preview's.
- **XMP and ICC:** `container::xmp` and `container::icc_profile` return
  them as stored. JPEG: the APP1 XMP packet (Extended XMP is not merged)
  and the APP2 `ICC_PROFILE` segments joined in order (a missing or
  repeated segment is `Error::Malformed`). TIFF: IFD0 tags 0x02BC and
  0x8773. PNG: `iTXt` `XML:com.adobe.xmp`, then (with `png-legacy`)
  ImageMagick's `Raw profile type xmp`, and `iCCP` (needs `inflate`).
  WebP: the `XMP ` and `ICCP` chunks. On the corpus, 54 XMP packets and 38
  ICC profiles match `exiftool -b` byte for byte.
- **Verified on the corpus:** writing back changes no byte outside the
  Exif data (`remove_exif` of the original equals `remove_exif` of the
  rewrite, on 120 files). `exiftool -validate` reports no new warnings
  after an edit, on 135 files.

## Metadata blocks and stripping

`container::blocks` lists every metadata block of a JPEG, PNG or TIFF
file by kind and byte range, changing nothing; `container::strip`
removes every block a `keep` predicate does not keep, and returns the
blocks it removed. The usual predicate is `BlockKind::is_rendering`,
which keeps what the image needs to render; what it keeps and drops per
format is below. A block inside a removed one (a JFIF thumbnail in its
segment) goes with it. The check after a strip is a check of the list, and
the list covers everything a strip can remove, so a caller that verifies
its output fails closed.

- **JPEG:** every APP*n* and COM segment, up to EOI (between the scans of
  a progressive JPEG too), then the bytes after EOI as a `Trailer`:
  secondary MPF images, an appended video. Kept: the JFIF APP0 without
  its thumbnail, ICC APP2, Adobe APP14 and every structural segment.
  Dropped: a thumbnail inside the JFIF segment
  (listed as its own block; the segment is rewritten as its bare 16-byte
  header with a 0×0 thumbnail), the JFXX APP0 (a thumbnail extension), XMP
  and Extended XMP, Exif, MPF (with the images after EOI it indexes, so no offset
  is left dangling), APP3–APP13 (Ducky, Photoshop/IPTC), APP15, other
  APP*n*, COM, and the trailer. Thumbnails go because they show the image
  as it was before any edit to its pixels.
- **PNG:** every ancillary chunk, then the bytes after IEND. Kept: the
  critical chunks, `iCCP`, and `tRNS gAMA cHRM sRGB sBIT bKGD pHYs cICP
  mDCv cLLi acTL fcTL fdAT`. Dropped: `eXIf`, text chunks (XMP and raw profiles included), `tIME`,
  and any other or unknown ancillary chunk.
- **TIFF:** the XMP (0x02BC), IPTC (0x83BB), Photoshop (0x8649) and ICC
  (0x8773) tags of every page, the Exif IFD and the SubIFDs, and the Exif
  and GPS IFDs (their entry tables). A strip removes the first three from
  every IFD and rewrites the file through the model, as `write_into` does;
  a file with an Exif or GPS IFD must keep Exif, its own structure.
- **Exif** is not a rendering block, so the usual policy drops it. In a
  JPEG or PNG file the orientation goes with it: to keep it, keep Exif in
  the predicate, then reduce Exif to what you need before writing it back.
  In a TIFF file the orientation is in IFD0, the file's structure, and
  always stays; a strip that would drop its Exif or GPS IFD is refused.
- JPEG and PNG blocks are cut out byte for byte: the output is the input
  without the removed ranges, apart from the JFIF header's length and
  thumbnail size. On the corpus, every stripped JPEG decodes
  to the same pixels, and ExifTool finds no EXIF, XMP, IPTC, Photoshop,
  MPF or comment left.
- WebP, JPEG XL and HEIF are `Error::Unsupported` for now.

## Summary

| Format     | Where Exif lives                                        | Prefix before TIFF header        | Max payload        | v1 read | v1 write |
|------------|---------------------------------------------------------|----------------------------------|--------------------|---------|----------|
| JPEG       | APP1 segment                                            | `Exif\0\0` (6 bytes)             | 65 527 bytes TIFF  | ✓       | ✓        |
| TIFF / raw | The file **is** the TIFF structure                      | n/a                              | 4 GiB              | ✓       | TIFF ✓, raw ✗ |
| PNG        | `eXIf` chunk (legacy: `zTXt`/`iTXt`/`tEXt` raw profile) | n/a                              | 2³¹−1              | ✓       | ✓ (`eXIf` only) |
| WebP       | `EXIF` chunk in RIFF, requires `VP8X`                   | n/a (**quirk:** sometimes `Exif\0\0`) | 4 GiB          | ✓       | ✓        |
| HEIF/AVIF  | `Exif` item in `meta`; data in `mdat`/`idat` via `iloc` | 4-byte BE offset to TIFF header  | 4 GiB              | ✓       | ✓ (M3)   |
| JPEG XL    | `Exif` box (or `brob` wrapping it) in the BMFF container | 4-byte BE offset to TIFF header | n/a                | ✓       | ✓        |

Format detection (`detect`) uses magic bytes only: `FF D8 FF`;
`II*\0` / `MM\0*`; `\x89PNG\r\n\x1a\n`; `RIFF????WEBP`; `????ftyp` +
brand (`heic`, `heix`, `mif1`, `msf1`, `avif`, `avis`, …); `\0\0\0\x0CJXL
\r\n\x87\n` (container) or `FF 0A` (bare codestream, which cannot hold
Exif).

## JPEG

**Read**

- Walk the markers from SOI. Read each segment's 2-byte length and skip
  it. Skip fill bytes (`FF FF …`). TEM, RST0–7, SOI and EOI have no
  length field.
- **Past SOS, up to EOI.** Metadata usually comes before the scan, but an
  Exif APP1 may follow it, or sit between the scans of a progressive
  JPEG, and other readers find it there. So the walk goes on through the
  entropy-coded data: there `FF 00` is a stuffed data byte and RST0–7
  belong to the scan, so any other `FF xx` is a real marker. The data is
  read in 64 KiB blocks. An Exif APP1 found there is reported as
  `ExifAfterImageData`, and used only if there is none before the scan
  (otherwise it is a `DuplicateExif`). This reads the whole file, so
  `ReadOptions::scan_image_data(false)` turns it off: `read_from` then
  reads only the marker headers before SOS. Data after EOI (secondary
  MPF images) is not this image's and is not walked.
- The first APP1 whose payload starts with `Exif\0\0` is the Exif block.
  **quirk:** also accept `Exif\0\xFF` and `Exif` followed directly by the
  TIFF header, and report a diagnostic.
- If there is more than one Exif APP1: use the first and report a
  diagnostic. The others are preserved on write, unless the caller sets
  `WriteOptions::dedupe_exif`, which drops them.
- Other things we may meet: XMP APP1 (`http://ns.adobe.com/xap/1.0/\0`),
  Extended XMP APP1, ICC APP2 (`ICC_PROFILE\0`), MPF APP2 (`MPF\0`) and
  Photoshop APP13. We preserve all of them unchanged and expose them as
  `Located::siblings` for callers who want the raw bytes.

**Write**

- Replace the payload of the existing Exif APP1 in place. If the only
  one is after the scan, drop it and write the new one in the usual place
  instead. If there is none, insert a new APP1 **right after SOI, or right after APP0 JFIF**
  if one is there (JFIF requires APP0 to come first). The Exif spec says
  "immediately after SOI", so for files with JFIF we break that rule and
  keep JFIF's.
- **Size limit:** a segment length is a u16 that counts its own 2 bytes,
  so the payload can be at most 65 533 bytes. Subtracting the 6-byte
  `Exif\0\0` prefix leaves at most 65 527 bytes of TIFF. Above that, we
  first try a compact layout and dropping the thumbnail, **if**
  `WriteOptions::shrink_to_fit` allows it. Otherwise we return
  `Error::TooLarge`. We never write a truncated or wrapped length. There
  is no standard way to split Exif across several APP1 segments, and we
  will not invent one.
- **MPF:** the MPF segment (APP2) records each image's size and offset.
  The offsets of the secondary images (a depth map, a gain map) are
  relative to the MPF header, so they move only by what changes between
  the MPF segment and them: nothing when the Exif segment comes first, as
  it usually does. The primary image's entry (offset 0) records its size
  from SOI to EOI, which changes by every byte the write adds or removes.
  Both are patched when they change; an MPF segment we cannot parse is
  copied unchanged, and a primary size that would go out of range stays
  as it was.

## TIFF (and TIFF-based raw files)

**Read:** The file is the TIFF structure itself, so the Exif reader runs
directly on the file through `Read + Seek`, without reading the image
strips or tiles. SubIFDs (0x014A) are walked so that DNG and NEF
previews are found. Raw files (DNG, CR2, NEF, ARW, ORF, RW2, PEF) are
read this way. Formats that only *look* like TIFF need a small adapter:
RW2 uses magic 0x55, ORF uses `IIRO`/`MMOR`, and CR3 is ISOBMFF, not
TIFF, so it is out of scope for v1.

**Write (TIFF only):** use the **append** strategy. Write the changed
IFDs (and their value data) to the end of the file, then update the
IFD0 offset in the header, or update the pointer from the parent IFD.
Strips, tiles and untouched IFDs are never moved, so their offsets stay
valid. The old IFDs become unreferenced space. `WriteOptions::compact`
rewrites the whole file instead (a later milestone). We refuse to write
raw formats (`Error::Unsupported`) until there is a test corpus, because
vendor IFDs often contain absolute offsets that we do not track.

## PNG

**Read**

- Check the signature, then walk the chunks: a 4-byte length (at most
  2³¹−1), the type, the data and a CRC. Verifying the CRC is optional
  (`ReadOptions::verify_crc`); a mismatch produces a diagnostic.
- Use the `eXIf` chunk. The PNG 3rd edition allows it either before or
  after IDAT, but at most once. **quirk:** some writers put `eXIf` after
  IDAT. We read it there too.
- **Legacy (feature `png-legacy`):** look for `zTXt`/`iTXt`/`tEXt` with
  the keyword `Raw profile type exif` or `Raw profile type APP1`. The
  text is `"\nexif\n<len>\n<hex lines>"`, and the hex decodes to
  `Exif\0\0` + TIFF data. Compressed chunks are inflated with
  `miniz_oxide`, with the output capped by `Limits`.

**Write**

- Replace the existing `eXIf` chunk, or insert one **before the first
  IDAT** (`PngPlacement::BeforeIdat`, the default and the most
  compatible placement), then recompute its CRC. The CRC32 table is
  computed in a `const` block, so no dependency is needed.
- Legacy raw-profile chunks that contain Exif are **removed** when we
  write `eXIf` (`WriteOptions::remove_legacy`, on by default). Otherwise
  readers disagree about which copy wins.
- XMP in `iTXt` `XML:com.adobe.xmp` may repeat Exif fields
  (`exif:`/`tiff:` namespaces). We **do not** edit XMP in v1. We document
  the precedence problem and expose the XMP blob as a sibling, so a
  caller can handle it. (`little_exif` strips the `exif:` attributes
  from XMP. We may add a similar opt-in helper once there is an XMP
  companion crate.)

## WebP

**Read:** The file is `RIFF <size> WEBP`, then a sequence of chunks
(FourCC, u32 LE size, data padded to an even length). Use the `EXIF`
chunk. **quirk:** some writers prefix it with `Exif\0\0`, which we
detect and skip.

**Write**

- The `EXIF` chunk is only allowed in the extended format (`VP8X`). The
  chunk order is: `VP8X`, `ICCP`, `ANIM`, the image data (`ALPH`/`VP8 `/
  `VP8L`/`ANMF`…), then `EXIF`, then `XMP `.
- A simple-format file (with a plain `VP8 ` or `VP8L` chunk) has to be
  converted to extended. That means writing a `VP8X` chunk with the
  canvas size, which we read from the bitstream header:
  - `VP8 ` (lossy): the keyframe header at byte 6 holds 14-bit width
    and height.
  - `VP8L` (lossless): after the 0x2F signature byte come 14-bit
    width−1 and height−1.
  - If there is an `ALPH` chunk, also set the alpha flag.

  `little_exif` cannot convert lossy files, but we can.
- Set the EXIF flag (bit 3) in `VP8X`, place the chunk after the image
  data and before `XMP `, keep the padding, and update the RIFF size.
  Removing the Exif chunk clears the flag. We do **not** convert back to
  the simple format.

## HEIF / HEIC / AVIF (ISOBMFF)

**Read**

- Parse the top-level boxes: `ftyp`, then `meta` (a FullBox) containing
  `hdlr` (`pict`), `iinf` (`infe` v2/v3 entries), `iloc` (v0–2;
  `offset_size`, `length_size`, `base_offset_size` and `index_size` can
  each be 0, 4 or 8), `iref` and `idat`.
- Find the `infe` with `item_type == "Exif"`, then its `iloc` extents.
  `construction_method` 0 means a file offset and 1 means an offset into
  `idat`. Construction method 2 (item offset) is unsupported, and we
  report a diagnostic.
- Join the extents. The payload starts with a **u32 BE
  `exif_tiff_header_offset`**, followed by that many bytes (usually
  `Exif\0\0` or nothing) and then the TIFF header.
- Use `iref` `cdsc` to find which image the Exif describes. If there are
  several Exif items, prefer the one linked to the primary item (`pitm`).

**Write (milestone M3)**

- Strategy: **append.** Write the new payload in a new `mdat` box at the
  end of the file, change the Exif item's `iloc` entry to a single
  extent pointing at it, and leave the old bytes as unreferenced space.
  The `meta` box's own size does not change unless the `iloc` field
  widths have to grow. If they do, `meta` gets bigger, and every
  absolute `iloc` offset pointing past it must shift by the size change
  (including the offsets of other items, and `base_offset`s). The layout
  planner handles that shift.
- If there is no Exif item, add an `infe` (with a new item id), an
  `iloc` entry and an `iref cdsc` link to the primary item. This changes
  the sizes of `iinf`, `iloc`, `iref` and `meta`, so all of them must be
  re-serialized, with the same offset-shift rule as above.
- The ISOBMFF reader is shared with JPEG XL and could later read video
  (MOV/MP4).

## JPEG XL

Implemented in `src/container/jxl.rs`, over the shared ISOBMFF box walker in
`src/container/bmff.rs` (which HEIF will reuse).

**Read:** Only the container form (boxes starting with the `JXL ` signature
box) can hold Exif. A bare codestream (`FF 0A`) has none. The `Exif` box
payload is a u32 BE TIFF header offset, then that many bytes to skip (some
writers put `Exif\0\0` there), then the TIFF block; an offset past the
payload is `DiagnosticKind::InvalidExifOffset`. A `brob` box whose first 4
bytes are `Exif` holds the same payload Brotli-compressed (`Encoding::Brotli`).
`cjxl` writes Exif this way when it transcodes a JPEG. Decompressing it needs
feature `jxl-brob` (which needs `std`), and the output is capped by
`Limits`, streamed so a Brotli bomb stops at the cap. A second Exif box is
`DuplicateExif`.

**Write:** Replace the Exif box (plain or `brob`) with a plain `Exif` box with
offset 0, or insert one before the first `jxlc`/`jxlp` box. Boxes do not
reference each other, so this is a pure splice. A bare codestream is wrapped
in a container (signature, `ftyp`, `Exif`, then the codestream in `jxlc`),
since only the container can carry Exif; `djxl` decodes the result to the
same pixels. `remove_exif` drops every Exif box.

**JPEG reconstruction data (`jbrd`):** a losslessly transcoded JPEG can be
rebuilt byte for byte by `djxl`, but only if the Exif payload has exactly
the size `jbrd` records. Checked with libjxl: one byte more or less and
`djxl` silently falls back to decoding pixels. Whether `jbrd` records an
Exif segment is read from the start of its header (the marker list, then
each APP segment's type), as libjxl's `JPEGData` fields encode it; a JPEG
transcoded without Exif records none. The recorded segment length also
gives the required box size (libjxl's `ExifBoxContentSize`: the segment
minus its marker, length and `Exif\0\0`, plus the 4-byte offset), so no
`brob` box needs decompressing to find it. So when `jbrd` records an Exif segment,
the new TIFF block is padded with zeros to the original payload size (and
the rebuilt JPEG then carries the new Exif); a bigger block is
`Error::TooLarge` rather than a silent loss of the lossless round trip.
`remove_exif` writes an empty TIFF block of that size instead of dropping
the box. Adding Exif to a transcode that had none keeps the reconstruction
(the new box is not part of it).

**XMP and ICC:** `container::xmp` returns the `xml ` box (a `brob`-wrapped one
with `jxl-brob`). The ICC profile lives in the codestream header, so
`container::icc_profile` returns `Error::Unsupported` for JPEG XL.

