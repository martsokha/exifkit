//! Loading and validating `data/tags.toml`.

use std::collections::{BTreeMap, BTreeSet};

use heck::ToShoutySnakeCase;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    #[serde(rename = "enum", default)]
    pub enums: Vec<Enum>,
    #[serde(rename = "tag", default)]
    pub tags: Vec<Tag>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Enum {
    pub name: String,
    /// For the values of one field of a tag's value (not of a whole tag):
    /// the tag's name, and the field.
    pub part_of: Option<PartOf>,
    pub values: Vec<EnumValue>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartOf {
    pub tag: String,
    pub field: String,
    /// The field's width: 8 or 16 (the default).
    pub bits: Option<u8>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumValue {
    pub value: u16,
    pub variant: String,
    pub desc: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tag {
    pub name: String,
    pub alias: Option<String>,
    #[serde(rename = "const")]
    pub const_name: Option<String>,
    pub id: u16,
    #[serde(default)]
    pub ns: Namespace,
    pub ifd: Option<Ifd>,
    pub types: Vec<Type>,
    pub layout: Option<Layout>,
    pub count: Count,
    #[serde(default)]
    pub role: Role,
    pub target: Option<Ifd>,
    #[serde(default)]
    pub origin: Origin,
    pub since: Option<String>,
    #[serde(rename = "enum")]
    pub enum_name: Option<String>,
    pub category: Category,
    #[serde(default)]
    pub personal: bool,
    pub unit: Option<Unit>,
    pub rank: Option<Rank>,
    #[serde(default = "yes")]
    pub verified: bool,
}

fn yes() -> bool {
    true
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Default,
    Deserialize
)]
#[serde(rename_all = "kebab-case")]
pub enum Namespace {
    #[default]
    Main,
    Gps,
    Interop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[allow(clippy::enum_variant_names)] // `SubIfd` mirrors `IfdKind::SubIfd`.
pub enum Ifd {
    Primary,
    Thumbnail,
    Exif,
    Gps,
    Interop,
    SubIfd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Type {
    Byte,
    Ascii,
    Short,
    Long,
    Rational,
    Sbyte,
    Undefined,
    Sshort,
    Slong,
    Srational,
    Float,
    Double,
    Ifd,
    Utf8,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Count {
    Fixed(u32),
    Any(AnyMarker),
    OneOf(Vec<u32>),
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub enum AnyMarker {
    #[serde(rename = "any")]
    Any,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    #[default]
    Value,
    Pointer,
    DataOffset,
    DataLength,
    MakerNote,
    Computed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Origin {
    Tiff,
    TiffEp,
    #[default]
    Exif,
    Dng,
    Adobe,
    Microsoft,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layout {
    Shorts,
    Table,
    Cfa,
    ExposureTimes,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Rank {
    #[serde(rename = "update-0")]
    Update0,
    #[serde(rename = "update-1")]
    Update1,
    #[serde(rename = "freeze-0")]
    Freeze0,
    #[serde(rename = "freeze-1")]
    Freeze1,
    #[serde(rename = "freeze-2")]
    Freeze2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unit {
    Seconds,
    FNumber,
    Millimeters,
    Meters,
    Ev,
    Degrees,
    Celsius,
    Percent,
    Hectopascals,
    Milligals,
    Lens,
    ApexShutterSpeed,
    ApexAperture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    Layout,
    Image,
    Capture,
    Device,
    Time,
    Location,
    Person,
    Rights,
    Description,
    Embedded,
    Vendor,
    Structure,
}

impl Tag {
    /// The IFD the tag belongs in, defaulting from the namespace.
    pub fn ifd(&self) -> Ifd {
        self.ifd.unwrap_or(match self.ns {
            Namespace::Main => Ifd::Primary,
            Namespace::Gps => Ifd::Gps,
            Namespace::Interop => Ifd::Interop,
        })
    }

    /// The generated constant name.
    pub fn const_name(&self) -> String {
        self.const_name
            .clone()
            .unwrap_or_else(|| self.name.to_shouty_snake_case())
    }

    /// `since`, parsed as `(major, minor)`.
    pub fn since(&self) -> Result<Option<(u8, u8)>, String> {
        let Some(since) = &self.since else {
            return Ok(None);
        };
        let parsed = since
            .split_once('.')
            .and_then(|(major, minor)| Some((major.parse().ok()?, minor.parse().ok()?)));
        parsed.map(Some).ok_or_else(|| {
            format!(
                "{}: bad `since` {since:?}, expected e.g. \"2.31\"",
                self.name
            )
        })
    }
}

impl Table {
    /// Parses and validates the table. Returns it with tags sorted by
    /// `(ns, id)`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut table: Self = toml::from_str(text).map_err(|e| format!("data/tags.toml: {e}"))?;
        table.validate()?;
        table.tags.sort_by_key(|tag| (tag.ns, tag.id));
        Ok(table)
    }

    /// Checks the table's rows against each other and the rules in its
    /// header.
    fn validate(&self) -> Result<(), String> {
        let mut errors = Vec::new();

        let mut enum_names = BTreeSet::new();
        for e in &self.enums {
            if !enum_names.insert(e.name.as_str()) {
                errors.push(format!("enum {}: defined twice", e.name));
            }
            let mut variants = BTreeSet::new();
            let mut values = BTreeSet::new();
            for v in &e.values {
                if v.variant == "Other" {
                    errors.push(format!("enum {}: `Other` is reserved", e.name));
                }
                if !is_ident(&v.variant) {
                    errors.push(format!("enum {}: bad variant name {:?}", e.name, v.variant));
                }
                if !variants.insert(v.variant.as_str()) {
                    errors.push(format!("enum {}: duplicate variant {}", e.name, v.variant));
                }
                if !values.insert(v.value) {
                    errors.push(format!("enum {}: duplicate value {}", e.name, v.value));
                }
            }
        }

        let mut ids = BTreeMap::new();
        let mut names = BTreeMap::new();
        let mut consts = BTreeMap::new();
        let mut used_enums = BTreeSet::new();
        for tag in &self.tags {
            let label = &tag.name;
            if let Some(other) = ids.insert((tag.ns, tag.id), label) {
                errors.push(format!("{label}: same namespace and id as {other}"));
            }
            for name in std::iter::once(&tag.name).chain(&tag.alias) {
                if let Some(other) = names.insert(name.as_str(), label) {
                    errors.push(format!("{label}: name {name:?} already used by {other}"));
                }
            }
            let const_name = tag.const_name();
            if !is_ident(&const_name) {
                errors.push(format!("{label}: bad constant name {const_name:?}"));
            }
            // Categories that follow from the role or namespace, so a row
            // cannot contradict them.
            let implied = match (tag.role, tag.ns) {
                (Role::Pointer, _) => Some(Category::Structure),
                (Role::DataOffset | Role::DataLength, _) => Some(Category::Layout),
                (Role::MakerNote, _) => Some(Category::Vendor),
                (_, Namespace::Gps) => Some(Category::Location),
                _ => None,
            };
            if let Some(implied) = implied
                && tag.category != implied
            {
                errors.push(format!(
                    "{label}: category must be {implied:?} for its role or namespace"
                ));
            }
            if let Some(other) = consts.insert(const_name.clone(), label) {
                errors.push(format!(
                    "{label}: constant {const_name} already used by {other}"
                ));
            }
            if tag.types.is_empty() {
                errors.push(format!("{label}: `types` is empty"));
            }
            if let Count::OneOf(counts) = &tag.count
                && counts.is_empty()
            {
                errors.push(format!("{label}: `count` list is empty"));
            }
            match (tag.role, tag.target) {
                (Role::Pointer, None) => errors.push(format!("{label}: pointer without `target`")),
                (Role::Pointer, Some(Ifd::Primary | Ifd::Thumbnail)) => {
                    errors.push(format!("{label}: pointer target must be a sub-IFD"));
                }
                (Role::Pointer, Some(_)) | (_, None) => {}
                (_, Some(_)) => errors.push(format!("{label}: `target` on a non-pointer")),
            }
            if let Some(enum_name) = &tag.enum_name {
                used_enums.insert(enum_name.as_str());
                if !enum_names.contains(enum_name.as_str()) {
                    errors.push(format!("{label}: unknown enum {enum_name}"));
                }
                if !tag
                    .types
                    .iter()
                    .all(|t| matches!(t, Type::Short | Type::Byte | Type::Undefined))
                {
                    errors.push(format!(
                        "{label}: enums need byte, short or undefined types"
                    ));
                }
            }
            if tag.layout.is_some() && tag.types != [Type::Undefined] {
                errors.push(format!("{label}: a layout is for UNDEFINED data only"));
            }
            if let Some(unit) = tag.unit {
                // A lens specification is four rationals; every other unit
                // shows one number.
                let (types, count): (&[Type], u32) = match unit {
                    Unit::Lens => (&[Type::Rational], 4),
                    _ => (
                        &[
                            Type::Byte,
                            Type::Short,
                            Type::Long,
                            Type::Rational,
                            Type::Srational,
                        ],
                        1,
                    ),
                };
                if !tag.types.iter().all(|t| types.contains(t))
                    || !matches!(tag.count, Count::Fixed(n) if n == count)
                {
                    errors.push(format!("{label}: unit {unit:?} needs {count} of {types:?}"));
                }
            }
            if let Err(err) = tag.since() {
                errors.push(err);
            }
        }
        for e in &self.enums {
            let used = used_enums.contains(e.name.as_str());
            match &e.part_of {
                Some(_) if used => errors.push(format!(
                    "enum {}: a field's values (`part_of`) cannot be a tag's too",
                    e.name
                )),
                Some(part) if !matches!(part.bits, None | Some(8 | 16)) => {
                    errors.push(format!("enum {}: bits must be 8 or 16", e.name));
                }
                Some(part) if !self.tags.iter().any(|t| t.name == part.tag) => {
                    errors.push(format!("enum {}: unknown tag {}", e.name, part.tag));
                }
                None if !used => errors.push(format!("enum {}: not used by any tag", e.name)),
                _ => {}
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n       "))
        }
    }
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use heck::ToShoutySnakeCase;

    #[test]
    fn constant_names() {
        for (name, constant) in [
            ("ImageWidth", "IMAGE_WIDTH"),
            ("GPSInfoIFDPointer", "GPS_INFO_IFD_POINTER"),
            ("FNumber", "F_NUMBER"),
            ("YCbCrPositioning", "Y_CB_CR_POSITIONING"),
            ("GPSVersionID", "GPS_VERSION_ID"),
            ("DateTimeOriginal", "DATE_TIME_ORIGINAL"),
            ("T4Options", "T4_OPTIONS"),
        ] {
            assert_eq!(name.to_shouty_snake_case(), constant);
        }
    }
}
