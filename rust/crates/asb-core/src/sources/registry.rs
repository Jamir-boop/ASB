//! The registry of the app sources, with `sources.json`.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::mem;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::json;

use super::checks::{Check, SourceError, checked_source, invalid, resolve, text_of};
use super::{
    AppSource, CLAUDE, FIXED_IDS, MAX_APP_SOURCES, PERSONAL, PROVIDERS, ProviderEntry, app_sources_revision,
    default_app_sources, default_source_color, key, number_app_sources, source_name, store_identity,
    validate_source_launcher,
};
use crate::codex::database::discover_codex_state_database;
use crate::data_cache::{StatSignature, path_signature};
use crate::folder::is_file;
use crate::js::{self, Lossless, Units};
use crate::path;
use crate::platform::{Env, Platform};
use crate::platform_paths::config_dir;
use crate::process::{error_code, random_uuid};
use crate::row::{Row, key as row_key};
use crate::runtime_text::{SystemCall as _, read_text, remove_file, uninterrupted};
use crate::safe_file::{TemporaryFile, create_private_dir};

const MAX_FILE_BYTES: f64 = 256.0 * 1024.0;
const UNREADABLE: &str = "ASB cannot read its profile settings. The last valid profiles are still in use.";
const NO_PERSONAL: &str = "ASB could not register ChatGPT Personal. Check its local launcher and ASB settings folder.";

/// Where a registry looks for its file and for the default sources.
#[derive(Clone, Debug)]
pub struct RegistryOptions {
    pub home: String,
    pub env: Env,
    pub platform: Platform,
    /// `sources.json`; empty for a registry with no file.
    pub config_path: String,
    /// The first read with no file looks for ChatGPT Personal and saves it. Without this, a read writes nothing.
    pub discover_personal: bool,
}

impl RegistryOptions {
    pub fn new(home: &str, env: &Env, platform: Platform) -> Self {
        Self {
            home: home.to_owned(),
            env: env.clone(),
            platform,
            config_path: path::join(&[&config_dir(env, platform, home), "sources.json"]),
            discover_personal: true,
        }
    }
}

struct State {
    sources: Vec<AppSource>,
    /// The file at the last read or save; `None` for no file.
    signature: Option<StatSignature>,
    is_initialized: bool,
    /// ASB could not use the file, so the next save keeps its bytes.
    is_bad: bool,
    warning: &'static str,
}

/// The sources of the board. A read, an update, and a removal can each wait for a file, so the engine calls them on a blocking thread. The checks of an
/// update can wait without end for a network folder that is gone: a read goes on with the last sources, as in the baseline.
pub struct AppSourceRegistry {
    home: String,
    config_path: String,
    fixed_sources: Vec<AppSource>,
    discover_personal: bool,
    /// Held for a whole update or removal (`write` of the baseline).
    saving: Mutex<()>,
    /// Held for the look at the file in a read (`readPromise` of the baseline).
    reading: Mutex<()>,
    /// Never held during a file call.
    state: Mutex<State>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AppSourceRegistry {
    pub fn new(options: &RegistryOptions) -> io::Result<Self> {
        let sources = default_app_sources(&options.home, &options.env, options.platform)?;
        let fixed_sources = sources.iter().filter(|source| FIXED_IDS.contains(&&*source.id())).cloned().collect();
        let state = State { sources, signature: None, is_initialized: false, is_bad: false, warning: "" };
        Ok(Self {
            home: options.home.clone(),
            config_path: options.config_path.clone(),
            fixed_sources,
            discover_personal: options.discover_personal,
            saving: Mutex::default(),
            reading: Mutex::default(),
            state: Mutex::new(state),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// `sources.json`; empty for none.
    pub fn config_path(&self) -> &str {
        &self.config_path
    }

    /// The problem of the last read, or empty.
    pub fn warning(&self) -> &'static str {
        self.state().warning
    }

    /// The current sources. A file that did not change is not read again.
    pub fn read(&self) -> Vec<AppSource> {
        self.refresh();
        self.state().sources.clone()
    }

    fn signature(&self) -> io::Result<StatSignature> {
        path_signature(&self.config_path)
    }

    fn refresh(&self) {
        let _reading = lock(&self.reading);
        let info = if self.config_path.is_empty() { None } else { self.signature().ok() };
        let is_first = {
            let mut state = self.state();
            if state.is_initialized && info == state.signature {
                return;
            }
            state.signature = info;
            !mem::replace(&mut state.is_initialized, true)
        };
        if let Some(info) = info {
            let stored = self.stored_sources(info);
            let is_bad = stored.is_none() && is_file(&self.config_path);
            let mut state = self.state();
            state.is_bad = is_bad;
            state.warning = if stored.is_some() { "" } else { UNREADABLE };
            if let Some(sources) = stored {
                state.sources = sources;
            }
        } else if is_first && self.discover_personal {
            self.add_personal();
        }
    }

    /// The sources of the file, or `None` when ASB cannot use it.
    fn stored_sources(&self, info: StatSignature) -> Option<Vec<AppSource>> {
        if info.size > MAX_FILE_BYTES {
            return None;
        }
        let value = js::read_lossless(&read_text(&self.config_path).ok()?).ok()?;
        let (Lossless::Object(fields), Some(Lossless::Array(stored))) = (&value, value.get("sources")) else {
            return None;
        };
        if value.get("version") != Some(&Lossless::Number(1.0))
            || fields.len() != 2
            || stored.len() > MAX_APP_SOURCES + FIXED_IDS.len()
        {
            return None;
        }
        let checked = stored.iter().map(|source| checked_source(source, Check::Stored));
        let mut sources = checked.collect::<Result<Vec<_>, _>>().ok()?;
        for id in ["codex", CLAUDE] {
            // Default profiles must stay registered.
            sources.iter().find(|source| source.id() == id).filter(|source| source.provider() == id)?;
        }
        for fixed in &self.fixed_sources {
            let id = fixed.id();
            match sources.iter_mut().find(|source| source.id() == id || source.provider() == id) {
                // The folder is fixed; a file from before the support of this app gets the default source.
                Some(kept) if kept.id() == id && kept.provider() == id => {
                    kept.set(key::DATA_DIR, fixed.units(key::DATA_DIR));
                    kept.set(key::LAUNCHER, json!(""));
                }
                Some(_) => return None,
                None => sources.push(fixed.clone()),
            }
        }
        for source in &mut sources {
            source.set(key::BUILTIN, json!(PROVIDERS.contains(&&*source.id())));
        }
        check_stores(&sources).ok()?;
        Some(sources)
    }

    /// The first read with no file: the store of ChatGPT Personal and its launcher make a source.
    fn add_personal(&self) {
        let data_dir = path::join(&[&self.home, ".codex-personal"]);
        let launcher = path::join(&[&self.home, ".local", "bin", "chatgpt-personal"]);
        if !is_file(&discover_codex_state_database(&data_dir))
            || uninterrupted(|| fs::symlink_metadata(&launcher)).is_err()
        {
            return;
        }
        let personal = AppSource::from_fields(&json!({
            "id": PERSONAL, "provider": "codex", "label": "ChatGPT Personal", "dataDir": data_dir, "launcher": launcher,
            "enabled": true, "builtin": false, "color": default_source_color(PERSONAL), "showMarker": true
        }));
        let mut sources = self.state().sources.clone();
        sources.push(personal);
        let added = validate_source_launcher(&Units::from(&*launcher), Platform::CURRENT)
            .and_then(|_| check_stores(&sources))
            .and_then(|()| self.save(sources));
        if added.is_err() {
            self.state().warning = NO_PERSONAL;
        }
    }

    /// Writes the file in one step. A failed write leaves the sources as they were.
    fn save(&self, sources: Vec<AppSource>) -> Result<(), SourceError> {
        if !self.config_path.is_empty() {
            create_private_dir(path::dirname(&self.config_path))?;
            let list = Lossless::Array(sources.iter().map(AppSource::to_json).collect());
            let entries = [("version", Lossless::Number(1.0)), ("sources", list)];
            let value = Lossless::Object(entries.into_iter().map(|(key, value)| (key.into(), value)).collect());
            let text = js::stringify_pretty_lossless(&value);
            let temporary = format!("{}.{}.tmp", self.config_path, random_uuid());
            let replaced = self.replace_file(&temporary, &text);
            // The `finally` of the baseline.
            remove_file(&temporary)?;
            replaced?;
            let signature = self.signature()?;
            self.state().signature = Some(signature);
        }
        let mut state = self.state();
        state.sources = sources;
        state.is_initialized = true;
        state.warning = "";
        Ok(())
    }

    fn replace_file(&self, temporary: &str, text: &str) -> io::Result<()> {
        let new = TemporaryFile::create(temporary, 0o600, |file| file.write_all(text.as_bytes()))?;
        let is_bad = self.state().is_bad;
        if is_bad {
            // Keep the bytes of a settings file that ASB could not use.
            let bad = format!("{}.bad", self.config_path);
            let renamed = uninterrupted(|| fs::rename(&self.config_path, &bad));
            if renamed.as_ref().is_err_and(|error| error_code(error) != "ENOENT") {
                return renamed.with_paths("rename", &self.config_path, &bad);
            }
        }
        self.state().is_bad = false;
        new.rename_to(&self.config_path)
    }

    /// Adds a source, or changes the one with the ID of `source`. Gives the new revision.
    pub fn update(&self, source: &Lossless, expected_revision: Option<&str>) -> Result<String, SourceError> {
        let _saving = lock(&self.saving);
        let sources = self.read();
        check_revision(&sources, expected_revision)?;
        let id = text_of(source.get(key::ID));
        let existing = id.and_then(|id| sources.iter().find(|item| item.units(key::ID) == *id));
        self.check_fixed(source, existing)?;
        let is_off = source.get(key::ENABLED) == Some(&Lossless::Bool(false));
        let check = Check::Request { check_launcher: !is_off || existing.is_none() };
        let next = self.completed(checked_source(source, check)?, existing)?;
        let (id, name) = (next.id(), source_name(&next.label(), &next.id()));
        let has_name = |item: &AppSource| source_name(&item.label(), &item.id()) == name || item.id() == name;
        // A read during the check of the launcher can have changed the list.
        let mut sources = self.state().sources.clone();
        if sources.iter().any(|item| item.id() != id && has_name(item)) {
            return Err(invalid(format!("Another profile already uses the name {name}. Choose another name.")));
        }
        if existing.is_none() {
            sources.push(next);
        } else if let Some(item) = sources.iter_mut().find(|item| item.id() == id) {
            *item = next;
        }
        check_stores(&sources)?;
        let revision = app_sources_revision(&sources);
        self.save(sources)?;
        Ok(revision)
    }

    /// The rules of a source with a fixed folder.
    fn check_fixed(&self, source: &Lossless, existing: Option<&AppSource>) -> Result<(), SourceError> {
        let provider = text_of(source.get(key::PROVIDER)).map(Units::to_string_lossy);
        let existing_id = existing.map(AppSource::id);
        let is_named = |item: &&AppSource| provider == Some(item.provider()) || existing_id == Some(item.id());
        let Some(fixed) = self.fixed_sources.iter().find(is_named) else { return Ok(()) };
        let label = fixed.label();
        let Some(existing) = existing.filter(|existing| existing.id() == fixed.id()) else {
            // The provider matched, because the ID did not.
            return Err(invalid(format!("Only the default {label} profile is supported.")));
        };
        let has_same_folder = match text_of(source.get(key::DATA_DIR)) {
            Some(data_dir) => resolve(data_dir)? == existing.units(key::DATA_DIR),
            None => false,
        };
        if !has_same_folder {
            return Err(invalid(format!("The {label} data folder cannot change.")));
        }
        if text_of(source.get(key::LAUNCHER)).is_none_or(|launcher| !launcher.is_empty()) {
            return Err(invalid(format!("The {label} profile takes no launcher.")));
        }
        Ok(())
    }

    /// A checked source of a request with the fields that it does not have. An edit that does not know a setting keeps it.
    fn completed(&self, mut next: AppSource, existing: Option<&AppSource>) -> Result<AppSource, SourceError> {
        if next.has(key::ID) && existing.is_none() {
            return Err(invalid("This profile is not registered."));
        }
        let provider = next.provider();
        if existing.is_some_and(|existing| existing.is_builtin() && existing.provider() != provider) {
            return Err(invalid("The app of a default profile cannot change."));
        }
        if existing.is_none() {
            let app = if provider == "codex" { "codex" } else { "claude" };
            next.set(key::ID, json!(format!("{app}-{}", random_uuid())));
        }
        let kept = |key: &str| existing.and_then(|existing| existing.get(key)).cloned();
        next.set(key::BUILTIN, json!(existing.is_some_and(AppSource::is_builtin)));
        if !next.has(key::COLOR) {
            let color = kept(key::COLOR).unwrap_or_else(|| json!(default_source_color(&next.id())).into());
            next.set(key::COLOR, color);
        }
        if !next.has(key::SHOW_MARKER) {
            next.set(key::SHOW_MARKER, kept(key::SHOW_MARKER).unwrap_or(Lossless::Bool(true)));
        }
        if !next.is_builtin() && next.launcher().is_empty() && (existing.is_none() || next.is_enabled()) {
            return Err(invalid("Additional app profiles need their own installed app launcher."));
        }
        if provider == CLAUDE {
            if !next.has(key::PROJECTS_DIR) {
                let default = || json!(path::join(&[&self.home, ".claude", "projects"])).into();
                next.set(key::PROJECTS_DIR, kept(key::PROJECTS_DIR).unwrap_or_else(default));
            }
            if let (false, Some(remote_claude)) = (next.has(key::REMOTE_CLAUDE), kept(key::REMOTE_CLAUDE)) {
                next.set(key::REMOTE_CLAUDE, remote_claude);
            }
        }
        Ok(next)
    }

    /// Removes an added source. Gives the new revision.
    pub fn remove(&self, id: &str, expected_revision: Option<&str>) -> Result<String, SourceError> {
        let _saving = lock(&self.saving);
        let mut sources = self.read();
        check_revision(&sources, expected_revision)?;
        let Some(source) = sources.iter().find(|item| item.id() == id) else {
            return Err(invalid("This profile is not registered."));
        };
        if source.is_builtin() {
            return Err(invalid("Default profiles cannot be removed."));
        }
        sources.retain(|item| item.id() != id);
        let revision = app_sources_revision(&sources);
        self.save(sources)?;
        Ok(revision)
    }

    /// The reply of `GET /api/sources`, with the states and the rows of the board.
    pub fn report(&self, providers: &[ProviderEntry], rows: &[Row]) -> Lossless {
        let sources = number_app_sources(&self.read());
        let warning = self.warning();
        let source_of = |row: &Row| match row.text(row_key::SOURCE_ID) {
            "" => row.text(row_key::PROVIDER).to_owned(),
            id => id.to_owned(),
        };
        let row_sources: Vec<String> = rows.iter().map(source_of).collect();
        let reported = |source: &AppSource| {
            let id = source.id();
            let provider = providers.iter().find(|provider| provider.id == id);
            let status = match provider {
                _ if !source.is_enabled() => "disabled",
                Some(provider) => provider.status,
                None => "missing",
            };
            let message = provider.map_or("", |provider| &*provider.message);
            let mut reported = source.clone();
            reported.set("name", json!(source_name(&source.label(), &id)));
            reported.set("sessionCount", json!(row_sources.iter().filter(|row| **row == id).count()));
            reported.set("status", json!(status));
            reported.set("message", json!(if message.is_empty() { warning } else { message }));
            reported.into()
        };
        let entries = [
            ("revision", json!(app_sources_revision(&sources)).into()),
            ("sources", Lossless::Array(sources.iter().map(reported).collect())),
            ("maxSources", json!(MAX_APP_SOURCES + self.fixed_sources.len()).into()),
        ];
        Lossless::Object(entries.into_iter().map(|(key, value)| (key.into(), value)).collect())
    }
}

fn check_revision(sources: &[AppSource], expected_revision: Option<&str>) -> Result<(), SourceError> {
    match expected_revision {
        Some(expected) if expected != app_sources_revision(sources) => Err(SourceError::Changed),
        _ => Ok(()),
    }
}

/// The limit of the profiles, and no store or ID twice.
fn check_stores(sources: &[AppSource]) -> Result<(), SourceError> {
    let ids: Vec<String> = sources.iter().map(AppSource::id).collect();
    if ids.iter().filter(|id| !FIXED_IDS.contains(&&***id)).count() > MAX_APP_SOURCES {
        return Err(invalid(format!("ASB supports up to {MAX_APP_SOURCES} profiles.")));
    }
    let identities = sources.iter().map(|source| store_identity(&source.provider(), &source.units(key::DATA_DIR)));
    if identities.collect::<io::Result<HashSet<_>>>()?.len() != sources.len() {
        return Err(invalid("This session store is already registered."));
    }
    if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err(invalid("Duplicate profile ID."));
    }
    Ok(())
}
