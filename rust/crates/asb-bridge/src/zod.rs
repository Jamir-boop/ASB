//! The checks of a JSON value from outside: the type of each part and its limits.
//! A check gives the value with its keys in the order of the schema, without the unknown keys.

use std::io;
use std::sync::LazyLock;

use asb_core::path::is_absolute;
use regex::Regex;
use serde_json::{Map, Value};

const UUID: &str = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}|00000000-0000-0000-0000-000000000000|ffffffff-ffff-ffff-ffff-ffffffffffff)$";
/// Up to here a number keeps each integer.
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

pub enum Schema {
    Unknown,
    Bool,
    Text(Vec<TextRule>),
    Number(Vec<NumberRule>),
    OneOf(Vec<Value>),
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
    Default(Schema, Value),
}

pub enum TextRule {
    /// These two count characters.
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
    Schema::OneOf(vec![value.into()])
}

pub fn one_of(values: &[&str]) -> Schema {
    Schema::OneOf(values.iter().map(|value| Value::from(*value)).collect())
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
    pub fn parse(&self, value: Option<&Value>) -> io::Result<Value> {
        self.check(value).map_err(|Misfit { mut path, expected }| {
            path.reverse();
            let place = if path.is_empty() { String::new() } else { format!("{}: ", path.join(".")) };
            io::Error::other(format!("{place}expected {expected}"))
        })
    }

    pub fn fit(&self, value: &Value) -> Option<Value> {
        self.check(Some(value)).ok()
    }

    fn check(&self, value: Option<&Value>) -> Result<Value, Misfit> {
        match (self, value) {
            (Self::Unknown, _) => Ok(value.cloned().unwrap_or(Value::Null)),
            (Self::Nullable(_), Some(Value::Null)) => Ok(Value::Null),
            (Self::Nullable(schema), _) => schema.check(value),
            (Self::Bool, Some(value @ Value::Bool(_))) => Ok(value.clone()),
            (Self::Bool, _) => misfit("true or false"),
            (Self::Text(rules), Some(value @ Value::String(text))) => {
                rules.iter().try_for_each(|rule| rule.check(text))?;
                Ok(value.clone())
            }
            (Self::Text(_), _) => misfit("text"),
            (Self::Number(rules), Some(value @ Value::Number(number))) => {
                let number = number.as_f64().unwrap_or(f64::NAN);
                rules.iter().try_for_each(|rule| rule.check(number))?;
                Ok(value.clone())
            }
            (Self::Number(_), _) => misfit("a number"),
            (Self::OneOf(values), Some(value)) if values.contains(value) => Ok(value.clone()),
            (Self::OneOf(values), _) => misfit(values.iter().map(Value::to_string).collect::<Vec<_>>().join(" or ")),
            (Self::List(schema, least, most), Some(Value::Array(items))) => {
                if let Some(least) = least.filter(|least| items.len() < *least) {
                    return misfit(format!("{least} or more items"));
                }
                if let Some(most) = most.filter(|most| items.len() > *most) {
                    return misfit(format!("{most} items at most"));
                }
                let items = items.iter().enumerate();
                let checked = items.map(|(index, item)| schema.check(Some(item)).map_err(|error| error.at(index)));
                Ok(Value::Array(checked.collect::<Result<_, _>>()?))
            }
            (Self::List(..), _) => misfit("a list"),
            (Self::Record(schema), Some(Value::Object(entries))) => {
                let checked = entries.iter().map(|(key, value)| {
                    let value = schema.check(Some(value)).map_err(|error| error.at(key))?;
                    Ok((key.clone(), value))
                });
                Ok(Value::Object(checked.collect::<Result<_, _>>()?))
            }
            (Self::Object(fields), Some(Value::Object(entries))) => check_fields(fields, entries),
            (Self::Strict(fields), Some(Value::Object(entries))) => {
                let is_unknown = |key: &&String| !fields.iter().any(|(name, _)| key == name);
                if let Some(key) = entries.keys().find(is_unknown) {
                    return Err(Misfit { path: vec![key.clone()], expected: "no such key".into() });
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

fn check_fields(fields: &[(&'static str, Field)], entries: &Map<String, Value>) -> Result<Value, Misfit> {
    let mut map = Map::with_capacity(fields.len());
    for (name, field) in fields {
        let value = match (field, entries.get(*name)) {
            (Field::Optional(_), None) => continue,
            (Field::Default(_, value), None) => value.clone(),
            (Field::Needed(schema) | Field::Optional(schema) | Field::Default(schema, _), value) => {
                schema.check(value).map_err(|error| error.at(name))?
            }
        };
        map.insert((*name).to_owned(), value);
    }
    Ok(Value::Object(map))
}

impl TextRule {
    fn check(&self, text: &str) -> Result<(), Misfit> {
        let length = || text.chars().count();
        match self {
            Self::Min(least) if length() < *least => misfit(format!("{least} or more characters")),
            Self::Max(most) if length() > *most => misfit(format!("{most} characters at most")),
            Self::Uuid(regex) if !regex.is_match(text) => misfit("a UUID"),
            Self::Pattern(regex) if !regex.is_match(text) => misfit(format!("text like {regex}")),
            Self::AbsolutePath if !is_absolute(text) => misfit("an absolute path"),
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

/// Empty for a missing key.
pub(crate) fn list_of<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}
