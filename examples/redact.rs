//! Cleans a photo for sharing: removes location, personal details, XMP and
//! IPTC carried in Exif tags, and the thumbnail from its Exif, zeroes every
//! byte of the old Exif block nothing references, and drops every other
//! metadata block (XMP, IPTC, comments, a second Exif segment), keeping
//! only what the image needs to render.
//!
//! ```bash
//! cargo run --example redact -- photo.jpg shared.jpg
//! ```

use anyhow::{Context, Result};
use exifkit::container::{self, BlockKind};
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
    // `EMBEDDED`: XMP, IPTC and Photoshop image resources stored in Exif
    // tags, which can hold their own GPS fields and names. `UNKNOWN`: tags
    // the table does not know, unless the file is a TIFF, where one may be
    // needed to decode the image.
    let mut what = Strip::LOCATION | Strip::PERSONAL | Strip::THUMBNAIL | Strip::EMBEDDED;
    if container::Format::detect(&data) != Some(container::Format::Tiff) {
        what |= Strip::UNKNOWN;
    }
    let removed = exif.strip(what);
    // A clean write: removed values and their data are zeroed, and so is
    // anything an earlier tool left behind. The MakerNote is dropped, as
    // vendor data can hold serial numbers and locations too.
    let writer = ExifWriter::new()
        .preserve_unreferenced(false)
        .maker_note(MakerNotePolicy::Drop);
    let written = writer.write(&exif, &data)?;
    // The writer replaced the first Exif block; any other metadata, XMP
    // with its own GPS fields or a second Exif segment among it, is still
    // the original's. Keep the clean Exif (orientation and color live
    // there) and what the image needs to render; drop the rest.
    let mut first_exif = true;
    let (out, dropped) = container::retain_blocks(&written, |block| {
        if block.kind == BlockKind::Exif {
            return std::mem::take(&mut first_exif);
        }
        block.kind.is_rendering()
    })
    .with_context(|| format!("removing other metadata from {input}"))?;
    std::fs::write(&output, out).with_context(|| format!("writing {output}"))?;
    println!(
        "{output}: {removed} Exif entries and {} other metadata blocks removed",
        dropped.len()
    );
    Ok(())
}
