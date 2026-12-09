//! Sets the artist and copyright, records the edit as Exif Annex H asks,
//! and rewrites the file in place through a temporary file, streaming it.
//!
//! ```bash
//! cargo run --features jiff --example edit -- photo.jpg "Jane Doe"
//! ```

use std::fs::File;
use std::io::{BufReader, BufWriter, Write};

use anyhow::{Context, Result};
use exifkit::tag::Tag;
use exifkit::value::DateTime;
use exifkit::{ExifReader, ExifWriter};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(path), Some(artist)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: edit <file> <artist>");
    };
    // Only the metadata is read, not the image data.
    let file = File::open(&path).with_context(|| format!("opening {path}"))?;
    let (mut exif, _) = ExifReader::new()
        .read_from(BufReader::new(file))
        .with_context(|| format!("reading Exif from {path}"))?;
    exif.set(Tag::ARTIST, artist.as_str())?;
    exif.set(Tag::COPYRIGHT, format!("© {artist}").as_str())?;
    // Now, in the system's time zone: `DateTime`, `OffsetTime` and
    // `SubSecTime` get the wall-clock time, its offset and its fraction.
    let now = DateTime::try_from(jiff::ZonedDateTime::now())?;
    exif.prepare_for_metadata_edit(now, Some("exifkit edit example"))?;

    // Write next to the original, then replace it: a failed write leaves
    // the original as it was.
    let temp = format!("{path}.tmp");
    let src = BufReader::new(File::open(&path)?);
    let mut dst = BufWriter::new(File::create(&temp)?);
    ExifWriter::new()
        .write_stream(&exif, src, &mut dst)
        .with_context(|| format!("writing {temp}"))?;
    dst.flush()?;
    drop(dst);
    std::fs::rename(&temp, &path).with_context(|| format!("replacing {path}"))?;
    Ok(())
}
