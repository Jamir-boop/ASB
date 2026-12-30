//! The inbound limits that Claude Code documents for peer messages: a burst of 30 messages that gets one back each two seconds, and no equal message
//! within 30 s. https://code.claude.com/docs/en/cross-session-messaging#limitations

use std::io;

use asb_core::runtime_text::sqlite_message;
use indexmap::IndexMap;
use rusqlite::{Connection, params};
use sha2::{Digest as _, Sha256};

use crate::platform::hex;

const BURST: f64 = 30.0;
const REFILL_MS: f64 = 2000.0;
const MAX_SENDERS: usize = 256;
const DUPLICATE_MS: i64 = 30_000;

/// The tokens at `now_ms`, with the ones that came back since `updated_at`.
fn refilled(tokens: f64, updated_at: i64, now_ms: i64) -> f64 {
    BURST.min(tokens + (now_ms - updated_at).max(0) as f64 / REFILL_MS)
}

/// The tokens of the last 256 receivers that this process sent to. `now_ms` is `js::now_ms()`.
#[derive(Default)]
pub struct BurstBudget {
    /// The tokens and the time of their last change; the least recently used one is first.
    senders: IndexMap<String, (f64, i64)>,
}

impl BurstBudget {
    fn sender(&mut self, key: &str, now_ms: i64) -> &mut f64 {
        let (tokens, updated_at) = self.senders.shift_remove(key).unwrap_or((BURST, now_ms));
        self.senders.insert(key.to_owned(), (refilled(tokens, updated_at, now_ms), now_ms));
        if self.senders.len() > MAX_SENDERS {
            self.senders.shift_remove_index(0);
        }
        &mut self.senders.last_mut().expect("it has the new sender").1.0
    }

    /// Takes a token, or gives `false` when there is none.
    pub fn reserve(&mut self, key: &str, now_ms: i64) -> bool {
        let tokens = self.sender(key, now_ms);
        let has_token = *tokens >= 1.0;
        if has_token {
            *tokens -= 1.0;
        }
        has_token
    }

    /// Gives a token back.
    pub fn credit(&mut self, key: &str, now_ms: i64) {
        let tokens = self.sender(key, now_ms);
        *tokens = BURST.min(*tokens + 1.0);
    }

    /// Takes a token also when there is none.
    pub fn debit(&mut self, key: &str, now_ms: i64) {
        let tokens = self.sender(key, now_ms);
        *tokens = f64::max(0.0, *tokens - 1.0);
    }
}

pub fn create_peer_guard(database: &Connection) -> io::Result<()> {
    let table = database.execute_batch(
        "CREATE TABLE IF NOT EXISTS peer_guard (
      sender TEXT PRIMARY KEY, tokens REAL NOT NULL, updated_at INTEGER NOT NULL, body TEXT NOT NULL, body_at INTEGER NOT NULL
    )",
    );
    table.map_err(sqlite_err)
}

/// The error with the message of SQLite and without the SQL text.
pub(crate) fn sqlite_err(error: rusqlite::Error) -> io::Error {
    io::Error::other(sqlite_message(&error))
}

/// Runs `work` in a transaction, or as a part of the one that is open. An error takes the changes of `work` back.
/// It has the write lock from its start, so a change after a read never meets the change of another process.
pub fn transaction<T>(database: &Connection, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let [begin, commit, rollback] = if database.is_autocommit() {
        ["BEGIN IMMEDIATE", "COMMIT", "ROLLBACK"]
    } else {
        ["SAVEPOINT asb_bridge", "RELEASE asb_bridge", "ROLLBACK TO asb_bridge; RELEASE asb_bridge"]
    };
    database.execute_batch(begin).map_err(sqlite_err)?;
    let result = work().and_then(|value| database.execute_batch(commit).map_err(sqlite_err).map(|()| value));
    // SQLite ends the transaction itself after some errors.
    if result.is_err() && !database.is_autocommit() {
        let _ = database.execute_batch(rollback);
    }
    result
}

/// The reason to drop a message of `sender`, or `None` to take it. `own_token` is the hop token of this receiver.
pub fn admit(
    database: &Connection,
    sender: &str,
    text: &str,
    chain: &[String],
    own_token: Option<&str>,
    now_ms: i64,
) -> io::Result<Option<&'static str>> {
    if chain.len() > 28 {
        return Ok(Some("hop-runaway"));
    }
    if own_token.is_some_and(|own| !own.is_empty() && chain.iter().filter(|token| *token == own).count() >= 10) {
        return Ok(Some("hop-loop"));
    }
    transaction(database, || {
        let body = hex(Sha256::digest(text));
        // A damaged row counts as none, and the new one takes its place.
        let previous: Option<(f64, i64, String, i64)> = database
            .query_row("SELECT tokens,updated_at,body,body_at FROM peer_guard WHERE sender=?", [sender], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .ok();
        let is_owner = asb_core::claude::registry::is_phone_name(sender);
        let is_duplicate = previous.as_ref().is_some_and(|(_, _, old, at)| *old == body && now_ms - at < DUPLICATE_MS);
        if is_duplicate && !is_owner {
            return Ok(Some("duplicate"));
        }
        let tokens = previous.map_or(BURST, |(tokens, updated_at, ..)| refilled(tokens, updated_at, now_ms));
        if tokens < 1.0 {
            return Ok(Some("rate-limited"));
        }
        let row = params![sender, tokens - 1.0, now_ms, body, now_ms];
        database.execute("INSERT OR REPLACE INTO peer_guard VALUES (?,?,?,?,?)", row).map_err(sqlite_err)?;
        database
            .execute(
                "DELETE FROM peer_guard WHERE sender IN (SELECT sender FROM peer_guard ORDER BY updated_at DESC,rowid DESC LIMIT -1 OFFSET 256)",
                [],
            )
            .map_err(sqlite_err)?;
        Ok(None)
    })
}
