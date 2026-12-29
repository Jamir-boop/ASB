//! `group.json` and its rules: the members, the phones, the tombstones, the merge of two groups, the invites, and the join links (the half of
//! `src/machine-group.mjs` that needs no engine). `names` has the names of the machines.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::hash::Hash;
use std::io::{self, ErrorKind, Write as _};
use std::net::Ipv4Addr;
use std::sync::Arc;

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use indexmap::IndexMap;

use crate::js::{self, Lossless, NoPrimitive, Units};
use crate::names::{valid_name, valid_phone_name};
use crate::path;
use crate::platform::{Env, Platform};
use crate::platform_paths::config_dir;
use crate::row::v8_sort::sorted_order;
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
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The rule for the kind and the address of a member; tests take 127.0.0.1 too.
pub type AddressOk = fn(&str, &str) -> bool;

/// A peer address: a private IPv4 address, or a Tailscale address for the `tailscale` kind (the gateway rules).
pub fn valid_peer_address(kind: &str, address: &str) -> bool {
    address.parse().is_ok_and(|address: Ipv4Addr| match kind {
        "tailscale" => matches!(address.octets(), [100, 64..=127, ..]),
        _ => address.is_private(),
    })
}

/// `fields(value, names)`: an object with exactly these keys. The baseline compares the joined names, so `{"":1}` has no keys, and one key can have a
/// comma in place of two.
pub fn has_fields(value: &Lossless, names: &[&str]) -> bool {
    let Lossless::Object(entries) = value else { return false };
    let mut keys: Vec<String> = entries.keys().map(Units::to_string_lossy).collect();
    let mut names = names.to_vec();
    keys.sort_unstable();
    names.sort_unstable();
    keys.join(",") == names.join(",")
}

/// A JSON object with its keys in this order.
pub fn object<'a>(entries: impl IntoIterator<Item = (&'a str, Lossless)>) -> Lossless {
    Lossless::Object(entries.into_iter().map(|(key, value)| (Units::from(key), value)).collect())
}

pub fn text(text: &str) -> Lossless {
    Lossless::String(text.into())
}

fn number(value: i64) -> Lossless {
    Lossless::Number(value as f64)
}

/// The text of a value that is a text.
pub fn text_of(value: Option<&Lossless>) -> Option<String> {
    if let Some(Lossless::String(text)) = value { Some(text.to_string_lossy()) } else { None }
}

/// `validPort`
pub fn port_of(value: Option<&Lossless>) -> Option<u16> {
    match value {
        Some(Lossless::Number(port)) if port.fract() == 0.0 && (1024.0..=65535.0).contains(port) => Some(*port as u16),
        _ => None,
    }
}

fn is_time(value: Option<&Lossless>) -> bool {
    let is_time = |time: &f64| time.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(time);
    matches!(value, Some(Lossless::Number(time)) if is_time(time))
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The test of a regular expression takes the text of any value, so a number of 16 digits or a list with one good text is an ID too.
fn is_hex_value(value: Option<&Lossless>, length: usize) -> Result<bool, NoPrimitive> {
    match value {
        Some(value) => Ok(is_hex(&js::try_string_of(&value.to_value())?, length)),
        None => Ok(false),
    }
}

/// 1 to 8 different addresses (`validAddresses`).
pub fn valid_addresses(value: Option<&Lossless>, address_ok: AddressOk) -> bool {
    let Some(Lossless::Array(items)) = value else { return false };
    let address_of = |item: &Lossless| {
        let kind = text_of(item.get("kind")).filter(|kind| KINDS.contains(&&**kind))?;
        let address = text_of(item.get("address"))?;
        (has_fields(item, &["kind", "address"]) && address_ok(&kind, &address)).then_some(address)
    };
    let mut seen = HashSet::new();
    (1..=MAX_ADDRESSES).contains(&items.len())
        && items.iter().all(|item| address_of(item).is_some_and(|address| seen.insert(address)))
}

/// A machine of the group.
#[derive(Debug)]
pub struct Member {
    /// The entry of the file, with the order of its keys.
    value: Lossless,
    pub machine_id: String,
    pub name: String,
    pub fingerprint: String,
    pub port: u16,
}

impl Member {
    pub fn new(
        fingerprint: &str,
        name: &str,
        addresses: Lossless,
        port: u16,
        added_by: &str,
        added_at_ms: i64,
    ) -> Arc<Self> {
        let machine_id = machine_id_of(fingerprint).to_owned();
        let value = object([
            ("machineId", text(&machine_id)),
            ("name", text(name)),
            ("certFingerprint", text(fingerprint)),
            ("addresses", addresses),
            ("port", number(port.into())),
            ("addedBy", text(added_by)),
            ("addedAtMs", number(added_at_ms)),
        ]);
        Arc::new(Self { value, machine_id, name: name.to_owned(), fingerprint: fingerprint.to_owned(), port })
    }

    fn read(value: &Lossless, address_ok: AddressOk) -> Result<Option<Self>, NoPrimitive> {
        const KEYS: [&str; 7] = ["machineId", "name", "certFingerprint", "addresses", "port", "addedBy", "addedAtMs"];
        let (id, fingerprint) = (value.get("machineId"), value.get("certFingerprint"));
        if !has_fields(value, &KEYS) || !is_hex_value(id, 16)? {
            return Ok(None);
        }
        let Some(name) = text_of(value.get("name")).filter(|name| valid_name(name)) else { return Ok(None) };
        if !is_hex_value(fingerprint, 64)? {
            return Ok(None);
        }
        // A list that has the text of an ID is not equal to the start of the fingerprint.
        let (Some(machine_id), Some(fingerprint)) = (text_of(id), text_of(fingerprint)) else { return Ok(None) };
        let port = port_of(value.get("port")).filter(|_| {
            machine_id == machine_id_of(&fingerprint) && valid_addresses(value.get("addresses"), address_ok)
        });
        let Some(port) = port else { return Ok(None) };
        let is_valid = is_hex_value(value.get("addedBy"), 16)? && is_time(value.get("addedAtMs"));
        Ok(is_valid.then(|| Self { value: value.clone(), machine_id, name, fingerprint, port }))
    }

    pub fn addresses(&self) -> &Lossless {
        self.value.get("addresses").unwrap_or(&Lossless::Null)
    }

    /// `{ ...member, addresses, port }`
    pub fn with_network(&self, addresses: Lossless, port: u16) -> Arc<Self> {
        let mut value = self.value.clone();
        if let Lossless::Object(fields) = &mut value {
            fields.insert("addresses".into(), addresses);
            fields.insert("port".into(), number(port.into()));
        }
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

pub fn network_text(addresses: &Lossless, port: u16) -> String {
    js::stringify_lossless(&Lossless::Array(vec![addresses.clone(), number(port.into())]))
}

/// The machine ID is the start of the fingerprint of the certificate.
pub fn machine_id_of(fingerprint: &str) -> &str {
    fingerprint.get(..16).unwrap_or(fingerprint)
}

/// An entry with an ID that can have a gap in its type (see `is_hex_value`): a phone or a tombstone. The baseline compares a list by its identity,
/// which is here the one of the entry.
type Entry = Arc<Lossless>;

fn removed_entry(value: &Lossless) -> Result<bool, NoPrimitive> {
    Ok(has_fields(value, &["machineId", "certFingerprint", "removedBy", "removedAtMs"])
        && is_hex_value(value.get("machineId"), 16)?
        && is_hex_value(value.get("certFingerprint"), 64)?
        && is_hex_value(value.get("removedBy"), 16)?
        && is_time(value.get("removedAtMs")))
}

fn phone_entry(value: &Lossless) -> Result<bool, NoPrimitive> {
    Ok(has_fields(value, &["deviceId", "name", "tokenHash", "addedBy", "addedAtMs"])
        && is_hex_value(value.get("deviceId"), 12)?
        && text_of(value.get("name")).is_some_and(|name| valid_phone_name(&name))
        && is_hex_value(value.get("tokenHash"), 64)?
        && is_hex_value(value.get("addedBy"), 16)?
        && is_time(value.get("addedAtMs")))
}

fn removed_phone_entry(value: &Lossless) -> Result<bool, NoPrimitive> {
    Ok(has_fields(value, &["deviceId", "removedBy", "removedAtMs"])
        && is_hex_value(value.get("deviceId"), 12)?
        && is_hex_value(value.get("removedBy"), 16)?
        && is_time(value.get("removedAtMs")))
}

/// A paired phone, for the entry of a group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedPhone {
    pub id: String,
    pub name: Units,
    pub token_hash: String,
}

pub fn phone_value(phone: &PairedPhone, added_by: &str, added_at_ms: i64) -> Entry {
    Arc::new(object([
        ("deviceId", text(&phone.id)),
        ("name", phone.name.clone().into()),
        ("tokenHash", text(&phone.token_hash)),
        ("addedBy", text(added_by)),
        ("addedAtMs", number(added_at_ms)),
    ]))
}

/// The tombstone of a machine.
pub fn removed_value(machine_id: &str, fingerprint: &str, removed_by: &str, removed_at_ms: i64) -> Entry {
    Arc::new(object([
        ("machineId", text(machine_id)),
        ("certFingerprint", text(fingerprint)),
        ("removedBy", text(removed_by)),
        ("removedAtMs", number(removed_at_ms)),
    ]))
}

/// The tombstone of a phone.
pub fn removed_phone_value(device_id: &str, removed_by: &str, removed_at_ms: i64) -> Entry {
    Arc::new(object([
        ("deviceId", text(device_id)),
        ("removedBy", text(removed_by)),
        ("removedAtMs", number(removed_at_ms)),
    ]))
}

/// `entry[name] === text`
pub fn is_text(entry: &Lossless, name: &str, text: &str) -> bool {
    matches!(entry.get(name), Some(Lossless::String(own)) if *own == Units::from(text))
}

/// The key of a `Map` or a `Set`.
#[derive(PartialEq, Eq, Hash)]
enum Key {
    Text(String),
    Number(u64),
    Identity(*const Lossless),
}

fn device_key(entry: &Entry) -> Key {
    match entry.get("deviceId") {
        Some(Lossless::String(id)) => Key::Text(id.to_string_lossy()),
        Some(Lossless::Number(id)) => Key::Number(id.to_bits()),
        _ => Key::Identity(Arc::as_ptr(entry)),
    }
}

fn js_text(value: Option<&Lossless>) -> String {
    js::string_of(&value.map(Lossless::to_value).unwrap_or_default()).into_owned()
}

fn removed_id(entry: &Entry) -> String {
    format!("{}:{}", js_text(entry.get("machineId")), js_text(entry.get("certFingerprint")))
}

fn removed_key(entry: &Entry) -> Key {
    Key::Text(removed_id(entry))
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

    /// The strict check of a loaded group (with `self`) or a received one (without it): `validateGroup`. The error is the one that the baseline throws
    /// for an ID that is an object with its own `toString`.
    pub fn read(value: &Lossless, with_self: bool, address_ok: AddressOk) -> Result<Option<Self>, NoPrimitive> {
        let mut keys = vec!["schema", "groupId"];
        keys.extend(LISTS);
        if with_self {
            keys.push("self");
        }
        let group_id = text_of(value.get("groupId")).filter(|id| is_hex(id, 16));
        let is_group = has_fields(value, &keys) && value.get("schema") == Some(&Lossless::Number(1.0));
        let Some(group_id) = group_id.filter(|_| is_group) else { return Ok(None) };
        let list = |name: &str, limit: usize| match value.get(name) {
            Some(Lossless::Array(items)) if items.len() <= limit => Some(items),
            _ => None,
        };
        let entries =
            |name: &str, limit: usize, check: fn(&Lossless) -> Result<bool, NoPrimitive>, key: fn(&Entry) -> Key| {
                let Some(items) = list(name, limit) else { return Ok(None) };
                let mut entries: Vec<Entry> = Vec::with_capacity(items.len());
                for item in items {
                    if !check(item)? {
                        return Ok(None);
                    }
                    entries.push(Arc::new(item.clone()));
                }
                Ok(Some(entries).filter(|entries| is_unique(entries, key)))
            };
        let Some(items) = list("members", MAX_MEMBERS) else { return Ok(None) };
        let mut members = Vec::with_capacity(items.len());
        for item in items {
            let Some(member) = Member::read(item, address_ok)? else { return Ok(None) };
            members.push(Arc::new(member));
        }
        if !is_unique(&members, |member| member.machine_id.clone()) {
            return Ok(None);
        }
        let Some(removed) = entries("removed", MAX_TOMBSTONES, removed_entry, removed_key)? else { return Ok(None) };
        let Some(phones) = entries("phones", MAX_PHONES, phone_entry, device_key)? else { return Ok(None) };
        let removed_phones = entries("removedPhones", MAX_TOMBSTONES, removed_phone_entry, device_key)?;
        let Some(removed_phones) = removed_phones else { return Ok(None) };
        if let Lossless::Object(fields) = value {
            keys.sort_by_key(|key| fields.get_index_of(&Units::from(*key)));
        }
        let mut group =
            Self { order: keys, group_id, own: None, members, removed, phones, removed_phones, has_name_first: false };
        let names: Vec<String> = group.active_members().map(|member| member.name.to_lowercase()).collect();
        if !is_unique(&names, String::clone) {
            return Ok(None);
        }
        if !with_self {
            return Ok(Some(group));
        }
        let Some(own) = value.get("self").filter(|own| has_fields(own, &["machineId", "name"])) else {
            return Ok(None);
        };
        if !is_hex_value(own.get("machineId"), 16)? {
            return Ok(None);
        }
        let (machine_id, name) = (text_of(own.get("machineId")), text_of(own.get("name")));
        let own_member = |id: &String| group.members.iter().any(|member| member.machine_id == *id);
        let own = name.filter(|name| valid_name(name)).zip(machine_id.filter(own_member));
        let Some((name, machine_id)) = own else { return Ok(None) };
        if let Some(Lossless::Object(fields)) = value.get("self") {
            group.has_name_first = fields.get_index_of(&Units::from("name")) == Some(0);
        }
        group.own = Some(Own { machine_id, name });
        Ok(Some(group))
    }

    /// The group passes the check of the file.
    pub fn is_valid(&self, address_ok: AddressOk) -> Result<bool, NoPrimitive> {
        Self::read(&self.to_json(), true, address_ok).map(|group| group.is_some())
    }

    pub fn to_json(&self) -> Lossless {
        let list = |entries: &[Entry]| Lossless::Array(entries.iter().map(|entry| (**entry).clone()).collect());
        let entry = |key: &&'static str| {
            let value = match *key {
                "schema" => number(1),
                "groupId" => text(&self.group_id),
                "members" => Lossless::Array(self.members.iter().map(|member| member.value.clone()).collect()),
                "removed" => list(&self.removed),
                "phones" => list(&self.phones),
                "removedPhones" => list(&self.removed_phones),
                _ => object(self.own_fields()),
            };
            (*key, value)
        };
        object(self.order.iter().map(entry))
    }

    /// The keys of `self`, or none.
    pub fn own_fields(&self) -> Vec<(&'static str, Lossless)> {
        let Some(own) = &self.own else { return Vec::new() };
        let mut fields = vec![("machineId", text(&own.machine_id)), ("name", text(&own.name))];
        if self.has_name_first {
            fields.reverse();
        }
        fields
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
        let is_own =
            |item: &Entry| is_text(item, "machineId", machine_id) && is_text(item, "certFingerprint", fingerprint);
        self.removed.iter().any(is_own)
    }

    /// The members with no tombstone.
    pub fn active_members(&self) -> impl Iterator<Item = &Arc<Member>> {
        self.members.iter().filter(|member| !self.is_removed(&member.machine_id, &member.fingerprint))
    }

    /// The phones with no tombstone.
    pub fn active_phones(&self) -> impl Iterator<Item = &Entry> {
        self.phones.iter().filter(|phone| !self.removed_phones.iter().any(|item| is_same_device(item, phone)))
    }

    pub fn has_phone(&self, device_id: &str) -> bool {
        self.phones.iter().any(|phone| is_text(phone, "deviceId", device_id))
    }

    /// The union of both groups; a tombstone always wins and stays. A group with another ID changes nothing (`mergeGroup`).
    pub fn merge(&self, remote: &Self) -> Self {
        if remote.group_id != self.group_id {
            return self.clone();
        }
        let older_removed = older("removedAtMs", "removedBy");
        let older_added = older("addedAtMs", "addedBy");
        let device = |entry: &Entry| entry.get("deviceId").cloned().unwrap_or(Lossless::Null);
        let removed = newest(union(
            [&self.removed, &remote.removed],
            removed_key,
            |entry| text(&removed_id(entry)),
            &older_removed,
        ));
        let removed_phones =
            newest(union([&self.removed_phones, &remote.removed_phones], device_key, device, &older_removed));
        let members = union(
            [&self.members, &remote.members],
            |member| Key::Text(member.machine_id.clone()),
            |member| text(&member.machine_id),
            |left, right| older_added(&left.value, &right.value),
        );
        let phones = union([&self.phones, &remote.phones], device_key, device, |left, right| older_added(left, right));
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

/// `left.deviceId === right.deviceId`
fn is_same_device(left: &Entry, right: &Entry) -> bool {
    let id = |entry: &Entry| match entry.get("deviceId") {
        Some(id @ (Lossless::String(_) | Lossless::Number(_))) => Some(id.clone()),
        _ => None,
    };
    id(left).is_some_and(|left| id(right) == Some(left))
}

/// `left < right` of JavaScript: two texts by their units, a number with the number of the other side, and a list by its text.
fn is_less(left: &Lossless, right: &Lossless) -> bool {
    let (left, right) = (left.to_value(), right.to_value());
    if left.is_number() || right.is_number() {
        let number = |value| js::parse_number(&js::string_of(value));
        return number(&left) < number(&right);
    }
    js::utf16_compare(&js::string_of(&left), &js::string_of(&right)).is_lt()
}

/// The older entry wins: the smaller time, then the smaller author ID.
fn older(time_key: &'static str, by_key: &'static str) -> impl Fn(&Lossless, &Lossless) -> Ordering {
    let time = move |entry: &Lossless| match entry.get(time_key) {
        Some(Lossless::Number(time)) => *time,
        _ => 0.0,
    };
    let author = move |entry: &Lossless| entry.get(by_key).cloned().unwrap_or(Lossless::Null);
    move |left, right| {
        let by_time = time(left).partial_cmp(&time(right)).unwrap_or(Ordering::Equal);
        by_time.then_with(|| {
            let (left, right) = (author(left), author(right));
            if is_less(&left, &right) {
                Ordering::Less
            } else if is_less(&right, &left) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
    }
}

/// Each entry one time, the older one of two with the same key, sorted by `order` and then by the key.
fn union<T>(
    lists: [&Vec<Arc<T>>; 2],
    key: impl Fn(&Arc<T>) -> Key,
    sort_key: impl Fn(&Arc<T>) -> Lossless,
    order: impl Fn(&T, &T) -> Ordering,
) -> Vec<Arc<T>> {
    let mut kept: IndexMap<Key, Arc<T>> = IndexMap::new();
    for item in lists.into_iter().flatten() {
        let current = kept.entry(key(item)).or_insert_with(|| item.clone());
        if order(item, current).is_lt() {
            *current = item.clone();
        }
    }
    let items: Vec<(Lossless, Arc<T>)> = kept.into_values().map(|item| (sort_key(&item), item)).collect();
    let is_before = |left: usize, right: usize| {
        let ((left_key, left), (right_key, right)) = (&items[left], &items[right]);
        order(left, right)
            .then_with(|| if is_less(left_key, right_key) { Ordering::Less } else { Ordering::Greater })
            .is_lt()
    };
    // IDs of mixed types have no total order, and the sort of std can panic then.
    sorted_order(items.len(), &is_before).into_iter().map(|index| items[index].1.clone()).collect()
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
    let value = js::parse_lossless(&raw).unwrap_or(Lossless::Null);
    let Some(group) = Group::read(&value, true, address_ok).map_err(io::Error::other)? else {
        let bad = format!("{file}.bad");
        uninterrupted(|| fs::rename(file, &bad)).with_paths("rename", file, &bad)?;
        return Ok(LoadedGroup { group: None, warning: "ASB moved an invalid group.json to group.json.bad." });
    };
    set_mode(file, 0o600)?;
    Ok(LoadedGroup { group: Some(group), warning: "" })
}

/// Writes `group.json` or one of the files next to it in one step, with mode 0600 in a 0700 folder.
pub fn save_group(file: &str, value: &Lossless) -> io::Result<()> {
    let temporary = format!("{file}.tmp");
    let text = js::stringify_pretty_lossless(value) + "\n";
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
        let value = js::parse_lossless(&text).unwrap_or(Lossless::Null);
        Self::new(
            value.get("boardSync") != Some(&Lossless::Bool(false)),
            value.get("autoUpdate") == Some(&Lossless::Bool(true)),
        )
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

    pub fn entries(&self) -> impl Iterator<Item = (&str, Lossless)> {
        self.0.iter().map(|(name, on)| (&**name, Lossless::Bool(*on)))
    }

    pub fn save(&self, file: &str) -> io::Result<()> {
        save_group(&group_settings_path(file), &object([("schema", number(1))].into_iter().chain(self.entries())))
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
    pub fn of(value: Option<&Lossless>) -> Self {
        let field = |name: &str| value.and_then(|value| value.get(name));
        let build_at_ms = field("asbBuildAtMs").filter(|time| is_time(Some(time)));
        Self {
            version: text_of(field("asbVersion")).filter(|version| is_version(version)).unwrap_or_default(),
            build: text_of(field("asbBuild")).filter(|build| is_hex(build, 40)).unwrap_or_default(),
            build_at_ms: if let Some(Lossless::Number(time)) = build_at_ms { *time as i64 } else { 0 },
        }
    }

    pub fn fields(&self) -> [(&'static str, Lossless); 3] {
        [
            ("asbVersion", text(&self.version)),
            ("asbBuild", text(&self.build)),
            ("asbBuildAtMs", number(self.build_at_ms)),
        ]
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
    let value = js::parse_lossless(&text).unwrap_or(Lossless::Null);
    let Some(Lossless::Object(members)) = value.get("members") else { return Vec::new() };
    let entries = members.iter().map(|(id, version)| (id.to_string_lossy(), AsbVersion::of(Some(version))));
    entries.filter(|(id, _)| is_hex(id, 16)).collect()
}

pub fn save_member_versions(file: &str, versions: &MemberVersions) -> io::Result<()> {
    let members = object(versions.iter().map(|(id, version)| (&**id, object(version.fields()))));
    save_group(&member_versions_path(file), &object([("schema", number(1)), ("members", members)]))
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
    pub addresses: Lossless,
    pub port: u16,
    pub fingerprint: String,
    pub code: String,
    /// The name of the machine that invites.
    pub name: String,
}

/// The address list of a join link and a hello query: `kind:address` items with a comma between them.
pub fn join_addresses(addresses: &Lossless) -> String {
    let Lossless::Array(items) = addresses else { return String::new() };
    let item = |item: &Lossless| format!("{}:{}", js_text(item.get("kind")), js_text(item.get("address")));
    items.iter().map(item).collect::<Vec<_>>().join(",")
}

/// Splits at `,`, then at the first `:`.
pub fn split_addresses(addresses: &str) -> Lossless {
    let item = |item: &str| {
        let (kind, address) = item.split_once(':').unwrap_or_else(|| {
            // `slice(0, -1)` and `slice(0)` of an item with no colon.
            (item.char_indices().next_back().map_or("", |(last, _)| &item[..last]), item)
        });
        object([("kind", text(kind)), ("address", text(address))])
    };
    Lossless::Array(addresses.split(',').map(item).collect())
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
        valid_addresses(Some(&link.addresses), address_ok).then_some(link)
    }
}
