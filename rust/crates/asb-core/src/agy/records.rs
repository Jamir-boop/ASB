//! The records and title files that the ASB agy hook writes, one of each for a conversation (`src/antigravity-data.mjs`): session metadata and
//! states, not conversation text. The mcode hook writes the same records.

use std::io::Read;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::focus::{
    KittyRecord, KittyTarget, MAX_LISTEN_ON, ProcessIdentity, is_digits, is_kitty_listen_on, kitty_focus_target,
};
use crate::folder::read_dir_sorted;
use crate::js;
use crate::path;
use crate::platform::Platform;
use crate::references::is_uuid;
use crate::runtime_text::uninterrupted;
use crate::safe_file::{mode, open_record, read_record};

const FIELDS: [&str; 15] = [
    "conversationId",
    "workspace",
    "state",
    "stateAtMs",
    "createdAtMs",
    "agyPid",
    "agyStartTicks",
    "kittyWindowId",
    "kittyPid",
    "kittyListenOn",
    "background",
    "transcriptMtimePath",
    "event",
    "parentConversationId",
    "agentName",
];
const EVENTS: [&str; 6] = ["SessionStart", "PreInvocation", "PostInvocation", "PreToolUse", "PostToolUse", "Stop"];
const MAX_TITLE: u64 = 1024;
static BAD_TITLE_CHAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\x00-\x1f\x7f-\x9f\p{Cf}\u{2028}\u{2029}]").expect("a constant pattern"));

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgyState {
    #[default]
    Idle,
    Working,
    Question,
    Done,
    Failed,
}

/// A record that `agy_record` accepted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgyRecord {
    pub conversation_id: String,
    /// Can be empty.
    pub workspace: String,
    pub state: AgyState,
    pub state_at_ms: f64,
    pub created_at_ms: f64,
    /// The PID is 0, which no process has, for a number that is too large for a PID.
    pub process: Option<ProcessIdentity>,
    pub kitty_window_id: Option<String>,
    pub kitty_pid: Option<String>,
    pub kitty_listen_on: Option<String>,
    pub background: bool,
    /// Under agy's own folder, or empty.
    pub transcript_mtime_path: Option<String>,
    pub event: Option<String>,
    pub parent_conversation_id: Option<String>,
    pub agent_name: Option<String>,
}

impl AgyRecord {
    /// The kitty window of the session, if it can focus now: see `kitty_focus_target`. `proc_dir` is `/proc` outside tests.
    pub fn focus_target(&self, proc_dir: &str) -> Option<KittyTarget> {
        fn text(value: &Option<String>) -> &str {
            value.as_deref().unwrap_or_default()
        }
        let record = KittyRecord {
            pid: self.process.as_ref()?.pid,
            window_id: text(&self.kitty_window_id),
            kitty_pid: text(&self.kitty_pid),
            listen_on: text(&self.kitty_listen_on),
        };
        kitty_focus_target(&record, proc_dir)
    }

    /// The process of the record runs. `start_of` gives the start ticks of a live process.
    pub fn is_live(&self, start_of: impl Fn(u32) -> Option<String>) -> bool {
        self.process.as_ref().is_some_and(|process| start_of(process.pid).as_ref() == Some(&process.start_ticks))
    }
}

/// The resolved form of an absolute path of 1 to 4096 characters with no control character, or an empty text.
pub fn agy_absolute_path(value: &str) -> String {
    let valid = (1..=4096).contains(&js::utf16_len(value)) && !value.chars().any(|char| char.is_ascii_control());
    if valid && path::is_absolute(value) { resolve(value) } else { String::new() }
}

fn resolve(value: &str) -> String {
    path::resolve(&path::current_dir().unwrap_or_default(), &[value])
}

/// The path is kept only under agy's own folder: the reader only looks at its time, and the chat reads one conversation for a phone.
pub fn agy_transcript_path(value: &str, home: &str) -> String {
    let file = agy_absolute_path(value);
    let folder = format!("{}{}", path::join(&[home, ".gemini", "antigravity-cli"]), path::SEP);
    if file.starts_with(&folder) { file } else { String::new() }
}

/// The transcript that the phone chat reads: exactly `<home>/.gemini/antigravity-cli/brain/<lowercase UUID>/.system_generated/logs/transcript.jsonl`,
/// or an empty text. The agy 1.5 hook gives the sibling `transcript_full.jsonl` (full model and tool content): chat reads `transcript.jsonl` next
/// to it. Without a conversation ID, the one in the path counts.
pub fn agy_chat_transcript_path(value: &str, conversation_id: Option<&str>, home: &str) -> String {
    if value.is_empty() || !path::is_absolute(value) {
        return String::new();
    }
    let transcript = if path::basename(value) == "transcript_full.jsonl" {
        path::join(&[path::dirname(value), "transcript.jsonl"])
    } else {
        value.to_owned()
    };
    let brain = path::join(&[home, ".gemini", "antigravity-cli", "brain"]);
    let id_in_path =
        || transcript.strip_prefix(&brain)?.strip_prefix(path::SEP)?.split_once(path::SEP).map(|(id, _)| id);
    let Some(id) = conversation_id.or_else(id_in_path).filter(|id| is_lower_uuid(id)) else { return String::new() };
    let expected = path::join(&[&brain, id, ".system_generated", "logs", "transcript.jsonl"]);
    if transcript == expected { expected } else { String::new() }
}

pub(crate) fn is_lower_uuid(value: &str) -> bool {
    is_uuid(value) && !value.bytes().any(|byte| byte.is_ascii_uppercase())
}

/// The parent of a subagent in lower case, or `None` for no UUID and for the conversation itself.
pub fn agy_parent_id(value: &str, id: &str) -> Option<String> {
    let parent = value.to_lowercase();
    (is_uuid(value) && parent != id.to_lowercase()).then_some(parent)
}

pub fn valid_agy_agent_name(value: &str) -> bool {
    (1..=80).contains(&js::utf16_len(value)) && js::trim(value) == value && !BAD_TITLE_CHAR.is_match(value)
}

/// The record of a conversation, or `None` when one field is wrong. A `null` is a wrong field: only a missing one is not set.
pub fn agy_record(value: &Value, id: &str, home: &str) -> Option<AgyRecord> {
    let fields = value.as_object()?;
    if fields.keys().any(|key| !FIELDS.contains(&key.as_str())) {
        return None;
    }
    // For each optional field: `Some(None)` when it is missing, and `None` when it is wrong.
    let text = |key: &str, valid: &dyn Fn(&str) -> bool| match fields.get(key) {
        None => Some(None),
        Some(value) => value.as_str().filter(|text| valid(text)).map(|text| Some(text.to_owned())),
    };
    let time = |key: &str| fields.get(key)?.as_f64().filter(|time| *time > 0.0);
    let state = match fields.get("state")?.as_str()? {
        "idle" => AgyState::Idle,
        "working" => AgyState::Working,
        "question" => AgyState::Question,
        "done" => AgyState::Done,
        "failed" => AgyState::Failed,
        _ => return None,
    };
    let parent_conversation_id =
        text("parentConversationId", &|parent| agy_parent_id(parent, id).as_deref() == Some(parent))?;
    let agent_name = text("agentName", &|name| parent_conversation_id.is_some() && valid_agy_agent_name(name))?;
    let process = match (fields.get("agyPid"), fields.get("agyStartTicks")) {
        (None, None) => None,
        (Some(pid), Some(ticks)) => {
            let pid = pid.as_f64().filter(|pid| pid.fract() == 0.0 && *pid > 1.0)?;
            let start_ticks = ticks.as_str().filter(|ticks| is_digits(ticks, 20))?.to_owned();
            Some(ProcessIdentity { pid: if pid <= f64::from(u32::MAX) { pid as u32 } else { 0 }, start_ticks })
        }
        _ => return None,
    };
    let listen_on = |value: &str| js::utf16_len(value) <= MAX_LISTEN_ON && is_kitty_listen_on(value);
    Some(AgyRecord {
        conversation_id: fields.get("conversationId")?.as_str().filter(|value| *value == id)?.to_owned(),
        workspace: fields.get("workspace")?.as_str().filter(|value| agy_absolute_path(value) == *value)?.to_owned(),
        state,
        state_at_ms: time("stateAtMs")?,
        created_at_ms: time("createdAtMs")?,
        process,
        kitty_window_id: text("kittyWindowId", &|value| is_digits(value, 10))?,
        kitty_pid: text("kittyPid", &|value| is_digits(value, 10))?,
        kitty_listen_on: text("kittyListenOn", &listen_on)?,
        background: match fields.get("background") {
            None => false,
            Some(Value::Bool(true)) => true,
            Some(_) => return None,
        },
        transcript_mtime_path: text("transcriptMtimePath", &|value| agy_transcript_path(value, home) == value)?,
        event: text("event", &|event| EVENTS.contains(&event))?,
        parent_conversation_id,
        agent_name,
    })
}

pub fn valid_agy_record(value: &Value, id: &str, home: &str) -> bool {
    agy_record(value, id, home).is_some()
}

/// The record `<data_dir>/<id>.json`.
pub(crate) fn read_agy_record(data_dir: &str, id: &str, home: &str, platform: Platform) -> Option<AgyRecord> {
    agy_record(&read_record(path::join(&[data_dir, &format!("{id}.json")]), platform)?, id, home)
}

/// All good records of a folder whose names `is_id` accepts, in the order of the names. A missing folder has none. The Bridge reads only
/// these records of ASB, never the stores of an app or their metadata.
pub(crate) fn read_records_of(data_dir: &str, home: &str, is_id: fn(&str) -> bool) -> Vec<AgyRecord> {
    let names = read_dir_sorted(data_dir).unwrap_or_default();
    let ids = names.iter().filter_map(|name| name.strip_suffix(".json")).filter(|id| is_id(id));
    ids.filter_map(|id| read_agy_record(data_dir, id, home, Platform::CURRENT)).collect()
}

pub fn read_agy_records(data_dir: &str, home: &str) -> Vec<AgyRecord> {
    read_records_of(data_dir, home, is_lower_uuid)
}

/// The title without white space at its ends, or an empty text for a title that no row can show.
pub fn valid_agy_title(value: &str) -> &str {
    let title = js::trim(value);
    if (1..=200).contains(&js::utf16_len(title)) && !BAD_TITLE_CHAR.is_match(title) { title } else { "" }
}

/// The title in a file `<id>.title`: a regular file of this user with mode 0600 and at most 1024 bytes, else an empty text.
pub fn read_agy_title(file: &str, platform: Platform) -> String {
    let read = || {
        let (mut handle, _) = open_record(file, platform, MAX_TITLE, None)?;
        if !platform.is_windows() && mode(&uninterrupted(|| handle.metadata()).ok()?) != 0o600 {
            return None;
        }
        let mut bytes = Vec::new();
        handle.read_to_end(&mut bytes).ok()?;
        Some(valid_agy_title(&String::from_utf8_lossy(&bytes)).to_owned())
    };
    read().unwrap_or_default()
}
