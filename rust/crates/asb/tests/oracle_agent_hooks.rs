//! The hook programs as real processes, compared with 1.26.0. `make-agent-hooks.mjs` made each case and its result; `ASB_AGENT_HOOKS=<file>` plays
//! another file.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use asb_core::folder::read_dir_sorted;
use asb_core::hook_install::agy::agy_hook_line;
use asb_core::js::now_ms;
use asb_core::platform::Platform;
use serde_json::{Value, json};

const PROGRAM: &str = env!("CARGO_BIN_EXE_asb");

/// `<X:n>` for a run of at least 50 letters x.
fn compress(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(&"x".repeat(50)) {
        let run = rest[start..].bytes().take_while(|byte| *byte == b'x').count();
        result += &rest[..start];
        result += &format!("<X:{run}>");
        rest = &rest[start + run..];
    }
    result + rest
}

fn expand(text: &str, dir: &Path) -> String {
    let text = text.replace("<D>", dir.to_str().unwrap());
    let mut parts = text.split("<X:");
    let mut result = parts.next().unwrap().to_owned();
    for part in parts {
        let (count, rest) = part.split_once('>').unwrap();
        result += &"x".repeat(count.parse().unwrap());
        result += rest;
    }
    result
}

fn bytes_of(text: &str, dir: &Path) -> Vec<u8> {
    expand(text, dir).split("<BAD>").map(str::as_bytes).collect::<Vec<_>>().join(&0xff)
}

type Requests = Arc<Mutex<Vec<Value>>>;

/// Answers each connection with the next reply; the last one stays.
fn start_engine(replies: Vec<Value>, requests: Requests) -> u16 {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in server.incoming().map_while(Result::ok) {
            let (replies, requests) = (replies.clone(), requests.clone());
            std::thread::spawn(move || answer(socket, port, &replies, &requests));
        }
    });
    port
}

fn answer(mut socket: TcpStream, port: u16, replies: &[Value], requests: &Requests) -> Option<()> {
    let mut data = Vec::new();
    let mut chunk = [0; 65536];
    let (head, body) = loop {
        let size = socket.read(&mut chunk).ok().filter(|size| *size > 0)?;
        data.extend_from_slice(&chunk[..size]);
        let Some(end) = data.windows(4).position(|part| part == b"\r\n\r\n") else { continue };
        let head = String::from_utf8_lossy(&data[..end]).into_owned();
        let length = head
            .lines()
            .filter_map(|line| line.split_once(": "))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"));
        if data.len() >= end + 4 + length.map_or(0, |(_, length)| length.parse::<usize>().unwrap()) {
            break (head, String::from_utf8_lossy(&data[end + 4..]).into_owned());
        }
    };
    let (line, headers) = head.split_once("\r\n")?;
    let header = |header: &str| {
        let (name, value) = header.split_once(':').unwrap();
        format!("{}:{}", name.to_lowercase(), value.replace(&port.to_string(), "<port>"))
    };
    let mut headers: Vec<_> = headers.lines().map(header).collect();
    headers.sort();
    let count = {
        let mut requests = requests.lock().unwrap();
        requests.push(json!({ "line": line, "headers": headers, "body": compress(&body) }));
        requests.len()
    };
    let reply = &replies[count.min(replies.len()) - 1];
    if reply["hang"] == true {
        std::thread::sleep(Duration::from_secs(10));
    }
    std::thread::sleep(Duration::from_millis(reply["delay"].as_u64().unwrap_or(0)));
    if reply["close"] == true {
        return None;
    }
    let body = reply["text"].as_str().map_or_else(String::new, |text| expand(text, Path::new("")));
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

fn list_files(dir: &Path, start: &str, files: &mut BTreeMap<String, String>) {
    for name in read_dir_sorted(dir.join(start)).unwrap_or_default() {
        let file = if start.is_empty() { name } else { format!("{start}/{name}") };
        if ["bin", "io", "run/asb"].contains(&&*file) {
            continue;
        }
        let path = dir.join(&file);
        let info = fs::symlink_metadata(&path).unwrap();
        let mode = info.mode() & 0o777;
        let text = if info.is_symlink() {
            format!("link {}", fs::read_link(&path).unwrap().display())
        } else if info.is_dir() {
            list_files(dir, &file, files);
            format!("folder {mode:o}")
        } else {
            format!("{mode:o} {}", String::from_utf8_lossy(&fs::read(&path).unwrap()))
        };
        files.insert(file, text);
    }
}

/// `<now>` for each time of the run.
fn hide_times(text: &str, started_ms: i64) -> String {
    let mut text = text.to_owned();
    for name in ["\"stateAtMs\":", "\"createdAtMs\":", "\"askAtMs\":"] {
        let mut at = 0;
        while let Some(found) = text[at..].find(name) {
            at += found + name.len();
            let size = text[at..].bytes().take_while(u8::is_ascii_digit).count();
            if text[at..at + size].parse::<i64>().is_ok_and(|time| (started_ms..=now_ms()).contains(&time)) {
                text.replace_range(at..at + size, "<now>");
            }
        }
    }
    text
}

fn make_world(case: &Value, dir: &Path) {
    let set_mode = |path: &Path, mode: u32| fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    for name in ["home", "run", "bin", "io", "cwd"] {
        fs::create_dir(dir.join(name)).unwrap();
        set_mode(&dir.join(name), 0o700);
    }
    for file in case["before"].as_array().unwrap() {
        let target = dir.join(file["path"].as_str().unwrap());
        asb_core::safe_file::create_private_dir(target.parent().unwrap()).unwrap();
        if let Some(link) = file["link"].as_str() {
            symlink(expand(link, dir), &target).unwrap();
            continue;
        }
        if file["dir"] == true {
            asb_core::safe_file::create_private_dir(&target).unwrap();
        } else {
            fs::write(&target, bytes_of(file["text"].as_str().unwrap(), dir)).unwrap();
        }
        set_mode(&target, file["mode"].as_u64().unwrap() as u32);
        if let Some(age) = file["ageMs"].as_u64() {
            let time = SystemTime::now() - Duration::from_millis(age);
            fs::File::open(&target).unwrap().set_modified(time).unwrap();
        }
    }
}

/// Plays a case and gives its results, requests, and files.
fn play(case: &Value, root: &Path, index: usize) -> Value {
    let dir: PathBuf = root.join(index.to_string());
    fs::create_dir(&dir).unwrap();
    make_world(case, &dir);
    let requests = Requests::default();
    if let Some(replies) = case["engine"].as_array() {
        let port = start_engine(replies.clone(), requests.clone());
        let folder = dir.join("run/asb");
        asb_core::safe_file::create_private_dir(&folder).unwrap();
        let runtime = json!({ "schema": 1, "pid": 1, "port": port, "sourceToken": "c".repeat(64) }).to_string();
        asb_core::safe_file::write_atomic(folder.join("service.json"), runtime.as_bytes(), 0o600).unwrap();
    }
    let env = |key: &str| {
        let fields = case[key].as_object().cloned().unwrap_or_default();
        fields.into_iter().map(|(name, value)| (name, expand(value.as_str().unwrap(), &dir))).collect::<Vec<_>>()
    };
    let steps = case["steps"].as_array().unwrap();
    let words = |step: &Value| -> Vec<String> {
        step["args"].as_array().unwrap().iter().map(|word| word.as_str().unwrap().to_owned()).collect()
    };
    let tree = case["tree"].as_str().unwrap();
    let command = |program: &Path| {
        let mut command = Command::new(program);
        command.current_dir(dir.join("cwd")).env_clear().env("PATH", "/usr/bin:/bin").envs(env("env"));
        command
    };
    let started_ms = now_ms();
    let mut identity = String::new();
    let mut results = Vec::new();
    if tree == "pipe" {
        let started = Instant::now();
        let mut child = command(Path::new(PROGRAM))
            .arg("agent")
            .args(words(&steps[0]))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for part in steps[0]["parts"].as_array().unwrap() {
            match part.as_u64() {
                Some(ms) => std::thread::sleep(Duration::from_millis(ms)),
                // The program can end before it took the whole input.
                None => drop(stdin.write_all(&bytes_of(part.as_str().unwrap(), &dir))),
            }
        }
        let kept = (steps[0]["end"] != true).then_some(stdin);
        let output = child.wait_with_output().unwrap();
        drop(kept);
        results.push(json!({ "stdout": compress(&String::from_utf8_lossy(&output.stdout)), "stderr": String::from_utf8_lossy(&output.stderr),
            "code": output.status.code(), "seconds": started.elapsed().as_secs() }));
    } else {
        let agent = dir.join("bin").join(tree);
        fs::hard_link(root.join(tree), &agent).unwrap();
        let mut script = String::new();
        for (at, step) in steps.iter().enumerate() {
            let file = dir.join("io").join(at.to_string()).to_str().unwrap().to_owned();
            fs::write(format!("{file}.in"), bytes_of(step["input"].as_str().unwrap(), &dir)).unwrap();
            let args = words(step);
            let quoted: Vec<_> = args.iter().map(|word| format!("'{word}'")).collect();
            let direct = format!("'{PROGRAM}' agent {}", quoted.join(" "));
            let line = match args.get(1) {
                Some(event) if step["by"] == "line" => agy_hook_line(PROGRAM, event, Platform::Linux),
                _ => direct.clone(),
            };
            fs::write(format!("{file}.sh"), format!("{line}\nexit $?\n")).unwrap();
            let program = if step["by"] == "direct" { direct } else { format!("/bin/sh '{file}.sh'") };
            script += &format!("{program} < '{file}.in' > '{file}.out' 2> '{file}.err'; echo $? > '{file}.code'\n");
        }
        let mut command = command(&agent);
        // The tree waits for the end of its input, else it can end before the look at its start time.
        command.args(["-c", &format!("read -r _; {script}:")]).envs(env("treeEnv"));
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let ticks = asb_core::process::process_start(child.id()).unwrap();
        drop(child.stdin.take());
        identity = format!("\"agyPid\":{},\"agyStartTicks\":\"{ticks}\"", child.id());
        child.wait().unwrap();
        for at in 0..steps.len() {
            let read = |end: &str| {
                String::from_utf8_lossy(&fs::read(dir.join(format!("io/{at}.{end}"))).unwrap()).into_owned()
            };
            let code: i32 = read("code").trim().parse().unwrap();
            results.push(json!({ "stdout": compress(&read("out")), "stderr": read("err"), "code": code }));
        }
    }
    let mut found = BTreeMap::new();
    list_files(&dir, "", &mut found);
    let outer_agy =
        asb_core::focus::agy_process(std::process::id(), |pid, name| fs::read_to_string(format!("/proc/{pid}/{name}")))
            .map(|process| format!(",\"agyPid\":{},\"agyStartTicks\":\"{}\"", process.pid, process.start_ticks));
    let normal = |text: &str| {
        let mut text = text.replace(dir.to_str().unwrap(), "<D>");
        if !identity.is_empty() {
            text = text.replace(&identity, "\"agyPid\":<pid>,\"agyStartTicks\":\"<ticks>\"");
        }
        if let Some(outer) = &outer_agy {
            text = text.replace(outer, "");
        }
        compress(&hide_times(&text, started_ms))
    };
    let files: BTreeMap<_, _> = found.iter().map(|(name, text)| (normal(name), normal(text))).collect();
    let locked = dir.join("locked");
    if locked.exists() {
        fs::set_permissions(locked, Permissions::from_mode(0o700)).unwrap();
    }
    fs::remove_dir_all(&dir).unwrap();
    let requests = requests.lock().unwrap().clone();
    json!({ "results": results, "requests": requests, "files": files })
}

#[test]
fn each_hook_program_does_what_1_26_0_does() {
    let text = match std::env::var("ASB_AGENT_HOOKS") {
        Ok(file) => fs::read_to_string(file).unwrap(),
        Err(_) => include_str!("fixtures/agent-hooks.json").to_owned(),
    };
    let cases: Vec<Value> = serde_json::from_str(&text).unwrap();
    let root = tempfile::tempdir().unwrap();
    // Copies before the threads start: a program that another thread starts would keep a file open for writing, and Linux starts no such file.
    for case in &cases {
        fs::copy("/bin/sh", root.path().join(case["tree"].as_str().unwrap())).unwrap();
    }
    let (next, faults) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(case) = cases.get(index) else { break };
                    const PARTS: [&str; 3] = ["results", "requests", "files"];
                    let mut played = play(case, root.path(), index);
                    // On a busy computer a time limit of the program can end first, so only a case that differs two times is a fault.
                    if PARTS.iter().any(|part| played[*part] != case[*part]) {
                        println!("the first play of case {index} {}: {played}", case["name"]);
                        played = play(case, root.path(), cases.len() + index);
                    }
                    for part in PARTS {
                        if played[part] != case[part] {
                            let text = format!(
                                "case {index} {}: {part}\n  1.26.0 {}\n  port   {}\n  {}",
                                case["name"], case[part], played[part], case["steps"]
                            );
                            faults.lock().unwrap().push(text);
                        }
                    }
                }
            });
        }
    });
    let faults = faults.into_inner().unwrap();
    assert!(faults.is_empty(), "{} differences in {} cases\n{}", faults.len(), cases.len(), faults.join("\n"));
}
