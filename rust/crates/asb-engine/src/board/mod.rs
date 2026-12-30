//! The list of the board: one row for each session, the message lights, and the time of the next status check
//! (`buildSwitchboardDashboard` and the functions around it in `src/switchboard.mjs`).

mod messages;
mod row;

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::mem;

use asb_core::activity::messages::{Machine, MessageBoard, SeatRow};
use asb_core::claude::question::NextStep;
use asb_core::insights::normalize_dashboard_threads;
use asb_core::js;
use asb_core::row::{Row, key};
use asb_core::sources::ProviderEntry;
use asb_core::thread::{Thread, Threads};
use serde::Serialize;
use serde_json::Value;

use messages::deadlines_of;
pub(crate) use messages::json_number;
pub use messages::{
    KeyLookup, MessageKeys, RowKeys, SessionMessage, key_lookup, resolve_session_messages, sort_session_messages,
};
use row::build_row;

use crate::load::SourceCheck;
use crate::status::{CLAUDE, REMOTE_CACHE, codex_group, has_row, is_pending_tool_stale, or, time};

/// A Claude Code CLI session has a row for this time after its last activity.
const CLI_ROW_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// The list with its JSON fields in the order in which the engine sets them, which is part of the ETag.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    #[serde(serialize_with = "json_number")]
    pub generated_at_ms: f64,
    pub providers: Vec<ProviderEntry>,
    pub threads: Vec<Row>,
    pub refresh_interval_ms: u32,
    pub messages: Vec<SessionMessage>,
    // The tracker of read, pinned, and muted rows sets these two.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned_order: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persistent_unread: Option<bool>,
    /// `Some(None)` is `null`: an engine with no source registry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources_revision: Option<Option<String>>,
    #[serde(skip)]
    pub hidden: BoardHidden,
}

/// What no JSON of the list has.
#[derive(Clone, Debug)]
pub struct BoardHidden {
    /// The first time after the build at which a row can change with no file change; infinity for none.
    pub next_status_check_at_ms: f64,
    /// The native message keys of the local rows (`MESSAGE_KEYS`).
    pub message_keys: MessageKeys,
    /// The keys of the member rows (`MEMBER_MESSAGE_KEYS`), after the merge of the group.
    pub member_message_keys: Option<RowKeys>,
    /// The rows of the local keys and of the keys of every member (`ROW_KEY_LOOKUP`), after the merge of the group.
    pub merged_key_lookup: Option<KeyLookup>,
    /// The scan interval for the rows of this machine alone, before the merge.
    pub local_refresh_interval_ms: Option<u32>,
    /// `checkSourceStatus`: the files and processes of the active rows, for a check between two scans.
    pub source_check: Option<SourceCheck>,
}

impl Default for BoardHidden {
    fn default() -> Self {
        Self {
            next_status_check_at_ms: f64::INFINITY,
            message_keys: MessageKeys::default(),
            member_message_keys: None,
            merged_key_lookup: None,
            local_refresh_interval_ms: None,
            source_check: None,
        }
    }
}

impl Board {
    /// The JSON text of the list, without the hidden part.
    pub fn to_json(&self) -> String {
        // The value of `js::stringify` is a copy of every row. It is necessary only for a field whose text `serde_json` writes in another way.
        let json = if self.threads.iter().all(is_plain) {
            serde_json::to_string(self)
        } else {
            serde_json::to_value(self).map(|value| js::stringify(&value))
        };
        json.unwrap_or_default()
    }

    /// The row of each native session key (`rowKeyLookup` of `src/machine-peers.mjs`): the merged one when the group merge ran, else the one of the
    /// local keys.
    pub fn row_key_lookup(&self) -> Cow<'_, KeyLookup> {
        match &self.hidden.merged_key_lookup {
            Some(lookup) => Cow::Borrowed(lookup),
            None => Cow::Owned(self.hidden.message_keys.lookup()),
        }
    }

    /// What the Messages window needs.
    pub fn message_board(&self) -> MessageBoard {
        let seat = |row: &Row| SeatRow {
            title: row.text(key::TITLE).to_owned(),
            provider: row.text(key::PROVIDER).to_owned(),
            remote_machine_id: row.flag(key::REMOTE).then(|| row.text(key::MACHINE_ID).to_owned()),
        };
        MessageBoard {
            rows: self.threads.iter().map(|row| (row.text(key::ID).to_owned(), seat(row))).collect(),
            row_keys: self.row_key_lookup().into_owned(),
        }
    }

    /// The titles of the Usage window.
    pub fn session_titles(&self) -> SessionTitles {
        let local = self.threads.iter().filter(|row| !row.flag(key::REMOTE));
        let title_of = |row: &Row| (row.text(key::PROVIDER).to_owned(), row.text(key::TITLE).to_owned());
        SessionTitles {
            lookup: self.row_key_lookup().into_owned(),
            rows: local.map(|row| (row.text(key::ID).to_owned(), title_of(row))).collect(),
        }
    }
}

/// `serde_json` writes the row as `JSON.stringify` does.
fn is_plain(row: &Row) -> bool {
    const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;
    row.fields.iter().all(|(key, value)| match value {
        // An index key has its own place in a JavaScript object, and an infinite number is an object.
        _ if key.starts_with(|char: char| char.is_ascii_digit()) => false,
        Value::Array(_) | Value::Object(_) => false,
        Value::Number(number) => number.as_f64().is_some_and(|value| {
            let is_exact = value.abs() < MAX_EXACT_INTEGER;
            is_exact && (!number.is_f64() || (value.abs() >= 1.0 && value.fract() != 0.0))
        }),
        _ => true,
    })
}

/// The title of the local row of an app and a session ID (`usageSessionTitles`). Rows only: no transcript text becomes a title.
#[derive(Clone, Debug, Default)]
pub struct SessionTitles {
    lookup: KeyLookup,
    /// The provider and the title of each local row.
    rows: HashMap<String, (String, String)>,
}

impl SessionTitles {
    /// Empty for a session with no row, for a key of two rows, and for a row of another app. agy rows give no title.
    pub fn title_of(&self, app: &str, session_id: &str) -> String {
        let provider = match app {
            "claude" => CLAUDE,
            "codex" | "opencode" | "pi" | "mcode" => app,
            _ => return String::new(),
        };
        let row = self.lookup.get(session_id).and_then(|row_id| self.rows.get(row_id));
        row.filter(|(row_provider, _)| row_provider == provider).map(|(_, title)| title.clone()).unwrap_or_default()
    }
}

/// The time between two scans: shorter while a row works.
pub fn switchboard_refresh_interval(rows: &[Row]) -> u32 {
    if rows.iter().any(works_now) { 2_000 } else { 5_000 }
}

fn works_now(row: &Row) -> bool {
    !row.flag(key::ARCHIVED) && row.text(key::STATE) == "working"
}

/// What a row depends on besides its thread.
pub struct BuildOptions<'a> {
    pub now_ms: f64,
    pub machine: &'a Machine,
    /// `kitty` and `opencode` are on the PATH of a Linux system.
    pub has_open_code_programs: bool,
    /// The link type of the installed OpenCode app or Rune.
    pub rune_scheme: Option<&'a str>,
    /// The open next-step question of a thread (`nextStepQuestion`), only while the phone text switch is on.
    pub next_step: &'a dyn Fn(&Thread) -> Option<NextStep>,
}

/// What the engine keeps of the rows from one scan to the next.
#[derive(Default)]
pub struct RowState {
    /// The row time of the first scan in which a row was Working, while it works.
    working_starts: HashMap<String, f64>,
    is_working: bool,
}

impl RowState {
    /// A local session works (`busy` of the engine).
    pub fn is_working(&self) -> bool {
        self.is_working
    }
}

/// A row of the new list, with what the build needs of it.
struct PlacedRow<'a> {
    id: &'a str,
    at_ms: f64,
    row: Row,
}

/// Builds the list from the threads of all sources.
pub fn build_switchboard_dashboard(
    threads: &Threads,
    providers: Vec<ProviderEntry>,
    options: &BuildOptions,
    state: &mut RowState,
) -> Board {
    let now_ms = options.now_ms;
    let threads = normalize_dashboard_threads(threads);
    let by_id: HashMap<&str, &Thread> = threads.iter().map(|thread| (&*thread.id, thread)).collect();
    let mut placed = Vec::new();
    let mut next_status_check_at_ms = f64::INFINITY;
    let mut check_at = |at_ms: f64| {
        if at_ms > now_ms && at_ms < next_status_check_at_ms {
            next_status_check_at_ms = at_ms;
        }
    };
    for thread in threads.iter().filter(|thread| has_row(thread)) {
        let group = codex_group(thread, |id| by_id.get(id).copied(), now_ms);
        let root = group.as_ref().unwrap_or(thread);
        let can_have_next_step = root.provider == CLAUDE
            && root.source != REMOTE_CACHE
            && root.surface != "cli"
            && root.awaiting_user_input
            && !is_pending_tool_stale(root, now_ms);
        let next_step = if can_have_next_step { (options.next_step)(root) } else { None };
        let first_working = |updated_at_ms| *state.working_starts.entry(root.id.clone()).or_insert(updated_at_ms);
        let new = build_row(root, next_step.as_ref(), options, first_working);
        new.status_times.into_iter().for_each(&mut check_at);
        placed.push(PlacedRow { id: &thread.id, at_ms: new.at_ms, row: new.row });
    }
    // By the values from above: a look at a field of a row takes longer.
    let by_row_time = |a: &PlacedRow, b: &PlacedRow| {
        let by_time = b.at_ms.partial_cmp(&a.at_ms).unwrap_or(Ordering::Equal);
        by_time.then_with(|| js::utf16_compare(a.id, b.id))
    };
    let mut order: Vec<usize> = (0..placed.len()).collect();
    order.sort_by(|a, b| by_row_time(&placed[*a], &placed[*b]));
    let rows: Vec<Row> = order.into_iter().map(|index| mem::take(&mut placed[index].row)).collect();
    for thread in &threads {
        if thread.source == "claude-cli" {
            check_at(time(or(thread.transcript_activity_at_ms, thread.updated_at_ms)) + CLI_ROW_MS + 1.0);
        }
        deadlines_of(thread).for_each(&mut check_at);
    }
    let (messages, message_keys) = resolve_session_messages(&threads, placed.iter().map(|row| row.id), now_ms);

    let is_working = |row: &&Row| row.text(key::STATE) == "working";
    let working: HashSet<&str> = rows.iter().filter(is_working).map(|row| row.text(key::ID)).collect();
    state.working_starts.retain(|id, _| working.contains(&**id));
    state.is_working = rows.iter().any(works_now);
    Board {
        generated_at_ms: now_ms,
        providers,
        refresh_interval_ms: switchboard_refresh_interval(&rows),
        threads: rows,
        messages,
        hidden: BoardHidden { next_status_check_at_ms, message_keys, ..BoardHidden::default() },
        ..Board::default()
    }
}
