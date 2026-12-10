//! [`Strings`]: every string a text value holds.

use alloc::borrow::Cow;
use alloc::string::String;
use core::iter::FusedIterator;

/// The strings of a text value, split on NUL; see [`Value::strings`].
///
/// Skips empty strings: the terminator, padding, and runs of NULs between
/// strings. Bytes that are not UTF-8 are replaced with U+FFFD, so no
/// string is dropped.
///
/// [`Value::strings`]: super::Value::strings
#[derive(Debug, Clone)]
pub struct Strings<'a> {
    /// The bytes not yet yielded, from either end.
    rest: &'a [u8],
}

impl<'a> Strings<'a> {
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }
}

impl<'a> Iterator for Strings<'a> {
    type Item = Cow<'a, str>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.rest.is_empty() {
                return None;
            }
            let end = self
                .rest
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(self.rest.len());
            let (string, rest) = self.rest.split_at(end);
            self.rest = rest.get(1..).unwrap_or_default();
            if !string.is_empty() {
                return Some(String::from_utf8_lossy(string));
            }
        }
    }
}

impl DoubleEndedIterator for Strings<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        loop {
            if self.rest.is_empty() {
                return None;
            }
            let (string, rest) = match self.rest.iter().rposition(|&b| b == 0) {
                Some(nul) => (
                    self.rest.get(nul + 1..).unwrap_or_default(),
                    self.rest.get(..nul).unwrap_or_default(),
                ),
                None => (self.rest, &[][..]),
            };
            self.rest = rest;
            if !string.is_empty() {
                return Some(String::from_utf8_lossy(string));
            }
        }
    }
}

impl FusedIterator for Strings<'_> {}
