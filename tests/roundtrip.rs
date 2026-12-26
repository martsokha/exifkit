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

use common::{fixture, goldens, root, stored_exif};
use exifkit::tag::Tag;
use exifkit::value::Value;
use exifkit::{Exif, ExifReader, ExifWriter};

mod common;

/// Where the MakerNote entry of a TIFF block points: the value offset of
/// tag 0x927C in the Exif IFD, or else in IFD0. `None` if there is none or
/// it is inline. Read from the block itself, not the model, so a writer
/// that moved the MakerNote (even next to an identical copy) is caught.
fn maker_note_at(tiff: &[u8]) -> Option<u32> {
    let little = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let bytes = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let bytes = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    // (type, count, value-or-offset) of `tag` in the IFD at `ifd`.
    let entry = |ifd: u32, tag: u16| -> Option<(u16, u32, u32)> {
        let ifd = usize::try_from(ifd).ok()?;
        (0..usize::from(u16_at(ifd)?)).find_map(|i| {
            let at = ifd + 2 + 12 * i;
            if u16_at(at)? != tag {
                return None;
            }
            Some((u16_at(at + 2)?, u32_at(at + 4)?, u32_at(at + 8)?))
        })
    };
    let ifd0 = u32_at(4)?;
    let (ty, count, offset) = entry(ifd0, 0x8769)
        .and_then(|(_, _, exif)| entry(exif, 0x927C))
        .or_else(|| entry(ifd0, 0x927C))?;
    let size = match ty {
        1 | 2 | 6 | 7 | 129 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 => 8,
        _ => return None,
    };
    (count.checked_mul(size)? > 4).then_some(offset)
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
        let Ok((exif, _)) = ExifReader::new().read(&data) else {
            continue;
        };
        let mut expected = exif.clone();
        let removed = expected.remove_unwritable();
        let name = rel.display();
        if exif.has_unwritable() != (removed > 0) || expected.has_unwritable() {
            let _ = writeln!(
                report,
                "{name}: has_unwritable disagrees with remove_unwritable"
            );
        }
        // Strips, tiles or a thumbnail by offset: the only reason a compact
        // write (no source) may refuse.
        let data_refs = exif
            .entries()
            .any(|(_, e)| e.tag().info().is_some_and(|i| i.role().is_data_reference()));

        // With the source TIFF block (not available for decoded PNG text).
        let source = stored_exif(&data).map(|(_, block)| block);
        if let Some(source) = source {
            let options = exifkit::ExifWriter::new().source(source);
            match options.encode(&exif) {
                Ok(bytes) => match ExifReader::new().read(&bytes) {
                    Ok((back, _)) => {
                        preserved += 1;
                        if back != expected {
                            let _ =
                                writeln!(report, "{name}: preserving round trip changed the model");
                        }
                        if back.has_unwritable() {
                            let _ =
                                writeln!(report, "{name}: written output holds unwritable entries");
                        }
                        // Anchored: the MakerNote entry points where it did,
                        // so offsets inside it still point at the right data.
                        let maker_note = exif.entry(Tag::MAKER_NOTE).is_some_and(
                            |e| matches!(e.value(), Value::Undefined(bytes) if !bytes.is_empty()),
                        );
                        if maker_note {
                            anchored += 1;
                            let (was, now) = (maker_note_at(source), maker_note_at(&bytes));
                            if was.is_none() {
                                let _ =
                                    writeln!(report, "{name}: MakerNote not found in the source");
                            }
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
        match ExifWriter::new().encode(&exif) {
            Ok(bytes) => match ExifReader::new().read(&bytes) {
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

/// Every IFD's strips and tiles, as `file`'s own model places them: what a
/// TIFF rewrite carries over unchanged wherever it puts them. `None` if the
/// file does not read.
fn image_data(file: &[u8]) -> Option<Vec<(exifkit::ifd::IfdKind, Vec<u8>)>> {
    let (exif, _) = ExifReader::new().read(file).ok()?;
    let numbers = |ifd: &exifkit::ifd::Ifd, tag| -> Option<Vec<usize>> {
        Some(match ifd.entry(tag)?.value() {
            Value::Short(v) => v.iter().map(|&n| usize::from(n)).collect(),
            Value::Long(v) => v.iter().map(|&n| n as usize).collect(),
            _ => return None,
        })
    };
    let mut images = Vec::new();
    for ifd in exif.ifds() {
        for (offsets, counts) in [
            (Tag::STRIP_OFFSETS, Tag::STRIP_BYTE_COUNTS),
            (Tag::TILE_OFFSETS, Tag::TILE_BYTE_COUNTS),
        ] {
            let (Some(at), Some(len)) = (numbers(ifd, offsets), numbers(ifd, counts)) else {
                continue;
            };
            let mut bytes = Vec::new();
            for (at, len) in at.into_iter().zip(len) {
                // A piece past the end of the file is not there to keep,
                // and the writer drops its reference.
                bytes.extend_from_slice(file.get(at..at.saturating_add(len)).unwrap_or_default());
            }
            if !bytes.is_empty() {
                images.push((ifd.kind(), bytes));
            }
        }
    }
    Some(images)
}

/// Writing into the original file, unedited, gives back the same model, and
/// every byte outside the Exif data is untouched: stripping Exif from the
/// original and from the rewrite gives identical files. (Not for TIFF:
/// removing a TIFF file's Exif rewrites the file from its model, so two
/// files of one model can come out laid out differently. A TIFF file's
/// strips and tiles are compared instead, through each file's own model,
/// after the write and after removing Exif.)
#[test]
fn writer_keeps_image_data_and_round_trips() {
    let root = root();
    let mut paths = Vec::new();
    goldens(&root.join("tests/golden"), &mut paths);
    paths.sort();
    let external = root.join("tests/fixtures/external");
    let (mut written, mut untouched, mut refused, mut differ) = (0, 0, 0, 0);
    let mut report = String::new();
    for path in &paths {
        let rel = path
            .strip_prefix(root.join("tests/golden"))
            .unwrap()
            .with_extension("");
        let Some(data) = fixture(&external.join(&rel)) else {
            continue;
        };
        let Ok((exif, _)) = ExifReader::new().read(&data) else {
            continue;
        };
        let name = rel.display();
        // Removing Exif cuts it out byte for byte, but from a TIFF file,
        // which it rewrites.
        let cuts =
            exifkit::container::Format::detect(&data) != Some(exifkit::container::Format::Tiff);
        let out = match ExifWriter::new().write(&exif, &data) {
            Ok(out) => out,
            Err(exifkit::Error::Unsupported { .. }) => {
                refused += 1;
                continue;
            }
            Err(err) => {
                let _ = writeln!(report, "{name}: write failed: {err}");
                continue;
            }
        };
        written += 1;
        let mut expected = exif.clone();
        expected.remove_unwritable();
        match ExifReader::new().read(&out) {
            Ok((back, _)) if back == expected => {}
            Ok(_) => {
                let _ = writeln!(report, "{name}: model changed");
            }
            Err(err) => {
                let _ = writeln!(report, "{name}: rewritten file unreadable: {err}");
            }
        }
        // Without what it cannot write, the model writes into its file too,
        // and reads back as itself.
        match ExifWriter::new().write(&expected, &data) {
            Ok(cleaned) => match ExifReader::new().read(&cleaned) {
                Ok((back, _)) if back == expected => {}
                Ok(_) => {
                    let _ = writeln!(report, "{name}: the writable model changed");
                }
                Err(err) => {
                    let _ = writeln!(
                        report,
                        "{name}: the writable model's file unreadable: {err}"
                    );
                }
            },
            Err(err) => {
                let _ = writeln!(report, "{name}: the writable model does not write: {err}");
            }
        }
        // Streaming gives exactly the same file.
        let mut streamed = Vec::new();
        match ExifWriter::new().write_stream(&exif, std::io::Cursor::new(&data), &mut streamed) {
            Ok(()) if streamed == out => {}
            Ok(()) => {
                let _ = writeln!(report, "{name}: write_stream differs from write");
            }
            Err(err) => {
                let _ = writeln!(report, "{name}: write_stream failed: {err}");
            }
        }
        // Leaving out unreferenced bytes never changes the model or the
        // rest of the file, and streams the same.
        let clean = ExifWriter::new().preserve_unreferenced(false);
        match clean.write(&exif, &data) {
            Ok(cleaned) => {
                if cleaned != out {
                    differ += 1;
                }
                let model = |file: &[u8]| ExifReader::new().read(file).ok().map(|(m, _)| m);
                if model(&cleaned) != model(&out) {
                    let _ = writeln!(report, "{name}: a clean write changed the model");
                }
                if !cuts && image_data(&cleaned) != image_data(&out) {
                    let _ = writeln!(report, "{name}: a clean write changed the image data");
                }
                if cuts
                    && exifkit::container::remove_exif(&cleaned).ok()
                        != exifkit::container::remove_exif(&out).ok()
                {
                    let _ = writeln!(report, "{name}: a clean write changed bytes outside Exif");
                }
                let mut streamed = Vec::new();
                match clean.write_stream(&exif, std::io::Cursor::new(&data), &mut streamed) {
                    Ok(()) if streamed == cleaned => {}
                    _ => {
                        let _ = writeln!(report, "{name}: a clean write_stream differs");
                    }
                }
            }
            Err(err) => {
                let _ = writeln!(report, "{name}: a clean write failed: {err}");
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
        if !cuts {
            let images = image_data(&data);
            if image_data(&out) != images {
                let _ = writeln!(report, "{name}: the image data changed");
            }
            if let Ok(stripped) = exifkit::container::remove_exif(&data)
                && image_data(&stripped) != images
            {
                let _ = writeln!(report, "{name}: removing Exif changed the image data");
            }
        }
        if cuts
            && let (Ok(before), Ok(after)) = (
                exifkit::container::remove_exif(&data),
                exifkit::container::remove_exif(&out),
            )
        {
            untouched += 1;
            if before != after {
                let _ = writeln!(report, "{name}: bytes outside the Exif data changed");
            }
        }
    }
    eprintln!(
        "corpus: wrote {written} files back ({untouched} checked byte for byte outside Exif); {refused} unsupported; {differ} lose unreferenced bytes in a clean write"
    );
    assert!(report.is_empty(), "write failures:\n{report}");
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
        let format = container::Format::detect(&data);
        if !matches!(format, Some(Format::Jpeg | Format::Png | Format::Tiff)) {
            continue;
        }
        let name = rel.display();
        // A camera maker's raw file keeps its Exif, which decoding its image
        // can need, and so does an Exif IFD with a value whose bytes the
        // rewrite would keep (a truncated file's, past its end); only those
        // are refused.
        let strip = |keep_exif: bool| {
            let keep =
                move |b: &Block| b.kind.is_rendering() || keep_exif && b.kind == BlockKind::Exif;
            (keep, container::retain_blocks(&data, keep))
        };
        let (keep, stripped) = match strip(false) {
            (_, Err(exifkit::Error::Unsupported { what }))
                if format == Some(Format::Tiff)
                    && (what.contains("raw file") || what.contains("rewrite would keep")) =>
            {
                strip(true)
            }
            stripped => stripped,
        };
        let (out, removed) = match stripped {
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
        } else if let Err(err) = ExifReader::new().read(&out) {
            let _ = writeln!(report, "{name}: stripped TIFF does not read: {err}");
        }
        // Stripping again finds nothing.
        if !container::retain_blocks(&out, keep).unwrap().1.is_empty() {
            let _ = writeln!(report, "{name}: a second strip removed more");
        }
    }
    eprintln!("strip: {files} files, {removed_blocks} blocks removed");
    assert!(report.is_empty(), "strip failures:\n{report}");
}

/// Every model and its diagnostics serialize to JSON, and every model to
/// postcard, and come back equal.
#[cfg(feature = "serde")]
#[test]
fn models_round_trip_through_serde() {
    let root = root();
    let mut paths = Vec::new();
    goldens(&root.join("tests/golden"), &mut paths);
    paths.sort();
    let external = root.join("tests/fixtures/external");
    let mut report = String::new();
    let mut files = 0;
    for path in &paths {
        let rel = path
            .strip_prefix(root.join("tests/golden"))
            .unwrap()
            .with_extension("");
        let Some(data) = fixture(&external.join(&rel)) else {
            continue;
        };
        let Ok((exif, diagnostics)) = ExifReader::new().read(&data) else {
            continue;
        };
        let name = rel.display();
        let json = serde_json::to_string(&exif).unwrap();
        match serde_json::from_str::<Exif>(&json) {
            Ok(back) if back == exif => {}
            Ok(_) => {
                let _ = writeln!(report, "{name}: the model came back different");
            }
            Err(err) => {
                let _ = writeln!(report, "{name}: {err}");
            }
        }
        // A binary format, which cannot describe itself.
        let bytes = postcard::to_allocvec(&exif).unwrap();
        if postcard::from_bytes::<Exif>(&bytes).ok().as_ref() != Some(&exif) {
            let _ = writeln!(
                report,
                "{name}: the model came back different from postcard"
            );
        }
        let json = serde_json::to_string(&diagnostics).unwrap();
        if serde_json::from_str::<exifkit::diagnostic::Diagnostics>(&json).ok() != Some(diagnostics)
        {
            let _ = writeln!(report, "{name}: the diagnostics came back different");
        }
        files += 1;
    }
    eprintln!("serde: {files} models");
    assert!(report.is_empty(), "serde failures:\n{report}");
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
        let stripped = container::retain_blocks_stream(Cursor::new(&data), &mut streamed, keep);
        checks.push((
            "strip",
            show(container::retain_blocks(&data, keep)),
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
