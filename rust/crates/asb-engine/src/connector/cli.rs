//! `asb connector` commands. `main` is what the `asb` program calls. It enters a `LocalSet`, so the caller runs it on [`crate::runtime`] and does not add another one.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use asb_core::connector::{self, Field, LockWait, read_config, save_config, tested_text, valid_entry, write_config};
use asb_core::connector_accounts::{
    CONNECTOR_APPS, ConnectorAccount, account_of, check_connector_title, valid_connector_app,
};
use asb_core::js::{self, Lossless, Units};
use asb_core::node_url::NodeUrl;
use asb_core::path::{posix, win32};
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::state_dir;
use asb_core::process::{self, RunOptions, run_command};
use asb_core::resume::detach;
use asb_core::runtime_text;
use asb_core::safe_file;
use regex::Regex;

use crate::http::{Call, ClientError, Limits, Target, tls};
use crate::load::join_all;

use super::events::{DEFAULT_HOSTS, EventsOptions, Post, events_path, forget};
use super::gateway_client::{Gateway, GatewayCall, gateway_request};
use super::mcp::{ConnectorOptions, CurrentFn, Timers, UsageOptions, serve};
use super::tools::label_from_title;
use super::tunnel::{self, DEFAULT_PORT, ExecError, ExecOutput, TunnelIo};
use super::{connectors_of, secret_text};
use crate::instance::{self, ServiceRuntime};

const USAGE: &str = "Usage: asb connector pair [--name <label>] [--app <app>] [--title <title>] [--port <port>] | rename [--name <label>] [--app <app>] [--title <title>] | run | list | url [--name <label>] | rotate --name <label> | check [--name <label>] | public-url [<https-origin> | --clear] | send [--name <label>] [--from <name>] <text|-> | unpair [--name <label> | --all] | tunnel status|plan|setup|stop [--json]. Add --json to list, pair, url, rotate, rename, unpair, check, and public-url.";
/// The time limit of the local step of `check`.
pub const LOCAL_CHECK_MS: u64 = 3_000;
const INBOX_WAIT_MS: f64 = 2_000.0;

pub struct MainIo<'a> {
    pub env: &'a Env,
    pub platform: Platform,
    pub home: &'a str,
    pub print: &'a mut dyn FnMut(String),
    /// Shared, because the service of `run` also writes lines from its own tasks.
    pub print_error: Rc<dyn Fn(String)>,
    /// `None` runs the real programs.
    pub exec: Option<tunnel::Exec<'a>>,
    pub os_release: Option<&'a str>,
    pub user: Option<&'a str>,
    /// Reads all of stdin. Only `send -` calls it.
    pub stdin: &'a dyn Fn() -> io::Result<Vec<u8>>,
    pub local_check_ms: u64,
    /// Ends `run`. `None` waits for SIGINT or SIGTERM.
    pub stop: Option<tokio::sync::oneshot::Receiver<()>>,
}

/// The text after `asb connector: `, or `None` when it is printed already.
struct Failure(Option<String>);

fn fail(message: impl ToString) -> Failure {
    Failure(Some(message.to_string()))
}

struct Parsed {
    command: String,
    name: Option<String>,
    app: Option<String>,
    title: Option<String>,
    port: Option<u16>,
    text: Option<String>,
    from: Option<String>,
    json: bool,
    all: bool,
    clear: bool,
    bad_label: bool,
}

impl Parsed {
    /// `parsed.name`, which only `check` and `pair` can leave open.
    fn label(&self) -> &str {
        self.name.as_deref().unwrap_or("default")
    }
}

pub async fn main(args: &[String], io: &mut MainIo<'_>) -> i32 {
    tokio::task::LocalSet::new().run_until(dispatch(args, io)).await
}

async fn dispatch(args: &[String], io: &mut MainIo<'_>) -> i32 {
    let print_error = io.print_error.clone();
    let Some(parsed) = parse_args(args) else {
        print_error(if args.iter().any(|arg| arg == "--json") {
            format!("asb connector: {USAGE}")
        } else {
            USAGE.to_owned()
        });
        return 2;
    };
    if parsed.bad_label {
        print_error("asb connector: A label has 1 to 32 characters: a to z, 0 to 9, and -.".into());
        return 2;
    }
    if parsed.app.as_deref().is_some_and(|app| !valid_connector_app(app))
        || parsed.title.as_deref().is_some_and(|title| check_connector_title(title).is_none())
    {
        let apps = CONNECTOR_APPS.map(|(id, _)| id).join(", ");
        print_error(format!(
            "asb connector: Use one of these apps: {apps}. A title has 1 to 40 characters, without control or format characters."
        ));
        return 2;
    }
    let system = system_exec(io.env);
    let exec = io.exec.unwrap_or(&system);
    let result = match parsed.command.as_str() {
        "list" => list(&parsed, io, exec).await,
        "check" => check(&parsed, io, exec).await,
        "pair" => pair(&parsed, io, exec).await,
        "unpair" => unpair(&parsed, io).await,
        "send" => send(&parsed, io),
        "url" | "rotate" => url(&parsed, io, exec),
        "rename" => rename(&parsed, io),
        "public-url" => public_url(&parsed, io, exec),
        "run" => run(io).await,
        _ => tunnel_command(&parsed, io, exec),
    };
    let Err(Failure(message)) = result else { return 0 };
    if let Some(message) = message {
        print_error(error_line(&message));
    }
    1
}

fn error_line(message: &str) -> String {
    format!("asb connector: {}", js::collapse_white_space(message))
}

fn config_of(io: &MainIo<'_>) -> Result<Option<Lossless>, Failure> {
    read_config(io.env, io.platform, io.home).map_err(fail)
}

fn write(io: &MainIo<'_>, config: &Lossless) -> Result<(), Failure> {
    write_config(&connector::connector_path(io.env, io.platform, io.home), config).map_err(fail)
}

/// The config and one of its labels, which must be there.
fn config_with(io: &MainIo<'_>, label: &str) -> Result<Lossless, Failure> {
    config_of(io)?.filter(|config| entry_of(config, label).is_some()).ok_or_else(|| unknown_label(label))
}

fn entry_of<'a>(config: &'a Lossless, label: &str) -> Option<&'a Lossless> {
    config.get("connectors")?.get(label)
}

fn port_of(config: &Lossless) -> u16 {
    match config.get("port") {
        Some(Lossless::Number(port)) => *port as u16,
        _ => DEFAULT_PORT,
    }
}

fn account(label: &str, entry: &Lossless) -> ConnectorAccount {
    account_of(label, optional_text(entry, "app").as_deref(), optional_text(entry, "title").as_deref())
}

/// `accountOf`
fn account_fields(account: &ConnectorAccount) -> [(&'static str, Lossless); 4] {
    [
        ("label", text(&account.label)),
        ("app", text(account.app)),
        ("appName", text(account.app_name)),
        ("title", text(&account.title)),
    ]
}

fn tunnel_command(parsed: &Parsed, io: &mut MainIo<'_>, exec: tunnel::Exec<'_>) -> Result<(), Failure> {
    let config = if io.platform == Platform::Linux { config_of(io)? } else { None };
    let tunnel_io = TunnelIo {
        platform: io.platform,
        exec,
        os_release: io.os_release,
        user: io.user,
        config_port: config.as_ref().map_or(DEFAULT_PORT, port_of),
        json: parsed.json,
    };
    tunnel::tunnel(parsed.text.as_deref().unwrap_or(""), &tunnel_io, io.print).map_err(fail)
}

/// `publicAddress`: the address and `saved` or `detected`.
fn public_address(config: &Lossless, exec: tunnel::Exec<'_>) -> (Option<String>, Option<&'static str>) {
    tunnel::public_address(optional_text(config, "publicUrl").as_deref(), port_of(config), exec)
}

/// Labels, the message right, and device IDs. Never a secret or a token. With `--json` also the public address and the usage.
async fn list(parsed: &Parsed, io: &mut MainIo<'_>, exec: tunnel::Exec<'_>) -> Result<(), Failure> {
    let config = config_of(io)?.unwrap_or_else(empty_config);
    let labels = sorted(labels_of(&config));
    if !parsed.json && labels.is_empty() {
        (io.print)("The connector is not paired.".into());
        return Ok(());
    }
    let (_, accounts) = read_accounts(&config, &labels, io).await;
    if !parsed.json {
        for seen in &accounts {
            let message = match seen.message {
                Some(Lossless::Bool(true)) => "on",
                Some(Lossless::Bool(false)) => "off",
                _ => "unknown",
            };
            let ConnectorAccount { label, app_name, title, .. } = &seen.account;
            (io.print)(format!(
                "{label}  {app_name} · {title}  messages {message}  device {}{}",
                seen.device_name,
                if seen.is_missing { "  (removed in ASB)" } else { "" }
            ));
        }
        return Ok(());
    }
    let port = port_of(&config);
    let (public_url, source) = public_address(&config, exec);
    let running = probe(&Target::loopback(port), "/".into(), None, 1_000).await.is_ok();
    (io.print)(js::stringify_lossless(&object(&[
        ("publicUrl", text_or_null(public_url.as_deref())),
        ("publicUrlSource", text_or_null(source)),
        ("port", Lossless::Number(f64::from(port))),
        ("running", Lossless::Bool(running)),
        ("accounts", Lossless::Array(accounts.iter().map(SeenAccount::value).collect())),
    ])));
    Ok(())
}

/// One account with the state of its device and its usage.
struct SeenAccount {
    account: ConnectorAccount,
    /// `None` when the engine gives a device without this field.
    message: Option<Lossless>,
    device_id: Lossless,
    /// `String(deviceId)`
    device_name: String,
    is_missing: bool,
    last_request_at_ms: f64,
    request_count: f64,
    last_client: Option<Units>,
}

impl SeenAccount {
    fn value(&self) -> Lossless {
        // A client of the other app on a label shows a URL that was given to the wrong account.
        let client = self.last_client.as_ref().map(|name| name.to_string_lossy().to_ascii_lowercase());
        let others: &[&str] = match self.account.app {
            "claude-duet" => &["openai", "chatgpt"],
            "chatgpt" => &["claude", "anthropic"],
            _ => &[],
        };
        let is_mismatch = client.is_some_and(|name| others.iter().any(|other| name.contains(other)));
        let mut fields = account_fields(&self.account).to_vec();
        fields.extend(self.message.clone().map(|message| ("message", message)));
        fields.extend([
            ("deviceId", self.device_id.clone()),
            ("deviceMissing", Lossless::Bool(self.is_missing)),
            ("lastRequestAtMs", Lossless::Number(self.last_request_at_ms)),
            ("requestCount", Lossless::Number(self.request_count)),
            ("lastClient", self.last_client.clone().map_or(Lossless::Null, Lossless::String)),
            ("clientMismatch", Lossless::Bool(is_mismatch)),
        ]);
        object(&fields)
    }
}

/// The engine knows the switch of the moment (Preferences > Phone can change it) and whether the owner removed the device; without it, the
/// saved switch is used and no device is missing.
async fn read_accounts(config: &Lossless, labels: &[String], io: &MainIo<'_>) -> (bool, Vec<SeenAccount>) {
    let phone = match engine(io.env, io.platform, io.home) {
        Ok(runtime) => api(&runtime, "/api/phone", None).await.ok(),
        Err(_) => None,
    };
    let devices = phone.and_then(|phone| match phone.get("devices") {
        None | Some(Lossless::Null) => Some(Vec::new()),
        Some(Lossless::Array(items)) => Some(items.clone()),
        Some(_) => None,
    });
    let used = connector::read_usage(Path::new(&connector::usage_path(io.env, io.platform, io.home)));
    let accounts = labels.iter().filter_map(|label| {
        let entry = entry_of(config, label)?;
        let device_id = entry.get("deviceId").cloned().unwrap_or(Lossless::Null);
        // The baseline makes a `Map` of the devices, so the last one with this ID counts.
        let device = devices.iter().flatten().rev().find(|device| is_same(device.get("id"), Some(&device_id)));
        let (last_request_at_ms, request_count, last_client) = connector::usage_of(&used, label);
        Some(SeenAccount {
            account: account(label, entry),
            message: device.map_or_else(|| entry.get("message"), |device| device.get("message")).cloned(),
            device_name: tested_text(Some(&device_id)).unwrap_or_default(),
            device_id,
            is_missing: devices.is_some() && device.is_none(),
            last_request_at_ms,
            request_count,
            last_client,
        })
    });
    (devices.is_some(), accounts.collect())
}

/// `===`: two lists or objects from two readings are never the same.
fn is_same(left: Option<&Lossless>, right: Option<&Lossless>) -> bool {
    left == right && !matches!(left, Some(Lossless::Array(_) | Lossless::Object(_)))
}

/// For each label: does the service answer with the tools on this PC and at the public address, does the device exist, and can it send
/// messages. A step has no secret in its text.
async fn check(parsed: &Parsed, io: &mut MainIo<'_>, exec: tunnel::Exec<'_>) -> Result<(), Failure> {
    let (config, labels) = match &parsed.name {
        Some(name) => (config_with(io, name)?, vec![name.clone()]),
        None => {
            let config = config_of(io)?.unwrap_or_else(empty_config);
            let labels = sorted(labels_of(&config));
            (config, labels)
        }
    };
    if labels.is_empty() {
        let none = js::stringify_lossless(&object(&[("accounts", Lossless::Array(Vec::new()))]));
        (io.print)(if parsed.json { none } else { "The connector is not paired.".into() });
        return Ok(());
    }
    let (is_running, accounts) = read_accounts(&config, &labels, io).await;
    let (public_url, _) = public_address(&config, exec);
    let web = tls::web_client(io.env).map_err(fail)?;
    let port = port_of(&config);
    let local = Subject {
        step: "local",
        name: "The connector",
        place: format!(" on 127.0.0.1:{port}"),
        refused: Some(format!("Nothing answers on 127.0.0.1:{port}. Start it: asb connector run")),
    };
    let public = Subject { step: "public", name: "The public address", place: String::new(), refused: None };
    let local_check_ms = io.local_check_ms;
    let results = join_all(accounts.iter().map(async |seen| {
        let label = &seen.account.label;
        let path =
            format!("/mcp/{}", entry_of(&config, label).map(|entry| secret_text(entry, "secret")).unwrap_or_default());
        let at_public_address = async {
            let target = public_url.as_ref().and_then(|url| Target::of_url(&format!("{url}{path}"), &web));
            match target {
                Some((target, path)) => tools_step(&public, &target, path, 10_000).await,
                None => Step::new("public", false, "No public address is set or detected."),
            }
        };
        let target = Target::loopback(port);
        let (on_this_pc, at_public_address) =
            tokio::join!(tools_step(&local, &target, path.clone(), local_check_ms), at_public_address);
        let last = seen.last_request_at_ms;
        let last_request = match last {
            0.0 => "never".into(),
            last => js::to_iso_string(last).ok_or_else(|| fail("Invalid time value"))?,
        };
        let id = &seen.device_name;
        let device = match (is_running, seen.is_missing) {
            (false, _) => "ASB is not running.".into(),
            (true, true) => {
                format!("Device {id} is not in ASB. Run: asb connector unpair --name {label}, then pair it again.")
            }
            (true, false) => format!("Paired device {id}."),
        };
        let is_on = seen.message == Some(Lossless::Bool(true)) && !seen.is_missing;
        let messages = match (is_running, is_on) {
            (false, _) => "ASB is not running.",
            (true, true) => "Messages to sessions are on.",
            (true, false) => "Messages to sessions are off.",
        };
        let device = format!("{device} Last request: {last_request}.");
        Ok(vec![
            on_this_pc,
            at_public_address,
            Step::new("device", is_running && !seen.is_missing, device),
            Step::new("messages", is_running, messages),
        ])
    }));
    let results = results.await.into_iter().collect::<Result<Vec<_>, Failure>>()?;
    if parsed.json {
        let accounts = labels.iter().zip(&results).map(|(label, steps)| {
            object(&[
                ("label", text(label)),
                ("ok", Lossless::Bool(steps.iter().all(|step| step.ok))),
                ("steps", Lossless::Array(steps.iter().map(Step::value).collect())),
            ])
        });
        (io.print)(js::stringify_lossless(&object(&[("accounts", Lossless::Array(accounts.collect()))])));
        return Ok(());
    }
    for (label, steps) in labels.iter().zip(&results) {
        for Step { step, ok, detail } in steps {
            (io.print)(format!("{label}  {step}  {}  {detail}", if *ok { "ok" } else { "failed" }));
        }
    }
    Ok(())
}

struct Step {
    step: &'static str,
    ok: bool,
    detail: String,
}

impl Step {
    fn new(step: &'static str, ok: bool, detail: impl Into<String>) -> Self {
        Self { step, ok, detail: detail.into() }
    }

    fn value(&self) -> Lossless {
        object(&[("step", text(self.step)), ("ok", Lossless::Bool(self.ok)), ("detail", text(&self.detail))])
    }
}

/// How the text of a step names its address: never the address itself, and never the path.
struct Subject {
    step: &'static str,
    name: &'static str,
    place: String,
    refused: Option<String>,
}

/// A `tools/list` request to one address, as a step of `check`.
async fn tools_step(subject: &Subject, target: &Target, path: String, timeout_ms: u64) -> Step {
    static TLS_CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("CERT|SSL|TLS|ISSUER|SELF_SIGNED|UNABLE_TO_VERIFY|EPROTO").expect("a constant pattern")
    });
    let Subject { step, name, place, refused } = subject;
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    let failed = |detail: String| Step::new(step, false, detail);
    let (status, body) = match probe(target, path, Some(body), timeout_ms).await {
        Ok(reply) => reply,
        Err(error) => {
            return failed(match (error.code.as_str(), refused) {
                ("timeout", _) => format!("{name} did not answer in time."),
                ("ECONNREFUSED", Some(refused)) => refused.clone(),
                (code, _) if TLS_CODE.is_match(code) => format!("TLS failed: {}.", tls_reason(&error)),
                (code, _) => format!("{name} did not answer ({}).", if code.is_empty() { "error" } else { code }),
            });
        }
    };
    if status != 200 {
        return failed(format!("{name} answered HTTP {status}."));
    }
    let reply = js::parse_lossless(&body).ok();
    match reply.as_ref().and_then(|reply| reply.get("result")).and_then(|result| result.get("tools")) {
        Some(Lossless::Array(tools)) => {
            Step::new(step, true, format!("{name} answers{place} with {} tools.", tools.len()))
        }
        _ => failed(format!("{name} sent a reply that is not a tool list.")),
    }
}

/// The reason of a TLS error in plain words: its message ("certificate has expired", without the hint that newer Node versions add after a ;).
/// A message with more in it can hold a name, so then the code shows. A fault of the protocol has only the reason of OpenSSL (T-05).
fn tls_reason(error: &ClientError) -> &str {
    let reason = error.message.split(';').next().unwrap_or_default();
    let is_plain = (1..=100).contains(&reason.len())
        && reason.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'-'));
    if is_plain { reason } else { &error.code }
}

/// One request for `check` and for the running test of `list --json`, with the certificate check of Node.
async fn probe(
    target: &Target,
    path: String,
    body: Option<&'static str>,
    timeout_ms: u64,
) -> Result<(u16, String), ClientError> {
    let mut headers = vec![("x-asb-connector-check", "1".into())];
    if body.is_some() {
        headers.push(("content-type", "application/json".into()));
        headers.push(("accept", "application/json, text/event-stream".into()));
    }
    let method = if body.is_some() { "POST" } else { "GET" };
    let limits = Limits { total: Some(Duration::from_millis(timeout_ms)), ..Limits::default() };
    let call = Call { method, path, headers, body: body.map(Into::into), limits };
    let mut reply = crate::http::send(target, call).await?;
    let bytes = reply.first_bytes(256 * 1024).await?;
    Ok((reply.status, String::from_utf8_lossy(&bytes).into_owned()))
}

/// The URL of one label as the owner gives it to the AI app: the public address (saved, else detected) and the path with the secret. Only
/// `pair`, `url`, and `rotate` print it, and only to stdout.
struct ConnectorUrl {
    label: String,
    url: Option<String>,
    path: String,
}

impl ConnectorUrl {
    fn of(config: &Lossless, label: &str, exec: tunnel::Exec<'_>) -> Self {
        let secret = entry_of(config, label).map(|entry| secret_text(entry, "secret")).unwrap_or_default();
        let path = format!("/mcp/{secret}");
        let url = public_address(config, exec).0.map(|origin| origin + &path);
        Self { label: label.to_owned(), url, path }
    }

    fn json(&self) -> String {
        js::stringify_lossless(&object(&[
            ("label", text(&self.label)),
            ("url", text_or_null(self.url.as_deref())),
            ("path", text(&self.path)),
        ]))
    }
}

/// What the one-time pairing link of the engine says, as a phone reads it.
struct PairingLink {
    addresses: Vec<String>,
    /// `Number(p)`: NaN for a text that is no number.
    port: f64,
    fingerprint: String,
    code: Lossless,
}

impl PairingLink {
    fn read(uri: &str) -> Option<Self> {
        let link = NodeUrl::parse(uri, None)?.url;
        let get = |key: &str| link.query_pairs().find(|(name, _)| name == key).map(|(_, value)| value.into_owned());
        let addresses = get("a").unwrap_or_default();
        let address = |item: &str| item.split_once(':').map_or(item, |(_, address)| address).to_owned();
        Some(Self {
            addresses: addresses.split(',').map(address).filter(|address| !address.is_empty()).collect(),
            port: js::parse_number(&get("p").unwrap_or_default()),
            fingerprint: get("f").unwrap_or_default(),
            code: get("c").map_or(Lossless::Null, |code| text(&code)),
        })
    }

    /// The gateway to ask. `https.request` takes its usual port for NaN and 0.
    fn gateway(&self) -> Result<Gateway, String> {
        let port = if self.port.is_nan() || self.port == 0.0 { 443.0 } else { self.port };
        if (port.fract() != 0.0 || !(0.0..=65535.0).contains(&port)) && !self.addresses.is_empty() {
            return Err(format!("Port should be >= 0 and < 65536. Received type number ({}).", js::number_text(port)));
        }
        Ok(Gateway {
            addresses: self.addresses.clone(),
            port: port as u32,
            fingerprint: self.fingerprint.clone(),
            token: String::new(),
        })
    }
}

async fn pair(parsed: &Parsed, io: &mut MainIo<'_>, exec: tunnel::Exec<'_>) -> Result<(), Failure> {
    let saved = config_of(io)?;
    let taken = saved.as_ref().map(labels_of).unwrap_or_default();
    let title = parsed.title.as_deref().unwrap_or_default();
    let label = &parsed.name.clone().unwrap_or_else(|| label_from_title(title, &taken));
    if taken.contains(label) {
        return Err(fail(format!(
            "The label \"{label}\" is paired already. To pair it again, first run: asb connector unpair --name {label}"
        )));
    }
    let saved_port = saved.as_ref().map(port_of);
    // All labels share one port.
    if let (false, Some(asked), Some(port)) = (taken.is_empty(), parsed.port, saved_port)
        && asked != port
    {
        return Err(fail(format!(
            "The connector uses port {port} for every label. To change the port, first run: asb connector unpair --all"
        )));
    }
    let port = parsed.port.or(saved_port).unwrap_or(DEFAULT_PORT);
    let name = &if label == "default" { "Claude connector".to_owned() } else { format!("Claude connector ({label})") };
    let runtime = &engine(io.env, io.platform, io.home)?;
    // The same one-time link that a phone scans: the addresses, the port, the certificate fingerprint, and the code.
    let pairing = api(runtime, "/api/phone/pairing", Some(object(&[]))).await?;
    let link = PairingLink::read(&text_of(&pairing, "uri")).ok_or_else(|| fail("Invalid URL"))?;
    let before = device_ids(runtime, name).await?;
    let written = match pair_device(parsed, io, runtime, &link, label, name, port).await {
        Ok(written) => written,
        Err(error) => {
            // The gateway can have made the device though this command failed (a lost reply too). Such a device has the permissions of a new
            // phone, so remove each device of this name that was not there before.
            for id in device_ids(runtime, name).await.unwrap_or_default() {
                if !before.contains(&id) {
                    let _ = api(runtime, &format!("/api/phone/devices/{id}/revoke"), Some(object(&[]))).await;
                }
            }
            return Err(error);
        }
    };
    let address = ConnectorUrl::of(&written, label, exec);
    if parsed.json {
        (io.print)(address.json());
        return Ok(());
    }
    let start = if taken.is_empty() {
        "1. Start it: asb connector run"
    } else {
        "1. A running asb connector run serves this label too; else start it: asb connector run"
    };
    let shown = address.url.unwrap_or_else(|| format!("https://<your public address>{}", address.path));
    (io.print)(format!(
        "Paired with ASB as \"{name}\". It can read the board and send messages to sessions.\n{start}\n2. Give http://127.0.0.1:{port} a public HTTPS address on port 443, for example with Tailscale Funnel.\n3. In Claude, add a custom connector with no sign-in and this URL:\n   {shown}\nAnyone who has this URL can use the connector, so keep it private. To cut it off, run: asb connector unpair --name {label}"
    ));
    Ok(())
}

/// Pairs the device and saves it. The result is the config as written.
async fn pair_device(
    parsed: &Parsed,
    io: &MainIo<'_>,
    runtime: &ServiceRuntime,
    link: &PairingLink,
    label: &str,
    name: &str,
    port: u16,
) -> Result<Lossless, Failure> {
    let unreachable = |error: String| fail(format!("Cannot reach the ASB phone gateway: {error}"));
    let call = GatewayCall {
        method: "POST",
        body: Some(object(&[("code", link.code.clone()), ("deviceName", text(name))])),
        ..GatewayCall::default()
    };
    let gateway = link.gateway().map_err(unreachable)?;
    let reply = gateway_request(&gateway, "/phone/v1/pair", &call).await.map_err(|error| unreachable(error.message))?;
    let body = reply.body.unwrap_or(Lossless::Null);
    if reply.status != 200 {
        let error = optional_text(&body, "error").filter(|error| !error.is_empty());
        return Err(fail(error.unwrap_or_else(|| format!("ASB returned HTTP {}.", reply.status))));
    }
    let account = account_of(label, parsed.app.as_deref(), parsed.title.as_deref());
    let given = |name: &str| body.get(name).cloned().unwrap_or(Lossless::Null);
    let entry = object(&[
        ("app", text(account.app)),
        ("title", text(&account.title)),
        ("deviceId", given("deviceId")),
        ("token", given("token")),
        ("secret", text(&random_secret()?)),
        ("message", Lossless::Bool(true)),
        ("addresses", Lossless::Array(link.addresses.iter().map(|address| text(address)).collect())),
        ("gatewayPort", Lossless::Number(link.port)),
        ("fingerprint", text(&link.fingerprint)),
    ]);
    if !valid_entry(&entry).map_err(fail)? {
        return Err(fail("ASB sent an invalid pairing reply."));
    }
    // A new device may answer, approve, and message. The connector never answers or approves; it always may send messages.
    let rights = object(&[
        ("answer", Lossless::Bool(false)),
        ("approve", Lossless::Bool(false)),
        ("message", Lossless::Bool(true)),
    ]);
    let id = tested_text(entry.get("deviceId")).map_err(fail)?;
    api(runtime, &format!("/api/phone/devices/{id}/permissions"), Some(rights)).await?;
    // Read the file again just before the write, so a pairing made meanwhile stays.
    let mut written = config_of(io)?.unwrap_or_else(empty_config);
    if entry_of(&written, label).is_some() {
        return Err(fail(format!("The label \"{label}\" was paired meanwhile.")));
    }
    // The usage that an earlier pairing of this label left is not the usage of this one.
    connector::forget_usage(io.env, io.platform, io.home, &[label.to_owned()]).map_err(fail)?;
    if labels_of(&written).is_empty() {
        set(&mut written, "port", Lossless::Number(f64::from(port)));
    }
    if let Lossless::Object(config) = &mut written
        && let Some(connectors) = config.get_mut(&Units::from("connectors"))
    {
        set(connectors, label, entry);
    }
    write(io, &written)?;
    Ok(written)
}

/// The IDs of the devices with this name.
async fn device_ids(runtime: &ServiceRuntime, name: &str) -> Result<Vec<String>, Failure> {
    let phone = api(runtime, "/api/phone", None).await?;
    let devices = match phone.get("devices") {
        Some(Lossless::Array(items)) => items.as_slice(),
        _ => &[],
    };
    let named = devices.iter().filter(|device| optional_text(device, "name").as_deref() == Some(name));
    Ok(named.map(|device| text_of(device, "id")).collect())
}

async fn unpair(parsed: &Parsed, io: &mut MainIo<'_>) -> Result<(), Failure> {
    remove_old_duet_lists(io)?;
    let names = |labels: &[String]| Lossless::Array(labels.iter().map(|label| text(label)).collect());
    let config = config_of(io)?.unwrap_or_else(empty_config);
    let mut labels = labels_of(&config);
    if labels.is_empty() {
        let none = js::stringify_lossless(&object(&[("removed", names(&[]))]));
        (io.print)(if parsed.json { none } else { "The connector is not paired.".into() });
        return Ok(());
    }
    if !parsed.all {
        labels.retain(|label| label == parsed.label());
        if labels.is_empty() {
            return Err(unknown_label(parsed.label()));
        }
    }
    let runtime = engine(io.env, io.platform, io.home)?;
    // By device ID, never by name. A device that the owner revoked separately needs no revoke.
    let phone = api(&runtime, "/api/phone", None).await?;
    let paired = match phone.get("devices") {
        None | Some(Lossless::Null) => &[][..],
        Some(Lossless::Array(items)) => items.as_slice(),
        Some(_) => return Err(fail("((intermediate value).devices ?? []).map is not a function")),
    };
    let mut removed = HashMap::new();
    let mut failed = None;
    for label in &labels {
        let id = entry_of(&config, label).and_then(|entry| entry.get("deviceId"));
        if paired.iter().any(|device| is_same(device.get("id"), id)) {
            let route = format!("/api/phone/devices/{}/revoke", tested_text(id).unwrap_or_default());
            if let Err(error) = api(&runtime, &route, Some(object(&[]))).await {
                failed.get_or_insert(error);
                continue;
            }
        }
        removed.insert(label.clone(), id);
    }
    labels.retain(|label| removed.contains_key(label));
    let mut latest = config_of(io)?.unwrap_or_else(empty_config);
    if let Lossless::Object(config) = &mut latest
        && let Some(Lossless::Object(connectors)) = config.get_mut(&Units::from("connectors"))
    {
        connectors.retain(|label, entry| {
            removed.get(&label.to_string_lossy()).is_none_or(|id| !is_same(*id, entry.get("deviceId")))
        });
    }
    save_config(io.env, io.platform, io.home, &latest).map_err(fail)?;
    let inbox = connector::connector_inbox_dir(io.env, io.platform, io.home);
    for label in &labels {
        connector::remove_inbox(Path::new(&inbox), label, LockWait::blocking(INBOX_WAIT_MS)).map_err(fail)?;
    }
    connector::forget_usage(io.env, io.platform, io.home, &labels).map_err(fail)?;
    forget(Path::new(&events_path(io.env, io.platform, io.home)), &labels).map_err(fail)?;
    if !parsed.json {
        for label in &labels {
            (io.print)(format!("Removed the connector \"{label}\". Its URL no longer works."));
        }
    } else if failed.is_none() {
        (io.print)(js::stringify_lossless(&object(&[("removed", names(&labels))])));
    }
    failed.map_or(Ok(()), Err)
}

fn send(parsed: &Parsed, io: &mut MainIo<'_>) -> Result<(), Failure> {
    let label = parsed.label();
    config_with(io, label)?;
    let text = match parsed.text.as_deref() {
        Some("-") => {
            let bytes = (io.stdin)().map_err(fail)?;
            // `text(stdin)` leaves out a byte order mark.
            String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).into_owned()
        }
        text => text.unwrap_or_default().to_owned(),
    };
    let id = connector::queue_inbox_message(
        Path::new(&connector::connector_inbox_dir(io.env, io.platform, io.home)),
        label,
        parsed.from.as_deref().map(Field::Text),
        Field::Text(&text),
        js::now_ms() as f64,
        LockWait::blocking(INBOX_WAIT_MS),
    )
    .map_err(fail)?;
    (io.print)(format!("Queued message {id} for \"{label}\". The account reads it with the inbox tool."));
    Ok(())
}

/// `url` prints the URL of one label for the owner to copy into the AI app. `rotate` gives the label a new secret first.
fn url(parsed: &Parsed, io: &mut MainIo<'_>, exec: tunnel::Exec<'_>) -> Result<(), Failure> {
    let label = parsed.label();
    let mut config = config_with(io, label)?;
    // A new secret ends the old URL at once, because the running service reads the file again. The device and the token stay.
    if parsed.command == "rotate" {
        set_entry_field(&mut config, label, "secret", text(&random_secret()?));
        write(io, &config)?;
    }
    let address = ConnectorUrl::of(&config, label, exec);
    (io.print)(if parsed.json { address.json() } else { address.url.unwrap_or(address.path) });
    Ok(())
}

fn rename(parsed: &Parsed, io: &mut MainIo<'_>) -> Result<(), Failure> {
    let label = parsed.label();
    let mut config = config_with(io, label)?;
    if let Some(app) = &parsed.app {
        set_entry_field(&mut config, label, "app", text(app));
    }
    if let Some(title) = parsed.title.as_deref().and_then(check_connector_title) {
        set_entry_field(&mut config, label, "title", text(&title));
    }
    write(io, &config)?;
    let account = account(label, entry_of(&config, label).unwrap_or(&Lossless::Null));
    (io.print)(if parsed.json {
        js::stringify_lossless(&object(&account_fields(&account)))
    } else {
        format!("Renamed \"{label}\": {} · {}.", account.app_name, account.title)
    });
    Ok(())
}

/// Saves, clears, or prints the public address. The printed address is the one that the other commands use.
fn public_url(parsed: &Parsed, io: &mut MainIo<'_>, exec: tunnel::Exec<'_>) -> Result<(), Failure> {
    let mut config = config_of(io)?.unwrap_or_else(empty_config);
    if let Some(given) = &parsed.text {
        let origin = connector::https_origin(given).ok_or_else(|| fail("A public address is an https address without a path, query, or user information, like https://my-pc.example.ts.net"))?;
        set(&mut config, "publicUrl", text(&origin));
        write(io, &config)?;
    } else if let Lossless::Object(fields) = &mut config
        && parsed.clear
        && fields.shift_remove(&Units::from("publicUrl")).is_some()
    {
        save_config(io.env, io.platform, io.home, &config).map_err(fail)?;
    }
    let (url, source) = public_address(&config, exec);
    (io.print)(if parsed.json {
        js::stringify_lossless(&object(&[
            ("publicUrl", text_or_null(url.as_deref())),
            ("source", text_or_null(source)),
        ]))
    } else if let Some(url) = url {
        let source = if source == Some("saved") { "saved" } else { "detected from Tailscale Funnel, not saved" };
        format!("{url} ({source})")
    } else {
        "No public address is set or detected.".into()
    });
    Ok(())
}

async fn run(io: &mut MainIo<'_>) -> Result<(), Failure> {
    remove_old_duet_lists(io)?;
    let config = config_of(io)?.filter(|config| !labels_of(config).is_empty());
    let config = config.ok_or_else(|| fail("The connector is not paired. Run: asb connector pair"))?;
    let port = port_of(&config);
    let print_error = io.print_error.clone();
    let load = config_loader(io.env, io.platform, io.home, print_error.clone());
    load().await;
    let log = print_error.clone();
    let on_error = print_error.clone();
    let options = ConnectorOptions {
        version: env!("CARGO_PKG_VERSION").into(),
        inbox_dir: PathBuf::from(connector::connector_inbox_dir(io.env, io.platform, io.home)),
        now: Rc::new(|| js::now_ms() as f64),
        timers: system_timers(),
        request: Rc::new(|gateway, route, call| {
            Box::pin(async move { gateway_request(&gateway, &route, &call).await })
        }),
        current: load,
        events: Some(EventsOptions {
            file: PathBuf::from(events_path(io.env, io.platform, io.home)),
            post: https_post(io.env),
            hosts: DEFAULT_HOSTS.iter().map(|host| (*host).to_owned()).collect(),
            log: Rc::new(move |line| log(format!("ASB connector: {line}"))),
        }),
        usage: Some(UsageOptions {
            file: PathBuf::from(connector::usage_path(io.env, io.platform, io.home)),
            on_error: Rc::new(move || on_error("asb connector: Cannot save the usage of the accounts.".into())),
        }),
    };
    let (server, connector) = serve(options, port).await.map_err(|error| {
        fail(if error.kind() == io::ErrorKind::AddrInUse {
            format!("Port {port} is in use.")
        } else {
            let address = runtime_text::address_text(SocketAddr::from(([127, 0, 0, 1], port)));
            format!("Cannot start the connector: {}", runtime_text::listen_message(&error, &address))
        })
    })?;
    if let Some(Err(error)) = connector.events.as_ref().map(|events| events.start()) {
        // The baseline prints this error and serves on: its open server keeps the process, until a signal ends it.
        print_error(error_line(&error.to_string()));
        match io.stop.take() {
            Some(stop) => drop(stop.await),
            None => std::future::pending().await,
        }
        return Err(Failure(None));
    }
    (io.print)(format!(
        "ASB connector: listening on http://127.0.0.1:{port} for {} label(s). Stop it with Ctrl+C.",
        labels_of(&config).len()
    ));
    match io.stop.take() {
        Some(stop) => drop(stop.await),
        None => stop_signal().await.map_err(fail)?,
    }
    server.close_all_connections();
    server.close().await;
    connector.close().await;
    Ok(())
}

/// `configLoader`: the config of the moment. It reads the file again when its time, inode, or size changes, so a new pairing works without a
/// restart and an unpaired label stops at once. A file that cannot be read keeps the last good config.
fn config_loader(env: &Env, platform: Platform, home: &str, print_error: Rc<dyn Fn(String)>) -> CurrentFn {
    struct Loader {
        env: Env,
        platform: Platform,
        home: String,
        print_error: Rc<dyn Fn(String)>,
        key: RefCell<Option<String>>,
        current: RefCell<Option<Lossless>>,
    }
    let loader = Rc::new(Loader {
        env: env.clone(),
        platform,
        home: home.to_owned(),
        print_error,
        key: RefCell::default(),
        current: RefCell::default(),
    });
    Rc::new(move || {
        let loader = loader.clone();
        Box::pin(async move {
            let Loader { env, platform, home, print_error, key, current } = &*loader;
            let file = connector::connector_path(env, *platform, home);
            match runtime_text::uninterrupted(|| std::fs::metadata(&file)) {
                Err(error) if process::error_code(&error) == "ENOENT" => {
                    key.take();
                    current.take();
                }
                Err(_) => {}
                Ok(info) => {
                    let inode = asb_core::data_cache::stat_signature(&info).ino;
                    let next = Some(format!("{}:{inode}:{}", asb_core::data_cache::mtime_ms(&info), info.len()));
                    if *key.borrow() != next {
                        // Before the wait: a request that comes meanwhile gets the last config.
                        key.replace(next);
                        match read_config(env, *platform, home) {
                            Ok(None) => drop(current.take()),
                            Ok(Some(config)) => {
                                let config = with_live_gateway(config, env, *platform, home).await;
                                current.replace(Some(config));
                            }
                            Err(error) => {
                                print_error(format!("asb connector: {error} Keeping the last good config."));
                            }
                        }
                    }
                }
            }
            current.borrow().clone()
        }) as Pin<Box<dyn Future<Output = Option<Lossless>>>>
    })
}

/// The PC can have new addresses since the pairing; the fingerprint stays the pin. Asked again at each reload, so a label paired later is never
/// given the addresses of an older moment. Without an answer the config stays as it is.
async fn with_live_gateway(mut config: Lossless, env: &Env, platform: Platform, home: &str) -> Lossless {
    let Ok(runtime) = engine(env, platform, home) else { return config };
    let Ok(phone) = api(&runtime, "/api/phone", None).await else { return config };
    let fingerprint = phone.get("fingerprint").filter(|value| {
        optional_text(&phone, "fingerprint").is_some()
            && tested_text(Some(value)).is_ok_and(|text| {
                text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            })
    });
    let (Some(fingerprint), Some(Lossless::Array(listening)), Some(port)) =
        (fingerprint, phone.get("listening"), phone.get("port"))
    else {
        return config;
    };
    if listening.is_empty() {
        return config;
    }
    let addresses: Vec<_> = listening.iter().filter_map(|item| item.get("address").cloned()).collect();
    if let Lossless::Object(fields) = &mut config
        && let Some(Lossless::Object(connectors)) = fields.get_mut(&Units::from("connectors"))
    {
        for entry in connectors.values_mut().filter(|entry| entry.get("fingerprint") == Some(fingerprint)) {
            set(entry, "addresses", Lossless::Array(addresses.clone()));
            set(entry, "gatewayPort", port.clone());
        }
    }
    config
}

fn system_timers() -> Timers {
    let running: Rc<RefCell<HashMap<u64, tokio::task::AbortHandle>>> = Rc::default();
    let last_id = Cell::new(0);
    let handles = running.clone();
    Timers {
        later: Rc::new(move |ms, run| {
            let id = last_id.get() + 1;
            last_id.set(id);
            let own = handles.clone();
            let task = tokio::task::spawn_local(async move {
                tokio::time::sleep(Duration::from_millis(ms as u64)).await;
                own.borrow_mut().remove(&id);
                run();
            });
            handles.borrow_mut().insert(id, task.abort_handle());
            id
        }),
        clear: Rc::new(move |id| {
            if let Some(task) = running.borrow_mut().remove(&id) {
                task.abort();
            }
        }),
    }
}

/// `httpsPost`: one POST with no redirects, HTTPS only. The reply: its status and at most 64 KiB of its body.
fn https_post(env: &Env) -> Post {
    let env = env.clone();
    Rc::new(move |url, headers, body| {
        let env = env.clone();
        Box::pin(async move {
            const FAILED: &str = "network error";
            let reason = |error: ClientError| if error.code == "timeout" { "timeout" } else { FAILED };
            NodeUrl::parse(&url, None).filter(|target| target.url.scheme() == "https").ok_or(FAILED)?;
            let web = tls::web_client(&env).map_err(|_| FAILED)?;
            let (target, path) = Target::of_url(&url, &web).ok_or(FAILED)?;
            let limits = Limits { total: Some(Duration::from_secs(10)), ..Limits::default() };
            let call = Call { method: "POST", path, headers, body: Some(body.into()), limits };
            let mut reply = crate::http::send(&target, call).await.map_err(reason)?;
            let bytes = reply.first_bytes(64 * 1024).await.map_err(reason)?;
            Ok((reply.status, String::from_utf8_lossy(&bytes).into_owned()))
        })
    })
}

/// Waits for the first SIGINT or SIGTERM. As with `process.once` for each of the two, a second equal signal then ends the process by itself, also
/// while the service still stops.
#[cfg(unix)]
async fn stop_signal() -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let (mut interrupt, mut terminate) = (signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?);
    let (first, stopped) = tokio::sync::oneshot::channel();
    tokio::task::spawn_local(async move {
        let (mut first, mut seen) = (Some(first), Vec::new());
        loop {
            let number = tokio::select! {
                _ = interrupt.recv() => libc::SIGINT,
                _ = terminate.recv() => libc::SIGTERM,
            };
            if seen.contains(&number) {
                end_by(number);
            }
            seen.push(number);
            first.take().map(|first| first.send(()));
        }
    });
    let _ = stopped.await;
    Ok(())
}

/// Ends this process by a signal, as its default action does.
#[cfg(unix)]
#[allow(unsafe_code)]
fn end_by(signal: libc::c_int) {
    // It installs no handler, and no used crate has a safe form of these two calls.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

#[cfg(windows)]
async fn stop_signal() -> io::Result<()> {
    const STATUS_CONTROL_C_EXIT: i32 = 0xC000_013A_u32 as i32;
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    interrupt.recv().await;
    tokio::task::spawn_local(async move {
        interrupt.recv().await;
        asb_core::program::exit(STATUS_CONTROL_C_EXIT);
    });
    Ok(())
}

fn engine(env: &Env, platform: Platform, home: &str) -> Result<ServiceRuntime, Failure> {
    let runtime = instance::read_service_runtime(env, platform, home);
    runtime.ok_or_else(|| fail("ASB is not running. Start it: asb engine start."))
}

/// A GET, or a POST with a body.
async fn api(runtime: &ServiceRuntime, route: &str, body: Option<Lossless>) -> Result<Lossless, Failure> {
    let method = if body.is_some() { "POST" } else { "GET" };
    instance::api(runtime, route, method, body).await.map_err(fail)
}

fn system_exec(env: &Env) -> impl Fn(&str, &[&str], u64) -> Result<ExecOutput, ExecError> {
    move |file, args, timeout| {
        let is_sign_in = file == "pkexec" && args.starts_with(&["tailscale", "up"]);
        if is_sign_in || (file == "tailscale" && args.contains(&"--bg")) {
            return exec_detached(file, args, timeout, env);
        }
        let mut env = env.clone();
        if file == "apt-cache" {
            env.insert("LC_ALL".into(), "C".into());
        }
        let options =
            RunOptions { env: Some(&env), timeout: Some(Duration::from_millis(timeout)), ..RunOptions::default() };
        match run_command(file, args, &options) {
            Ok(output) => Ok(ExecOutput { stdout: output.stdout, stderr: output.stderr }),
            Err(error) => {
                Err(ExecError { message: error.message, code: error.code, stdout: error.stdout, stderr: error.stderr })
            }
        }
    }
}

/// `execFile` cannot detach. Both commands can wait for the browser before they exit, so the sign-in link ends the wait and not the program.
fn exec_detached(file: &str, args: &[&str], timeout_ms: u64, env: &Env) -> Result<ExecOutput, ExecError> {
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"https://login\.tailscale\.com/\S+\s").expect("a constant pattern"));
    let failed = |message: &str, code: Option<String>, [stdout, stderr]: [String; 2]| ExecError {
        message: message.into(),
        code,
        stdout,
        stderr,
    };
    let not_started = |error: io::Error| {
        let code = process::error_code(&error);
        failed(&error.to_string(), Some(code), Default::default())
    };
    let mut command = Command::new(file);
    command.args(args).env_clear().envs(env);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    detach(&mut command);
    let mut child = process::start(&mut command).map_err(not_started)?;
    let (sender, chunks) = mpsc::channel();
    let pipes: [Option<Box<dyn io::Read + Send>>; 2] =
        [child.stdout.take().map(|pipe| Box::new(pipe) as _), child.stderr.take().map(|pipe| Box::new(pipe) as _)];
    for (index, pipe) in pipes.into_iter().enumerate() {
        let (Some(mut pipe), sender) = (pipe, sender.clone()) else { continue };
        // It reads on after the link came, so the program never waits for a full pipe.
        let read = move || {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = pipe.read(&mut buffer) {
                let _ = sender.send((index, buffer[..count].to_vec()));
            }
        };
        std::thread::Builder::new().name("asb-tunnel".into()).spawn(read).map_err(not_started)?;
    }
    drop(sender);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut output = [Vec::new(), Vec::new()];
    let texts = |output: &[Vec<u8>; 2]| {
        output.each_ref().map(|bytes| js::utf16_slice(&String::from_utf8_lossy(bytes), -16_384, None).into_owned())
    };
    let status = loop {
        match chunks.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((index, chunk)) => {
                output[index].extend(chunk);
                let texts = texts(&output);
                if LINK.is_match(&texts[index]) {
                    let [stdout, stderr] = texts;
                    return Ok(ExecOutput { stdout, stderr });
                }
            }
            // Both outputs ended; the program can still run.
            Err(mpsc::RecvTimeoutError::Disconnected) => match child.try_wait() {
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
                Ok(None) => break None,
                status => break status.ok().flatten(),
            },
            Err(mpsc::RecvTimeoutError::Timeout) => break None,
        }
    };
    let Some(status) = status else {
        end_program(&mut child);
        return Err(failed("Tailscale did not answer.", None, Default::default()));
    };
    let [stdout, stderr] = texts(&output);
    if status.success() {
        Ok(ExecOutput { stdout, stderr })
    } else {
        Err(failed("Tailscale failed.", None, [stdout, stderr]))
    }
}

/// `child.kill()`: SIGTERM. `pkexec` belongs to another user, so the error does not count.
fn end_program(child: &mut std::process::Child) {
    #[cfg(unix)]
    let _ = rustix::process::kill_process(rustix::process::Pid::from_child(child), rustix::process::Signal::TERM);
    #[cfg(not(unix))]
    let _ = child.kill();
}

fn parse_args(args: &[String]) -> Option<Parsed> {
    let command = args.first()?.clone();
    let flags = flags_of(&command)?;
    let mut parsed = Parsed {
        command,
        name: None,
        app: None,
        title: None,
        port: None,
        text: None,
        from: None,
        json: false,
        all: false,
        clear: false,
        bad_label: false,
    };
    let rest = &args[1..];
    let mut index = 0;
    while index < rest.len() {
        let flag = &rest[index];
        if matches!(parsed.command.as_str(), "send" | "public-url" | "tunnel") && !flag.starts_with("--") {
            if parsed.text.is_some() {
                return None;
            }
            parsed.text = Some(flag.clone());
            index += 1;
            continue;
        }
        let key = flag.strip_prefix("--")?;
        if !flags.contains(&flag.as_str()) || taken(&parsed, key) {
            return None;
        }
        if matches!(flag.as_str(), "--all" | "--clear" | "--json") {
            match flag.as_str() {
                "--all" => parsed.all = true,
                "--clear" => parsed.clear = true,
                _ => parsed.json = true,
            }
        } else if matches!(flag.as_str(), "--app" | "--title")
            && index + 1 < rest.len()
            && !rest[index + 1].starts_with("--")
        {
            let value = rest[index + 1].clone();
            if flag == "--app" {
                parsed.app = Some(value);
            } else {
                parsed.title = Some(value);
            }
            index += 1;
        } else if flag == "--from" && index + 1 < rest.len() {
            parsed.from = Some(rest[index + 1].clone());
            index += 1;
        } else if flag == "--name" && index + 1 < rest.len() {
            parsed.name = Some(rest[index + 1].clone());
            if !label_ok(parsed.name.as_deref().unwrap_or("")) {
                parsed.bad_label = true;
            }
            index += 1;
        } else if flag == "--port" && port_text(rest.get(index + 1).map(String::as_str).unwrap_or("")) {
            parsed.port = Some(rest[index + 1].parse().unwrap_or(0));
            index += 1;
        } else {
            return None;
        }
        index += 1;
    }
    if parsed.command == "tunnel" && !matches!(parsed.text.as_deref(), Some("status" | "plan" | "setup" | "stop")) {
        return None;
    }
    if parsed.command == "send" && parsed.text.is_none() {
        return None;
    }
    if parsed.command == "rename" && parsed.app.is_none() && parsed.title.is_none() {
        return None;
    }
    if parsed.command == "rotate" && parsed.name.is_none() {
        return None;
    }
    if (parsed.all && parsed.name.is_some()) || (parsed.clear && parsed.text.is_some()) {
        return None;
    }
    let unnamed = parsed.command == "check" || (parsed.command == "pair" && parsed.title.is_some());
    if parsed.name.is_none() && !unnamed {
        parsed.name = Some("default".into());
    }
    Some(parsed)
}

fn flags_of(command: &str) -> Option<&'static [&'static str]> {
    Some(match command {
        "tunnel" => &["--json"],
        "pair" => &["--name", "--app", "--title", "--port", "--json"],
        "rename" => &["--name", "--app", "--title", "--json"],
        "run" => &[],
        "send" => &["--name", "--from"],
        "list" => &["--json"],
        "url" | "rotate" => &["--name", "--json"],
        "check" => &["--name", "--json"],
        "public-url" => &["--clear", "--json"],
        "unpair" => &["--name", "--all", "--json"],
        _ => return None,
    })
}

fn taken(parsed: &Parsed, key: &str) -> bool {
    match key {
        "name" => parsed.name.is_some(),
        "app" => parsed.app.is_some(),
        "title" => parsed.title.is_some(),
        "port" => parsed.port.is_some(),
        "from" => parsed.from.is_some(),
        "json" => parsed.json,
        "all" => parsed.all,
        "clear" => parsed.clear,
        _ => false,
    }
}

fn port_text(text: &str) -> bool {
    (4..=5).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && text.parse::<u16>().is_ok_and(|port| (1024..=65535).contains(&port))
}

fn label_ok(label: &str) -> bool {
    (1..=32).contains(&label.len())
        && label.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The labels in the order of the file.
fn labels_of(config: &Lossless) -> Vec<String> {
    match connectors_of(Some(config)) {
        Lossless::Object(connectors) => connectors.keys().map(|label| label.to_string_lossy()).collect(),
        _ => Vec::new(),
    }
}

fn sorted(mut labels: Vec<String>) -> Vec<String> {
    labels.sort();
    labels
}

fn empty_config() -> Lossless {
    object(&[
        ("schema", Lossless::Number(2.0)),
        ("port", Lossless::Number(f64::from(DEFAULT_PORT))),
        ("connectors", object(&[])),
    ])
}

fn random_secret() -> Result<String, Failure> {
    use base64::Engine as _;
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(fail)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// `rm(folder, { recursive: true, force: true })`, which also removes a file or a link at this name.
fn remove_old_duet_lists(io: &MainIo<'_>) -> Result<(), Failure> {
    let state = state_dir(io.env, io.platform, io.home);
    let path = if io.platform.is_windows() { win32::join(&[&state, "duet"]) } else { posix::join(&[&state, "duet"]) };
    safe_file::remove_all(&path).map_err(fail)
}

fn unknown_label(label: &str) -> Failure {
    fail(format!("No connector has the label \"{label}\". See: asb connector list"))
}

fn text(value: &str) -> Lossless {
    Lossless::String(Units::from(value))
}

fn text_or_null(value: Option<&str>) -> Lossless {
    value.map_or(Lossless::Null, text)
}

fn text_of(value: &Lossless, key: &str) -> String {
    optional_text(value, key).unwrap_or_default()
}

fn optional_text(value: &Lossless, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Lossless::String(units)) => Some(units.to_string_lossy()),
        _ => None,
    }
}

fn object(entries: &[(&str, Lossless)]) -> Lossless {
    Lossless::Object(entries.iter().map(|(key, value)| (Units::from(*key), value.clone())).collect())
}

fn set(value: &mut Lossless, key: &str, next: Lossless) {
    if let Lossless::Object(fields) = value {
        fields.insert(Units::from(key), next);
    }
}

fn set_entry_field(config: &mut Lossless, label: &str, key: &str, value: Lossless) {
    if let Lossless::Object(fields) = config
        && let Some(Lossless::Object(connectors)) = fields.get_mut(&Units::from("connectors"))
        && let Some(entry) = connectors.get_mut(&Units::from(label))
    {
        set(entry, key, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Number(p) || 443` is what `https.request` does. An oracle row would ask port 443 of this PC.
    #[test]
    fn a_link_whose_port_is_no_number_goes_to_port_443() {
        for query in ["a=lo:127.0.0.1&p=x", "a=lo:127.0.0.1", "a=lo:127.0.0.1&p=0"] {
            let link = PairingLink::read(&format!("asb://pair?v=1&{query}&f=00&c=A")).unwrap();
            assert_eq!(link.gateway().unwrap().port, 443, "{query}");
        }
    }

    /// The POST reads its URL as `new URL` does, and only https goes out. Nothing answers here, so no request is sent.
    #[test]
    fn a_callback_post_goes_to_the_host_of_new_url() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let place = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
            let post = https_post(&Env::new());
            for url in [format!("HTTPS://{place}/x"), format!(" https://{place}/x"), format!("https:{place}/x")] {
                let sent = post(url.clone(), Vec::new(), "{}".into());
                let (sent, asked) = tokio::join!(sent, async {
                    let asked = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await;
                    asked.is_ok_and(|asked| asked.is_ok())
                });
                assert_eq!((sent, asked), (Err("network error"), true), "{url}");
            }
            assert_eq!(post(format!("http://{place}/x"), Vec::new(), "{}".into()).await, Err("network error"));
            let quiet = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
            assert!(quiet.is_err());
        });
    }
}
