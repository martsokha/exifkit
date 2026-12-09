//! Shifts a photo's capture times by a number of hours, for a camera whose
//! clock was in the wrong time zone, using the `jiff` conversions.
//!
//! ```bash
//! cargo run --features jiff --example shift_time -- photo.jpg -3
//! ```

use std::fs::File;
use std::io::Write;

use anyhow::{Context, Result};
use exifkit::value::DateTime;
use exifkit::{ExifReader, ExifWriter};
use jiff::civil;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(path), Some(hours)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: shift_time <file> <hours>");
    };
    let hours: i64 = hours.parse().context("hours must be a whole number")?;
    let data = std::fs::read(&path).with_context(|| format!("reading {path}"))?;
    let (mut exif, _) = ExifReader::new()
        .read(&data)
        .with_context(|| format!("reading Exif from {path}"))?;
    let by = jiff::Span::new()
        .try_hours(hours)
        .context("too many hours for a time span")?;
    let moved = |time: DateTime| -> Result<DateTime> {
        // The wall-clock time, shifted; sub-seconds and offset carried over.
        let civil = civil::DateTime::try_from(time)?.checked_add(by)?;
        Ok(DateTime {
            subsec: time.subsec,
            offset: time.offset,
            ..DateTime::try_from(civil)?
        })
    };
    if let Some(time) = exif.date_time_original()? {
        exif.set_date_time_original(moved(time)?)?;
    }
    if let Some(time) = exif.date_time_digitized()? {
        exif.set_date_time_digitized(moved(time)?)?;
    }
    let out = ExifWriter::new().write(&exif, &data)?;
    replace(&path, &out)
}

/// Replaces the file at `path` with `bytes`, through a new temporary file
/// next to it: a failed write leaves the original as it was, and nothing
/// already at the temporary path is overwritten.
fn replace(path: &str, bytes: &[u8]) -> Result<()> {
    let temp = format!("{path}.tmp");
    let mut file = File::create_new(&temp).with_context(|| format!("creating {temp}"))?;
    // The original's permissions: a private photo stays private.
    let written = std::fs::metadata(path)
        .and_then(|meta| file.set_permissions(meta.permissions()))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    if let Err(err) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(anyhow::Error::new(err).context(format!("writing {temp}")));
    }
    std::fs::rename(&temp, path).with_context(|| format!("replacing {path}"))
}
