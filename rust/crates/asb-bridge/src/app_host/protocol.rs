//! Private stdio line protocol between the ASB extension inside Pi or OpenCode and its helper process.
//! An installed extension can be older than this program, so each part after the first release is optional.
//!
//! One JSON object per line. Lines that are not valid JSON objects with a string `t` field are skipped.
//! Only `\n` ends a line: JSON escapes it in a text, but not U+2028 and U+2029.

use asb_core::js::{self, Lossless, Units};
use indexmap::IndexMap;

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
        cwd: Option<Units>,
        title: Option<Units>,
    },
    State {
        state: PiState,
        /// `prompting`, `bypass`, or `unknown`.
        mode: Option<String>,
        title: Option<Units>,
    },
    /// The last input of the session is this one, which no delivery of this process put there.
    Human {
        id: String,
    },
    /// The questions and approvals that wait for the user.
    Waits(Waits),
    Call {
        id: Units,
        tool: Units,
        args: Option<Lossless>,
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
        id: Units,
    },
    Shutdown,
}

/// Message from the helper to the extension.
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

/// Encodes one helper-to-extension message as lossless JSON followed by `\n`.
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

/// Parses one extension-to-sidecar JSON line; `None` for a line that is no known message.
pub fn parse_to_host(line: &str) -> Option<ToHost> {
    let Lossless::Object(map) = js::parse_lossless(line).ok()? else {
        return None;
    };
    let field = |name: &str| map.get(&Units::from(name));
    let text = |name: &str| match field(name) {
        Some(Lossless::String(u)) => Some(u.clone()),
        _ => None,
    };
    let lossy = |name: &str| text(name).map(|id| id.to_string_lossy());
    let filled = |name: &str| lossy(name).filter(|text| !text.is_empty());
    let count = |name: &str| match field(name) {
        Some(Lossless::Number(number)) => Some(*number as i64),
        _ => None,
    };
    let tag = text("t")?;
    match tag.to_string_lossy().as_str() {
        "hello" => Some(ToHost::Hello {
            // The host then answers that the session ID is wrong.
            session_id: lossy("sessionId").unwrap_or_default(),
            cwd: text("cwd"),
            title: text("title"),
        }),
        "state" => Some(ToHost::State {
            state: PiState::from_str_exact(&lossy("state")?)?,
            mode: lossy("mode").filter(|mode| matches!(&**mode, "prompting" | "bypass" | "unknown")),
            title: text("title"),
        }),
        "human" => Some(ToHost::Human { id: filled("id")? }),
        "waits" => Some(ToHost::Waits(Waits {
            approvals: count("approvals")?,
            questions: count("questions")?,
            approval_at: count("approvalAt"),
            question_at: count("questionAt"),
        })),
        "call" => Some(ToHost::Call { id: text("id")?, tool: text("tool")?, args: field("args").cloned() }),
        "delivered" => Some(ToHost::Delivered { id: lossy("id"), native_id: filled("nativeId") }),
        "refused" => Some(ToHost::Refused { id: lossy("id"), reason: filled("reason") }),
        "failed" => Some(ToHost::Failed { id: lossy("id") }),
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
