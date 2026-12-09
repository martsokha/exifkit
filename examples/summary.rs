//! Prints what a photo's Exif says about it, through the typed accessors:
//! camera, exposure, lens, time, place, and the machine-learning opt-out.
//!
//! ```bash
//! cargo run --example summary -- photo.jpg
//! ```

use anyhow::{Context, Result};
use exifkit::ExifReader;
use exifkit::tag::Tag;

fn main() -> Result<()> {
    let path = std::env::args().nth(1).context("usage: summary <file>")?;
    let data = std::fs::read(&path).with_context(|| format!("reading {path}"))?;
    let (exif, _) = ExifReader::new()
        .read(&data)
        .with_context(|| format!("reading Exif from {path}"))?;

    let text = |tag| exif.get::<String>(tag).ok().flatten();
    if let (Some(make), Some(model)) = (text(Tag::MAKE), text(Tag::MODEL)) {
        println!("camera:   {make} {model}");
    }
    // `ExposureTime` and `FNumber`, or converted from their APEX forms.
    let mut exposure = Vec::new();
    if let Ok(Some(seconds)) = exif.exposure_time() {
        // A short time as `1/N s` when it is one (within 1%), as cameras
        // show it; 11/50 s is 0.22 s, not 1/5 s.
        let n = (1.0 / seconds).round();
        let reciprocal = seconds > 0.0 && seconds < 0.25 && (1.0 / seconds - n).abs() <= n * 0.01;
        exposure.push(if reciprocal {
            format!("1/{n:.0} s")
        } else {
            format!("{seconds} s")
        });
    }
    if let Ok(Some(f)) = exif.f_number() {
        exposure.push(format!("f/{f:.1}"));
    }
    if let Ok(Some(iso)) = exif.get::<u32>(Tag::PHOTOGRAPHIC_SENSITIVITY) {
        exposure.push(format!("ISO {iso}"));
    }
    if !exposure.is_empty() {
        println!("exposure: {}", exposure.join(", "));
    }
    // An entry's `Display` gives the value in its unit.
    for tag in [
        Tag::FOCAL_LENGTH,
        Tag::LENS_SPECIFICATION,
        Tag::EXPOSURE_BIAS_VALUE,
    ] {
        if let Some(entry) = exif.entry(tag) {
            println!("          {entry}");
        }
    }
    if let Ok(Some(taken)) = exif.date_time_original() {
        println!("taken:    {taken}");
    }
    if let Ok(Some((latitude, longitude))) = exif.gps().coordinates() {
        println!("place:    {latitude:.5}, {longitude:.5}");
    }
    match exif.learning_policy() {
        Ok(Some(policy)) => println!("AI use:   {policy}"),
        Ok(None) => {}
        Err(err) => println!("AI use:   invalid ({err})"),
    }
    Ok(())
}
