//! The inbound limits that Claude Code documents for peer messages: a burst of 30 messages that gets one back each two seconds, and no equal message
//! within 30 s. https://code.claude.com/docs/en/cross-session-messaging#limitations

use asb_core::js;
use indexmap::IndexMap;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::platform::hex;

const BURST: f64 = 30.0;
const REFILL_MS: f64 = 2000.0;
const MAX_SENDERS: usize = 256;
const DUPLICATE_MS: f64 = 30_000.0;

/// The tokens since `updated_at`. As with `Math.max`, NaN stays NaN.
fn gained(updated_at: f64, now_ms: f64) -> f64 {
    let ms = now_ms - updated_at;
    if ms < 0.0 { 0.0 } else { ms / REFILL_MS }
}

/// As with `Math.min`, NaN stays NaN.
fn capped(tokens: f64) -> f64 {
    if tokens > BURST { BURST } else { tokens }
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
        self.senders.insert(key.to_owned(), (capped(tokens + gained(updated_at as f64, now_ms as f64)), now_ms));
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

/// The table of `PeerGuard`. A Bridge of 1.26.0 can have the same file open.
pub fn create_peer_guard(database: &Connection) -> rusqlite::Result<()> {
    database.execute_batch(
        "CREATE TABLE IF NOT EXISTS peer_guard (
      sender TEXT PRIMARY KEY, tokens REAL NOT NULL, updated_at INTEGER NOT NULL, body TEXT NOT NULL, body_at INTEGER NOT NULL
    )",
    )
}

/// `database.transaction(work)()` of Bun: a savepoint inside another transaction.
pub fn transaction<T, E: From<rusqlite::Error>>(
    database: &Connection,
    work: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let is_nested = !database.is_autocommit();
    database.execute_batch(if is_nested { "SAVEPOINT asb_bridge" } else { "BEGIN" })?;
    let result = work().and_then(|value| {
        database.execute_batch(if is_nested { "RELEASE asb_bridge" } else { "COMMIT" })?;
        Ok(value)
    });
    // SQLite ends the transaction itself after some errors.
    if result.is_err() && !database.is_autocommit() {
        database.execute_batch(if is_nested { "ROLLBACK TO asb_bridge; RELEASE asb_bridge" } else { "ROLLBACK" })?;
    }
    result
}

/// A cell as `bun:sqlite` gives it: each integer is a number, and a BLOB is a list of its bytes.
fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(value) => js::number(value as f64),
        ValueRef::Real(value) => js::number(value),
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into(),
        ValueRef::Blob(bytes) => bytes.into(),
    }
}

/// `cell + number` of JavaScript, as a number: a text or a BLOB joins the digits.
fn plus(cell: &Value, number: f64) -> f64 {
    if cell.is_string() || cell.is_array() {
        js::parse_number(&(js::string_of(cell).into_owned() + &js::number_text(number)))
    } else {
        js::number_of(cell) + number
    }
}

/// The reason to drop a message of `sender`, or `None` to take it. `own_token` is the hop token of this receiver.
pub fn admit(
    database: &Connection,
    sender: &str,
    text: &str,
    chain: &[String],
    own_token: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<Option<&'static str>> {
    if chain.len() > 28 {
        return Ok(Some("hop-runaway"));
    }
    if own_token.is_some_and(|own| !own.is_empty() && chain.iter().filter(|token| *token == own).count() >= 10) {
        return Ok(Some("hop-loop"));
    }
    transaction(database, || {
        let body = hex(Sha256::digest(text));
        let now = now_ms as f64;
        // A damaged file can have a cell of each type. The new row then repairs it.
        let previous = database
            .query_row("SELECT tokens,updated_at,body,body_at FROM peer_guard WHERE sender=?", [sender], |row| {
                Ok([cell(row.get_ref(0)?), cell(row.get_ref(1)?), cell(row.get_ref(2)?), cell(row.get_ref(3)?)])
            })
            .optional()?;
        let is_owner = asb_core::claude::registry::is_phone_name(sender);
        let is_duplicate =
            |[_, _, old, at]: &[Value; 4]| *old == *body.as_str() && now - js::number_of(at) < DUPLICATE_MS;
        if !is_owner && previous.as_ref().is_some_and(is_duplicate) {
            return Ok(Some("duplicate"));
        }
        let tokens = previous
            .map_or(BURST, |[tokens, updated_at, ..]| capped(plus(&tokens, gained(js::number_of(&updated_at), now))));
        if tokens < 1.0 {
            return Ok(Some("rate-limited"));
        }
        database.execute(
            "INSERT OR REPLACE INTO peer_guard VALUES (?,?,?,?,?)",
            params![sender, tokens - 1.0, now_ms, body, now_ms],
        )?;
        database.execute(
            "DELETE FROM peer_guard WHERE sender IN (SELECT sender FROM peer_guard ORDER BY updated_at DESC,rowid DESC LIMIT -1 OFFSET 256)",
            [],
        )?;
        Ok(None)
    })
}
