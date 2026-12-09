//! Removes location, personal details and the thumbnail before sharing a
//! photo, and zeroes every byte of the old Exif block nothing references.
//!
//! ```bash
//! cargo run --example redact -- photo.jpg shared.jpg
//! ```

use anyhow::{Context, Result};
use exifkit::{ExifReader, ExifWriter, MakerNotePolicy, Strip};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(input), Some(output)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: redact <input> <output>");
    };
    let data = std::fs::read(&input).with_context(|| format!("reading {input}"))?;
    let (mut exif, _) = ExifReader::new()
        .read(&data)
        .with_context(|| format!("reading Exif from {input}"))?;
    let removed = exif.strip(Strip::LOCATION | Strip::PERSONAL | Strip::THUMBNAIL);
    // A clean write: removed values and their data are zeroed, and so is
    // anything an earlier tool left behind. The MakerNote is dropped, as
    // vendor data can hold serial numbers and locations too.
    let writer = ExifWriter::new()
        .preserve_unreferenced(false)
        .maker_note(MakerNotePolicy::Drop);
    let out = writer.write(&exif, &data)?;
    std::fs::write(&output, out).with_context(|| format!("writing {output}"))?;
    println!("{output}: {removed} entries removed");
    Ok(())
}
