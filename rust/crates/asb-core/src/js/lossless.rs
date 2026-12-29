use indexmap::IndexMap;
use serde_json::Value;

use super::number::non_finite_of;
use super::{Units, number};

/// JSON of another program that ASB gives back or writes again, with each lone surrogate. It is not a `Value`, so no normal writer or compare
/// takes it by mistake. `to_value` gives the texts for a reader, and `Lossless::from(json!(...))` brings own values into it.
///
/// `==` ignores the order of the keys. Where the baseline compares `JSON.stringify` texts, compare `stringify_lossless` texts.
#[derive(Clone, Debug, PartialEq)]
pub enum Lossless {
    Null,
    Bool(bool),
    Number(f64),
    String(Units),
    Array(Vec<Lossless>),
    Object(IndexMap<Units, Lossless>),
}

impl Lossless {
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(map) => map.get(&Units::from(key)),
            _ => None,
        }
    }

    /// The value for a reader: a lone surrogate is U+FFFD. Do not compare it with the one of `js::parse`: when a text has two different lone
    /// surrogates as keys, they become one key, and the two can keep another value.
    pub fn to_value(&self) -> Value {
        self.convert(Units::to_string_lossy)
    }

    /// With markers for the lone surrogates (see `MARKER` in `json.rs`): only the parser and the writer know this form.
    pub(super) fn to_marked(&self) -> Value {
        self.convert(Units::to_marked)
    }

    pub(super) fn from_marked(value: Value) -> Self {
        Self::build(value, Units::from_marked)
    }

    // These two loops have no closures, because their frames count for a value at the depth limit.
    fn convert(&self, text: fn(&Units) -> String) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(value) => Value::Bool(*value),
            Self::Number(value) => number(*value),
            Self::String(units) => Value::String(text(units)),
            Self::Array(items) => {
                let mut list = Vec::with_capacity(items.len());
                for item in items {
                    list.push(item.convert(text));
                }
                Value::Array(list)
            }
            Self::Object(entries) => {
                let mut map = serde_json::Map::with_capacity(entries.len());
                for (key, value) in entries {
                    map.insert(text(key), value.convert(text));
                }
                Value::Object(map)
            }
        }
    }

    fn build(value: Value, units: fn(&str) -> Units) -> Self {
        if let Some(number) = non_finite_of(&value) {
            return Self::Number(number);
        }
        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(value),
            Value::Number(value) => Self::Number(value.as_f64().unwrap_or(f64::NAN)),
            Value::String(text) => Self::String(units(&text)),
            Value::Array(items) => {
                let mut list = Vec::with_capacity(items.len());
                for item in items {
                    list.push(Self::build(item, units));
                }
                Self::Array(list)
            }
            Value::Object(entries) => {
                let mut map = IndexMap::with_capacity(entries.len());
                for (key, value) in entries {
                    map.insert(units(&key), Self::build(value, units));
                }
                Self::Object(map)
            }
        }
    }
}

impl From<Value> for Lossless {
    fn from(value: Value) -> Self {
        Self::build(value, |text: &str| Units::from(text))
    }
}

impl From<Units> for Lossless {
    fn from(units: Units) -> Self {
        Self::String(units)
    }
}
