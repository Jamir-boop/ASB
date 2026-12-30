//! Private stdio line protocol between the ASB extension inside Pi or OpenCode and its helper process.
//! An installed extension can be older than this program, so each part after the first release is optional.
//!
//! One JSON object per line. Lines that are not valid JSON objects with a string `t` field are skipped.
//! Only `\n` ends a line: JSON escapes it in a text, but not U+2028 and U+2029.

use asb_core::js;
use serde_json::{Value, json};

use crate::bridge::Waits;

/// Delivery kind: the extension picks the way into the session by it.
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

/// Turn state reported by the extension.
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

/// Parsed message from the extension to the helper.
#[derive(Clone, Debug, PartialEq)]
pub enum ToHost {
    Hello {
        session_id: String,
        cwd: Option<String>,
        title: Option<String>,
    },
    State {
        state: PiState,
        /// `prompting`, `bypass`, or `unknown`.
        mode: Option<String>,
        title: Option<String>,
    },
    /// The last input of the session is this one, which no delivery of this process put there.
    Human {
        id: String,
    },
    /// The questions and approvals that wait for the user.
    Waits(Waits),
    Call {
        id: String,
        tool: String,
        args: Option<Value>,
    },
    Delivered {
        id: Option<String>,
        /// The ID that the app gave to the input.
        native_id: Option<String>,
    },
    /// Nothing reached the session.
    Refused {
        id: Option<String>,
        /// `None` also for an empty text.
        reason: Option<String>,
    },
    /// The app gave an error, so the message can be in the session.
    Failed {
        id: Option<String>,
    },
    /// Ends an open call for the phone.
    Cancel {
        id: String,
    },
    Shutdown,
}

/// Message from the helper to the extension.
#[derive(Clone, Debug, PartialEq)]
pub enum ToExtension {
    Ready,
    Deliver { id: String, kind: PiKind, text: String },
    Result { id: String, ok: bool, text: String },
    Status { receiver: bool, reason: String },
}

/// `unavailable(reason)`: removes at most one trailing period and wraps with the fixed prefix.
pub fn unavailable(reason: &str) -> String {
    format!("ASB Bridge is not available: {}.", reason.strip_suffix('.').unwrap_or(reason))
}

/// Encodes one helper-to-extension message as JSON followed by `\n`.
pub fn encode_to_extension(message: &ToExtension) -> String {
    let value = match message {
        ToExtension::Ready => json!({ "t": "ready" }),
        ToExtension::Deliver { id, kind, text } => {
            json!({ "t": "deliver", "id": id, "kind": kind.as_str(), "text": text })
        }
        ToExtension::Result { id, ok, text } => json!({ "t": "result", "id": id, "ok": ok, "text": text }),
        ToExtension::Status { receiver, reason } => json!({ "t": "status", "receiver": receiver, "reason": reason }),
    };
    let mut line = js::stringify(&value);
    line.push('\n');
    line
}

/// Parses one extension-to-sidecar JSON line; `None` for a line that is no known message.
pub fn parse_to_host(line: &str) -> Option<ToHost> {
    let message = js::parse(line).ok()?;
    let text = |name: &str| message[name].as_str().map(str::to_owned);
    let filled = |name: &str| text(name).filter(|text| !text.is_empty());
    let count = |name: &str| message[name].as_f64().map(|count| count as i64);
    match message["t"].as_str()? {
        "hello" => Some(ToHost::Hello {
            // The host then answers that the session ID is wrong.
            session_id: text("sessionId").unwrap_or_default(),
            cwd: text("cwd"),
            title: text("title"),
        }),
        "state" => Some(ToHost::State {
            state: PiState::from_str_exact(&text("state")?)?,
            mode: text("mode").filter(|mode| matches!(&**mode, "prompting" | "bypass" | "unknown")),
            title: text("title"),
        }),
        "human" => Some(ToHost::Human { id: filled("id")? }),
        "waits" => Some(ToHost::Waits(Waits {
            approvals: count("approvals")?,
            questions: count("questions")?,
            approval_at: count("approvalAt"),
            question_at: count("questionAt"),
        })),
        "call" => Some(ToHost::Call { id: text("id")?, tool: text("tool")?, args: message.get("args").cloned() }),
        "delivered" => Some(ToHost::Delivered { id: text("id"), native_id: filled("nativeId") }),
        "refused" => Some(ToHost::Refused { id: text("id"), reason: filled("reason") }),
        "failed" => Some(ToHost::Failed { id: text("id") }),
        "cancel" => Some(ToHost::Cancel { id: text("id")? }),
        "shutdown" => Some(ToHost::Shutdown),
        _ => None,
    }
}

/// Splits the bytes of the stream at `\n`.
#[derive(Default)]
pub struct LineReader {
    /// The start of a line that has no end yet.
    rest: Vec<u8>,
}

impl LineReader {
    /// The lines that end in this chunk.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let Some(end) = chunk.iter().rposition(|byte| *byte == b'\n') else {
            self.rest.extend_from_slice(chunk);
            return Vec::new();
        };
        self.rest.extend_from_slice(&chunk[..end]);
        let lines = std::mem::replace(&mut self.rest, chunk[end + 1..].to_vec());
        lines.split(|byte| *byte == b'\n').map(|line| String::from_utf8_lossy(line).into_owned()).collect()
    }
}
