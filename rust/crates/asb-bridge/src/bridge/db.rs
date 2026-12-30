//! State database schema, migrations, row types, and SQLite helpers for `Bridge`.

use std::io;
use std::time::Duration;

use asb_core::path::join;
use asb_core::platform::Platform;
use asb_core::runtime_text::bun;
use asb_core::safe_file;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, Row, RowIndex, params};

pub(crate) use crate::guard::sqlite_err;
use crate::guard::{create_peer_guard, transaction};
use crate::host::StoredRuntime;
use crate::platform::private_directory;

pub(crate) const CLEAR_WAITS: &str = "approvals=0,questions=0,approval_at=NULL,question_at=NULL";

/// Reads any SQLite cell as optional UTF-8 text without failing (invalid UTF-8 becomes U+FFFD).
pub(crate) fn cell_opt_text<I: RowIndex>(row: &Row<'_>, idx: I) -> Option<String> {
    match row.get_ref(idx) {
        Ok(ValueRef::Null) | Err(_) => None,
        Ok(ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => Some(String::from_utf8_lossy(bytes).into_owned()),
        Ok(ValueRef::Integer(n)) => Some(n.to_string()),
        Ok(ValueRef::Real(n)) => Some(n.to_string()),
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
        Ok(ValueRef::Text(_) | ValueRef::Blob(_)) => Some(0),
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

/// Adds the columns that `table` does not have. The result tells if there was one.
fn add_columns(db: &Connection, table: &str, columns: &[(&str, &str)]) -> io::Result<bool> {
    let mut has_change = false;
    for (name, form) in columns {
        if !db.column_exists(None, table, *name).map_err(sqlite_err)? {
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {form}")).map_err(sqlite_err)?;
            has_change = true;
        }
    }
    Ok(has_change)
}

/// Opens (or creates) `<state_dir>/<thread_id>.sqlite` with mode 0600, and adds the tables and columns that an older file does not have.
pub(crate) fn open_database(state_dir: &str, thread_id: &str) -> io::Result<Connection> {
    bun::create_private_dir(state_dir)?;
    private_directory(state_dir, Platform::CURRENT)?;
    let path = join(&[state_dir, &format!("{thread_id}.sqlite")]);
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(&path, flags).map_err(sqlite_err)?;
    safe_file::set_mode(&path, 0o600)?;
    db.busy_timeout(Duration::from_secs(5)).map_err(sqlite_err)?;
    // When two processes open a new file at the same time, one of them can fail here. The mode of the other one counts for both.
    let _ = db.execute_batch("PRAGMA journal_mode=WAL");
    transaction(&db, || add_tables(&db))?;
    Ok(db)
}

fn add_tables(db: &Connection) -> io::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS receiver (
           singleton INTEGER PRIMARY KEY CHECK(singleton=1), pid INTEGER NOT NULL, proc_start TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS lifecycle (
           singleton INTEGER PRIMARY KEY CHECK(singleton=1), generation TEXT NOT NULL, active INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS transport (
           singleton INTEGER PRIMARY KEY CHECK(singleton=1), kind TEXT NOT NULL, path TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS runtime (
           singleton INTEGER PRIMARY KEY CHECK(singleton=1), status TEXT NOT NULL, mode TEXT NOT NULL
         );
         INSERT OR IGNORE INTO runtime (singleton,status,mode) VALUES (1,'unknown','unknown');
         CREATE TABLE IF NOT EXISTS inbound_policy (
           singleton INTEGER PRIMARY KEY CHECK(singleton=1), policy TEXT NOT NULL
         );
         INSERT OR IGNORE INTO inbound_policy (singleton,policy) VALUES (1,'default');
         CREATE TABLE IF NOT EXISTS idle_requests (
           id TEXT PRIMARY KEY, peer_id TEXT NOT NULL, peer_address TEXT NOT NULL, peer_start TEXT,
           direction TEXT NOT NULL, status TEXT NOT NULL, expires_at INTEGER NOT NULL,
           UNIQUE(direction,peer_address)
         );
         CREATE TABLE IF NOT EXISTS messages (
           id TEXT PRIMARY KEY, peer_id TEXT NOT NULL, direction TEXT NOT NULL,
           text TEXT NOT NULL, status TEXT NOT NULL, turn_id TEXT,
           created_at INTEGER NOT NULL DEFAULT (unixepoch())
         )",
    )
    .map_err(sqlite_err)?;
    add_columns(
        db,
        "messages",
        &[
            ("turn_id", "TEXT"),
            ("peer_address", "TEXT"),
            ("peer_start", "TEXT"),
            ("from_mode", "TEXT"),
            ("expires_at", "INTEGER"),
            ("kind", "TEXT NOT NULL DEFAULT 'message'"),
            ("drop_reason", "TEXT"),
            ("status_reason", "TEXT"),
            ("awaiting_input", "INTEGER NOT NULL DEFAULT 0"),
            ("released_from_hold", "INTEGER NOT NULL DEFAULT 0"),
            ("native_input_id", "TEXT"),
            ("phone_input", "INTEGER NOT NULL DEFAULT 0"),
        ],
    )?;
    if add_columns(db, "messages", &[("desktop_input_id", "TEXT")])? {
        db.execute_batch(
            "UPDATE messages SET desktop_input_id=id \
             WHERE direction='in' AND status IN ('submitting','started','steered','unknown')",
        )
        .map_err(sqlite_err)?;
    }
    add_columns(db, "lifecycle", &[("ended_at", "INTEGER")])?;
    add_columns(
        db,
        "runtime",
        &[
            ("updated_at", "INTEGER"),
            ("hop_token", "TEXT"),
            ("approvals", "INTEGER NOT NULL DEFAULT 0"),
            ("questions", "INTEGER NOT NULL DEFAULT 0"),
            ("approval_at", "INTEGER"),
            ("question_at", "INTEGER"),
        ],
    )?;
    create_peer_guard(db)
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
    transaction(db, || {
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
