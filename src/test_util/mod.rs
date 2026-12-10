//! Helpers shared by the unit tests.
//!
//! [`files`] and [`streams`] use only bytes, `std` and the public API;
//! [`internal`] holds what needs crate-private items.

pub(crate) mod files;
pub(crate) mod internal;
#[cfg(feature = "std")]
pub(crate) mod streams;

/// Reads `data` with `reader` from the slice and, with `std`, from a
/// stream too, asserting the two agree. Errors agree by their message.
#[cfg(any(
    feature = "jpeg",
    feature = "tiff",
    feature = "png-legacy",
    all(feature = "jxl", feature = "std")
))]
pub(crate) fn read_both(
    reader: &crate::ExifReader,
    data: &[u8],
) -> crate::Result<(crate::Exif, crate::diagnostic::Diagnostics)> {
    let read = reader.read(data);
    #[cfg(feature = "std")]
    match (&read, reader.read_from(std::io::Cursor::new(data))) {
        (Ok(a), Ok(b)) => assert_eq!(*a, b, "read and read_from disagree"),
        (Err(a), Err(b)) => assert_eq!(
            alloc::string::ToString::to_string(a),
            alloc::string::ToString::to_string(&b),
            "read and read_from fail differently"
        ),
        (a, b) => panic!("read and read_from disagree: {a:?} vs {b:?}"),
    }
    read
}
