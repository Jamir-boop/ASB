//! The parts of an HTTP server that the engine and the gateway share (port of `src/local-http.mjs`).

use std::fmt;
use std::io::Write;

use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use http::{Response, header::CONTENT_TYPE};
use serde_json::{Value, json};

use crate::js::{self, Lossless};
use crate::text::Utf8Decoder;

/// `sendJson(response, statusCode, body)`. Node.js sends such a body with `Transfer-Encoding: chunked` and no `Content-Length`.
/// `send_json_lossless` is for a body with text of another program that must keep a lone surrogate.
pub fn send_json(status_code: u16, body: &Value) -> Response<Vec<u8>> {
    send_json_text(status_code, js::stringify(body))
}

pub fn send_json_lossless(status_code: u16, body: &Lossless) -> Response<Vec<u8>> {
    send_json_text(status_code, js::stringify_lossless(body))
}

fn send_json_text(status_code: u16, text: String) -> Response<Vec<u8>> {
    Response::builder()
        .status(status_code)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .body(text.into_bytes())
        .expect("a fixed header and a status code of the engine")
}

pub fn thread_not_found() -> Response<Vec<u8>> {
    send_json(404, &json!({ "error": "Thread not found" }))
}

/// A missing header means identity; gzip (or *) with q=0 refuses gzip.
pub fn accepts_gzip(header: Option<&str>) -> bool {
    let (mut gzip, mut any) = (None, None);
    for part in header.unwrap_or("").split(',') {
        let mut items = part.split(';').map(|item| js::trim(item).to_lowercase());
        let coding = items.next();
        let weight = items.find_map(|item| item.strip_prefix("q=").map(js::parse_number)).unwrap_or(1.0);
        match coding.as_deref() {
            Some("gzip") => gzip = Some(weight),
            Some("*") => any = Some(weight),
            _ => {}
        }
    }
    gzip.or(any).unwrap_or(0.0) > 0.0
}

/// Level 1 of Node.js: level 2 of zlib-rs gives its size, and level 1 of zlib-rs is a weaker method (40% larger).
const FAST: Compression = Compression::new(2);

const GZIP_HEADER: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];

/// The compressed start of a reply: see `gzip_head`.
pub struct GzipHead {
    deflated: Vec<u8>,
    crc: Crc,
}

/// One gzip member of a long head that compresses once and a short tail for each reply. Browsers read only the first member of a
/// gzip body, so the head is a raw deflate stream that ends on a byte boundary with no final block, and the tail ends the stream.
pub fn gzip_head(text: &str) -> GzipHead {
    let mut encoder = DeflateEncoder::new(Vec::new(), FAST);
    // The flush ends the block on a byte boundary (Z_SYNC_FLUSH).
    encoder.write_all(text.as_bytes()).and_then(|()| encoder.flush()).expect("a write to memory");
    let deflated = encoder.get_ref().clone();
    let mut crc = Crc::new();
    crc.update(text.as_bytes());
    GzipHead { deflated, crc }
}

pub fn gzip_with_tail(head: &GzipHead, text: &str) -> Vec<u8> {
    let mut crc = Crc::new();
    crc.combine(&head.crc);
    crc.update(text.as_bytes());
    let mut encoder = DeflateEncoder::new(Vec::new(), FAST);
    encoder.write_all(text.as_bytes()).expect("a write to memory");
    let tail = encoder.finish().expect("a write to memory");
    [&GZIP_HEADER[..], &head.deflated, &tail, &crc.sum().to_le_bytes(), &crc.amount().to_le_bytes()].concat()
}

/// A whole number from 0 for a setting: `fallback` when the text is missing or no number. An empty text is 0, as in JavaScript.
pub fn positive_integer(value: Option<&str>, fallback: f64) -> f64 {
    match value.map(js::parse_number) {
        Some(number) if number.is_finite() && number >= 0.0 => number.floor(),
        _ => fallback,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyError {
    /// Status 413.
    TooLarge,
    /// A `SyntaxError` in the baseline: the route chooses the status and the text.
    Syntax(js::JsonSyntaxError),
}

impl fmt::Display for BodyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => formatter.write_str("Request body too large"),
            Self::Syntax(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for BodyError {}

pub const DEFAULT_BODY_LIMIT: usize = 64 * 1024;

/// `readJsonBody(request, limit)`: give each chunk to `push`, and stop at an error; then `finish` parses the body.
pub struct JsonBody {
    limit: usize,
    text: String,
    length: usize,
    decoder: Utf8Decoder,
}

impl JsonBody {
    /// `limit` counts UTF-16 units, not bytes.
    pub fn new(limit: usize) -> Self {
        Self { limit, text: String::new(), length: 0, decoder: Utf8Decoder::default() }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<(), BodyError> {
        let added = self.decoder.push(chunk);
        self.append(&added)
    }

    fn append(&mut self, text: &str) -> Result<(), BodyError> {
        self.length += js::utf16_len(text);
        self.text.push_str(text);
        if self.length > self.limit { Err(BodyError::TooLarge) } else { Ok(()) }
    }

    /// An empty body is an empty object. `finish_lossless` is for a body with text that ASB sends on or compares.
    pub fn finish(self) -> Result<Value, BodyError> {
        js::parse(&self.text()?).map_err(BodyError::Syntax)
    }

    pub fn finish_lossless(self) -> Result<Lossless, BodyError> {
        js::parse_lossless(&self.text()?).map_err(BodyError::Syntax)
    }

    fn text(mut self) -> Result<String, BodyError> {
        let rest = self.decoder.finish();
        self.append(&rest)?;
        Ok(if js::trim(&self.text).is_empty() { "{}".into() } else { self.text })
    }
}

/// Exactly the required keys, and only these optional ones.
pub fn exact_keys(value: &Value, required: &[&str], optional: &[&str]) -> bool {
    value.as_object().is_some_and(|map| {
        required.iter().all(|key| map.contains_key(*key))
            && map.keys().all(|key| required.contains(&key.as_str()) || optional.contains(&key.as_str()))
    })
}

pub fn parse_boolean_search_param(value: Option<&str>) -> bool {
    matches!(value.unwrap_or("").to_lowercase().as_str(), "1" | "true" | "yes" | "on")
}
