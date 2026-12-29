//! The checks of zod 4.6.4 that the Bridge uses, with the text of `ZodError.message`: an agent sees some of them.
//! A check gives the value with its keys in the order of the schema, without the unknown keys.

use std::cmp::Ordering;
use std::fmt;
use std::io;

use asb_core::js::{self, Lossless, Units};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value, json};

/// `z.uuid()`
const UUID: &str = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}|00000000-0000-0000-0000-000000000000|ffffffff-ffff-ffff-ffff-ffffffffffff)$";
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

pub enum Schema {
    /// `z.unknown()`
    Unknown,
    /// `z.boolean()`
    Bool,
    /// `z.string()` with its checks in their order
    Text(Vec<TextRule>),
    /// `z.number()` with its checks in their order
    Number(Vec<NumberRule>),
    /// `z.literal(value)` for one value, and `z.enum(values)`
    OneOf(Vec<Lossless>),
    /// `schema.nullable()`
    Nullable(Box<Self>),
    /// `z.array(schema).min(least).max(most)`
    List(Box<Self>, Option<usize>, Option<usize>),
    /// `z.record(z.string(), schema)`
    Record(Box<Self>),
    /// `z.object(fields)`
    Object(Vec<(&'static str, Field)>),
    /// `z.strictObject(fields)`
    Strict(Vec<(&'static str, Field)>),
    /// `z.union(schemas)`: the first one that fits
    Union(Vec<Self>),
}

/// The rule for a missing key. A key with the value `null` is not missing.
pub enum Field {
    Needed(Schema),
    Optional(Schema),
    Default(Schema, Lossless),
}

pub enum TextRule {
    /// These two count code points, and one for a lone surrogate: not `text.length`.
    Min(usize),
    Max(usize),
    Uuid(Regex),
    Pattern(Regex),
    /// Regex with a separate JS-formatted source string for `ZodError` `pattern` and `message`.
    PatternNamed(Regex, &'static str),
    /// `z.string().refine(predicate)`: emits `{ code: "custom", message: "Invalid input" }` on false.
    Refine(fn(&str) -> bool),
}

pub enum NumberRule {
    Int,
    Positive,
    Min(f64),
    Max(f64),
}

/// `z.uuid()`
pub fn uuid() -> Schema {
    Schema::Text(vec![TextRule::Uuid(pattern(UUID))])
}

/// `z.string()`
pub fn text() -> Schema {
    Schema::Text(vec![])
}

/// `z.string().regex(source)`
pub fn matching(source: &str) -> Schema {
    Schema::Text(vec![TextRule::Pattern(pattern(source))])
}

/// `z.string().regex(...)` matching `source` while formatting `display` in `ZodError`.
pub fn matching_named(source: &str, display: &'static str) -> Schema {
    Schema::Text(vec![pattern_named(source, display)])
}

/// `TextRule::PatternNamed` matching `source` while formatting `display` in `ZodError`.
pub fn pattern_named(source: &str, display: &'static str) -> TextRule {
    TextRule::PatternNamed(pattern(source), display)
}

/// `z.literal(value)`
pub fn literal(value: impl Into<Value>) -> Schema {
    Schema::OneOf(vec![value.into().into()])
}

/// `z.enum(values)`
pub fn one_of(values: &[&str]) -> Schema {
    Schema::OneOf(values.iter().map(|value| Units::from(*value).into()).collect())
}

/// `z.number().int().positive()`
pub fn positive_int() -> Schema {
    Schema::Number(vec![NumberRule::Int, NumberRule::Positive])
}

pub(crate) fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("a constant pattern")
}

/// One entry of `error.issues`. The path and the message come after the other fields.
#[derive(Clone, Debug)]
struct Issue {
    fields: Map<String, Value>,
    path: Vec<Value>,
    message: String,
    /// Not `continue: true`: the value has no use for the checks after it.
    is_end: bool,
}

impl Issue {
    fn to_json(&self) -> Value {
        let mut map = self.fields.clone();
        map.insert("path".into(), self.path.clone().into());
        map.insert("message".into(), self.message.clone().into());
        Value::Object(map)
    }
}

/// `ZodError`. With no issue it is the `TypeError` that ends a check, also the one of `safeParse`: see `is_thrown`.
#[derive(Clone, Debug)]
pub struct ZodError(Vec<Issue>);

impl ZodError {
    /// JavaScript cannot make a number of a `length` such as `{"toString":1}`. An agent then sees only the text of this error.
    pub fn is_thrown(&self) -> bool {
        self.0.is_empty()
    }

    /// The path and the message of each issue, for a caller that writes its own text from them.
    pub fn issues(&self) -> impl Iterator<Item = (&[Value], &str)> {
        self.0.iter().map(|issue| (&*issue.path, &*issue.message))
    }
}

impl fmt::Display for ZodError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_thrown() {
            return formatter.write_str("No default value");
        }
        formatter.write_str(&js::stringify_pretty(&self.0.iter().map(Issue::to_json).collect()))
    }
}

impl std::error::Error for ZodError {}

impl From<ZodError> for io::Error {
    fn from(error: ZodError) -> Self {
        Self::other(error)
    }
}

#[derive(Default)]
struct Check {
    path: Vec<Value>,
    issues: Vec<Issue>,
    is_thrown: bool,
}

impl Schema {
    /// `schema.parse(value)`; `None` is `undefined`.
    pub fn parse(&self, value: Option<&Lossless>) -> Result<Lossless, ZodError> {
        let mut check = Check::default();
        let value = check.value(self, value);
        if check.is_thrown {
            return Err(ZodError(vec![]));
        }
        if check.issues.is_empty() { Ok(value) } else { Err(ZodError(check.issues)) }
    }

    /// `schema.safeParse(value).data`. It is also `None` for a value where `safeParse` throws.
    pub fn fit(&self, value: &Lossless) -> Option<Lossless> {
        self.parse(Some(value)).ok()
    }
}

impl Check {
    fn fail(&mut self, fields: Value, message: String) {
        let Value::Object(fields) = fields else { unreachable!("each caller gives an object") };
        let is_end = matches!(fields["code"].as_str(), Some("invalid_type" | "invalid_value" | "invalid_union"));
        self.issues.push(Issue { fields, path: self.path.clone(), message, is_end });
    }

    fn wrong_type(&mut self, expected: &str, value: Option<&Lossless>) -> Lossless {
        let received = match value {
            None => "undefined",
            Some(Lossless::Null) => "null",
            Some(Lossless::Bool(_)) => "boolean",
            Some(Lossless::Number(value)) if value.is_nan() => "NaN",
            Some(Lossless::Number(value)) if value.is_infinite() => {
                if value.is_sign_negative() {
                    "-Infinity"
                } else {
                    "Infinity"
                }
            }
            Some(Lossless::Number(_)) => "number",
            Some(Lossless::String(_)) => "string",
            Some(Lossless::Array(_)) => "array",
            Some(Lossless::Object(_)) => "object",
        };
        let mut fields = json!({ "expected": expected, "code": "invalid_type" });
        if expected == "number" && matches!(received, "NaN" | "Infinity" | "-Infinity") {
            fields["received"] = received.into();
        }
        self.fail(fields, format!("Invalid input: expected {expected}, received {received}"));
        Lossless::Null
    }

    /// The value for the caller. It has no meaning after an issue.
    fn value(&mut self, schema: &Schema, value: Option<&Lossless>) -> Lossless {
        match (schema, value) {
            (Schema::Unknown, _) => value.cloned().unwrap_or(Lossless::Null),
            (Schema::Nullable(_), Some(Lossless::Null)) => Lossless::Null,
            (Schema::Nullable(schema), _) => self.value(schema, value),
            (Schema::Bool, Some(value @ Lossless::Bool(_))) => value.clone(),
            (Schema::Bool, _) => self.wrong_type("boolean", value),
            (Schema::Text(rules), Some(Lossless::String(text))) => {
                self.text(rules, text);
                text.clone().into()
            }
            (Schema::Text(rules), _) => {
                self.wrong_type("string", value);
                for rule in rules {
                    match *rule {
                        TextRule::Min(least) => self.other_length(value, Some(least), None),
                        TextRule::Max(most) => self.other_length(value, None, Some(most)),
                        TextRule::Uuid(_)
                        | TextRule::Pattern(_)
                        | TextRule::PatternNamed(_, _)
                        | TextRule::Refine(_) => {}
                    }
                }
                Lossless::Null
            }
            (Schema::Number(rules), Some(Lossless::Number(number))) if number.is_finite() => {
                self.number(rules, *number);
                Lossless::Number(*number)
            }
            (Schema::Number(_), _) => self.wrong_type("number", value),
            (Schema::OneOf(values), Some(value)) if values.contains(value) => value.clone(),
            (Schema::OneOf(values), _) => {
                let texts: Vec<String> = values.iter().map(js::stringify_lossless).collect();
                let message = match &*texts {
                    [text] => format!("Invalid input: expected {text}"),
                    texts => format!("Invalid option: expected one of {}", texts.join("|")),
                };
                let values: Value = values.iter().map(Lossless::to_value).collect();
                self.fail(json!({ "code": "invalid_value", "values": values }), message);
                Lossless::Null
            }
            (Schema::List(schema, least, most), Some(Lossless::Array(items))) => {
                let mut list = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    self.path.push(index.into());
                    list.push(self.value(schema, Some(item)));
                    self.path.pop();
                }
                self.size("array", Some("items"), items.len() as f64, *least, *most);
                Lossless::Array(list)
            }
            (Schema::List(_, least, most), _) => {
                self.wrong_type("array", value);
                self.other_length(value, *least, *most);
                Lossless::Null
            }
            (Schema::Record(schema), Some(Lossless::Object(entries))) => {
                let mut map = IndexMap::with_capacity(entries.len());
                // zod leaves this one key out.
                for (key, value) in entries.iter().filter(|(key, _)| **key != Units::from("__proto__")) {
                    self.path.push(key.to_string_lossy().into());
                    map.insert(key.clone(), self.value(schema, Some(value)));
                    self.path.pop();
                }
                Lossless::Object(map)
            }
            (Schema::Record(_), _) => self.wrong_type("record", value),
            (Schema::Object(fields) | Schema::Strict(fields), Some(Lossless::Object(entries))) => {
                let result = self.fields(fields, entries);
                if matches!(schema, Schema::Strict(_)) {
                    self.no_other_keys(fields, entries);
                }
                result
            }
            (Schema::Object(_) | Schema::Strict(_), _) => self.wrong_type("object", value),
            (Schema::Union(schemas), _) => {
                let mut errors = Vec::with_capacity(schemas.len());
                for schema in schemas {
                    match schema.parse(value) {
                        Ok(value) => return value,
                        Err(error) if error.is_thrown() => {
                            self.is_thrown = true;
                            return Lossless::Null;
                        }
                        Err(ZodError(issues)) => errors.push(issues),
                    }
                }
                // The one schema that fits but for its checks gives its own issues.
                let mut close = errors.iter().filter(|issues| !issues.iter().any(|issue| issue.is_end));
                if let (Some(issues), None) = (close.next(), close.next()) {
                    let path = &self.path;
                    let inside = |issue: &Issue| Issue { path: [&**path, &*issue.path].concat(), ..issue.clone() };
                    self.issues.extend(issues.iter().map(inside));
                    return Lossless::Null;
                }
                let errors: Value =
                    errors.iter().map(|issues| issues.iter().map(Issue::to_json).collect::<Value>()).collect();
                self.fail(json!({ "code": "invalid_union", "errors": errors }), "Invalid input".into());
                Lossless::Null
            }
        }
    }

    fn fields(&mut self, fields: &[(&'static str, Field)], entries: &IndexMap<Units, Lossless>) -> Lossless {
        let mut map = IndexMap::with_capacity(fields.len());
        for (name, field) in fields {
            let key = Units::from(*name);
            let value = entries.get(&key);
            let schema = match (field, value) {
                (Field::Optional(_), None) => continue,
                (Field::Default(_, value), None) => {
                    map.insert(key, value.clone());
                    continue;
                }
                (Field::Needed(schema) | Field::Optional(schema) | Field::Default(schema, _), _) => schema,
            };
            self.path.push((*name).into());
            map.insert(key, self.value(schema, value));
            self.path.pop();
        }
        Lossless::Object(map)
    }

    fn no_other_keys(&mut self, fields: &[(&'static str, Field)], entries: &IndexMap<Units, Lossless>) {
        let known: Vec<Units> = fields.iter().map(|(name, _)| Units::from(*name)).collect();
        let keys: Vec<String> = entries.keys().filter(|key| !known.contains(key)).map(Units::to_string_lossy).collect();
        if !keys.is_empty() {
            let names: Vec<String> = keys.iter().map(|key| format!("\"{key}\"")).collect();
            let message = format!("Unrecognized key{}: {}", if keys.len() > 1 { "s" } else { "" }, names.join(", "));
            self.fail(json!({ "code": "unrecognized_keys", "keys": keys }), message);
        }
    }

    /// The checks of a length look at each value that has one, also at a value of another type.
    fn other_length(&mut self, value: Option<&Lossless>, least: Option<usize>, most: Option<usize>) {
        match value {
            Some(Lossless::Array(items)) => self.size("array", Some("items"), items.len() as f64, least, most),
            Some(Lossless::String(text)) => self.size("string", Some("characters"), code_points(text), least, most),
            Some(value @ Lossless::Object(_)) if least.is_some() || most.is_some() => {
                match value.get("length").map(|length| js::try_number_of(&length.to_value())) {
                    Some(Ok(length)) => self.size("unknown", None, length, least, most),
                    Some(Err(_)) => self.is_thrown = true,
                    None => {}
                }
            }
            _ => {}
        }
    }

    /// NaN is too small and too big.
    fn size(&mut self, origin: &str, things: Option<&str>, size: f64, least: Option<usize>, most: Option<usize>) {
        let range = |limit: String| match things {
            Some(things) => format!("expected {origin} to have {limit} {things}"),
            None => format!("expected {origin} to be {limit}"),
        };
        let compare = |limit: usize| size.partial_cmp(&(limit as f64));
        if let Some(least) = least.filter(|least| compare(*least).is_none_or(Ordering::is_lt)) {
            let fields = json!({ "origin": origin, "code": "too_small", "minimum": least, "inclusive": true });
            self.fail(fields, format!("Too small: {}", range(format!(">={least}"))));
        }
        if let Some(most) = most.filter(|most| compare(*most).is_none_or(Ordering::is_gt)) {
            let fields = json!({ "origin": origin, "code": "too_big", "maximum": most, "inclusive": true });
            self.fail(fields, format!("Too big: {}", range(format!("<={most}"))));
        }
    }

    fn text(&mut self, rules: &[TextRule], text: &Units) {
        for rule in rules {
            let (format, regex, display, message) = match rule {
                TextRule::Min(least) => {
                    self.size("string", Some("characters"), code_points(text), Some(*least), None);
                    continue;
                }
                TextRule::Max(most) => {
                    self.size("string", Some("characters"), code_points(text), None, Some(*most));
                    continue;
                }
                TextRule::Uuid(regex) => ("uuid", regex, regex.as_str(), "Invalid UUID".to_owned()),
                TextRule::Pattern(regex) => {
                    ("regex", regex, regex.as_str(), format!("Invalid string: must match pattern /{}/", regex.as_str()))
                }
                TextRule::PatternNamed(regex, display) => {
                    ("regex", regex, *display, format!("Invalid string: must match pattern /{display}/"))
                }
                TextRule::Refine(predicate) => {
                    if !predicate(&text.to_string_lossy()) {
                        self.fail(json!({ "code": "custom" }), "Invalid input".into());
                    }
                    continue;
                }
            };
            // The patterns have only ASCII, so a lone surrogate never fits.
            if !regex.is_match(&text.to_string_lossy()) {
                let pattern = format!("/{display}/");
                let fields =
                    json!({ "origin": "string", "code": "invalid_format", "format": format, "pattern": pattern });
                self.fail(fields, message);
            }
        }
    }

    fn number(&mut self, rules: &[NumberRule], number: f64) {
        for rule in rules {
            match *rule {
                NumberRule::Int if number.fract() != 0.0 => {
                    let fields = json!({ "expected": "int", "format": "safeint", "code": "invalid_type" });
                    self.fail(fields, "Invalid input: expected int, received number".into());
                    // Only this check ends the others.
                    return;
                }
                NumberRule::Int if number.abs() > MAX_SAFE => {
                    let (code, name, sign, limit, words) = if number > 0.0 {
                        ("too_big", "maximum", "<=", MAX_SAFE, "Too big")
                    } else {
                        ("too_small", "minimum", ">=", -MAX_SAFE, "Too small")
                    };
                    let limit = js::number(limit);
                    let fields = json!({ "code": code, name: limit, "note": "Integers must be within the safe integer range.",
                        "origin": "int", "inclusive": true });
                    self.fail(fields, format!("{words}: expected int to be {sign}{limit}"));
                }
                NumberRule::Positive if number <= 0.0 => {
                    let fields = json!({ "origin": "number", "code": "too_small", "minimum": 0, "inclusive": false });
                    self.fail(fields, "Too small: expected number to be >0".into());
                }
                NumberRule::Min(least) if number < least => {
                    let least = js::number(least);
                    let fields =
                        json!({ "origin": "number", "code": "too_small", "minimum": least, "inclusive": true });
                    self.fail(fields, format!("Too small: expected number to be >={least}"));
                }
                NumberRule::Max(most) if number > most => {
                    let most = js::number(most);
                    let fields = json!({ "origin": "number", "code": "too_big", "maximum": most, "inclusive": true });
                    self.fail(fields, format!("Too big: expected number to be <={most}"));
                }
                _ => {}
            }
        }
    }
}

fn code_points(text: &Units) -> f64 {
    char::decode_utf16(text.as_slice().iter().copied()).count() as f64
}

/// `object[key]` of a checked value, as a text for a reader; `None` for a missing key.
pub(crate) fn text_of(value: &Lossless, key: &str) -> Option<String> {
    units_of(value, key).map(Units::to_string_lossy)
}

/// `object[key]` of a checked value.
pub(crate) fn units_of<'a>(value: &'a Lossless, key: &str) -> Option<&'a Units> {
    match value.get(key) {
        Some(Lossless::String(text)) => Some(text),
        _ => None,
    }
}

/// `object[key]` of a checked value.
pub(crate) fn number_of(value: &Lossless, key: &str) -> Option<f64> {
    match value.get(key) {
        Some(Lossless::Number(number)) => Some(*number),
        _ => None,
    }
}

/// `object[key]` of a checked value; empty for a missing key.
pub(crate) fn list_of<'a>(value: &'a Lossless, key: &str) -> &'a [Lossless] {
    match value.get(key) {
        Some(Lossless::Array(items)) => items,
        _ => &[],
    }
}
