use std::fmt;

use serde_json::{Map, Value};

use super::py;

/// A session of the dashboard, or another JSON object of the engine.
pub type Row = Map<String, Value>;

/// Reads of a key that can be missing or can have another type.
pub trait RowRead {
    /// The text of the key, or `""`.
    fn text(&self, key: &str) -> &str;
    /// The Python truth value of `row.get(key)`.
    fn truthy(&self, key: &str) -> bool;
    /// The number of the key. A bool is not a number.
    fn millis(&self, key: &str) -> Option<f64>;
}

impl RowRead for Row {
    fn text(&self, key: &str) -> &str {
        self.get(key).and_then(Value::as_str).unwrap_or("")
    }

    fn truthy(&self, key: &str) -> bool {
        self.get(key).is_some_and(py::truthy)
    }

    fn millis(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(py::float_of)
    }
}

/// An object of the engine without a key that the board needs, or with another type, an impossible time, or a number near the limits of a float
/// there. The baseline raises an error here, so the window keeps what it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct BadReply(pub(in crate::logic) String);

impl fmt::Display for BadReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for BadReply {}
