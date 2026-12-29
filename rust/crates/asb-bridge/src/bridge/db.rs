//! State database schema, migrations, row types, and SQLite helpers for `Bridge`.

use std::io;

use asb_core::js::{self, Lossless};
use asb_core::path::join;
use asb_core::platform::Platform;
use asb_core::runtime_text::{bun, sqlite_message};
use asb_core::safe_file;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, Row, RowIndex, params};

use crate::guard::create_peer_guard;
use crate::host::StoredRuntime;
use crate::platform::private_directory;

pub(crate) const CLEAR_WAITS: &str = "approvals=0,questions=0,approval_at=NULL,question_at=NULL";

/// Reads any SQLite cell as optional UTF-8 text without failing (invalid UTF-8 becomes U+FFFD).
pub(crate) fn cell_opt_text<I: RowIndex>(row: &Row<'_>, idx: I) -> Option<String> {
    match row.get_ref(idx) {
        Ok(ValueRef::Null) | Err(_) => None,
        Ok(ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => Some(String::from_utf8_lossy(bytes).into_owned()),
        Ok(ValueRef::Integer(n)) => Some(n.to_string()),
        Ok(ValueRef::Real(n)) => {
            if n.is_finite() {
                Some(js::stringify_lossless(&Lossless::Number(n)))
            } else {
                Some(n.to_string())
            }
        }
    }
}

/// Reads any SQLite cell as UTF-8 text without failing (`NULL` becomes `""`).
pub(crate) fn cell_text<I: RowIndex>(row: &Row<'_>, idx: I) -> String {
    cell_opt_text(row, idx).unwrap_or_default()
}

/// Reads any SQLite cell as optional `i64` without failing (non-numeric values become `Some(0)`).
pub(crate) fn cell_opt_i64<I: RowIndex>(row: &Row<'_>, idx: I) -> Option<i64> {
    match row.get_ref(idx) {
        Ok(ValueRef::Null) | Err(_) => None,
        Ok(ValueRef::Integer(n)) => Some(n),
        Ok(ValueRef::Real(n)) => Some(n as i64),
        Ok(ValueRef::Text(bytes)) => {
            let text = String::from_utf8_lossy(bytes);
            let trimmed = text.trim();
            Some(trimmed.parse::<i64>().or_else(|_| trimmed.parse::<f64>().map(|f| f as i64)).unwrap_or(0))
        }
        Ok(ValueRef::Blob(_)) => Some(0),
    }
}

/// Reads any SQLite cell as `i64` without failing (`NULL` becomes `0`).
pub(crate) fn cell_i64<I: RowIndex>(row: &Row<'_>, idx: I) -> i64 {
    cell_opt_i64(row, idx).unwrap_or(0)
}

/// One row from the `messages` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageRow {
    pub id: String,
    pub created_at: i64,
    pub peer_id: String,
    pub direction: String,
    pub text: String,
    pub status: String,
    pub turn_id: Option<String>,
    pub peer_address: Option<String>,
    pub peer_start: Option<String>,
    pub from_mode: Option<String>,
    pub expires_at: Option<i64>,
    pub kind: String,
    pub drop_reason: Option<String>,
    pub status_reason: Option<String>,
    pub desktop_input_id: Option<String>,
    pub phone_input: i64,
}

impl MessageRow {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: cell_text(row, "id"),
            created_at: cell_i64(row, "created_at"),
            peer_id: cell_text(row, "peer_id"),
            direction: cell_text(row, "direction"),
            text: cell_text(row, "text"),
            status: cell_text(row, "status"),
            turn_id: cell_opt_text(row, "turn_id"),
            peer_address: cell_opt_text(row, "peer_address"),
            peer_start: cell_opt_text(row, "peer_start"),
            from_mode: cell_opt_text(row, "from_mode"),
            expires_at: cell_opt_i64(row, "expires_at"),
            kind: cell_text(row, "kind"),
            drop_reason: cell_opt_text(row, "drop_reason"),
            status_reason: cell_opt_text(row, "status_reason"),
            desktop_input_id: cell_opt_text(row, "desktop_input_id"),
            phone_input: cell_i64(row, "phone_input"),
        })
    }
}

/// One row from the `idle_requests` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionRow {
    pub id: String,
    pub peer_id: String,
    pub peer_address: String,
    pub peer_start: Option<String>,
    pub direction: String,
}

impl SubscriptionRow {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: cell_text(row, "id"),
            peer_id: cell_text(row, "peer_id"),
            peer_address: cell_text(row, "peer_address"),
            peer_start: cell_opt_text(row, "peer_start"),
            direction: cell_text(row, "direction"),
        })
    }
}

/// One row from the `receiver` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiverRow {
    pub pid: i64,
    pub proc_start: String,
}

/// Lifecycle snapshot returned by `Bridge::session`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub generation: String,
    pub active: i64,
    pub pid: Option<i64>,
}

/// Converts a SQLite error to `io::Error` containing only SQLite's message (no SQL text or offset).
pub(crate) fn sqlite_err(error: rusqlite::Error) -> io::Error {
    io::Error::other(sqlite_message(&error))
}

/// Runs statements one by one as `bun:sqlite` `Database.exec` does: stops on any `prepare` error,
/// ignores step errors for every statement except the last, and returns any step error of the last statement.
fn exec_like_bun(db: &Connection, statements: &[&str]) -> io::Result<()> {
    let last = statements.len().saturating_sub(1);
    for (index, sql) in statements.iter().enumerate() {
        let mut stmt = db.prepare(sql).map_err(sqlite_err)?;
        let step_res = (|| -> rusqlite::Result<()> {
            let mut rows = stmt.raw_query();
            while rows.next()?.is_some() {}
            Ok(())
        })();
        if index == last {
            step_res.map_err(sqlite_err)?;
        }
    }
    Ok(())
}

/// Runs `work` inside a `BEGIN IMMEDIATE` transaction (or a savepoint when already inside a transaction).
pub(crate) fn immediate_transaction<T>(db: &Connection, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let nested = !db.is_autocommit();
    db.execute_batch(if nested { "SAVEPOINT asb_bridge_imm" } else { "BEGIN IMMEDIATE" }).map_err(sqlite_err)?;
    let result = work().and_then(|value| {
        db.execute_batch(if nested { "RELEASE asb_bridge_imm" } else { "COMMIT" }).map_err(sqlite_err)?;
        Ok(value)
    });
    if result.is_err() && !db.is_autocommit() {
        let _ =
            db.execute_batch(if nested { "ROLLBACK TO asb_bridge_imm; RELEASE asb_bridge_imm" } else { "ROLLBACK" });
    }
    result
}

/// Runs `work` inside a deferred `BEGIN` transaction (or a savepoint when already inside a transaction).
pub(crate) fn deferred_transaction<T>(db: &Connection, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let nested = !db.is_autocommit();
    db.execute_batch(if nested { "SAVEPOINT asb_bridge_def" } else { "BEGIN" }).map_err(sqlite_err)?;
    let result = work().and_then(|value| {
        db.execute_batch(if nested { "RELEASE asb_bridge_def" } else { "COMMIT" }).map_err(sqlite_err)?;
        Ok(value)
    });
    if result.is_err() && !db.is_autocommit() {
        let _ =
            db.execute_batch(if nested { "ROLLBACK TO asb_bridge_def; RELEASE asb_bridge_def" } else { "ROLLBACK" });
    }
    result
}

fn table_columns(db: &Connection, table: &str) -> io::Result<Vec<String>> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = db.prepare(&sql).map_err(sqlite_err)?;
    let rows = stmt.query_map([], |row| Ok(cell_text(row, "name"))).map_err(sqlite_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sqlite_err)
}

/// Opens (or creates) `<state_dir>/<thread_id>.sqlite`, enforces mode 0600, sets busy_timeout and WAL,
/// and applies all backward-compatible table and column migrations in exact order.
pub(crate) fn open_database(state_dir: &str, thread_id: &str) -> io::Result<Connection> {
    bun::create_private_dir(state_dir)?;
    private_directory(state_dir, Platform::CURRENT)?;
    let path = join(&[state_dir, &format!("{thread_id}.sqlite")]);
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(&path, flags).map_err(sqlite_err)?;
    safe_file::set_mode(&path, 0o600)?;
    exec_like_bun(
        &db,
        &[
            "PRAGMA busy_timeout=5000",
            "PRAGMA journal_mode=WAL",
            "CREATE TABLE IF NOT EXISTS receiver (
              singleton INTEGER PRIMARY KEY CHECK(singleton=1), pid INTEGER NOT NULL, proc_start TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS lifecycle (
              singleton INTEGER PRIMARY KEY CHECK(singleton=1), generation TEXT NOT NULL, active INTEGER NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS transport (
              singleton INTEGER PRIMARY KEY CHECK(singleton=1), kind TEXT NOT NULL, path TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS runtime (
              singleton INTEGER PRIMARY KEY CHECK(singleton=1), status TEXT NOT NULL, mode TEXT NOT NULL
            )",
            "INSERT OR IGNORE INTO runtime (singleton,status,mode) VALUES (1,'unknown','unknown')",
            "CREATE TABLE IF NOT EXISTS inbound_policy (
              singleton INTEGER PRIMARY KEY CHECK(singleton=1), policy TEXT NOT NULL
            )",
            "INSERT OR IGNORE INTO inbound_policy (singleton,policy) VALUES (1,'default')",
            "CREATE TABLE IF NOT EXISTS idle_requests (
              id TEXT PRIMARY KEY, peer_id TEXT NOT NULL, peer_address TEXT NOT NULL, peer_start TEXT,
              direction TEXT NOT NULL, status TEXT NOT NULL, expires_at INTEGER NOT NULL,
              UNIQUE(direction,peer_address)
            )",
            "CREATE TABLE IF NOT EXISTS messages (
              id TEXT PRIMARY KEY, peer_id TEXT NOT NULL, direction TEXT NOT NULL,
              text TEXT NOT NULL, status TEXT NOT NULL, turn_id TEXT,
              created_at INTEGER NOT NULL DEFAULT (unixepoch())
            )",
        ],
    )?;

    let message_columns = table_columns(&db, "messages")?;
    for (name, sql) in [
        ("turn_id", "ALTER TABLE messages ADD COLUMN turn_id TEXT"),
        ("peer_address", "ALTER TABLE messages ADD COLUMN peer_address TEXT"),
        ("peer_start", "ALTER TABLE messages ADD COLUMN peer_start TEXT"),
        ("from_mode", "ALTER TABLE messages ADD COLUMN from_mode TEXT"),
        ("expires_at", "ALTER TABLE messages ADD COLUMN expires_at INTEGER"),
        ("kind", "ALTER TABLE messages ADD COLUMN kind TEXT NOT NULL DEFAULT 'message'"),
        ("drop_reason", "ALTER TABLE messages ADD COLUMN drop_reason TEXT"),
        ("status_reason", "ALTER TABLE messages ADD COLUMN status_reason TEXT"),
        ("awaiting_input", "ALTER TABLE messages ADD COLUMN awaiting_input INTEGER NOT NULL DEFAULT 0"),
        ("released_from_hold", "ALTER TABLE messages ADD COLUMN released_from_hold INTEGER NOT NULL DEFAULT 0"),
        ("native_input_id", "ALTER TABLE messages ADD COLUMN native_input_id TEXT"),
        ("phone_input", "ALTER TABLE messages ADD COLUMN phone_input INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !message_columns.iter().any(|column| column == name) {
            db.execute_batch(sql).map_err(sqlite_err)?;
        }
    }
    if !message_columns.iter().any(|column| column == "desktop_input_id") {
        exec_like_bun(
            &db,
            &[
                "ALTER TABLE messages ADD COLUMN desktop_input_id TEXT",
                "UPDATE messages SET desktop_input_id=id WHERE direction='in' AND status IN ('submitting','started','steered','unknown')",
            ],
        )?;
    }

    let runtime_columns = table_columns(&db, "runtime")?;
    if !runtime_columns.iter().any(|column| column == "updated_at") {
        db.execute_batch("ALTER TABLE runtime ADD COLUMN updated_at INTEGER").map_err(sqlite_err)?;
    }
    let lifecycle_columns = table_columns(&db, "lifecycle")?;
    if !lifecycle_columns.iter().any(|column| column == "ended_at") {
        db.execute_batch("ALTER TABLE lifecycle ADD COLUMN ended_at INTEGER").map_err(sqlite_err)?;
    }
    let runtime_columns = table_columns(&db, "runtime")?;
    for (name, sql) in [
        ("hop_token", "ALTER TABLE runtime ADD COLUMN hop_token TEXT"),
        ("approvals", "ALTER TABLE runtime ADD COLUMN approvals INTEGER NOT NULL DEFAULT 0"),
        ("questions", "ALTER TABLE runtime ADD COLUMN questions INTEGER NOT NULL DEFAULT 0"),
        ("approval_at", "ALTER TABLE runtime ADD COLUMN approval_at INTEGER"),
        ("question_at", "ALTER TABLE runtime ADD COLUMN question_at INTEGER"),
    ] {
        if !runtime_columns.iter().any(|column| column == name) {
            db.execute_batch(sql).map_err(sqlite_err)?;
        }
    }
    create_peer_guard(&db).map_err(sqlite_err)?;
    Ok(db)
}

pub(crate) fn read_runtime(db: &Connection) -> io::Result<StoredRuntime> {
    db.query_row("SELECT status,mode,updated_at FROM runtime WHERE singleton=1", [], |row| {
        Ok(StoredRuntime { status: cell_text(row, 0), mode: cell_text(row, 1), updated_at: cell_opt_i64(row, 2) })
    })
    .optional()
    .map_err(sqlite_err)?
    .ok_or_else(|| io::Error::other("Missing task runtime"))
}

pub(crate) fn read_receiver(db: &Connection) -> io::Result<Option<ReceiverRow>> {
    db.query_row("SELECT pid,proc_start FROM receiver WHERE singleton=1", [], |row| {
        Ok(ReceiverRow { pid: cell_i64(row, 0), proc_start: cell_text(row, 1) })
    })
    .optional()
    .map_err(sqlite_err)
}

pub(crate) fn read_message(db: &Connection, id: &str) -> io::Result<Option<MessageRow>> {
    db.query_row("SELECT * FROM messages WHERE id=?", [id], MessageRow::from_row).optional().map_err(sqlite_err)
}

pub(crate) fn read_held(db: &Connection) -> io::Result<Vec<MessageRow>> {
    let mut stmt = db
        .prepare("SELECT * FROM messages WHERE direction='in' AND status='held' ORDER BY created_at,rowid")
        .map_err(sqlite_err)?;
    let rows = stmt.query_map([], MessageRow::from_row).map_err(sqlite_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sqlite_err)
}

pub(crate) fn unread_count(db: &Connection) -> io::Result<usize> {
    let count: i64 = db
        .query_row(
            "SELECT count(*) AS total FROM messages WHERE direction='in' AND kind='message' AND awaiting_input=1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_err)?
        .unwrap_or(0);
    Ok(count.max(0) as usize)
}

pub(crate) fn read_own_hop(db: &Connection) -> io::Result<Option<String>> {
    Ok(db
        .query_row("SELECT hop_token FROM runtime WHERE singleton=1", [], |row| Ok(cell_opt_text(row, 0)))
        .optional()
        .map_err(sqlite_err)?
        .flatten())
}

pub(crate) fn read_policy_text(db: &Connection) -> io::Result<Option<String>> {
    db.query_row("SELECT policy FROM inbound_policy WHERE singleton=1", [], |row| Ok(cell_text(row, 0)))
        .optional()
        .map_err(sqlite_err)
}

pub(crate) fn begin_session_in_db(db: &Connection, expected: Option<&str>) -> io::Result<Option<String>> {
    immediate_transaction(db, || {
        if let Some(expected) = expected {
            let exists: Option<i64> = db
                .query_row("SELECT 1 FROM lifecycle WHERE singleton=1 AND generation=?", [expected], |row| row.get(0))
                .optional()
                .map_err(sqlite_err)?;
            if exists.is_none() {
                return Ok(None);
            }
        }
        let generation = asb_core::process::random_uuid();
        db.execute(
            "INSERT INTO lifecycle (singleton,generation,active) VALUES (1,?,1) \
             ON CONFLICT(singleton) DO UPDATE SET generation=excluded.generation, active=1",
            [&generation],
        )
        .map_err(sqlite_err)?;
        db.execute("UPDATE messages SET status='expired' WHERE direction='in' AND status='held'", [])
            .map_err(sqlite_err)?;
        db.execute("UPDATE idle_requests SET status='expired' WHERE status IN ('waiting','submitting','unknown')", [])
            .map_err(sqlite_err)?;
        db.execute(
            "UPDATE messages SET awaiting_input=0 WHERE direction='in' AND status='unknown' AND awaiting_input=1",
            [],
        )
        .map_err(sqlite_err)?;
        db.execute(&format!("UPDATE runtime SET status='unknown',mode='unknown',{CLEAR_WAITS} WHERE singleton=1"), [])
            .map_err(sqlite_err)?;
        db.execute("DELETE FROM peer_guard", []).map_err(sqlite_err)?;
        Ok(Some(generation))
    })
}

pub(crate) fn query_messages(db: &Connection, sql: &str) -> io::Result<Vec<MessageRow>> {
    let mut stmt = db.prepare(sql).map_err(sqlite_err)?;
    let rows = stmt.query_map([], MessageRow::from_row).map_err(sqlite_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sqlite_err)
}

pub(crate) fn query_subscriptions(db: &Connection, sql: &str, now_ms: i64) -> io::Result<Vec<SubscriptionRow>> {
    let mut stmt = db.prepare(sql).map_err(sqlite_err)?;
    let rows = stmt.query_map(params![now_ms], SubscriptionRow::from_row).map_err(sqlite_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sqlite_err)
}
