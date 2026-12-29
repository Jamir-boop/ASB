//! The Claude reader against `fixtures/claude.json`, which `fixtures/make-claude.mjs` made with the baseline.

use std::cell::RefCell;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use asb_core::claude::desktop::{ClaudeReader, DesktopLoad, default_claude_app_dir};
use asb_core::claude::envelope::{is_phone_peer, parse_cross_session_envelope};
use asb_core::claude::group::RootSignals;
use asb_core::claude::index::pick_claude_session;
use asb_core::claude::positions::{ClaudeLifecyclePositions, ClaudeTailPositions};
use asb_core::claude::registry::{ClaudeRegistry, RegistryIo};
use asb_core::claude::rows::{claude_desktop_code_deep_link, normalize_claude_desktop_code_session};
use asb_core::claude::signals::Signals;
use asb_core::js;
use asb_core::platform::Platform::{self, Linux, MacOs, Windows};
use asb_core::positions_api::PositionSection;
use asb_core::process::process_start;
use asb_core::reader::{FileChange, FileScan, Loaded, ReaderSource, WatchState};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use regex::Regex;
use serde_json::{Map, Value, json};
use tempfile::TempDir;

use super::fixture::{NOW, Saved, local_time, set_file_time};
use super::view;
use crate::support::{at, env};

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/claude.json");
    let file = std::env::var("ASB_CLAUDE_VALUES").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

/// Runs `check` for each row of a table, and fails with every row whose result differs.
fn each(table: &str, check: impl Fn(&[Value]) -> Vec<(Value, Value)>) {
    let rows = VALUES[table].as_array().unwrap();
    assert!(rows.len() > 5, "{table}");
    let short = |value: &Value| js::utf16_slice(&value.to_string(), 0, Some(3000)).into_owned();
    let failures: Vec<String> = rows
        .iter()
        .enumerate()
        .flat_map(|(index, row)| {
            let results = check(row.as_array().unwrap());
            results
                .into_iter()
                .filter(|(got, wanted)| got != wanted)
                .map(move |(got, wanted)| (index, row, got, wanted))
        })
        .map(|(index, row, got, wanted)| {
            format!("{index}: {}\n  got    {}\n  wanted {}", short(row), short(&got), short(&wanted))
        })
        .collect();
    let count = failures.len();
    assert!(failures.is_empty(), "{table}: {count} of {}\n{}", rows.len(), failures[..count.min(12)].join("\n"));
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn float(value: &Value) -> f64 {
    value.as_f64().unwrap()
}

fn platform(name: &str) -> Platform {
    match name {
        "linux" => Linux,
        "darwin" => MacOs,
        "win32" => Windows,
        _ => panic!("{name}"),
    }
}

#[test]
fn the_signals_of_a_transcript_text() {
    each("signals", |row| {
        let reader = ClaudeReader::default();
        reader.use_question_text(row[1] == true);
        let signals = reader.parse_signals(str(&row[0]));
        // As in the JSON file, where an infinite tool ID is null.
        let view = |signals: Signals| js::parse(&js::stringify(&view::signals(&signals))).unwrap();
        vec![(signals.map_or("throws".into(), view), row[2].clone())]
    });
}

#[test]
fn the_envelope_of_a_session_message() {
    each("envelopes", |row| {
        let envelope = parse_cross_session_envelope(str(&row[0]), float(&row[1]) as usize);
        vec![(envelope.map_or(Value::Null, |part| json!([part.sender, part.name, part.body])), row[2].clone())]
    });
    each("peers", |row| vec![(is_phone_peer(str(&row[0])).into(), row[1].clone())]);
}

#[test]
fn the_thread_of_a_session_file() {
    each("links", |row| vec![(claude_desktop_code_deep_link(str(&row[0]), str(&row[1])).into(), row[2].clone())]);
    each("sessions", |row| {
        let signals = Arc::new(ClaudeReader::default().parse_signals(str(&row[1])).unwrap());
        let latest_agent_final_at_ms = signals.latest_agent_final_at_ms.unwrap_or(0.0);
        let root = RootSignals { signals, latest_agent_final_at_ms, ..RootSignals::default() };
        // A `null` is no session, and the loader counts it as an error before.
        let thread = Some(&row[0])
            .filter(|session| !session.is_null())
            .and_then(|session| normalize_claude_desktop_code_session(session, &root, float(&row[2]), NOW + 1.0).ok());
        let mut results = vec![(thread.map_or("throws".into(), |thread| view::thread(&thread)), row[3].clone())];
        results.extend(row.get(4).map(|picked| (pick_claude_session(&row[0]), picked.clone())));
        results
    });
}

#[test]
fn the_name_of_a_live_record() {
    each("names", |row| {
        let folder = TempDir::new().unwrap();
        fs::write(at(&folder, "101.json"), str(&row[0])).unwrap();
        let io = RegistryIo { is_alive: &|_| true, list_pipes: &|| Ok(vec![]), ..RegistryIo::system() };
        let records = ClaudeRegistry::default().read_live(&[folder.path().to_str().unwrap()], true, &io).unwrap();
        let name = records.into_iter().next().map(|record| js::stringify_lossless(&record.name.into()));
        vec![(name.into(), row[1].clone())]
    });
}

#[test]
fn the_app_folder_of_each_system() {
    each("appFolders", |row| {
        let platform = platform(str(&row[0]));
        let env_pairs: Vec<(&str, &str)> =
            row[2].as_object().unwrap().iter().map(|(name, value)| (name.as_str(), str(value))).collect();
        let exists = |folder: &str| {
            row[4].as_array().unwrap().iter().map(str).any(|name| match name {
                "roaming" => folder.ends_with(r"Roaming\Claude") && !folder.contains("Packages"),
                name => folder.contains(&format!(r"\{name}\")),
            })
        };
        let list = |_: &str| {
            let names = row[3].as_array().ok_or(std::io::ErrorKind::NotFound)?;
            Ok(names.iter().map(|name| str(name).to_owned()).collect())
        };
        vec![(default_claude_app_dir(platform, str(&row[1]), &env(&env_pairs), exists, list).into(), row[5].clone())]
    });
}

#[test]
fn the_tail_of_a_file() {
    let folder = TempDir::new().unwrap();
    let file = at(&folder, "tail");
    each("tails", |row| {
        fs::write(&file, BASE64_STANDARD.decode(str(&row[0])).unwrap()).unwrap();
        let tail = ClaudeReader::default().read_tail_text(&file, float(&row[1]) as u64).unwrap();
        let guard = BASE64_STANDARD.encode(&tail.guard);
        vec![(json!([tail.text, tail.offset, guard]), json!([row[2], row[3], row[4]]))]
    });
}

fn set_at(record: &mut Value, keys: &[Value], value: Option<&Value>) {
    let (last, parents) = keys.split_last().unwrap();
    let parent = parents.iter().fold(record, |at, key| match key {
        Value::String(key) => &mut at[key],
        key => &mut at[float(key) as usize],
    });
    match (parent, last, value) {
        (Value::Object(map), Value::String(key), Some(value)) => drop(map.insert(key.clone(), value.clone())),
        (Value::Object(map), Value::String(key), None) => drop(map.shift_remove(key)),
        (Value::Array(items), key, Some(value)) if float(key) as usize == items.len() => items.push(value.clone()),
        (Value::Array(items), key, Some(value)) => items[float(key) as usize] = value.clone(),
        (parent, key, _) => panic!("{key} in {parent}"),
    }
}

#[test]
fn the_checks_of_a_saved_record() {
    let reader = Arc::new(ClaudeReader::default());
    let sections: [(&str, Box<dyn PositionSection>); 2] = [
        ("claude", Box::new(ClaudeLifecyclePositions(reader.clone()))),
        ("tail", Box::new(ClaudeTailPositions(reader))),
    ];
    each("validity", |row| {
        let (name, keys) = (str(&row[0]), row[1].as_array().unwrap());
        let mut record = VALUES["bases"][name].clone();
        if keys.first().is_some_and(|key| key == "signals") && keys.len() > 1 {
            record["signals"] = VALUES["tailPart"].clone();
        }
        match &row[2] {
            Value::Number(count) => {
                let pending = (0..count.as_u64().unwrap()).map(|index| json!([format!("p{index}"), "T", 1])).collect();
                record["state"]["pending"] = pending;
            }
            _ if keys.is_empty() => {}
            value => set_at(&mut record, keys, value.get(0)),
        }
        let section = &sections.iter().find(|(section, _)| *section == name).unwrap().1;
        vec![(section.valid(&record).into(), row[3].clone())]
    });
}

/// The value that `delta` of the generator made `change` from.
fn with_change(value: Option<Value>, change: &Value) -> Value {
    match (value, change) {
        (Some(Value::Array(mut items)), Value::Object(change)) if change.contains_key("$at") => {
            for (index, change) in change["$at"].as_object().unwrap() {
                let item = &mut items[index.parse::<usize>().unwrap()];
                *item = with_change(Some(item.take()), change);
            }
            items.into()
        }
        (Some(Value::Object(mut fields)), Value::Object(change)) => {
            for (key, change) in change {
                if change == "$gone" {
                    fields.shift_remove(key);
                } else {
                    let old = fields.get_mut(key).map(Value::take);
                    fields.insert(key.clone(), with_change(old, change));
                }
            }
            fields.into()
        }
        (_, change) => change.clone(),
    }
}

/// One engine with the folder of a scenario.
struct Engine<'a> {
    scenario: &'a Value,
    folder: TempDir,
    source: ReaderSource,
    reader: Arc<ClaudeReader>,
    clock_ms: f64,
    folder_clock_ms: f64,
    keeps_question_text: bool,
    last: Option<Loaded>,
}

impl<'a> Engine<'a> {
    fn new(scenario: &'a Value) -> Self {
        let folder = TempDir::new().unwrap();
        let source = ReaderSource {
            data_dir: at(&folder, "Claude"),
            projects_dir: at(&folder, "projects"),
            cache_scope: folder.path().to_str().unwrap().to_owned(),
            ..ReaderSource::default()
        };
        let reader = Arc::new(ClaudeReader::default());
        let engine = Self {
            scenario,
            folder,
            source,
            reader,
            clock_ms: NOW - 10_000_000.0,
            folder_clock_ms: NOW - 20_000_000.0,
            keeps_question_text: false,
            last: None,
        };
        engine.start(&Arc::default(), &Arc::default());
        engine
    }

    fn sections(&self) -> [Box<dyn PositionSection>; 2] {
        [Box::new(ClaudeLifecyclePositions(self.reader.clone())), Box::new(ClaudeTailPositions(self.reader.clone()))]
    }

    fn start(&self, lifecycles: &Arc<Saved>, tails: &Arc<Saved>) {
        if self.scenario["positions"] == true {
            for (section, saved) in self.sections().iter().zip([lifecycles, tails]) {
                section.use_positions(Some(saved.clone()));
            }
        }
        self.reader.retain_sources(std::slice::from_ref(&self.source));
    }

    fn fill(text: &str) -> String {
        static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$(LOCAL|X)([0-9]+)\$").unwrap());
        let pid = std::process::id();
        let text = text.replace("$PID", &pid.to_string());
        let text = text.replace("$START", &process_start(pid).unwrap_or_default());
        let filled = PLACE.replace_all(&text, |place: &regex::Captures| {
            let value: i64 = place[2].parse().unwrap();
            if &place[1] == "X" {
                return "x".repeat(value as usize);
            }
            local_time(value as f64)
        });
        filled.into_owned()
    }

    fn path(&self, file: &Value) -> String {
        at(&self.folder, &Self::fill(str(file)))
    }

    fn write(&mut self, step: &Value) {
        let file = self.path(&step["file"]);
        fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
        let bytes = match &step["base64"] {
            Value::String(text) => BASE64_STANDARD.decode(text).unwrap(),
            _ => Self::fill(str(&step["text"])).into_bytes(),
        };
        let is_new = !Path::new(&file).exists();
        if step["op"] == "append" {
            fs::File::options().append(true).create(true).open(&file).unwrap().write_all(&bytes).unwrap();
        } else {
            fs::write(&file, bytes).unwrap();
        }
        self.clock_ms += 1000.0;
        set_file_time(&file, step["ms"].as_f64().unwrap_or(self.clock_ms));
        if is_new {
            self.touch_folders(&file);
        }
    }

    /// Gives each folder above a new or removed entry a new time: two steps can be in one clock tick of the file system.
    fn touch_folders(&mut self, file: &str) {
        self.folder_clock_ms += 1000.0;
        for folder in Path::new(file).ancestors().skip(1).take_while(|folder| *folder != self.folder.path()) {
            set_file_time(folder.to_str().unwrap(), self.folder_clock_ms);
        }
    }

    fn restart(&mut self, step: &Value) {
        let saved = self.sections().map(|section| {
            let name = if section.name() == "claude" { "claude" } else { "tail" };
            if step["drop"] == name {
                return Arc::default();
            }
            let saved = Saved::of(&*section);
            for entry in saved.0.lock().unwrap().values_mut() {
                for change in step["change"].as_array().into_iter().flatten().filter(|change| change[0] == name) {
                    set_at(entry, change[1].as_array().unwrap(), change.get(2));
                }
            }
            Arc::new(saved)
        });
        self.reader = Arc::default();
        self.reader.use_question_text(self.keeps_question_text);
        self.start(&saved[0], &saved[1]);
    }

    fn records(&self) -> Value {
        let view = |section: &dyn PositionSection| {
            let mut records: Vec<(String, Value)> = section
                .records()
                .into_iter()
                .map(|record| {
                    let mut entry = record.entry;
                    for key in ["dev", "ino", "atMs", "ctimeMs", "guard"] {
                        assert!(entry.shift_remove(key).is_some(), "{key}");
                    }
                    let file = self.relative(&record.file_path);
                    let guard = BASE64_STANDARD.encode(&record.guard);
                    // As in the file, where an infinite number is null.
                    let entry = js::parse(&js::stringify(&entry.into())).unwrap();
                    (file.clone(), json!([file, entry, guard]))
                })
                .collect();
            records.sort_by(|(a, _), (b, _)| a.cmp(b));
            records.into_iter().map(|(_, record)| record).collect::<Value>()
        };
        let [lifecycles, tails] = self.sections();
        json!({ "claude": view(&*lifecycles), "tail": view(&*tails) })
    }

    fn relative(&self, file: &str) -> String {
        Path::new(file).strip_prefix(self.folder.path()).unwrap().to_str().unwrap().replace('\\', "/")
    }

    fn load(&mut self, step: &Value) -> Value {
        let changes = step["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|change| FileChange { file_path: self.path(&change["file"]), index: change["index"] == true });
        let state = WatchState {
            changes: changes.collect(),
            recursive: vec![self.source.cache_scope.clone()],
            ..WatchState::default()
        };
        let scan = if step["trusted"] == true { FileScan::trusted(state, Linux) } else { FileScan::untrusted() };
        let mut load = DesktopLoad::new(&self.source, &scan, step["now"].as_f64().unwrap_or(NOW));
        load.platform = platform(self.scenario["platform"].as_str().unwrap_or("linux"));
        load.max_bytes = self.scenario["maxBytes"].as_u64().unwrap_or(load.max_bytes);
        load.max_count = self.scenario["maxCount"].as_u64().map_or(load.max_count, |count| count as usize);
        load.strict_metadata_read = self.scenario["strict"] == true;
        let before = self.reader.cache_stats();
        let loaded = self.reader.load_desktop_code_threads(&load);
        let after = self.reader.cache_stats();
        let mut view = Map::new();
        let mut is_kept = false;
        match loaded {
            Err(error) => drop(view.insert("error".into(), error.code.unwrap_or(error.message).into())),
            Ok(loaded) => {
                let provider = &loaded.provider;
                let status = format!("{:?}", provider.status).to_lowercase();
                let next_step: Vec<Value> = loaded
                    .threads
                    .iter()
                    .filter_map(|thread| self.reader.next_step_question(thread))
                    .map(|question| js::stringify_lossless(&question.to_json()).into())
                    .collect();
                view.insert("threads".into(), loaded.threads.iter().map(|thread| view::thread(thread)).collect());
                let state = json!([
                    status,
                    provider.message,
                    provider.installed,
                    provider.metadata_read_errors,
                    provider.thread_count
                ]);
                view.insert("provider".into(), state);
                if !next_step.is_empty() {
                    view.insert("nextStep".into(), next_step.into());
                }
                is_kept = self.last.as_ref().is_some_and(|last| {
                    let pairs = || last.threads.iter().zip(&loaded.threads);
                    pairs().next().is_some() && pairs().all(|(a, b)| Arc::ptr_eq(a, b))
                });
                self.last = Some(loaded);
            }
        }
        let stats = [
            after.project_index_hits - before.project_index_hits,
            after.signal_hits - before.signal_hits,
            after.signal_misses - before.signal_misses,
            after.signal_bytes_read - before.signal_bytes_read,
        ];
        view.insert("stats".into(), stats.to_vec().into());
        let mut files: Vec<String> = scan.status_files().keys().map(|file| self.relative(file)).collect();
        files.sort();
        view.insert("files".into(), files.into());
        view.insert("kept".into(), is_kept.into());
        if self.scenario["positions"] == true {
            view.insert("records".into(), self.records());
        }
        view.into()
    }

    /// The result of a load step.
    fn step(&mut self, step: &Value) -> Option<Value> {
        match str(&step["op"]) {
            "write" | "append" => self.write(step),
            "utimes" => set_file_time(&self.path(&step["file"]), float(&step["ms"])),
            "mkdir" => {
                let folder = self.path(&step["file"]);
                fs::create_dir_all(&folder).unwrap();
                self.touch_folders(&folder);
            }
            "remove" => {
                let file = self.path(&step["file"]);
                if Path::new(&file).is_dir() { fs::remove_dir_all(&file) } else { fs::remove_file(&file) }.unwrap();
                self.touch_folders(&file);
            }
            "rename" => {
                let file = self.path(&step["file"]);
                fs::rename(&file, self.path(&step["to"])).unwrap();
                self.touch_folders(&file);
            }
            "invalidate" => {
                let change = step
                    .get("file")
                    .map(|file| FileChange { file_path: self.path(file), index: step["index"] == true });
                self.reader.invalidate(change.as_ref());
            }
            "questionText" => {
                self.keeps_question_text = step["on"] == true;
                self.reader.use_question_text(self.keeps_question_text);
            }
            "restart" => self.restart(step),
            "load" => return Some(self.load(step)),
            op => panic!("{op}"),
        }
        None
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
#[cfg_attr(windows, ignore = "the cases have the results of Linux")]
fn the_loads_of_a_changing_folder() {
    let loads = RefCell::new(0);
    each("scenarios", |row| {
        let mut engine = Engine::new(&row[0]);
        let mut wanted = Value::Object(Map::new());
        let mut changes = row[1].as_array().unwrap().iter();
        let mut results = Vec::new();
        for (index, step) in row[0]["steps"].as_array().unwrap().iter().enumerate() {
            let Some(got) = engine.step(step) else { continue };
            *loads.borrow_mut() += 1;
            wanted = with_change(Some(wanted), changes.next().unwrap());
            // Only the first difference of a scenario: the later ones follow from it.
            if got != wanted && results.is_empty() {
                let got = got.as_object().unwrap();
                for key in got.keys().chain(wanted.as_object().unwrap().keys().filter(|key| !got.contains_key(*key))) {
                    let pair = [got.get(key), wanted.get(key)].map(|value| json!({ "step": index, key: value }));
                    let [got, wanted] = pair;
                    results.push((got, wanted));
                }
            }
        }
        assert!(changes.next().is_none());
        results
    });
    assert!(loads.into_inner() > 500);
}
