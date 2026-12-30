//! The token counts and the record that each reader gives.

use std::cmp::Ordering;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::js;

/// The token counts of one part. They are doubles, as in the baseline: a source can give a count above 2^53, and `Infinity` from a sum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub uncached: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
}

impl Tokens {
    pub fn from_array([uncached, cache_read, cache_write, output]: [f64; 4]) -> Self {
        Self { uncached, cache_read, cache_write, output }
    }

    /// The counts in the order of `TOKEN_TYPES`.
    pub fn to_array(self) -> [f64; 4] {
        [self.uncached, self.cache_read, self.cache_write, self.output]
    }

    /// Each count of the two with `combine`.
    pub fn zip(self, other: Self, combine: impl Fn(f64, f64) -> f64) -> Self {
        Self {
            uncached: combine(self.uncached, other.uncached),
            cache_read: combine(self.cache_read, other.cache_read),
            cache_write: combine(self.cache_write, other.cache_write),
            output: combine(self.output, other.output),
        }
    }

    pub fn add(&mut self, other: Self) {
        *self = self.zip(other, |a, b| a + b);
    }

    pub fn sum(self) -> f64 {
        self.prompt() + self.output
    }

    /// The input tokens of a request, with the cached ones.
    pub fn prompt(self) -> f64 {
        self.uncached + self.cache_read + self.cache_write
    }

    /// A count is above 0.
    pub fn any(self) -> bool {
        self.to_array().iter().any(|count| *count > 0.0)
    }

    pub fn to_value(self) -> Value {
        json!({
            "uncached": js::number(self.uncached),
            "cacheRead": js::number(self.cache_read),
            "cacheWrite": js::number(self.cache_write),
            "output": js::number(self.output),
        })
    }
}

/// The usage of one model call. It holds tokens only, never message text.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageRecord {
    pub app: &'static str,
    pub timestamp_ms: f64,
    pub model: String,
    pub tokens: Tokens,
    pub dedupe_key: Option<String>,
    /// The session ID, only from the databases of OpenCode and mcode.
    pub session: Option<String>,
}

/// Tokens of one quarter hour or one call for the totals: from a scanned file, a database, the usage ledger, or the saved sessions.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub app: Arc<str>,
    pub model: Arc<str>,
    pub at_ms: f64,
    pub tokens: Tokens,
    /// Parts with the same key are copies, and the first one counts.
    pub key: Option<Arc<str>>,
    pub session: Option<Arc<str>>,
}

/// `typeof value === 'object' && value !== null`: an array is an object, and the `Infinity` of `js::number` is not.
pub(super) fn is_object_or_array(value: &Value) -> bool {
    value.is_array() || is_object(value)
}

pub(super) fn is_object(value: &Value) -> bool {
    value.is_object() && !js::number_of(value).is_infinite()
}

/// The order of `a - b` in a sort of JavaScript. A NaN goes last, so that the order is total: only a number near the largest double makes one.
pub(super) fn compare_numbers(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}
