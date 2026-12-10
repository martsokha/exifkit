//! Prints every Exif entry and diagnostic in a file.
//!
//! ```bash
//! cargo run --example dump -- photo.jpg
//! ```
//!
//! Supports JPEG, TIFF (including DNG and other TIFF-based raw files), PNG and
//! WebP. Build with `--all-features` to also read legacy PNG text chunks.

use anyhow::{Context, Result};
use exifkit::ExifReader;
use exifkit::ifd::IfdKind;

fn main() -> Result<()> {
    let path = std::env::args().nth(1).context("usage: dump <file>")?;
    let data = std::fs::read(&path).with_context(|| format!("reading {path}"))?;
    let (exif, diagnostics) = ExifReader::new()
        .read(&data)
        .with_context(|| format!("reading Exif from {path}"))?;

    let mut current: Option<IfdKind> = None;
    for (kind, entry) in exif.entries() {
        if current != Some(kind) {
            println!("[{kind:?}]");
            current = Some(kind);
        }
        println!("  {entry}");
    }
    if let Some(thumbnail) = exif.thumbnail() {
        println!("thumbnail: {} bytes", thumbnail.len());
    }
    if let Ok(Some(taken)) = exif.date_time_original() {
        println!("taken: {taken}");
    }
    for diagnostic in &diagnostics {
        println!("warning: {diagnostic}");
    }
    Ok(())
}
