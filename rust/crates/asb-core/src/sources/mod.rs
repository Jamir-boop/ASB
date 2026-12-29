//! The app sources, which the user sees as profiles (`src/app-sources.mjs`): the default ones, their checks, and what the engine makes of them.
//! `AppSourceRegistry` reads and writes `sources.json`.

mod checks;
mod registry;

use std::fs;
use std::io;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub use checks::{SourceError, validate_source_launcher};
pub use registry::{AppSourceRegistry, RegistryOptions};

use crate::claude::desktop::{default_claude_app_dir, default_claude_projects_dir};
use crate::codex::database::discover_codex_state_database;
use crate::data_cache::path_signature;
use crate::folder::{is_file, read_dir_sorted};
use crate::js::{self, Lossless, Units};
use crate::mcode::live::mcode_data_dir;
use crate::path;
use crate::pi::pi_sessions_dir;
use crate::platform::{Env, Platform, env_text};
use crate::platform_paths::{records_dir, strip_windows_verbatim_path};
use crate::reader::{LoadError, ReaderSource};
use crate::runtime_text::uninterrupted;

/// The limit of the profiles that a user can have; the fixed app sources (`FIXED_IDS`) are always present and do not count.
pub const MAX_APP_SOURCES: usize = 8;
/// The providers, and also the IDs of the default sources.
const PROVIDERS: [&str; 6] = ["codex", "claude-desktop-code", "opencode", "antigravity", "pi", "mcode"];
/// The default sources with a fixed folder and no launcher, added in memory to a settings file that lacks them.
const FIXED_IDS: [&str; 4] = ["opencode", "antigravity", "pi", "mcode"];
/// The settings of a source in the order of the revision.
const SOURCE_FIELDS: [&str; 10] = [
    key::ID,
    key::PROVIDER,
    key::LABEL,
    key::DATA_DIR,
    key::LAUNCHER,
    key::ENABLED,
    key::PROJECTS_DIR,
    key::REMOTE_CLAUDE,
    key::COLOR,
    key::SHOW_MARKER,
];
const SOURCE_COLORS: [&str; 4] = ["#8296b4", "#b28f80", "#a28caa", "#899e91"];
const CLAUDE: &str = "claude-desktop-code";
const PERSONAL: &str = "codex-personal";

mod key {
    pub const ID: &str = "id";
    pub const PROVIDER: &str = "provider";
    pub const LABEL: &str = "label";
    pub const DATA_DIR: &str = "dataDir";
    pub const LAUNCHER: &str = "launcher";
    pub const ENABLED: &str = "enabled";
    pub const PROJECTS_DIR: &str = "projectsDir";
    pub const REMOTE_CLAUDE: &str = "remoteClaude";
    pub const COLOR: &str = "color";
    pub const SHOW_MARKER: &str = "showMarker";
    pub const BUILTIN: &str = "builtin";
    pub const SOURCE_NUMBER: &str = "sourceNumber";
    pub const SOURCE_COUNT: &str = "sourceCount";
}

/// A source with the keys in the order of its file or request, because `sources.json`, `GET /api/sources`, and the kept loads have this order. A
/// text of a file made by hand can have a lone surrogate, which the next save writes again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppSource {
    fields: IndexMap<Units, Lossless>,
}

impl AppSource {
    /// A source with these fields and no check.
    pub fn from_fields(fields: &Value) -> Self {
        match Lossless::from(fields.clone()) {
            Lossless::Object(fields) => Self { fields },
            _ => Self::default(),
        }
    }

    fn get(&self, key: &str) -> Option<&Lossless> {
        self.fields.get(&Units::from(key))
    }

    /// The text of a field; empty when it is absent.
    pub fn units(&self, key: &str) -> Units {
        match self.get(key) {
            Some(Lossless::String(text)) => text.clone(),
            _ => Units::from(""),
        }
    }

    fn text(&self, key: &str) -> String {
        match self.get(key) {
            Some(Lossless::String(text)) => text.to_string_lossy(),
            _ => String::new(),
        }
    }

    fn flag(&self, key: &str) -> bool {
        self.get(key) == Some(&Lossless::Bool(true))
    }

    /// A new field goes to the end, and an old one keeps its place, as in JavaScript.
    fn set(&mut self, key: &str, value: impl Into<Lossless>) {
        self.fields.insert(Units::from(key), value.into());
    }

    fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn id(&self) -> String {
        self.text(key::ID)
    }

    /// `codex`, `claude-desktop-code`, `opencode`, `antigravity`, `pi`, or `mcode`.
    pub fn provider(&self) -> String {
        self.text(key::PROVIDER)
    }

    pub fn label(&self) -> String {
        self.text(key::LABEL)
    }

    pub fn data_dir(&self) -> String {
        self.text(key::DATA_DIR)
    }

    /// The program of an added profile; empty for none.
    pub fn launcher(&self) -> String {
        self.text(key::LAUNCHER)
    }

    /// The transcript folder of a Claude source; empty when it has none.
    pub fn projects_dir(&self) -> String {
        self.text(key::PROJECTS_DIR)
    }

    /// `auto`, `bridge`, `native`, or empty.
    pub fn remote_claude(&self) -> String {
        self.text(key::REMOTE_CLAUDE)
    }

    pub fn color(&self) -> String {
        self.text(key::COLOR)
    }

    pub fn is_enabled(&self) -> bool {
        self.flag(key::ENABLED)
    }

    pub fn is_builtin(&self) -> bool {
        self.flag(key::BUILTIN)
    }

    pub fn shows_marker(&self) -> bool {
        self.flag(key::SHOW_MARKER)
    }

    /// The place of the source among the ones of its provider, from 1, after `number_app_sources`.
    pub fn source_number(&self) -> u32 {
        self.count(key::SOURCE_NUMBER)
    }

    /// The number of the sources of its provider, after `number_app_sources`.
    pub fn source_count(&self) -> u32 {
        self.count(key::SOURCE_COUNT)
    }

    fn count(&self, key: &str) -> u32 {
        if let Some(Lossless::Number(count)) = self.get(key) { *count as u32 } else { 0 }
    }

    pub fn to_json(&self) -> Lossless {
        Lossless::Object(self.fields.clone())
    }

    /// The source for a session reader, after `number_app_sources`: a kept load of a reader ends when the color, the label, or the number of its
    /// source changes. A Claude source with no transcript folder has the one of `home`.
    pub fn reader_source(&self, home: &str) -> ReaderSource {
        let (id, settings, data_dir) = (self.id(), js::stringify_lossless(&self.to_json()), self.data_dir());
        if self.provider() != CLAUDE {
            return ReaderSource { id, settings, cache_scope: data_dir.clone(), data_dir, projects_dir: String::new() };
        }
        let projects_dir = match self.projects_dir() {
            folder if folder.is_empty() => default_claude_projects_dir(home),
            // The readers compare it with resolved paths.
            folder => path::resolve_here(&folder).unwrap_or(folder),
        };
        ReaderSource { id, settings, cache_scope: format!("{data_dir}\0{projects_dir}"), data_dir, projects_dir }
    }
}

impl From<AppSource> for Lossless {
    fn from(source: AppSource) -> Self {
        Self::Object(source.fields)
    }
}

/// The state of a source, or of ASB itself, in the `providers` list of the board.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProviderEntry {
    pub id: String,
    pub label: String,
    /// `ready`, `warning`, `error`, `missing`, or `disabled`.
    pub status: &'static str,
    /// Absent for a warning of ASB itself, as the color.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub message: String,
}

fn default_source_color(id: &str) -> &'static str {
    match id {
        "codex" => SOURCE_COLORS[0],
        PERSONAL => SOURCE_COLORS[1],
        CLAUDE => SOURCE_COLORS[2],
        "opencode" => SOURCE_COLORS[3],
        "antigravity" => "#ae9c78",
        "pi" => "#c678dd",
        "mcode" => "#e0705a",
        id => SOURCE_COLORS[usize::from(Sha256::digest(id)[0]) % SOURCE_COLORS.len()],
    }
}

/// The sources with no `sources.json`. The built-in Codex and Claude sources follow an absolute `CODEX_HOME` and `CLAUDE_CONFIG_DIR`. A saved
/// `sources.json` keeps its own folders. Only a relative folder of Pi or MiniMax Code in a process folder that is gone is an error.
pub fn default_app_sources(home: &str, env: &Env, platform: Platform) -> io::Result<Vec<AppSource>> {
    let env_or = |name: &str, default: &str| match env_text(env, name) {
        folder if path::is_absolute(folder) => path::resolve_here(folder),
        _ => Ok(path::join(&[home, default])),
    };
    let app_dir = default_claude_app_dir(
        platform,
        home,
        env,
        |folder| uninterrupted(|| fs::exists(folder)).unwrap_or(false),
        |folder| read_dir_sorted(folder),
    );
    let projects_dir = path::join(&[&env_or("CLAUDE_CONFIG_DIR", ".claude")?, "projects"]);
    let data_home = match env_text(env, "XDG_DATA_HOME") {
        "" => path::join(&[home, ".local", "share"]),
        folder => folder.to_owned(),
    };
    let sources = [
        ("codex", "Codex", env_or("CODEX_HOME", ".codex")?),
        (CLAUDE, "Claude Desktop Code", app_dir),
        ("opencode", "OpenCode", path::join(&[&data_home, "opencode"])),
        // The records of the ASB agy hook (scripts/asb-agy-hook.mjs).
        ("antigravity", "Antigravity CLI", records_dir("agy", env, home, platform)),
        ("pi", "Pi", pi_sessions_dir(env, home)?),
        ("mcode", "MiniMax Code", mcode_data_dir(env, home)?),
    ];
    let source_of = |(id, label, data_dir): (&str, &str, String)| {
        let mut source =
            AppSource::from_fields(&json!({ "id": id, "provider": id, "label": label, "dataDir": data_dir }));
        if id == CLAUDE {
            source.set(key::PROJECTS_DIR, json!(projects_dir));
        }
        source.set(key::LAUNCHER, json!(""));
        source.set(key::ENABLED, json!(true));
        source.set(key::BUILTIN, json!(true));
        source.set(key::COLOR, json!(default_source_color(id)));
        source.set(key::SHOW_MARKER, json!(true));
        source
    };
    Ok(sources.into_iter().map(source_of).collect())
}

/// The sources with a color, a marker flag, and their number and count among the ones of their provider.
pub fn number_app_sources(sources: &[AppSource]) -> Vec<AppSource> {
    let providers: Vec<Option<&Lossless>> = sources.iter().map(|source| source.get(key::PROVIDER)).collect();
    let count_in =
        |providers: &[Option<&Lossless>], provider| providers.iter().filter(|item| **item == provider).count();
    let numbered = |(index, source): (usize, &AppSource)| {
        let mut numbered = source.clone();
        let color = match source.has(key::COLOR) {
            true => source.color().to_ascii_lowercase(),
            false => default_source_color(&source.id()).to_owned(),
        };
        numbered.set(key::COLOR, json!(color));
        if !source.has(key::SHOW_MARKER) {
            numbered.set(key::SHOW_MARKER, json!(true));
        }
        numbered.set(key::SOURCE_NUMBER, json!(count_in(&providers[..=index], providers[index])));
        numbered.set(key::SOURCE_COUNT, json!(count_in(&providers, providers[index])));
        numbered
    };
    sources.iter().enumerate().map(numbered).collect()
}

/// The hash of the settings of the sources: a save with another one than the client saw is refused.
pub fn app_sources_revision(sources: &[AppSource]) -> String {
    let settings_of = |source: &AppSource| {
        let fields = SOURCE_FIELDS.iter().filter_map(|key| Some((Units::from(*key), source.get(key)?.clone())));
        Lossless::Object(fields.collect())
    };
    let settings = Lossless::Array(number_app_sources(sources).iter().map(settings_of).collect());
    let digest = Sha256::digest(js::stringify_lossless(&settings));
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The name of a source for a command and a short reference, from its label: `a-z`, `0-9`, and single hyphens, else its ID.
pub fn source_name(label: &str, id: &str) -> String {
    let label = label.to_lowercase();
    let words: Vec<&str> =
        label.split(|char: char| !matches!(char, 'a'..='z' | '0'..='9')).filter(|word| !word.is_empty()).collect();
    let mut name = words.join("-");
    name.truncate(80);
    let name = name.trim_end_matches('-');
    if name.is_empty() { id.to_owned() } else { name.to_owned() }
}

/// What tells if two sources read the same store.
pub fn store_identity(provider: &str, data_dir: &Units) -> io::Result<Units> {
    // A folder that is not there keeps its lone surrogates: two of them are two stores.
    let mut root = checks::resolve(data_dir)?;
    if let Ok(real) = uninterrupted(|| fs::canonicalize(root.to_string_lossy())) {
        root = Units::from(&*strip_windows_verbatim_path(&real.to_string_lossy()));
    }
    // Resolve the actual database too, so linked copies of one Codex store cannot be added twice.
    if provider == "codex" {
        let database = discover_codex_state_database(&root.to_string_lossy());
        if is_file(&database)
            && let Ok(info) = path_signature(&database)
        {
            let file = format!("codex:{}:{}", js::number_text(info.dev), js::number_text(info.ino));
            return Ok(Units::from(&*file));
        }
    }
    let mut identity = Units::from(&*format!("{provider}:")).as_slice().to_vec();
    identity.extend(root.as_slice());
    Ok(Units::from(identity))
}

/// The check of the folder of a source before its load. A folder that is not there shows the source as missing.
pub fn check_source_folder(data_dir: &str) -> Result<(), LoadError> {
    match uninterrupted(|| fs::metadata(data_dir))?.is_dir() {
        true => Ok(()),
        false => Err(LoadError::new("The source path is not a directory.")),
    }
}
