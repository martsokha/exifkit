//! [`Values`]: the elements a [`Value`](super::Value) holds, inline when
//! they are few.

use alloc::borrow::Cow;
use alloc::vec::Vec;
use core::borrow::{Borrow, BorrowMut};
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::{Deref, DerefMut};

use smallvec::SmallVec;

use super::{Rational, SRational};

/// The elements of a [`Value`](super::Value): numbers, or bytes.
///
/// Up to 24 bytes of them are held inline, without an allocation: a date's
/// 20 ASCII bytes, three rationals of a GPS coordinate, or a single number,
/// which is what nearly every entry holds. More go on the heap.
///
/// It is a slice ([`Deref`]), and is built from a `Vec`, an array, a slice
/// or an iterator:
///
/// ```
/// use exifkit::value::{Value, Values};
///
/// let orientation = Value::Short([6].into());
/// let Value::Short(values) = &orientation else { unreachable!() };
/// assert_eq!(values[0], 6);
///
/// let lens: Values<u16> = vec![24, 70].into();
/// assert_eq!(lens.into_vec(), [24, 70]);
/// ```
pub struct Values<T: Element>(SmallVec<T::Inline>);

/// A type a [`Value`](super::Value) holds: one per field type, sealed.
pub trait Element: sealed::Sealed {}

mod sealed {
    /// How many of an [`Element`](super::Element) fit inline: 24 bytes.
    pub trait Sealed: Copy + 'static {
        type Inline: smallvec::Array<Item = Self>;
    }
}

/// Implements [`Element`] for each type, `$n` of it held inline.
macro_rules! elements {
    ($($t:ty: $n:literal),* $(,)?) => {
        $(
            impl sealed::Sealed for $t {
                type Inline = [$t; $n];
            }
            impl Element for $t {}
        )*
    };
}

elements! {
    u8: 24, i8: 24,
    u16: 12, i16: 12,
    u32: 6, i32: 6, f32: 6,
    f64: 3, Rational: 3, SRational: 3,
}

impl<T: Element> Values<T> {
    /// No elements.
    #[must_use]
    pub fn new() -> Self {
        Self(SmallVec::new())
    }

    /// Room for `capacity` elements, on the heap past what fits inline.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self(SmallVec::with_capacity(capacity))
    }

    /// Adds `value` at the end.
    pub fn push(&mut self, value: T) {
        self.0.push(value);
    }

    /// Adds `values` at the end.
    pub fn extend_from_slice(&mut self, values: &[T]) {
        self.0.extend_from_slice(values);
    }

    /// Keeps the first `len` elements.
    pub fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }

    /// The elements, as a slice.
    #[must_use]
    pub fn as_slice(&self) -> &[T] {
        self
    }

    /// The elements, as a mutable slice.
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        self
    }

    /// The elements as a `Vec`: without a copy if they are on the heap.
    #[must_use]
    pub fn into_vec(self) -> Vec<T> {
        self.0.into_vec()
    }
}

impl<T: Element> Default for Values<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Element> Clone for Values<T> {
    fn clone(&self) -> Self {
        Self(SmallVec::from_slice(self))
    }
}

impl<T: Element> Deref for Values<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<T: Element> DerefMut for Values<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.0
    }
}

impl<T: Element> AsRef<[T]> for Values<T> {
    fn as_ref(&self) -> &[T] {
        self
    }
}

impl<T: Element> AsMut<[T]> for Values<T> {
    fn as_mut(&mut self) -> &mut [T] {
        self
    }
}

impl<T: Element> Borrow<[T]> for Values<T> {
    fn borrow(&self) -> &[T] {
        self
    }
}

impl<T: Element> BorrowMut<[T]> for Values<T> {
    fn borrow_mut(&mut self) -> &mut [T] {
        self
    }
}

impl<T: Element + fmt::Debug> fmt::Debug for Values<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T: Element + PartialEq> PartialEq for Values<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Element + Eq> Eq for Values<T> {}

impl<T: Element + PartialEq> PartialEq<[T]> for Values<T> {
    fn eq(&self, other: &[T]) -> bool {
        **self == *other
    }
}

impl<T: Element + PartialEq, const N: usize> PartialEq<[T; N]> for Values<T> {
    fn eq(&self, other: &[T; N]) -> bool {
        **self == *other
    }
}

impl<T: Element + PartialEq> PartialEq<Vec<T>> for Values<T> {
    fn eq(&self, other: &Vec<T>) -> bool {
        **self == **other
    }
}

impl<T: Element + Hash> Hash for Values<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

impl<T: Element> From<Vec<T>> for Values<T> {
    /// Moves elements that fit inline there, and takes the `Vec`'s
    /// allocation for more.
    fn from(values: Vec<T>) -> Self {
        Self(SmallVec::from_vec(values))
    }
}

impl<T: Element> From<Cow<'_, [T]>> for Values<T> {
    /// Copies borrowed elements, and takes an owned `Vec` as converting
    /// from a `Vec` does.
    fn from(values: Cow<'_, [T]>) -> Self {
        match values {
            Cow::Borrowed(values) => values.into(),
            Cow::Owned(values) => values.into(),
        }
    }
}

impl<T: Element> From<&[T]> for Values<T> {
    fn from(values: &[T]) -> Self {
        Self(SmallVec::from_slice(values))
    }
}

impl<T: Element, const N: usize> From<&[T; N]> for Values<T> {
    fn from(values: &[T; N]) -> Self {
        Self(SmallVec::from_slice(values))
    }
}

impl<T: Element, const N: usize> From<[T; N]> for Values<T> {
    fn from(values: [T; N]) -> Self {
        Self(SmallVec::from_slice(&values))
    }
}

impl<T: Element> From<Values<T>> for Vec<T> {
    fn from(values: Values<T>) -> Self {
        values.into_vec()
    }
}

impl<T: Element> FromIterator<T> for Values<T> {
    /// Takes as much room as the iterator says it holds, no more: a
    /// `SmallVec` would round it up to a power of two.
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let mut values = Self::with_capacity(iter.size_hint().0);
        values.extend(iter);
        values
    }
}

impl<T: Element> Extend<T> for Values<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        self.0.extend(iter);
    }
}

impl<'a, T: Element> IntoIterator for &'a Values<T> {
    type IntoIter = core::slice::Iter<'a, T>;
    type Item = &'a T;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T: Element> IntoIterator for &'a mut Values<T> {
    type IntoIter = core::slice::IterMut<'a, T>;
    type Item = &'a mut T;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T: Element> IntoIterator for Values<T> {
    type IntoIter = IntoIter<T>;
    type Item = T;

    fn into_iter(self) -> IntoIter<T> {
        IntoIter(self.0.into_iter())
    }
}

/// The elements of a [`Values`], by value.
pub struct IntoIter<T: Element>(smallvec::IntoIter<T::Inline>);

impl<T: Element> Iterator for IntoIter<T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.0.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<T: Element> DoubleEndedIterator for IntoIter<T> {
    fn next_back(&mut self) -> Option<T> {
        self.0.next_back()
    }
}

impl<T: Element> ExactSizeIterator for IntoIter<T> {}

impl<T: Element> core::iter::FusedIterator for IntoIter<T> {}

impl<T: Element + fmt::Debug> fmt::Debug for IntoIter<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("IntoIter").field(&self.0.as_slice()).finish()
    }
}

#[cfg(feature = "serde")]
impl<T: Element + serde::Serialize> serde::Serialize for Values<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.iter())
    }
}

#[cfg(feature = "serde")]
impl<'de, T: Element + serde::Deserialize<'de>> serde::Deserialize<'de> for Values<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Vec::deserialize(d).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;
    use crate::value::Value;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn a_value_is_no_larger_than_inline_storage_needs() {
        // 24 bytes inline and a 64-bit length, then the variant's tag.
        assert_eq!(size_of::<Values<u8>>(), 32);
        assert_eq!(size_of::<Values<Rational>>(), 32);
        assert_eq!(size_of::<Value>(), 40);
    }

    #[test]
    fn up_to_24_bytes_are_held_inline() {
        assert!(!Values::<u8>::from(&[0; 24]).0.spilled());
        assert!(Values::<u8>::from(&[0; 25]).0.spilled());
        assert!(!Values::<u16>::from(vec![1; 12]).0.spilled());
        assert!(Values::<u16>::from(vec![1; 13]).0.spilled());
        assert!(!Values::from([Rational::new(1, 1); 3]).0.spilled());
        assert!(Values::from([Rational::new(1, 1); 4]).0.spilled());
        assert!(!(0..6u32).collect::<Values<u32>>().0.spilled());
        assert!(!Values::<f64>::from(&[0.0; 3][..]).0.spilled());
    }

    #[test]
    fn collecting_takes_no_more_room_than_it_needs() {
        let values: Values<u16> = (0..4097).collect();
        assert_eq!(values.0.capacity(), 4097);
    }

    #[test]
    fn converts_to_and_from_vecs_slices_and_iterators() {
        let mut values: Values<u16> = vec![1, 2].into();
        values.push(3);
        values.extend([4, 5]);
        values.extend_from_slice(&[6]);
        assert_eq!(values, [1, 2, 3, 4, 5, 6]);
        values[0] = 9;
        values.truncate(2);
        assert_eq!(values.as_slice(), &[9, 2]);
        assert_eq!(values.clone().into_iter().rev().collect::<Vec<_>>(), [2, 9]);
        assert_eq!(Vec::from(values.clone()), vec![9, 2]);
        assert_eq!((&values).into_iter().count(), 2);
        assert_eq!(values, Values::from(&[9, 2]));
        assert!(Values::<u8>::new().is_empty());
        assert_eq!(Values::<u8>::with_capacity(100).len(), 0);
        // A spilled `Vec` keeps its allocation.
        let long = vec![7u8; 100];
        let at = long.as_ptr();
        assert_eq!(Values::from(long).as_ptr(), at);
        // So does an owned `Cow`; a borrowed one is copied.
        let owned = vec![7u8; 100];
        let at = owned.as_ptr();
        assert_eq!(Values::from(Cow::Owned(owned)).as_ptr(), at);
        let borrowed = Values::from(Cow::Borrowed(&b"2024"[..]));
        assert_eq!(borrowed, *b"2024");
        assert!(!borrowed.0.spilled());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serializes_as_a_sequence() {
        use serde::Deserialize;
        use serde::de::IntoDeserializer;
        use serde::de::value::{Error, SeqDeserializer};

        let read = Values::<u16>::deserialize(SeqDeserializer::<_, Error>::new(
            [1u16, 2]
                .into_iter()
                .map(IntoDeserializer::into_deserializer),
        ))
        .unwrap();
        assert_eq!(read, [1, 2]);
        assert!(!read.0.spilled());
    }
}
