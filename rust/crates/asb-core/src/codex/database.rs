//! The state files of Codex: the thread database, the session index, and the global state of the app (`src/codex-data.mjs`).

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use regex::Regex;
use serde_json::Value;

use super::native_read::{GlobalState, parse_codex_global_state};
use crate::data_cache::{SourceCache, StatSignature, path_signature};
use crate::folder::read_dir_sorted;
use crate::insights::SessionTitles;
use crate::js;
use crate::path;
use crate::reader::LoadError;
use crate::runtime_text::read_text;
use crate::sqlite::{Row, with_sqlite_database};

/// The most threads of one source, and the most kept entries of a source in a cache (`DEFAULT_THREAD_LIMIT`).
pub const THREAD_LIMIT: usize = 5000;
/// A stored title can hold a whole prompt. A row shows 300 characters (`TITLE_LIMIT`); one more shows that the title was cut.
const TITLE_READ_CHARS: usize = 301;
/// The index and state files that one source keeps.
const METADATA_LIMIT: usize = 32;

const THREAD_COLUMNS: [&str; 24] = [
    "rollout_path",
    "created_at",
    "updated_at",
    "created_at_ms",
    "updated_at_ms",
    "source",
    "model_provider",
    "cwd",
    "title",
    "tokens_used",
    "archived",
    "git_sha",
    "git_branch",
    "git_origin_url",
    "agent_nickname",
    "agent_role",
    "model",
    "reasoning_effort",
    "name",
    "thread_source",
    "originator",
    "agent_path",
    "creator_account_id",
    "creator_user_id",
];

/// Each column of `thread_goals` with its name in the row.
const GOAL_COLUMNS: [(&str, &str); 7] = [
    ("goal_id", "goal_id"),
    ("status", "goal_status"),
    ("token_budget", "goal_token_budget"),
    ("tokens_used", "goal_tokens_used"),
    ("time_used_seconds", "goal_time_used_seconds"),
    ("created_at_ms", "goal_created_at_ms"),
    ("updated_at_ms", "goal_updated_at_ms"),
];

/// The newest `state_<number>.sqlite` of a Codex home, or `state_5.sqlite` when it has none.
pub fn discover_codex_state_database(codex_dir: &str) -> String {
    static STATE_FILE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^state_([0-9]+)\.sqlite$").expect("a constant pattern"));
    let number = |name: &str| STATE_FILE.captures(name).map(|parts| js::parse_number(&parts[1]));
    let mut newest: Option<(f64, String)> = None;
    for name in read_dir_sorted(codex_dir).unwrap_or_default() {
        if let Some(number) = number(&name)
            && newest.as_ref().is_none_or(|(best, _)| number > *best)
        {
            newest = Some((number, name));
        }
    }
    path::join(&[codex_dir, newest.as_ref().map_or("state_5.sqlite", |(_, name)| name)])
}

/// A column that a Codex migration dropped reads as null, so the scan survives the change.
fn threads_sql(limit: usize, include_goals: bool, columns: &HashSet<&str>) -> String {
    let thread_columns = THREAD_COLUMNS.map(|name| match name {
        name if !columns.contains(name) => format!("null as {name}"),
        "title" => format!("substr(threads.title, 1, {TITLE_READ_CHARS}) as title"),
        name => format!("threads.{name} as {name}"),
    });
    let goal_columns = GOAL_COLUMNS
        .map(|(column, name)| if include_goals { format!("tg.{column} as {name}") } else { format!("null as {name}") });
    let goal_join = if include_goals { "left join thread_goals tg on tg.thread_id = threads.id" } else { "" };
    format!(
        "select threads.id as id, {}, {}
    from threads {goal_join}
    order by updated_at_ms desc, updated_at desc
    limit {limit};",
        thread_columns.join(", "),
        goal_columns.join(", "),
    )
}

/// The rows of one database open, which serves the pragma, the select, and the fallback select.
fn query_threads(
    mut query: impl FnMut(&str) -> rusqlite::Result<Vec<Row>>,
    limit: usize,
) -> rusqlite::Result<Vec<Row>> {
    let info = query("pragma table_info(threads);")?;
    let columns = info.iter().filter_map(|row| row.get("name")?.as_str()).collect();
    // Codex can drop or change thread_goals; read the threads without goals, and report only that error.
    query(&threads_sql(limit, true, &columns)).or_else(|_| query(&threads_sql(limit, false, &columns)))
}

/// The state of the database and its WAL file: `dev`, `ino`, `size`, and `mtimeMs`.
type DatabaseSignature = [Option<[f64; 4]>; 2];

/// `None` while a file changed in the last second: a later write in the same timestamp can keep the same size and time (the racy index case).
fn database_signature(database_path: &str) -> io::Result<Option<DatabaseSignature>> {
    let files = [Some(path_signature(database_path)?), path_signature(format!("{database_path}-wal")).ok()];
    let now_ms = js::now_ms() as f64;
    let stable = files.iter().flatten().all(|file| now_ms - file.mtime_ms > 1000.0);
    Ok(stable.then(|| files.map(|file| file.map(|file| [file.dev, file.ino, file.size, file.mtime_ms]))))
}

struct KeptRows {
    signature: Option<DatabaseSignature>,
    limit: usize,
    rows: Arc<Vec<Row>>,
}

struct Metadata<T> {
    cache: Mutex<SourceCache<(StatSignature, Arc<T>)>>,
}

impl<T> Default for Metadata<T> {
    fn default() -> Self {
        Self { cache: Mutex::new(SourceCache::new(METADATA_LIMIT)) }
    }
}

impl<T> Metadata<T> {
    /// The parsed file, which is parsed again only when its signature changed.
    fn read(&self, file_path: &str, scope: &str, parse: impl FnOnce(&str) -> Option<T>) -> io::Result<Arc<T>> {
        let signature = path_signature(file_path)?;
        if let Some((kept, value)) = lock(&self.cache).get(file_path, scope, None)
            && kept == signature
        {
            return Ok(value);
        }
        let value = parse(&read_text(file_path)?).ok_or(io::ErrorKind::InvalidData)?;
        let value = Arc::new(value);
        lock(&self.cache).remember(file_path, (signature, value.clone()), scope, None);
        Ok(value)
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The kept reads of the state files. Each read compares the file signature first, so a result that comes after an `invalidate` is never used
/// for a changed file. The same `Arc` means an unchanged file.
#[derive(Default)]
pub struct StateFiles {
    /// The last thread query of each state database.
    rows: Mutex<HashMap<String, KeptRows>>,
    session_index: Metadata<SessionTitles>,
    global_state: Metadata<GlobalState>,
}

impl StateFiles {
    /// The rows of the thread table, the newest ones when there are more than `limit` (1 to 5000).
    pub fn read_thread_rows(&self, database_path: &str, limit: usize) -> Result<Arc<Vec<Row>>, LoadError> {
        let limit = limit.clamp(1, THREAD_LIMIT);
        // The stat comes before the queries, so a write during the queries changes the next signature.
        let signature = database_signature(database_path)?;
        if let Some(kept) = lock(&self.rows).get(database_path)
            && signature.is_some()
            && kept.signature == signature
            && kept.limit == limit
        {
            return Ok(kept.rows.clone());
        }
        let rows = with_sqlite_database(database_path, |database| query_threads(|sql| database.query(sql), limit))?;
        let rows = Arc::new(rows);
        lock(&self.rows).insert(database_path.to_owned(), KeptRows { signature, limit, rows: rows.clone() });
        Ok(rows)
    }

    /// A home with no session index has no titles in it. Another read error stops the load.
    pub fn read_session_index(&self, file_path: &str, scope: &str) -> io::Result<Arc<SessionTitles>> {
        match self.session_index.read(file_path, scope, |text| Some(parse_session_index(text))) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Arc::default()),
            result => result,
        }
    }

    /// A state file that is missing or cannot be read counts as empty.
    pub fn read_global_state(&self, file_path: &str, scope: &str) -> Arc<GlobalState> {
        self.global_state.read(file_path, scope, |text| parse_codex_global_state(text).ok()).unwrap_or_default()
    }

    /// Drops the kept read of one file, or of all.
    pub fn invalidate(&self, file_path: Option<&str>) {
        match file_path {
            Some(file_path) => {
                lock(&self.session_index.cache).delete(file_path);
                lock(&self.global_state.cache).delete(file_path);
                lock(&self.rows).remove(file_path.strip_suffix("-wal").unwrap_or(file_path));
            }
            None => {
                lock(&self.session_index.cache).clear();
                lock(&self.global_state.cache).clear();
                lock(&self.rows).clear();
            }
        }
    }

    /// The kept thread queries have no scope: they stay until an `invalidate`.
    pub fn retain_scopes(&self, scopes: &[String]) {
        lock(&self.session_index.cache).retain_scopes(scopes.iter().cloned());
        lock(&self.global_state.cache).retain_scopes(scopes.iter().cloned());
    }
}

/// The titles of `session_index.jsonl`; the last line of a thread wins.
pub fn parse_session_index(jsonl_text: &str) -> SessionTitles {
    jsonl_text.split('\n').filter_map(|line| title_of(&js::parse(line).ok()?)).collect()
}

fn title_of(record: &Value) -> Option<(String, String)> {
    let id = record.get("id").filter(|id| js::truthy(id))?;
    let title = record.get("thread_name")?.as_str().filter(|title| !js::trim(title).is_empty())?;
    Some((js::try_string_of(id).ok()?.into_owned(), title.to_owned()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rows(names: &[&str]) -> Vec<Row> {
        names.iter().map(|name| Row(json!({ "name": name }).as_object().unwrap().clone())).collect()
    }

    /// Without a goals table the select fails, and the fallback runs on the same open.
    #[test]
    fn one_database_open_serves_the_thread_pragma_select_and_fallback_select() {
        let mut statements = Vec::new();
        let result = query_threads(
            |sql| {
                statements.push(sql.to_owned());
                match statements.len() {
                    1 => Ok(rows(&["id", "title"])),
                    2 => Err(rusqlite::Error::InvalidQuery),
                    _ => Ok(rows(&["thread"])),
                }
            },
            7,
        );
        assert_eq!(result.unwrap(), rows(&["thread"]));
        assert_eq!(statements.len(), 3);
        assert_eq!(statements[0], "pragma table_info(threads);");
        assert!(statements[1].contains("left join thread_goals tg on tg.thread_id = threads.id"));
        assert!(statements[1].contains("tg.status as goal_status"));
        assert!(!statements[2].contains("thread_goals"));
        for select in &statements[1..] {
            assert!(select.contains("substr(threads.title, 1, 301) as title, null as tokens_used"));
            assert!(select.ends_with("limit 7;"));
        }
    }
}
