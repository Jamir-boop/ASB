//! The texts of Preferences > Machines.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::cards::times::age_text;
use super::phone_text::{kind_name, list, objects, shown};
use super::py;
use super::py::time::localtime;
use super::row::{BadReply, Row, RowRead};

pub const MACHINE_INTRO: &str = "All boards in the group can read and send chat, even with phone access off. \
                                 To stop sharing, leave the group. Machines use the addresses that you select in Phone.";
pub const MACHINE_ALONE: &str =
    "This machine is not in a group. Add a machine to make a group, or join the group of another machine.";
pub const MACHINE_OFF: &str = "Network access is off. Machines connect over the same private addresses as phones.";
pub const MACHINE_GROUP_LOST: &str =
    "Cannot load or change the machine group. Check that ASB is running, then try again.";

/// `MACHINE_NAME.fullmatch(name)`
pub fn is_machine_name(name: &str) -> bool {
    let is_edge = |byte: &u8| byte.is_ascii_alphanumeric();
    name.len() <= 32
        && name.as_bytes().first().is_some_and(is_edge)
        && name.bytes().all(|byte| is_edge(&byte) || matches!(byte, b'.' | b'_' | b'-'))
}

pub fn machine_status_text(member: &Row, now_ms: f64) -> String {
    if member.truthy("isSelf") {
        "This machine".into()
    } else if member.truthy("online") {
        "Online".into()
    } else if !member.truthy("lastOkAtMs") {
        "Offline".into()
    } else {
        format!("Offline · last seen {}", age_text(member.millis("lastOkAtMs"), now_ms))
    }
}

pub fn machine_addresses_text(member: &Row) -> String {
    let addresses: Vec<String> = objects(list(member, "addresses"))
        .map(|item| format!("{} ({})", shown(item, "address"), kind_name(item)))
        .collect();
    addresses.join(" · ")
}

pub fn machine_member_subtitle(member: &Row, now_ms: f64) -> String {
    let id = py::first_chars(member.text("machineId"), 8);
    let status = format!("{} · ID {id}", machine_status_text(member, now_ms));
    let addresses = machine_addresses_text(member);
    if addresses.is_empty() { status } else { format!("{status}\n{addresses}") }
}

/// `unicodedata.decimal(char)`, which is `None` where `char.isdecimal()` is false: the digits of each script, in the Unicode of Python 3.13.
pub(super) fn decimal_digit(char: char) -> Option<u32> {
    const ZEROS: [u32; 68] = [
        0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6, 0xe50, 0xed0,
        0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620,
        0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10, 0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0,
        0x112f0, 0x11450, 0x114d0, 0x11650, 0x116c0, 0x11730, 0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x11f50,
        0x16a60, 0x16ac0, 0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e950,
        0x1fbf0,
    ];
    let code = u32::from(char);
    let zero = ZEROS[..ZEROS.partition_point(|zero| *zero <= code)].last()?;
    Some(code - zero).filter(|digit| *digit < 10)
}

/// The three numbers of a version as the length and digits of each, and whether it is a release: a pre-release is older.
type VersionKey = ([(usize, String); 3], bool);

fn version_key(version: &str) -> Option<VersionKey> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A([^.+-]+)\.([^.+-]+)\.([^.+-]+)(-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?\z")
            .expect("a valid pattern")
    });
    let parts = VERSION.captures(version)?;
    let number = |index: usize| {
        let digits: Option<String> = parts[index]
            .chars()
            .map(|char| decimal_digit(char).and_then(|digit| char::from_digit(digit, 10)))
            .collect();
        let digits = digits?.trim_start_matches('0').to_owned();
        Some((digits.len(), digits))
    };
    Some(([number(1)?, number(2)?, number(3)?], parts.get(4).is_none()))
}

pub fn machine_asb_relation(member: &Row, own: &Row) -> &'static str {
    let versions = (version_key(member.text("asbVersion")), version_key(own.text("asbVersion")));
    let (Some(current), Some(baseline)) = versions else { return "" };
    match current.cmp(&baseline) {
        Ordering::Less => return "older than this machine",
        Ordering::Greater => return "newer than this machine",
        Ordering::Equal => {}
    }
    if !member.truthy("asbBuild") || !own.truthy("asbBuild") {
        return "same version as this machine";
    }
    if member["asbBuild"] == own["asbBuild"] {
        return "same as this machine";
    }
    let built_at = |row: &Row| row.millis("asbBuildAtMs").unwrap_or(0.0);
    match built_at(member).total_cmp(&built_at(own)) {
        Ordering::Less => "older build than this machine",
        Ordering::Greater => "newer build than this machine",
        Ordering::Equal => "other build than this machine",
    }
}

fn update_state(member: &Row) -> &str {
    member.get("update").and_then(|update| update.get("state")).and_then(Value::as_str).unwrap_or("")
}

pub fn machine_updating(member: &Row) -> bool {
    update_state(member) == "running"
}

pub fn machine_asb_line(member: &Row, own: &Row) -> String {
    let version = member.text("asbVersion");
    let is_offline = member.get("online") == Some(&Value::Bool(false));
    let line = if version.is_empty() {
        if is_offline { "ASB: not known while offline" } else { "ASB: not known yet" }.to_owned()
    } else {
        let version = format!("ASB {version}");
        let parts = [
            version.as_str(),
            py::first_chars(member.text("asbBuild"), 7),
            if member.truthy("isSelf") { "" } else { machine_asb_relation(member, own) },
            if is_offline { "when last online" } else { "" },
        ];
        parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
    };
    match update_state(member) {
        "running" => line + " · updating…",
        "failed" => {
            let error = member.get("update").and_then(|update| update.get("error")).and_then(Value::as_str);
            format!("{line}\nUpdate failed: {}", error.unwrap_or(""))
        }
        _ => line,
    }
}

/// `bridge` is the reply part of the ASB Bridge on this machine.
pub fn machine_outdated(member: &Row, own: &Row, members: &[Value], bridge: Option<&Row>) -> bool {
    if bridge.is_some_and(|bridge| objects(list(bridge, "apps")).any(|app| app.text("state") == "update")) {
        return true;
    }
    if member.truthy("isSelf") {
        return objects(members).any(|other| {
            other.truthy("online")
                && !other.truthy("isSelf")
                && matches!(
                    machine_asb_relation(other, own),
                    "newer than this machine" | "newer build than this machine"
                )
        });
    }
    matches!(machine_asb_relation(member, own), "older than this machine" | "older build than this machine")
}

/// Whether to show the Update button: only an older ASB counts here, not an older ASB Bridge.
pub fn machine_can_update(member: &Row, own: &Row, members: &[Value]) -> bool {
    member.truthy("online")
        && member.truthy("canUpdate")
        && !machine_updating(member)
        && machine_outdated(member, own, members, None)
}

pub fn machine_phones_text(phones: &[Value]) -> String {
    if phones.is_empty() {
        return String::new();
    }
    let names: Vec<&str> = objects(phones).map(|phone| phone.text("name")).collect();
    format!("Phones in the group: {}. A phone paired on one machine works with all of them.", names.join(", "))
}

/// What the page shows for a reply of `/api/group`.
#[derive(Clone, Debug, PartialEq)]
pub struct MachinesView {
    pub off: bool,
    pub grouped: bool,
    /// The members without this machine.
    pub others: Vec<Row>,
    pub add: bool,
    pub join: bool,
    pub join_visible: bool,
    pub leave_visible: bool,
}

pub fn machines_view(group: &Row) -> MachinesView {
    let is_on = group.truthy("networkEnabled");
    let grouped = group.truthy("groupId");
    MachinesView {
        off: !is_on,
        grouped,
        others: objects(list(group, "members")).filter(|member| !member.truthy("isSelf")).cloned().collect(),
        add: is_on,
        join: is_on,
        join_visible: !grouped,
        leave_visible: grouped,
    }
}

pub fn machine_names_text(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [name] => name.clone(),
        [names @ .., last] => format!("{} and {last}", names.join(", ")),
    }
}

/// The text of the question for Remove (`removed` is the machine name) or Leave (it is empty). `others` are the other active machines.
pub fn machine_confirm_body(others: &[String], removed: &str) -> String {
    let names = machine_names_text(others);
    if !removed.is_empty() {
        let stop = if others.is_empty() { "This PC stops".into() } else { format!("This PC and {names} stop") };
        return format!(
            "{removed} leaves the group. {stop} showing its sessions, and it stops showing theirs. To join again, {removed} must reset \
             its identity first."
        );
    }
    let phones = "Phones that were paired on another machine stop working with this PC.";
    if others.is_empty() {
        return phones.into();
    }
    format!("This PC stops showing the sessions of {names}, and they stop showing its sessions. {phones}")
}

/// The inviter of a join link, for the comparison on the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinLink {
    pub name: String,
    pub fingerprint: String,
}

/// `None` when the text is no join link. The engine checks the rest of the link.
pub fn join_link_summary(text: &str) -> Option<JoinLink> {
    let mut values = HashMap::new();
    for part in py::strip(text).strip_prefix("asb://join?")?.split('&') {
        let (key, value) = part.split_once('=').filter(|(_, value)| !value.contains('='))?;
        if values.insert(key, percent_decoded(value)).is_some() {
            return None;
        }
    }
    let has_all_keys =
        values.len() == 7 && ["v", "g", "a", "p", "f", "c", "n"].iter().all(|key| values.contains_key(key));
    if !has_all_keys || values["v"] != "1" {
        return None;
    }
    let (name, fingerprint) = (values.remove("n")?, values.remove("f")?);
    let is_fingerprint =
        fingerprint.len() == 64 && fingerprint.bytes().all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9'));
    (is_fingerprint && is_machine_name(&name)).then_some(JoinLink { name, fingerprint })
}

/// `urllib.parse.unquote(text)`
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |place: usize| bytes.get(place).and_then(|byte| char::from(*byte).to_digit(16));
        if bytes[at] == b'%'
            && let (Some(high), Some(low)) = (hex(at + 1), hex(at + 2))
        {
            result.push((high * 16 + low) as u8);
            at += 3;
        } else {
            result.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&result).into_owned()
}

/// An error for an impossible time.
pub fn machine_invite_text(expires_at_ms: f64) -> Result<String, BadReply> {
    let ends = localtime((expires_at_ms / 1000.0).floor())?;
    if ends.year < i64::from(i32::MIN) + 1900 {
        return Err(BadReply("OverflowError: year out of range".into()));
    }
    Ok(format!(
        "On the other machine, open Preferences > Machines, select Join a group, and paste this link. The link works once and ends at \
         {:02}:{:02}.",
        ends.hours, ends.minutes
    ))
}
