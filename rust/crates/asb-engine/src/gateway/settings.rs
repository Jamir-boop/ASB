//! The files of the phone access: `phone.json`, `phone-message.json`, and `phone-devices.json`.

use std::cell::Cell;
use std::io::{self, Write as _};
use std::rc::Rc;

use asb_core::js::{self, Lossless, Units};
use asb_core::limits::is_connector_device;
use asb_core::path;
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::config_dir;
use asb_core::runtime_text::remove_file;
use asb_core::safe_file::{TemporaryFile, create_private_dir};

pub const DEFAULT_PHONE_PORT: u16 = 4630;
pub(super) const MAX_DEVICES: usize = 8;
const MAX_ADDRESSES: usize = 8;
pub(super) const MAX_NAME_POINTS: usize = 64;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub fn phone_settings_path(env: &Env, platform: Platform, home: &str) -> String {
    path::join(&[&config_dir(env, platform, home), "phone.json"])
}

pub fn phone_tls_dir(env: &Env, platform: Platform, home: &str) -> String {
    path::join(&[path::dirname(&phone_settings_path(env, platform, home)), "phone-tls"])
}

/// `fields(value, names)`: an object with exactly these keys. The baseline compares the joined names, so `{"":1}` has no keys, and one key can have a
/// comma in place of two.
pub(super) fn has_fields(value: &Lossless, names: &[&str]) -> bool {
    let Lossless::Object(entries) = value else { return false };
    let mut keys: Vec<String> = entries.keys().map(Units::to_string_lossy).collect();
    let mut names = names.to_vec();
    keys.sort_unstable();
    names.sort_unstable();
    keys.join(",") == names.join(",")
}

pub(super) fn object<'a>(entries: impl IntoIterator<Item = (&'a str, Lossless)>) -> Lossless {
    Lossless::Object(entries.into_iter().map(|(key, value)| (Units::from(key), value)).collect())
}

pub(super) fn text_of(value: Option<&Lossless>) -> Option<&Units> {
    match value {
        Some(Lossless::String(text)) => Some(text),
        _ => None,
    }
}

pub(super) fn bool_of(value: Option<&Lossless>) -> Option<bool> {
    match value {
        Some(Lossless::Bool(value)) => Some(*value),
        _ => None,
    }
}

/// `Number.isSafeInteger(value) && value >= 0`
fn time_of(value: Option<&Lossless>) -> Option<i64> {
    match value {
        Some(Lossless::Number(value)) if value.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(value) => {
            Some(*value as i64)
        }
        _ => None,
    }
}

/// `validPort`: the port of a listener.
pub fn port_of(value: Option<&Lossless>) -> Option<u16> {
    time_of(value).and_then(|port| u16::try_from(port).ok()).filter(|port| *port >= 1024)
}

pub(super) fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn hex_of(value: Option<&Lossless>, length: usize) -> Option<String> {
    text_of(value).map(Units::to_string_lossy).filter(|text| is_hex(text, length))
}

/// `validDeviceId`
pub(super) fn is_device_id(id: &str) -> bool {
    is_hex(id, 12)
}

/// `validAddresses`: at most 8 texts, each one time.
pub(super) fn addresses_of(value: Option<&Lossless>) -> Option<Vec<Units>> {
    let Some(Lossless::Array(items)) = value else { return None };
    if items.len() > MAX_ADDRESSES {
        return None;
    }
    let addresses: Vec<Units> = items.iter().map(|item| text_of(Some(item)).cloned()).collect::<Option<_>>()?;
    let is_double = addresses.iter().enumerate().any(|(index, address)| addresses[..index].contains(address));
    (!is_double).then_some(addresses)
}

/// A paired phone. The value keeps its identity: a request that has it can see that a revoke removed it.
#[derive(Debug)]
pub struct Device {
    pub id: String,
    pub name: Units,
    pub token_sha256: String,
    pub created_at_ms: i64,
    pub last_seen_at_ms: Cell<i64>,
    /// The order of its keys in the file.
    keys: [&'static str; 5],
}

const DEVICE_KEYS: [&str; 5] = ["id", "name", "tokenSha256", "createdAtMs", "lastSeenAtMs"];

impl Device {
    pub(super) fn new(id: String, name: Units, token_sha256: String, created_at_ms: i64) -> Self {
        Self { id, name, token_sha256, created_at_ms, last_seen_at_ms: Cell::new(0), keys: DEVICE_KEYS }
    }

    fn read(value: &Lossless) -> Option<Self> {
        if !has_fields(value, &DEVICE_KEYS) {
            return None;
        }
        let name = text_of(value.get("name"))?;
        // A lone surrogate is one character here, as in `Array.from`.
        let shown = name.to_string_lossy();
        if !(1..=MAX_NAME_POINTS).contains(&shown.chars().count()) || shown.contains(char::is_control) {
            return None;
        }
        Some(Self {
            id: hex_of(value.get("id"), 12)?,
            name: name.clone(),
            token_sha256: hex_of(value.get("tokenSha256"), 64)?,
            created_at_ms: time_of(value.get("createdAtMs"))?,
            last_seen_at_ms: time_of(value.get("lastSeenAtMs"))?.into(),
            keys: key_order(value, DEVICE_KEYS),
        })
    }

    fn to_json(&self) -> Lossless {
        object(self.keys.map(|key| {
            let value = match key {
                "id" => Units::from(&*self.id).into(),
                "name" => self.name.clone().into(),
                "tokenSha256" => Units::from(&*self.token_sha256).into(),
                "createdAtMs" => Lossless::Number(self.created_at_ms as f64),
                _ => Lossless::Number(self.last_seen_at_ms.get() as f64),
            };
            (key, value)
        }))
    }
}

/// `names` in the order that the object has. The caller checked that it has all of them.
fn key_order<const N: usize>(value: &Lossless, mut names: [&'static str; N]) -> [&'static str; N] {
    if let Lossless::Object(entries) = value {
        names.sort_by_key(|name| entries.get_index_of(&Units::from(*name)));
    }
    names
}

const SETTINGS_KEYS: [&str; 5] = ["schema", "enabled", "bindAddresses", "port", "devices"];

/// `phone.json`
#[derive(Clone, Debug)]
pub(super) struct Settings {
    pub enabled: bool,
    pub bind_addresses: Vec<Units>,
    pub port: u16,
    pub devices: Vec<Rc<Device>>,
    pub send_text: bool,
    pub answer: bool,
    pub approve: bool,
    /// The order of its keys in the file.
    pub keys: [&'static str; 5],
}

impl Default for Settings {
    /// New installs allow answers and approvals after message text is enabled. Existing files with these fields absent keep them off.
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addresses: Vec::new(),
            port: DEFAULT_PHONE_PORT,
            devices: Vec::new(),
            send_text: false,
            answer: true,
            approve: true,
            keys: SETTINGS_KEYS,
        }
    }
}

impl Settings {
    /// The settings of a file, or `None` when the file is not valid.
    pub fn read(text: &str) -> Option<Self> {
        let value = js::parse_lossless(text).ok()?;
        // `sendText`, `answer`, and `approve` are saved only when they are true, so an older ASB keeps reading a file saved with the switches off.
        let switches = ["sendText", "answer", "approve"].map(|name| value.get(name));
        let is_first_schema = value.get("schema") == Some(&Lossless::Number(1.0));
        let (bind_addresses, keys) = if is_first_schema {
            const OLD_KEYS: [&str; 5] = ["schema", "enabled", "bindAddress", "port", "devices"];
            // Schema 1 had one address; the next save writes schema 2.
            let address = text_of(value.get("bindAddress")).filter(|_| has_fields(&value, &OLD_KEYS))?;
            let old = key_order(&value, OLD_KEYS);
            let mut keys = SETTINGS_KEYS;
            for (place, key) in old.into_iter().filter(|key| *key != "bindAddress").chain(["bindAddresses"]).enumerate()
            {
                keys[place] = key;
            }
            (Some(address.clone()).filter(|address| !address.is_empty()).into_iter().collect(), keys)
        } else {
            let mut names = SETTINGS_KEYS.to_vec();
            names.extend(
                ["sendText", "answer", "approve"].iter().zip(switches).filter_map(|(name, own)| own.and(Some(name))),
            );
            let is_valid = has_fields(&value, &names)
                && switches.iter().flatten().all(|switch| matches!(switch, Lossless::Bool(_)))
                && value.get("schema") == Some(&Lossless::Number(2.0));
            (addresses_of(value.get("bindAddresses")).filter(|_| is_valid)?, key_order(&value, SETTINGS_KEYS))
        };
        let Some(Lossless::Array(devices)) = value.get("devices") else { return None };
        if devices.len() > MAX_DEVICES {
            return None;
        }
        let devices: Vec<Device> = devices.iter().map(Device::read).collect::<Option<_>>()?;
        let is_double = devices.iter().enumerate().any(|(index, device)| {
            devices[..index].iter().any(|other| other.id == device.id || other.token_sha256 == device.token_sha256)
        });
        if is_double {
            return None;
        }
        let [send_text, answer, approve] = switches.map(|switch| bool_of(switch) == Some(true));
        Some(Self {
            enabled: bool_of(value.get("enabled"))?,
            bind_addresses,
            port: port_of(value.get("port"))?,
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
                "schema" => Lossless::Number(2.0),
                "enabled" => Lossless::Bool(self.enabled),
                "bindAddresses" => address_list(&self.bind_addresses),
                "port" => Lossless::Number(self.port.into()),
                _ => Lossless::Array(self.devices.iter().map(|device| device.to_json()).collect()),
            };
            (key, value)
        });
        let switches = [("sendText", self.send_text), ("answer", self.answer), ("approve", self.approve)];
        let switches = switches.into_iter().filter(|(_, on)| *on).map(|(name, on)| (name, Lossless::Bool(on)));
        file_text(&object(fields.into_iter().chain(switches)))
    }

    pub fn device(&self, id: &str) -> Option<&Rc<Device>> {
        self.devices.iter().find(|device| device.id == id)
    }
}

pub(super) fn address_list(addresses: &[Units]) -> Lossless {
    Lossless::Array(addresses.iter().cloned().map(Lossless::from).collect())
}

fn file_text(value: &Lossless) -> String {
    js::stringify_pretty_lossless(value) + "\n"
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
    pub(super) fn read(value: &Lossless) -> Option<Self> {
        if !has_fields(value, &RIGHT_KEYS) {
            return None;
        }
        let [answer, approve, message] = RIGHT_KEYS.map(|name| bool_of(value.get(name)));
        Some(Self { answer: answer?, approve: approve?, message: message?, keys: key_order(value, RIGHT_KEYS) })
    }

    pub(super) fn has(&self, right: Right) -> bool {
        match right {
            Right::Answer => self.answer,
            // An approval is an answer too.
            Right::Approve => self.approve && self.answer,
            Right::Message => self.message,
        }
    }

    pub(super) fn entries(&self) -> [(&'static str, Lossless); 3] {
        self.keys.map(|key| {
            let on = match key {
                "answer" => self.answer,
                "approve" => self.approve,
                _ => self.message,
            };
            (key, Lossless::Bool(on))
        })
    }
}

/// `phone-devices.json`: only the phones whose rights the owner changed.
#[derive(Clone, Debug, Default)]
pub(super) struct Permissions(Vec<(String, Rights)>);

impl Permissions {
    /// `None` keeps the old value: a file with one bad entry does not count. The entries of other phones go.
    pub fn read(text: &str, settings: &Settings) -> Option<Self> {
        let value = js::parse_lossless(text).ok()?;
        if !has_fields(&value, &["schema", "devices"]) || value.get("schema") != Some(&Lossless::Number(1.0)) {
            return None;
        }
        let Some(Lossless::Object(devices)) = value.get("devices") else { return None };
        let entries = devices.iter().map(|(id, rights)| {
            let id = id.to_string_lossy();
            is_device_id(&id).then_some(())?;
            Some((id, Rights::read(rights)?))
        });
        let mut entries: Vec<_> = entries.collect::<Option<_>>()?;
        entries.retain(|(id, _)| settings.device(id).is_some());
        Some(Self(entries))
    }

    pub fn to_text(&self) -> String {
        let devices = self.0.iter().map(|(id, rights)| (id.as_str(), object(rights.entries())));
        file_text(&object([("schema", Lossless::Number(1.0)), ("devices", object(devices))]))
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
        let is_connector =
            settings.device(id).is_some_and(|device| is_connector_device(&device.name.to_string_lossy()));
        Rights { message: rights.message || is_connector, ..rights }
    }
}

/// The message switch has its own file: on only for `{ schema: 1, message: true }`. A missing, unreadable, or invalid file is off, and it is moved
/// nowhere (there is no .bad rule).
pub(super) fn message_switch(text: Option<&str>) -> bool {
    text.and_then(|text| js::parse_lossless(text).ok()).is_some_and(|value| {
        has_fields(&value, &["schema", "message"])
            && value.get("schema") == Some(&Lossless::Number(1.0))
            && value.get("message") == Some(&Lossless::Bool(true))
    })
}

pub(super) fn message_switch_text() -> String {
    file_text(&object([("schema", Lossless::Number(1.0)), ("message", Lossless::Bool(true))]))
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
