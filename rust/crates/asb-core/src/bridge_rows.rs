//! The receiver view of ASB Bridge for Codex and OpenCode sessions (`src/codex-data.mjs`): one database for each receiving session. The
//! message text is never selected.

use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;

use crate::data_cache::{SourceCache, StatSignature, path_signature};
use crate::folder::read_dir_sorted;
use crate::js;
use crate::path;
use crate::platform::Platform;
use crate::process::{pid_alive, process_start};
use crate::references::is_uuid;
use crate::sqlite::{Row, with_sqlite_database};
use crate::thread::Thread;

/// The databases that one source keeps (`DEFAULT_THREAD_LIMIT` of `src/codex-data.mjs`).
const CACHE_LIMIT: usize = 5000;
const DELIVERED_STATUSES: [&str; 3] = ["accepted", "started", "steered"];

/// A delivered message to a session of this PC.
#[derive(Clone, Debug, PartialEq)]
pub struct BridgeMessage {
    /// The receiving thread, as the name of its database.
    pub to: String,
    pub from: String,
    pub at_ms: f64,
}

/// The open approvals and questions of a session: counts and the time of the newest one, or 0.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BridgeWaits {
    pub approvals: u64,
    pub questions: u64,
    pub approval_at_ms: f64,
    pub question_at_ms: f64,
}

/// The incoming messages of the last window and the open waits of live receivers, by receiving thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BridgeView {
    pub messages: Vec<BridgeMessage>,
    pub waits: IndexMap<String, BridgeWaits>,
}

/// The waits with the receiver process that wrote them (Bridge 0.9.0 and later).
#[derive(Debug, PartialEq)]
struct ReceiverWaits {
    waits: BridgeWaits,
    pid: u32,
    proc_start: String,
}

struct Entry {
    /// The database and its WAL: a WAL append does not change the main file.
    signature: (StatSignature, Option<StatSignature>),
    /// The start of the window of `messages`, in seconds.
    since: f64,
    messages: Vec<BridgeMessage>,
    waits: Option<ReceiverWaits>,
}

static CACHE: LazyLock<Mutex<SourceCache<Arc<Entry>>>> = LazyLock::new(|| Mutex::new(SourceCache::new(CACHE_LIMIT)));

fn cache() -> MutexGuard<'static, SourceCache<Arc<Entry>>> {
    CACHE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Drops the kept read of one database, or of all.
pub fn invalidate_bridge_messages(file_path: Option<&str>) {
    match file_path {
        Some(file_path) => drop(cache().delete(file_path)),
        None => cache().clear(),
    }
}

/// Drops the kept reads of every source that is not in `scopes`. The Codex and the OpenCode sources share this cache.
pub fn retain_bridge_scopes(scopes: impl IntoIterator<Item = String>) {
    cache().retain_scopes(scopes);
}

/// Reads `<state_dir>/plugin-state/asb-bridge`. A read error on one database skips only that database. `cache_scope` is the scope of the
/// source, or empty.
pub fn read_bridge_messages(state_dir: &str, since_ms: f64, cache_scope: &str) -> BridgeView {
    let directory = path::join(&[state_dir, "plugin-state", "asb-bridge"]);
    let mut view = BridgeView::default();
    for name in read_dir_sorted(&directory).unwrap_or_default() {
        let Some(to) = name.strip_suffix(".sqlite").filter(|to| is_uuid(to)) else { continue };
        let file_path = path::join(&[&directory, &name]);
        let Some((entry, fresh)) = read_file(&file_path, to, since_ms, cache_scope) else { continue };
        if fresh {
            let since_ms = (since_ms / 1000.0).floor() * 1000.0;
            view.messages.extend(entry.messages.iter().filter(|message| message.at_ms >= since_ms).cloned());
        }
        // A process can end with no file change, so the receiver check runs at each read.
        if let Some(waits) = entry.waits.as_ref().filter(|waits| is_receiver_live(waits)) {
            view.waits.insert(to.to_owned(), waits.waits.clone());
        }
    }
    view
}

/// The entry of a database, and whether its file time is in the message window.
fn read_file(file_path: &str, to: &str, since_ms: f64, cache_scope: &str) -> Option<(Arc<Entry>, bool)> {
    let main = path_signature(file_path).ok()?;
    let wal = path_signature(format!("{file_path}-wal")).ok();
    // A database with an old file time gives no messages, but a wait can be older than the message window.
    let fresh = main.mtime_ms.max(wal.map_or(0.0, |wal| wal.mtime_ms)) >= since_ms;
    let signature = (main, wal);
    let since = (since_ms / 1000.0).floor();
    let kept = cache().get(file_path, cache_scope, None);
    if let Some(entry) = kept.filter(|entry| entry.signature == signature && since >= entry.since) {
        return Some((entry, fresh));
    }
    // One open per read serves all statements.
    let (messages, waits) = with_sqlite_database(file_path, |database| {
        read_database(|sql| database.query(sql), to, fresh.then_some(since))
    })
    .ok()?;
    let entry = Arc::new(Entry { signature, since, messages, waits });
    cache().remember(file_path, entry.clone(), cache_scope, None);
    Some((entry, fresh))
}

type DatabaseContent = (Vec<BridgeMessage>, Option<ReceiverWaits>);

/// `since` is the start of the message window in seconds; without it, the database is too old for a message.
fn read_database(
    mut query: impl FnMut(&str) -> rusqlite::Result<Vec<Row>>,
    to: &str,
    since: Option<f64>,
) -> rusqlite::Result<DatabaseContent> {
    let mut messages = Vec::new();
    if let Some(since) = since {
        let columns = query("pragma table_info(messages);")?;
        let has = |name: &str| has_column(&columns, name);
        if ["peer_id", "direction", "status", "created_at"].into_iter().all(has) {
            let has_kind = has("kind");
            let kind = if has_kind { ", kind" } else { "" };
            let rows = query(&format!(
                "select peer_id, status, created_at{kind}
        from messages where direction = 'in' and created_at >= {since};"
            ))?;
            messages.extend(rows.iter().filter_map(|row| message_of(row, to, has_kind)));
        }
    }
    Ok((messages, read_waits(query)?))
}

fn has_column(columns: &[Row], name: &str) -> bool {
    columns.iter().any(|column| text(column, "name") == name)
}

fn text<'a>(row: &'a Row, column: &str) -> &'a str {
    row.get(column).and_then(|value| value.as_str()).unwrap_or_default()
}

fn number(row: &Row, column: &str) -> f64 {
    row.get(column).map_or(f64::NAN, js::number_of)
}

fn message_of(row: &Row, to: &str, has_kind: bool) -> Option<BridgeMessage> {
    let from = text(row, "peer_id");
    let created_at = number(row, "created_at");
    let delivered = DELIVERED_STATUSES.contains(&text(row, "status"))
        && (!has_kind || text(row, "kind") == "message")
        && is_uuid(from)
        && created_at.is_finite();
    delivered.then(|| BridgeMessage { to: to.to_owned(), from: from.to_owned(), at_ms: created_at * 1000.0 })
}

/// The counts and times of the open approvals and questions.
fn read_waits(mut query: impl FnMut(&str) -> rusqlite::Result<Vec<Row>>) -> rusqlite::Result<Option<ReceiverWaits>> {
    let columns = query("pragma table_info(runtime);")?;
    if !["approvals", "questions", "approval_at", "question_at"].into_iter().all(|name| has_column(&columns, name)) {
        return Ok(None);
    }
    let rows = query(
        "select r.approvals, r.questions, r.approval_at, r.question_at, c.pid, c.proc_start
    from runtime r left join receiver c on c.singleton = 1 where r.singleton = 1;",
    )?;
    Ok(rows.first().and_then(waits_of))
}

fn waits_of(row: &Row) -> Option<ReceiverWaits> {
    // A safe integer above 0, or 0.
    let count = |column: &str| {
        let value = number(row, column);
        if value > 0.0 && value.fract() == 0.0 && value < 9_007_199_254_740_992.0 { value } else { 0.0 }
    };
    let (approvals, questions) = (count("approvals"), count("questions"));
    let proc_start = row.get("proc_start")?.as_str()?;
    let pid = Some(count("pid")).filter(|pid| *pid > 0.0 && *pid <= f64::from(u32::MAX))? as u32;
    if approvals == 0.0 && questions == 0.0 {
        return None;
    }
    let waits = BridgeWaits {
        approvals: approvals as u64,
        questions: questions as u64,
        approval_at_ms: if approvals > 0.0 { count("approval_at") } else { 0.0 },
        question_at_ms: if questions > 0.0 { count("question_at") } else { 0.0 },
    };
    Some(ReceiverWaits { waits, pid, proc_start: proc_start.to_owned() })
}

/// The registry rule: on Linux the PID with its recorded start time, on Windows a live PID.
fn is_receiver_live(receiver: &ReceiverWaits) -> bool {
    if Platform::CURRENT.is_windows() {
        pid_alive(receiver.pid)
    } else {
        process_start(receiver.pid).as_deref() == Some(&*receiver.proc_start)
    }
}

/// An open approval waits as a permission prompt does; an open question as a blocking question. Only ASB Bridge counts them.
pub fn apply_bridge_waits(thread: &mut Thread, waits: &BridgeWaits) {
    thread.question_non_blocking = false;
    if waits.approvals > 0 {
        thread.awaiting_permission = true;
        thread.pending_tool_at_ms = thread.pending_tool_at_ms.max(waits.approval_at_ms);
    }
    if waits.questions > 0 {
        thread.awaiting_user_input = true;
        thread.user_question_blocking = true;
        thread.latest_blocking_question_at_ms = thread.latest_blocking_question_at_ms.max(waits.question_at_ms);
        thread.latest_user_question_at_ms = thread.latest_user_question_at_ms.max(waits.question_at_ms);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn columns(names: &[&str]) -> Vec<Row> {
        names.iter().map(|name| Row(json!({ "name": name }).as_object().unwrap().clone())).collect()
    }

    /// The statements of one read of a database that answers a pragma with `names`.
    fn statements(since: Option<f64>, names: &[&str]) -> Vec<String> {
        let mut statements = Vec::new();
        let content = read_database(
            |sql| {
                statements.push(sql.to_owned());
                Ok(if sql.starts_with("pragma") { columns(names) } else { Vec::new() })
            },
            "thread",
            since,
        );
        assert_eq!(content.unwrap(), (Vec::new(), None));
        statements
    }

    const NAMES: [&str; 9] = [
        "peer_id",
        "direction",
        "status",
        "created_at",
        "kind",
        "approvals",
        "questions",
        "approval_at",
        "question_at",
    ];

    #[test]
    fn one_database_open_serves_the_messages_and_waits_statements_of_a_fresh_bridge_read() {
        assert_eq!(
            statements(Some(1_800_000_000.0), &NAMES),
            [
                "pragma table_info(messages);",
                "select peer_id, status, created_at, kind\n        from messages where direction = 'in' and created_at >= 1800000000;",
                "pragma table_info(runtime);",
                "select r.approvals, r.questions, r.approval_at, r.question_at, c.pid, c.proc_start\n    from runtime r left join receiver c on c.singleton = 1 where r.singleton = 1;",
            ]
        );
        // A database without `kind`.
        assert_eq!(
            statements(Some(5.0), &NAMES[..4])[1],
            "select peer_id, status, created_at\n        from messages where direction = 'in' and created_at >= 5;"
        );
    }

    #[test]
    fn a_bridge_read_of_an_old_database_runs_no_messages_pragma() {
        assert_eq!(statements(None, &["singleton"]), ["pragma table_info(runtime);"]);
    }

    /// A Bridge folder with one database. The databases that a read opened, and its result for the last 120 s.
    fn read_of(thread_id: &str, sql: &str, age_ms: i64) -> (usize, BridgeView) {
        let state_dir = tempfile::tempdir().unwrap();
        let folder = state_dir.path().join("plugin-state/asb-bridge");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join(format!("{thread_id}.sqlite"));
        rusqlite::Connection::open(&file).unwrap().execute_batch(sql).unwrap();
        crate::safe_file::set_file_time(&file, js::now_ms() - age_ms).unwrap();
        let before = crate::sqlite::OPENS.get();
        let since_ms = (js::now_ms() - 120_000) as f64;
        let view = read_bridge_messages(state_dir.path().to_str().unwrap(), since_ms, "");
        (crate::sqlite::OPENS.get() - before, view)
    }

    #[test]
    fn a_fresh_bridge_read_has_one_open_and_the_rows_of_that_read() {
        const TO: &str = "00000000-0000-4000-8000-0000000000aa";
        const FROM: &str = "00000000-0000-4000-8000-000000000001";
        let seconds = js::now_ms() / 1000 - 10;
        let sql = format!(
            "create table messages (peer_id text, direction text, status text, kind text, created_at integer);
             insert into messages values ('{FROM}', 'in', 'accepted', 'message', {seconds});
             create table runtime (singleton integer, approvals integer, questions integer, approval_at integer, question_at integer);
             create table receiver (singleton integer, pid integer, proc_start text);
             insert into runtime values (1, 0, 0, 0, 0);
             insert into receiver values (1, {}, 'not-the-start-time');",
            std::process::id()
        );
        let message = BridgeMessage { to: TO.into(), from: FROM.into(), at_ms: seconds as f64 * 1000.0 };
        assert_eq!(read_of(TO, &sql, 0), (1, BridgeView { messages: vec![message], ..BridgeView::default() }));
    }

    #[test]
    fn a_bridge_read_of_an_old_database_has_one_open_and_no_rows() {
        let sql = "create table messages (peer_id text, direction text, status text, kind text, created_at integer);
             insert into messages values ('00000000-0000-4000-8000-000000000001', 'in', 'accepted', 'message', 1);
             create table runtime (singleton integer);";
        assert_eq!(read_of("00000000-0000-4000-8000-0000000000bb", sql, 600_000), (1, BridgeView::default()));
    }
}
