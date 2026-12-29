//! The coverage, the opens, and the wake against `fixtures/engine-programs.json`, which `fixtures/make-engine-programs.mjs` made with Node.js and the
//! baseline. `ASB_ENGINE_PROGRAMS` names the file of a longer run.

use std::cell::RefCell;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};

use asb_core::claude::registry::ClaudeRegistry;
use asb_core::js::{self, Lossless};
use asb_core::opener::OpenError;
use asb_core::platform::{Env, Platform};
use asb_core::process::process_start;
use asb_core::resume::ResumeReply;
use asb_engine::board::Board;
use asb_engine::coverage::*;
use asb_engine::open::OpenRequest;
use asb_engine::relay::{EndSignal, RelayProcess};
use asb_engine::usage::LocalFuture;
use asb_engine::wake::*;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt as _, DuplexStream};
use tokio::sync::oneshot;

use super::desktop_wake::Holder;
use super::open::{Calls, closed_tools, open_with, programs};
use super::*;
use crate::support::{at, short_folder};

static TABLES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/engine-programs.json");
    let file = std::env::var("ASB_ENGINE_PROGRAMS").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn mode_of(value: &Value) -> u32 {
    value.as_u64().unwrap() as u32
}

fn platform_of(value: &Value) -> Platform {
    match text(value) {
        "linux" => Platform::Linux,
        "win32" => Platform::Windows,
        "darwin" => Platform::MacOs,
        other => panic!("{other}"),
    }
}

/// The value with the folder of the test for `@DIR@`.
fn real(value: &Value, folder: &str) -> Value {
    js::parse(&value.to_string().replace("@DIR@", folder)).unwrap()
}

fn relative(value: &Value, folder: &str) -> Value {
    js::parse(&value.to_string().replace(folder, "@DIR@")).unwrap()
}

/// Compares the last values of each row with the results of `check`, and fails with the first rows that differ.
fn each(table: &str, mut check: impl FnMut(&[Value]) -> Vec<Value>) {
    let rows = TABLES[table].as_array().unwrap();
    assert!(rows.len() > 5);
    let mut differ = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let row = row.as_array().unwrap();
        let got = check(row);
        let wanted = &row[row.len() - got.len()..];
        if wanted != got {
            let input = Value::from(&row[..row.len() - got.len()]);
            differ.push(format!("{index} {input}\n  wanted {}\n  got    {}", json!(wanted), json!(got)));
        }
    }
    let first = differ[..differ.len().min(6)].join("\n");
    assert!(differ.is_empty(), "{} of {} {table} differ\n{first}", differ.len(), rows.len());
}

#[test]
fn coverage_apps_commands_and_the_check_of_a_member_report() {
    each("coverage", |row| {
        let list = sources(&js::parse(text(&row[3])).unwrap());
        let threads: Vec<_> = row[4].as_array().unwrap().iter().map(super::row).collect();
        let apps = coverage_apps(&read_json(text(&row[2])), &list, &threads, platform_of(&row[0]), text(&row[1]));
        let apps = apps.ok().map(|apps| text_of(&Lossless::Array(apps.iter().map(CoverageApp::to_json).collect())));
        vec![json!(apps)]
    });
    each("commands", |row| {
        let target = text(&row[3]).to_owned();
        let (provider, install) = if row[2] == true {
            ("codex", Install { args: vec!["--codex-home".into(), target], claude_config_dir: None })
        } else {
            ("claude-desktop-code", Install { args: vec!["--claude".into()], claude_config_dir: Some(target) })
        };
        vec![json!(install_command(provider, &install, platform_of(&row[0]), text(&row[1])).unwrap())]
    });
    each("reports", |row| vec![valid_report(&read_json(text(&row[0]))).into()]);
}

/// The group of a flow: the members and the replies of the step, and the calls of all steps.
struct Flow {
    members: RefCell<Value>,
    replies: RefCell<Lossless>,
    calls: Rc<RefCell<Vec<Value>>>,
}

impl CoverageGroup for Flow {
    fn members(&self) -> LocalFuture<Option<Vec<Lossless>>> {
        let members = self.members.borrow();
        let own = json!({ "machineId": "own", "isSelf": true, "online": true });
        ready(members.as_str().map(|members| match read_json(members) {
            Lossless::Array(members) => [own.into()].into_iter().chain(members).collect(),
            other => panic!("{}", text_of(&other)),
        }))
    }

    fn bridge_of(&self, machine_id: &str) -> LocalFuture<Option<(u16, Lossless)>> {
        self.calls.borrow_mut().push(machine_id.into());
        let reply = self.replies.borrow().get(machine_id).cloned();
        let status = reply.as_ref().and_then(|reply| reply.get("status")?.to_value().as_f64());
        let body = reply.as_ref().and_then(|reply| reply.get("body")).cloned().unwrap_or(Lossless::Null);
        ready(status.map(|status| (status as u16, body)))
    }
}

#[test]
fn the_replies_of_the_coverage_with_a_group() {
    let peers = json!({ "peers": [{ "machineId": "lap" }, { "machineId": "lap" }, { "machineId": "desk" }] });
    each("flows", |row| {
        let calls = Rc::<RefCell<Vec<Value>>>::default();
        let flow =
            Rc::new(Flow { members: RefCell::default(), replies: RefCell::new(Lossless::Null), calls: calls.clone() });
        let (clock, code) = (Arc::new(AtomicI64::new(0)), Rc::new(RefCell::new(Value::Null)));
        let (now, ends, stdout) = (clock.clone(), code.clone(), text(&row[1]).to_owned());
        let (list, runs) = (sources(&js::parse(text(&row[2])).unwrap()), calls.clone());
        let mut options = CoverageOptions::new(
            Box::new(move |call| {
                let env: serde_json::Map<_, _> =
                    call.env.iter().map(|(name, value)| (name.clone(), json!(value))).collect();
                runs.borrow_mut()
                    .push(json!([call.args, { "timeoutMs": call.timeout.as_millis() as u64, "env": env }]));
                let code = ends.borrow().as_i64().map(|code| code as i32);
                ready(Ok(CliRun { code, stdout: stdout.clone(), stderr: String::new() }))
            }),
            Box::new(move || ready((*list).clone())),
            Box::new(|| ready(Ok(Rc::new(RefCell::new(Board::default()))))),
            Box::new(|| OwnMachine { machine_id: "own".into(), name: "Own".into(), asb_version: "2.0.0".into() }),
            Platform::Linux,
            "/made-up/u",
        );
        options.now = Arc::new(move || now.load(Ordering::SeqCst));
        options.group = Some(flow.clone());
        let peers = peers.clone();
        options.remote_peers =
            (row[0] == true).then(|| Box::new(move || peers.clone().into()) as Box<dyn Fn() -> Lossless>);
        let mut steps = row[3].as_array().unwrap().clone();
        run(async {
            let coverage = Coverage::new(options);
            for step in &mut steps {
                clock.store(step[0].as_i64().unwrap(), Ordering::SeqCst);
                *code.borrow_mut() = step[1].clone();
                *flow.members.borrow_mut() = step[2].clone();
                *flow.replies.borrow_mut() = read_json(text(&step[3]));
                let of_reply = |reply: asb_engine::gateway::PeerReply| {
                    format!("{{\"status\":{},\"body\":{}}}", reply.status, text_of(&reply.body))
                };
                let result = match text(&step[4]) {
                    "report" => of_reply(coverage.report().await),
                    "install" => of_reply(coverage.install(&read_json(text(&step[5]))).await.unwrap()),
                    kind => text_of(&coverage.status(kind == "force").await),
                };
                step[6] = result.into();
                step[7] = calls.take().into();
            }
        });
        vec![steps.into()]
    });
}

#[test]
fn the_opens_of_rows() {
    let folder = short_folder();
    let dir = folder.path().to_str().unwrap();
    for name in ["applications", "work"] {
        fs::create_dir(at(dir, name)).unwrap();
    }
    for (name, body) in TABLES["desktops"].as_object().unwrap() {
        let body = text(body).replace("@DIR@", dir);
        let text = format!("[Desktop Entry]\nType=Application\nName=x\n{body}\n");
        fs::write(at(dir, &format!("applications/{name}")), text).unwrap();
    }
    for (name, mode) in [("claude-x", 0o755), ("claude-plain", 0o644)] {
        fs::write(at(dir, name), "#!/bin/sh\n").unwrap();
        fs::set_permissions(at(dir, name), Permissions::from_mode(mode)).unwrap();
    }
    let env: Env = [("XDG_DATA_HOME", dir.to_owned()), ("XDG_DATA_DIRS", at(dir, "none"))]
        .map(|(name, value)| (name.to_owned(), value))
        .into();
    each("opens", |given| {
        let calls = Calls::default();
        let mut tools = closed_tools(platform_of(&given[1]), &env, &calls);
        tools.home = at(dir, "none");
        let scheme =
            ["opencode", "opencode-rune", "opencode-rune-dev", "other"].into_iter().find(|scheme| given[6] == *scheme);
        assert_eq!(scheme.is_some(), given[6].is_string());
        tools.find_rune = Arc::new(move || scheme);
        // The call is kept, and then the program fails.
        match text(&given[7]) {
            "opener" => {
                let kept = tools.run_opener;
                tools.run_opener = Box::new(move |program, args, options| {
                    kept(program, args, options)?;
                    Err(OpenError(format!("{program} failed (exit code 4).")))
                });
            }
            "spawn" => {
                let kept = tools.start;
                tools.start = Box::new(move |program, args, env| {
                    kept(program, args, env)?;
                    Err(std::io::Error::from_raw_os_error(2))
                });
            }
            _ => {}
        }
        let request = OpenRequest {
            via: given[2].as_str().map(str::to_owned),
            launcher: text(&given[3]).replace("@DIR@", dir),
            activation_token: text(&given[4]).to_owned(),
        };
        let programs = programs().filter(|_| given[5] == true);
        let result = match open_with(tools, programs, &row(&real(&given[0], dir)), &request) {
            Ok(opened) => json!([true, opened.method, opened.raise]),
            Err(error) => json!(error.0),
        };
        vec![relative(&result, dir), relative(&calls.take().into(), dir)]
    });
}

fn put(file: &str, bytes: &str, mode: u32) {
    fs::write(file, bytes).unwrap();
    fs::set_permissions(file, Permissions::from_mode(mode)).unwrap();
}

#[test]
fn the_wake_config_and_the_pinned_binary() {
    let folder = short_folder();
    let dir = folder.path().to_str().unwrap();
    let is_root = rustix::process::getuid().is_root();
    each("wakeConfigs", |row| {
        let file = at(dir, "wake.json");
        put(&file, text(&row[0]), mode_of(&row[1]));
        let result = match read_wake_config(dir) {
            // Root reads each file.
            _ if is_root && mode_of(&row[1]) == 0 => row[2].clone(),
            Ok(config) => {
                json!(config.map(|config| json!({ "baseUrl": config.base_url, "configDir": config.config_dir })))
            }
            Err(WakeConfigError::Unsafe(message)) => json!([message, "wake-config"]),
            Err(WakeConfigError::Io(error)) => json!([error.to_string(), null]),
        };
        fs::remove_file(&file).unwrap();
        vec![result]
    });
    let app = at(dir, "app");
    each("binaries", |row| {
        let files = row[0].as_array().unwrap();
        let root = at(&app, "claude-code");
        fs::create_dir_all(at(&app, "claude-code2")).unwrap();
        let target = |kind: &str| match kind {
            "out" => at(&app, "outside"),
            "in" => at(&root, "kept"),
            _ => at(&app, "claude-code2/claude"),
        };
        put(&target("out"), "", 0o755);
        put(&target("beside"), "", 0o755);
        if !files.is_empty() {
            fs::create_dir(&root).unwrap();
            put(&target("in"), "", 0o755);
        }
        for file in files {
            let parent = at(&root, &format!("{}/{}", text(&file[0]), text(&file[1])));
            let path = at(&parent, "claude");
            fs::create_dir_all(&parent).unwrap();
            match text(&file[2]) {
                "folder" => fs::create_dir(&path).unwrap(),
                "file" => {
                    let opened = File::create(&path).unwrap();
                    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(file[4].as_u64().unwrap());
                    opened.set_modified(time).unwrap();
                    fs::set_permissions(&path, Permissions::from_mode(mode_of(&file[3]))).unwrap();
                }
                kind => symlink(target(kind), &path).unwrap(),
            }
        }
        let found = wake_binary(&app).map(|file| file.strip_prefix(&format!("{app}/")).unwrap().to_owned());
        fs::remove_dir_all(&app).unwrap();
        vec![json!(found)]
    });
}

fn reply_json(reply: ResumeReply) -> Value {
    match reply {
        ResumeReply::Opened => json!({ "result": "opened", "notes": [WAKE_NOTE] }),
        ResumeReply::Live => json!({ "result": "live" }),
        ResumeReply::Refused { message, code: None } => json!({ "result": "refused", "message": message }),
        ResumeReply::Refused { message, code } => json!({ "result": "refused", "message": message, "code": code }),
    }
}

#[test]
fn the_start_of_a_wake() {
    let folder = short_folder();
    let mut index = 0;
    each("starts", |row| {
        index += 1;
        let dir = at(&folder, &format!("{index}/start"));
        for name in ["asb", "home/.claude", "profile", "work", "app"] {
            fs::create_dir_all(at(&dir, name)).unwrap();
        }
        if let Some(key) = row[1].as_str() {
            put(&at(&dir, "asb/wake-key"), key, mode_of(&row[2]));
        }
        if row[3] == true {
            fs::create_dir_all(at(&dir, "app/claude-code/1/a")).unwrap();
            put(&at(&dir, "app/claude-code/1/a/claude"), "", 0o755);
        }
        let variables = row[6].as_object().unwrap().iter();
        let env: Env = variables.map(|(name, value)| (name.clone(), text(value).to_owned())).collect();
        let mut options = WakeOptions::new(&env, &at(&dir, "home"), Arc::new(ClaudeRegistry::default()));
        options.platform = platform_of(&row[7]);
        options.folder = at(&dir, "asb");
        options.proc_dir = at(&dir, "none");
        options.log = Box::new(|_| {});
        let started = Rc::new(RefCell::new(Value::Null));
        let kept = started.clone();
        options.start = Box::new(move |command| {
            let WakeCommand { program, args, cwd, env } = command;
            let env: serde_json::Map<_, _> = env.iter().map(|(name, value)| (name.clone(), json!(value))).collect();
            *kept.borrow_mut() = json!([program, args, cwd, env, false, ["pipe", "pipe", "ignore"]]);
            Ok(WakeProcess {
                pid: 1,
                process: RelayProcess {
                    input: Box::new(()),
                    output: Box::new(tokio::io::empty()),
                    exit: ready(Some(0)),
                    signal: Box::new(|_| {}),
                },
            })
        });
        let session = real(&row[0], &dir);
        let ids = session["cliSessionIds"].as_array().unwrap().iter();
        let session = WakeSession {
            external_id: "local_x".into(),
            cwd: text(&session["cwd"]).into(),
            cli_session_ids: ids.map(|id| text(id).to_owned()).collect(),
            permission_mode: text(&session["permissionMode"]).into(),
            model: text(&session["model"]).into(),
        };
        let place = WakePlace { app_dir: at(&dir, "app"), config_dir: text(&row[4]).replace("@DIR@", &dir) };
        let config =
            WakeConfig { base_url: "http://127.1/ é".into(), config_dir: text(&row[5]).replace("@DIR@", &dir) };
        let reply = run(async { DesktopWake::new(options).wake(session, place, config).await.unwrap() });
        fs::remove_dir_all(&dir).unwrap();
        vec![relative(&reply_json(reply), &dir), relative(&started.take(), &dir)]
    });
}

type Seen = Rc<RefCell<Vec<String>>>;

/// The input of a made-up process: it notes when ASB closes it before the exit.
struct Input {
    number: usize,
    seen: Seen,
    child: Rc<RefCell<Option<Child>>>,
}

impl Drop for Input {
    fn drop(&mut self) {
        if self.child.borrow().is_some() {
            self.seen.borrow_mut().push(format!("{} closed", self.number));
        }
    }
}

/// The side of the test of the made-up process that runs now.
struct Child {
    output: DuplexStream,
    exit: oneshot::Sender<()>,
}

/// Lets each task go on until it waits for a timer. The runtime has one thread for files, so this waits for each read before it.
async fn settle_reads() {
    for _ in 0..8 {
        settle().await;
        tokio::task::spawn_blocking(|| ()).await.unwrap();
    }
}

const START: i64 = 1_800_000_000_000;
const CLI: &str = "123e4567-e89b-42d3-a456-426614174000";

#[test]
fn the_life_of_a_hidden_process() {
    let folder = short_folder();
    let holders = [Holder::new(), Holder::new()];
    let pids = holders.each_ref().map(|holder| holder.0.id());
    let starts = pids.map(|pid| process_start(pid).unwrap());
    let mut index = 0;
    each("lives", |row| {
        index += 1;
        let dir = at(&folder, &index.to_string());
        for name in ["asb", "profile/sessions", "work", "app/claude-code/1/a"] {
            fs::create_dir_all(at(&dir, name)).unwrap();
        }
        put(&at(&dir, "asb/wake-key"), "k", 0o600);
        put(&at(&dir, "app/claude-code/1/a/claude"), "", 0o755);
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().start_paused(true).max_blocking_threads(1).build().unwrap();
        let steps = row[1].as_array().unwrap();
        let life = life(&row[0], steps, &dir, &pids, &starts);
        let results = runtime.block_on(tokio::task::LocalSet::new().run_until(life));
        fs::remove_dir_all(&dir).unwrap();
        vec![results.into()]
    });
}

async fn life(settings: &Value, steps: &[Value], dir: &str, pids: &[u32; 2], starts: &[String; 2]) -> Vec<Value> {
    let time = |name: &str| Duration::from_millis(settings[name].as_u64().unwrap());
    let (seen, clock) = (Seen::default(), Arc::new(AtomicI64::new(START)));
    let child: Rc<RefCell<Option<Child>>> = Rc::default();
    let mut options = WakeOptions::new(&Env::new(), &at(dir, "home"), Arc::new(ClaudeRegistry::default()));
    (options.folder, options.proc_dir) = (at(dir, "asb"), at(dir, "none"));
    (options.idle, options.grace, options.stall) = (time("idleMs"), time("graceMs"), time("stallMs"));
    let (now, logs, own) = (clock.clone(), seen.clone(), pids[0]);
    options.now = Arc::new(move || now.load(Ordering::SeqCst));
    options.log = Box::new(move |line| logs.borrow_mut().push(line.replace(&format!("PID {own}"), "PID")));
    let (made, notes, count) = (child.clone(), seen.clone(), std::cell::Cell::new(0));
    options.start = Box::new(move |_| {
        let number = count.replace(count.get() + 1);
        let (output, reader) = tokio::io::duplex(1 << 20);
        let (exit, ended) = oneshot::channel();
        *made.borrow_mut() = Some(Child { output, exit });
        let signals = notes.clone();
        Ok(WakeProcess {
            pid: own,
            process: RelayProcess {
                input: Box::new(Input { number, seen: notes.clone(), child: made.clone() }),
                output: Box::new(reader),
                exit: Box::pin(async move { ended.await.ok().map(|()| 0) }),
                signal: Box::new(move |signal| {
                    assert!(matches!(signal, EndSignal::Term));
                    signals.borrow_mut().push(format!("{number} SIGTERM"));
                }),
            },
        })
    });
    let wake = DesktopWake::new(options);
    let session = WakeSession {
        external_id: "local_x".into(),
        cwd: at(dir, "work"),
        cli_session_ids: vec![CLI.to_uppercase(), "01234567-89ab-cdef-0123-456789abcdef".into()],
        permission_mode: String::new(),
        model: "m".into(),
    };
    let place = WakePlace { app_dir: at(dir, "app"), config_dir: at(dir, "profile") };
    let config = WakeConfig { base_url: "https://a".into(), config_dir: at(dir, "profile") };
    let register = |index: usize, record: &Value| {
        let file = at(dir, &format!("profile/sessions/{}.json", pids[index]));
        let _ = fs::remove_file(&file);
        if !record.is_null() {
            let base = json!({ "pid": pids[index], "procStart": starts[index], "name": "x" });
            fs::write(&file, with(&base, record.clone()).to_string()).unwrap();
        }
    };
    let mut results = Vec::new();
    for step in steps {
        let step = &step[0];
        let mut result = Value::Null;
        match text(&step[0]) {
            "wake" => result = reply_json(wake.wake(session.clone(), place.clone(), config.clone()).await.unwrap()),
            "pass" => {
                clock.fetch_add(step[1].as_i64().unwrap(), Ordering::SeqCst);
                tokio::time::advance(Duration::from_millis(step[1].as_u64().unwrap())).await;
            }
            "own" => register(0, &step[1]),
            "other" => register(1, &step[1]),
            "out" => {
                let hex = text(&step[1]).as_bytes().chunks(2);
                let bytes: Vec<u8> =
                    hex.map(|pair| u8::from_str_radix(str::from_utf8(pair).unwrap(), 16).unwrap()).collect();
                // The pipe takes all of it at once.
                let mut running = child.take().unwrap();
                running.output.write_all(&bytes).await.unwrap();
                child.replace(Some(running));
            }
            "hold" => result = wake.hold(text(&step[1])).into(),
            "close" => wake.close(),
            "exit" => child.take().unwrap().exit.send(()).unwrap(),
            other => panic!("{other}"),
        }
        settle_reads().await;
        let is_owned = wake.owned_process(CLI).is_some();
        results.push(json!([step, result, seen.take(), wake.is_running(), is_owned]));
    }
    results
}
