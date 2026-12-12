//! ImageMagick raw profiles (`"\n<name>\n<spaces><length>\n<hex>"`, zlib
//! compressed or not), decoded as their text is read: the text is pulled
//! from the input in small steps, and inflated as it comes for a compressed
//! one, so finding a profile's first bytes reads only as much as they need,
//! and decoding all of it never holds more than the result.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ops::Range;

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};

use super::{Probe, raw_profile_text_cap};
use crate::container::Input;
use crate::diagnostic::Limit;
use crate::error::{Error, Result};

/// How many bytes are read, or inflated, at a time.
const STEP: usize = 4096;

/// The text of a raw profile stored in `range` of an input, given a byte at
/// a time: read in steps, inflated as it comes if compressed, and refused
/// once its budget is spent.
struct Text<'a, I> {
    input: &'a mut I,
    /// What is left of the stored range.
    stored: Range<u64>,
    /// The inflater, for a compressed profile.
    inflater: Option<Box<InflateState>>,
    /// Stored bytes read but not yet inflated.
    pending: Vec<u8>,
    /// Text ready to be given, and how much of it was.
    ready: Vec<u8>,
    given: usize,
    /// How much more text may be given: the probe's budget, counted down
    /// as it is, so shared by every profile the probe reads.
    budget: &'a mut usize,
    ended: bool,
    /// Whether a compressed text reached its stream's end, where zlib
    /// checks its checksum.
    complete: bool,
}

impl<'a, I: Input> Text<'a, I> {
    /// The text stored in `stored` of the probe's input, read within its
    /// budget.
    fn new(probe: &'a mut Probe<'_, I>, stored: Range<u64>, compressed: bool) -> Self {
        Self {
            input: &mut *probe.png.input,
            stored,
            inflater: compressed.then(|| InflateState::new_boxed(DataFormat::Zlib)),
            pending: Vec::new(),
            ready: Vec::new(),
            given: 0,
            budget: &mut probe.budget,
            ended: false,
            complete: false,
        }
    }

    /// The next byte of text, or `None` at its end.
    ///
    /// # Errors
    ///
    /// [`Error::LimitExceeded`] past the budget, [`Error::Malformed`] for zlib
    /// data that does not inflate, or the input's error.
    fn next(&mut self) -> Result<Option<u8>> {
        while self.given == self.ready.len() {
            if self.ended {
                return Ok(None);
            }
            // No text is read once the budget is spent.
            if *self.budget == 0 {
                return Err(Error::LimitExceeded(Limit::Metadata));
            }
            self.refill()?;
        }
        if *self.budget == 0 {
            return Err(Error::LimitExceeded(Limit::Metadata));
        }
        let byte = self.ready.get(self.given).copied();
        self.given = self.given.saturating_add(1);
        *self.budget = self.budget.saturating_sub(1);
        Ok(byte)
    }

    /// Reads one line, giving its bytes to `each`. `None` if the text ends
    /// first.
    fn line(&mut self, mut each: impl FnMut(u8)) -> Result<Option<()>> {
        loop {
            match self.next()? {
                None => return Ok(None),
                Some(b'\n') => return Ok(Some(())),
                Some(byte) => each(byte),
            }
        }
    }

    /// Reads the length line: a decimal number, with whitespace around it,
    /// parsed as it is read, so no amount of whitespace is held.
    fn length(&mut self) -> Result<usize> {
        let bad = || Error::malformed(0, "malformed PNG raw profile length");
        let mut value: Option<usize> = None;
        let mut after_digits = false;
        loop {
            match self.next()?.ok_or_else(bad)? {
                b'\n' => return value.ok_or_else(bad),
                byte if byte.is_ascii_whitespace() => after_digits = value.is_some(),
                byte @ b'0'..=b'9' if !after_digits => {
                    let digit = usize::from(byte - b'0');
                    value = Some(
                        value
                            .unwrap_or(0)
                            .checked_mul(10)
                            .and_then(|v| v.checked_add(digit))
                            .ok_or_else(bad)?,
                    );
                }
                _ => return Err(bad()),
            }
        }
    }

    /// Reads the next step of the stored text, inflating it if compressed.
    fn refill(&mut self) -> Result<()> {
        self.given = 0;
        self.ready.clear();
        if self.inflater.is_none() {
            let step = self.read_step()?;
            self.ended = step.is_empty();
            self.ready = step;
            return Ok(());
        }
        if self.pending.is_empty() {
            self.pending = self.read_step()?;
        }
        let Some(inflater) = self.inflater.as_mut() else {
            return Ok(());
        };
        let mut out = alloc::vec![0u8; STEP];
        let result = inflate(inflater, &self.pending, &mut out, MZFlush::None);
        self.pending
            .drain(..result.bytes_consumed.min(self.pending.len()));
        out.truncate(result.bytes_written);
        self.ready = out;
        match result.status {
            Ok(MZStatus::StreamEnd) => {
                self.ended = true;
                self.complete = true;
            }
            // No progress and nothing left to read: the stream is cut
            // short. Its text ends with what came out, which is enough to
            // tell a profile's kind; `Profile::finish` refuses it.
            Ok(_) if result.bytes_written == 0 && self.stored.is_empty() => {
                self.ended = true;
            }
            Ok(_) => {}
            Err(miniz_oxide::MZError::Buf) if self.stored.is_empty() => self.ended = true,
            Err(miniz_oxide::MZError::Buf) => {}
            Err(_) => {
                return Err(Error::Malformed {
                    offset: 0,
                    reason: "invalid zlib data in PNG chunk",
                });
            }
        }
        Ok(())
    }

    /// The next step of stored bytes, empty at the end of the range.
    fn read_step(&mut self) -> Result<Vec<u8>> {
        let len = self
            .stored
            .end
            .saturating_sub(self.stored.start)
            .min(STEP as u64);
        let end = self.stored.start.saturating_add(len);
        let mut step = alloc::vec![0u8; usize::try_from(len).unwrap_or(0)];
        if !self.input.read_at(self.stored.start, &mut step)? {
            return Err(Error::Malformed {
                offset: self.stored.start,
                reason: "truncated chunk",
            });
        }
        self.stored.start = end;
        Ok(step)
    }
}

/// A raw profile being decoded: its declared length, and its bytes, given
/// as its text is read.
pub(super) struct Profile<'a, I> {
    text: Text<'a, I>,
    declared: usize,
    decoded: usize,
}

impl<I: Input> Probe<'_, I> {
    /// Opens the raw profile stored in `range` of the input, reading its
    /// header: `"\n<name>\n"` and its length. Every byte of text read, here
    /// and later, is taken from the probe's budget, and none is read once it
    /// is spent.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] for text that is not a raw profile, and the
    /// errors of reading it.
    pub(super) fn profile(
        &mut self,
        range: Range<u64>,
        compressed: bool,
    ) -> Result<Profile<'_, I>> {
        // Nothing is read, or inflated, once the budget is spent.
        if self.budget == 0 {
            return Err(Error::LimitExceeded(Limit::Metadata));
        }
        let mut text = Text::new(self, range, compressed);
        // The empty line before the name, and the name.
        for _ in 0..2 {
            if text.line(|_| ())?.is_none() {
                return Err(Error::malformed(0, "malformed PNG raw profile"));
            }
        }
        let declared = text.length()?;
        Ok(Profile {
            text,
            declared,
            decoded: 0,
        })
    }
}

impl<I: Input> Profile<'_, I> {
    /// Reads the rest of the text, past the declared bytes, and makes sure
    /// it is whole: a compressed one must reach its stream's end, so a
    /// damaged or cut stream (its checksum is at the end) is not taken for
    /// a profile.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] for a compressed stream that does not end, and
    /// the errors of reading the text, its cap included.
    pub(super) fn finish(mut self) -> Result<()> {
        while self.text.next()?.is_some() {}
        if self.text.inflater.is_some() && !self.text.complete {
            return Err(Error::malformed(
                0,
                "truncated or damaged zlib data in PNG chunk",
            ));
        }
        Ok(())
    }

    /// The length the profile declares.
    pub(super) const fn declared(&self) -> usize {
        self.declared
    }

    /// The next byte, or `None` once all the profile declares are given.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] for hex that is not, or text that ends before
    /// the declared length, and the errors of reading it.
    pub(super) fn next(&mut self) -> Result<Option<u8>> {
        if self.decoded >= self.declared {
            return Ok(None);
        }
        let mut nibble = || -> Result<u32> {
            loop {
                let Some(byte) = self.text.next()? else {
                    return Err(Error::malformed(
                        0,
                        "PNG raw profile shorter than its length",
                    ));
                };
                if byte.is_ascii_whitespace() {
                    continue;
                }
                return char::from(byte)
                    .to_digit(16)
                    .ok_or_else(|| Error::malformed(0, "invalid hex in PNG raw profile"));
            }
        };
        let (hi, lo) = (nibble()?, nibble()?);
        self.decoded = self.decoded.saturating_add(1);
        Ok(u8::try_from(hi * 16 + lo).ok())
    }
}

/// Decodes a whole raw profile held in memory, up to `limit` bytes.
///
/// # Errors
///
/// [`Error::LimitExceeded`] for a profile declaring more than `limit`
/// bytes, or whose text is over [`raw_profile_text_cap`] of it; [`Error::Malformed`]
/// for one that does not decode.
pub(in crate::container) fn decode(text: &[u8], compressed: bool, limit: usize) -> Result<Vec<u8>> {
    let len = u64::try_from(text.len()).unwrap_or(u64::MAX);
    let mut input = crate::container::Slice(text);
    let mut probe = Probe::new(&mut input, raw_profile_text_cap(limit));
    let mut profile = probe.profile(0..len, compressed)?;
    if profile.declared() > limit {
        return Err(Error::LimitExceeded(Limit::Metadata));
    }
    let mut out = Vec::with_capacity(profile.declared());
    while let Some(byte) = profile.next()? {
        out.push(byte);
    }
    profile.finish()?;
    Ok(out)
}
