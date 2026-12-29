//! Tailscale Funnel for the connector port. Linux only. Every command is injected: tests never start a real program.

use std::sync::LazyLock;

use asb_core::js::{self, Lossless, Units};
use asb_core::platform::Platform;
use asb_core::runtime_text;
use regex::Regex;

const HTTPS_PORTS: [u16; 3] = [443, 8443, 10000];
pub const DEFAULT_PORT: u16 = 4631;

pub struct TunnelIo<'a> {
    pub platform: Platform,
    pub exec: Exec<'a>,
    /// `None` reads `/etc/os-release`.
    pub os_release: Option<&'a str>,
    /// `None` takes the user of this process.
    pub user: Option<&'a str>,
    pub config_port: u16,
    pub json: bool,
}

pub struct ExecOutput {
    pub stdout: String,
    pub stderr: String,
}

pub struct ExecError {
    pub message: String,
    pub code: Option<String>,
    pub stdout: String,
    pub stderr: String,
}

pub type Exec<'a> = &'a dyn Fn(&str, &[&str], u64) -> Result<ExecOutput, ExecError>;

/// `print` gets the plan before its first command runs: the user must see what a password prompt is for.
pub fn tunnel(action: &str, io: &TunnelIo<'_>, print: &mut dyn FnMut(String)) -> Result<(), String> {
    let port = io.config_port;
    check_tunnel_port(port, port)?;
    let mut report = |text: String, value: Lossless| {
        print(if io.json { js::stringify_lossless(&value) } else { text });
        Ok(())
    };
    let (mut user, mut release) = (String::new(), Release::default());
    if io.platform == Platform::Linux && (action == "setup" || action == "plan") {
        user = io.user.map_or_else(system_user, |user| Ok(user.to_owned()))?;
        if !operator_ok(&user) {
            return Err("Invalid Tailscale operator name.".into());
        }
        release = match io.os_release {
            Some(text) => release_info(text)?,
            None => release_info(&runtime_text::read_text("/etc/os-release").map_err(|error| error.to_string())?)?,
        };
    }
    let status = tunnel_status(io.platform, io.exec, port)?;
    let next = text_of(&status, "next");
    let public_url = optional_text(&status, "publicUrl");
    let https_port = number_of(&status, "httpsPort");
    if action == "status" {
        let text = format!("Public address: {}. Next: {next}.", public_url.as_deref().unwrap_or("off"));
        return report(text, status);
    }
    if action == "stop" {
        let Some(https_port) = https_port else {
            return report(
                "No public address to stop.".into(),
                object(&[("stopped", Lossless::Bool(false)), ("httpsPort", Lossless::Null)]),
            );
        };
        if taken(&status).contains(&https_port) {
            return Err("Another mapping uses this port.".into());
        }
        if (io.exec)("tailscale", &["funnel", &format!("--https={https_port}"), "off"], 30_000).is_err() {
            return Err("Cannot stop Funnel.".into());
        }
        return report(
            format!("Stopped the public address on port {https_port}."),
            object(&[("stopped", Lossless::Bool(true)), ("httpsPort", Lossless::Number(https_port))]),
        );
    }
    let plan = tunnel_plan(&status, port, io.exec, &release, &user)?;
    if action == "plan" && io.json {
        return report(String::new(), plan.value(&next));
    }
    if plan.commands.is_empty() && action == "setup" && next != "done" {
        return Err(plan.text);
    }
    if !io.json {
        print(plan.text.clone());
        for command in &plan.commands {
            print(js::stringify_lossless(&string_array(command)));
        }
    }
    if action == "plan" {
        return Ok(());
    }
    let mut report = |text: String, value: Lossless| {
        print(if io.json { js::stringify_lossless(&value) } else { text });
        Ok(())
    };
    let done = |after: &str, url: Option<&str>, public_url: Option<&str>| {
        object(&[
            ("done", Lossless::String(Units::from(next.as_str()))),
            ("next", Lossless::String(Units::from(after))),
            ("url", text_or_null(url)),
            ("publicUrl", text_or_null(public_url)),
        ])
    };
    for command in &plan.commands {
        let Some((file, args)) = command.split_first() else { continue };
        let timeout = if next == "install" { 600_000 } else { 120_000 };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let ran = (io.exec)(file, &args, timeout);
        let (stdout, stderr) = match &ran {
            Ok(output) => (&output.stdout, &output.stderr),
            Err(error) => (&error.stdout, &error.stderr),
        };
        if (next == "sign-in" || next == "funnel")
            && let Some(url) = login_url(stdout).or_else(|| login_url(stderr))
        {
            return report(
                format!("Open {url} and run asb connector tunnel setup again."),
                done(&next, Some(url), None),
            );
        }
        if ran.is_err() {
            return Err(format!("Tailscale step failed: {next}."));
        }
    }
    let after = if plan.commands.is_empty() { status } else { tunnel_status(io.platform, io.exec, port)? };
    let after_next = text_of(&after, "next");
    let after_url = optional_text(&after, "publicUrl");
    let value = done(&after_next, None, after_url.as_deref());
    report(after_url.unwrap_or_else(|| format!("Next: {after_next}. Run asb connector tunnel setup again.")), value)
}

fn text_or_null(text: Option<&str>) -> Lossless {
    text.map_or(Lossless::Null, |text| Lossless::String(Units::from(text)))
}

/// `userInfo().username`
#[cfg(unix)]
fn system_user() -> Result<String, String> {
    asb_core::platform::user_name().map_err(|error| error.to_string())
}

/// Only Linux has a tunnel.
#[cfg(not(unix))]
fn system_user() -> Result<String, String> {
    Err("Invalid Tailscale operator name.".into())
}

/// The saved address, or the one Funnel already publishes for this port.
pub fn public_address(public_url: Option<&str>, port: u16, exec: Exec<'_>) -> (Option<String>, Option<&'static str>) {
    if let Some(url) = public_url {
        return (Some(url.to_owned()), Some("saved"));
    }
    if check_tunnel_port(port, port).is_ok()
        && let Ok(mapping) = funnel_mappings(exec, port)
        && let Some(url) = optional_text(&mapping, "publicUrl")
    {
        return (Some(url), Some("detected"));
    }
    (None, None)
}

pub fn check_tunnel_port(target_port: u16, connector_port: u16) -> Result<(), String> {
    if !(1024..=65535).contains(&target_port)
        || target_port == 4629
        || target_port == 4630
        || target_port != connector_port
    {
        return Err("Funnel can map only the connector port, not the engine or phone port.".into());
    }
    Ok(())
}

fn operator_ok(user: &str) -> bool {
    let mut chars = user.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_ascii_lowercase() => {}
        _ => return false,
    }
    user.chars().count() <= 32
        && user.chars().all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '_' || char == '-')
}

#[derive(Default)]
struct Release {
    id: String,
    codename: String,
}

fn release_info(text: &str) -> Result<Release, String> {
    let mut release = Release::default();
    for line in text.split('\n') {
        // The `.` of the baseline pattern takes no such character, so a line with one is no name.
        if line.contains(['\r', '\u{2028}', '\u{2029}']) {
            continue;
        }
        let Some(rest) = line.strip_prefix("ID=").or_else(|| line.strip_prefix("VERSION_CODENAME=")) else { continue };
        let value = rest
            .strip_prefix('"')
            .and_then(|inner| inner.strip_suffix('"'))
            .or_else(|| rest.strip_prefix('\'').and_then(|inner| inner.strip_suffix('\'')))
            .unwrap_or(rest);
        if !release_name_ok(value) {
            return Err("Invalid Linux release name.".into());
        }
        if line.starts_with("ID=") {
            release.id = value.to_owned();
        } else {
            release.codename = value.to_owned();
        }
    }
    Ok(release)
}

fn release_name_ok(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value != "."
        && value != ".."
        && value.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-'))
}

fn tunnel_status(platform: Platform, exec: Exec<'_>, port: u16) -> Result<Lossless, String> {
    let mut status = object(&[
        ("platform", Lossless::String(Units::from("unsupported"))),
        ("installed", Lossless::Bool(false)),
        ("version", Lossless::Null),
        ("running", Lossless::Bool(false)),
        ("signedIn", Lossless::Bool(false)),
        ("operator", Lossless::Bool(false)),
        ("funnel", Lossless::String(Units::from("off"))),
        ("httpsPort", Lossless::Null),
        ("publicUrl", Lossless::Null),
        ("taken", Lossless::Array(Vec::new())),
        ("next", Lossless::String(Units::from("unsupported"))),
    ]);
    if platform != Platform::Linux {
        return Ok(status);
    }
    set(&mut status, "platform", Lossless::String(Units::from("linux")));
    let version = match exec("tailscale", &["version"], 3_000) {
        Ok(output) => output.stdout,
        Err(error) if error.code.as_deref() == Some("ENOENT") => {
            set(&mut status, "next", Lossless::String(Units::from("install")));
            return Ok(status);
        }
        Err(_) => return Err("Cannot read the Tailscale version.".into()),
    };
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(?-u:\b)").expect("a constant pattern"));
    set(&mut status, "version", text_or_null(VERSION.find(&version).map(|found| found.as_str())));
    set(&mut status, "installed", Lossless::Bool(true));
    let reply = match exec("tailscale", &["status", "--json"], 3_000) {
        Ok(output) => output.stdout,
        Err(error) if error.stdout.is_empty() => {
            set(&mut status, "next", Lossless::String(Units::from("start")));
            return Ok(status);
        }
        Err(error) => error.stdout,
    };
    let state = js::parse_lossless(&reply).ok().and_then(|value| value.get("BackendState").cloned());
    let Some(state) = state.filter(truthy) else { return Err("Cannot read the Tailscale state.".into()) };
    let state = text_of_value(&state);
    set(&mut status, "running", Lossless::Bool(true));
    if state == "NeedsLogin" {
        set(&mut status, "next", Lossless::String(Units::from("sign-in")));
        return Ok(status);
    }
    if state != "Running" {
        return Err("Start Tailscale or finish sign-in first.".into());
    }
    set(&mut status, "signedIn", Lossless::Bool(true));
    match funnel_mappings(exec, port) {
        Ok(mapping) => {
            for key in ["funnel", "httpsPort", "publicUrl", "taken"] {
                if let Some(value) = mapping.get(key).cloned() {
                    set(&mut status, key, value);
                }
            }
        }
        Err(error) if permission_denied(&error) => {
            set(&mut status, "next", Lossless::String(Units::from("operator")));
            return Ok(status);
        }
        Err(_) => return Err("Cannot read the Funnel settings.".into()),
    }
    let next = if optional_text(&status, "publicUrl").is_some() { "done" } else { "funnel" };
    set(&mut status, "operator", Lossless::Bool(true));
    set(&mut status, "next", Lossless::String(Units::from(next)));
    Ok(status)
}

fn permission_denied(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    ["permission denied", "access denied", "not permitted", "must be root", "requires root", "sudo"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// `Boolean(value)`
fn truthy(value: &Lossless) -> bool {
    js::truthy(&value.to_value())
}

fn funnel_mappings(exec: Exec<'_>, port: u16) -> Result<Lossless, String> {
    let output = exec("tailscale", &["funnel", "status", "--json"], 3_000)
        .map_err(|error| format!("{} {}", error.stderr, error.message))?;
    // The error of `JSON.parse` has the start of the text, and `permission_denied` looks for its words there.
    let data = js::parse_lossless(&output.stdout).map_err(|error| error.to_string())?;
    let is_record = |value: &Lossless| matches!(value, Lossless::Object(_));
    if !is_record(&data)
        || ["Web", "TCP", "Foreground"]
            .iter()
            .filter_map(|key| data.get(key))
            .any(|value| !matches!(value, Lossless::Null) && !is_record(value))
    {
        return Err("Invalid Funnel status.".into());
    }
    let mut found = None;
    let mut taken = Vec::new();
    for https_port in HTTPS_PORTS {
        let suffix = format!(":{https_port}");
        let key = https_port.to_string();
        let sites: Vec<_> =
            object_entries(data.get("Web")).into_iter().filter(|(host, _)| host.ends_with(&suffix)).collect();
        let matches: Vec<_> =
            sites.iter().filter(|(_, site)| proxy_of(site) == Some(format!("http://127.0.0.1:{port}"))).collect();
        let origin =
            matches.first().and_then(|(host, _)| asb_core::connector::https_origin(&format!("https://{host}")));
        if let Some(origin) = origin.as_ref().filter(|_| found.is_none()) {
            found = Some((https_port, origin.clone()));
        }
        let mut foreground = false;
        for (_, entry) in object_entries(data.get("Foreground")) {
            if matches!(entry, Lossless::Null) {
                return Err("Cannot read properties of null (reading 'TCP')".into());
            }
            foreground = entry.get("TCP").and_then(|tcp| tcp.get(&key)).is_some_and(truthy)
                || object_entries(entry.get("Web")).iter().any(|(host, _)| host.ends_with(&suffix));
            if foreground {
                break;
            }
        }
        let extra_handlers = matches.iter().any(|(_, site)| object_entries(site.get("Handlers")).len() != 1);
        let tcp = data.get("TCP").and_then(|tcp| tcp.get(&key)).filter(|value| truthy(value));
        // A stop by port also removes other handlers on that port.
        if foreground
            || sites.len() != matches.len()
            || extra_handlers
            || tcp.is_some_and(|tcp| origin.is_none() || !tcp.get("HTTPS").is_some_and(truthy))
        {
            taken.push(https_port);
        }
    }
    let (https_port, public_url) = found.unzip();
    Ok(object(&[
        ("funnel", Lossless::String(Units::from(if https_port.is_some() { "on" } else { "off" }))),
        ("httpsPort", https_port.map_or(Lossless::Null, |port| Lossless::Number(f64::from(port)))),
        ("publicUrl", text_or_null(public_url.as_deref())),
        ("taken", Lossless::Array(taken.into_iter().map(|port| Lossless::Number(f64::from(port))).collect())),
    ]))
}

fn proxy_of(site: &Lossless) -> Option<String> {
    match site.get("Handlers").and_then(|handlers| handlers.get("/")).and_then(|handler| handler.get("Proxy")) {
        Some(Lossless::String(units)) => Some(units.to_string_lossy()),
        _ => None,
    }
}

fn object_entries(value: Option<&Lossless>) -> Vec<(String, Lossless)> {
    match value {
        Some(Lossless::Object(map)) => map.iter().map(|(key, value)| (key.to_string_lossy(), value.clone())).collect(),
        _ => Vec::new(),
    }
}

struct Plan {
    commands: Vec<Vec<String>>,
    text: String,
    /// The baseline writes `text` before `commands` for a new repository.
    is_text_first: bool,
}

impl Plan {
    fn new(commands: Vec<Vec<String>>, text: &str) -> Self {
        Self { commands, text: text.into(), is_text_first: false }
    }

    fn value(&self, next: &str) -> Lossless {
        let commands = Lossless::Array(self.commands.iter().map(|command| string_array(command)).collect());
        let mut entries = [("commands", commands), ("text", Lossless::String(Units::from(self.text.as_str())))];
        if self.is_text_first {
            entries.reverse();
        }
        let [first, second] = entries;
        object(&[("next", Lossless::String(Units::from(next))), first, second])
    }
}

fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// `funnelCommand`: only the port of the connector gets a public address.
pub fn funnel_command(connector_port: u16, target_port: u16, https_port: Option<u16>) -> Result<Vec<String>, String> {
    check_tunnel_port(target_port, connector_port)?;
    let https_port = https_port.filter(|port| HTTPS_PORTS.contains(port));
    let https_port = https_port.ok_or("No HTTPS port is available for Funnel.")?;
    let (https, target) = (format!("--https={https_port}"), format!("http://127.0.0.1:{target_port}"));
    Ok(words(&["tailscale", "funnel", "--bg", &https, "--yes", &target]))
}

fn tunnel_plan(status: &Lossless, port: u16, exec: Exec<'_>, release: &Release, user: &str) -> Result<Plan, String> {
    let operator = format!("--operator={user}");
    Ok(match text_of(status, "next").as_str() {
        "install" => install_plan(exec, release),
        "start" => Plan::new(
            vec![words(&["pkexec", "systemctl", "enable", "--now", "tailscaled"])],
            "Start Tailscale now and at system start.",
        ),
        "sign-in" => Plan::new(
            vec![words(&["pkexec", "tailscale", "up", &operator, "--accept-dns=false", "--accept-routes=false"])],
            "Sign in so that this PC joins your Tailscale network.",
        ),
        "operator" => Plan::new(
            vec![words(&["pkexec", "tailscale", "set", &operator])],
            "Let your user account control Tailscale.",
        ),
        "funnel" => {
            let taken = taken(status);
            let free = HTTPS_PORTS.into_iter().find(|port| !taken.contains(&f64::from(*port)));
            Plan::new(
                vec![funnel_command(port, port, free)?],
                "Give only the connector port a public HTTPS address with Tailscale Funnel.",
            )
        }
        "done" => Plan::new(Vec::new(), "The public address is on."),
        _ => Plan::new(Vec::new(), "ASB can set up a public address only on Linux."),
    })
}

fn install_plan(exec: Exec<'_>, release: &Release) -> Plan {
    for (file, arg) in [("apt-cache", "policy"), ("dnf", "info"), ("pacman", "-Si")] {
        let Ok(reply) = exec(file, &[arg, "tailscale"], 30_000) else { continue };
        if file == "apt-cache" && !apt_candidate(&reply.stdout) {
            continue;
        }
        let command = match file {
            "pacman" => words(&["pkexec", "pacman", "-S", "--noconfirm", "tailscale"]),
            "dnf" => words(&["pkexec", "dnf", "install", "-y", "tailscale"]),
            _ => words(&["pkexec", "apt-get", "install", "-y", "tailscale"]),
        };
        return Plan::new(vec![command], "Install Tailscale from the system package repository.");
    }
    let repo = "https://pkgs.tailscale.com/stable";
    let add = |commands| Plan {
        is_text_first: true,
        ..Plan::new(commands, "Add the signed repository from pkgs.tailscale.com and install Tailscale.")
    };
    if release.id == "fedora" {
        let from = format!("--from-repofile={repo}/fedora/tailscale.repo");
        return add(vec![
            words(&["pkexec", "dnf", "config-manager", "addrepo", &from]),
            words(&["pkexec", "dnf", "install", "-y", "tailscale"]),
        ]);
    }
    if (release.id == "debian" || release.id == "ubuntu") && !release.codename.is_empty() {
        if exec("curl", &["--version"], 3_000).is_err() {
            return Plan::new(Vec::new(), "Install curl first, then run asb connector tunnel setup again.");
        }
        let base = format!("{repo}/{}/{}", release.id, release.codename);
        let key = "/usr/share/keyrings/tailscale-archive-keyring.gpg";
        let list = "/etc/apt/sources.list.d/tailscale.list";
        let script = format!(
            "set -e\ncurl -fsS {base}.noarmor.gpg -o {key}\ncurl -fsS {base}.tailscale-keyring.list -o {list}\nchmod 644 {key} {list}\napt-get update\napt-get install -y tailscale"
        );
        return add(vec![words(&["pkexec", "sh", "-c", &script])]);
    }
    Plan::new(Vec::new(), "Install Tailscale from tailscale.com/download.")
}

/// `/^\s*Candidate:\s*[^\s(]/m`: the value can stand on a later line.
fn apt_candidate(stdout: &str) -> bool {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        let space = r"[\s\u{feff}--\u{85}]";
        let pattern = format!(r"(?:^|[\n\r\u{{2028}}\u{{2029}}]){space}*Candidate:{space}*[^{space}(]");
        Regex::new(&pattern).expect("a constant pattern")
    });
    PATTERN.is_match(stdout)
}

/// The first link with a path: the text can name the page alone before it.
fn login_url(text: &str) -> Option<&str> {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"https://login\.tailscale\.com/[^[\s\u{feff}--\u{85}]<>"']+"#).expect("a constant pattern")
    });
    PATTERN.find(text).map(|found| found.as_str())
}

fn string_array(items: &[String]) -> Lossless {
    Lossless::Array(items.iter().map(|item| Lossless::String(Units::from(item.as_str()))).collect())
}

fn taken(status: &Lossless) -> Vec<f64> {
    match status.get("taken") {
        Some(Lossless::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Lossless::Number(value) => Some(*value),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn text_of(value: &Lossless, key: &str) -> String {
    text_of_value(value.get(key).unwrap_or(&Lossless::Null))
}

fn optional_text(value: &Lossless, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Lossless::String(units)) if !units.is_empty() => Some(units.to_string_lossy()),
        _ => None,
    }
}

fn text_of_value(value: &Lossless) -> String {
    match value {
        Lossless::String(units) => units.to_string_lossy(),
        _ => String::new(),
    }
}

fn number_of(value: &Lossless, key: &str) -> Option<f64> {
    match value.get(key) {
        Some(Lossless::Number(number)) => Some(*number),
        _ => None,
    }
}

fn object(entries: &[(&str, Lossless)]) -> Lossless {
    Lossless::Object(entries.iter().map(|(key, value)| (Units::from(*key), value.clone())).collect())
}

fn set(value: &mut Lossless, key: &str, next: Lossless) {
    if let Lossless::Object(map) = value {
        map.insert(Units::from(key), next);
    }
}
