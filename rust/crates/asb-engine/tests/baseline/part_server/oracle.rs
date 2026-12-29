//! The server against `fixtures/asb-server.json`, which `fixtures/make-asb-server.mjs` made with 1.26.0 and Node.js 24: the same requests, the same calls of
//! the services, and the same events.

use std::sync::LazyLock;

use asb_core::path;
use asb_engine::group::{MemberChat, MemberMessage, PeerDevice, Reply};

use super::*;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/asb-server.json");
    let file = std::env::var("ASB_SERVER_VALUES").unwrap_or_else(|_| default.into());
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
});

/// The places of a body for the last IDs of a kind.
const PLACES: [&str; 3] = ["request", "message", "file"];
/// The cursor of the made-up member.
const MEMBER_OLDER: &str = "made-up.cursor";

struct Case {
    engine: Engine,
    is_talk: bool,
    /// The folder of the transcripts and the palette.
    root: String,
    /// The IDs of the open requests and the uploaded files, the last one first.
    asked: Vec<String>,
    uploads: Vec<String>,
    older: String,
    clients: Vec<Client>,
    etag: String,
    /// The tags of the lists with a random request ID.
    tags: Vec<String>,
    palette_file: String,
    warnings: Rc<Cell<u64>>,
}

impl Case {
    async fn new(setup: &Value) -> Self {
        let names = setup["has"].as_array().unwrap().iter().map(|name| str(name).to_owned()).collect();
        let warnings = Rc::<Cell<u64>>::default();
        let mut palette_file = String::new();
        let folder = short_folder();
        let root = at(&folder, "").trim_end_matches(path::SEP).to_owned();
        let start = Setup {
            token: if setup["token"] == "" { "" } else { TOKEN },
            is_service: setup["service"] == true,
            has: names,
            board: with_folder(&setup["board"], &root),
            holds_scan: false,
        };
        let is_talk = setup["isTalk"] == true;
        for (name, content) in setup["files"].as_object().into_iter().flatten() {
            let file = at(&folder, name);
            std::fs::create_dir_all(std::path::Path::new(&file).parent().unwrap()).unwrap();
            let content = usize::try_from(content.as_u64().unwrap()).unwrap();
            let content = str(&VALUES["contents"][content]).replace("<folder>/codex", &at(&root, "codex"));
            if name.contains("sqlite") || name.ends_with(".db") {
                rusqlite::Connection::open(file).unwrap().execute_batch(&content).unwrap();
            } else {
                std::fs::write(file, content).unwrap();
            }
        }
        let engine = start
            .start_with(|_, options| {
                palette_file = at(&folder, "palette/palette.json");
                std::fs::create_dir(at(&folder, "palette")).unwrap();
                if let Some(text) = setup["palette"].as_str() {
                    std::fs::write(&palette_file, text).unwrap();
                }
                if setup["hasPaletteFile"] == true {
                    options.palette_path.clone_from(&palette_file);
                }
                if setup["inbox"] == true {
                    let connectors = json!({ "work": {
                        "app": "chatgpt", "title": "Work é", "secret": "made-up", "deviceId": "made-up",
                    } });
                    let config = at(&options.env["XDG_CONFIG_HOME"], "asb");
                    std::fs::create_dir_all(&config).unwrap();
                    let text = json!({ "schema": 2, "connectors": connectors }).to_string();
                    std::fs::write(at(&config, "connector.json"), text).unwrap();
                }
                if is_talk {
                    options.home.clone_from(&root);
                }
                options.max_usage_import_bytes = setup["limit"].as_u64().unwrap().try_into().unwrap();
                let count = warnings.clone();
                options.log = Box::new(move |_| count.set(count.get() + 1));
            })
            .await;
        let mut engine = engine;
        // The folder of the palette goes with the engine.
        engine.palette = Some(folder);
        engine.fakes.switches.replace(setup.clone());
        engine.fakes.faults.replace(setup["plan"].clone());
        if is_talk {
            let text = json!([{ "id": "work", "projectsDir": at(&root, "projects") }]);
            engine.fakes.replies.borrow_mut().insert("readSources".to_owned(), text);
        }
        // The first scan of a service.
        settle_files().await;
        Self {
            engine,
            is_talk,
            root,
            asked: Vec::new(),
            uploads: Vec::new(),
            older: "none".to_owned(),
            clients: Vec::new(),
            etag: "\"none\"".to_owned(),
            tags: Vec::new(),
            palette_file,
            warnings,
        }
    }

    /// A body with the last IDs and the long texts.
    fn fill(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for (name, ids) in PLACES.iter().zip([&self.asked, &*self.engine.fakes.messages.borrow(), &self.uploads]) {
            for place in 0..2 {
                let id = ids.get(place).cloned().unwrap_or_else(|| "e".repeat(32));
                text = text.replace(&format!("<{name} {place}>"), &id);
            }
        }
        for length in [4000, 4001, 12_000, 12_001] {
            text = text.replace(&format!("<long {length}>"), &"\u{1fa81}".repeat(length));
        }
        for length in [60, 61] {
            text = text.replace(&format!("<lines {length}>"), &vec!["x"; length].join("\\n"));
        }
        text
    }

    fn see_older(&mut self, text: &str) {
        let older = text.split_once("\"older\":\"").and_then(|(_, rest)| rest.split_once('"'));
        if let Some((older, _)) = older.filter(|(older, _)| *older != MEMBER_OLDER) {
            self.older = older.to_owned();
            self.tags.push(older.to_owned());
        }
    }

    async fn send(&self, step: &Value) -> Answer {
        let port = self.engine.port.to_string();
        let older = asb_core::uri::encode_component(&self.older);
        let place =
            |text: &Value| str(text).replace("<port>", &port).replace("<etag>", &self.etag).replace("<older>", &older);
        let headers = step["headers"].as_array().unwrap();
        let headers: Vec<(&str, String)> = headers.iter().map(|pair| (str(&pair[0]), place(&pair[1]))).collect();
        let headers: Vec<(&str, &str)> = headers.iter().map(|(name, value)| (*name, value.as_str())).collect();
        let body = match step["size"].as_u64() {
            Some(size) => Some(format!("{{\"x\":\"{}\"}}", "x".repeat(size.try_into().unwrap()))),
            None if self.is_talk => step["body"].as_str().map(|body| self.fill(body)),
            None => step["body"].as_str().map(|body| body.replace("\"<port>\"", &port)),
        };
        let path = place(&step["path"]);
        let mut answer = self.engine.send(str(&step["method"]), &path, &headers, body.as_deref()).await;
        // 1.26.0 gave only the chats of agy and Codex a tag, which is weak.
        if path.contains("/chat") && answer.header("etag").is_some_and(|etag| !etag.starts_with("W/")) {
            answer.headers.remove("etag");
        }
        answer
    }

    async fn request(&mut self, step: &Value) -> Value {
        let answer = self.send(step).await;
        self.see(step, &answer)
    }

    /// Two requests, of which the first one waits in the service with this name until the other one waits too or is done.
    async fn held(&mut self, name: &str, first: &Value, second: &Value) -> Value {
        let is_done = [Cell::new(false), Cell::new(false)];
        let fakes = self.engine.fakes.clone();
        fakes.hold(name);
        let seen = || fakes.calls.borrow().iter().filter(|call| call[0] == name).count();
        // The number of calls of the first request, or no number before it waits.
        let before = Cell::new(usize::MAX);
        let first_waits = || is_done[0].get() || seen() > 0;
        let one = async {
            let answer = self.send(first).await;
            is_done[0].set(true);
            answer
        };
        let two = async {
            until("first request", first_waits).await;
            before.set(seen());
            let answer = self.send(second).await;
            is_done[1].set(true);
            answer
        };
        let release = async {
            until("first request", first_waits).await;
            until("second request", || is_done[1].get() || seen() > before.get()).await;
            fakes.release(name);
        };
        let (one, two, ()) = tokio::join!(one, two, release);
        json!([self.see(first, &one), self.see(second, &two)])
    }

    /// The reply, and what the next steps need of it.
    fn see(&mut self, step: &Value, answer: &Answer) -> Value {
        let path = str(&step["path"]);
        if let Some(etag) = answer.header("etag") {
            self.etag = etag.to_owned();
        }
        if let Some(id) = answer.body.strip_prefix("{\"fileId\":\"").and_then(|rest| rest.get(..32)) {
            self.engine.fakes.ids.borrow_mut().push(id.to_owned());
            self.uploads.insert(0, id.to_owned());
        }
        let is_chat = path.contains("/chat");
        if is_chat {
            self.see_older(&answer.body);
            self.tags.extend(answer.header("etag").map(|etag| etag[3..25].to_owned()));
        }
        if path.starts_with("/api/agent/")
            && let Some((_, id)) = answer.body.split_once("\"requestId\":\"")
            && let Some(id) = id.strip_suffix("\"}")
        {
            if self.is_talk {
                self.asked.insert(0, id.to_owned());
            }
            let mut ids = self.engine.fakes.ids.borrow_mut();
            if !ids.iter().any(|known| known == id) {
                ids.push(id.to_owned());
            }
        }
        if let Some(etag) = answer.header("etag")
            && !is_chat
            && self.engine.fakes.ids.borrow().iter().any(|id| answer.body.contains(id))
        {
            self.tags.push(etag.trim_matches('"').to_owned());
        }
        json!([answer.status, answer.headers, answer.body])
    }

    async fn member_reply(&mut self, reply: Option<Reply>) -> Value {
        let Some(reply) = reply else { return Value::Null };
        let Ok(reply) = reply.await else { return "error".into() };
        let text = js::stringify_lossless(&reply.body);
        self.see_older(&text);
        json!([reply.status, text])
    }

    async fn step(&mut self, name: &str, args: &[Value]) -> String {
        self.engine.fakes.calls.take();
        let engine = &self.engine;
        let mut reply = Value::Null;
        match name {
            "request" => reply = self.request(&args[0]).await,
            "connect" | "again" => {
                // `again`: a stream ends, and the next one starts at once.
                if name == "again" {
                    let client = self.clients.remove(args[1].as_u64().unwrap().try_into().unwrap());
                    engine.leave(client).await;
                }
                let id = str(&args[0]);
                let query = if id.is_empty() { String::new() } else { format!("?ui={id}") };
                let client = engine.events(&query).await;
                reply = json!([client.head.status, client.head.headers]);
                // The first stream of a window starts the watch of the connector inbox. Its first scan reads files and always sends an event.
                if client.is_window && !self.clients.iter().any(|client| client.is_window) {
                    let has_scan = || client.events.borrow().iter().any(|event| event.contains("\"connector-inbox\""));
                    until("first inbox scan", has_scan).await;
                }
                self.clients.push(client);
                settle_files().await;
            }
            "leave" => {
                let client = self.clients.remove(args[0].as_u64().unwrap().try_into().unwrap());
                engine.leave(client).await;
            }
            "held" => reply = self.held(str(&args[0]), &args[1], &args[2]).await,
            "replies" => {
                let replies = &mut *engine.fakes.replies.borrow_mut();
                replies.retain(|name, _| name == "readSources");
                replies.extend(args[0].as_object().unwrap().clone());
            }
            "add" => {
                let file = std::path::PathBuf::from(format!("{}/{}", self.root, str(&args[0])));
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                let mut file = std::fs::OpenOptions::new().append(true).create(true).open(file).unwrap();
                std::io::Write::write_all(&mut file, str(&args[1]).as_bytes()).unwrap();
            }
            "cut" => {
                let file = std::fs::OpenOptions::new().write(true).open(format!("{}/{}", self.root, str(&args[0])));
                if let Ok(file) = file {
                    file.set_len(200).unwrap();
                }
            }
            "answerLocal" => {
                let body = js::parse_lossless(&self.fill(str(&args[1]))).unwrap();
                let answer = engine.server.answer_local_thread(str(&args[0]), body, device_of(&args[2]));
                reply = self.member_reply(answer).await;
            }
            "chatMember" => {
                let chat = MemberChat {
                    thread_id: str(&args[0]).to_owned(),
                    tools: args[1]["tools"] == true,
                    before: args[1]["before"].as_str().map(|before| before.replace("<older>", &self.older)),
                    limit: args[1]["limit"].as_u64().map(|limit| limit.try_into().unwrap()),
                };
                reply = self.member_reply(Some(engine.server.chat_member(chat))).await;
            }
            "messageMember" => {
                let body = js::parse_lossless(&self.fill(str(&args[1]))).unwrap();
                let message = MemberMessage {
                    thread_id: str(&args[0]).to_owned(),
                    message_id: body.get("messageId").cloned(),
                    text: body.get("text").cloned(),
                    files: body.get("files").cloned(),
                    device: device_of(&args[2]).unwrap(),
                    file_device_id: args[3].as_str().map(str::to_owned),
                    is_from_board: args[4] == true,
                };
                reply = self.member_reply(Some(engine.server.message_member(message))).await;
            }
            "clock" => engine.clock.add(args[0].as_i64().unwrap()),
            "board" => drop(engine.fakes.board.replace(with_folder(&args[0], &self.root))),
            "plan" => drop(engine.fakes.faults.replace(args[0].clone())),
            "invalidate" => {
                let change = Invalidation { hard: args[0] == true, dirty: args[1] == true };
                engine.server.invalidate_dashboard("made-up", change);
            }
            "sound" => reply = engine.server.play_board_sound(str(&args[0])).into(),
            "open" => reply = json!([engine.server.is_board_open(), engine.server.has_open_phone_requests()]),
            _ => panic!("{name}"),
        }
        self.engine.time(1000).await;
        let mut events = Vec::new();
        for client in &self.clients {
            events.push(client.take(&self.engine).await);
        }
        let file = (name == "request" && args[0]["path"] == "/api/palette").then(|| {
            let code = |error: std::io::Error| asb_core::process::error_code(&error).to_string();
            std::fs::read_to_string(&self.palette_file).unwrap_or_else(code)
        });
        // The tag of an event reads the machines in a turn of its own. The tag itself shows what it read.
        let mut calls = self.engine.fakes.calls.take();
        calls.retain(|call| call[0] != "machines");
        let result = json!([reply, calls, events, file]);
        let result = js::stringify(&result);
        let own_folder = at(&self.engine.folder, "");
        let folders = [self.root.as_str(), own_folder.trim_end_matches(path::SEP)];
        let mut result =
            if self.is_talk { folders.iter().fold(result, |text, folder| hide_folder(text, folder)) } else { result }
                .replace(&format!("127.0.0.1:{}", self.engine.port), "127.0.0.1:<port>")
                .replace(&format!("\\\"pid\\\":{}", std::process::id()), "\\\"pid\\\":0");
        for (place, id) in self.engine.fakes.ids.borrow().iter().enumerate() {
            result = result.replace(id, &format!("<id {place}>"));
        }
        for tag in &self.tags {
            result = result.replace(tag, "<tag>");
        }
        result
    }
}

/// A JSON text with `<folder>/a/b` in place of the paths of a folder. On Windows, each JSON text in a JSON text doubles the separators.
fn hide_folder(text: String, folder: &str) -> String {
    if cfg!(unix) {
        return text.replace(folder, "<folder>");
    }
    (1..5).rev().fold(text, |text, level| {
        let separator = path::SEP.to_string().repeat(1 << level);
        let folder = folder.replace(path::SEP, &separator);
        if !text.contains(&folder) {
            return text;
        }
        let paths = format!(r#"{}((?:\\{{{}}}[^"\\]+)*)"#, regex::escape(&folder), 1 << level);
        let hide = |found: &regex::Captures<'_>| format!("<folder>{}", found[1].replace(&separator, "/"));
        regex::Regex::new(&paths).unwrap().replace_all(&text, hide).into_owned()
    })
}

/// The board with the folder of this case in the paths of its rows.
fn with_folder(board: &Value, root: &str) -> Value {
    fn fill(value: &mut Value, root: &str) {
        match value {
            Value::String(text) => {
                if let Some(rest) = text.strip_prefix("<folder>") {
                    *text = at(root, rest);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| fill(item, root)),
            Value::Object(fields) => fields.values_mut().for_each(|field| fill(field, root)),
            _ => {}
        }
    }
    let mut board = board.clone();
    fill(&mut board, root);
    board
}

fn device_of(device: &Value) -> Option<PeerDevice> {
    let id = device["id"].as_str()?.to_owned();
    Some(PeerDevice { id, name: str(&device["name"]).into() })
}

#[test]
fn the_server_answers_calls_and_tells_the_same_as_the_baseline() {
    let cases = VALUES["cases"].as_array().unwrap();
    let mut results = Vec::new();
    let mut requests = 0;
    for (number, case) in cases.iter().enumerate() {
        run(async {
            let mut model = Case::new(&case["setup"]).await;
            results.push((
                format!("{number} warnings"),
                model.warnings.get().into(),
                case["setup"]["warnings"].clone(),
            ));
            for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
                let name = str(&step[0]);
                requests += usize::from(name == "request");
                let got = model.step(name, step[1].as_array().unwrap()).await;
                let wanted = str(&step[2]);
                let digest = || {
                    let digest = Sha256::digest(&got);
                    format!("#{}", digest[..8].iter().map(|byte| format!("{byte:02x}")).collect::<String>())
                };
                // The fixture has the hash of a long result.
                if got != wanted && !(wanted.starts_with('#') && digest() == wanted) {
                    // Each later step can differ for the same reason.
                    results.push((format!("{number}.{index} {step}"), got.into(), wanted.into()));
                    break;
                }
            }
        });
    }
    compare(results);
    assert!(requests >= 600 || cases.len() < 100, "{requests}");
}
