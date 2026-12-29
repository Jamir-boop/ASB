//! `asb group`, `asb network`, and `asb phone` (port of `scripts/asb-group.mjs`): they call the group and phone routes of the running engine.

use std::fmt;
use std::io::{self, Read};
use std::time::{Duration, Instant};

use asb_core::js::{self, LocalFields, Lossless, Units};
use asb_core::machine_group::{JoinLink, group_path, object, text};
use asb_core::path;
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::bun_not_found;
use asb_core::program;
use asb_core::runtime_text::{self, uninterrupted};
use asb_core::text::Utf8Decoder;
use asb_engine::gateway::{phone_tls_dir, tls_files};
use asb_engine::instance::{
    RequestOptions, ServiceRuntime, find_running_service, read_service_runtime, request_instance,
};
use asb_engine::relay::RELAY_LIMIT;
use tokio::task::LocalSet;

use crate::hook::wait_for_input;
use locale_time::LocaleTimes;

pub mod locale_time;

const USAGE: &str = "Usage: asb group status [--json] | invite | join [<link>] [--name <name>] [--yes] | remove <name> | leave | sync on|off | auto-update on|off
                        | update [<name>] | reset-identity
       asb network status [--json] | enable <address>... | disable
       asb phone status [--json] | pair | remove <name> | remove --id <id>";

/// The text after `asb <area>: `, and the free name that the engine suggests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub message: String,
    pub suggestion: Option<String>,
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

fn failure(message: impl Into<String>) -> Failure {
    Failure { message: message.into(), suggestion: None }
}

#[derive(Debug, PartialEq, Eq)]
enum Command<'a> {
    Status {
        json: bool,
    },
    Invite,
    Leave,
    ResetIdentity,
    Remove {
        name: &'a str,
    },
    RemoveById {
        id: &'a str,
    },
    /// An empty name is this machine.
    Update {
        name: &'a str,
    },
    Sync {
        on: bool,
    },
    AutoUpdate {
        on: bool,
    },
    /// With no link, join asks for it (cmd.exe splits a typed link at each &).
    Join {
        link: &'a str,
        name: &'a str,
        yes: bool,
    },
    Pair,
    Enable {
        addresses: &'a [&'a str],
    },
    Disable,
}

fn parse_join<'a>(rest: &[&'a str]) -> Option<Command<'a>> {
    let has_link = rest.first().is_some_and(|link| !link.is_empty() && !link.starts_with("--"));
    let (link, rest) = if has_link { (rest[0], &rest[1..]) } else { ("", rest) };
    let (mut name, mut yes) = ("", false);
    let mut words = rest.iter().copied();
    while let Some(word) = words.next() {
        match word {
            "--yes" if !yes => yes = true,
            "--name" if name.is_empty() => {
                name = words.next().filter(|value| !value.is_empty() && !value.starts_with("--"))?;
            }
            _ => return None,
        }
    }
    Some(Command::Join { link, name, yes })
}

fn parse_args<'a>(args: &'a [&'a str]) -> Option<(&'a str, Command<'a>)> {
    let (&area, words) = args.split_first()?;
    let is_name = |word: &str| !word.starts_with("--");
    let command = match (area, words) {
        ("group" | "network" | "phone", ["status"]) => Command::Status { json: false },
        ("group" | "network" | "phone", ["status", "--json"]) => Command::Status { json: true },
        ("group", ["invite"]) => Command::Invite,
        ("group", ["leave"]) => Command::Leave,
        ("group", ["reset-identity"]) => Command::ResetIdentity,
        ("group" | "phone", ["remove", name]) if is_name(name) => Command::Remove { name },
        ("group", ["update"]) => Command::Update { name: "" },
        ("group", ["update", name]) if is_name(name) => Command::Update { name },
        ("group", ["sync", value @ ("on" | "off")]) => Command::Sync { on: *value == "on" },
        ("group", ["auto-update", value @ ("on" | "off")]) => Command::AutoUpdate { on: *value == "on" },
        ("group", ["join", rest @ ..]) => parse_join(rest)?,
        ("phone", ["pair"]) => Command::Pair,
        ("phone", ["remove", "--id", id]) => Command::RemoveById { id },
        ("network", ["disable"]) => Command::Disable,
        ("network", ["enable", addresses @ ..])
            if !addresses.is_empty() && addresses.iter().all(|address| is_name(address)) =>
        {
            Command::Enable { addresses }
        }
        _ => return None,
    };
    Some((area, command))
}

/// `${value}` of a field of a reply.
pub(crate) fn shown(value: Option<&Lossless>) -> String {
    value.map_or_else(|| "undefined".to_owned(), |value| js::string_of(&value.to_value()).into_owned())
}

fn is_true(value: Option<&Lossless>) -> bool {
    value == Some(&Lossless::Bool(true))
}

/// `Boolean(value)`
fn is_truthy(value: Option<&Lossless>) -> bool {
    value.is_some_and(|value| js::truthy(&value.to_value()))
}

/// The items of a list; none for a field that has no list.
pub(crate) fn items(value: Option<&Lossless>) -> &[Lossless] {
    if let Some(Lossless::Array(items)) = value { items } else { &[] }
}

/// The first units of a text, for a person.
fn start_of(value: Option<&Lossless>, length: isize) -> String {
    js::utf16_slice(&shown(value), 0, Some(length)).into_owned()
}

/// Groups of four characters, which two people can compare.
fn grouped(fingerprint: &str) -> String {
    let chars: Vec<char> = fingerprint.chars().collect();
    chars.chunks(4).map(String::from_iter).collect::<Vec<_>>().join(" ")
}

/// `new Date(value)`; `None` is one with no time.
fn time_of(value: Option<&Lossless>) -> Option<LocalFields> {
    let time_ms = match value? {
        Lossless::Null => 0,
        Lossless::Number(ms) if ms.abs() <= 8.64e15 => ms.trunc() as i64,
        Lossless::String(text) => js::date_parse(&text.to_string_lossy())?,
        _ => return None,
    };
    js::local_fields(time_ms)
}

/// One request to the engine, with the reply of status 200 or the error text.
pub async fn api(runtime: &ServiceRuntime, route: &str, options: RequestOptions) -> Result<Lossless, Failure> {
    let reply = request_instance(runtime, route, options).await.map_err(|error| failure(error.message))?;
    if reply.status_code == 200 {
        return Ok(reply.body);
    }
    let text_of = |name: &str| match reply.body.get(name) {
        Some(Lossless::String(text)) => Some(text.to_string_lossy()),
        _ => None,
    };
    let message = text_of("error").unwrap_or_else(|| format!("ASB returned HTTP {}.", reply.status_code));
    Err(Failure { message, suggestion: text_of("suggestion") })
}

const REQUEST_LIMIT: Duration = Duration::from_secs(15);

async fn get(runtime: &ServiceRuntime, route: &str) -> Result<Lossless, Failure> {
    api(runtime, route, RequestOptions { timeout: REQUEST_LIMIT, ..RequestOptions::default() }).await
}

async fn post<const N: usize>(
    runtime: &ServiceRuntime,
    route: &str,
    body: [(&str, Lossless); N],
    timeout: Duration,
) -> Result<Lossless, Failure> {
    let options = RequestOptions { method: "POST", body: Some(object(body)), timeout, ..RequestOptions::default() };
    api(runtime, route, options).await
}

/// The engine sends `relay` only for a group with another machine (`status` of the relay).
fn relay_text(relay: &Lossless) -> String {
    let state = shown(relay.get("state"));
    match state.as_str() {
        "running" => "Message relay: running.".to_owned(),
        "stopped" => format!("Message relay: stopped after {RELAY_LIMIT}."),
        "no-bun" => {
            let folders: Vec<String> =
                items(relay.get("bunFolders")).iter().map(|folder| shown(Some(folder))).collect();
            format!("Message relay: not running. {}", bun_not_found(&folders))
        }
        _ => "Message relay: not running.".to_owned(),
    }
}

fn on_off(is_on: bool) -> &'static str {
    if is_on { "on" } else { "off" }
}

fn board_sync_text(value: &Lossless) -> String {
    format!("Board sync: {}.", on_off(value.get("boardSync") != Some(&Lossless::Bool(false))))
}

fn auto_update_text(value: &Lossless) -> String {
    format!("Automatic updates: {}.", on_off(is_true(value.get("autoUpdate"))))
}

fn version_text(machine: &Lossless) -> String {
    if !is_truthy(machine.get("asbVersion")) {
        return String::new();
    }
    let build = machine.get("asbBuild");
    let build = if is_truthy(build) { format!(" ({})", start_of(build, 7)) } else { String::new() };
    let update = machine.get("update").unwrap_or(&Lossless::Null);
    let state = match shown(update.get("state")).as_str() {
        "running" => ", updating".to_owned(),
        "failed" => format!(", update failed: {}", shown(update.get("error"))),
        _ => String::new(),
    };
    format!(" ASB {}{build}{state}", shown(machine.get("asbVersion")))
}

fn member_text(member: &Lossless, times: &LocaleTimes) -> String {
    let state = if is_truthy(member.get("isSelf")) {
        "this machine".to_owned()
    } else if is_truthy(member.get("online")) {
        "online".to_owned()
    } else if is_truthy(member.get("lastOkAtMs")) {
        format!("offline, last seen {}", times.date_and_time(time_of(member.get("lastOkAtMs"))))
    } else {
        "offline".to_owned()
    };
    let address = |item: &Lossless| format!("{}:{}", shown(item.get("kind")), shown(item.get("address")));
    let addresses: Vec<String> = items(member.get("addresses")).iter().map(address).collect();
    let (name, id) = (shown(member.get("name")), start_of(member.get("machineId"), 8));
    format!("  {name} ({id}): {state} {}{}", addresses.join(", "), version_text(member))
}

fn group_text(value: &Lossless, times: &LocaleTimes) -> String {
    let own = value.get("self").unwrap_or(&Lossless::Null);
    let name = shown(own.get("name"));
    let settings = [
        format!("Network access: {}.", on_off(is_truthy(value.get("networkEnabled")))),
        board_sync_text(value),
        auto_update_text(value),
    ];
    if !is_truthy(value.get("groupId")) {
        let first = format!("This machine is not in a group. Its suggested name is {name}.");
        return [&[first][..], &settings].concat().join("\n");
    }
    let id = start_of(own.get("machineId"), 8);
    let mut lines = vec![format!("Group {}. This machine: {name} ({id}).", shown(value.get("groupId")))];
    lines.extend(settings);
    lines.push("Machines:".to_owned());
    lines.extend(items(value.get("members")).iter().map(|member| member_text(member, times)));
    let phones: Vec<String> = items(value.get("phones")).iter().map(|phone| shown(phone.get("name"))).collect();
    lines.push(format!("Phones: {}.", if phones.is_empty() { "none".to_owned() } else { phones.join(", ") }));
    lines.extend(value.get("relay").filter(|relay| is_truthy(Some(relay))).map(relay_text));
    lines.join("\n")
}

pub fn network_text(value: &Lossless) -> String {
    let is_enabled = is_truthy(value.get("enabled"));
    let listening = items(value.get("listening"));
    if !is_enabled && listening.is_empty() {
        return "Network access is off.".to_owned();
    }
    let address = |item: &Lossless| format!("{} ({})", shown(item.get("address")), shown(item.get("kind")));
    let addresses: Vec<String> = listening.iter().map(address).collect();
    let error = value.get("error").filter(|error| is_truthy(Some(error)));
    format!(
        "Network access is on{}, port {}: {}.{}",
        if is_enabled { "" } else { " for group machines only" },
        shown(value.get("port")),
        if addresses.is_empty() { "not listening now".to_owned() } else { addresses.join(", ") },
        error.map_or_else(String::new, |error| format!(" {}", shown(Some(error)))),
    )
}

fn phone_text(value: &Lossless, times: &LocaleTimes) -> String {
    let phone = |device: &Lossless| {
        let seen = device.get("lastSeenAtMs");
        format!(
            "  {} ({}): paired {}, last seen {}",
            shown(device.get("name")),
            shown(device.get("id")),
            times.date(time_of(device.get("createdAtMs"))),
            if is_truthy(seen) { times.date_and_time(time_of(seen)) } else { "never".to_owned() }
        )
    };
    let phones: Vec<String> = items(value.get("devices")).iter().map(phone).collect();
    let head = if phones.is_empty() { "Paired phones: none." } else { "Paired phones:" };
    [&[network_text(value), head.to_owned()][..], &phones].concat().join("\n")
}

/// The longest text of Node.js, in UTF-16 units.
pub const LONGEST_TEXT: usize = 0x1fff_ffe8;
/// `crlfDelay` of `node:readline`
const SPLIT_LINE_END_MS: u128 = 100;

/// One reader for all questions of a command: it keeps the lines of a piped answer until the next question.
/// The end of the input (Ctrl-D) and an input that does not read give an empty answer, which counts as no.
pub struct Questions<'a> {
    input: &'a mut dyn Read,
    /// `process.stdout.write`, for a question with no line end.
    write: &'a dyn Fn(&str),
    decoder: Utf8Decoder,
    waiting: String,
    /// The time of a read that ended with `\r`.
    return_at: Option<Instant>,
    /// The input ended, so no question reads again: a terminal would give more text after Ctrl-D.
    has_ended: bool,
}

impl<'a> Questions<'a> {
    pub fn new(input: &'a mut dyn Read, write: &'a dyn Fn(&str)) -> Self {
        Self {
            input,
            write,
            decoder: Utf8Decoder::default(),
            waiting: String::new(),
            return_at: None,
            has_ended: false,
        }
    }

    /// The trimmed answer.
    pub fn ask(&mut self, question: &str) -> String {
        (self.write)(question);
        js::trim(&self.line()).to_owned()
    }

    /// The next line, with the line ends of `node:readline`.
    fn line(&mut self) -> String {
        let mut length = js::utf16_len(&self.waiting);
        let mut searched = 0;
        let mut chunk = vec![0; 64 * 1024];
        loop {
            // One search for each character is much faster than one for all of them.
            let new = &self.waiting[searched..];
            let ends = ['\n', '\r', '\u{2028}', '\u{2029}'].into_iter().filter_map(|end| new.find(end));
            if let Some(at) = ends.min() {
                let at = searched + at;
                let end = &self.waiting[at..];
                let end = if end.starts_with("\r\n") { 2 } else { end.chars().next().map_or(0, char::len_utf8) };
                let rest = self.waiting.split_off(at + end);
                let mut line = std::mem::replace(&mut self.waiting, rest);
                line.truncate(at);
                return line;
            }
            if self.has_ended {
                return std::mem::take(&mut self.waiting);
            }
            searched = self.waiting.len();
            match uninterrupted(|| self.input.read(&mut chunk)) {
                Ok(0) => self.has_ended = true,
                Ok(count) => {
                    let text = self.decoder.push(&chunk[..count]);
                    let text = self.without_split_line_end(&text);
                    length += js::utf16_len(text);
                    if length > LONGEST_TEXT {
                        program::uncaught(program::Origin::Exception, "RangeError", "Invalid string length");
                    }
                    self.waiting.push_str(text);
                }
                Err(_) => {
                    self.has_ended = true;
                    self.waiting.clear();
                    return String::new();
                }
            }
        }
    }

    /// The two characters of a Windows line end can come in two reads. After a longer pause, the second one is a line end of its own.
    fn without_split_line_end<'t>(&mut self, text: &'t str) -> &'t str {
        let now = Instant::now();
        let is_split = self.return_at.is_some_and(|at| (now - at).as_millis() <= SPLIT_LINE_END_MS);
        self.return_at = text.ends_with('\r').then_some(now);
        text.strip_prefix('\n').filter(|_| is_split).unwrap_or(text)
    }
}

/// stdin that waits for its text, also when another program made it nonblocking.
pub struct WaitingStdin;

impl Read for WaitingStdin {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            match io::stdin().read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => wait_for_input()?,
                result => return result,
            }
        }
    }
}

/// What a command gets from its caller.
pub struct GroupOptions<'a> {
    pub env: &'a Env,
    pub home: &'a str,
    pub platform: Platform,
    /// `process.stdout.write`
    pub write: &'a dyn Fn(&str),
    /// One text with a line end after it, on stdout and on stderr.
    pub print: &'a dyn Fn(&str),
    pub print_error: &'a dyn Fn(&str),
}

async fn run(
    command: &Command<'_>,
    area: &str,
    options: &GroupOptions<'_>,
    input: &mut dyn Read,
) -> Result<(), Failure> {
    let GroupOptions { env, home, platform, print, .. } = *options;
    if *command == Command::ResetIdentity {
        return reset_identity(options).await;
    }
    let runtime = read_service_runtime(env, platform, home)
        .ok_or_else(|| failure("ASB is not running. Start it: asb engine start."))?;
    let times = || LocaleTimes::of(&js::user_locale(|name| env.get(name).cloned()));
    match (area, command) {
        ("phone", _) => phone(&runtime, command, times, print).await,
        ("network", _) => network(&runtime, command, print).await,
        _ => group(&runtime, command, times, options, input).await,
    }
}

async fn reset_identity(options: &GroupOptions<'_>) -> Result<(), Failure> {
    let GroupOptions { env, home, platform, print, .. } = *options;
    if find_running_service(env, platform, home).await.is_some() {
        return Err(failure("Stop ASB first: asb engine stop."));
    }
    if uninterrupted(|| std::fs::metadata(group_path(env, platform, home))).is_ok() {
        return Err(failure("Leave the group first: asb group leave."));
    }
    for name in tls_files(platform) {
        let file = path::join(&[&phone_tls_dir(env, platform, home), name]);
        runtime_text::remove_file(file).map_err(|error| failure(error.to_string()))?;
    }
    print("Identity reset. Paired phones must pair again.");
    Ok(())
}

async fn phone(
    runtime: &ServiceRuntime,
    command: &Command<'_>,
    times: impl Fn() -> LocaleTimes,
    print: &dyn Fn(&str),
) -> Result<(), Failure> {
    if *command == Command::Pair {
        let value = post(runtime, "/api/phone/pairing", [], REQUEST_LIMIT).await?;
        print(&format!(
            "Pairing link: {}\nThe link works one time until {}.\nScan it as a QR code or paste it in the ASB app on the phone.",
            shown(value.get("uri")),
            times().time(time_of(value.get("expiresAtMs")))
        ));
        return Ok(());
    }
    let current = get(runtime, "/api/phone").await?;
    let devices = items(current.get("devices"));
    let (matches, none): (Vec<&Lossless>, String) = match command {
        Command::Status { json } => {
            print(&if *json { js::stringify_lossless(&current) } else { phone_text(&current, &times()) });
            return Ok(());
        }
        Command::RemoveById { id } => (
            devices.iter().filter(|device| device.get("id") == Some(&text(id))).collect(),
            format!("No phone with the ID {id} is paired."),
        ),
        Command::Remove { name } => (
            devices.iter().filter(|device| has_name(device, name)).collect(),
            format!("No phone named {name} is paired."),
        ),
        _ => return Ok(()),
    };
    let Some(device) = matches.first() else { return Err(failure(none)) };
    if let (Command::Remove { name }, [_, _, ..]) = (command, &matches[..]) {
        let ids: Vec<String> = matches.iter().map(|device| shown(device.get("id"))).collect();
        let message =
            format!("More than one phone is named {name}: {}. Use asb phone remove --id <id>.", ids.join(", "));
        return Err(failure(message));
    }
    post(runtime, &format!("/api/phone/devices/{}/revoke", shown(device.get("id"))), [], REQUEST_LIMIT).await?;
    print(&format!("{} was removed.", shown(device.get("name"))));
    Ok(())
}

async fn network(runtime: &ServiceRuntime, command: &Command<'_>, print: &dyn Fn(&str)) -> Result<(), Failure> {
    let current = get(runtime, "/api/phone").await?;
    let listed: Vec<&Lossless> =
        items(current.get("addresses")).iter().filter_map(|item| item.get("address")).collect();
    let chosen: Vec<Lossless> = match command {
        Command::Status { json } => {
            print(&if *json { js::stringify_lossless(&current) } else { network_text(&current) });
            return Ok(());
        }
        Command::Enable { addresses } => {
            let chosen: Vec<Lossless> = addresses.iter().map(|address| text(address)).collect();
            let repeats = addresses.iter().enumerate().any(|(index, address)| addresses[..index].contains(address));
            if repeats || chosen.iter().any(|address| !listed.contains(&address)) {
                let listed: Vec<String> = listed.iter().map(|address| shown(Some(address))).collect();
                let listed = if listed.is_empty() { "none found".to_owned() } else { listed.join(", ") };
                return Err(failure(format!("Choose network addresses on this PC: {listed}.")));
            }
            chosen
        }
        // The server accepts only addresses that are on this PC now.
        _ => items(current.get("bindAddresses")).iter().filter(|address| listed.contains(address)).cloned().collect(),
    };
    let mut body = vec![
        ("enabled", Lossless::Bool(matches!(command, Command::Enable { .. }))),
        ("bindAddresses", Lossless::Array(chosen)),
    ];
    body.extend(current.get("port").map(|port| ("port", port.clone())));
    let options = RequestOptions {
        method: "POST",
        body: Some(object(body)),
        timeout: REQUEST_LIMIT,
        ..RequestOptions::default()
    };
    print(&network_text(&api(runtime, "/api/phone/settings", options).await?));
    Ok(())
}

/// `item.name.toLowerCase() === name.toLowerCase()`
fn has_name(item: &Lossless, name: &str) -> bool {
    matches!(item.get("name"), Some(Lossless::String(own)) if own.to_lower_case() == Units::from(name).to_lower_case())
}

fn member_named<'a>(value: &'a Lossless, name: &str) -> Result<&'a Lossless, Failure> {
    let member = items(value.get("members")).iter().find(|member| has_name(member, name));
    member.ok_or_else(|| failure(format!("No machine named {name} is in the group.")))
}

fn machine_body(machine: &Lossless) -> [(&'static str, Lossless); 1] {
    [("machineId", machine.get("machineId").cloned().unwrap_or(Lossless::Null))]
}

async fn group(
    runtime: &ServiceRuntime,
    command: &Command<'_>,
    times: impl Fn() -> LocaleTimes,
    options: &GroupOptions<'_>,
    input: &mut dyn Read,
) -> Result<(), Failure> {
    let print = options.print;
    match command {
        Command::Status { json } => {
            let value = get(runtime, "/api/group").await?;
            print(&if *json { js::stringify_lossless(&value) } else { group_text(&value, &times()) });
        }
        Command::Sync { on } => {
            let body = [("boardSync", Lossless::Bool(*on))];
            print(&board_sync_text(&post(runtime, "/api/group/settings", body, REQUEST_LIMIT).await?));
        }
        Command::AutoUpdate { on } => {
            let body = [("autoUpdate", Lossless::Bool(*on))];
            print(&auto_update_text(&post(runtime, "/api/group/settings", body, REQUEST_LIMIT).await?));
        }
        Command::Update { name } => {
            let value = get(runtime, "/api/group").await?;
            let machine = if name.is_empty() {
                value.get("self").unwrap_or(&Lossless::Null)
            } else {
                member_named(&value, name)?
            };
            // The reply comes after the download of the new version.
            post(runtime, "/api/group/update", machine_body(machine), Duration::from_secs(120)).await?;
            let name = shown(machine.get("name"));
            print(&format!("{name} installs the new version now. To see the result, run: asb group status"));
        }
        Command::Invite => {
            let value = post(runtime, "/api/group/invite", [], REQUEST_LIMIT).await?;
            print(&format!(
                "Join link: {}\nFingerprint: {}\nThe link works one time until {}.\n\
                 On the other machine, run: asb group join '<link>'\n\
                 On Windows, run asb group join and paste the link when it asks.",
                shown(value.get("link")),
                grouped(&shown(value.get("fingerprint"))),
                times().time(time_of(value.get("expiresAtMs")))
            ));
        }
        Command::Join { link, name, yes } => join(runtime, (link, name, *yes), options, input).await?,
        Command::Remove { name } => {
            let value = get(runtime, "/api/group").await?;
            let member = member_named(&value, name)?;
            post(runtime, "/api/group/remove", machine_body(member), REQUEST_LIMIT).await?;
            print(&format!("{} was removed from the group.", shown(member.get("name"))));
        }
        _ => {
            post(runtime, "/api/group/leave", [], Duration::from_secs(30)).await?;
            print("This machine left the group.");
        }
    }
    Ok(())
}

async fn join(
    runtime: &ServiceRuntime,
    (link, name, yes): (&str, &str, bool),
    options: &GroupOptions<'_>,
    input: &mut dyn Read,
) -> Result<(), Failure> {
    let mut questions = Questions::new(input, options.write);
    let link = if link.is_empty() { questions.ask("Paste the join link: ") } else { link.to_owned() };
    if link.is_empty() {
        return Err(failure("No join link."));
    }
    // The engine checks the link fully; this parse only shows what the user must compare.
    let inviter = JoinLink::parse(&link, |_, _| true).ok_or_else(|| failure("This join link is not valid."))?;
    (options.print)(&format!("Inviter: {}\nFingerprint: {}", inviter.name, grouped(&inviter.fingerprint)));
    if !yes {
        let answer = questions.ask("Does the other machine show this fingerprint? [y/N] ");
        if !answer.eq_ignore_ascii_case("y") && !answer.eq_ignore_ascii_case("yes") {
            return Err(failure("ASB did not join the group."));
        }
    }
    let body = [("link", text(&link)), ("name", text(name))];
    post(runtime, "/api/group/join", body, Duration::from_secs(60)).await.map_err(|error| {
        match error.suggestion.as_deref().filter(|suggestion| !suggestion.is_empty()) {
            Some(name) => failure(format!("{} Use another name, for example: --name {name}", error.message)),
            None => error,
        }
    })?;
    (options.print)(&format!("This machine joined the group of {}.", inviter.name));
    Ok(())
}

/// `main(args, options)` of `scripts/asb-group.mjs`; the first argument is `group`, `network`, or `phone`. It needs a `LocalSet`.
pub async fn main_with(args: &[&str], options: &GroupOptions<'_>, input: &mut dyn Read) -> i32 {
    let Some((area, command)) = parse_args(args) else {
        (options.print_error)(USAGE);
        return 2;
    };
    match run(&command, area, options, input).await {
        Ok(()) => 0,
        Err(error) => {
            (options.print_error)(&format!("asb {area}: {error}"));
            1
        }
    }
}

/// The command of the `asb` program.
pub fn main(args: &[&str], env: &Env, home: &str, platform: Platform) -> io::Result<i32> {
    let options = GroupOptions {
        env,
        home,
        platform,
        write: &program::write_stdout,
        print: &|line| program::write_stdout(&format!("{line}\n")),
        print_error: &|line| program::write_stderr(&format!("{line}\n")),
    };
    let mut stdin = WaitingStdin;
    let command = main_with(args, &options, &mut stdin);
    Ok(asb_engine::runtime()?.block_on(LocalSet::new().run_until(command)))
}
