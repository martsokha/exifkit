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
    // the original as it was. The temporary file must be new, so nothing
    // already there is overwritten.
    let temp = format!("{path}.tmp");
    let created = File::create_new(&temp).with_context(|| format!("creating {temp}"))?;
    let written = (|| -> Result<()> {
        // The original's permissions: a private photo stays private.
        created.set_permissions(std::fs::metadata(&path)?.permissions())?;
        let src = BufReader::new(File::open(&path)?);
        let mut dst = BufWriter::new(created);
        ExifWriter::new().write_stream(&exif, src, &mut dst)?;
        dst.flush()?;
        dst.get_ref().sync_all()?;
        Ok(())
    })();
    if let Err(err) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(err.context(format!("writing {temp}")));
    }
    std::fs::rename(&temp, &path).with_context(|| format!("replacing {path}"))?;
    Ok(())
}
