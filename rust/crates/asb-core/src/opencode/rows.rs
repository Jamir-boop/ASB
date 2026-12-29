//! The OpenCode 2 sessions (`src/opencode-data.mjs`). ASB reads session_v2, session_message times, and the ASB Bridge receiver view (peer ID,
//! status, time, kind), never text or credentials.

use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::bridge_rows::{BridgeView, apply_bridge_waits, read_bridge_messages};
use crate::data_cache::mtime_ms;
use crate::js;
use crate::limits::SESSION_MESSAGE_WINDOW_MS;
use crate::path;
use crate::platform::{Env, env_text};
use crate::process::error_code;
use crate::reader::{
    FileChange, FileScan, LoadError, Loaded, ProviderState, ProviderStatus, ReaderSource, SourceReader,
};
use crate::runtime_text::{SystemCall as _, uninterrupted};
use crate::sqlite::{Row, query_sqlite_json};
use crate::thread::{IncomingMessage, Thread, Threads};

const MAX_THREADS: i64 = 5000;
const SCHEMA_WARNING: &str = "ASB reads OpenCode 2 sessions only. Update OpenCode.";
const SESSION_COLUMNS: [&str; 12] = [
    "id",
    "parent_id",
    "title",
    "slug",
    "directory",
    "time_created",
    "time_updated",
    "time_suspended",
    "time_idle",
    "idle_outcome",
    "time_viewed",
    "time_archived",
];
/// The columns that the queries read of session_message, and of session_part.
const MESSAGE_COLUMNS: [&str; 4] = ["session_id", "type", "time_created", "data"];
// shortcut: only background shells and subagents started in the last 24 hours count, so the query reads few rows and a shell of an
// OpenCode that quit stops counting after a day; widen it if longer background work matters.
const BACKGROUND_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

/// The session ID that ASB Bridge gives an OpenCode session. Must stay the same as `opencodeBridgeId` in `bridge/src/opencode-host.ts`.
pub fn open_code_bridge_id(session_id: &str) -> String {
    /// a5b8c9d0-1e2f-4a3b-8c7d-9e0f1a2b3c4d
    const NAMESPACE: u128 = 0xa5b8_c9d0_1e2f_4a3b_8c7d_9e0f_1a2b_3c4d;
    let hash =
        Sha1::new().chain_update(NAMESPACE.to_be_bytes()).chain_update("opencode:").chain_update(session_id).finalize();
    let mut id = [0; 16];
    id.copy_from_slice(&hash[..16]);
    id[6] = (id[6] & 0x0f) | 0x50;
    id[8] = (id[8] & 0x3f) | 0x80;
    let hex = format!("{:032x}", u128::from_be_bytes(id));
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

pub fn default_open_code_state_dir(env: &Env, home: &str) -> String {
    match env_text(env, "XDG_STATE_HOME") {
        "" => path::join(&[home, ".local", "state", "opencode"]),
        state => path::join(&[state, "opencode"]),
    }
}

/// The model ID of a session: OpenCode 2 keeps the column as JSON (`{"id":"<model>","providerID":...}`); an older one keeps a plain
/// string. A parse failure or no string `id` gives an empty text.
pub fn open_code_model(value: &str) -> String {
    if !value.starts_with('{') {
        return value.to_owned();
    }
    let model = js::parse(value).unwrap_or_default();
    model.get("id").and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// Runs one statement on a database file.
pub type Query = Box<dyn Fn(&str, &str) -> rusqlite::Result<Vec<Row>> + Send + Sync>;

/// The time and size of the database and of its WAL: a WAL append does not change the main file.
type Signature = ((f64, u64), Option<(f64, u64)>);

struct Kept {
    signature: Signature,
    loaded: Loaded,
    /// The counts use a 24-hour window, so a kept result ends when its earliest counted start leaves the window.
    until_ms: f64,
}

#[derive(Default)]
struct KeptLoads {
    by_scope: HashMap<String, Kept>,
    /// The count of `invalidate`: a load that began before one is not kept.
    generation: u64,
}

pub struct OpenCodeReader {
    /// The state folder of OpenCode, with the databases of ASB Bridge; empty for none.
    pub state_dir: String,
    /// `query_sqlite_json` outside tests: one open for each statement.
    pub query: Query,
    kept: Mutex<KeptLoads>,
}

impl OpenCodeReader {
    /// `state_dir` is `default_open_code_state_dir` outside tests.
    pub fn new(state_dir: impl Into<String>) -> Self {
        let query: Query = Box::new(|database_path, sql| query_sqlite_json(database_path, sql));
        Self { state_dir: state_dir.into(), query, kept: Mutex::default() }
    }

    fn kept(&self) -> MutexGuard<'_, KeptLoads> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// At most `max_count` sessions, from 1 to 5000; 0 is 5000. A kept result does not depend on it.
    pub fn load_sessions(
        &self,
        data_dir: &str,
        cache_scope: &str,
        now_ms: i64,
        max_count: i64,
    ) -> Result<Loaded, LoadError> {
        let database_path = path::join(&[data_dir, "opencode.db"]);
        let main = match uninterrupted(|| fs::metadata(&database_path)) {
            Ok(info) => file_signature(&info),
            Err(error) if error_code(&error) == "ENOENT" => {
                let provider =
                    ProviderState { installed: false, status: ProviderStatus::Missing, ..ProviderState::default() };
                return Ok(Loaded { provider, threads: Threads::new() });
            }
            Err(error) => return Ok(Err(error).with_path("stat", &database_path)?),
        };
        let wal = uninterrupted(|| fs::metadata(format!("{database_path}-wal"))).ok();
        let signature = (main, wal.as_ref().map(file_signature));
        let scope = if cache_scope.is_empty() { &database_path } else { cache_scope };
        let (kept, generation) = {
            let kept = self.kept();
            let fresh = |kept: &&Kept| kept.signature == signature && (now_ms as f64) < kept.until_ms;
            (kept.by_scope.get(scope).filter(fresh).map(|kept| kept.loaded.clone()), kept.generation)
        };
        let loaded = match kept {
            Some(loaded) => loaded,
            None => {
                let query = |sql: &str| (self.query)(&database_path, sql);
                let (loaded, until_ms) = read_database(query, now_ms, max_count)?;
                let mut kept = self.kept();
                if kept.generation == generation {
                    kept.by_scope.insert(scope.to_owned(), Kept { signature, loaded: loaded.clone(), until_ms });
                }
                loaded
            }
        };
        if self.state_dir.is_empty() || loaded.threads.is_empty() {
            return Ok(loaded);
        }
        let since_ms = (now_ms - SESSION_MESSAGE_WINDOW_MS) as f64;
        Ok(with_bridge_view(loaded, read_bridge_messages(&self.state_dir, since_ms, cache_scope)))
    }
}

impl SourceReader for OpenCodeReader {
    fn load(&self, source: &ReaderSource, _scan: &FileScan, now_ms: i64) -> Result<Loaded, LoadError> {
        self.load_sessions(&source.data_dir, &source.cache_scope, now_ms, MAX_THREADS)
    }

    /// Only a change of the sources (`None`) drops the kept results: each load looks at the time and size of the database.
    fn invalidate(&self, change: Option<&FileChange>) {
        if change.is_none() {
            let mut kept = self.kept();
            kept.by_scope.clear();
            kept.generation += 1;
        }
    }

    fn retain_sources(&self, sources: &[ReaderSource]) {
        self.kept().by_scope.retain(|scope, _| sources.iter().any(|source| source.cache_scope == *scope));
    }
}

fn file_signature(info: &Metadata) -> (f64, u64) {
    (mtime_ms(info), info.len())
}

/// What the schema of a database lets ASB read.
struct Schema {
    ready: bool,
    parts: bool,
    /// The model of a session: a column that an older OpenCode may lack.
    models: bool,
}

fn read_schema(query: impl Fn(&str) -> rusqlite::Result<Vec<Row>>) -> rusqlite::Result<Schema> {
    let names = |sql: &str| -> rusqlite::Result<HashSet<String>> {
        let rows = query(sql)?;
        Ok(rows.iter().filter_map(|row| Some(row.get("name")?.as_str()?.to_owned())).collect())
    };
    let tables = names(
        "select name from sqlite_master where type = 'table' and name in ('session_v2', 'session_message', 'session_part');",
    )?;
    if !tables.contains("session_v2") || !tables.contains("session_message") {
        return Ok(Schema { ready: false, parts: false, models: false });
    }
    let columns = |table: &str| names(&format!("pragma table_info({table});"));
    let session = columns("session_v2")?;
    let message = columns("session_message")?;
    let part = if tables.contains("session_part") { columns("session_part")? } else { HashSet::new() };
    let has_all = |found: &HashSet<String>, wanted: &[&str]| wanted.iter().all(|name| found.contains(*name));
    Ok(Schema {
        ready: has_all(&session, &SESSION_COLUMNS) && has_all(&message, &MESSAGE_COLUMNS),
        parts: has_all(&part, &MESSAGE_COLUMNS),
        models: session.contains("model"),
    })
}

/// The sessions, and the time until which the result can be kept.
fn read_database(
    query: impl Fn(&str) -> rusqlite::Result<Vec<Row>>,
    now_ms: i64,
    max_count: i64,
) -> rusqlite::Result<(Loaded, f64)> {
    let schema = read_schema(&query)?;
    if !schema.ready {
        let provider = ProviderState {
            status: ProviderStatus::Warning,
            message: SCHEMA_WARNING.to_owned(),
            ..ProviderState::default()
        };
        return Ok((Loaded { provider, threads: Threads::new() }, f64::INFINITY));
    }
    let limit = if max_count == 0 { MAX_THREADS } else { max_count.clamp(1, MAX_THREADS) };
    let since = now_ms - BACKGROUND_WINDOW_MS;
    let roots = query(&roots_sql(schema.models, limit))?;
    let subagents = query(SUBAGENTS_SQL)?;
    let activity = query(ACTIVITY_SQL)?;
    let background = background_counts(&query(&background_sql(schema.parts, since))?);
    let quota = query(QUOTA_SQL)?;

    let subagents: HashMap<String, u32> =
        subagents.iter().map(|row| (text(row, "parent_id"), number(row, "n") as u32)).collect();
    let activity: HashMap<String, f64> =
        activity.iter().map(|row| (text(row, "root"), or_zero(number(row, "at")))).collect();
    let quota: HashSet<String> = quota
        .iter()
        .filter(|row| row.get("error_type").and_then(Value::as_str) == Some("provider.quota"))
        .map(|row| text(row, "id"))
        .collect();
    // The query uses `>= since`, so a start leaves the window 1 ms after start + window.
    let until_ms = background
        .values()
        .map(|counts| counts.started + (BACKGROUND_WINDOW_MS + 1) as f64)
        .fold(f64::INFINITY, js_min);
    let threads: Threads = roots
        .iter()
        .map(|row| {
            let id = text(row, "id");
            let extra = Extra {
                subagents: subagents.get(&id).copied().unwrap_or(0),
                activity_ms: activity.get(&id).copied().unwrap_or(0.0),
                background: background.get(&id).copied().unwrap_or_default(),
                quota_stop: quota.contains(&id),
            };
            Arc::new(open_code_thread(row, id, extra))
        })
        .collect();
    let provider = ProviderState { thread_count: Some(threads.len()), ..ProviderState::default() };
    Ok((Loaded { provider, threads }, until_ms))
}

fn roots_sql(models: bool, limit: i64) -> String {
    format!(
        "select id, title, slug, directory, time_created, time_updated,
          time_suspended, time_idle, idle_outcome, time_viewed, time_archived{}
          from session_v2 where parent_id is null order by time_updated desc limit {limit};",
        if models { ", model" } else { "" }
    )
}

const SUBAGENTS_SQL: &str = "select parent_id, count(*) as n from session_v2
          where parent_id is not null group by parent_id;";

const ACTIVITY_SQL: &str = "select coalesce(s.parent_id, s.id) as root, max(m.time_created) as at
          from session_message m join session_v2 s on s.id = m.session_id group by root;";

/// Background shells (a completed shell tool part whose metadata status is running and that has a shell ID, with no synthetic shell end of
/// that ID: OpenCode also moves a long foreground shell to the background with no input background) and busy background subagents (a child
/// session with time_suspended, the busy column of the roots, that a subagent tool part of its parent has metadata status running or input
/// background), as counts per parent session with the earliest counted start, never text. A message that is not valid JSON gives null to the
/// JSON functions, so it cannot fail the load. json_each has its own `root` column, so the group uses the expression, not the alias.
// shortcut: ASB does not know whether OpenCode runs, so a shell of an OpenCode that quit with no end record counts until the 24-hour window
// passes; gate the counts by a live OpenCode signal when ASB gets one.
fn background_sql(parts: bool, since: i64) -> String {
    let part_source = if parts {
        format!(
            "union all
          select p.session_id, coalesce(s.parent_id, s.id) as root, p.time_created as started,
            case when json_valid(p.data) then p.data end as value
          from session_part p join session_v2 s on s.id = p.session_id
          where p.time_created >= {since} and p.type = 'tool'
            and (instr(p.data, '\"shellID\"') > 0 or instr(p.data, '\"sessionID\"') > 0)"
        )
    } else {
        String::new()
    };
    format!(
        "with tool_parts as (
          select m.session_id, coalesce(s.parent_id, s.id) as root, m.time_created as started, t.value
          from session_message m join session_v2 s on s.id = m.session_id, json_each(case when json_valid(m.data) then m.data end, '$.content') t
          where m.time_created >= {since} and m.type = 'assistant'
            and (instr(m.data, '\"shellID\"') > 0 or instr(m.data, '\"sessionID\"') > 0)
            and json_extract(t.value, '$.type') = 'tool'
          {part_source})
          select root, 'commands' as kind, count(distinct json_extract(p.value, '$.state.metadata.shellID')) as n, min(started) as started
          from tool_parts p
          where json_extract(p.value, '$.name') = 'shell'
            and json_extract(p.value, '$.state.status') = 'completed' and json_extract(p.value, '$.state.metadata.status') = 'running'
            and json_extract(p.value, '$.state.metadata.shellID') is not null
            and not exists (select 1 from session_message e where e.session_id = p.session_id and e.type = 'synthetic'
              and instr(e.data, '\"shellID\"') > 0 and json_extract(case when json_valid(e.data) then e.data end, '$.metadata.source') = 'shell'
              and json_extract(case when json_valid(e.data) then e.data end, '$.metadata.shellID') = json_extract(p.value, '$.state.metadata.shellID'))
          group by root
          union all
          select c.parent_id as root, 'agents' as kind, count(distinct c.id) as n, min(p.started) as started
          from session_v2 c join tool_parts p on p.session_id = c.parent_id
          where c.parent_id is not null and c.time_suspended is not null
            and json_extract(p.value, '$.name') = 'subagent'
            and ((json_extract(p.value, '$.state.status') = 'completed' and json_extract(p.value, '$.state.metadata.status') = 'running')
              or json_extract(p.value, '$.state.input.background') = 1)
            and json_extract(p.value, '$.state.metadata.sessionID') = c.id
          group by c.parent_id;"
    )
}

/// The error type of the newest assistant message of a failed idle root, never text: `provider.quota` is a usage-limit stop.
/// A later run sets time_suspended or a new idle outcome, so the stop clears.
const QUOTA_SQL: &str =
    "select s.id as id, json_extract(case when json_valid(m.data) then m.data end, '$.error.type') as error_type
          from session_v2 s join session_message m on m.rowid = (select rowid from session_message
            where session_id = s.id and type = 'assistant' order by time_created desc, rowid desc limit 1)
          where s.parent_id is null and s.idle_outcome = 'failed' and s.time_suspended is null;";

/// The background work of one session.
#[derive(Clone, Copy)]
struct Background {
    commands: u32,
    agents: u32,
    /// The earliest counted start. NaN for a start that is no number.
    started: f64,
}

impl Default for Background {
    fn default() -> Self {
        Self { commands: 0, agents: 0, started: f64::INFINITY }
    }
}

fn background_counts(rows: &[Row]) -> HashMap<String, Background> {
    let mut background: HashMap<String, Background> = HashMap::new();
    for row in rows {
        let counts = background.entry(text(row, "root")).or_default();
        let count = number(row, "n") as u32;
        if row.get("kind").and_then(Value::as_str) == Some("commands") {
            counts.commands = count;
        } else {
            counts.agents = count;
        }
        counts.started = js_min(counts.started, number(row, "started"));
    }
    background
}

/// `Math.min(a, b)`, where NaN wins: a kept result with such a start is never fresh.
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

/// `value || 0`
fn or_zero(value: f64) -> f64 {
    if value.is_nan() { 0.0 } else { value }
}

/// `Number(row[column])`
fn number(row: &Row, column: &str) -> f64 {
    row.get(column).map_or(f64::NAN, js::number_of)
}

/// The number of a column that is not null.
fn time(row: &Row, column: &str) -> Option<f64> {
    row.get(column).filter(|value| !value.is_null()).map(js::number_of)
}

/// `row[column] || ''`. In a damaged database, a column can have a value that is not a text: that is the text form of the value, for example
/// `97,97` for a BLOB (D-35).
fn text(row: &Row, column: &str) -> String {
    row.get(column).filter(|value| js::truthy(value)).map(|value| js::string_of(value).into_owned()).unwrap_or_default()
}

/// What the other queries know of a session.
struct Extra {
    subagents: u32,
    /// The newest message of the session and its direct children, or 0.
    activity_ms: f64,
    background: Background,
    quota_stop: bool,
}

fn open_code_thread(row: &Row, id: String, extra: Extra) -> Thread {
    let Extra { subagents, activity_ms, background, quota_stop } = extra;
    let idle_at = time(row, "time_idle");
    let suspended_at = time(row, "time_suspended").map(or_zero);
    let native_unread = idle_at.map(|idle_at| idle_at > time(row, "time_viewed").unwrap_or(0.0));
    let ended_at_ms = idle_at.map_or(0.0, or_zero);
    let latest_ms = ended_at_ms.max(activity_ms);
    let limit_stopped = quota_stop && idle_at.is_some();
    let title = Some(text(row, "title")).filter(|title| !title.is_empty()).unwrap_or_else(|| text(row, "slug"));
    Thread {
        external_id: id.clone(),
        id,
        provider: "opencode".to_owned(),
        source: "opencode-db".to_owned(),
        title,
        // The model of the session's present turn; OpenCode keeps no effort column that the scan reads.
        model: row.get("model").and_then(Value::as_str).map(open_code_model).unwrap_or_default(),
        cwd: text(row, "directory"),
        archived: time(row, "time_archived").is_some(),
        created_at_ms: or_zero(number(row, "time_created")),
        // OpenCode moves time_updated with no turn, so use it only when message and idle times are absent.
        updated_at_ms: if latest_ms == 0.0 { or_zero(number(row, "time_updated")) } else { latest_ms },
        // The dashboard counts listed children; OpenCode subagents are not listed.
        embedded_subagent_count: subagents,
        lifecycle_running: Some(suspended_at.is_some()),
        agent_started_at_ms: suspended_at.unwrap_or(0.0),
        agent_activity_at_ms: if activity_ms == 0.0 { suspended_at } else { Some(activity_ms) },
        latest_lifecycle_kind: lifecycle_kind(&text(row, "idle_outcome")).to_owned(),
        latest_lifecycle_at_ms: ended_at_ms,
        latest_task_ended_at_ms: ended_at_ms,
        // A usage-limit stop with no reset time, as a Codex one: the card shows Stopped with `!`.
        limit_stopped,
        limit_stopped_at_ms: if limit_stopped { ended_at_ms } else { 0.0 },
        native_unread,
        read_status: match native_unread {
            None => "unknown",
            Some(true) => "unread",
            Some(false) => "read",
        }
        .to_owned(),
        background_commands: background.commands,
        background_agents: background.agents,
        // The counts end with no database change: the engine runs the loader again 1 ms after this time.
        background_check_at_ms: if background.started.is_finite() {
            background.started + BACKGROUND_WINDOW_MS as f64
        } else {
            0.0
        },
        ..Thread::default()
    }
}

fn lifecycle_kind(idle_outcome: &str) -> &'static str {
    match idle_outcome {
        "succeeded" => "task_complete",
        "failed" => "failed",
        "interrupted" => "turn_aborted",
        _ => "",
    }
}

/// Adds the messages and waits of ASB Bridge on copies of their threads. The other threads stay the same objects.
fn with_bridge_view(mut loaded: Loaded, bridge: BridgeView) -> Loaded {
    let mut incoming: HashMap<String, Vec<IncomingMessage>> = HashMap::new();
    for message in bridge.messages {
        incoming.entry(message.to).or_default().push(IncomingMessage { from: message.from, at_ms: message.at_ms });
    }
    if incoming.is_empty() && bridge.waits.is_empty() {
        return loaded;
    }
    for thread in &mut loaded.threads {
        let id = open_code_bridge_id(&thread.external_id);
        if let Some(messages) = incoming.get(&id) {
            Arc::make_mut(thread).incoming_messages.clone_from(messages);
        }
        if let Some(waits) = bridge.waits.get(&id) {
            let thread = Arc::make_mut(thread);
            apply_bridge_waits(thread, waits);
            thread.waits.opencode_approval = waits.approvals > 0;
            thread.waits.opencode_question = waits.questions > 0;
        }
    }
    loaded
}
