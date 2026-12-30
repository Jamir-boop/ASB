//! The checks of a JSON value from outside: the type of each part and its limits.
//! A check gives the value with its keys in the order of the schema, without the unknown keys.

use std::io;
use std::sync::LazyLock;

use asb_core::js::{self, Lossless, Units};
use asb_core::path::is_absolute;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;

const UUID: &str = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}|00000000-0000-0000-0000-000000000000|ffffffff-ffff-ffff-ffff-ffffffffffff)$";
/// Up to here a number keeps each integer.
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

pub enum Schema {
    Unknown,
    Bool,
    Text(Vec<TextRule>),
    Number(Vec<NumberRule>),
    OneOf(Vec<Lossless>),
    /// The schema, or `null`.
    Nullable(Box<Self>),
    /// A list with its least and its largest number of items.
    List(Box<Self>, Option<usize>, Option<usize>),
    /// An object with any keys.
    Record(Box<Self>),
    Object(Vec<(&'static str, Field)>),
    /// An object with no other keys.
    Strict(Vec<(&'static str, Field)>),
    /// The first schema that fits.
    Union(Vec<Self>),
}

/// The rule for a missing key. A key with the value `null` is not missing.
pub enum Field {
    Needed(Schema),
    Optional(Schema),
    Default(Schema, Lossless),
}

pub enum TextRule {
    /// These two count code points, and one for a lone surrogate.
    Min(usize),
    Max(usize),
    Uuid(Regex),
    Pattern(Regex),
    AbsolutePath,
}

pub enum NumberRule {
    Int,
    Positive,
    Min(f64),
    Max(f64),
}

pub fn uuid() -> Schema {
    Schema::Text(vec![TextRule::Uuid(pattern(UUID))])
}

/// Fails for a text that is no UUID. `name` tells which text it is.
pub(crate) fn check_uuid(name: &str, text: &str) -> io::Result<()> {
    static FORM: LazyLock<Regex> = LazyLock::new(|| pattern(UUID));
    if FORM.is_match(text) { Ok(()) } else { Err(io::Error::other(format!("{name}: expected a UUID"))) }
}

pub fn text() -> Schema {
    Schema::Text(vec![])
}

pub fn matching(source: &str) -> Schema {
    Schema::Text(vec![TextRule::Pattern(pattern(source))])
}

pub fn literal(value: impl Into<Value>) -> Schema {
    Schema::OneOf(vec![value.into().into()])
}

pub fn one_of(values: &[&str]) -> Schema {
    Schema::OneOf(values.iter().map(|value| Units::from(*value).into()).collect())
}

pub fn positive_int() -> Schema {
    Schema::Number(vec![NumberRule::Int, NumberRule::Positive])
}

pub(crate) fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("a constant pattern")
}

/// The first part that does not fit.
struct Misfit {
    /// The keys to the part, the last one first.
    path: Vec<String>,
    expected: String,
}

impl Misfit {
    fn at(mut self, key: impl ToString) -> Self {
        self.path.push(key.to_string());
        self
    }
}

fn misfit<T>(expected: impl Into<String>) -> Result<T, Misfit> {
    Err(Misfit { path: vec![], expected: expected.into() })
}

impl Schema {
    /// The checked value; `None` is a missing one. The error names the first part that does not fit: `peers.0.name: expected text`.
    pub fn parse(&self, value: Option<&Lossless>) -> io::Result<Lossless> {
        self.check(value).map_err(|Misfit { mut path, expected }| {
            path.reverse();
            let place = if path.is_empty() { String::new() } else { format!("{}: ", path.join(".")) };
            io::Error::other(format!("{place}expected {expected}"))
        })
    }

    pub fn fit(&self, value: &Lossless) -> Option<Lossless> {
        self.check(Some(value)).ok()
    }

    fn check(&self, value: Option<&Lossless>) -> Result<Lossless, Misfit> {
        match (self, value) {
            (Self::Unknown, _) => Ok(value.cloned().unwrap_or(Lossless::Null)),
            (Self::Nullable(_), Some(Lossless::Null)) => Ok(Lossless::Null),
            (Self::Nullable(schema), _) => schema.check(value),
            (Self::Bool, Some(value @ Lossless::Bool(_))) => Ok(value.clone()),
            (Self::Bool, _) => misfit("true or false"),
            (Self::Text(rules), Some(value @ Lossless::String(text))) => {
                rules.iter().try_for_each(|rule| rule.check(text))?;
                Ok(value.clone())
            }
            (Self::Text(_), _) => misfit("text"),
            (Self::Number(rules), Some(value @ Lossless::Number(number))) if number.is_finite() => {
                rules.iter().try_for_each(|rule| rule.check(*number))?;
                Ok(value.clone())
            }
            (Self::Number(_), _) => misfit("a number"),
            (Self::OneOf(values), Some(value)) if values.contains(value) => Ok(value.clone()),
            (Self::OneOf(values), _) => {
                misfit(values.iter().map(js::stringify_lossless).collect::<Vec<_>>().join(" or "))
            }
            (Self::List(schema, least, most), Some(Lossless::Array(items))) => {
                if let Some(least) = least.filter(|least| items.len() < *least) {
                    return misfit(format!("{least} or more items"));
                }
                if let Some(most) = most.filter(|most| items.len() > *most) {
                    return misfit(format!("{most} items at most"));
                }
                let items = items.iter().enumerate();
                let checked = items.map(|(index, item)| schema.check(Some(item)).map_err(|error| error.at(index)));
                Ok(Lossless::Array(checked.collect::<Result<_, _>>()?))
            }
            (Self::List(..), _) => misfit("a list"),
            (Self::Record(schema), Some(Lossless::Object(entries))) => {
                let checked = entries.iter().map(|(key, value)| {
                    let value = schema.check(Some(value)).map_err(|error| error.at(key.to_string_lossy()))?;
                    Ok((key.clone(), value))
                });
                Ok(Lossless::Object(checked.collect::<Result<_, _>>()?))
            }
            (Self::Object(fields), Some(Lossless::Object(entries))) => check_fields(fields, entries),
            (Self::Strict(fields), Some(Lossless::Object(entries))) => {
                let is_unknown = |key: &&Units| !fields.iter().any(|(name, _)| **key == Units::from(*name));
                if let Some(key) = entries.keys().find(is_unknown) {
                    return Err(Misfit { path: vec![key.to_string_lossy()], expected: "no such key".into() });
                }
                check_fields(fields, entries)
            }
            (Self::Record(_) | Self::Object(_) | Self::Strict(_), _) => misfit("an object"),
            (Self::Union(schemas), _) => match schemas.iter().find_map(|schema| schema.check(value).ok()) {
                Some(value) => Ok(value),
                None => misfit("another form"),
            },
        }
    }
}

fn check_fields(fields: &[(&'static str, Field)], entries: &IndexMap<Units, Lossless>) -> Result<Lossless, Misfit> {
    let mut map = IndexMap::with_capacity(fields.len());
    for (name, field) in fields {
        let key = Units::from(*name);
        let value = match (field, entries.get(&key)) {
            (Field::Optional(_), None) => continue,
            (Field::Default(_, value), None) => value.clone(),
            (Field::Needed(schema) | Field::Optional(schema) | Field::Default(schema, _), value) => {
                schema.check(value).map_err(|error| error.at(name))?
            }
        };
        map.insert(key, value);
    }
    Ok(Lossless::Object(map))
}

impl TextRule {
    fn check(&self, text: &Units) -> Result<(), Misfit> {
        let length = || char::decode_utf16(text.as_slice().iter().copied()).count();
        match self {
            Self::Min(least) if length() < *least => misfit(format!("{least} or more characters")),
            Self::Max(most) if length() > *most => misfit(format!("{most} characters at most")),
            // The patterns have only ASCII, so a lone surrogate never fits.
            Self::Uuid(regex) if !regex.is_match(&text.to_string_lossy()) => misfit("a UUID"),
            Self::Pattern(regex) if !regex.is_match(&text.to_string_lossy()) => misfit(format!("text like {regex}")),
            Self::AbsolutePath if !is_absolute(&text.to_string_lossy()) => misfit("an absolute path"),
            _ => Ok(()),
        }
    }
}

impl NumberRule {
    fn check(&self, number: f64) -> Result<(), Misfit> {
        match *self {
            Self::Int if number.fract() != 0.0 || number.abs() > MAX_SAFE => misfit("a whole number"),
            Self::Positive if number <= 0.0 => misfit("a number above 0"),
            Self::Min(least) if number < least => misfit(format!("a number from {least}")),
            Self::Max(most) if number > most => misfit(format!("a number up to {most}")),
            _ => Ok(()),
        }
    }
}

/// The text at `key` of a checked value, for a reader; `None` for a missing key.
pub(crate) fn text_of(value: &Lossless, key: &str) -> Option<String> {
    units_of(value, key).map(Units::to_string_lossy)
}

pub(crate) fn units_of<'a>(value: &'a Lossless, key: &str) -> Option<&'a Units> {
    match value.get(key) {
        Some(Lossless::String(text)) => Some(text),
        _ => None,
    }
}

pub(crate) fn number_of(value: &Lossless, key: &str) -> Option<f64> {
    match value.get(key) {
        Some(Lossless::Number(number)) => Some(*number),
        _ => None,
    }
}

/// Empty for a missing key.
pub(crate) fn list_of<'a>(value: &'a Lossless, key: &str) -> &'a [Lossless] {
    match value.get(key) {
        Some(Lossless::Array(items)) => items,
        _ => &[],
    }
}
