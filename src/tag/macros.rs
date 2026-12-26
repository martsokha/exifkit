//! The macros `enums.rs` defines its enums with.
//!
//! `cargo xtask codegen` writes each enum's docs and values, one macro call per
//! enum; the type, its methods and its trait impls are written out here once.

/// Defines the typed values of a whole tag: a `u16` enum with an `Other`
/// variant, its methods, and conversions from and to a tag's [`Value`].
///
/// Each variant is written `Variant = value => "description",`; its doc
/// comment is generated from the description and the value.
///
/// [`Value`]: crate::value::Value
macro_rules! tag_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $($variant:ident = $value:literal => $desc:literal,)*
        }
    ) => {
        enum_type! {
            $(#[$meta])*
            $name: u16, from_u16, to_u16, "u16" {
                $($variant = $value => $desc,)*
            }
        }

        $crate::tag::u16_value!(@value $name);
    };
}

/// The conversions of a type a tag stores as one `u16`, read with
/// `from_u16` and stored with `to_u16`: `From` both ways, and from and to a
/// tag's [`Value`]. `@value` writes only the latter, for a type
/// `enum_type!` gives the former.
///
/// [`Value`]: crate::value::Value
macro_rules! u16_value {
    ($name:ident) => {
        impl From<u16> for $name {
            fn from(value: u16) -> Self {
                Self::from_u16(value)
            }
        }

        impl From<$name> for u16 {
            fn from(value: $name) -> Self {
                value.to_u16()
            }
        }

        $crate::tag::u16_value!(@value $name);
    };
    (@value $name:ident) => {
        /// Converts a single BYTE, SHORT, LONG or UNDEFINED value that fits a
        /// `u16`.
        impl $crate::value::FromValue for $name {
            fn from_value(
                value: &$crate::value::Value,
            ) -> Result<Self, $crate::value::ValueError> {
                <u16 as $crate::value::FromValue>::from_value(value).map(Self::from_u16)
            }
        }

        /// Converts to the tag's integer type; [`Exif::set`] checks the value
        /// against the tag.
        ///
        /// [`Exif::set`]: crate::Exif::set
        impl $crate::value::IntoValue for $name {
            fn into_value(
                self,
                tag: $crate::tag::Tag,
            ) -> Result<$crate::value::Value, $crate::value::ValueError> {
                $crate::value::IntoValue::into_value(self.to_u16(), tag)
            }
        }
    };
}

pub(crate) use u16_value;

/// Defines the values of one field of a tag's value: a `u8` or `u16` enum
/// with an `Other` variant and its methods, but no conversions from or to a
/// tag's value, which holds more than the field.
///
/// Variants are written as for [`tag_enum!`].
macro_rules! field_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident: u8 {
            $($variant:ident = $value:literal => $desc:literal,)*
        }
    ) => {
        enum_type! {
            $(#[$meta])*
            $name: u8, from_u8, to_u8, "u8" {
                $($variant = $value => $desc,)*
            }
        }
    };
    (
        $(#[$meta:meta])*
        pub enum $name:ident: u16 {
            $($variant:ident = $value:literal => $desc:literal,)*
        }
    ) => {
        enum_type! {
            $(#[$meta])*
            $name: u16, from_u16, to_u16, "u16" {
                $($variant = $value => $desc,)*
            }
        }
    };
}

/// The part of [`tag_enum!`] and [`field_enum!`] they share: the enum over
/// `$int`, `VALUES`, `$from`, `$to`, `description`, `From` both ways and
/// `Display`. `$serde` is `$int` as a string, for serde's `from` and `into`.
macro_rules! enum_type {
    (
        $(#[$meta:meta])*
        $name:ident: $int:ty, $from:ident, $to:ident, $serde:literal {
            $($variant:ident = $value:literal => $desc:literal,)*
        }
    ) => {
        $(#[$meta])*
        // `#[doc]`, not `///`: the docs passed in arrive as `#[doc]`
        // attributes, and rustdoc unindents a mix of the two unevenly.
        #[doc = ""]
        #[doc = " With `serde`, a value is the number the tag holds, so a renamed variant keeps its"]
        #[doc = " stored form. `Other(n)` for a number with a variant of its own reads back as that"]
        #[doc = " variant."]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        // As the number the tag holds: stable when a variant is renamed.
        #[cfg_attr(feature = "serde", serde(from = $serde, into = $serde))]
        #[non_exhaustive]
        pub enum $name {
            $(
                #[doc = concat!(" ", $desc, " (", stringify!($value), ").")]
                $variant,
            )*
            #[doc = " A value the spec does not define."]
            #[doc = ""]
            #[doc = concat!(
                " Build it with [`Self::",
                stringify!($from),
                "`] so defined values stay canonical."
            )]
            Other($int),
        }

        impl $name {
            /// Defined values with their descriptions.
            pub const VALUES: &'static [($int, &'static str)] = &[$(($value, $desc),)*];

            /// Converts a raw value. Undefined values become [`Self::Other`].
            #[must_use]
            pub const fn $from(value: $int) -> Self {
                match value {
                    $($value => Self::$variant,)*
                    other => Self::Other(other),
                }
            }

            /// Returns the stored number: the variant's value, or the one
            /// `Other` holds.
            #[must_use]
            pub const fn $to(self) -> $int {
                match self {
                    $(Self::$variant => $value,)*
                    Self::Other(value) => value,
                }
            }

            /// Returns the description, or `None` for an undefined value.
            #[must_use]
            pub const fn description(self) -> Option<&'static str> {
                match self {
                    $(Self::$variant => Some($desc),)*
                    Self::Other(_) => None,
                }
            }
        }

        impl From<$int> for $name {
            fn from(value: $int) -> Self {
                Self::$from(value)
            }
        }

        impl From<$name> for $int {
            fn from(value: $name) -> Self {
                value.$to()
            }
        }

        impl ::core::fmt::Display for $name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                match self.description() {
                    Some(desc) => f.write_str(desc),
                    None => write!(f, "Unknown ({})", self.$to()),
                }
            }
        }
    };
}
