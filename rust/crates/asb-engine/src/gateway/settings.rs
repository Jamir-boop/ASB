//! The files of the phone access: `phone.json`, `phone-message.json`, and `phone-devices.json`.

use std::cell::Cell;
use std::io::{self, Write as _};
use std::rc::Rc;

use asb_core::js;
use asb_core::limits::is_connector_device;
use asb_core::local_http::exact_keys;
use asb_core::path;
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::config_dir;
use asb_core::runtime_text::remove_file;
use asb_core::safe_file::{TemporaryFile, create_private_dir};
use serde_json::{Value, json};

pub const DEFAULT_PHONE_PORT: u16 = 4630;
pub(super) const MAX_DEVICES: usize = 8;
const MAX_ADDRESSES: usize = 8;
pub(super) const MAX_NAME_POINTS: usize = 64;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub fn phone_settings_path(env: &Env, platform: Platform, home: &str) -> String {
    path::join(&[&config_dir(env, platform, home), "phone.json"])
}

pub fn phone_tls_dir(env: &Env, platform: Platform, home: &str) -> String {
    path::join(&[path::dirname(&phone_settings_path(env, platform, home)), "phone-tls"])
}

/// `Number.isSafeInteger(value) && value >= 0`
fn time_of(value: &Value) -> Option<i64> {
    value.as_i64().filter(|time| (0..=MAX_SAFE_INTEGER).contains(time))
}

/// `validPort`: the port of a listener.
pub fn port_of(value: &Value) -> Option<u16> {
    time_of(value).and_then(|port| u16::try_from(port).ok()).filter(|port| *port >= 1024)
}

pub(super) fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn hex_of(value: &Value, length: usize) -> Option<String> {
    value.as_str().filter(|text| is_hex(text, length)).map(str::to_owned)
}

/// `validDeviceId`
pub(super) fn is_device_id(id: &str) -> bool {
    is_hex(id, 12)
}

/// `validAddresses`: at most 8 texts, each one time.
pub(super) fn addresses_of(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array().filter(|items| items.len() <= MAX_ADDRESSES)?;
    let addresses: Vec<String> = items.iter().map(|item| item.as_str().map(str::to_owned)).collect::<Option<_>>()?;
    let is_double = addresses.iter().enumerate().any(|(index, address)| addresses[..index].contains(address));
    (!is_double).then_some(addresses)
}

/// A paired phone. The value keeps its identity: a request that has it can see that a revoke removed it.
#[derive(Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub token_sha256: String,
    pub created_at_ms: i64,
    pub last_seen_at_ms: Cell<i64>,
    /// The order of its keys in the file.
    keys: [&'static str; 5],
}

const DEVICE_KEYS: [&str; 5] = ["id", "name", "tokenSha256", "createdAtMs", "lastSeenAtMs"];

impl Device {
    pub(super) fn new(id: String, name: String, token_sha256: String, created_at_ms: i64) -> Self {
        Self { id, name, token_sha256, created_at_ms, last_seen_at_ms: Cell::new(0), keys: DEVICE_KEYS }
    }

    fn read(value: &Value) -> Option<Self> {
        if !exact_keys(value, &DEVICE_KEYS, &[]) {
            return None;
        }
        let name = value["name"].as_str()?;
        if !(1..=MAX_NAME_POINTS).contains(&name.chars().count()) || name.contains(char::is_control) {
            return None;
        }
        Some(Self {
            id: hex_of(&value["id"], 12)?,
            name: name.to_owned(),
            token_sha256: hex_of(&value["tokenSha256"], 64)?,
            created_at_ms: time_of(&value["createdAtMs"])?,
            last_seen_at_ms: time_of(&value["lastSeenAtMs"])?.into(),
            keys: key_order(value, DEVICE_KEYS),
        })
    }

    fn to_json(&self) -> Value {
        let field = |key| match key {
            "id" => json!(self.id),
            "name" => json!(self.name),
            "tokenSha256" => json!(self.token_sha256),
            "createdAtMs" => json!(self.created_at_ms),
            _ => json!(self.last_seen_at_ms.get()),
        };
        self.keys.into_iter().map(|key| (key, field(key))).collect()
    }
}

/// `names` in the order that the object has. The caller checked that it has all of them.
fn key_order<const N: usize>(value: &Value, mut names: [&'static str; N]) -> [&'static str; N] {
    names.sort_by_key(|name| value.as_object().and_then(|entries| entries.keys().position(|key| key == name)));
    names
}

const SETTINGS_KEYS: [&str; 5] = ["schema", "enabled", "bindAddresses", "port", "devices"];

/// `phone.json`
#[derive(Clone, Debug)]
pub(super) struct Settings {
    pub enabled: bool,
    pub bind_addresses: Vec<String>,
    pub port: u16,
    pub devices: Vec<Rc<Device>>,
    pub send_text: bool,
    pub answer: bool,
    pub approve: bool,
    /// The order of its keys in the file.
    pub keys: [&'static str; 5],
}

impl Default for Settings {
    /// Phone access defaults to text, answers, and approvals on once enabled.
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addresses: Vec::new(),
            port: DEFAULT_PHONE_PORT,
            devices: Vec::new(),
            send_text: true,
            answer: true,
            approve: true,
            keys: SETTINGS_KEYS,
        }
    }
}

impl Settings {
    /// The settings of a file, or `None` when the file is not valid.
    pub fn read(text: &str) -> Option<Self> {
        const SWITCHES: [&str; 3] = ["sendText", "answer", "approve"];
        let value = js::parse(text).ok()?;
        // `sendText`, `answer`, and `approve` are saved only when they are true, so an older ASB keeps reading a file saved with the switches off.
        let switches = SWITCHES.map(|name| value.get(name));
        let (bind_addresses, keys) = if value["schema"] == 1 {
            const OLD_KEYS: [&str; 5] = ["schema", "enabled", "bindAddress", "port", "devices"];
            // Schema 1 had one address; the next save writes schema 2.
            let address = value["bindAddress"].as_str().filter(|_| exact_keys(&value, &OLD_KEYS, &[]))?;
            let old = key_order(&value, OLD_KEYS);
            let mut keys = SETTINGS_KEYS;
            for (place, key) in old.into_iter().filter(|key| *key != "bindAddress").chain(["bindAddresses"]).enumerate()
            {
                keys[place] = key;
            }
            (Some(address.to_owned()).filter(|address| !address.is_empty()).into_iter().collect(), keys)
        } else {
            let is_valid = exact_keys(&value, &SETTINGS_KEYS, &SWITCHES)
                && switches.iter().flatten().all(|switch| switch.is_boolean())
                && value["schema"] == 2;
            (addresses_of(&value["bindAddresses"]).filter(|_| is_valid)?, key_order(&value, SETTINGS_KEYS))
        };
        let devices = value["devices"].as_array().filter(|devices| devices.len() <= MAX_DEVICES)?;
        let devices: Vec<Device> = devices.iter().map(Device::read).collect::<Option<_>>()?;
        let is_double = devices.iter().enumerate().any(|(index, device)| {
            devices[..index].iter().any(|other| other.id == device.id || other.token_sha256 == device.token_sha256)
        });
        if is_double {
            return None;
        }
        let [send_text, answer, approve] = switches.map(|switch| switch.is_none_or(|switch| *switch != false));
        Some(Self {
            enabled: value["enabled"].as_bool()?,
            bind_addresses,
            port: port_of(&value["port"])?,
            devices: devices.into_iter().map(Rc::new).collect(),
            send_text,
            answer,
            approve,
            keys,
        })
    }

    pub fn to_text(&self) -> String {
        let fields = self.keys.map(|key| {
            let value = match key {
                "schema" => json!(2),
                "enabled" => json!(self.enabled),
                "bindAddresses" => json!(self.bind_addresses),
                "port" => json!(self.port),
                _ => self.devices.iter().map(|device| device.to_json()).collect(),
            };
            (key, value)
        });
        let switches = [("sendText", self.send_text), ("answer", self.answer), ("approve", self.approve)];
        file_text(&fields.into_iter().chain(switches.map(|(key, on)| (key, on.into()))).collect())
    }

    pub fn device(&self, id: &str) -> Option<&Rc<Device>> {
        self.devices.iter().find(|device| device.id == id)
    }
}

fn file_text(value: &Value) -> String {
    js::stringify_pretty(value) + "\n"
}

/// What a phone may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Right {
    Answer,
    Approve,
    Message,
}

impl Right {
    pub(super) fn denial(self) -> &'static str {
        match self {
            Self::Answer => "This phone may not answer questions.",
            Self::Approve => "This phone may not approve requests.",
            Self::Message => "This phone may not send messages.",
        }
    }
}

const RIGHT_KEYS: [&str; 3] = ["answer", "approve", "message"];

/// The rights of one phone, in the order that the file or the request has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rights {
    pub answer: bool,
    pub approve: bool,
    pub message: bool,
    keys: [&'static str; 3],
}

impl Default for Rights {
    fn default() -> Self {
        Self { answer: true, approve: true, message: true, keys: RIGHT_KEYS }
    }
}

impl Rights {
    /// `validPermissions`
    pub(super) fn read(value: &Value) -> Option<Self> {
        let [answer, approve, message] = RIGHT_KEYS.map(|name| value[name].as_bool());
        let rights = Self { answer: answer?, approve: approve?, message: message?, keys: key_order(value, RIGHT_KEYS) };
        exact_keys(value, &RIGHT_KEYS, &[]).then_some(rights)
    }

    pub(super) fn has(&self, right: Right) -> bool {
        match right {
            Right::Answer => self.answer,
            // An approval is an answer too.
            Right::Approve => self.approve && self.answer,
            Right::Message => self.message,
        }
    }

    pub(super) fn entries(&self) -> [(&'static str, Value); 3] {
        self.keys.map(|key| {
            let on = match key {
                "answer" => self.answer,
                "approve" => self.approve,
                _ => self.message,
            };
            (key, on.into())
        })
    }
}

/// `phone-devices.json`: only the phones whose rights the owner changed.
#[derive(Clone, Debug, Default)]
pub(super) struct Permissions(Vec<(String, Rights)>);

impl Permissions {
    /// `None` keeps the old value: a file with one bad entry does not count. The entries of other phones go.
    pub fn read(text: &str, settings: &Settings) -> Option<Self> {
        let value = js::parse(text).ok()?;
        if !exact_keys(&value, &["schema", "devices"], &[]) || value["schema"] != 1 {
            return None;
        }
        let entries = value["devices"].as_object()?.iter().map(|(id, rights)| {
            is_device_id(id).then_some(())?;
            Some((id.clone(), Rights::read(rights)?))
        });
        let mut entries: Vec<_> = entries.collect::<Option<_>>()?;
        entries.retain(|(id, _)| settings.device(id).is_some());
        Some(Self(entries))
    }

    pub fn to_text(&self) -> String {
        let devices = self.0.iter().map(|(id, rights)| (id.as_str(), Value::from_iter(rights.entries())));
        file_text(&json!({ "schema": 1, "devices": devices.collect::<Value>() }))
    }

    pub fn has(&self, id: &str) -> bool {
        self.0.iter().any(|(own, _)| own == id)
    }

    pub fn with(&self, id: &str, rights: Rights) -> Self {
        let mut next = self.clone();
        match next.0.iter_mut().find(|(own, _)| own == id) {
            Some((_, old)) => *old = rights,
            None => next.0.push((id.to_owned(), rights)),
        }
        next
    }

    pub fn without(&self, id: &str) -> Self {
        Self(self.0.iter().filter(|(own, _)| own != id).cloned().collect())
    }

    /// The rights of a phone. A connector device (an AI account) always may send messages; "Send messages from phones" still gates them all.
    pub fn of(&self, id: &str, settings: &Settings) -> Rights {
        let rights = self.0.iter().find(|(own, _)| own == id).map_or_else(Rights::default, |(_, rights)| *rights);
        let is_connector = settings.device(id).is_some_and(|device| is_connector_device(&device.name));
        Rights { message: rights.message || is_connector, ..rights }
    }
}

/// The message switch defaults to on once phone access is enabled; `{ schema: 1, message: false }` turns it off explicitly.
pub(super) fn message_switch(text: Option<&str>) -> bool {
    let value = text.and_then(|text| js::parse(text).ok()).unwrap_or_default();
    value != json!({ "schema": 1, "message": false })
}

pub(super) fn message_switch_text(on: bool) -> String {
    file_text(&json!({ "schema": 1, "message": on }))
}

/// `writePrivateJson`: mode 0600 in a 0700 folder, in one step.
pub(super) fn write_private(file: &str, text: &str) -> io::Result<()> {
    let temporary = format!("{file}.tmp");
    create_private_dir(path::dirname(file))?;
    remove_file(&temporary)?;
    let result = TemporaryFile::create(&temporary, 0o600, |handle| handle.write_all(text.as_bytes()))
        .and_then(|new| new.rename_to(file));
    // The `finally` of the baseline: an error of this step takes the place of the first one.
    remove_file(&temporary)?;
    result
}
