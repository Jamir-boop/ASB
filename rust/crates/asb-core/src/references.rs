//! The one grammar of ASB session references (`src/session-references.mjs`).
//! Full form: `asb:1/<machine-id>/<source-id>/<scope-tag>/<type>:<app-session-id>`.
//! Compact form: `asb:<4-hex-machine-prefix>/<8-char-base32-sha256>`.

use std::fmt;

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::js::{self, Lossless, Units};
use crate::path;
use crate::row::{Row, key};

pub const MAX_REFERENCE_BYTES: usize = 384;
const PROVIDERS: [&str; 6] = ["codex", "claude-desktop-code", "opencode", "antigravity", "pi", "mcode"];

/// The app of a session ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReferenceType {
    Codex,
    ClaudeLocal,
    ClaudeCli,
    ClaudeRemote,
    OpenCode,
    Agy,
    Pi,
    Mcode,
}

impl ReferenceType {
    const ALL: [Self; 8] = [
        Self::Codex,
        Self::ClaudeLocal,
        Self::ClaudeCli,
        Self::ClaudeRemote,
        Self::OpenCode,
        Self::Agy,
        Self::Pi,
        Self::Mcode,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::ClaudeLocal => "claude-local",
            Self::ClaudeCli => "claude-cli",
            Self::ClaudeRemote => "claude-remote",
            Self::OpenCode => "opencode",
            Self::Agy => "agy",
            Self::Pi => "pi",
            Self::Mcode => "mcode",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// The form of the session ID of this app. The app's own text is kept exactly, case included.
    fn is_app_id(self, id: &str) -> bool {
        match self {
            Self::Codex | Self::ClaudeCli | Self::Agy => is_uuid(id),
            Self::ClaudeLocal => id.strip_prefix("local_").is_some_and(is_uuid),
            // The bounded token of `claudeRemoteDeepLink`.
            Self::ClaudeRemote => id.strip_prefix("cse_").or_else(|| id.strip_prefix("session_")).is_some_and(is_token),
            // For Pi, the record name rule of its reader.
            Self::OpenCode | Self::Pi => is_token(id),
            Self::Mcode => id.strip_prefix("mvs_").is_some_and(|id| is_lower_hex(id, 32)),
        }
    }
}

/// A UUID in any case.
pub fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `^[A-Za-z0-9_-]{1,128}$`
pub fn is_token(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn is_lower_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// `^[a-z0-9][a-z0-9-]{0,79}$`
fn valid_source_id(text: &str) -> bool {
    (1..=80).contains(&text.len())
        && !text.starts_with('-')
        && text.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

pub fn valid_machine_id(value: &str) -> bool {
    is_lower_hex(value, 16)
}

pub fn valid_scope_tag(value: &str) -> bool {
    is_lower_hex(value, 32)
}

/// 1 to `MAX_REFERENCE_BYTES` printable ASCII characters with no space.
fn is_printable(text: &str) -> bool {
    (1..=MAX_REFERENCE_BYTES).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_graphic())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReferenceError {
    Invalid,
    /// A form of a later ASB.
    UnsupportedVersion,
}

impl ReferenceError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid-reference",
            Self::UnsupportedVersion => "unsupported-reference-version",
        }
    }
}

impl fmt::Display for ReferenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Invalid => "This is not a valid session reference.",
            Self::UnsupportedVersion => "This session reference has an unsupported version.",
        })
    }
}

impl std::error::Error for ReferenceError {}

/// The parts of a full reference, which `parse_reference` and `new` have checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    machine_id: String,
    source_id: String,
    scope_tag: String,
    kind: ReferenceType,
    app_id: String,
}

impl Reference {
    /// `formatReference`: the display text of the result is the reference.
    pub fn new(
        machine_id: &str,
        source_id: &str,
        scope_tag: &str,
        kind: ReferenceType,
        app_id: &str,
    ) -> Result<Self, ReferenceError> {
        let reference = Self {
            machine_id: machine_id.to_owned(),
            source_id: source_id.to_owned(),
            scope_tag: scope_tag.to_owned(),
            kind,
            app_id: app_id.to_owned(),
        };
        // The parser checks every field, so a field cannot add a segment or hide another one.
        if parse_reference(&reference.to_string())? == reference { Ok(reference) } else { Err(ReferenceError::Invalid) }
    }

    pub fn machine_id(&self) -> &str {
        &self.machine_id
    }

    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    pub fn scope_tag(&self) -> &str {
        &self.scope_tag
    }

    pub fn kind(&self) -> ReferenceType {
        self.kind
    }

    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    /// The 17 characters `asb:<4-hex-machine>/<8-char lowercase RFC 4648 base32 of SHA-256(full)>` (`formatCompactReference`).
    pub fn compact(&self) -> String {
        const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
        let digest = Sha256::digest(self.to_string());
        let bits = digest[..5].iter().fold(0_u64, |bits, byte| bits << 8 | u64::from(*byte));
        let hash: String = (0..8).rev().map(|index| char::from(BASE32[(bits >> (index * 5) & 31) as usize])).collect();
        format!("asb:{}/{hash}", &self.machine_id[..4])
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine_id, source_id, scope_tag, kind, app_id } = self;
        write!(formatter, "asb:1/{machine_id}/{source_id}/{scope_tag}/{}:{app_id}", kind.name())
    }
}

/// Reads the full form.
pub fn parse_reference(text: &str) -> Result<Reference, ReferenceError> {
    let invalid = ReferenceError::Invalid;
    let parts: Vec<&str> =
        text.strip_prefix("asb:").filter(|_| is_printable(text)).ok_or(invalid)?.split('/').collect();
    let [version, machine_id, source_id, scope_tag, typed] = parts[..] else {
        return Err(invalid);
    };
    if version != "1" {
        let number = (1..=9).contains(&version.len()) && version.bytes().all(|byte| byte.is_ascii_digit());
        return Err(if number { ReferenceError::UnsupportedVersion } else { invalid });
    }
    let (name, app_id) = typed.split_once(':').ok_or(invalid)?;
    let kind = ReferenceType::from_name(name).filter(|kind| kind.is_app_id(app_id)).ok_or(invalid)?;
    if !valid_machine_id(machine_id) || !valid_source_id(source_id) || !valid_scope_tag(scope_tag) {
        return Err(invalid);
    }
    Ok(Reference {
        machine_id: machine_id.to_owned(),
        source_id: source_id.to_owned(),
        scope_tag: scope_tag.to_owned(),
        kind,
        app_id: app_id.to_owned(),
    })
}

/// The short form `<host>/<app-id>` that the board copies, as the host and the ID. It has no machine or scope, so it is read only on this
/// machine. Text that starts with `asb:` is always the full form.
pub fn parse_short_reference(text: &str) -> Result<(&str, &str), ReferenceError> {
    text.split_once('/')
        .filter(|(host, app_id)| {
            is_printable(text)
                && !text.starts_with("asb:")
                && valid_source_id(host)
                && ReferenceType::ALL.iter().any(|kind| kind.is_app_id(app_id))
        })
        .ok_or(ReferenceError::Invalid)
}

/// The machine prefix and the hash of a compact reference.
pub fn parse_compact_reference(text: &str) -> Result<(&str, &str), ReferenceError> {
    text.strip_prefix("asb:")
        .and_then(|rest| rest.split_once('/'))
        .filter(|(machine_prefix, hash)| {
            is_lower_hex(machine_prefix, 4)
                && hash.len() == 8
                && hash.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'2'..=b'7'))
        })
        .ok_or(ReferenceError::Invalid)
}

/// The type from the checked row fields, or `None` when the provider, surface, or app ID form does not give one.
pub fn reference_type(row: &Row) -> Option<ReferenceType> {
    let kind = match row.text(key::PROVIDER) {
        "codex" => ReferenceType::Codex,
        "opencode" => ReferenceType::OpenCode,
        "antigravity" => ReferenceType::Agy,
        "pi" => ReferenceType::Pi,
        "mcode" => ReferenceType::Mcode,
        "claude-desktop-code" if row.flag(key::REMOTE_CACHE) => ReferenceType::ClaudeRemote,
        "claude-desktop-code" => match row.text(key::SURFACE) {
            "cli" => ReferenceType::ClaudeCli,
            "app" => ReferenceType::ClaudeLocal,
            _ => return None,
        },
        _ => return None,
    };
    kind.is_app_id(row.text(key::EXTERNAL_ID)).then_some(kind)
}

/// The full reference of a row, or the reason that it has none (`referenceUnavailable`). A full reference identifies the observation
/// through this source; it does not say that this source owns or runs the session. `no_scope` is the reason without a valid scope tag:
/// `unknown-source` for a local row and `old-peer` for a member row. A missing ID is an empty text.
pub fn row_reference(
    row: &Row,
    machine_id: &str,
    source_id: &str,
    scope_tag: &str,
    no_scope: &'static str,
) -> Result<Reference, &'static str> {
    if !valid_machine_id(machine_id) {
        return Err("no-machine-identity");
    }
    if !valid_scope_tag(scope_tag) {
        return Err(no_scope);
    }
    if !valid_source_id(source_id) {
        return Err("unknown-source");
    }
    let known = PROVIDERS.contains(&row.text(key::PROVIDER));
    let reason = if known { "invalid-app-id" } else { "unsupported-type" };
    let kind = reference_type(row).ok_or(reason)?;
    Reference::new(machine_id, source_id, scope_tag, kind, row.text(key::EXTERNAL_ID)).map_err(|_| reason)
}

/// The keyed input of a source scope tag: the provider and its configured folders, as the registry stores them.
/// A JSON array of strings is unambiguous, and the first item separates this use from all others.
/// Without a `projects_dir`, a Claude source has `<home>/.claude/projects`. The text is hashed, so a folder of `sources.json` with a lone surrogate
/// must keep it: take the units of the folder from the lossless parser.
pub fn scope_input(provider: &str, data_dir: &Units, projects_dir: &Units, home: &str) -> String {
    let projects_dir = match provider {
        "claude-desktop-code" if projects_dir.is_empty() => Units::from(&*path::join(&[home, ".claude", "projects"])),
        "claude-desktop-code" => projects_dir.clone(),
        _ => Units::from(""),
    };
    let start = [json!("asb-session-reference-scope"), json!(1), json!(provider)].map(Lossless::from);
    let folders = [data_dir.clone(), projects_dir].map(Lossless::from);
    js::stringify_lossless(&Lossless::Array(start.into_iter().chain(folders).collect()))
}

/// The short text that the board copies, when it is safe.
pub fn short_reference(row: &Row) -> Option<String> {
    reference_type(row)?;
    let host = match row.fields.get(key::SOURCE_NAME).filter(|name| js::truthy(name)) {
        Some(name) => name.as_str()?,
        // `reference_type` knows only the providers of this list.
        None => row.text(key::PROVIDER),
    };
    let text = format!("{host}/{}", row.text(key::EXTERNAL_ID));
    is_printable(&text).then_some(text)
}
