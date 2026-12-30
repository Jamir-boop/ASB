//! `group.json` and its rules: the members, the phones, the tombstones, the merge of two groups, the invites, and the join links.
//! `names` has the names of the machines.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::hash::Hash;
use std::io::{self, ErrorKind, Write as _};
use std::net::Ipv4Addr;
use std::sync::Arc;

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::js;
use crate::local_http::exact_keys;
use crate::names::{valid_name, valid_phone_name};
use crate::path;
use crate::platform::{Env, Platform};
use crate::platform_paths::config_dir;
use crate::runtime_text::{SystemCall as _, read_text, remove_file, uninterrupted};
use crate::safe_file::{TemporaryFile, create_private_dir, set_mode};
use crate::uri::{decode_component, encode_component};

pub const MAX_MEMBERS: usize = 32;
pub const MAX_PHONES: usize = 64;
pub const MAX_TOMBSTONES: usize = 256;
pub const INVITE_MS: i64 = 600_000;
const MAX_INVITE_FAILURES: u32 = 8;
const MAX_ADDRESSES: usize = 8;
const KINDS: [&str; 3] = ["lan", "zerotier", "tailscale"];
const LINK_START: &str = "asb://join?";
const MAX_LINK_UNITS: usize = 4096;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// The rule for the kind and the address of a member; tests take 127.0.0.1 too.
pub type AddressOk = fn(&str, &str) -> bool;

/// A peer address: a private IPv4 address, or a Tailscale address for the `tailscale` kind (the gateway rules).
pub fn valid_peer_address(kind: &str, address: &str) -> bool {
    address.parse().is_ok_and(|address: Ipv4Addr| match kind {
        "tailscale" => matches!(address.octets(), [100, 64..=127, ..]),
        _ => address.is_private(),
    })
}

/// `validPort`
pub fn port_of(value: &Value) -> Option<u16> {
    value.as_u64().and_then(|port| u16::try_from(port).ok()).filter(|port| *port >= 1024)
}

fn is_time(value: &Value) -> bool {
    value.as_u64().is_some_and(|time| time <= MAX_SAFE_INTEGER)
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The test of a regular expression takes the text of any value, so a number of 16 digits or a list with one good text is an ID too.
fn is_hex_value(value: &Value, length: usize) -> bool {
    is_hex(&js::string_of(value), length)
}

/// 1 to 8 different addresses (`validAddresses`).
pub fn valid_addresses(value: &Value, address_ok: AddressOk) -> bool {
    let Some(items) = value.as_array() else { return false };
    let mut seen = HashSet::new();
    (1..=MAX_ADDRESSES).contains(&items.len())
        && items.iter().all(|item| match (item["kind"].as_str(), item["address"].as_str()) {
            (Some(kind), Some(address)) => {
                exact_keys(item, &["kind", "address"], &[])
                    && KINDS.contains(&kind)
                    && address_ok(kind, address)
                    && seen.insert(address)
            }
            _ => false,
        })
}

/// A machine of the group.
#[derive(Debug)]
pub struct Member {
    /// The entry of the file, with the order of its keys.
    value: Value,
    pub machine_id: String,
    pub name: String,
    pub fingerprint: String,
    pub port: u16,
}

impl Member {
    pub fn new(
        fingerprint: &str,
        name: &str,
        addresses: Value,
        port: u16,
        added_by: &str,
        added_at_ms: i64,
    ) -> Arc<Self> {
        let machine_id = machine_id_of(fingerprint).to_owned();
        let value = json!({ "machineId": machine_id, "name": name, "certFingerprint": fingerprint, "addresses": addresses,
            "port": port, "addedBy": added_by, "addedAtMs": added_at_ms });
        Arc::new(Self { value, machine_id, name: name.to_owned(), fingerprint: fingerprint.to_owned(), port })
    }

    fn read(value: &Value, address_ok: AddressOk) -> Option<Self> {
        const KEYS: [&str; 7] = ["machineId", "name", "certFingerprint", "addresses", "port", "addedBy", "addedAtMs"];
        let name = value["name"].as_str().filter(|name| valid_name(name))?;
        let fingerprint = value["certFingerprint"].as_str().filter(|fingerprint| is_hex(fingerprint, 64))?;
        let port = port_of(&value["port"])?;
        let is_valid = exact_keys(value, &KEYS, &[])
            && value["machineId"] == machine_id_of(fingerprint)
            && valid_addresses(&value["addresses"], address_ok)
            && is_hex_value(&value["addedBy"], 16)
            && is_time(&value["addedAtMs"]);
        is_valid.then(|| Self {
            value: value.clone(),
            machine_id: machine_id_of(fingerprint).to_owned(),
            name: name.to_owned(),
            fingerprint: fingerprint.to_owned(),
            port,
        })
    }

    pub fn addresses(&self) -> &Value {
        &self.value["addresses"]
    }

    /// `{ ...member, addresses, port }`
    pub fn with_network(&self, addresses: Value, port: u16) -> Arc<Self> {
        let mut value = self.value.clone();
        value["addresses"] = addresses;
        value["port"] = port.into();
        Arc::new(Self {
            value,
            machine_id: self.machine_id.clone(),
            name: self.name.clone(),
            fingerprint: self.fingerprint.clone(),
            port,
        })
    }

    /// `JSON.stringify([addresses, port])`, the network of the saved entry.
    pub fn saved_network(&self) -> String {
        network_text(self.addresses(), self.port)
    }
}

pub fn network_text(addresses: &Value, port: u16) -> String {
    js::stringify(&(addresses, port))
}

/// The machine ID is the start of the fingerprint of the certificate.
pub fn machine_id_of(fingerprint: &str) -> &str {
    fingerprint.get(..16).unwrap_or(fingerprint)
}

/// A phone or a tombstone. Its ID can be another value than a text (see `is_hex_value`), and is compared as text.
type Entry = Arc<Value>;

fn removed_entry(value: &Value) -> bool {
    exact_keys(value, &["machineId", "certFingerprint", "removedBy", "removedAtMs"], &[])
        && is_hex_value(&value["machineId"], 16)
        && is_hex_value(&value["certFingerprint"], 64)
        && is_hex_value(&value["removedBy"], 16)
        && is_time(&value["removedAtMs"])
}

fn phone_entry(value: &Value) -> bool {
    exact_keys(value, &["deviceId", "name", "tokenHash", "addedBy", "addedAtMs"], &[])
        && is_hex_value(&value["deviceId"], 12)
        && value["name"].as_str().is_some_and(valid_phone_name)
        && is_hex_value(&value["tokenHash"], 64)
        && is_hex_value(&value["addedBy"], 16)
        && is_time(&value["addedAtMs"])
}

fn removed_phone_entry(value: &Value) -> bool {
    exact_keys(value, &["deviceId", "removedBy", "removedAtMs"], &[])
        && is_hex_value(&value["deviceId"], 12)
        && is_hex_value(&value["removedBy"], 16)
        && is_time(&value["removedAtMs"])
}

/// A paired phone, for the entry of a group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedPhone {
    pub id: String,
    pub name: String,
    pub token_hash: String,
}

pub fn phone_value(phone: &PairedPhone, added_by: &str, added_at_ms: i64) -> Entry {
    Arc::new(json!({ "deviceId": phone.id, "name": phone.name, "tokenHash": phone.token_hash, "addedBy": added_by,
        "addedAtMs": added_at_ms }))
}

/// The tombstone of a machine.
pub fn removed_value(machine_id: &str, fingerprint: &str, removed_by: &str, removed_at_ms: i64) -> Entry {
    Arc::new(json!({ "machineId": machine_id, "certFingerprint": fingerprint, "removedBy": removed_by,
        "removedAtMs": removed_at_ms }))
}

/// The tombstone of a phone.
pub fn removed_phone_value(device_id: &str, removed_by: &str, removed_at_ms: i64) -> Entry {
    Arc::new(json!({ "deviceId": device_id, "removedBy": removed_by, "removedAtMs": removed_at_ms }))
}

fn device_key(entry: &Entry) -> String {
    js::string_of(&entry["deviceId"]).into_owned()
}

fn removed_key(entry: &Entry) -> String {
    format!("{}:{}", js::string_of(&entry["machineId"]), js::string_of(&entry["certFingerprint"]))
}

fn is_unique<T, K: Eq + Hash>(list: &[T], key: impl Fn(&T) -> K) -> bool {
    let mut seen = HashSet::new();
    list.iter().all(|item| seen.insert(key(item)))
}

const LISTS: [&str; 4] = ["members", "removed", "phones", "removedPhones"];

/// This machine in the group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Own {
    pub machine_id: String,
    pub name: String,
}

/// `group.json`, or the group in a reply, which has no `self`.
#[derive(Clone, Debug)]
pub struct Group {
    /// The keys in the order of the file or the reply. `self` is one of them when `own` is there.
    order: Vec<&'static str>,
    pub group_id: String,
    pub own: Option<Own>,
    pub members: Vec<Arc<Member>>,
    pub removed: Vec<Entry>,
    pub phones: Vec<Entry>,
    pub removed_phones: Vec<Entry>,
    /// The name of this machine comes before its ID in `self`.
    has_name_first: bool,
}

impl Group {
    /// The group that the first invite makes.
    pub fn new(group_id: &str, own: Own, member: Arc<Member>, phones: Vec<Entry>) -> Self {
        Self {
            order: vec!["schema", "groupId", "self", "members", "removed", "phones", "removedPhones"],
            group_id: group_id.to_owned(),
            own: Some(own),
            members: vec![member],
            removed: Vec::new(),
            phones,
            removed_phones: Vec::new(),
            has_name_first: false,
        }
    }

    /// The strict check of a loaded group (with `self`) or a received one (without it): `validateGroup`.
    pub fn read(value: &Value, with_self: bool, address_ok: AddressOk) -> Option<Self> {
        let mut keys = vec!["schema", "groupId"];
        keys.extend(LISTS);
        if with_self {
            keys.push("self");
        }
        let group_id = value["groupId"].as_str().filter(|id| is_hex(id, 16))?.to_owned();
        if !exact_keys(value, &keys, &[]) || value["schema"] != 1 {
            return None;
        }
        let list = |name: &str, limit: usize| value[name].as_array().filter(|items| items.len() <= limit);
        let entries = |name: &str, limit: usize, check: fn(&Value) -> bool, key: fn(&Entry) -> String| {
            let items = list(name, limit)?;
            let mut entries: Vec<Entry> = Vec::with_capacity(items.len());
            for item in items {
                if !check(item) {
                    return None;
                }
                entries.push(Arc::new(item.clone()));
            }
            Some(entries).filter(|entries| is_unique(entries, key))
        };
        let items = list("members", MAX_MEMBERS)?;
        let mut members = Vec::with_capacity(items.len());
        for item in items {
            let member = Member::read(item, address_ok)?;
            members.push(Arc::new(member));
        }
        if !is_unique(&members, |member| member.machine_id.clone()) {
            return None;
        }
        let removed = entries("removed", MAX_TOMBSTONES, removed_entry, removed_key)?;
        let phones = entries("phones", MAX_PHONES, phone_entry, device_key)?;
        let removed_phones = entries("removedPhones", MAX_TOMBSTONES, removed_phone_entry, device_key)?;
        let place_in = |value: &Value, name: &str| value.as_object()?.keys().position(|key| key == name);
        keys.sort_by_key(|key| place_in(value, key));
        let mut group =
            Self { order: keys, group_id, own: None, members, removed, phones, removed_phones, has_name_first: false };
        let names: Vec<String> = group.active_members().map(|member| member.name.to_lowercase()).collect();
        if !is_unique(&names, String::clone) {
            return None;
        }
        if !with_self {
            return Some(group);
        }
        let own = &value["self"];
        let (machine_id, name) = (own["machineId"].as_str()?, own["name"].as_str()?);
        let is_member = group.members.iter().any(|member| member.machine_id == machine_id);
        if !exact_keys(own, &["machineId", "name"], &[]) || !valid_name(name) || !is_member {
            return None;
        }
        group.has_name_first = place_in(own, "name") == Some(0);
        group.own = Some(Own { machine_id: machine_id.to_owned(), name: name.to_owned() });
        Some(group)
    }

    /// The group passes the check of the file.
    pub fn is_valid(&self, address_ok: AddressOk) -> bool {
        Self::read(&self.to_json(), true, address_ok).is_some()
    }

    pub fn to_json(&self) -> Value {
        let entry = |key: &&'static str| {
            let value = match *key {
                "schema" => json!(1),
                "groupId" => json!(self.group_id),
                "members" => self.members.iter().map(|member| member.value.clone()).collect(),
                "removed" => json!(self.removed),
                "phones" => json!(self.phones),
                "removedPhones" => json!(self.removed_phones),
                _ => self.own_json(),
            };
            (*key, value)
        };
        self.order.iter().map(entry).collect()
    }

    /// `self`, or an empty object.
    pub fn own_json(&self) -> Value {
        match &self.own {
            Some(own) if self.has_name_first => json!({ "name": own.name, "machineId": own.machine_id }),
            Some(own) => json!({ "machineId": own.machine_id, "name": own.name }),
            None => json!({}),
        }
    }

    /// `{ ...group, self }` of a group of a reply.
    pub fn with_self(mut self, own: Own) -> Self {
        self.order.retain(|key| *key != "self");
        self.order.push("self");
        self.own = Some(own);
        self
    }

    /// The group for the other machines (`withoutSelf`).
    pub fn without_self(&self) -> Self {
        let order = self.order.iter().copied().filter(|key| *key != "self").collect();
        Self { order, own: None, ..self.clone() }
    }

    pub fn is_removed(&self, machine_id: &str, fingerprint: &str) -> bool {
        let is_own = |item: &Entry| item["machineId"] == machine_id && item["certFingerprint"] == fingerprint;
        self.removed.iter().any(is_own)
    }

    /// The members with no tombstone.
    pub fn active_members(&self) -> impl Iterator<Item = &Arc<Member>> {
        self.members.iter().filter(|member| !self.is_removed(&member.machine_id, &member.fingerprint))
    }

    /// The phones with no tombstone.
    pub fn active_phones(&self) -> impl Iterator<Item = &Entry> {
        self.phones.iter().filter(|phone| !self.removed_phones.iter().any(|item| device_key(item) == device_key(phone)))
    }

    pub fn has_phone(&self, device_id: &str) -> bool {
        self.phones.iter().any(|phone| phone["deviceId"] == device_id)
    }

    /// The union of both groups; a tombstone always wins and stays. A group with another ID changes nothing (`mergeGroup`).
    pub fn merge(&self, remote: &Self) -> Self {
        if remote.group_id != self.group_id {
            return self.clone();
        }
        let older_removed = older("removedAtMs", "removedBy");
        let older_added = older("addedAtMs", "addedBy");
        let removed = newest(union([&self.removed, &remote.removed], removed_key, &older_removed));
        let removed_phones = newest(union([&self.removed_phones, &remote.removed_phones], device_key, &older_removed));
        let members = union(
            [&self.members, &remote.members],
            |member| member.machine_id.clone(),
            |left, right| older_added(&left.value, &right.value),
        );
        let phones = union([&self.phones, &remote.phones], device_key, older_added);
        let mut merged = Self {
            order: vec!["schema", "groupId", "self", "members", "removed", "phones", "removedPhones"],
            group_id: self.group_id.clone(),
            own: self.own.clone(),
            members,
            removed,
            phones,
            removed_phones,
            has_name_first: self.has_name_first,
        };
        if merged.own.is_none() {
            merged.order.retain(|key| *key != "self");
        }
        merged.members = merged.active_members().take(MAX_MEMBERS).cloned().collect();
        merged.phones = merged.active_phones().take(MAX_PHONES).cloned().collect();
        merged
    }
}

/// The older entry wins: the smaller time, then the smaller author ID.
fn older(time_key: &'static str, by_key: &'static str) -> impl Fn(&Value, &Value) -> Ordering {
    let time = move |entry: &Value| entry[time_key].as_u64();
    move |left, right| {
        time(left).cmp(&time(right)).then_with(|| js::string_of(&left[by_key]).cmp(&js::string_of(&right[by_key])))
    }
}

/// Each entry one time, the older one of two with the same key, sorted by `order` and then by the key: all machines get the same list.
fn union<T>(
    lists: [&Vec<Arc<T>>; 2],
    key: impl Fn(&Arc<T>) -> String,
    order: impl Fn(&T, &T) -> Ordering,
) -> Vec<Arc<T>> {
    let mut kept: IndexMap<String, Arc<T>> = IndexMap::new();
    for item in lists.into_iter().flatten() {
        let current = kept.entry(key(item)).or_insert_with(|| item.clone());
        if order(item, current).is_lt() {
            *current = item.clone();
        }
    }
    kept.sort_by(|left_key, left, right_key, right| order(left, right).then_with(|| left_key.cmp(right_key)));
    kept.into_values().collect()
}

/// Full tombstone lists drop their oldest entries first.
fn newest(mut list: Vec<Entry>) -> Vec<Entry> {
    list.drain(..list.len().saturating_sub(MAX_TOMBSTONES));
    list
}

pub fn group_path(env: &Env, platform: Platform, home: &str) -> String {
    path::join(&[&config_dir(env, platform, home), "group.json"])
}

fn next_to(file: &str, name: &str) -> String {
    path::join(&[path::dirname(file), name])
}

/// The settings of this machine in the group, which do not go to the members: `{ schema: 1, boardSync, autoUpdate }`, next to `group.json`.
pub fn group_settings_path(file: &str) -> String {
    next_to(file, "group-settings.json")
}

/// The last known ASB version of each other member, so that an offline machine has a version after an engine restart.
pub fn member_versions_path(file: &str) -> String {
    next_to(file, "member-versions.json")
}

/// A loaded `group.json`, and a warning for the log, which is empty when there is none.
#[derive(Clone, Debug, Default)]
pub struct LoadedGroup {
    pub group: Option<Group>,
    pub warning: &'static str,
}

/// The same style as `phone.json`: an invalid file moves to `group.json.bad`.
pub fn load_group(file: &str, address_ok: AddressOk) -> io::Result<LoadedGroup> {
    let raw = match read_text(file) {
        Ok(raw) => raw,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(LoadedGroup::default()),
        Err(error) => return Err(error),
    };
    let value = js::parse(&raw).unwrap_or_default();
    let Some(group) = Group::read(&value, true, address_ok) else {
        let bad = format!("{file}.bad");
        uninterrupted(|| fs::rename(file, &bad)).with_paths("rename", file, &bad)?;
        return Ok(LoadedGroup { group: None, warning: "ASB moved an invalid group.json to group.json.bad." });
    };
    set_mode(file, 0o600)?;
    Ok(LoadedGroup { group: Some(group), warning: "" })
}

/// Writes `group.json` or one of the files next to it in one step, with mode 0600 in a 0700 folder.
pub fn save_group(file: &str, value: &Value) -> io::Result<()> {
    let temporary = format!("{file}.tmp");
    let text = js::stringify_pretty(value) + "\n";
    create_private_dir(path::dirname(file))?;
    remove_file(&temporary)?;
    let result = TemporaryFile::create(&temporary, 0o600, |handle| handle.write_all(text.as_bytes()))
        .and_then(|new| new.rename_to(file));
    // The `finally` of the baseline: an error of this step takes the place of the first one.
    remove_file(&temporary)?;
    result
}

/// `group-settings.json` with its values in their order. The settings route can add the one key `autoUpdate,boardSync` (a baseline bug that stays).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupSettings(IndexMap<String, bool>);

impl Default for GroupSettings {
    /// Board sync is on unless the settings file says `boardSync: false` (a new install and an older `group.json` have no file). The automatic update is
    /// off unless the file says `autoUpdate: true`.
    fn default() -> Self {
        Self::new(true, false)
    }
}

impl GroupSettings {
    pub fn new(board_sync: bool, auto_update: bool) -> Self {
        Self(IndexMap::from([("boardSync".into(), board_sync), ("autoUpdate".into(), auto_update)]))
    }

    /// `file` is the path of `group.json`.
    pub fn load(file: &str) -> Self {
        let text = read_text(group_settings_path(file)).unwrap_or_default();
        let value = js::parse(&text).unwrap_or_default();
        Self::new(value["boardSync"] != false, value["autoUpdate"] == true)
    }

    /// `{ ...settings, ...change }`
    pub fn with(mut self, change: impl IntoIterator<Item = (String, bool)>) -> Self {
        self.0.extend(change);
        self
    }

    pub fn board_sync(&self) -> bool {
        self.0.get("boardSync") == Some(&true)
    }

    pub fn auto_update(&self) -> bool {
        self.0.get("autoUpdate") == Some(&true)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, bool)> {
        self.0.iter().map(|(name, on)| (&**name, *on))
    }

    pub fn save(&self, file: &str) -> io::Result<()> {
        let entries = self.entries().map(|(name, on)| (name, json!(on)));
        save_group(&group_settings_path(file), &[("schema", json!(1))].into_iter().chain(entries).collect())
    }
}

/// The version of an ASB. Empty texts and 0 stand for an unknown one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AsbVersion {
    pub version: String,
    pub build: String,
    pub build_at_ms: i64,
}

impl AsbVersion {
    /// The version of a hello or of the saved versions; a bad value gives an empty one (`asbVersionOf`).
    pub fn of(value: &Value) -> Self {
        let text = |name: &str, is_good: fn(&str) -> bool| {
            value[name].as_str().filter(|text| is_good(text)).unwrap_or_default().to_owned()
        };
        let build_at_ms = Some(&value["asbBuildAtMs"]).filter(|time| is_time(time)).and_then(Value::as_i64);
        Self {
            version: text("asbVersion", is_version),
            build: text("asbBuild", |build| is_hex(build, 40)),
            build_at_ms: build_at_ms.unwrap_or_default(),
        }
    }

    pub fn fields(&self) -> Map<String, Value> {
        let fields = [
            ("asbVersion", json!(self.version)),
            ("asbBuild", json!(self.build)),
            ("asbBuildAtMs", json!(self.build_at_ms)),
        ];
        fields.map(|(name, value)| (name.to_owned(), value)).into_iter().collect()
    }
}

/// `^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$` with at most 40 characters
fn is_version(version: &str) -> bool {
    let (numbers, rest) = version.split_at(version.find(['-', '+']).unwrap_or(version.len()));
    let is_number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let is_rest = |char: char| char.is_ascii_alphanumeric() || matches!(char, '.' | '-');
    version.len() <= 40
        && numbers.split('.').count() == 3
        && numbers.split('.').all(is_number)
        && rest.len() != 1
        && rest.chars().skip(1).all(is_rest)
}

/// The versions of the members by machine ID, in the order of the file.
pub type MemberVersions = Vec<(String, AsbVersion)>;

/// `file` is the path of `group.json`.
pub fn load_member_versions(file: &str) -> MemberVersions {
    let text = read_text(member_versions_path(file)).unwrap_or_default();
    let value = js::parse(&text).unwrap_or_default();
    let Some(members) = value["members"].as_object() else { return Vec::new() };
    let members = members.iter().filter(|(id, _)| is_hex(id, 16));
    members.map(|(id, version)| (id.clone(), AsbVersion::of(version))).collect()
}

pub fn save_member_versions(file: &str, versions: &MemberVersions) -> io::Result<()> {
    let members: Map<String, Value> =
        versions.iter().map(|(id, version)| (id.clone(), version.fields().into())).collect();
    save_group(&member_versions_path(file), &json!({ "schema": 1, "members": members }))
}

/// The open invite of this machine: one at a time, only in memory.
#[derive(Clone, Debug)]
pub struct Invite {
    pub code: String,
    pub expires_at_ms: i64,
    failures: u32,
}

impl Invite {
    pub fn new(now_ms: i64) -> Self {
        let mut bytes = [0; 20];
        getrandom::fill(&mut bytes).expect("the system has a random source");
        Self { code: BASE64_URL_SAFE_NO_PAD.encode(bytes), expires_at_ms: now_ms + INVITE_MS, failures: 0 }
    }

    /// `true` for the code of an invite that is still good. A wrong code counts, and 8 wrong codes void the invite (`checkInvite`).
    pub fn check(&mut self, code: &str, now_ms: i64) -> bool {
        if now_ms >= self.expires_at_ms || self.failures >= MAX_INVITE_FAILURES {
            return false;
        }
        let differences = self.code.bytes().zip(code.bytes()).fold(0, |bits, (own, given)| bits | (own ^ given));
        // The time does not depend on the place of the first wrong character.
        let is_good = self.code.len() == code.len() && std::hint::black_box(differences) == 0;
        self.failures += u32::from(!is_good);
        is_good
    }
}

/// What a join link says.
#[derive(Clone, Debug, PartialEq)]
pub struct JoinLink {
    pub group_id: String,
    /// The list of `{ kind, address }`.
    pub addresses: Value,
    pub port: u16,
    pub fingerprint: String,
    pub code: String,
    /// The name of the machine that invites.
    pub name: String,
}

/// The address list of a join link and a hello query: `kind:address` items with a comma between them.
pub fn join_addresses(addresses: &Value) -> String {
    let item = |item: &Value| format!("{}:{}", js::string_of(&item["kind"]), js::string_of(&item["address"]));
    addresses.as_array().into_iter().flatten().map(item).collect::<Vec<_>>().join(",")
}

/// Splits at `,`, then at the first `:`.
pub fn split_addresses(addresses: &str) -> Value {
    let item = |item: &str| {
        let (kind, address) = item.split_once(':').unwrap_or_else(|| {
            // `slice(0, -1)` and `slice(0)` of an item with no colon.
            (item.char_indices().next_back().map_or("", |(last, _)| &item[..last]), item)
        });
        json!({ "kind": kind, "address": address })
    };
    addresses.split(',').map(item).collect()
}

/// `^[1-9][0-9]{3,4}$` and the port of a listener.
pub fn port_of_text(port: &str) -> Option<u16> {
    let is_port =
        matches!(port.len(), 4 | 5) && !port.starts_with('0') && port.bytes().all(|byte| byte.is_ascii_digit());
    port.parse().ok().filter(|port| is_port && *port >= 1024)
}

impl JoinLink {
    /// `buildJoinLink`
    pub fn build(&self) -> String {
        let Self { group_id, addresses, port, fingerprint, code, name } = self;
        let [group_id, addresses, fingerprint, code, name] =
            [group_id, &join_addresses(addresses), fingerprint, code, name].map(|value| encode_component(value));
        format!("{LINK_START}v=1&g={group_id}&a={addresses}&p={port}&f={fingerprint}&c={code}&n={name}")
    }

    /// `parseJoinLink`
    pub fn parse(link: &str, address_ok: AddressOk) -> Option<Self> {
        let rest = link.strip_prefix(LINK_START).filter(|_| js::utf16_len(link) <= MAX_LINK_UNITS)?;
        let mut values: IndexMap<&str, String> = IndexMap::new();
        for part in rest.split('&') {
            let mut parts = part.split('=');
            let (key, value) = (parts.next()?, parts.next()?);
            if parts.next().is_some() || values.contains_key(key) {
                return None;
            }
            let value = decode_component(value)?;
            // Baseline bug kept: an assignment to this key of an object makes no own key.
            if key != "__proto__" {
                values.insert(key, value);
            }
        }
        const KEYS: [&str; 7] = ["v", "g", "a", "p", "f", "c", "n"];
        if values.len() != KEYS.len() {
            return None;
        }
        let [version, group_id, addresses, port, fingerprint, code, name] = KEYS.map(|key| values.swap_remove(key));
        let is_code_byte = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
        let link = Self {
            group_id: group_id.filter(|id| is_hex(id, 16) && version.as_deref() == Some("1"))?,
            addresses: split_addresses(&addresses?),
            port: port_of_text(&port?)?,
            fingerprint: fingerprint.filter(|fingerprint| is_hex(fingerprint, 64))?,
            code: code.filter(|code| code.len() == 27 && code.bytes().all(is_code_byte))?,
            name: name.filter(|name| valid_name(name))?,
        };
        valid_addresses(&link.addresses, address_ok).then_some(link)
    }
}
