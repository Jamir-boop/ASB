//! Daily usage backups: the export document of every machine (`UsageService::export_all`) in a folder, one file per
//! local day, and only the newest files of this machine are kept. Other files in the folder are never touched.

use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{self, Write as _};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use asb_core::data_cache::path_signature;
use asb_core::folder::{is_folder, read_dir_entries};
use asb_core::js;
use asb_core::names::valid_name;
use asb_core::path::{posix, win32};
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::config_dir;
use asb_core::process::{error_code, random_hex};
use asb_core::program::log_error;
use asb_core::runtime_text::{SystemCall as _, read_text, remove_file};
use asb_core::safe_file::{TemporaryFile, write_private_file, write_private_json};
use asb_core::usage::ledger::{ExportDocument, exact_members, is_machine_id};
use asb_core::usage::report::TimeZone;
use serde_json::{Value, json};
use tokio::task::spawn_local;

use super::{Clock, LocalFuture, Shared, Timer, blocking};
use crate::HttpError;
use crate::tasks::run_from_now;

/// Five minutes after the first ledger read (`LEDGER_FIRST_MS`), so machines that restart together (an update) answer with their usage.
pub const BACKUP_FIRST_MS: i64 = 15 * 60 * 1000;
pub const BACKUP_CHECK_MS: i64 = 15 * 60 * 1000;
const SETTINGS_VERSION: i64 = 1;
const MAX_FILES: usize = 100;
const FAILED: &str = "ASB cannot make the usage backup.";

fn join(platform: Platform, parts: &[&str]) -> String {
    if platform.is_windows() { win32::join(parts) } else { posix::join(parts) }
}

pub fn usage_backup_path(env: &Env, platform: Platform, home: &str) -> String {
    join(platform, &[&config_dir(env, platform, home), "usage", "usage-backup.json"])
}

#[derive(Clone, Debug, PartialEq)]
struct Settings {
    is_enabled: bool,
    /// `HH:MM`
    time: String,
    keep: usize,
    /// Empty for the default folder, or an absolute path.
    folder: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self { is_enabled: true, time: "03:00".into(), keep: 5, folder: String::new() }
    }
}

/// `/^([01]\d|2[0-3]):[0-5]\d$/`
fn is_time(text: &str) -> bool {
    match text.as_bytes() {
        [hour, unit, b':', minute, second] => {
            let is_hour = matches!((hour, unit), (b'0' | b'1', b'0'..=b'9') | (b'2', b'0'..=b'3'));
            is_hour && matches!(minute, b'0'..=b'5') && second.is_ascii_digit()
        }
        _ => false,
    }
}

impl Settings {
    fn from_members([enabled, time, keep, folder]: [&Value; 4]) -> Option<Self> {
        let is_folder =
            |folder: &&str| js::utf16_len(folder) <= 1024 && !folder.bytes().any(|byte| byte < 0x20 || byte == 0x7f);
        Some(Self {
            is_enabled: enabled.as_bool()?,
            time: time.as_str().filter(|time| is_time(time))?.to_owned(),
            keep: keep.as_f64().filter(|keep| (1.0..=30.0).contains(keep) && keep.fract() == 0.0)? as usize,
            folder: folder.as_str().filter(is_folder)?.to_owned(),
        })
    }

    fn from_file(value: &Value, platform: Platform) -> Option<Self> {
        let [version, members @ ..] = exact_members(value, ["version", "enabled", "time", "keep", "folder"])?;
        let settings = Self::from_members(members)?;
        let has_folder = settings.folder.is_empty() || is_absolute(platform, &settings.folder);
        (has_folder && version.as_f64() == Some(SETTINGS_VERSION as f64)).then_some(settings)
    }

    fn to_file(&self) -> Value {
        json!({
            "version": SETTINGS_VERSION,
            "enabled": self.is_enabled,
            "time": self.time,
            "keep": self.keep,
            "folder": self.folder,
        })
    }
}

fn is_absolute(platform: Platform, folder: &str) -> bool {
    if platform.is_windows() { win32::is_absolute(folder) } else { posix::is_absolute(folder) }
}

fn reason(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::PermissionDenied => "no permission".into(),
        io::ErrorKind::StorageFull => "the disk is full".into(),
        io::ErrorKind::ReadOnlyFilesystem => "the disk is read-only".into(),
        _ => match error_code(error).as_str() {
            "" => "an error".into(),
            code => format!("error {code}"),
        },
    }
}

struct BackupFile {
    name: String,
    /// `YYYY-MM-DD`
    date: String,
}

/// The date in `asb-usage-<machine name>-<id8>-<date>.json`.
fn date_of<'a>(name: &'a str, id8: &str) -> Option<&'a str> {
    let (rest, date) =
        name.strip_prefix("asb-usage-")?.strip_suffix(".json")?.split_at_checked(name.len().checked_sub(25)?)?;
    let is_date = date.len() == 10
        && date
            .bytes()
            .enumerate()
            .all(|(at, byte)| if at == 4 || at == 7 { byte == b'-' } else { byte.is_ascii_digit() });
    let machine_name = rest.strip_suffix('-')?.strip_suffix(id8)?.strip_suffix('-')?;
    (is_date && valid_name(machine_name)).then_some(date)
}

/// The backup files of this machine, newest first: regular files only, any machine name, so a renamed machine still finds its old files.
fn machine_files(folder: &str, id8: &str) -> Vec<BackupFile> {
    if id8.len() != 8 || !id8.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return Vec::new();
    }
    let entries = read_dir_entries(folder).unwrap_or_default().into_iter().filter(|entry| entry.file_type.is_file());
    let mut files: Vec<_> = entries
        .filter_map(|entry| {
            let date = date_of(&entry.name, id8)?.to_owned();
            Some(BackupFile { name: entry.name, date })
        })
        .collect();
    files.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.name.cmp(&b.name)));
    files
}

/// The place of a backup, and what stays there.
struct Target {
    folder: String,
    is_custom: bool,
    name: String,
    file: String,
    id8: String,
    keep: usize,
    platform: Platform,
}

impl Target {
    fn write(&self, document: &ExportDocument) -> io::Result<()> {
        let text = document.to_text();
        if !self.is_custom {
            return write_private_file(&self.file, self.platform, |handle| handle.write_all(text.as_bytes()));
        }
        // A custom folder is the user's: it is never made and its mode stays.
        let temporary = format!("{}.{}.tmp", self.file, random_hex(6));
        let new = TemporaryFile::create_with_handle(&temporary, 0o600, |handle| {
            handle.write_all(text.as_bytes())?;
            handle.sync_all().with_call("fsync")
        });
        let result = new.and_then(|new| new.rename_to(&self.file));
        remove_file(&temporary)?;
        result
    }

    /// Writes the backup and then deletes the old ones. Returns the names of the files that it cannot delete.
    fn save(&self, document: &ExportDocument) -> Result<Vec<String>, HttpError> {
        self.write(document).map_err(|error| {
            HttpError::new(500, format!("ASB cannot write the backup to {}: {}.", self.folder, reason(&error)))
        })?;
        // Only after a good write; the new file is never in the list.
        let old = machine_files(&self.folder, &self.id8).into_iter().filter(|file| file.name != self.name);
        let is_left = |file: &BackupFile| remove_file(join(self.platform, &[&self.folder, &file.name])).is_err();
        Ok(old.skip(self.keep - 1).filter(is_left).map(|file| file.name).collect())
    }
}

pub struct BackupOptions {
    pub settings_file: String,
    pub export_all: Rc<dyn Fn() -> LocalFuture<Result<ExportDocument, HttpError>>>,
    pub machine_id: Rc<dyn Fn() -> String>,
    pub platform: Platform,
    pub now: Clock,
    /// `None`: the time zone of the system.
    pub time_zone: Option<TimeZone>,
    pub log: Rc<dyn Fn(&str)>,
}

impl BackupOptions {
    pub fn new(
        settings_file: String,
        platform: Platform,
        machine_id: Rc<dyn Fn() -> String>,
        export_all: Rc<dyn Fn() -> LocalFuture<Result<ExportDocument, HttpError>>>,
    ) -> Self {
        let (now, log) = (Arc::new(js::now_ms), Rc::new(log_error));
        Self { settings_file, export_all, machine_id, platform, now, time_zone: None, log }
    }
}

/// The `made` part of the reply of `run_now`.
type Made = Result<Value, HttpError>;

#[derive(Default)]
struct State {
    settings: Option<Settings>,
    settings_load: Option<Shared<Settings>>,
    known_id: String,
    running: Option<Shared<Made>>,
    writing: Option<Shared<Result<(), HttpError>>>,
    last_error: Option<(i64, String)>,
    last_logged: Option<String>,
    delete_logged: HashSet<String>,
    timer: Option<Timer>,
    is_started: bool,
    is_stopped: bool,
}

#[derive(Clone)]
pub struct UsageBackup(Rc<Inner>);

struct Inner {
    options: BackupOptions,
    default_path: String,
    state: RefCell<State>,
}

impl UsageBackup {
    pub fn new(options: BackupOptions) -> Self {
        let dirname = if options.platform.is_windows() { win32::dirname } else { posix::dirname };
        let default_path = join(options.platform, &[dirname(&options.settings_file), "backups"]);
        Self(Rc::new(Inner { options, default_path, state: RefCell::default() }))
    }

    pub async fn start(&self) {
        let this = &self.0;
        if std::mem::replace(&mut this.state.borrow_mut().is_started, true) {
            return;
        }
        this.load_settings().await;
        if !this.state.borrow().is_stopped {
            this.schedule(BACKUP_FIRST_MS);
        }
    }

    /// Waits only for a write and rotation that already started.
    pub async fn stop(&self) {
        let writing = {
            let mut state = self.0.state.borrow_mut();
            state.is_stopped = true;
            state.timer = None;
            state.writing.clone()
        };
        if let Some(writing) = writing {
            writing.wait().await;
        }
    }

    pub async fn status(&self) -> Value {
        let this = &self.0;
        let settings = this.load_settings().await;
        let folder = this.folder_of(&settings);
        let (id8, platform) = (this.id8(), this.options.platform);
        let read_files = {
            let folder = folder.clone();
            move || {
                let all = machine_files(&folder, &id8);
                let dates: Vec<_> = all.iter().map(|file| file.date.clone()).collect();
                let shown = all.into_iter().take(MAX_FILES).filter_map(|BackupFile { name, date }| {
                    let info = path_signature(join(platform, &[&folder, &name])).ok()?;
                    let (bytes, modified_at_ms) = (js::number(info.size), js::number(info.mtime_ms.floor()));
                    Some(json!({ "name": name, "date": date, "bytes": bytes, "modifiedAtMs": modified_at_ms }))
                });
                (shown.collect::<Vec<_>>(), dates)
            }
        };
        let (files, dates) = blocking(read_files).await.unwrap_or_default();
        let now_ms = this.now();
        let days = i64::from(dates.contains(&this.local_date(now_ms)));
        let state = this.state.borrow();
        json!({
            "enabled": settings.is_enabled,
            "time": settings.time,
            "keep": settings.keep,
            "folder": settings.folder,
            "path": folder,
            "defaultPath": this.default_path,
            "nextAtMs": settings.is_enabled.then(|| this.backup_time(now_ms, &settings.time, days)),
            "running": state.running.is_some(),
            "files": files,
            "lastError": state.last_error.as_ref().map(|(at_ms, message)| json!({ "atMs": at_ms, "message": message })),
        })
    }

    pub async fn save_settings(&self, body: &Value) -> Result<Value, HttpError> {
        let this = &self.0;
        let platform = this.options.platform;
        let members = exact_members(body, ["enabled", "time", "keep", "folder"]);
        let next = members.and_then(Settings::from_members);
        let mut next = next.ok_or_else(|| HttpError::new(400, "Invalid backup settings."))?;
        if !next.folder.is_empty() {
            if !is_absolute(platform, &next.folder) {
                return Err(HttpError::new(400, "Use a full folder path."));
            }
            let normalize = if platform.is_windows() { win32::normalize } else { posix::normalize };
            next.folder = normalize(&next.folder);
            let folder = next.folder.clone();
            if blocking(move || is_folder(&folder)).await != Some(true) {
                return Err(HttpError::new(400, "This folder does not exist."));
            }
        }
        // A load still running must not replace the new settings.
        this.load_settings().await;
        let (file, value) = (this.options.settings_file.clone(), next.to_file());
        let written = blocking(move || write_private_json(&file, &value, platform).map_err(|error| error.to_string()));
        let written = written.await.unwrap_or_else(|| Err(String::new()));
        written.map_err(|message| HttpError::new(500, message))?;
        let must_schedule = {
            let mut state = this.state.borrow_mut();
            state.settings = Some(next);
            state.is_started && !state.is_stopped
        };
        if must_schedule {
            this.schedule_next();
        }
        Ok(self.status().await)
    }

    /// A backup now, also when the daily backup is off. The caller shows a failure, so nothing is logged.
    pub async fn run_now(&self) -> Result<Value, HttpError> {
        let made = self.0.run().await?;
        let mut status = self.status().await;
        status["made"] = made;
        Ok(status)
    }

    /// Makes the backup of today when it is due and there is none.
    pub async fn check(&self) {
        Rc::clone(&self.0).check().await;
    }
}

impl Inner {
    fn now(&self) -> i64 {
        (self.options.now)()
    }

    fn folder_of(&self, settings: &Settings) -> String {
        if settings.folder.is_empty() { self.default_path.clone() } else { settings.folder.clone() }
    }

    fn id8(&self) -> String {
        let known_id = self.state.borrow().known_id.clone();
        let id = if known_id.is_empty() { (self.options.machine_id)() } else { known_id };
        id.get(..8).unwrap_or_default().to_owned()
    }

    fn local_fields(&self, at_ms: i64) -> js::LocalFields {
        let fields = match &self.options.time_zone {
            Some(zone) => js::local_fields_in(zone, at_ms),
            None => js::local_fields(at_ms),
        };
        fields.expect("a time of the clock")
    }

    fn local_date(&self, at_ms: i64) -> String {
        let js::LocalFields { year, month, day, .. } = self.local_fields(at_ms);
        format!("{year}-{:02}-{day:02}", month + 1)
    }

    /// The backup time of the local day of `now_ms`, plus days.
    fn backup_time(&self, now_ms: i64, time: &str, days: i64) -> i64 {
        let js::LocalFields { year, month, day, .. } = self.local_fields(now_ms);
        let part = |text: Option<&str>| text.and_then(|text| text.parse().ok()).unwrap_or(0);
        let (hours, minutes) = (part(time.get(..2)), part(time.get(3..)));
        match &self.options.time_zone {
            Some(zone) => js::local_ms_in(zone, year, month, day + days, hours, minutes, 0, 0),
            None => js::local_ms(year, month, day + days, hours, minutes, 0, 0),
        }
    }

    /// A missing file gives the defaults; a bad one too, with one log line, and it stays until the next save replaces it.
    async fn load_settings(self: &Rc<Self>) -> Settings {
        if let Some(settings) = &self.state.borrow().settings {
            return settings.clone();
        }
        let running = self.state.borrow().settings_load.clone();
        let load = running.unwrap_or_else(|| {
            // The read starts at the call, and can end in it.
            let load = Shared::spawn(run_from_now(Rc::clone(self).read_settings()));
            self.state.borrow_mut().settings_load = Some(load.clone());
            load
        });
        load.wait().await.unwrap_or_default()
    }

    async fn read_settings(self: Rc<Self>) -> Settings {
        let (file, platform) = (self.options.settings_file.clone(), self.options.platform);
        let read = move || match read_text(&file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(Settings::default()),
            text => Settings::from_file(&js::parse(&text.ok()?).ok()?, platform),
        };
        let loaded = blocking(read).await.flatten().unwrap_or_else(|| {
            (self.options.log)("ASB cannot read its usage backup settings. It uses the defaults.");
            Settings::default()
        });
        self.state.borrow_mut().settings.get_or_insert(loaded).clone()
    }

    async fn backup(self: &Rc<Self>, settings: Settings, start_ms: i64) -> Made {
        let folder = self.folder_of(&settings);
        let is_custom = !settings.folder.is_empty();
        if is_custom {
            let folder = folder.clone();
            if blocking(move || is_folder(&folder)).await != Some(true) {
                return Err(HttpError::new(500, format!("The backup folder does not exist: {}.", settings.folder)));
            }
        }
        let document = (self.options.export_all)().await.map_err(|error| {
            if error.status_code == 409 { HttpError::new(409, error.message) } else { HttpError::new(500, FAILED) }
        })?;
        let platform = self.options.platform;
        let (made, writing) = {
            let mut state = self.state.borrow_mut();
            // A stop during the export: nothing is written.
            if state.is_stopped {
                return Ok(Value::Null);
            }
            let first = document.machines.first();
            let first = first.filter(|first| is_machine_id(&first.machine_id) && valid_name(&first.name));
            let first = first.ok_or_else(|| HttpError::new(500, FAILED))?;
            state.known_id.clone_from(&first.machine_id);
            let id8 = first.machine_id[..8].to_owned();
            let name = format!("asb-usage-{}-{id8}-{}.json", first.name, self.local_date(start_ms));
            let file = join(platform, &[&folder, &name]);
            let target = Target { folder, is_custom, name, file, id8, keep: settings.keep, platform };
            let hours: usize = document.machines.iter().map(|machine| machine.records.len()).sum();
            let made = json!({ "name": target.name, "path": target.file, "machines": document.machines.len(), "hours": hours });
            let writing = Shared::spawn(Rc::clone(self).write(target, document));
            state.writing = Some(writing.clone());
            (made, writing)
        };
        let written = writing.wait().await.unwrap_or_else(|| Err(HttpError::new(500, FAILED)));
        self.state.borrow_mut().writing = None;
        written.map(|()| made)
    }

    /// The write and the rotation with its log lines: a stop waits for all of it.
    async fn write(self: Rc<Self>, target: Target, document: ExportDocument) -> Result<(), HttpError> {
        let saved = blocking(move || target.save(&document)).await;
        for name in saved.unwrap_or_else(|| Err(HttpError::new(500, FAILED)))? {
            if self.state.borrow_mut().delete_logged.insert(name.clone()) {
                (self.options.log)(&format!("ASB cannot delete an old usage backup: {name}."));
            }
        }
        Ok(())
    }

    /// One backup at a time: a second caller joins the running one.
    async fn run(self: &Rc<Self>) -> Made {
        let running = {
            let mut state = self.state.borrow_mut();
            let start_ms = self.now();
            let start = || Shared::spawn(Rc::clone(self).run_one(start_ms));
            state.running.get_or_insert_with(start).clone()
        };
        running.wait().await.unwrap_or_else(|| Err(HttpError::new(500, FAILED)))
    }

    async fn run_one(self: Rc<Self>, start_ms: i64) -> Made {
        let settings = self.load_settings().await;
        let made = self.backup(settings, start_ms).await;
        let now_ms = self.now();
        let mut state = self.state.borrow_mut();
        match &made {
            Ok(Value::Null) => {}
            Ok(_) => (state.last_error, state.last_logged) = (None, None),
            Err(error) => state.last_error = Some((now_ms, error.message.clone())),
        }
        state.running = None;
        made
    }

    fn schedule(self: &Rc<Self>, delay_ms: i64) {
        let this = Rc::downgrade(self);
        let check = move || {
            if let Some(this) = this.upgrade() {
                spawn_local(this.check());
            }
        };
        let timer = Timer::new(Duration::from_millis(delay_ms.unsigned_abs()), check);
        self.state.borrow_mut().timer = Some(timer);
    }

    /// At most `BACKUP_CHECK_MS`, and exactly at today's backup time when it comes sooner.
    fn schedule_next(self: &Rc<Self>) {
        let settings = self.state.borrow().settings.clone().unwrap_or_default();
        let now_ms = self.now();
        let until_ms = self.backup_time(now_ms, &settings.time, 0) - now_ms;
        self.schedule(if until_ms > 0 { until_ms.min(BACKUP_CHECK_MS) } else { BACKUP_CHECK_MS });
    }

    async fn check(self: Rc<Self>) {
        self.state.borrow_mut().timer = None;
        if self.state.borrow().is_stopped {
            return;
        }
        if self.is_due().await
            && let Err(error) = self.run().await
        {
            // A failed scheduled backup logs only a new message.
            let mut state = self.state.borrow_mut();
            if state.last_logged.as_ref() != Some(&error.message) {
                (self.options.log)(&error.message);
                state.last_logged = Some(error.message);
            }
        }
        let must_schedule = {
            let state = self.state.borrow();
            state.is_started && !state.is_stopped
        };
        if must_schedule {
            self.schedule_next();
        }
    }

    async fn is_due(self: &Rc<Self>) -> bool {
        let settings = self.load_settings().await;
        let now_ms = self.now();
        if !settings.is_enabled || now_ms < self.backup_time(now_ms, &settings.time, 0) {
            return false;
        }
        let (today, folder, id8) = (self.local_date(now_ms), self.folder_of(&settings), self.id8());
        let has_today = blocking(move || machine_files(&folder, &id8).iter().any(|file| file.date == today)).await;
        has_today != Some(true) && !self.state.borrow().is_stopped
    }
}
