//! A made-up `asb.exe` for `tests/windows/check-tray.ps1`: the engine and the launcher for the Windows tray. The folder `ASB_CHECK` has its settings, one file
//! for each, and its `log.txt`.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::Duration;

fn folder() -> PathBuf {
    std::env::var_os("ASB_CHECK").expect("the folder of the check").into()
}

fn setting(name: &str) -> String {
    fs::read_to_string(folder().join(name)).unwrap_or_default().trim().into()
}

fn log(line: &str) {
    let mut file = File::options().append(true).create(true).open(folder().join("log.txt")).unwrap();
    writeln!(file, "{line}").unwrap();
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let env = |name| std::env::var(name).unwrap_or_default();
    let (log_flag, window) = (env("ASB_ENGINE_LOG"), env("ASB_OPEN_WINDOW"));
    log(&format!("start [{}] ASB_ENGINE_LOG=[{log_flag}] ASB_OPEN_WINDOW=[{window}]", arguments.join(" ")));
    if arguments == ["engine", "run"] {
        return engine();
    }
    // `<ms> <exit code>`
    let launcher = setting("launcher");
    let (wait, code) = launcher.split_once(' ').unwrap_or(("0", "0"));
    std::thread::sleep(Duration::from_millis(wait.parse().unwrap()));
    std::process::exit(code.parse().unwrap());
}

fn engine() {
    if let Ok(code) = setting("engine").parse() {
        std::process::exit(code);
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let run = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("asb").join("run");
    fs::create_dir_all(&run).unwrap();
    let runtime =
        serde_json::json!({ "schema": 1, "pid": std::process::id(), "port": port, "sourceToken": "0".repeat(64) });
    fs::write(run.join("service.json"), runtime.to_string()).unwrap();
    log("ready");
    for stream in listener.incoming() {
        let mut reader = BufReader::new(stream.unwrap());
        let (mut head, mut length) = (Vec::new(), 0);
        for line in reader.by_ref().lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            head.push(line);
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        log(&format!("{} | {}", head.join(" | "), String::from_utf8_lossy(&body)));
        // `<status> <body>`
        let reply = setting("reply");
        let (status, text) = reply.split_once(' ').unwrap_or(("200", "{}"));
        let start = format!(
            "HTTP/1.1 {status} Made up\r\nContent-Type: application/json; charset=utf-8\r\nConnection: close\r\n\r\n"
        );
        reader.get_mut().write_all(format!("{start}{text}").as_bytes()).unwrap();
        if head[0].contains("/api/engine/stop") && setting("stop") != "stays" {
            return;
        }
    }
}
