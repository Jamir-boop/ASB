//! The registry rows of the sessions, and the names of the Bridge rows.

use std::collections::HashSet;
use std::io;
use std::sync::LazyLock;

use asb_core::claude::registry::is_phone_name;
use asb_core::js::{self, Lossless, Units};
use asb_core::path::{basename, join};
use asb_core::platform::{Env, Platform, env_text, home_dir};
use asb_core::process::{error_code, pid_error};
use asb_core::runtime_text::{SystemCall as _, read_text, uninterrupted};
use regex::Regex;
use serde_json::json;

use super::frame::peer_address;
use crate::platform::{check_peer_socket, owned_json};
use crate::zod::{self, Field, NumberRule, Schema, list_of, number_of, pattern, text_of, units_of};

pub(crate) const MAX_ROW_BYTES: u64 = 256 * 1024;

/// A row of a live session. The texts that an agent sees keep a lone surrogate.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub pid: u32,
    pub session_id: String,
    pub messaging_socket_path: String,
    pub name: Units,
    pub cwd: Units,
    pub status: Units,
    pub proc_start: Option<String>,
    pub entrypoint: Option<String>,
    pub started_at: Option<f64>,
    pub peer_features: Vec<String>,
    pub bridge_session_id: Option<String>,
    pub opencode_session_id: Option<String>,
    pub agy_conversation_id: Option<String>,
    pub host_session_id: Option<String>,
}

/// The process and the socket of a row: enough for its key file and its outbox.
#[derive(Clone, Copy, Debug)]
pub struct PeerProcess<'a> {
    pub pid: u32,
    pub proc_start: Option<&'a str>,
    pub messaging_socket_path: &'a str,
}

static ROW: LazyLock<Schema> = LazyLock::new(|| {
    let optional = |name| (name, Field::Optional(zod::text()));
    let start = Schema::Number(vec![NumberRule::Int, NumberRule::Min(0.0)]);
    Schema::Object(vec![
        ("pid", Field::Needed(zod::positive_int())),
        ("sessionId", Field::Needed(zod::uuid())),
        ("messagingSocketPath", Field::Needed(zod::text())),
        ("name", Field::Default(zod::text(), Units::from("Claude Code").into())),
        ("cwd", Field::Needed(zod::text())),
        ("status", Field::Default(zod::text(), Units::from("unknown").into())),
        ("peerProtocol", Field::Needed(zod::literal(1))),
        optional("procStart"),
        optional("entrypoint"),
        ("startedAt", Field::Optional(start)),
        ("peerFeatures", Field::Default(Schema::List(zod::text().into(), None, None), json!([]).into())),
        optional("bridgeSessionId"),
        optional("opencodeSessionId"),
        ("agyConversationId", Field::Optional(zod::uuid())),
        optional("hostSessionId"),
    ])
});

impl Peer {
    /// The row when it has the form of a session. The text of a refusal is seen nowhere.
    pub fn from_row(row: &Lossless) -> Option<Self> {
        let row = ROW.fit(row)?;
        let text = |key| text_of(&row, key);
        let units = |key| units_of(&row, key).cloned();
        let features = list_of(&row, "peerFeatures").iter();
        Some(Self {
            // `kill` takes no larger number, so such a process does not live.
            pid: number_of(&row, "pid").filter(|pid| *pid <= f64::from(i32::MAX))? as u32,
            session_id: text("sessionId")?,
            messaging_socket_path: text("messagingSocketPath")?,
            name: units("name")?,
            cwd: units("cwd")?,
            status: units("status")?,
            proc_start: text("procStart"),
            entrypoint: text("entrypoint"),
            started_at: number_of(&row, "startedAt"),
            peer_features: features
                .filter_map(|feature| match feature {
                    Lossless::String(feature) => Some(feature.to_string_lossy()),
                    _ => None,
                })
                .collect(),
            bridge_session_id: text("bridgeSessionId"),
            opencode_session_id: text("opencodeSessionId"),
            agy_conversation_id: text("agyConversationId"),
            host_session_id: text("hostSessionId"),
        })
    }

    pub fn process(&self) -> PeerProcess<'_> {
        PeerProcess {
            pid: self.pid,
            proc_start: self.proc_start.as_deref(),
            messaging_socket_path: &self.messaging_socket_path,
        }
    }

    /// The row stands for a session on another machine of the group.
    pub fn is_relay(&self) -> bool {
        self.entrypoint.as_deref() == Some("asb-relay")
    }
}

/// `readdirSync(folder)` of Bun, which does not sort the names as Node.js does.
#[allow(clippy::disallowed_methods)]
fn listing(folder: &str) -> io::Result<Vec<String>> {
    let entries = uninterrupted(|| std::fs::read_dir(folder)).with_path("scandir", folder)?;
    entries
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<_>>()
        .with_path("scandir", folder)
}

/// The live sessions of a config folder. A stale or strange row is skipped, and a missing folder has no rows.
pub fn peers(config_dir: &str) -> io::Result<Vec<Peer>> {
    static ROW_FILE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[1-9][0-9]*\.json$"));
    let directory = join(&[config_dir, "sessions"]);
    let files = match listing(&directory) {
        Err(error) if error_code(&error) == "ENOENT" => return Ok(Vec::new()),
        files => files?,
    };
    let live_peer = |file: String| {
        let row = owned_json(&join(&[&directory, &file]), MAX_ROW_BYTES, Platform::CURRENT).ok()?;
        let mut peer = Peer::from_row(&row)?;
        // Not `EPERM` either: a session of another user is no peer.
        if file != format!("{}.json", peer.pid) || pid_error(peer.pid).is_some() {
            return None;
        }
        check_peer_socket(&peer.messaging_socket_path, Platform::CURRENT).ok()?;
        if !peer.is_relay() && is_phone_name(&peer.name.trim().to_string_lossy()) {
            peer.name = peer.name.between("peer-", "");
        }
        Some(peer)
    };
    Ok(files.into_iter().filter(|file| ROW_FILE.is_match(file)).filter_map(live_peer).collect())
}

/// The first row of a native Claude session. Only such a row names a folder for a new receiver socket: a relay deletes each `.sock` file in its own
/// folder, and a receiver row can have any folder.
pub fn native_peer(rows: &[Peer]) -> Option<&Peer> {
    rows.iter().find(|peer| {
        !peer.is_relay() && !peer.entrypoint.as_deref().is_some_and(|entrypoint| entrypoint.ends_with("-asb-bridge"))
    })
}

/// The one session with this ID, without the relay rows: the tools do not send to them.
pub fn find_peer(config_dir: &str, session_id: &str) -> io::Result<Peer> {
    let rows = peers(config_dir)?.into_iter();
    only_one(rows.filter(|peer| peer.session_id == session_id && !peer.is_relay()))
        .ok_or_else(|| io::Error::other("Claude session is unavailable or ambiguous; list sessions again"))
}

/// The one process with this address and start time, also a relay row. A `/clear` gives a Claude process a new session ID, but it keeps its PID and its
/// start time, so a stored reference to a peer names the process.
pub fn find_peer_process(config_dir: &str, address: &str, proc_start: Option<&str>) -> io::Result<Peer> {
    let rows = peers(config_dir)?.into_iter();
    only_one(rows.filter(|peer| {
        peer_address(&peer.messaging_socket_path) == address && peer.proc_start.as_deref() == proc_start
    }))
    .ok_or_else(|| io::Error::other("Claude process is unavailable or has restarted"))
}

pub(crate) fn only_one<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

/// The receiver takes `phone-input` frames.
pub fn supports_phone_input(peer: &Peer) -> bool {
    const RECEIVERS: [&str; 5] =
        ["codex-asb-bridge", "opencode-asb-bridge", "agy-asb-bridge", "pi-asb-bridge", "mcode-asb-bridge"];
    peer.peer_features.iter().any(|feature| feature == "phone-input")
        && peer.entrypoint.as_deref().is_some_and(|entrypoint| RECEIVERS.contains(&entrypoint))
}

/// `modeSchema`
pub fn is_known_mode(mode: &str) -> bool {
    matches!(mode, "prompting" | "bypass")
}

/// `connectorName`: the relay row of an AI account. The engine has a rule with no number at the end (`limits::is_connector_device`).
pub fn is_connector_name(name: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"^Claude connector( \([a-z0-9-]{1,32}\))?(-[0-9]+)?$"));
    NAME.is_match(name)
}

fn slug(text: &str) -> String {
    let mut slug = String::new();
    for char in text.to_lowercase().chars() {
        if char.is_ascii_lowercase() || char.is_ascii_digit() {
            slug.push(char);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    trim(&slug).to_owned()
}

fn trim(part: &str) -> &str {
    part.trim_matches('-')
}

/// The name of a Bridge row without its last part: the prefix, and at most 22 characters of the title, else of the folder.
pub fn bridge_name_base(prefix: &str, title: Option<&str>, cwd: &str) -> String {
    let title = slug(title.unwrap_or(""));
    let name = trim(&title[..title.len().min(22)]);
    if !name.is_empty() {
        return format!("{prefix}-{name}");
    }
    match &*slug(basename(cwd)) {
        "" => format!("{prefix}-task"),
        // A task folder comes from the first prompt, so both ends stay: long ones differ at the end.
        folder if folder.len() > 22 => {
            format!("{prefix}-{}-{}", trim(&folder[..14]), trim(&folder[folder.len() - 7..]))
        }
        folder => format!("{prefix}-{folder}"),
    }
}

/// `unique_name` of `bridge_name_base`
pub fn named_session(
    config_dir: &str,
    prefix: &str,
    title: Option<&str>,
    cwd: &str,
    session_id: &str,
) -> io::Result<String> {
    unique_name(config_dir, &bridge_name_base(prefix, title, cwd), session_id)
}

/// The base name of a Codex row, from its home folder, the title of the task, and the folder.
pub fn codex_name_base(env: &Env, cwd: &str, session_id: &str) -> String {
    let home = slug(basename(env_text(env, "CODEX_HOME")));
    let prefix = match &*home {
        "" => "codex".to_owned(),
        home if home.starts_with("codex") => home.to_owned(),
        home => format!("codex-{home}"),
    };
    bridge_name_base(&prefix, task_title(env, session_id).as_deref(), cwd)
}

/// Codex adds a line to `session_index.jsonl` when it names or renames a thread, so the last line counts.
fn task_title(env: &Env, thread_id: &str) -> Option<String> {
    // An empty variable is a relative path, as in the baseline.
    let home = match env.get("CODEX_HOME") {
        Some(home) => home.clone(),
        None => join(&[&home_dir().ok()?, ".codex"]),
    };
    let text = read_text(join(&[&home, "session_index.jsonl"])).ok()?;
    text.split('\n').rev().filter(|line| line.contains(thread_id)).find_map(|line| {
        let row = js::parse(line).ok()?;
        let title = row.get("thread_name")?.as_str()?;
        (row.get("id")?.as_str()? == thread_id).then(|| title.to_owned())
    })
}

/// The base name and the last 2, 4, or 8 characters of the session ID, or all of it: a name that no other live session has.
pub fn unique_name(config_dir: &str, base: &str, session_id: &str) -> io::Result<String> {
    let rows = peers(config_dir)?.into_iter();
    let taken: HashSet<Units> = rows.filter(|peer| peer.session_id != session_id).map(|peer| peer.name).collect();
    let base = if is_phone_name(base) { format!("peer-{base}") } else { base.to_owned() };
    let end = |length: usize| session_id.get(session_id.len().saturating_sub(length)..).unwrap_or(session_id);
    let mut names = [2, 4, 8].into_iter().map(|length| format!("{base}-{}", end(length)));
    let free = names.find(|name| !taken.contains(&Units::from(&**name)));
    Ok(free.unwrap_or_else(|| format!("{base}-{session_id}")))
}
