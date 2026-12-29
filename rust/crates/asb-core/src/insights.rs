//! The rows of the Codex `threads` table as threads, and the subagent tree of all threads (`src/insights.mjs`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Map, Value};

use crate::classification::subagent_info;
use crate::js;
use crate::path;
use crate::platform_paths::strip_windows_verbatim_path;
use crate::reader::LoadError;
use crate::references::is_uuid;
use crate::sqlite::Row;
use crate::thread::{Thread, Threads};

/// The titles of the Codex session index by thread ID.
pub type SessionTitles = HashMap<String, String>;

/// `coerceNumber(value)`: a number, or 0.
fn finite_or_zero(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

fn number(row: &Row, column: &str) -> f64 {
    finite_or_zero(row.get(column).map_or(0.0, js::number_of))
}

/// `String(row[column] || '')`
fn text(row: &Row, column: &str) -> String {
    row.get(column).filter(|value| js::truthy(value)).map(|value| js::string_of(value).into_owned()).unwrap_or_default()
}

/// A column that the baseline uses only when it is a text: `typeof value === 'string'`.
fn only_text(row: &Row, column: &str) -> String {
    row.get(column).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// `String(row[column] || other)`
fn text_or(row: &Row, column: &str, other: String) -> String {
    row.get(column).filter(|value| js::truthy(value)).map_or(other, |value| js::string_of(value).into_owned())
}

/// `JSON.parse(JSON.stringify(value))` of a column: a BLOB is a `Uint8Array` in the baseline, which JSON shows as an object with a key for each
/// byte.
pub fn column_json(value: &Value) -> Value {
    match value {
        Value::Array(bytes) => {
            let bytes = bytes.iter().enumerate().map(|(index, byte)| (index.to_string(), byte.clone()));
            Value::Object(bytes.collect::<Map<_, _>>())
        }
        value => value.clone(),
    }
}

/// The title of a row, which is no text when a damaged database has a number or a BLOB there. A thread that has no name of its own gets the
/// title of its entry in `titles`.
pub fn title_column(row: &Row, titles: Option<&SessionTitles>) -> Value {
    let index_title = titles.and_then(|titles| titles.get(&text(row, "id"))).map(|title| title.as_str().into());
    let column = |name: &str| row.get(name).cloned();
    let titles = [column("name"), index_title, column("thread_name"), column("title")];
    titles.into_iter().flatten().find(js::truthy).unwrap_or_else(|| "".into())
}

/// A column in seconds or milliseconds.
fn unix_ms(row: &Row, column: &str) -> f64 {
    let value = number(row, column);
    if value <= 0.0 {
        0.0
    } else if value > 1_000_000_000_000.0 {
        value
    } else {
        value * 1000.0
    }
}

/// The thread of a row, with its title from `title_column`. A row that makes the baseline throw is an error.
pub fn normalize_thread(row: &Row, titles: Option<&SessionTitles>) -> Result<Thread, LoadError> {
    if row.get("cwd").is_some_and(|cwd| js::truthy(cwd) && !cwd.is_string()) {
        return Err(LoadError::new("cwd.startsWith is not a function"));
    }
    let has = |column: &str| !row.get(column).is_none_or(Value::is_null);
    let time = |ms_column: &str, column: &str| unix_ms(row, if has(ms_column) { ms_column } else { column });
    let id = text(row, "id");
    let cwd = strip_windows_verbatim_path(&text(row, "cwd"));
    let source = text(row, "source");
    let is_codex_cli = ["cli", "terminal", "tui"].contains(&&*source.to_lowercase());
    let subagent = subagent_info(row).map_err(|error| LoadError::new(error.to_string()))?;
    let active_goal = text(row, "goal_status").to_lowercase() == "active";
    let updated_at_ms = time("updated_at_ms", "updated_at");
    let goal_updated_at_ms = unix_ms(row, "goal_updated_at_ms");
    let goal_activity_at_ms = if goal_updated_at_ms == 0.0 { updated_at_ms } else { goal_updated_at_ms };
    let can_open = is_uuid(&id);
    Ok(Thread {
        external_id: id.clone(),
        provider: if is_codex_cli { "codex-cli" } else { "codex" }.into(),
        provider_label: if is_codex_cli { "Codex CLI" } else { "Codex" }.into(),
        title: js::string_of(&title_column(row, titles)).into_owned(),
        project_name: if cwd.is_empty() { "未知项目".into() } else { path::basename(&cwd).to_owned() },
        cwd,
        source,
        model: only_text(row, "model"),
        reasoning_effort: only_text(row, "reasoning_effort"),
        tokens_used: number(row, "tokens_used"),
        thread_source: text(row, "thread_source"),
        originator: text(row, "originator"),
        creator_account_id: text(row, "creator_account_id"),
        creator_user_id: text(row, "creator_user_id"),
        archived: number(row, "archived") != 0.0,
        created_at_ms: time("created_at_ms", "created_at"),
        updated_at_ms,
        rollout_path: only_text(row, "rollout_path"),
        git_branch: text(row, "git_branch"),
        app_deep_link: if can_open { format!("codex://threads/{id}") } else { String::new() },
        can_open,
        id,
        is_subagent: subagent.is_subagent,
        parent_thread_id: subagent.parent_thread_id,
        subagent_depth: subagent.depth,
        agent_nickname: text_or(row, "agent_nickname", subagent.agent_nickname),
        agent_role: text_or(row, "agent_role", subagent.agent_role),
        active_goal,
        agent_running: active_goal,
        agent_started_at_ms: if active_goal { unix_ms(row, "goal_created_at_ms") } else { 0.0 },
        agent_activity_at_ms: active_goal.then_some(goal_activity_at_ms),
        ..Thread::default()
    })
}

pub fn enrich_threads<'a>(
    rows: impl IntoIterator<Item = &'a Row>,
    titles: Option<&SessionTitles>,
) -> Result<Vec<Thread>, LoadError> {
    rows.into_iter().map(|row| normalize_thread(row, titles)).collect()
}

/// The subagent tree of a list of threads, with the threads as indexes of this list.
pub struct ThreadTree<'a> {
    ids: Vec<&'a str>,
    by_id: HashMap<&'a str, usize>,
    children_by_parent: HashMap<&'a str, Vec<usize>>,
    descendants_by_id: HashMap<&'a str, Rc<[usize]>>,
}

/// One thread on the path of the walk.
struct Visit<'a> {
    id: &'a str,
    next_child: usize,
    descendants: Vec<usize>,
    seen: HashSet<&'a str>,
}

impl<'a> Visit<'a> {
    fn new(id: &'a str) -> Self {
        Self { id, next_child: 0, descendants: Vec::new(), seen: HashSet::new() }
    }

    fn add(&mut self, ids: &[&'a str], thread: usize) {
        if self.seen.insert(ids[thread]) {
            self.descendants.push(thread);
        }
    }
}

impl<'a> ThreadTree<'a> {
    pub fn new(threads: impl IntoIterator<Item = &'a Thread>) -> Self {
        let mut tree = Self {
            ids: Vec::new(),
            by_id: HashMap::new(),
            children_by_parent: HashMap::new(),
            descendants_by_id: HashMap::new(),
        };
        for (index, thread) in threads.into_iter().enumerate() {
            tree.ids.push(&thread.id);
            tree.by_id.insert(&thread.id, index);
            if thread.is_subagent && !thread.parent_thread_id.is_empty() {
                tree.children_by_parent.entry(&thread.parent_thread_id).or_default().push(index);
            }
        }
        tree
    }

    /// The last thread with this ID.
    pub fn by_id(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).copied()
    }

    pub fn children_of(&self, id: &str) -> &[usize] {
        self.children_by_parent.get(id).map_or(&[], Vec::as_slice)
    }

    /// The threads below a thread: each child, then the threads below it. A thread that is its own ancestor ends the walk, and the results of
    /// the threads on such a loop depend on the order of the calls, as in the baseline.
    pub fn descendants_of(&mut self, id: &str) -> Rc<[usize]> {
        if let Some(known) = self.descendants_by_id.get(id) {
            return known.clone();
        }
        // The key of the map lives as long as the threads.
        let Some((&id, _)) = self.children_by_parent.get_key_value(id) else { return Rc::default() };
        // The path is a list and not a recursion, so a deep tree cannot use up the stack.
        let mut path = vec![Visit::new(id)];
        let mut visiting = HashSet::from([id]);
        loop {
            let visit = path.last_mut().expect("the loop ends with the first visit");
            if let Some(&child) = self.children_by_parent[visit.id].get(visit.next_child) {
                visit.next_child += 1;
                visit.add(&self.ids, child);
                let child_id = self.ids[child];
                if let Some(known) = self.descendants_by_id.get(child_id) {
                    known.iter().for_each(|&thread| visit.add(&self.ids, thread));
                } else if self.children_by_parent.contains_key(child_id) && visiting.insert(child_id) {
                    path.push(Visit::new(child_id));
                }
                continue;
            }
            let Some(done) = path.pop() else { return Rc::default() };
            visiting.remove(done.id);
            let descendants: Rc<[usize]> = done.descendants.into();
            self.descendants_by_id.insert(done.id, descendants.clone());
            let Some(parent) = path.last_mut() else { return descendants };
            descendants.iter().for_each(|&thread| parent.add(&self.ids, thread));
        }
    }

    /// The ID of the thread at the top of the tree. A parent that is not in the list still gives its ID.
    fn host_id_of(&self, threads: &'a [Thread], thread: &'a Thread) -> &'a str {
        let mut current = thread;
        let mut seen = HashSet::new();
        while current.is_subagent && !current.parent_thread_id.is_empty() && seen.insert(&*current.id) {
            let Some(parent) = self.by_id(&current.parent_thread_id) else { return &current.parent_thread_id };
            current = &threads[parent];
        }
        [&current.id, &thread.parent_thread_id].into_iter().find(|id| !id.is_empty()).unwrap_or(&thread.id)
    }
}

/// The fields of the subagent tree of one thread.
struct Relationships {
    parent: Option<[String; 3]>,
    child_thread_ids: Vec<String>,
    descendant_thread_ids: Vec<String>,
    subagent_count: u32,
    host_thread_id: String,
    group_updated_at_ms: f64,
}

/// Copies of the threads, the newest one first, with the fields of the subagent tree.
pub fn normalize_dashboard_threads(threads: &Threads) -> Vec<Thread> {
    let mut threads: Vec<Thread> = threads.iter().map(|thread| Thread::clone(thread)).collect();
    threads.sort_by(|a, b| {
        // Not `total_cmp`, for which -0 and 0 differ.
        let [a, b] = [a, b].map(|thread| finite_or_zero(thread.updated_at_ms));
        b.partial_cmp(&a).expect("both numbers are finite")
    });
    let relationships = relationships_of(&threads);
    for (thread, relationships) in threads.iter_mut().zip(relationships) {
        let [title, project_name, provider_label] = relationships.parent.unwrap_or_default();
        thread.parent_thread_title = title;
        thread.parent_thread_project_name = project_name;
        thread.parent_thread_provider_label = provider_label;
        thread.child_thread_ids = relationships.child_thread_ids;
        thread.descendant_thread_ids = relationships.descendant_thread_ids;
        thread.subagent_count = relationships.subagent_count;
        thread.host_thread_id = relationships.host_thread_id;
        thread.group_updated_at_ms = relationships.group_updated_at_ms;
    }
    threads
}

fn relationships_of(threads: &[Thread]) -> Vec<Relationships> {
    let mut tree = ThreadTree::new(threads);
    let ids = |indexes: &[usize]| indexes.iter().map(|&index| threads[index].id.clone()).collect();
    threads
        .iter()
        .map(|thread| {
            let descendants = tree.descendants_of(&thread.id);
            let parent = Some(&*thread.parent_thread_id).filter(|id| !id.is_empty()).and_then(|id| tree.by_id(id));
            let members = || descendants.iter().map(|&index| &threads[index]).chain([thread]);
            let embedded: u32 = members().map(|member| member.embedded_subagent_count).sum();
            Relationships {
                parent: parent.map(|index| {
                    let parent = &threads[index];
                    [parent.title.clone(), parent.project_name.clone(), parent.provider_label.clone()]
                }),
                child_thread_ids: ids(tree.children_of(&thread.id)),
                descendant_thread_ids: ids(&descendants),
                subagent_count: descendants.len() as u32 + embedded,
                host_thread_id: tree.host_id_of(threads, thread).to_owned(),
                group_updated_at_ms: members()
                    .flat_map(|member| [member.updated_at_ms, member.embedded_subagent_updated_at_ms])
                    .map(finite_or_zero)
                    .fold(f64::NEG_INFINITY, f64::max),
            }
        })
        .collect()
}
