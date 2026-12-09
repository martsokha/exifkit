//! PNG text chunks (`tEXt`, `zTXt`, `iTXt`): telling them apart by keyword,
//! and finding the ImageMagick raw profiles among them, the hex-encoded
//! Exif, XMP, IPTC and Photoshop data older files carry.

use super::{Chunk, Span};
use crate::container::blocks::BlockKind;
use crate::container::{Encoding, Input, InputExt};
#[cfg(feature = "png-legacy")]
use crate::error::Error;
use crate::error::Result;

/// The text-chunk keyword of an Exif hex "raw profile".
const EXIF_KEYWORD: &[u8] = b"Raw profile type exif";

/// The text-chunk keyword of an APP1 hex "raw profile", which holds Exif
/// or XMP.
const APP1_KEYWORD: &[u8] = b"Raw profile type APP1";

/// The most text telling a raw profile's kind reads: what the default
/// [`Limits::max_metadata`](field@crate::Limits::max_metadata) allows a
/// profile's text.
pub(super) const PROBE_CAP: usize = raw_profile_text_cap(crate::Limits::DEFAULT.max_metadata);

/// Text-chunk keywords that carry Exif as a hex "raw profile".
const RAW_PROFILE_KEYWORDS: &[&[u8]] = &[EXIF_KEYWORD, APP1_KEYWORD];

impl Chunk {
    /// If a text chunk carries an Exif raw profile, returns how to decode it.
    pub(super) fn raw_profile(&self, input: &mut impl Input) -> Result<Option<Encoding>> {
        self.raw_profile_with(input, RAW_PROFILE_KEYWORDS)
    }

    /// If a text chunk is a `Raw profile type exif`, returns how to decode
    /// it: the file's legacy Exif, whatever it holds.
    pub(super) fn exif_profile(&self, input: &mut impl Input) -> Result<Option<Encoding>> {
        self.raw_profile_with(input, &[EXIF_KEYWORD])
    }

    /// If a text chunk is a `Raw profile type APP1`, returns how to decode
    /// it. Such a profile may hold Exif or XMP: [`Chunk::app1_is_exif`]
    /// tells them apart.
    pub(super) fn app1_profile(&self, input: &mut impl Input) -> Result<Option<Encoding>> {
        self.raw_profile_with(input, &[APP1_KEYWORD])
    }

    /// Whether an APP1 raw profile's payload is Exif, taking the text it
    /// reads from `budget`. Without `png-legacy` it cannot be decoded, and
    /// counts as Exif, as it always has.
    ///
    /// # Errors
    ///
    /// As [`Chunk::is_exif_payload`]: a limit or I/O error while decoding
    /// the payload's first bytes.
    pub(super) fn app1_is_exif(
        &self,
        input: &mut impl Input,
        encoding: Encoding,
        budget: &mut usize,
    ) -> Result<bool> {
        Ok(self
            .is_exif_payload(input, encoding, budget)?
            .unwrap_or(!cfg!(feature = "png-legacy")))
    }

    /// Whether a raw profile's header (its name, then its length) is
    /// malformed, taking the text it reads from `budget` and reading
    /// nothing past the length line. A header that runs past the budget is
    /// not known to be malformed. Without `png-legacy` the header cannot be
    /// read, and is never malformed.
    ///
    /// # Errors
    ///
    /// An I/O error while reading the header.
    #[cfg(feature = "png-legacy")]
    pub(super) fn profile_header_is_malformed(
        &self,
        input: &mut impl Input,
        encoding: Encoding,
        budget: &mut usize,
    ) -> Result<bool> {
        let Encoding::PngRawProfile {
            compressed,
            text_offset,
        } = encoding
        else {
            return Ok(false);
        };
        let start = self.data.start.saturating_add(u64::from(text_offset));
        match super::profile::Profile::open(input, start..self.data.end, compressed, budget) {
            Ok(_) | Err(Error::LimitExceeded(_)) => Ok(false),
            Err(Error::Malformed { .. }) => Ok(true),
            Err(err) => Err(err),
        }
    }

    #[cfg(not(feature = "png-legacy"))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    pub(super) fn profile_header_is_malformed(
        &self,
        _: &mut impl Input,
        _: Encoding,
        _: &mut usize,
    ) -> Result<bool> {
        Ok(false)
    }

    /// If a text chunk is a raw profile under one of `keywords`, returns how to
    /// decode it.
    pub(super) fn raw_profile_with(
        &self,
        input: &mut impl Input,
        keywords: &[&[u8]],
    ) -> Result<Option<Encoding>> {
        let longest = keywords.iter().map(|k| k.len()).max().unwrap_or(0);
        // Too short for any keyword and its NUL: not read.
        if self.data.end.saturating_sub(self.data.start).min(32) <= longest as u64 {
            return Ok(None);
        }
        let mut buf = [0u8; 32];
        let Some(head) = input.head(self.data.clone(), &mut buf)? else {
            return Ok(None);
        };
        let Some(keyword) = keywords
            .iter()
            .find(|k| head.starts_with(k) && head.get(k.len()) == Some(&0))
        else {
            return Ok(None);
        };
        let after = keyword.len().saturating_add(1);
        Ok(match &self.kind {
            b"tEXt" => Some((false, after)),
            // compression method byte (0 = zlib)
            b"zTXt" => Some((true, after.saturating_add(1))),
            // compression flag, method, then language and translated keyword (NUL-terminated)
            b"iTXt" => {
                let flag = head.get(after).copied().unwrap_or(0) == 1;
                let fields = self
                    .data
                    .start
                    .saturating_add(u64::try_from(after).unwrap_or(u64::MAX))
                    .saturating_add(2);
                text_start(input, fields, self.data.end)?.map(|start| {
                    let offset = start.saturating_sub(self.data.start);
                    (flag, usize::try_from(offset).unwrap_or(usize::MAX))
                })
            }
            _ => None,
        }
        .map(|(compressed, text_offset)| Encoding::PngRawProfile {
            compressed,
            text_offset: u32::try_from(text_offset).unwrap_or(u32::MAX),
        }))
    }

    /// Whether a raw profile's payload is Exif: `Some(true)` or
    /// `Some(false)` once its first bytes are decoded, `None` if they
    /// cannot be (it is malformed). Its text is read only as far as those
    /// bytes need, so telling a chunk's kind costs little in any usual
    /// profile however large, and every byte read is taken from `budget`:
    /// [`PROBE_CAP`] for one profile, what the default
    /// [`Limits::max_metadata`](field@crate::Limits::max_metadata) allows its
    /// text, or what is left of it for several.
    ///
    /// # Errors
    ///
    /// [`Error::LimitExceeded`] for a profile whose first bytes lie past
    /// the budget (whitespace before the hex, say): it is never taken for
    /// text, or for Exif, unread.
    #[cfg(feature = "png-legacy")]
    fn is_exif_payload(
        &self,
        input: &mut impl Input,
        encoding: Encoding,
        budget: &mut usize,
    ) -> Result<Option<bool>> {
        /// Enough of the payload for `Exif\0\0` and a TIFF header.
        const HEAD: usize = 10;
        let Encoding::PngRawProfile {
            compressed,
            text_offset,
        } = encoding
        else {
            return Ok(None);
        };
        let start = self.data.start.saturating_add(u64::from(text_offset));
        // A malformed profile is just text; a limit or I/O error stands.
        let malformed = |err: Error| match err {
            Error::Malformed { .. } => Ok(None),
            err => Err(err),
        };
        let mut profile =
            match super::profile::Profile::open(input, start..self.data.end, compressed, budget) {
                Ok(profile) => profile,
                Err(err) => return malformed(err),
            };
        let mut head = alloc::vec::Vec::with_capacity(HEAD);
        while head.len() < HEAD {
            match profile.next() {
                Ok(Some(byte)) => head.push(byte),
                Ok(None) => break,
                Err(err) => return malformed(err),
            }
        }
        let tiff = head.strip_prefix(b"Exif\0\0").unwrap_or(&head);
        Ok(Some(
            tiff.starts_with(b"II*\0") || tiff.starts_with(b"MM\0*"),
        ))
    }

    #[cfg(not(feature = "png-legacy"))]
    fn is_exif_payload(
        &self,
        _: &mut impl Input,
        _: Encoding,
        _: &mut usize,
    ) -> Result<Option<bool>> {
        Ok(None)
    }

    /// [`Chunk::is_exif_payload`], but a profile whose first bytes lie past
    /// what is left of `budget` is undecided (`None`), as a malformed one
    /// is, rather than an error.
    fn exif_payload_within(
        &self,
        input: &mut impl Input,
        encoding: Encoding,
        budget: &mut usize,
    ) -> Result<Option<bool>> {
        match self.is_exif_payload(input, encoding, budget) {
            Err(crate::error::Error::LimitExceeded(_)) => Ok(None),
            decided => decided,
        }
    }

    /// Whether a text chunk carries an Exif raw profile. `Raw profile type exif`
    /// always does. `Raw profile type APP1` is a generic APP1 container that
    /// can hold XMP too, so it counts only if its payload decodes to Exif
    /// within what is left of `budget`, which the text read is taken from;
    /// one that cannot be decoded (malformed, or without `png-legacy`) is
    /// kept.
    ///
    /// # Errors
    ///
    /// [`Error::LimitExceeded`] once the
    /// budget is spent before a profile is told apart.
    pub(super) fn is_raw_profile(
        &self,
        input: &mut impl Input,
        budget: &mut usize,
    ) -> Result<bool> {
        const EXIF: &[u8; 22] = b"Raw profile type exif\0";
        if !matches!(&self.kind, b"tEXt" | b"zTXt" | b"iTXt") {
            return Ok(false);
        }
        let Some(encoding) = self.raw_profile(input)? else {
            return Ok(false);
        };
        if input.array::<22>(self.data.start)?.as_ref() == Some(EXIF) {
            return Ok(true);
        }
        // Past the budget the planner fails rather than keep a chunk that
        // may be Exif: removing Exif must not leave it behind silently.
        Ok(self.is_exif_payload(input, encoding, budget)? == Some(true))
    }
}

impl Span {
    /// What a text chunk holds, by its keyword. Telling a
    /// `Raw profile type APP1` apart takes the text it reads from `budget`.
    pub(super) fn text_kind(
        &self,
        input: &mut impl Input,
        budget: &mut usize,
    ) -> Result<BlockKind> {
        let chunk = self.chunk();
        // `Raw profile type APP1` holds Exif or XMP, which only decoding
        // tells apart. One that cannot be decoded, by this build or within
        // the budget, is just text.
        if let Some(encoding) = chunk.raw_profile_with(input, &[APP1_KEYWORD])? {
            return Ok(match chunk.exif_payload_within(input, encoding, budget)? {
                Some(true) => BlockKind::Exif,
                Some(false) => BlockKind::Xmp,
                None => BlockKind::Text,
            });
        }
        if chunk.is_raw_profile(input, budget)? {
            return Ok(BlockKind::Exif);
        }
        // Keywords are 1 to 79 bytes, then NUL. The read runs to the end of
        // the chunk, its CRC included, as it always has: data with no NUL
        // takes CRC bytes into the keyword, which then matches none of the
        // names below, so the chunk stays text.
        let mut buf = [0u8; 80];
        let Some(head) = input.head(self.data().start..self.end, &mut buf)? else {
            return Ok(BlockKind::Text);
        };
        let keyword = head.split(|&b| b == 0).next().unwrap_or_default();
        Ok(match keyword {
            b"XML:com.adobe.xmp" | b"Raw profile type xmp" => BlockKind::Xmp,
            b"Raw profile type iptc" => BlockKind::Iptc,
            b"Raw profile type 8bim" => BlockKind::Photoshop,
            _ => BlockKind::Text,
        })
    }
}

/// Where an `iTXt` chunk's text starts, given where its language tag does:
/// past the language tag and the translated keyword, each NUL-terminated
/// and of any length. `None` if the chunk ends first.
pub(super) fn text_start(input: &mut impl Input, fields: u64, end: u64) -> Result<Option<u64>> {
    // Each field ends at its first NUL, found in small steps so a field of
    // any length is read in bounded memory.
    let Some(nul) = input.find_in(fields..end, |b| b == 0)? else {
        return Ok(None);
    };
    let keyword = nul.saturating_add(1);
    Ok(input
        .find_in(keyword..end, |b| b == 0)?
        .map(|nul| nul.saturating_add(1)))
}

/// The most bytes a raw profile's text may take for a block of at most
/// `max` bytes: its hex, two characters a byte, three with the line breaks
/// writers add, and the name-and-length header before it. Shared by every
/// check of a raw profile's text, stored or inflated, so a block within
/// `max` is never refused for its encoding.
pub(crate) const fn raw_profile_text_cap(max: usize) -> usize {
    /// The most bytes the header may take: its name and its length, on
    /// lines of their own.
    const HEADER: usize = 128;
    max.saturating_mul(3).saturating_add(HEADER)
}
