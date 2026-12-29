//! Private stdio line protocol between the ASB Pi extension and its sidecar (`bridge/src/pi-protocol.ts`).
//!
//! One JSON object per line. Lines that are not valid JSON objects with a string `t` field are skipped.
//! Line splitting matches `node:readline` with `crlfDelay: Infinity`: `\n`, `\r\n`, `\r`, U+2028, and U+2029
//! end a line, and a trailing non-empty line at EOF counts (BRH-312, BRH-353).

use asb_core::js::{self, Lossless, Units};
use indexmap::IndexMap;

/// Delivery kind for Pi's `sendUserMessage`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiKind {
    Phone,
    Peer,
    Connector,
}

impl PiKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Phone => "phone",
            Self::Peer => "peer",
            Self::Connector => "connector",
        }
    }
}

/// Turn state reported by the Pi extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiState {
    Idle,
    Working,
}

impl PiState {
    pub fn from_str_exact(text: &str) -> Option<Self> {
        match text {
            "idle" => Some(Self::Idle),
            "working" => Some(Self::Working),
            _ => None,
        }
    }
}

/// Parsed message from the Pi extension to the sidecar.
#[derive(Clone, Debug, PartialEq)]
pub enum ToHost {
    Hello {
        /// `String(hello.sessionId)` (missing becomes `"undefined"`).
        session_id: String,
        /// `typeof hello.cwd === 'string' ? hello.cwd : undefined`.
        cwd: Option<Units>,
        /// `typeof hello.title === 'string' ? hello.title : undefined`.
        title: Option<Units>,
    },
    State(PiState),
    Call {
        /// `String(message.id)` (lossless when string, coerced otherwise).
        id: Units,
        /// `String(message.tool)` (lossless when string, coerced otherwise).
        tool: Units,
        /// Raw `message.args` (`None` when absent).
        args: Option<Lossless>,
    },
    Delivered {
        /// `message.id` only matches string keys in `waiting`/`late`.
        id: Option<String>,
    },
    Refused {
        id: Option<String>,
        /// `message.reason || 'Pi refused the message.'` evaluated with JS truthiness.
        reason: Option<String>,
    },
    Shutdown,
}

/// Message from the sidecar to the Pi extension.
#[derive(Clone, Debug, PartialEq)]
pub enum ToExtension {
    Ready,
    Deliver { id: Units, kind: PiKind, text: Units },
    Result { id: Units, ok: bool, text: Units },
    Status { receiver: bool, reason: Units },
}

/// `unavailable(reason)`: removes at most one trailing period and wraps with the fixed prefix.
pub fn unavailable(reason: &str) -> String {
    format!("ASB Bridge is not available: {}.", reason.strip_suffix('.').unwrap_or(reason))
}

fn object(entries: impl IntoIterator<Item = (&'static str, Lossless)>) -> Lossless {
    let mut map = IndexMap::new();
    for (k, v) in entries {
        map.insert(Units::from(k), v);
    }
    Lossless::Object(map)
}

/// Encodes one sidecar-to-extension message as lossless JSON followed by `\n`.
pub fn encode_to_extension(message: &ToExtension) -> String {
    let value = match message {
        ToExtension::Ready => object([("t", Units::from("ready").into())]),
        ToExtension::Deliver { id, kind, text } => object([
            ("t", Units::from("deliver").into()),
            ("id", id.clone().into()),
            ("kind", Units::from(kind.as_str()).into()),
            ("text", text.clone().into()),
        ]),
        ToExtension::Result { id, ok, text } => object([
            ("t", Units::from("result").into()),
            ("id", id.clone().into()),
            ("ok", Lossless::Bool(*ok)),
            ("text", text.clone().into()),
        ]),
        ToExtension::Status { receiver, reason } => object([
            ("t", Units::from("status").into()),
            ("receiver", Lossless::Bool(*receiver)),
            ("reason", reason.clone().into()),
        ]),
    };
    let mut line = js::stringify_lossless(&value);
    line.push('\n');
    line
}

/// Parses one line as a JSON object with a string `t` field; returns `None` for any other line.
pub fn parse_protocol_object(line: &str) -> Option<Lossless> {
    let parsed = js::read_lossless(line).ok()?;
    match &parsed {
        Lossless::Object(map) if matches!(map.get(&Units::from("t")), Some(Lossless::String(_))) => Some(parsed),
        _ => None,
    }
}

/// `String(value)` in JS, preserving lone surrogates when `value` is already a string.
fn js_coerce_units(value: Option<&Lossless>) -> Units {
    match value {
        None => Units::from("undefined"),
        Some(Lossless::String(units)) => units.clone(),
        Some(other) => Units::from(js::string_of(&other.to_value()).as_ref()),
    }
}

/// JS truthiness check for `message.reason || 'Pi refused the message.'`.
fn js_truthy_reason(value: Option<&Lossless>) -> Option<String> {
    let value = value?;
    let truthy = match value {
        Lossless::Null => false,
        Lossless::Bool(b) => *b,
        Lossless::Number(n) => *n != 0.0 && !n.is_nan(),
        Lossless::String(u) => !u.is_empty(),
        Lossless::Array(_) | Lossless::Object(_) => true,
    };
    if !truthy {
        return None;
    }
    Some(match value {
        Lossless::String(u) => u.to_string_lossy(),
        other => js::string_of(&other.to_value()).into_owned(),
    })
}

/// Parses one extension-to-sidecar JSON line with the exact coercions of `pi-host.ts`.
/// Returns `None` for invalid JSON, non-objects, missing/non-string `t`, unknown `t`, or invalid `state`.
pub fn parse_to_host(line: &str) -> Option<ToHost> {
    let Lossless::Object(map) = js::read_lossless(line).ok()? else {
        return None;
    };
    let field = |name: &str| map.get(&Units::from(name));
    let text = |name: &str| match field(name) {
        Some(Lossless::String(u)) => Some(u.clone()),
        _ => None,
    };
    let tag = text("t")?;
    match tag.to_string_lossy().as_str() {
        "hello" => Some(ToHost::Hello {
            session_id: js_coerce_units(field("sessionId")).to_string_lossy(),
            cwd: text("cwd"),
            title: text("title"),
        }),
        "state" => PiState::from_str_exact(&text("state")?.to_string_lossy()).map(ToHost::State),
        "call" => Some(ToHost::Call {
            id: js_coerce_units(field("id")),
            tool: js_coerce_units(field("tool")),
            args: field("args").cloned(),
        }),
        "delivered" => Some(ToHost::Delivered { id: text("id").map(|u| u.to_string_lossy()) }),
        "refused" => Some(ToHost::Refused {
            id: text("id").map(|u| u.to_string_lossy()),
            reason: js_truthy_reason(field("reason")),
        }),
        "shutdown" => Some(ToHost::Shutdown),
        _ => None,
    }
}

/// Streaming UTF-8 + `node:readline` (`crlfDelay: Infinity`) line splitter.
/// Splits on `\n`, `\r\n`, `\r`, U+2028, and U+2029, and emits a final non-empty line on EOF.
#[derive(Default)]
pub struct LineReader {
    pending_utf8: Vec<u8>,
    buf: String,
    saw_cr: bool,
}

impl LineReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one chunk of bytes and returns all completed lines in order.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut decoded = String::new();
        let bytes: Vec<u8> = if self.pending_utf8.is_empty() {
            chunk.to_vec()
        } else {
            let mut combined = std::mem::take(&mut self.pending_utf8);
            combined.extend_from_slice(chunk);
            combined
        };
        let mut rest = bytes.as_slice();
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    decoded.push_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        decoded.push_str(std::str::from_utf8(&rest[..valid_up_to]).expect("valid utf8 prefix"));
                    }
                    if let Some(len) = err.error_len() {
                        decoded.push('\u{FFFD}');
                        rest = &rest[valid_up_to + len..];
                    } else {
                        self.pending_utf8.extend_from_slice(&rest[valid_up_to..]);
                        break;
                    }
                }
            }
        }
        let mut out = Vec::new();
        for ch in decoded.chars() {
            if self.saw_cr {
                self.saw_cr = false;
                if ch == '\n' {
                    continue;
                }
            }
            match ch {
                '\r' => {
                    out.push(std::mem::take(&mut self.buf));
                    self.saw_cr = true;
                }
                '\n' | '\u{2028}' | '\u{2029}' => {
                    out.push(std::mem::take(&mut self.buf));
                }
                _ => self.buf.push(ch),
            }
        }
        out
    }

    /// Flushes any trailing incomplete UTF-8 bytes and returns the final non-empty line, if any.
    pub fn finish(&mut self) -> Option<String> {
        if !self.pending_utf8.is_empty() {
            let trailing = std::mem::take(&mut self.pending_utf8);
            self.buf.push_str(&String::from_utf8_lossy(&trailing));
        }
        self.saw_cr = false;
        if self.buf.is_empty() { None } else { Some(std::mem::take(&mut self.buf)) }
    }
}
