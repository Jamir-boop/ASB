//! The steps of `fixtures/engine-process.json` with the port, against what ASB 1.26.0 did (`fixtures/make-engine-process.mjs`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::net::TcpListener;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, symlink};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use asb::engine::{EngineRun, run_engine};
use asb_core::platform::{Env, Platform, Runtime, current_env};
use asb_core::program;
use rustix::process::Signal;
use serde_json::{Value, json};

use crate::command::children;
use crate::support::{End, Program, World, free_port, signal, wait_for};

/// The removal of the runtime record of the cases with `ASB_TEST_REMOVAL`, which a preload changes in Node.js.
#[test]
fn engine_with_another_removal() {
    let env = current_env();
    let Some(removal) = env.get("ASB_TEST_REMOVAL") else { return };
    program::start(Runtime::Node);
    let mut options = EngineRun::new(&env, &env["HOME"], Platform::Linux, &env["ASB_TEST_ROOT"]);
    options.remove_record = if removal == "hang" {
        |_, _, _| loop {
            std::thread::park();
        }
    } else {
        |_, _, _| Err(io::Error::other("Made-up removal failure"))
    };
    let runtime = asb_engine::runtime().unwrap();
    let _ = tokio::task::LocalSet::new().block_on(&runtime, run_engine(options));
}

/// A full pipe on stdout that nobody reads: a program that wrote to it does not end by itself.
const UNREAD: &str = "mkfifo unread; exec 3<>unread; dd if=/dev/zero of=unread oflag=nonblock bs=4096 count=1024 2>/dev/null; rm unread;";

struct Play {
    world: World,
    env: Env,
    programs: HashMap<String, Program>,
    listener: Option<TcpListener>,
    token: String,
    results: Vec<Value>,
}

fn text<'a>(step: &'a Value, key: &str) -> &'a str {
    step[key].as_str().unwrap_or_default()
}

impl Play {
    fn fill(&self, text: &str) -> String {
        let engine = || match self.programs.get("engine") {
            Some(engine) => engine.pid.to_string(),
            None => String::new(),
        };
        let now = asb_core::js::to_iso_string((asb_core::js::now_ms() - 60_000) as f64).unwrap();
        text.replace("<home>", self.world.home().to_str().unwrap())
            .replace("<port>", &self.world.port.to_string())
            .replace("<test>", &std::process::id().to_string())
            .replace("<token>", &self.token)
            .replace("<engine>", &engine())
            .replace("<now>", &now)
    }

    fn env_of(&self, values: &Value) -> Env {
        let values = values.as_object().into_iter().flatten();
        values.map(|(name, value)| (name.clone(), self.fill(value.as_str().unwrap()))).collect()
    }

    /// The output with the names of the generator.
    fn clean(&self, text: &str) -> String {
        let package = self.world.path("pkg");
        let text = text.replace(package.to_str().unwrap(), "<package>");
        let text = text.replace(self.world.path("").to_str().unwrap().trim_end_matches('/'), "<root>");
        let text = text.replace(&self.world.port.to_string(), "<port>");
        let numbers = regex_of(r"PID [0-9]+");
        let text = numbers.replace_all(&text, "PID <pid>").into_owned();
        let text = regex_of(r"\.[0-9a-f]{12}\.tmp").replace_all(&text, ".<random>.tmp").into_owned();
        let tokens = regex_of(r#""token":"[0-9a-f]{64}","pid":[0-9]+"#);
        tokens.replace_all(&text, r#""token":"<token>","pid":<pid>"#).into_owned()
    }

    fn end(&mut self, id: &str) {
        let End { code, signal, stdout, stderr } = self.programs.remove(id).unwrap().end();
        // The test program prints its own lines around the ones of its engine.
        let is_test = self.env.contains_key("ASB_TEST_REMOVAL");
        let lines = stdout.split_inclusive('\n');
        let stdout: String = if is_test {
            lines.filter_map(|line| line.find("ASB service").map(|start| &line[start..])).collect()
        } else {
            stdout
        };
        let signal = match signal {
            None => Value::Null,
            Some(libc::SIGTERM) => "SIGTERM".into(),
            Some(libc::SIGINT) => "SIGINT".into(),
            Some(number) => number.into(),
        };
        let (stdout, stderr) = (self.clean(&stdout), self.clean(&stderr));
        self.results.push(json!({ "id": id, "code": code, "signal": signal, "stdout": stdout, "stderr": stderr }));
    }

    fn run(&mut self, step: &Value) {
        let id = text(step, "id").to_owned();
        let mut env = self.env.clone();
        env.extend(self.env_of(&step["env"]));
        if step["port"].is_string() {
            env.insert("PORT".into(), free_port().to_string());
        }
        let redirect = |key: &str, number: u8| match text(step, key) {
            "closed" => format!("{number}>&-"),
            "full" => format!("{number}>/dev/full"),
            "stdout" => format!("{number}>&1"),
            "unread" => format!("{number}>&3 3>&-"),
            _ => String::new(),
        };
        let unread = if text(step, "stdout") == "unread" { UNREAD } else { "" };
        let line = format!("{unread} exec \"$0\" \"$@\" {} {}", redirect("stdout", 1), redirect("stderr", 2));
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &line]);
        if env.contains_key("ASB_TEST_REMOVAL") {
            // Keep `openssl` for phone-tls, omit `cat` so the test binary does not spawn itself as `bridge-process relay`.
            let no_cat = self.world.path("no-cat-bin");
            let _ = fs::create_dir_all(&no_cat);
            if let Ok(Some(openssl)) =
                asb_core::platform_paths::find_executable("openssl", Platform::Linux, &self.world.env)
            {
                let _ = symlink(openssl, no_cat.join("openssl"));
            }
            env.insert("PATH".into(), no_cat.to_str().unwrap().into());
            env.insert("ASB_TEST_ROOT".into(), self.world.path("pkg").to_str().unwrap().into());
            command.arg(std::env::current_exe().unwrap());
            command.args(["--exact", "oracle::engine_with_another_removal", "--nocapture", "--test-threads=1"]);
        } else {
            command.arg(self.world.path("pkg/scripts/asb"));
            command.args(step["args"].as_array().unwrap().iter().map(|arg| arg.as_str().unwrap()));
        }
        let started = self.world.start(&mut command, &env, &self.fill(text(step, "stdin")));
        self.programs.insert(id.clone(), started);
        let started = &self.programs[&id];
        match step["until"].as_str() {
            None => self.end(&id),
            Some("ready") => started.wait_for_stdout("ASB service: "),
            Some("answers") => {
                wait_for("an engine that answers", || self.world.record());
            }
            Some(line) => wait_for(line, || self.world.log().contains(line).then_some(())),
        }
    }

    fn step(&mut self, step: &Value) {
        let home = self.world.home();
        let file = home.join(text(step, "file"));
        let mode = |key: &str| step[key].as_u64().unwrap() as u32;
        let folder = |path: &std::path::Path, mode| {
            fs::DirBuilder::new().recursive(true).mode(mode).create(path).unwrap();
        };
        let id = text(step, "id");
        match text(step, "do") {
            "run" => self.run(step),
            "exit" => self.end(id),
            "signal" => {
                let (kind, bit) = if text(step, "signal") == "SIGTERM" { (Signal::TERM, 14) } else { (Signal::INT, 1) };
                let pid = self.programs[id].pid;
                signal(pid, kind);
                if step["until"].is_string() {
                    wait_for("the signal in the engine", || {
                        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
                        let caught = status.lines().find_map(|line| line.strip_prefix("SigCgt:")).unwrap();
                        (u64::from_str_radix(caught.trim(), 16).unwrap() >> bit & 1 == 0).then_some(())
                    });
                }
            }
            "log" => wait_for(text(step, "text"), || self.world.log().contains(text(step, "text")).then_some(())),
            "stderr" => self.programs[id].wait_for_stderr(text(step, "text")),
            "alone" => {
                wait_for("the end of each child", || children(self.programs[id].pid).is_empty().then_some(()));
            }
            "token" => self.token = self.world.record().unwrap().source_token,
            "request" => {
                let has_record = step["may"].is_null() || self.world.record().is_some();
                let reply =
                    has_record.then(|| self.world.request(text(step, "route"), step["body"].as_str())).flatten();
                if step["may"].is_null() {
                    self.results.push(json!({ "route": step["route"], "status": reply.unwrap().status_code }));
                }
            }
            "file" => {
                folder(file.parent().unwrap(), mode("folder"));
                let mut options = fs::OpenOptions::new();
                let mut target = options.write(true).create(true).truncate(true).mode(mode("mode")).open(file).unwrap();
                io::Write::write_all(&mut target, self.fill(text(step, "text")).as_bytes()).unwrap();
            }
            "folder" => folder(&file, mode("mode")),
            "link" => symlink(self.fill(text(step, "to")), file).unwrap(),
            "listen" => self.listener = Some(TcpListener::bind(("127.0.0.1", self.world.port)).unwrap()),
            "text" => {
                let content = self.clean(&fs::read_to_string(file).unwrap_or_default());
                self.results.push(json!({ "file": step["file"], "text": content }));
            }
            "files" => {
                let is_late = regex_of(
                    r"^(cache/?|config/asb/usage|state(/asb)?$|state/asb/(last-list\.json|pending|usage|reader))",
                );
                let is_relay = |file: &str| {
                    matches!(file, "run/asb/relay" | "state/asb/run/relay")
                        || file.starts_with("run/asb/relay/")
                        || file.starts_with("state/asb/run/relay/")
                };
                let files = self.world.files().into_iter();
                let files =
                    files.filter(|(file, _)| !is_relay(file) && (step["all"] == true || !is_late.is_match(file)));
                let files: Vec<_> = files.map(|(file, mode)| format!("{file} {mode}")).collect();
                self.results.push(json!({ "files": files }));
            }
            other => panic!("{other}"),
        }
    }
}

fn regex_of(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).unwrap()
}

/// The differences of one case.
fn play(case: &Value) -> Vec<String> {
    let world = World::new();
    let mut play = Play {
        env: Env::new(),
        programs: HashMap::new(),
        listener: None,
        token: String::new(),
        results: Vec::new(),
        world,
    };
    play.env = play.env_of(&case["env"]);
    play.world.env.extend(play.env.clone());
    for step in case["steps"].as_array().unwrap() {
        play.step(step);
    }
    let mut programs = BTreeMap::<String, Vec<String>>::new();
    for line in play.clean(&play.world.log()).lines() {
        let (role, line) = line.split_once(": ").unwrap();
        programs.entry(role.into()).or_default().push(line.into());
    }
    let expected = case["results"].as_array().unwrap();
    let mut faults: Vec<_> = expected
        .iter()
        .zip(&play.results)
        .filter(|(expected, own)| expected != own)
        .map(|(expected, own)| format!("1.26.0: {expected}\n  port: {own}"))
        .collect();
    if json!(programs) != case["programs"] {
        faults.push(format!("1.26.0: {}\n  port: {}", case["programs"], json!(programs)));
    }
    assert_eq!(expected.len(), play.results.len());
    faults
}

#[test]
fn each_life_of_the_engine_and_the_launcher_is_the_one_of_1_26_0() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("../fixtures/engine-process.json")).unwrap();
    assert!(cases.len() > 40);
    let wanted = std::env::var("ASB_TEST_CASE").unwrap_or_default();
    let (next, faults) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let name = text(case, "name");
                    if !name.contains(&wanted) {
                        continue;
                    }
                    let result = std::panic::catch_unwind(|| play(case))
                        .unwrap_or_else(|error| vec![format!("panic: {:?}", error.downcast_ref::<String>())]);
                    faults.lock().unwrap().extend(result.into_iter().map(|fault| format!("{name}\n  {fault}")));
                }
            });
        }
    });
    let faults = faults.into_inner().unwrap();
    assert!(faults.is_empty(), "{} faults\n{}", faults.len(), faults.join("\n"));
}
