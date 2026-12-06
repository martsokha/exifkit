//! Rewriting a TIFF file, whose Exif data is its own structure: the model is
//! written against the file (or a caller's source), keeping its magic
//! number, and the image data is copied through by range.

use super::ExifWriter;
use super::plan::{Plan, Source};
use crate::container::Pieces;
use crate::error::Result;
use crate::model::Exif;

impl Exif {
    /// Plans a TIFF file rewritten against `source`, keeping `magic` (a raw
    /// format's own). The pieces copy image data from `source` by range.
    pub(crate) fn tiff_pieces(
        &self,
        options: &ExifWriter<'_>,
        source: &dyn Source,
        magic: u16,
    ) -> Result<Pieces> {
        Plan::with_source(self, options, Some(source))?
            .with_magic(magic)?
            .pieces()
    }
}
