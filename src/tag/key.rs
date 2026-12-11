//! [`TagOf`]: a tag with the type its value reads and writes as.

use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;

use super::Tag;

/// A tag with the type `T` its value reads and writes as.
///
/// It is the key [`Exif::get`] and [`Exif::set`] take. [`exifkit::tag`] has one
/// for every known tag.
///
/// It is a value, like [`Tag`]: `Copy`, comparable, and convertible to the tag.
/// For a tag without one (a vendor's, say), make one with the type to read its
/// value as:
///
/// ```
/// use exifkit::Exif;
/// use exifkit::tag::{Namespace, Tag, TagOf};
///
/// const RATING: TagOf<u16> = TagOf::new(Tag::new(Namespace::Main, 0x4746));
/// let mut exif = Exif::new();
/// exif.set(RATING, 5u16)?;
/// assert_eq!(exif.get(RATING)?, Some(5));
/// # Ok::<(), exifkit::Error>(())
/// ```
///
/// [`Exif::get`]: crate::Exif::get
/// [`Exif::set`]: crate::Exif::set
/// [`exifkit::tag`]: crate::tag
pub struct TagOf<T> {
    tag: Tag,
    value: PhantomData<fn() -> T>,
}

impl<T> TagOf<T> {
    /// The key for `tag`, its value read and written as a `T`.
    #[must_use]
    pub const fn new(tag: Tag) -> Self {
        Self {
            tag,
            value: PhantomData,
        }
    }

    /// Returns the untyped [`Tag`] this key reads and writes.
    #[must_use]
    pub const fn tag(self) -> Tag {
        self.tag
    }
}

// By hand: derives would require `T` to implement each trait too.
impl<T> Clone for TagOf<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for TagOf<T> {}

impl<T> PartialEq for TagOf<T> {
    fn eq(&self, other: &Self) -> bool {
        self.tag == other.tag
    }
}

impl<T> Eq for TagOf<T> {}

impl<T> Hash for TagOf<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.tag.hash(state);
    }
}

impl<T> PartialEq<Tag> for TagOf<T> {
    fn eq(&self, other: &Tag) -> bool {
        self.tag == *other
    }
}

impl<T> PartialEq<TagOf<T>> for Tag {
    fn eq(&self, other: &TagOf<T>) -> bool {
        *self == other.tag
    }
}

impl<T> From<TagOf<T>> for Tag {
    fn from(key: TagOf<T>) -> Self {
        key.tag
    }
}

impl<T> fmt::Debug for TagOf<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TagOf({:?})", self.tag)
    }
}

/// The tag's name, as [`Tag`] displays it.
impl<T> fmt::Display for TagOf<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.tag, f)
    }
}
