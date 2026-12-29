//! The folders that the engine watches for a change of the sessions, and the events that count (`switchboardWatchPaths` and `sourceWatchPaths`).

use std::sync::Arc;

use asb_core::claude::desktop::{default_claude_projects_dir, registry_folder};
use asb_core::claude::remote::RemoteReader;
use asb_core::path;
use asb_core::pi::pi_records_dir;
use asb_core::platform::{Env, Platform};
use asb_core::references::is_token;
use asb_core::sources::AppSource;

/// Which events of a folder count. An event without a name always counts.
#[derive(Clone)]
enum Rule {
    /// The name of the event.
    Name(fn(&str) -> bool),
    /// The file name, or a `rename` of a name with no extension: a folder came or went.
    FileOrFolder(fn(&str) -> bool),
    /// This file only.
    File(String),
    /// The cache of the Claude app: the reader knows its files.
    ClaudeCache(Arc<RemoteReader>),
}

/// A folder to watch.
#[derive(Clone)]
pub struct WatchSpec {
    pub path: String,
    /// The provider whose sessions can change, `claude` for Claude Code. `None`: the settings of the sources.
    pub source: Option<&'static str>,
    /// Every folder below counts too.
    pub recursive: bool,
    /// The folder can be missing: that is no failure of the watch.
    pub optional: bool,
    rule: Rule,
}

impl WatchSpec {
    fn new(path: String, source: &'static str, rule: Rule) -> Self {
        Self { path, source: Some(source), recursive: false, optional: false, rule }
    }

    fn recursive(self) -> Self {
        Self { recursive: true, ..self }
    }

    fn optional(self) -> Self {
        Self { optional: true, ..self }
    }

    /// The event can change a session. `filename` is the path below the folder, or empty when the system gave none; `is_rename` is the event
    /// `rename`: a file came or went.
    pub fn accepts(&self, filename: &str, is_rename: bool) -> bool {
        if filename.is_empty() {
            return true;
        }
        match &self.rule {
            Rule::Name(matches) => matches(filename),
            Rule::FileOrFolder(matches) => {
                let name = path::basename(filename);
                matches(name) || (is_rename && path::extname(name).is_empty())
            }
            Rule::File(name) => filename == name,
            Rule::ClaudeCache(reader) => reader.is_cache_event(&self.path, filename, is_rename),
        }
    }
}

/// `^<prefix>.*<suffix>$`: the dot of JavaScript matches no line end.
fn is_between(name: &str, prefix: &str, suffix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
        .is_some_and(|rest| !rest.contains(['\n', '\r', '\u{2028}', '\u{2029}']))
}

/// The name without the end of a WAL file of SQLite.
fn main_file(name: &str) -> &str {
    name.strip_suffix("-wal").unwrap_or(name)
}

fn is_codex_state(name: &str) -> bool {
    let is_database = || {
        let version = main_file(name).strip_prefix("state_").and_then(|rest| rest.strip_suffix(".sqlite"));
        version.is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
    };
    matches!(name, "session_index.jsonl" | ".codex-global-state.json" | "sessions") || is_database()
}

/// `^[1-9][0-9]*\.json$`
fn is_process_record(name: &str) -> bool {
    name.strip_suffix(".json")
        .is_some_and(|pid| !pid.is_empty() && !pid.starts_with('0') && pid.bytes().all(|byte| byte.is_ascii_digit()))
}

/// `^[0-9a-f-]{36}\.(?:json|title)$` in any case of ASCII.
fn is_agy_record(name: &str) -> bool {
    let is_id = |id: &str| id.len() == 36 && id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
    let is_kind = |kind: &str| ["json", "title"].iter().any(|known| kind.eq_ignore_ascii_case(known));
    name.split_once('.').is_some_and(|(id, kind)| is_id(id) && is_kind(kind))
}

/// What the paths depend on besides the sources.
pub struct WatchOptions<'a> {
    /// `sources.json`; empty for none.
    pub config_path: &'a str,
    pub home: &'a str,
    pub env: &'a Env,
    pub platform: Platform,
    pub remote: &'a Arc<RemoteReader>,
}

fn paths_of(source: &AppSource, options: &WatchOptions) -> Vec<WatchSpec> {
    let data_dir = source.data_dir();
    let below = |parts: &[&str]| path::join(&[&[&*data_dir], parts].concat());
    match &*source.provider() {
        "codex" => vec![
            WatchSpec::new(data_dir.clone(), "codex", Rule::Name(is_codex_state)),
            WatchSpec::new(
                below(&["sessions"]),
                "codex",
                Rule::FileOrFolder(|name| is_between(name, "rollout-", ".jsonl")),
            )
            .recursive(),
            WatchSpec::new(
                below(&["plugin-state", "asb-bridge"]),
                "codex",
                Rule::FileOrFolder(|name| main_file(name).ends_with(".sqlite")),
            )
            .recursive()
            .optional(),
        ],
        "opencode" => {
            vec![WatchSpec::new(data_dir, "opencode", Rule::Name(|name| main_file(name) == "opencode.db")).optional()]
        }
        "antigravity" => vec![WatchSpec::new(data_dir, "antigravity", Rule::Name(is_agy_record)).optional()],
        "pi" => {
            let is_live_record = |name: &str| name.strip_suffix(".json").is_some_and(is_token);
            let records_dir = pi_records_dir(options.env, options.home, options.platform);
            vec![
                WatchSpec::new(data_dir, "pi", Rule::FileOrFolder(|name| name.ends_with(".jsonl")))
                    .recursive()
                    .optional(),
                WatchSpec::new(records_dir, "pi", Rule::Name(is_live_record)).optional(),
            ]
        }
        "mcode" => vec![
            WatchSpec::new(
                below(&["v2", "sqlite"]),
                "mcode",
                Rule::Name(|name| main_file(name) == "runtime-state.sqlite"),
            )
            .optional(),
        ],
        _ => {
            let projects_dir = Some(source.projects_dir())
                .filter(|folder| !folder.is_empty())
                .unwrap_or_else(|| default_claude_projects_dir(options.home));
            vec![
                // A PC with only Claude Code CLI has no Claude app folder.
                WatchSpec::new(
                    below(&["claude-code-sessions"]),
                    "claude",
                    Rule::FileOrFolder(|name| is_between(name, "local_", ".json")),
                )
                .recursive()
                .optional(),
                WatchSpec::new(below(&["Cache", "Cache_Data"]), "claude", Rule::ClaudeCache(options.remote.clone()))
                    .optional(),
                WatchSpec::new(below(&["logs"]), "claude", Rule::Name(|name| name == "main.log")).optional(),
                WatchSpec::new(projects_dir.clone(), "claude", Rule::FileOrFolder(|name| name.ends_with(".jsonl")))
                    .recursive(),
                WatchSpec::new(registry_folder(&projects_dir), "claude", Rule::FileOrFolder(is_process_record))
                    .optional(),
            ]
        }
    }
}

/// The folder of `sources.json`, and then the folders of the sources that are on, in the order of the sources.
pub fn source_watch_paths(sources: &[AppSource], options: &WatchOptions) -> Vec<WatchSpec> {
    let settings = (!options.config_path.is_empty()).then(|| WatchSpec {
        path: path::dirname(options.config_path).to_owned(),
        source: None,
        recursive: false,
        optional: true,
        rule: Rule::File(path::basename(options.config_path).to_owned()),
    });
    let of_sources = sources.iter().filter(|source| source.is_enabled()).flat_map(|source| paths_of(source, options));
    settings.into_iter().chain(of_sources).collect()
}
