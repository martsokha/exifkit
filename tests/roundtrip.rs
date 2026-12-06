//! Writing the sample corpus back: every file survives read, write, read,
//! and writing into a file leaves every byte outside the Exif data alone.

// A test harness over trusted, pinned inputs: the no-panic lints the
// library keeps for untrusted input do not apply here.
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::fmt::Write as _;

use common::{fixture, goldens, root};
use exifkit::Exif;
use exifkit::codec::{Decoder, Encoder};
use exifkit::container::{Reader, Writer};
use exifkit::ifd::IfdKind;
use exifkit::tag::{Role, Tag};
use exifkit::value::{FromValue, Value};

mod common;

/// The MakerNote's bytes, if the model has one.
fn maker_note(exif: &Exif) -> Option<&[u8]> {
    match exif.entry(Tag::MAKER_NOTE)?.value() {
        Value::Undefined(bytes) if !bytes.is_empty() => Some(bytes),
        _ => None,
    }
}

/// Where `needle` first occurs in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// What the writer cannot keep: entries of unknown type and duplicates.
fn writable(exif: &Exif) -> Exif {
    let mut exif = exif.clone();
    let kinds: Vec<IfdKind> = exif.ifds().iter().map(exifkit::ifd::Ifd::kind).collect();
    for kind in kinds {
        let ifd = exif.ifd_mut(kind);
        ifd.retain(|e| !matches!(e.value(), Value::Unknown { .. }));
        ifd.clear_duplicates();
    }
    exif
}

/// What survives writing with `source`: as [`writable`], minus data
/// references (strips, tiles, thumbnail) that point outside the source.
fn writable_with_source(exif: &Exif, source: &[u8]) -> Exif {
    let pairs = [
        (Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS),
        (Tag::TILE_OFFSETS, Tag::TILE_BYTE_COUNTS),
        (
            Tag::JPEG_INTERCHANGE_FORMAT,
            Tag::JPEG_INTERCHANGE_FORMAT_LENGTH,
        ),
    ];
    let mut exif = writable(exif);
    let kinds: Vec<IfdKind> = exif.ifds().iter().map(exifkit::ifd::Ifd::kind).collect();
    for kind in kinds {
        for (offsets_tag, lengths_tag) in pairs {
            let ifd = exif.ifd_mut(kind);
            let values = |tag| {
                ifd.entry(tag)
                    .and_then(|e| Vec::<u32>::from_value(e.value()).ok())
            };
            let Some(offsets) = values(offsets_tag) else {
                continue;
            };
            let lengths = values(lengths_tag);
            let dangles = offsets.iter().enumerate().any(|(i, &o)| {
                let l = lengths
                    .as_ref()
                    .and_then(|l| l.get(i))
                    .copied()
                    .unwrap_or(0);
                u64::from(o) + u64::from(l) > source.len() as u64
                    || u64::from(o) >= source.len() as u64
            });
            if dangles {
                ifd.remove(offsets_tag);
                ifd.remove(lengths_tag);
            }
        }
    }
    exif
}

/// Every sample survives read → write → read unchanged: with the source
/// block (image data kept in place, the MakerNote at its original offset)
/// and without it (where the model references no image data by offset).
#[test]
fn writer_round_trips_the_corpus() {
    let root = root();
    let mut paths = Vec::new();
    goldens(&root.join("tests/golden"), &mut paths);
    paths.sort();
    let external = root.join("tests/fixtures/external");
    let (mut preserved, mut compact, mut needs_source, mut anchored) = (0, 0, 0, 0);
    let mut report = String::new();
    for path in &paths {
        let rel = path
            .strip_prefix(root.join("tests/golden"))
            .expect("golden under tests/golden")
            .with_extension("");
        let Some(data) = fixture(&external.join(&rel)) else {
            continue;
        };
        let Ok((exif, _)) = Reader::new().read(&data) else {
            continue;
        };
        let expected = writable(&exif);
        let name = rel.display();
        // Strips, tiles or a thumbnail by offset: the only reason a compact
        // write (no source) may refuse.
        let data_refs = exif.entries().any(|(_, e)| {
            e.tag()
                .info()
                .is_some_and(|i| matches!(i.role, Role::DataOffset | Role::DataLength))
        });

        // With the source TIFF block (not available for decoded PNG text).
        let source = exifkit::container::locate(&data)
            .ok()
            .and_then(|(located, _)| {
                let range = located
                    .exif
                    .filter(|_| located.encoding == exifkit::container::Encoding::Raw)?;
                let start = usize::try_from(range.start).ok()?;
                let end = usize::try_from(range.end).ok()?.min(data.len());
                data.get(start..end)
            });
        if let Some(source) = source {
            let options = exifkit::codec::Encoder::new().source(source);
            match options.encode(&exif) {
                Ok(bytes) => match Decoder::new().decode(&bytes) {
                    Ok((back, _)) => {
                        preserved += 1;
                        if back != writable_with_source(&exif, source) {
                            let _ =
                                writeln!(report, "{name}: preserving round trip changed the model");
                        }
                        // Anchored: the MakerNote's bytes sit where they were,
                        // so offsets inside it still point at the right data.
                        if let Some(note) = maker_note(&exif) {
                            anchored += 1;
                            let (was, now) = (find(source, note), find(&bytes, note));
                            if was != now {
                                let _ = writeln!(
                                    report,
                                    "{name}: MakerNote moved from {was:?} to {now:?}"
                                );
                            }
                        }
                    }
                    Err(err) => {
                        let _ = writeln!(report, "{name}: preserving output unreadable: {err}");
                    }
                },
                Err(err) => {
                    let _ = writeln!(report, "{name}: preserving write failed: {err}");
                }
            }
        }

        // Without the source: compact, unless image data is referenced.
        match Encoder::new().encode(&exif) {
            Ok(bytes) => match Decoder::new().decode(&bytes) {
                Ok((back, _)) => {
                    compact += 1;
                    if back != expected {
                        let _ = writeln!(report, "{name}: compact round trip changed the model");
                    }
                }
                Err(err) => {
                    let _ = writeln!(report, "{name}: compact output unreadable: {err}");
                }
            },
            Err(exifkit::Error::Unsupported { .. }) if data_refs => needs_source += 1,
            Err(err) => {
                let _ = writeln!(report, "{name}: compact write failed: {err}");
            }
        }
    }
    eprintln!(
        "corpus: round-tripped {preserved} files with their source ({anchored} MakerNotes kept in \
         place) and {compact} without; {needs_source} need their source for image data"
    );
    assert!(report.is_empty(), "writer round-trip failures:\n{report}");
}

/// Writing into the original file, unedited, gives back the same model, and
/// every byte outside the Exif data is untouched: stripping Exif from the
/// original and from the rewrite gives identical files.
#[test]
fn write_into_round_trips_and_keeps_image_data() {
    let root = root();
    let mut paths = Vec::new();
    goldens(&root.join("tests/golden"), &mut paths);
    paths.sort();
    let external = root.join("tests/fixtures/external");
    let (mut written, mut untouched, mut refused) = (0, 0, 0);
    let mut report = String::new();
    for path in &paths {
        let rel = path
            .strip_prefix(root.join("tests/golden"))
            .unwrap()
            .with_extension("");
        let Some(data) = fixture(&external.join(&rel)) else {
            continue;
        };
        let Ok((exif, _)) = Reader::new().read(&data) else {
            continue;
        };
        let name = rel.display();
        let out = match Writer::new().write(&exif, &data) {
            Ok(out) => out,
            Err(exifkit::Error::Unsupported { .. }) => {
                refused += 1;
                continue;
            }
            Err(err) => {
                let _ = writeln!(report, "{name}: write_into failed: {err}");
                continue;
            }
        };
        written += 1;
        let source = exifkit::container::locate(&data)
            .ok()
            .and_then(|(located, _)| {
                let range = located
                    .exif
                    .filter(|_| located.encoding == exifkit::container::Encoding::Raw)?;
                let block = data.get(range.start as usize..(range.end as usize).min(data.len()))?;
                Some(block.strip_prefix(b"Exif\0\0").unwrap_or(block).to_vec())
            });
        let expected = match &source {
            Some(source) => writable_with_source(&exif, source),
            None => writable(&exif),
        };
        match Reader::new().read(&out) {
            Ok((back, _)) if back == expected => {}
            Ok(_) => {
                let _ = writeln!(report, "{name}: model changed");
            }
            Err(err) => {
                let _ = writeln!(report, "{name}: rewritten file unreadable: {err}");
            }
        }
        // Streaming gives exactly the same file.
        let mut streamed = Vec::new();
        match Writer::new().write_stream(&exif, std::io::Cursor::new(&data), &mut streamed) {
            Ok(()) if streamed == out => {}
            Ok(()) => {
                let _ = writeln!(report, "{name}: write_stream differs from write_into");
            }
            Err(err) => {
                let _ = writeln!(report, "{name}: write_stream failed: {err}");
            }
        }
        // XMP and ICC are never touched by an Exif write.
        let extras = |file: &[u8]| {
            (
                exifkit::container::xmp(file)
                    .ok()
                    .flatten()
                    .map(|x| x.into_owned()),
                exifkit::container::icc_profile(file)
                    .ok()
                    .flatten()
                    .map(|x| x.into_owned()),
            )
        };
        if extras(&data) != extras(&out) {
            let _ = writeln!(report, "{name}: XMP or ICC changed");
        }
        if let (Ok(before), Ok(after)) = (
            exifkit::container::remove_exif(&data),
            exifkit::container::remove_exif(&out),
        ) {
            untouched += 1;
            if before != after {
                let _ = writeln!(report, "{name}: bytes outside the Exif data changed");
            }
        }
    }
    eprintln!(
        "corpus: wrote {written} files back ({untouched} checked byte for byte outside Exif); {refused} unsupported"
    );
    assert!(report.is_empty(), "write_into failures:\n{report}");
}

/// Stripping every JPEG, PNG and TIFF sample leaves only the blocks it
/// keeps, removes exactly the bytes of the blocks it reports (JPEG and
/// PNG), and leaves a file that still reads.
#[test]
fn strip_leaves_only_rendering_blocks() {
    use exifkit::container::{self, Block, BlockKind, Format};

    let root = root();
    let mut paths = Vec::new();
    goldens(&root.join("tests/golden"), &mut paths);
    paths.sort();
    let external = root.join("tests/fixtures/external");
    let mut report = String::new();
    let (mut files, mut removed_blocks) = (0, 0);
    for path in &paths {
        let rel = path
            .strip_prefix(root.join("tests/golden"))
            .unwrap()
            .with_extension("");
        let Some(data) = fixture(&external.join(&rel)) else {
            continue;
        };
        let format = container::detect(&data);
        if !matches!(format, Some(Format::Jpeg | Format::Png | Format::Tiff)) {
            continue;
        }
        let name = rel.display();
        // A TIFF file's Exif is its structure: it is always kept.
        let keep_exif = format == Some(Format::Tiff);
        let keep = |b: &Block| b.kind.is_rendering() || keep_exif && b.kind == BlockKind::Exif;
        let (out, removed) = match container::strip(&data, keep) {
            Ok(result) => result,
            // Files too broken to walk are refused, not half-stripped.
            Err(exifkit::Error::Malformed { .. }) => continue,
            Err(err) => {
                let _ = writeln!(report, "{name}: {err}");
                continue;
            }
        };
        files += 1;
        removed_blocks += removed.len();
        let left = container::blocks(&out).unwrap();
        let unwanted: Vec<_> = left.iter().filter(|b| !keep(b)).map(|b| b.kind).collect();
        if !unwanted.is_empty() {
            let _ = writeln!(report, "{name}: left {unwanted:?}");
        }
        if format != Some(Format::Tiff) {
            // The output is the input with the removed ranges cut out.
            let mut expected = Vec::new();
            let mut at = 0;
            for block in &removed {
                let start = block.range.start as usize;
                if block.kind == BlockKind::JfifThumbnail {
                    // The JFIF header stays, with length 16 and a 0×0 thumbnail.
                    expected.extend_from_slice(&data[at..start - 16]);
                    expected.extend_from_slice(&[0, 16]);
                    expected.extend_from_slice(&data[start - 14..start - 2]);
                    expected.extend_from_slice(&[0, 0]);
                } else {
                    expected.extend_from_slice(&data[at..start]);
                }
                at = block.range.end as usize;
            }
            expected.extend_from_slice(&data[at..]);
            if out != expected {
                let _ = writeln!(report, "{name}: output is not the input minus its blocks");
            }
        } else if let Err(err) = Reader::new().read(&out) {
            let _ = writeln!(report, "{name}: stripped TIFF does not read: {err}");
        }
        // Stripping again finds nothing.
        if !container::strip(&out, keep).unwrap().1.is_empty() {
            let _ = writeln!(report, "{name}: a second strip removed more");
        }
    }
    eprintln!("strip: {files} files, {removed_blocks} blocks removed");
    assert!(report.is_empty(), "strip failures:\n{report}");
}

/// Every container function reads a stream exactly as it reads the same
/// file in memory: the same blocks, the same stripped file, the same XMP
/// and ICC profile, and the same errors.
#[test]
fn container_streams_match_slices() {
    use std::io::Cursor;

    use exifkit::container;

    let root = root();
    let mut paths = Vec::new();
    goldens(&root.join("tests/golden"), &mut paths);
    paths.sort();
    let external = root.join("tests/fixtures/external");
    let mut report = String::new();
    let mut files = 0;
    // Results compared by their output, or their error message.
    fn show<T: std::fmt::Debug>(result: exifkit::Result<T>) -> String {
        match result {
            Ok(value) => format!("{value:?}"),
            Err(err) => format!("error: {err}"),
        }
    }
    for path in &paths {
        let rel = path
            .strip_prefix(root.join("tests/golden"))
            .unwrap()
            .with_extension("");
        let Some(data) = fixture(&external.join(&rel)) else {
            continue;
        };
        files += 1;
        let name = rel.display();
        let keep =
            |b: &container::Block| b.kind.is_rendering() || b.kind == container::BlockKind::Exif;
        let mut checks: Vec<(&str, String, String)> = vec![
            (
                "blocks",
                show(container::blocks(&data)),
                show(container::blocks_from(Cursor::new(&data))),
            ),
            (
                "xmp",
                show(container::xmp(&data).map(|x| x.map(|x| x.into_owned()))),
                show(container::xmp_from(Cursor::new(&data))),
            ),
            (
                "icc_profile",
                show(container::icc_profile(&data).map(|x| x.map(|x| x.into_owned()))),
                show(container::icc_profile_from(Cursor::new(&data))),
            ),
        ];
        let mut streamed = Vec::new();
        let stripped = container::strip_stream(Cursor::new(&data), &mut streamed, keep);
        checks.push((
            "strip",
            show(container::strip(&data, keep)),
            show(stripped.map(|removed| (streamed, removed))),
        ));
        let mut streamed = Vec::new();
        let removed = container::remove_exif_stream(Cursor::new(&data), &mut streamed);
        checks.push((
            "remove_exif",
            show(container::remove_exif(&data)),
            show(removed.map(|()| streamed)),
        ));
        for (what, slice, stream) in checks {
            if slice != stream {
                let _ = writeln!(report, "{name}: {what} differs");
            }
        }
    }
    eprintln!("container streams: {files} files");
    assert!(report.is_empty(), "stream mismatches:\n{report}");
}
