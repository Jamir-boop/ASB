//! The comparison with 1.26.0: `fixtures/connector.json`, which `fixtures/make-connector.mjs` made with the baseline and Node.js 24.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use asb_core::connector::{
    InboxError, InboxMessage, ack_inbox, connector_inbox_summary, inbox_tail, read_config, read_inbox,
};
use asb_core::js::Units;
use asb_core::safe_file::set_mode;
use asb_engine::connector::{Post, board_summary, callback_allowed, forget_events, sign_webhook, valid_webhook_secret};
use asb_engine::http::{Request, Response, ServerSettings, tls};
use regex::Regex;
use tokio::net::TcpListener;

use super::*;
use crate::http::{compare, identity};

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/connector.json");
    let file = std::env::var("ASB_CONNECTOR_VALUES").unwrap_or_else(|_| default.into());
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
});

fn rows(table: &str) -> &'static [Value] {
    let rows = VALUES[table].as_array().unwrap();
    assert!(rows.len() > 1, "{table}");
    rows
}

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

/// The entries of an object, or none for null.
fn fields(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

fn number(value: &Value) -> u64 {
    value.as_u64().unwrap()
}

/// The body of a scripted reply.
fn body_of(reply: &Value) -> String {
    str(&reply["body"]).to_owned() + &" ".repeat(reply["spaces"].as_u64().unwrap_or(0) as usize)
}

fn object(entries: &[(&str, Lossless)]) -> Lossless {
    Lossless::Object(entries.iter().map(|(key, value)| (Units::from(*key), value.clone())).collect())
}

fn text_value(text: &str) -> Lossless {
    Lossless::String(Units::from(text))
}

/// The names in braces and the values of this run.
#[derive(Clone)]
struct Names(BTreeMap<&'static str, String>);

impl Names {
    fn fill(&self, text: &str) -> String {
        self.0.iter().fold(text.to_owned(), |text, (name, value)| text.replace(&format!("{{{name}}}"), value))
    }

    fn fill_value(&self, value: &Value) -> Value {
        js::parse(&self.fill(&js::stringify(value))).unwrap()
    }
}

type Seen = Rc<RefCell<Vec<(String, String)>>>;

/// A server that gives its replies in turn, and the last one again and again. `close` ends the connection with no reply.
async fn scripted(routes: &'static Value, seen: &Seen, names: &Names, is_gateway: bool) -> Server {
    let counts: Rc<RefCell<HashMap<String, usize>>> = Rc::default();
    let (seen, names) = (seen.clone(), names.clone());
    let handler = move |mut request: Request, response: Response| {
        let (counts, seen, names) = (counts.clone(), seen.clone(), names.clone());
        async move {
            let bytes = request.body.bytes(usize::MAX).await.unwrap();
            let route = format!("{} {}", request.method, request.target);
            seen.borrow_mut().push((route.clone(), String::from_utf8(bytes.to_vec()).unwrap()));
            let count = {
                let mut counts = counts.borrow_mut();
                let count = counts.entry(route.clone()).or_default();
                *count += 1;
                *count
            };
            let reply = |status, body: String| asb_engine::http::Reply::new(status).sized(body.into_bytes());
            match routes[&route].as_array().map(|replies| &replies[count.min(replies.len()) - 1]) {
                None => drop(response.send(reply(404, r#"{"error":"Route is not available in ASB."}"#.into()))),
                Some(Value::String(_)) => response.destroy(),
                Some(scripted) => {
                    drop(response.send(reply(number(&scripted["status"]) as u16, names.fill(&body_of(scripted)))));
                }
            }
        }
    };
    let tls = is_gateway.then(|| tls::server_config(&identity(&["gateway"])).unwrap());
    Server::listen(([127, 0, 0, 1], 0).into(), ServerSettings::LOOPBACK, tls, handler).await.unwrap()
}

/// What stands on the port of the connector or of the public address.
enum Service {
    Silent(TcpListener),
    Http(Server),
}

impl Service {
    async fn start(kind: &'static Value) -> Self {
        if kind == "silent" {
            return Self::Silent(TcpListener::bind("127.0.0.1:0").await.unwrap());
        }
        let handler = move |mut request: Request, response: Response| async move {
            let _ = request.body.bytes(usize::MAX).await;
            let (status, body) =
                if kind == "plain" { (200, String::new()) } else { (number(&kind["status"]) as u16, body_of(kind)) };
            response.send(asb_engine::http::Reply::new(status).sized(body.into_bytes()));
        };
        let tls = kind["certificate"].as_str().map(|name| tls::server_config(&identity(&[name])).unwrap());
        let address = ([127, 0, 0, 1], 0).into();
        Self::Http(Server::listen(address, ServerSettings::LOOPBACK, tls, handler).await.unwrap())
    }

    fn port(&self) -> u16 {
        match self {
            Self::Silent(listener) => listener.local_addr().unwrap().port(),
            Self::Http(server) => server.address().port(),
        }
    }
}

/// The files of a folder and its parts, by their path in `home`.
fn files_of(home: &str, folder: &str, files: &mut BTreeMap<String, String>) {
    let path = at(home, folder);
    for name in asb_core::folder::read_dir_sorted(&path).unwrap_or_default() {
        let part = format!("{folder}/{name}");
        if std::fs::metadata(at(home, &part)).unwrap().is_dir() {
            files_of(home, &part, files);
        } else {
            files.insert(part.clone(), std::fs::read_to_string(at(home, &part)).unwrap());
        }
    }
}

/// Runs one command as `make-connector.mjs` does. The result: what it did, and what the baseline did with the values of this run.
async fn command(row: &'static Value) -> (Value, Value) {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""secret": "([A-Za-z0-9_-]{43})""#).unwrap());
    static TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""atMs":\d+"#).unwrap());
    let folder = short_folder();
    let home = folder.path().to_str().unwrap();
    let pin = tls::fingerprint(&identity(&["gateway"]).chain[0]);
    let mut names = Names([("HOME", home.to_owned()), ("PIN", pin)].into());
    let seen = Seen::default();
    let mut services = Vec::new();
    for (name, key) in [("SERVICE", "service"), ("PUBLIC", "publicService")] {
        if !row[key].is_null() {
            let service = Service::start(&row[key]).await;
            names.0.insert(name, service.port().to_string());
            services.push(service);
        }
    }
    let mut servers = Vec::new();
    if !row["gateway"].is_null() {
        let server = scripted(&row["gateway"], &seen, &names, true).await;
        names.0.insert("GATEWAY", server.address().port().to_string());
        servers.push(server);
    }
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    names.0.insert("CLOSED", unused.local_addr().unwrap().port().to_string());
    drop(unused);
    for made in list(&row["folders"]) {
        std::fs::create_dir_all(at(home, str(made))).unwrap();
    }
    for (file, text) in fields(&row["files"]) {
        let file = folder.path().join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, names.fill(str(text))).unwrap();
    }
    if !row["engine"].is_null() {
        let server = scripted(&row["engine"], &seen, &names, false).await;
        write_service_file(home, server.address().port());
        servers.push(server);
    }
    let mut cli = Cli::new(home);
    cli.env.extend(fields(&row["env"]).map(|(name, value)| (name.clone(), str(value).to_owned())));
    let args: Vec<String> = list(&row["args"]).iter().map(|arg| names.fill(str(arg))).collect();
    let stdin: Vec<u8> = str(&row["stdin"]).chars().map(|letter| u8::try_from(letter).unwrap()).collect();
    let code = cli.run_with(&args.iter().map(String::as_str).collect::<Vec<_>>(), &stdin, None).await;
    let mut after = BTreeMap::new();
    files_of(home, "config", &mut after);
    files_of(home, "state", &mut after);
    let before = js::stringify(&row["files"]);
    let new_secrets: Vec<String> = after
        .values()
        .flat_map(|text| SECRET.captures_iter(text))
        .map(|found| found[1].to_owned())
        .filter(|secret| !before.contains(secret))
        .collect();
    let after: BTreeMap<_, _> =
        after.iter().map(|(file, text)| (file, TIME.replace_all(text, r#""atMs":0"#).into_owned())).collect();
    let got =
        json!({ "code": code, "out": cli.out.all(), "err": cli.err.all(), "seen": *seen.borrow(), "after": after });
    let got = new_secrets.iter().fold(js::stringify(&got), |text, secret| text.replace(secret, "{SECRET}"));
    let wanted: serde_json::Map<_, _> =
        ["code", "out", "err", "seen", "after"].map(|key| (key.to_owned(), row[key].clone())).into_iter().collect();
    (js::parse(&got).unwrap(), names.fill_value(&wanted.into()))
}

pub fn write_service_file(home: &str, port: u16) {
    let file = at(home, "runtime/asb/service.json");
    let folder = at(home, "runtime/asb");
    std::fs::create_dir_all(&folder).unwrap();
    let value = json!({ "schema": 1, "pid": std::process::id(), "port": port, "sourceToken": "c".repeat(64) });
    std::fs::write(&file, js::stringify(&value)).unwrap();
    set_mode(folder, 0o700).unwrap();
    set_mode(file, 0o600).unwrap();
}

#[test]
#[cfg_attr(windows, ignore = "the values have the paths and the file modes of Linux")]
fn connector_commands_are_as_in_the_baseline() {
    let mut results = Vec::new();
    for row in rows("commands") {
        let (got, wanted) = limited(command(row));
        for key in ["code", "out", "err", "seen", "after"] {
            results.push((format!("{} {key}", row["name"]), got[key].clone(), wanted[key].clone()));
        }
    }
    compare(results);
}

/// The bytes of a reply with the made-up date of the values.
fn without_date(text: &str) -> String {
    static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new("\r\nDate: [^\r]+").unwrap());
    DATE.replace(text, "\r\nDate: {DATE}").into_owned()
}

async fn mcp_server(row: &'static Value) -> Value {
    let world = World::new(js::parse(str(&row["config"])).unwrap());
    world.now.set(1_766_000_000_000.0);
    let replies = &row["replies"];
    world.answer(move |route| match &replies[route] {
        Value::Null => reply(404, json!({ "error": "No route." })),
        scripted => match scripted["error"].as_str() {
            Some(error) => Err((error, scripted["sent"].as_bool().unwrap())),
            None => Ok((number(&scripted["status"]) as u16, js::parse_lossless(str(&scripted["body"])).ok())),
        },
    });
    let events = world.folder.path().join("events.json");
    match row["store"].as_str() {
        Some("folder") => std::fs::create_dir(&events).unwrap(),
        Some(text) => std::fs::write(&events, text).unwrap(),
        None => {}
    }
    let logs = Lines::default();
    let (post_log, log) = (logs.clone(), logs.clone());
    let post: Post = Rc::new(move |url, headers, body| {
        let names: Vec<&str> = headers.iter().map(|(name, _)| *name).collect();
        let id = &headers.iter().find(|(name, _)| *name == "X-MCP-Subscription-Id").unwrap().1;
        post_log.push(format!("POST {} {} {id}", js::stringify(&json!(url)), names.join(",")));
        let challenge = js::parse(&body).unwrap()["challenge"].clone();
        Box::pin(async move { Ok((200, js::stringify(&json!({ "challenge": challenge })))) })
    });
    let options = EventsOptions {
        file: events.clone(),
        post,
        hosts: vec!["connectors.api.openai.com".into()],
        log: Rc::new(move |line| log.push(line)),
    };
    let service = world.serve(Some(options)).await;
    let mut results = Vec::new();
    for asked in list(&row["requests"]) {
        let method = asked["method"].as_str().unwrap_or("POST");
        let path = asked["path"].as_str().map_or_else(|| format!("/mcp/{}", secret("a")), str::to_owned);
        let headers: Vec<_> = fields(&asked["headers"]).map(|(name, value)| (name.as_str(), str(value))).collect();
        let body = if asked["body"].is_null() { String::new() } else { body_of(asked) };
        results.push(without_date(&request(service.port, method, &path, &headers, &body).await.text));
    }
    service.close().await;
    let read = |file: &Path| {
        asb_core::runtime_text::read_text(file).unwrap_or_else(|error| asb_core::process::error_code(&error))
    };
    json!({ "results": results, "asked": *world.asked.borrow(), "logs": logs.all(), "eventsAfter": read(&events),
        "usageAfter": read(&world.usage()) })
}

#[test]
fn connector_replies_are_as_in_the_baseline() {
    static MESSAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""messageId":"[0-9a-f]{32}""#).unwrap());
    let mut results = Vec::new();
    for row in rows("servers") {
        let mut got = limited(mcp_server(row));
        let mut wanted = row.clone();
        for asked in got["asked"].as_array_mut().unwrap() {
            if let Value::String(body) = &asked[3] {
                asked[3] = MESSAGE.replace(body, r#""messageId":"{ID}""#).into();
            }
        }
        for asked in wanted["asked"].as_array_mut().unwrap() {
            // A token in a list goes into the header as its text.
            if let Value::Array(token) = &asked[0] {
                asked[0] = token[0].clone();
            }
        }
        for line in wanted["logs"].as_array_mut().unwrap() {
            // `new URL` of the real POST gives U+FFFD for a lone surrogate; the port does it before.
            *line = str(line).replace("\\ud800", "\u{FFFD}").into();
        }
        for (index, request) in list(&row["requests"]).iter().enumerate() {
            let name = format!("{} {index} {request}", row["name"]);
            results.push((name, got["results"][index].clone(), wanted["results"][index].clone()));
        }
        for key in ["asked", "logs", "eventsAfter", "usageAfter"] {
            results.push((format!("{} {key}", row["name"]), got[key].clone(), wanted[key].clone()));
        }
    }
    compare(results);
}

#[test]
fn connector_tunnel_commands_are_as_in_the_baseline() {
    let mut results = Vec::new();
    for row in rows("tunnels") {
        let folder = short_folder();
        let home = folder.path().to_str().unwrap();
        std::fs::create_dir(at(home, "asb")).unwrap();
        std::fs::write(at(home, "asb/connector.json"), str(&row["config"])).unwrap();
        let (lines, calls) = (Lines::default(), RefCell::new(Vec::new()));
        let exec = |file: &str, args: &[&str], timeout: u64| {
            lines.push(format!("run {file}"));
            let reply = &row["replies"][calls.borrow().len()];
            let mut call: Vec<Value> = vec![file.into()];
            call.extend(args.iter().map(|arg| Value::from(*arg)));
            call.push(timeout.into());
            calls.borrow_mut().push(call);
            let text = |key: &str| reply[key].as_str().map(str::to_owned);
            match reply {
                Value::Null => Ok(ExecOutput { stdout: String::new(), stderr: String::new() }),
                Value::String(stdout) => Ok(ExecOutput { stdout: stdout.clone(), stderr: String::new() }),
                _ => Err(ExecError {
                    message: text("message").unwrap_or_else(|| "x".into()),
                    code: text("code"),
                    stdout: text("stdout").unwrap_or_default(),
                    stderr: text("stderr").unwrap_or_default(),
                }),
            }
        };
        let env = env(&[("HOME", home), ("XDG_CONFIG_HOME", home), ("PATH", home)]);
        let error_lines = lines.clone();
        let args: Vec<String> = list(&row["args"]).iter().map(|arg| str(arg).to_owned()).collect();
        let mut io = MainIo {
            env: &env,
            platform: [Platform::Linux, Platform::MacOs, Platform::Windows]
                .into_iter()
                .find(|platform| platform.name() == str(&row["platform"]))
                .unwrap(),
            home,
            print: &mut |line| lines.push(format!("out {line}")),
            print_error: Rc::new(move |line| error_lines.push(format!("err {line}"))),
            exec: Some(&exec),
            os_release: row["osRelease"].as_str(),
            user: row["user"].as_str(),
            stdin: &|| Ok(Vec::new()),
            local_check_ms: 300,
            stop: None,
        };
        let code = limited(main(&args, &mut io));
        let lines: Vec<String> = lines.all().iter().map(|line| line.replace(home, "{HOME}")).collect();
        let got = json!([code, *calls.borrow(), lines]);
        results.push((row["name"].to_string(), got, json!([row["code"], row["calls"], row["lines"]])));
    }
    compare(results);
}

#[test]
fn connector_files_are_valid_as_in_the_baseline() {
    let folder = short_folder();
    let home = folder.path().to_str().unwrap();
    let env = env(&[("HOME", home), ("XDG_CONFIG_HOME", &at(home, "one"))]);
    std::fs::create_dir_all(at(home, "one/asb")).unwrap();
    compare(rows("configs").iter().map(|row| {
        std::fs::write(at(home, "one/asb/connector.json"), str(&row[0])).unwrap();
        let got = match read_config(&env, Platform::Linux, home) {
            Ok(value) => {
                json!({ "value": value.map_or_else(|| "null".into(), |value| js::stringify_lossless(&value)) })
            }
            Err(error) => json!({ "error": error.to_string().replace(home, "{HOME}") }),
        };
        (row[0].to_string(), got, row[1].clone())
    }));
}

#[test]
fn webhook_secrets_and_callbacks_are_as_in_the_baseline() {
    let hosts = ["connectors.api.openai.com".to_owned()];
    compare(rows("secrets").iter().map(|row| {
        let secret = str(&row[0]);
        let signature = sign_webhook(secret, "evt_1", "1766052000", r#"{"a":"é"}"#);
        (secret.into(), json!([secret, valid_webhook_secret(secret), signature]), row.clone())
    }));
    compare(
        rows("callbacks")
            .iter()
            .map(|row| (row[0].to_string(), callback_allowed(str(&row[0]), &hosts).into(), row[1].clone())),
    );
}

#[test]
fn board_summaries_are_as_in_the_baseline() {
    compare(rows("boards").iter().map(|row| {
        let dashboard = js::parse_lossless(str(&row[0])).unwrap();
        let got = match board_summary(&dashboard, number(&row[1]) as usize) {
            Ok(summary) => json!({ "value": js::stringify_lossless(&summary) }),
            Err(error) => json!({ "error": error }),
        };
        (row[0].to_string(), got, row[2].clone())
    }));
}

/// Random and damaged inbox files: each reading, a new message, and an acknowledgment, with the bytes of the file after each.
#[test]
fn inbox_files_are_as_in_the_baseline() {
    const NOW: f64 = 1_766_052_000_000.0;
    let folder = short_folder();
    compare(rows("inboxes").iter().enumerate().map(|(index, row)| {
        let home = &at(folder.path().to_str().unwrap(), &index.to_string());
        let env = env(&[
            ("HOME", home),
            ("XDG_CONFIG_HOME", &at(home, "config")),
            ("XDG_STATE_HOME", &at(home, "state")),
        ]);
        let text = |name: &str| js::parse_lossless(str(&row[name])).unwrap();
        let units = |value: Lossless| match value {
            Lossless::String(units) => Some(units),
            _ => None,
        };
        let write = |file: &str, value: Lossless| {
            std::fs::create_dir_all(Path::new(file).parent().unwrap()).unwrap();
            if let Some(value) = units(value) {
                std::fs::write(file, value.to_string_lossy()).unwrap();
            }
        };
        let file = at(home, "state/asb/connector-inbox/work.json");
        write(&file, text("before"));
        write(&at(home, "config/asb/connector.json"), text("config"));
        let inbox = Path::new(&file).parent().unwrap();
        let wait = LockWait::blocking(2000.0);
        let message = |message: &InboxMessage| {
            object(&[
                ("id", Lossless::Number(message.id)),
                ("atMs", Lossless::Number(message.at_ms)),
                ("from", Lossless::String(message.from.clone())),
                ("text", Lossless::String(message.text.clone())),
            ])
        };
        let number = |value: usize| Lossless::Number(value as f64);
        let shown = |result: Result<Lossless, InboxError>| {
            let shown = match result {
                Ok(value) => object(&[("value", value)]),
                Err(error) => object(&[("error", text_value(&error.message))]),
            };
            js::stringify_lossless(&shown)
        };
        let saved = || {
            let text = std::fs::read_to_string(&file).ok();
            js::stringify_lossless(&text.map_or(Lossless::Null, |text| text_value(&text)))
        };
        let read = read_inbox(inbox, "work", NOW).map(|(messages, more)| {
            object(&[("messages", Lossless::Array(messages.iter().map(message).collect())), ("more", number(more))])
        });
        let tail = inbox_tail(inbox, "work", NOW).map(|(newest, waiting)| {
            object(&[("newest", newest.as_ref().map_or(Lossless::Null, message)), ("waiting", number(waiting))])
        });
        let summary = connector_inbox_summary(&env, Platform::Linux, home, NOW);
        let from = row["from"].as_str().map(|_| units(text("from")));
        let from = from.as_ref().map(|from| from.as_ref().map_or(Field::NotString, |from| Field::Units(from.as_slice())));
        let given = units(text("message"));
        let given = given.as_ref().map_or(Field::NotString, |given| Field::Units(given.as_slice()));
        let queued = queue_inbox_message(inbox, "work", from, given, NOW, wait);
        let queued = queued.map(|id| object(&[("id", Lossless::Number(id))]));
        let after_queue = saved();
        let acked = ack_inbox(inbox, "work", row["through"].as_f64().unwrap(), NOW, wait);
        let acked = acked.map(|(removed, waiting)| object(&[("removed", number(removed)), ("waiting", number(waiting))]));
        let mut want = row.clone();
        want.as_object_mut().unwrap().retain(|name, _| !["before", "config", "from", "message", "through"].contains(&name.as_str()));
        let got = json!({
            "read": shown(read), "tail": shown(tail), "summary": js::stringify_lossless(&summary), "queued": shown(queued),
            "afterQueue": after_queue, "acked": shown(acked), "after": saved(),
        });
        (format!("{index} {}", row["before"]), got, want)
    }));
}

/// Random and damaged subscription files: what `unpair` leaves.
#[test]
fn event_files_are_as_in_the_baseline() {
    let folder = short_folder();
    compare(rows("events").iter().enumerate().map(|(index, row)| {
        let file = folder.path().join(format!("{index}.json"));
        let Ok(Lossless::String(before)) = js::parse_lossless(str(&row["before"])) else { panic!("a text") };
        std::fs::write(&file, before.to_string_lossy()).unwrap();
        let labels: Vec<_> = list(&row["labels"]).iter().map(|label| str(label).to_owned()).collect();
        let forgot = match forget_events(&file, &labels) {
            Ok(()) => "{}".into(),
            Err(error) => json!({ "error": error.to_string() }).to_string(),
        };
        let after = js::stringify_lossless(&text_value(&std::fs::read_to_string(&file).unwrap()));
        (format!("{index} {}", row["before"]), json!([forgot, after]), json!([row["forgot"], row["after"]]))
    }));
}
