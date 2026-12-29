//! `asb agent` as a real process (its engine commands and hook installers), compared with 1.26.0. `make-agent-command.mjs` made each case and its
//! result; `ASB_AGENT_COMMAND=<file>` plays another file. The cases with the Windows rules call the installers of the library.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, Permissions};
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asb::agent::hooks::{HookSetup, agy_hook_setup, claude_hook, codex_hook, mcode_hook_setup};
use asb_core::folder::read_dir_sorted;
use asb_core::js::now_ms;
use asb_core::platform::{Env, Platform};
use asb_core::process::process_start;
use asb_core::safe_file::create_private_dir;
use serde_json::{Value, json};

const PROGRAM: &str = env!("CARGO_BIN_EXE_asb");

/// The letters whose long runs are short in the file.
const LETTERS: &str = "abcdx";

/// `<x*n>` for a run of at least 60 letters x.
fn compress(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(letter) = rest.chars().next() {
        let run = rest.chars().take_while(|next| *next == letter).count();
        let (letters, other) = rest.split_at(run * letter.len_utf8());
        result += &if run >= 60 && LETTERS.contains(letter) { format!("<{letter}*{run}>") } else { letters.to_owned() };
        rest = other;
    }
    result
}

/// The text between `start` and `end` of each placeholder goes to `value`.
fn replace_each(text: &str, start: &str, end: &str, value: impl Fn(&str) -> String) -> String {
    let mut parts = text.split(start);
    let mut result = parts.next().unwrap().to_owned();
    for part in parts {
        let (name, rest) = part.split_once(end).unwrap();
        result += &value(name);
        result += rest;
    }
    result
}

/// The folder and the processes of a case.
struct World<'a> {
    dir: &'a str,
    processes: Vec<(Child, String)>,
}

impl World<'_> {
    fn expand(&self, text: &str) -> String {
        let mut text = text.replace("<D>", self.dir);
        for letter in LETTERS.chars() {
            let start = format!("<{letter}*");
            text = replace_each(&text, &start, ">", |count| letter.to_string().repeat(count.parse().unwrap()));
        }
        let process = |index: &str| &self.processes[index.parse::<usize>().unwrap()];
        let text = replace_each(&text, "<pid:", ">", |index| process(index).0.id().to_string());
        replace_each(&text, "<start:", ">", |index| process(index).1.clone())
    }

    fn normal(&self, text: &str) -> String {
        let mut text = text.replace(self.dir, "<D>");
        for (index, (process, start)) in self.processes.iter().enumerate() {
            text = text.replace(&process.id().to_string(), &format!("<pid:{index}>"));
            text = text.replace(start, &format!("<start:{index}>"));
        }
        let name = "\"reportedAtMs\":";
        let mut parts = text.split(name);
        let mut result = parts.next().unwrap().to_owned();
        for part in parts {
            let digits = part.bytes().take_while(u8::is_ascii_digit).count();
            let rest = if digits == 13 { format!("<time>{}", &part[13..]) } else { part.to_owned() };
            result += &format!("{name}{rest}");
        }
        compress(&result)
    }

    fn make_files(&self, files: &Value) {
        let set_mode = |path: &Path, mode: u32| fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        for file in files.as_array().unwrap() {
            let target = Path::new(self.dir).join(self.expand(file["path"].as_str().unwrap()));
            create_private_dir(target.parent().unwrap()).unwrap();
            if file["dir"] == true {
                fs::create_dir_all(&target).unwrap();
            } else if let Some(link) = file["link"].as_str() {
                symlink(self.expand(link), &target).unwrap();
            } else if file["isPipe"] == true {
                assert!(Command::new("mkfifo").arg(&target).status().unwrap().success());
            } else if let Some(link) = file["hardLink"].as_str() {
                fs::hard_link(Path::new(self.dir).join(link), &target).unwrap();
            } else {
                fs::write(&target, self.expand(file["text"].as_str().unwrap())).unwrap();
            }
            if let Some(mode) = file["mode"].as_u64() {
                set_mode(&target, mode as u32);
            }
        }
    }

    fn list_files(&self, start: &str, files: &mut BTreeMap<String, String>) {
        for name in read_dir_sorted(Path::new(self.dir).join(start)).unwrap_or_default() {
            let file = if start.is_empty() { name } else { format!("{start}/{name}") };
            let path = Path::new(self.dir).join(&file);
            let info = fs::symlink_metadata(&path).unwrap();
            let mode = info.mode() & 0o777;
            let text = if info.is_symlink() {
                format!("link {}", fs::read_link(&path).unwrap().display())
            } else if info.is_dir() {
                self.list_files(&file, files);
                format!("folder {mode:o}")
            } else {
                format!("{mode:o} {}", String::from_utf8_lossy(&fs::read(&path).unwrap()))
            };
            files.insert(self.normal(&file), self.normal(&text));
        }
    }
}

type Requests = Arc<Mutex<Vec<Value>>>;
type Routes = Arc<HashMap<String, Vec<Value>>>;

/// Each route gives its next reply; the last one stays.
fn start_engine(routes: HashMap<String, Vec<Value>>, requests: Requests) -> u16 {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let (routes, next) = (Routes::new(routes), Arc::new(Mutex::new(HashMap::new())));
    std::thread::spawn(move || {
        for socket in server.incoming().map_while(Result::ok) {
            let (routes, requests, next) = (routes.clone(), requests.clone(), next.clone());
            std::thread::spawn(move || answer(socket, port, &routes, &requests, &next));
        }
    });
    port
}

fn answer(
    mut socket: TcpStream,
    port: u16,
    routes: &Routes,
    requests: &Requests,
    next: &Mutex<HashMap<String, usize>>,
) -> Option<()> {
    let mut data = Vec::new();
    let mut chunk = [0; 65536];
    let (head, body) = loop {
        let size = socket.read(&mut chunk).ok().filter(|size| *size > 0)?;
        data.extend_from_slice(&chunk[..size]);
        let Some(end) = data.windows(4).position(|part| part == b"\r\n\r\n") else { continue };
        let head = String::from_utf8_lossy(&data[..end]).into_owned();
        let mut headers = head.lines().filter_map(|line| line.split_once(": "));
        let length = headers.find(|(name, _)| name.eq_ignore_ascii_case("content-length"));
        if data.len() >= end + 4 + length.map_or(0, |(_, length)| length.parse::<usize>().unwrap()) {
            break (head, String::from_utf8_lossy(&data[end + 4..]).into_owned());
        }
    };
    let (line, headers) = head.split_once("\r\n")?;
    let header = |header: &str| {
        let (name, value) = header.split_once(':').unwrap();
        let is_length = name.eq_ignore_ascii_case("content-length") && value.trim() == body.len().to_string();
        let value = if is_length { " <length>" } else { &value.replace(&port.to_string(), "<port>") };
        compress(&format!("{}:{value}", name.to_lowercase()))
    };
    let mut headers: Vec<_> = headers.lines().map(header).collect();
    headers.sort();
    requests.lock().unwrap().push(json!({ "line": line, "headers": headers, "body": body }));
    let words: Vec<_> = line.split(' ').collect();
    let route = if words[0] == "POST" { "POST".to_owned() } else { words[..2].join(" ") };
    let missing = [json!({ "status": 404, "text": r#"{"error":"No such made-up route."}"# })];
    let replies = routes.get(&route).map_or(&missing[..], Vec::as_slice);
    let index = {
        let mut next = next.lock().unwrap();
        let index = next.entry(route).or_default();
        *index += 1;
        *index - 1
    };
    let reply = &replies[index.min(replies.len() - 1)];
    std::thread::sleep(Duration::from_millis(reply["delay"].as_u64().unwrap_or(0)));
    if reply["close"] == true {
        return None;
    }
    let body = replace_each(reply["text"].as_str().unwrap_or(""), "\"<now-", ">\"", |age| {
        (now_ms() - age.parse::<i64>().unwrap()).to_string()
    });
    let status = reply["status"].as_u64().unwrap_or(200);
    let text = reply["raw"].as_str().map_or_else(
        || {
            let length = body.len();
            format!("HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}")
        },
        str::to_owned,
    );
    socket.write_all(text.as_bytes()).ok()?;
    socket.shutdown(Shutdown::Write).ok()
}

fn write_runtime(case: &Value, dir: &Path, engine_port: u16) {
    let own = &case["runtime"];
    let is_fallback = case["env"].get("XDG_STATE_HOME").is_some();
    let folder = dir.join(if is_fallback { "state/asb/run" } else { "run/asb" });
    create_private_dir(&folder).unwrap();
    let port = own["port"].as_u64().unwrap_or(engine_port.into());
    let text = json!({ "schema": 1, "pid": 4242, "port": port, "sourceToken": "c".repeat(64) }).to_string();
    let padding = " ".repeat(own["padding"].as_u64().unwrap_or(0) as usize);
    let file = folder.join("service.json");
    fs::write(&file, own["text"].as_str().unwrap_or(&text).to_owned() + &padding).unwrap();
    let mode = |key: &str, default| Permissions::from_mode(own[key].as_u64().unwrap_or(default) as u32);
    fs::set_permissions(&file, mode("fileMode", 0o600)).unwrap();
    fs::set_permissions(&folder, mode("folderMode", 0o700)).unwrap();
}

/// The installers with the rules of Windows: the exit code, stdout, and stderr.
fn run_installer(args: &[String], env: &Env) -> (i32, String, String) {
    let (stdout, stderr) = (RefCell::new(String::new()), RefCell::new(String::new()));
    let (log, error) = (
        |text: &str| *stdout.borrow_mut() += &format!("{text}\n"),
        |text: &str| *stderr.borrow_mut() += &format!("{text}\n"),
    );
    let setup = HookSetup { platform: Platform::Windows, log: &log, error: &error, ..HookSetup::new(env) };
    let run = match args[0].as_str() {
        "claude-hook" => claude_hook,
        "codex-hook" => codex_hook,
        "agy-hook" => agy_hook_setup,
        _ => mcode_hook_setup,
    };
    let code = run(&args[1..], &setup).unwrap();
    (code, stdout.take(), stderr.take())
}

fn run_program(args: &[String], env: &Env, dir: &Path, stdin: &str) -> (i32, String, String) {
    let mut command = Command::new(PROGRAM);
    command.arg("agent").args(args).current_dir(dir.join("cwd")).env_clear().env("PATH", "/usr/bin:/bin").envs(env);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // The program can end before it took the whole input.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let output = child.wait_with_output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (output.status.code().unwrap(), text(&output.stdout), text(&output.stderr))
}

fn play(case: &Value, root: &Path, index: usize) -> Value {
    let dir = root.join(index.to_string());
    for name in ["", "home", "run", "cwd"] {
        create_private_dir(dir.join(name)).unwrap();
    }
    let mut world = World { dir: dir.to_str().unwrap(), processes: Vec::new() };
    let started = case["processes"].as_array().into_iter().flatten().map(|process| {
        let variables = process["env"].as_array().unwrap().iter();
        let variables = variables.map(|pair| (pair[0].as_str().unwrap(), world.expand(pair[1].as_str().unwrap())));
        let child = Command::new("/usr/bin/sleep").arg("60").env_clear().envs(variables).spawn().unwrap();
        let start = process_start(child.id()).unwrap();
        (child, start)
    });
    world.processes = started.collect();
    world.make_files(&case["before"]);
    let requests = Requests::default();
    if let Some(engine) = case["engine"].as_object() {
        let reply = |reply: &Value| {
            let mut reply = reply.clone();
            if let Some(text) = reply["text"].as_str() {
                reply["text"] = world.expand(text).into();
            }
            reply
        };
        let routes = engine
            .iter()
            .map(|(route, replies)| (route.clone(), replies.as_array().unwrap().iter().map(reply).collect()));
        write_runtime(case, &dir, start_engine(routes.collect(), requests.clone()));
    }
    let fields = case["env"].as_object().unwrap().iter();
    let env: Env = fields.map(|(name, value)| (name.clone(), world.expand(value.as_str().unwrap()))).collect();
    let args = case["args"].as_array().unwrap().iter();
    let args: Vec<_> = args.map(|word| world.expand(word.as_str().unwrap())).collect();
    let (code, stdout, stderr) = if case["platform"] == "win32" {
        run_installer(&args, &env)
    } else {
        run_program(&args, &env, &dir, &world.expand(case["stdin"].as_str().unwrap_or("")))
    };
    for (process, _) in &mut world.processes {
        process.kill().unwrap();
        process.wait().unwrap();
    }
    for file in case["before"].as_array().unwrap().iter().filter(|file| file["mode"] == 0) {
        let locked = dir.join(file["path"].as_str().unwrap());
        fs::set_permissions(locked, Permissions::from_mode(0o700)).unwrap();
    }
    let mut files = BTreeMap::new();
    if !case["files"].is_null() {
        world.list_files("", &mut files);
    }
    let mut asked: Vec<Value> = Vec::new();
    for mut request in requests.lock().unwrap().clone() {
        request["body"] = world.normal(request["body"].as_str().unwrap()).into();
        // A wait for a board asks for the status many times.
        let is_status = request["line"].as_str().unwrap().starts_with("GET /api/agent/status");
        if !is_status || asked.last().is_none_or(|last| last["line"] != request["line"]) {
            asked.push(request);
        }
    }
    let result = json!({ "code": code, "stdout": world.normal(&stdout), "stderr": world.normal(&stderr), "requests": asked,
        "files": if case["files"].is_null() { Value::Null } else { json!(files) } });
    fs::remove_dir_all(&dir).unwrap();
    result
}

#[test]
fn each_agent_command_does_what_1_26_0_does() {
    let text = match std::env::var("ASB_AGENT_COMMAND") {
        Ok(file) => fs::read_to_string(file).unwrap(),
        Err(_) => include_str!("fixtures/agent-command.json").to_owned(),
    };
    let cases: Vec<Value> = serde_json::from_str(&text).unwrap();
    let root = tempfile::tempdir().unwrap();
    let (next, faults) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                while let index = next.fetch_add(1, Ordering::Relaxed)
                    && let Some(case) = cases.get(index)
                {
                    const PARTS: [&str; 5] = ["code", "stdout", "stderr", "requests", "files"];
                    let mut played = play(case, root.path(), index);
                    if PARTS.iter().any(|part| played[part] != case[part]) {
                        // The command gives the engine 1 s for some replies, which is short on a busy PC.
                        played = play(case, root.path(), index);
                    }
                    for part in PARTS {
                        if played[part] != case[part] {
                            faults.lock().unwrap().push(format!(
                                "case {index} {}: {part}\n  args   {}\n  1.26.0 {}\n  port   {}",
                                case["name"], case["args"], case[part], played[part]
                            ));
                        }
                    }
                }
            });
        }
    });
    let faults = faults.into_inner().unwrap();
    assert!(faults.is_empty(), "{} differences in {} cases\n{}", faults.len(), cases.len(), faults.join("\n"));
}
