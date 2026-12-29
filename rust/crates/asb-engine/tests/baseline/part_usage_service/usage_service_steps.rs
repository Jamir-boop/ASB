//! The service and its backups against `fixtures/usage-service.json`, which `fixtures/make-usage-service.mjs` made with Node.js and the baseline
//! modules: the reply, the log lines, the counts, and the changed files after each step.

use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _, symlink};
use std::time::{Duration, SystemTime};

use asb_core::usage::buckets::valid_sessions;
use asb_core::usage::report::ScanState;
use asb_engine::HttpError;
use asb_engine::usage::{BackupOptions, LocalFuture, UsageBackup, UsageStats};
use sha2::{Digest as _, Sha256};

use super::*;

/// The cache keys are hashes of absolute paths and decide the order of the parts, so the folder is the one of the fixture.
const ROOT: &str = "/tmp/asb-usage-service-steps";
const PRIVATE_FOLDERS: [&str; 5] = ["config/usage/backups", "config/usage", "cache/usage", "other/usage", "saved"];

type Files = BTreeMap<String, Value>;

/// What the steps change outside the service.
struct Outside {
    now: Arc<AtomicI64>,
    machine: RefCell<Machine>,
    members: RefCell<Vec<Member>>,
    is_busy: Cell<bool>,
    changes: Cell<u64>,
    /// `None`: the read fails.
    sources: RefCell<Option<Vec<UsageSource>>>,
    /// `None`: the download fails.
    rates: RefCell<Option<Value>>,
    logs: RefCell<Vec<String>>,
}

struct Steps {
    outside: Rc<Outside>,
    /// The replies of the members of this script.
    lists: Vec<Member>,
    time_zone: TimeZone,
    usage: Option<UsageService>,
    backup: Option<UsageBackup>,
    files: Files,
}

fn full(name: &str) -> String {
    format!("{ROOT}/{name}")
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn whole(value: &Value) -> i64 {
    value.as_i64().unwrap()
}

fn sources_of(value: &Value) -> Option<Vec<UsageSource>> {
    let source = |source: &Value| UsageSource {
        is_enabled: source["enabled"] == true,
        provider: text(&source["provider"]).into(),
        source: ReaderSource {
            data_dir: text(&source["dataDir"]).into(),
            projects_dir: text(&source["projectsDir"]).into(),
            ..ReaderSource::default()
        },
    };
    value.as_array().map(|sources| sources.iter().map(source).collect())
}

fn machine_of(value: &Value) -> Machine {
    Machine { machine_id: text(&value["machineId"]).into(), name: text(&value["name"]).into() }
}

fn member_of(value: &Value) -> Member {
    let hour = |item: &Value| {
        let counts =
            ["uncached", "cacheRead", "cacheWrite", "output"].map(|name| item["tokens"][name].as_f64().unwrap());
        record(text(&item["app"]), text(&item["model"]), whole(&item["hourMs"]), Tokens::from_array(counts))
    };
    let scan = value.get("scan").map(|scan| ScanState {
        complete: scan["complete"] == true,
        files: whole(&scan["files"]) as f64,
        scanned_files: whole(&scan["scannedFiles"]) as f64,
    });
    let usage = value["usage"].as_array().unwrap().iter().map(hour).collect();
    Member {
        is_online: value["state"] == "online",
        sessions: valid_sessions(&value["sessions"]).into(),
        scan,
        ..member(text(&value["machineId"]), text(&value["name"]), whole(&value["lastReportAtMs"]), usage)
    }
}

fn title_of(app: &str, id: &str) -> String {
    if id.ends_with('1') { format!("{app} title") } else { String::new() }
}

fn stats_of(stats: UsageStats) -> Value {
    let UsageStats { bytes_read, scans, saves, open_code_queries, mcode_queries, open_code_pages, .. } = stats;
    let UsageStats { part_builds, parts, ledger_saves, releases, member_builds, .. } = stats;
    json!([
        bytes_read,
        scans,
        saves,
        open_code_queries,
        mcode_queries,
        open_code_pages,
        part_builds,
        parts,
        ledger_saves,
        releases,
        member_builds
    ])
}

fn short(value: &str, is_full: bool) -> String {
    if is_full || value.encode_utf16().count() < 100 {
        return value.to_owned();
    }
    Sha256::digest(value)[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

fn list_files(folder: &str, is_full: bool, found: &mut Files) {
    for name in read_dir_sorted(full(folder)).unwrap_or_default() {
        let name = format!("{folder}/{name}");
        let info = fs::symlink_metadata(full(&name)).unwrap();
        let mode = format!("{:o}", info.permissions().mode() & 0o777);
        let value = if info.is_symlink() {
            "link".into()
        } else if info.is_dir() {
            list_files(&name, is_full, found);
            mode
        } else {
            let mut content = fs::read(full(&name)).unwrap();
            if name.ends_with(".gz") && content.first() == Some(&0x1f) {
                content = read_gzip(&full(&name)).into_bytes();
            }
            format!("{mode} {}", short(&String::from_utf8(content).unwrap(), is_full))
        };
        found.insert(name, value.into());
    }
}

fn remove(file: &str) -> io::Result<()> {
    let removed = if fs::symlink_metadata(file).is_ok_and(|info| info.is_dir()) {
        fs::remove_dir_all(file)
    } else {
        fs::remove_file(file)
    };
    removed.or_else(|error| if error.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(error) })
}

fn make_parent(file: &str, mode: u32) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(mode).create(Path::new(file).parent().unwrap())
}

fn touch(file: &str, seconds: &Value) -> io::Result<()> {
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds.as_u64().unwrap());
    fs::File::open(file)?.set_times(fs::FileTimes::new().set_accessed(time).set_modified(time))
}

/// The steps that only change files; `None` for another step.
fn file_step(name: &str, args: &[Value]) -> Option<io::Result<()>> {
    let run = || {
        let file = full(text(&args[0]));
        match name {
            "write" => {
                make_parent(&file, 0o777)?;
                fs::write(&file, text(&args[1]))?;
                touch(&file, &args[2])
            }
            "append" => {
                fs::OpenOptions::new().append(true).open(&file)?.write_all(text(&args[1]).as_bytes())?;
                touch(&file, &args[2])
            }
            "place" => {
                make_parent(&file, 0o700)?;
                remove(&file)?;
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true).mode(0o600).open(&file)?.write_all(text(&args[1]).as_bytes())
            }
            "folder" => {
                remove(&file)?;
                fs::DirBuilder::new().recursive(true).mode(0o700).create(&file)
            }
            "link" => {
                remove(&file)?;
                symlink(text(&args[1]), &file)
            }
            "mode" => fs::set_permissions(&file, fs::Permissions::from_mode(whole(&args[1]) as u32)),
            "remove" => remove(&file),
            _ => {
                make_parent(&file, 0o777)?;
                remove(&file)?;
                let database = rusqlite::Connection::open(&file).unwrap();
                database.execute_batch(text(&args[1])).unwrap();
                database.close().unwrap();
                touch(&file, &args[2])
            }
        }
    };
    let is_file_step = ["write", "append", "place", "folder", "link", "mode", "remove", "sql"].contains(&name);
    is_file_step.then(run)
}

fn error_of(error: HttpError) -> Value {
    // The baseline throws the error of the file system here, and the port gives it as a hidden 500.
    if error.status_code == 500 && !error.message.starts_with("ASB ") && !error.message.starts_with("The backup ") {
        return json!({ "error": [] });
    }
    json!({ "error": [error.status_code, error.message, error.expose] })
}

fn reply_of(reply: Result<Value, HttpError>) -> Value {
    reply.unwrap_or_else(error_of)
}

fn hide_modified(value: &mut Value) {
    match value {
        Value::Object(members) => {
            for (name, value) in members {
                if name == "modifiedAtMs" { *value = json!(0) } else { hide_modified(value) }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(hide_modified),
        _ => {}
    }
}

impl Steps {
    fn new(lists: &Value, fixture: &Value) -> Self {
        let outside = Outside {
            now: Arc::new(AtomicI64::new(whole(&fixture["base"]))),
            machine: RefCell::new(Machine { machine_id: SELF.into(), name: "engine-a".into() }),
            members: RefCell::default(),
            is_busy: Cell::default(),
            changes: Cell::default(),
            sources: RefCell::new(sources_of(&fixture["sources"])),
            rates: RefCell::new(Some(fixture["rates"].clone())),
            logs: RefCell::default(),
        };
        let lists = lists.as_array().unwrap().iter().map(member_of).collect();
        Self {
            outside: Rc::new(outside),
            lists,
            time_zone: TimeZone::UTC,
            usage: None,
            backup: None,
            files: Files::new(),
        }
    }

    fn members(&self, list: &Value) -> Vec<Member> {
        list.as_array().unwrap().iter().map(|at| self.lists[whole(at) as usize].clone()).collect()
    }

    fn start(&mut self, options: &Value) {
        let has_ledger = options["ledger"] == true;
        let clock = Arc::clone(&self.outside.now);
        let now: asb_engine::usage::Clock = Arc::new(move || clock.load(Ordering::Relaxed));
        let of = |outside: &Rc<Outside>| Rc::clone(outside);
        let outside = of(&self.outside);
        let log: Rc<dyn Fn(&str)> = Rc::new(move |line| outside.logs.borrow_mut().push(line.to_owned()));
        let outside = of(&self.outside);
        let fetch = Rc::new(move |_url, _accept| {
            let rates = outside.rates.borrow().as_ref().map(|rates| js::stringify(rates).into_bytes());
            Box::pin(async move { rates }) as LocalFuture<_>
        });
        let env = Env::new();
        let mut settings = UsageOptions::new(env, Platform::CURRENT, full("home"), fetch);
        settings.cache_dir = full(text(&options["cache"]));
        settings.max_cache_files = whole(&options["maxFiles"]) as usize;
        settings.now = Arc::clone(&now);
        settings.log = Rc::clone(&log);
        settings.time_zone = Some(self.time_zone.clone());
        settings.yield_timers = still_yield_timers;
        let outside = of(&self.outside);
        settings.machine = Rc::new(move || outside.machine.borrow().clone());
        let outside = of(&self.outside);
        settings.read_sources = Rc::new(move || {
            let sources = outside.sources.borrow().clone();
            Box::pin(async move { sources.ok_or_else(|| io::Error::other("made up")) })
        });
        if has_ledger {
            settings.ledger_file = Some(full("config/usage/usage-ledger.json"));
            let outside = of(&self.outside);
            settings.members = Some(Rc::new(move || {
                let members = outside.members.borrow().clone();
                Box::pin(async move { members })
            }));
            let outside = of(&self.outside);
            settings.busy = Rc::new(move || outside.is_busy.get());
            let outside = of(&self.outside);
            settings.changes = Some(Rc::new(move || outside.changes.get()));
        }
        let usage = UsageService::new(settings);
        self.usage = Some(usage.clone());
        self.backup = has_ledger.then(|| {
            let outside = of(&self.outside);
            let export_all = Rc::new(move || {
                let (usage, members) = (usage.clone(), outside.members.borrow().clone());
                Box::pin(async move { usage.export_all(&members).await }) as LocalFuture<_>
            });
            let outside = of(&self.outside);
            let machine_id = Rc::new(move || outside.machine.borrow().machine_id.clone());
            let settings_file = full("config/usage/usage-backup.json");
            UsageBackup::new(BackupOptions {
                now,
                log,
                time_zone: Some(self.time_zone.clone()),
                ..BackupOptions::new(settings_file, Platform::CURRENT, machine_id, export_all)
            })
        });
    }

    fn set(&self, name: &str, value: &Value) {
        let outside = &self.outside;
        match name {
            "machine" => *outside.machine.borrow_mut() = machine_of(value),
            "rates" => *outside.rates.borrow_mut() = Some(value.clone()).filter(Value::is_object),
            "sources" => *outside.sources.borrow_mut() = sources_of(value),
            "busy" => outside.is_busy.set(value == true),
            "changes" => outside.changes.set(value.as_u64().unwrap()),
            "members" => *outside.members.borrow_mut() = self.members(value),
            _ => panic!("{name}"),
        }
    }

    async fn run(&mut self, name: &str, args: &[Value]) -> Value {
        if let Some(done) = file_step(name, args) {
            return done.map_or(json!({ "error": [] }), |()| Value::Null);
        }
        match name {
            "zone" => {
                self.time_zone = TimeZone::get(text(&args[0])).unwrap();
                return Value::Null;
            }
            "clock" | "pass" => {
                let ms = whole(&args[0]);
                self.outside.now.fetch_add(ms, Ordering::Relaxed);
                if name == "pass" {
                    tokio::time::sleep(Duration::from_millis(ms.unsigned_abs())).await;
                }
                return Value::Null;
            }
            "set" => {
                self.set(text(&args[0]), &args[1]);
                return Value::Null;
            }
            "start" => {
                self.start(&args[0]);
                return Value::Null;
            }
            _ => {}
        }
        if name.starts_with("backup") {
            return self.run_backup(name, args).await;
        }
        let usage = self.usage.as_ref().unwrap();
        let period = |value: &Value| Period::from_name(text(value)).unwrap();
        let title = |value: &Value| if *value == true { title_of } else { untitled };
        match name {
            "begin" => usage.start(),
            "ready" => usage.ready().await,
            "refresh" => usage.refresh().await,
            "report" => return usage.report(period(&args[0]), &self.members(&args[1]), &title(&args[2])),
            "hourly" => return usage.local_hourly(period(&args[0]), &title(&args[1])),
            "export" => {
                let document = usage.export_all(&self.members(&args[0])).await;
                return reply_of(document.map(|document| js::parse(&document.to_text()).unwrap()));
            }
            "import" => return reply_of(usage.import_all(args[0].clone()).await),
            "flush" => usage.flush().await,
            "stop" => usage.stop().await,
            "refreshAndStop" => drop(tokio::join!(usage.refresh(), usage.stop())),
            _ => panic!("{name}"),
        }
        Value::Null
    }

    async fn run_backup(&self, name: &str, args: &[Value]) -> Value {
        let backup = self.backup.as_ref().unwrap();
        match name {
            "backupBegin" => backup.start().await,
            "backupStatus" => return backup.status().await,
            "backupSave" => return reply_of(backup.save_settings(&args[0]).await),
            "backupRun" => return reply_of(backup.run_now().await),
            "backupTwice" => {
                let replies = tokio::try_join!(backup.run_now(), backup.run_now());
                return reply_of(replies.map(|(first, second)| json!([first, second])));
            }
            "backupCheck" => backup.check().await,
            "backupStop" => backup.stop().await,
            _ => panic!("{name}"),
        }
        Value::Null
    }

    /// The reply, the log lines, the counts, and the changed files after a step.
    async fn step(&mut self, step: &[Value], is_full: bool) -> Value {
        let mut reply = self.run(text(&step[0]), &step[1..]).await;
        settle().await;
        hide_modified(&mut reply);
        let mut files = Files::new();
        let mode = fs::metadata(full("saved")).unwrap().permissions().mode() & 0o777;
        files.insert("saved".into(), format!("{mode:o}").into());
        for folder in ["config", "cache", "other", "saved"] {
            list_files(folder, is_full, &mut files);
        }
        let mut changed = files.clone();
        changed.retain(|name, value| self.files.get(name) != Some(value));
        changed.extend(
            self.files.keys().filter(|name| !files.contains_key(*name)).map(|name| (name.clone(), Value::Null)),
        );
        self.files = files;
        let stats = self.usage.as_ref().map_or(json!([]), |usage| stats_of(usage.stats()));
        json!([short(&js::stringify(&reply), is_full), self.outside.logs.take(), stats, changed])
    }
}

fn clear() {
    for folder in PRIVATE_FOLDERS {
        let _ = fs::set_permissions(full(folder), fs::Permissions::from_mode(0o700));
    }
    remove(ROOT).unwrap();
}

/// Runs the scripts and fails with the first differing step of each of them.
#[test]
fn usage_service_steps() {
    let lock = fs::File::create(format!("{ROOT}.lock")).unwrap();
    lock.lock().unwrap();
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/usage-service.json");
    let file = std::env::var("ASB_USAGE_SERVICE_STEPS").unwrap_or_else(|_| default.into());
    let fixture = read_json(&file);
    let is_full = file != default && std::env::var_os("FULL").is_some();
    let scripts = fixture["scripts"].as_array().unwrap();
    let mut failures = Vec::new();
    for (number, script) in scripts.iter().enumerate() {
        clear();
        fs::create_dir_all(full("saved")).unwrap();
        fs::set_permissions(full("saved"), fs::Permissions::from_mode(0o755)).unwrap();
        // With one thread, the order of the file jobs is the one of the fixture.
        run_with_threads(1, async {
            let mut steps = Steps::new(&script[0], &fixture);
            for (at, row) in script[1].as_array().unwrap().iter().enumerate() {
                let got = steps.step(row[0].as_array().unwrap(), is_full).await;
                let wanted = Value::from(row.as_array().unwrap()[1..].to_vec());
                if js::stringify(&got) != js::stringify(&wanted) {
                    failures.push(format!("{number}.{at} {}\n  got    {got}\n  wanted {wanted}", row[0]));
                    break;
                }
            }
        });
    }
    clear();
    let shown = failures[..failures.len().min(6)].join("\n");
    assert!(failures.is_empty(), "{} of {} scripts differ\n{shown}", failures.len(), scripts.len());
}
