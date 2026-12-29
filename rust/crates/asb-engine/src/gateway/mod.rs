//! The phone gateway: the TLS listeners for the phones and for the machines of the group, the paired phones, and the switches of the phone access.
//!
//! The state is on the thread of the `LocalSet`; the files and the programs are on blocking threads. One queue holds all changes.

use std::cell::{Ref, RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::path;
use asb_core::phone_files::{
    FILES_PROXY_TIMEOUT_MS, PhoneFiles, PhoneFilesOptions, SWEEP_INTERVAL_MS, UPLOAD_TIMEOUT_MS,
};
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::state_dir;
use asb_core::process::{error_code, run_command};
use asb_core::runtime_text::{SystemCall as _, read_text, remove_file, uninterrupted};
use asb_core::safe_file::set_mode;
use asb_core::uri::encode_component;
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use serde_json::json;
use tokio::sync::{Mutex, oneshot};
use tokio::task::{AbortHandle, spawn_blocking, spawn_local};

use crate::HttpError;
use crate::http::{Server, ServerSettings};
use crate::tasks::blocking;
use crate::usage::{Clock, LocalFuture};

mod addresses;
mod asn1;
mod identity;
mod peer;
mod pem;
mod proxy;
mod routes;
mod settings;
mod upload;

pub use addresses::*;
pub use identity::{
    Credentials, ReferenceScopes, RunProgram, WINDOWS_CERTIFICATE_SCRIPT, reader_positions_key, tls_files,
};
pub use peer::{ChatRequest, GroupEngine, GroupPhone, OptionalRoute, PeerReply, PeerRoutes, TextReply};
pub use routes::{BadQueryName, OpenRoutes, PhoneRoute, chat_query, is_valid_answer, phone_route, thread_query};
pub use settings::{DEFAULT_PHONE_PORT, Device, Right, Rights, phone_settings_path, phone_tls_dir, port_of};
pub use upload::{UploadedFile, read_file_body};

use identity::CertificateStore;
use routes::Caller;
use settings::{
    MAX_DEVICES, Permissions, Settings, address_list, addresses_of, bool_of, has_fields, is_device_id, message_switch,
    message_switch_text, object, write_private,
};

pub const PHONE_API_VERSION: i64 = 1;
/// The JSON body of the phone and member routes must be complete within this time. The listener's own request timeout is longer, because a file
/// upload gets 60 s.
const JSON_BODY_LIMIT: Duration = Duration::from_secs(15);
const PROXY_LIMIT: Duration = Duration::from_secs(30);
const ADDRESS_CHECK_PERIOD: Duration = Duration::from_secs(30);
const PAIRING_MS: i64 = 600_000;
const SEEN_SAVE_MS: i64 = 600_000;
const FAILURE_WINDOW_MS: i64 = 60_000;
const MAX_FAILURES: usize = 20;
const MAX_FAILING_ADDRESSES: usize = 256;
const NOT_PAIRED: &str = "This phone is not paired with ASB.";
const CANNOT_SAVE: &str = "ASB cannot save phone settings.";

/// The callbacks of the engine. The gateway calls the ones of the switches at each save or at each change, and in its queue.
pub trait PhoneEvents {
    /// After the queue step: it can call `Gateway::devices`.
    fn phone_paired(&self, _device: Rc<Device>) -> LocalFuture<()> {
        Box::pin(async {})
    }

    /// After the queue step, also for an ID that no phone has.
    fn phone_revoked(&self, _id: String) -> LocalFuture<()> {
        Box::pin(async {})
    }

    fn send_text(&self, _is_on: bool) {}
    fn answer(&self, _is_on: bool) {}
    fn approve(&self, _is_on: bool) {}
    fn message(&self, _is_on: bool) {}
}

/// Hears nothing.
struct NoEvents;

impl PhoneEvents for NoEvents {}

/// What gives the addresses that a phone can reach.
pub type ListAddresses = Box<dyn Fn() -> std::io::Result<Vec<PhoneAddress>>>;

/// The settings of a gateway. `new` has the values of the engine; tests change single members.
pub struct GatewayOptions {
    /// The port of the loopback server.
    pub local_port: u16,
    pub asb_version: String,
    pub settings_path: String,
    pub tls_dir: String,
    /// `None`: `<state dir>/phone-files`, or a folder next to another `settings_path`, so that a test never uses the real one.
    pub files_dir: Option<String>,
    pub now: Clock,
    pub openssl: String,
    pub host_name: String,
    pub list_addresses: ListAddresses,
    pub peer: Option<Rc<dyn PeerRoutes>>,
    pub events: Rc<dyn PhoneEvents>,
    pub json_body_limit: Duration,
    pub upload_limit: Duration,
    /// The longest time with no byte to and from the loopback server, and the one for a file.
    pub proxy_limit: Duration,
    pub file_proxy_limit: Duration,
    pub server: ServerSettings,
    pub platform: Platform,
    pub env: Env,
    pub home: String,
    pub run: Arc<RunProgram>,
}

impl GatewayOptions {
    /// `home` is `env.HOME || os.homedir()`.
    pub fn new(local_port: u16, asb_version: &str, host_name: &str, env: Env, home: &str) -> Self {
        let platform = Platform::CURRENT;
        Self {
            local_port,
            asb_version: asb_version.to_owned(),
            settings_path: phone_settings_path(&env, platform, home),
            tls_dir: phone_tls_dir(&env, platform, home),
            files_dir: None,
            now: Arc::new(js::now_ms),
            openssl: "openssl".into(),
            host_name: host_name.to_owned(),
            list_addresses: Box::new(list_phone_addresses),
            peer: None,
            events: Rc::new(NoEvents),
            json_body_limit: JSON_BODY_LIMIT,
            upload_limit: Duration::from_millis(UPLOAD_TIMEOUT_MS.unsigned_abs()),
            proxy_limit: PROXY_LIMIT,
            file_proxy_limit: Duration::from_millis(FILES_PROXY_TIMEOUT_MS.unsigned_abs()),
            server: ServerSettings::GATEWAY,
            platform,
            env,
            home: home.to_owned(),
            run: Arc::new(run_command),
        }
    }

    fn phone_files_dir(&self) -> String {
        if let Some(dir) = self.files_dir.as_ref().filter(|dir| !dir.is_empty()) {
            return dir.clone();
        }
        let folder = if self.settings_path == phone_settings_path(&self.env, self.platform, &self.home) {
            state_dir(&self.env, self.platform, &self.home)
        } else {
            path::dirname(&self.settings_path).to_owned()
        };
        path::join(&[&folder, "phone-files"])
    }
}

/// A paired phone with its rights, as the settings window shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneDevice {
    pub id: String,
    pub name: Units,
    pub created_at_ms: i64,
    pub last_seen_at_ms: i64,
    pub rights: Rights,
}

/// An address with a listener.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listening {
    pub kind: AddressKind,
    pub address: String,
}

impl Listening {
    fn to_json(&self) -> serde_json::Value {
        json!({ "kind": self.kind.name(), "address": self.address })
    }
}

/// `status()`: a copy with no code, token, or hash.
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneStatus {
    pub enabled: bool,
    pub bind_addresses: Vec<Units>,
    pub port: u16,
    pub send_text: bool,
    pub answer: bool,
    pub approve: bool,
    pub message: bool,
    pub addresses: Vec<PhoneAddress>,
    pub listening: Vec<Listening>,
    pub running: bool,
    pub error: String,
    pub warning: String,
    pub fingerprint: String,
    pub devices: Vec<PhoneDevice>,
    pub pairing_expires_at_ms: i64,
}

impl PhoneStatus {
    /// The reply of the loopback routes.
    pub fn to_json(&self) -> Lossless {
        let text = |text: &str| Lossless::from(Units::from(text));
        let addresses = self.addresses.iter().map(|PhoneAddress { address, interface, kind }| {
            json!({ "address": address, "interface": interface, "kind": kind.name() }).into()
        });
        let devices = self.devices.iter().map(|device| {
            let own = [
                ("id", text(&device.id)),
                ("name", device.name.clone().into()),
                ("createdAtMs", Lossless::Number(device.created_at_ms as f64)),
                ("lastSeenAtMs", Lossless::Number(device.last_seen_at_ms as f64)),
            ];
            object(own.into_iter().chain(device.rights.entries()))
        });
        object([
            ("enabled", Lossless::Bool(self.enabled)),
            ("bindAddresses", address_list(&self.bind_addresses)),
            ("port", Lossless::Number(self.port.into())),
            ("sendText", Lossless::Bool(self.send_text)),
            ("answer", Lossless::Bool(self.answer)),
            ("approve", Lossless::Bool(self.approve)),
            ("message", Lossless::Bool(self.message)),
            ("addresses", Lossless::Array(addresses.collect())),
            ("listening", Lossless::Array(self.listening.iter().map(|item| item.to_json().into()).collect())),
            ("running", Lossless::Bool(self.running)),
            ("error", text(&self.error)),
            ("warning", text(&self.warning)),
            ("fingerprint", text(&self.fingerprint)),
            ("devices", Lossless::Array(devices.collect())),
            ("pairing", json!({ "expiresAtMs": self.pairing_expires_at_ms }).into()),
        ])
    }
}

/// The link of the pairing code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingLink {
    pub uri: String,
    pub expires_at_ms: i64,
}

struct Pairing {
    code: String,
    expires_at_ms: i64,
    failures: u32,
}

struct Listener {
    server: Server,
    address: String,
    kind: AddressKind,
}

/// The failed requests of one address in the last minute.
struct Failures {
    address: String,
    times: Vec<i64>,
    blocked_until: i64,
}

/// `setInterval`: it ends when the value goes away.
struct Interval(AbortHandle);

impl Interval {
    fn new(period: Duration, run: impl Fn() + 'static) -> Self {
        let task = spawn_local(async move {
            loop {
                tokio::time::sleep(period).await;
                run();
            }
        });
        Self(task.abort_handle())
    }
}

impl Drop for Interval {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Default)]
struct State {
    settings: Settings,
    permissions: Permissions,
    /// The message switch of its own file.
    message_on: bool,
    is_loaded: bool,
    /// A last-seen time is not saved yet.
    is_dirty: bool,
    listeners: Vec<Listener>,
    /// Goes up at each change of the listeners. A request of an old listener ends when it sees a new number.
    generation: u64,
    fingerprint: String,
    error: String,
    warning: String,
    pairing: Option<Pairing>,
    /// The selected addresses that were on this PC at the last start.
    bound: Vec<Units>,
    address_check: Option<Interval>,
    file_sweep: Option<Interval>,
    seen_saved_at: HashMap<String, i64>,
    older_chat_reads: HashMap<String, Vec<i64>>,
    /// In the order in which they came.
    failures: Vec<Failures>,
    /// The devices with a file upload that runs, so a second request gets a 409 before its body.
    uploading: HashSet<String>,
    /// The saved answer and approve switches as the events last got them.
    answer_told: bool,
    approve_told: bool,
}

struct Inner {
    options: GatewayOptions,
    certificates: Arc<CertificateStore>,
    files: PhoneFiles,
    queue: Rc<Mutex<()>>,
    state: RefCell<State>,
}

/// The gateway. A copy is the same gateway. It needs a `LocalSet`.
#[derive(Clone)]
pub struct Gateway(Rc<Inner>);

fn invalid(message: &str) -> HttpError {
    HttpError::new(400, message)
}

/// An error with no status of its own: the caller shows a fixed text for it.
fn internal(error: impl std::fmt::Display) -> HttpError {
    HttpError::new(500, error.to_string())
}

async fn write_file(file: String, text: String) -> Result<(), HttpError> {
    let result = blocking(move || write_private(&file, &text)).await.map_err(internal);
    // 1.26.0 writes in seven steps, and other work goes on between them. So a reply that is ready goes out before a new setting closes the listener.
    for _ in 0..7 {
        tokio::task::yield_now().await;
    }
    result
}

impl Gateway {
    pub fn new(options: GatewayOptions) -> Result<Self, HttpError> {
        if options.local_port == 0 {
            return Err(invalid("Invalid ASB port."));
        }
        let (now, run) = (options.now.clone(), options.run.clone());
        let files = PhoneFiles::new(PhoneFilesOptions {
            now: Box::new(move || now()),
            platform: options.platform,
            env: options.env.clone(),
            run: Box::new(move |program, args, run_options| run(program, args, run_options)),
            ..PhoneFilesOptions::new(options.phone_files_dir())
        });
        let certificates = CertificateStore {
            dir: options.tls_dir.clone(),
            platform: options.platform,
            openssl: options.openssl.clone(),
            env: options.env.clone(),
            run: options.run.clone(),
        };
        Ok(Self(Rc::new(Inner {
            options,
            certificates: Arc::new(certificates),
            files: files.map_err(internal)?,
            queue: Rc::default(),
            state: RefCell::default(),
        })))
    }

    fn options(&self) -> &GatewayOptions {
        &self.0.options
    }

    fn peer(&self) -> Option<&Rc<dyn PeerRoutes>> {
        self.options().peer.as_ref()
    }

    fn state(&self) -> Ref<'_, State> {
        self.0.state.borrow()
    }

    fn state_mut(&self) -> RefMut<'_, State> {
        self.0.state.borrow_mut()
    }

    fn now(&self) -> i64 {
        (self.options().now)()
    }

    /// `serialize(action)`: runs the step after all steps before it, also when the caller goes away. An error of one step does not stop the next.
    fn queued<F>(&self, step: F) -> impl Future<Output = F::Output> + use<F>
    where
        F: Future<Output: 'static> + 'static,
    {
        let queue = self.0.queue.clone();
        let (sender, receiver) = oneshot::channel();
        let task = spawn_local(async move {
            let _turn = queue.lock().await;
            // Before the end of the turn: as in Node.js, the caller goes on before the next step, which can close the listener of its reply.
            let _ = sender.send(step.await);
        });
        async {
            match receiver.await {
                Ok(result) => result,
                Err(_) => std::panic::resume_unwind(task.await.expect_err("a step with no result").into_panic()),
            }
        }
    }

    fn file_next_to_settings(&self, name: &str) -> String {
        path::join(&[path::dirname(&self.options().settings_path), name])
    }

    fn message_path(&self) -> String {
        self.file_next_to_settings("phone-message.json")
    }

    fn devices_path(&self) -> String {
        self.file_next_to_settings("phone-devices.json")
    }

    async fn load_message(&self) {
        let file = self.message_path();
        let text = blocking(move || read_text(file).ok()).await;
        self.state_mut().message_on = message_switch(text.as_deref());
    }

    async fn load_permissions(&self) {
        let file = self.devices_path();
        let Some(text) = blocking(move || read_text(file).ok()).await else { return };
        let mut state = self.state_mut();
        if let Some(permissions) = Permissions::read(&text, &state.settings) {
            state.permissions = permissions;
        }
    }

    /// Loads the files one time. After an error the next call tries again.
    async fn load(&self) -> Result<(), HttpError> {
        if self.state().is_loaded {
            return Ok(());
        }
        let file = self.options().settings_path.clone();
        let path = file.clone();
        let text = match blocking(move || read_text(path)).await {
            Ok(text) => text,
            Err(error) if error_code(&error) == "ENOENT" => {
                self.state_mut().is_loaded = true;
                self.load_message().await;
                return Ok(());
            }
            Err(error) => return Err(internal(error)),
        };
        if let Some(settings) = Settings::read(&text) {
            blocking(move || set_mode(file, 0o600)).await.map_err(internal)?;
            let mut state = self.state_mut();
            state.seen_saved_at =
                settings.devices.iter().map(|device| (device.id.clone(), device.last_seen_at_ms.get())).collect();
            state.settings = settings;
        } else {
            let bad = format!("{file}.bad");
            let moved =
                blocking(move || uninterrupted(|| std::fs::rename(&file, &bad)).with_paths("rename", &file, &bad));
            moved.await.map_err(internal)?;
            self.state_mut().warning = "ASB moved an invalid phone.json to phone.json.bad.".into();
        }
        self.state_mut().is_loaded = true;
        self.load_message().await;
        self.load_permissions().await;
        self.tell_switches();
        Ok(())
    }

    /// `onSendText` and `answerChanged`
    fn tell_switches(&self) {
        let events = &self.options().events;
        let (send_text, answer, approve, answer_told, approve_told) = {
            let mut state = self.state_mut();
            let Settings { enabled, send_text, answer, approve, .. } = state.settings;
            let answer = enabled && send_text && answer;
            let approve = answer && approve;
            let old = (state.answer_told, state.approve_told);
            (state.answer_told, state.approve_told) = (answer, approve);
            (send_text, answer, approve, old.0, old.1)
        };
        events.send_text(send_text);
        if answer != answer_told {
            events.answer(answer);
        }
        if approve != approve_told {
            events.approve(approve);
        }
    }

    async fn save(&self, next: Settings) -> Result<(), HttpError> {
        write_file(self.options().settings_path.clone(), next.to_text()).await?;
        {
            let mut state = self.state_mut();
            state.settings = next;
            state.is_dirty = false;
        }
        self.tell_switches();
        Ok(())
    }

    async fn save_permissions(&self, next: Permissions) -> Result<(), HttpError> {
        write_file(self.devices_path(), next.to_text()).await?;
        self.state_mut().permissions = next;
        Ok(())
    }

    /// The selected addresses that are on this PC now, in the saved order.
    fn available(&self, listed: &[PhoneAddress]) -> Vec<Units> {
        let state = self.state();
        let is_listed = |address: &&Units| listed.iter().any(|item| Units::from(&*item.address) == **address);
        state.settings.bind_addresses.iter().filter(is_listed).cloned().collect()
    }

    fn listening(&self) -> Vec<Listening> {
        let state = self.state();
        state.listeners.iter().map(|item| Listening { kind: item.kind, address: item.address.clone() }).collect()
    }

    /// A phone can answer now: the switches are on and a listener runs.
    pub fn answer_ready(&self) -> bool {
        self.send_text_ready() && self.state().settings.answer && !self.state().listeners.is_empty()
    }

    /// A phone can approve now: it can answer, and the approve switch is on.
    pub fn approve_ready(&self) -> bool {
        self.answer_ready() && self.state().settings.approve
    }

    /// Sending does not need the switches for reading text, answering, or approving.
    pub fn message_ready(&self) -> bool {
        let state = self.state();
        state.settings.enabled && state.message_on && !state.listeners.is_empty()
    }

    /// The member chat flag and the home's member-chat gate.
    pub fn send_text_ready(&self) -> bool {
        let state = self.state();
        state.settings.enabled && state.settings.send_text
    }

    /// The file uploads have the switch of the messages.
    pub fn files_ready(&self) -> bool {
        self.message_ready()
    }

    /// The files of the phones: one store for each engine.
    pub fn files(&self) -> &PhoneFiles {
        &self.0.files
    }

    /// Why a phone may not do this, or `None`. A phone of another machine of the group has all rights.
    pub fn device_denial(&self, id: &str, right: Right) -> Option<&'static str> {
        let state = self.state();
        (!state.permissions.of(id, &state.settings).has(right)).then(|| right.denial())
    }

    fn pairing_expires_at_ms(&self) -> i64 {
        let now = self.now();
        let pairing = &mut self.state_mut().pairing;
        pairing.take_if(|pairing| now >= pairing.expires_at_ms);
        pairing.as_ref().map_or(0, |pairing| pairing.expires_at_ms)
    }

    fn current_status(&self) -> Result<PhoneStatus, HttpError> {
        let addresses = (self.options().list_addresses)().map_err(internal)?;
        let listening = self.listening();
        let pairing_expires_at_ms = self.pairing_expires_at_ms();
        let state = self.state();
        let settings = &state.settings;
        let devices = settings.devices.iter().map(|device| PhoneDevice {
            id: device.id.clone(),
            name: device.name.clone(),
            created_at_ms: device.created_at_ms,
            last_seen_at_ms: device.last_seen_at_ms.get(),
            rights: state.permissions.of(&device.id, settings),
        });
        Ok(PhoneStatus {
            enabled: settings.enabled,
            bind_addresses: settings.bind_addresses.clone(),
            port: settings.port,
            send_text: settings.send_text,
            answer: settings.answer,
            approve: settings.approve,
            message: state.message_on,
            addresses,
            running: settings.enabled && !listening.is_empty(),
            listening,
            error: state.error.clone(),
            warning: state.warning.clone(),
            fingerprint: state.fingerprint.clone(),
            devices: devices.collect(),
            pairing_expires_at_ms,
        })
    }

    /// Ends the pairing code, the listeners, and all their connections. The end of a connection ends its request to the loopback server.
    async fn close_listeners(&self) {
        let previous = {
            let mut state = self.state_mut();
            state.pairing = None;
            state.generation += 1;
            std::mem::take(&mut state.listeners)
        };
        for Listener { server, .. } in previous {
            server.close_all_connections();
            server.close().await;
        }
    }

    /// `certificate()`: the files as they are now.
    async fn certificate(&self) -> std::io::Result<Credentials> {
        let store = self.0.certificates.clone();
        let credentials = blocking(move || store.load()).await?;
        self.state_mut().fingerprint.clone_from(&credentials.fingerprint);
        Ok(credentials)
    }

    fn needs_listener(&self) -> bool {
        self.state().settings.enabled || self.peer().is_some_and(|peer| !peer.engines().is_empty())
    }

    async fn restart(&self) -> Result<(), HttpError> {
        self.close_listeners().await;
        {
            let mut state = self.state_mut();
            state.error.clear();
            state.bound.clear();
        }
        if !self.needs_listener() {
            return Ok(());
        }
        let listed = (self.options().list_addresses)().map_err(internal)?;
        // A failed bind keeps this value, so the address check does not retry a busy port or a missing openssl.
        let bound = self.available(&listed);
        let (selected, port) = {
            let mut state = self.state_mut();
            let addresses = &state.settings.bind_addresses;
            let missing: Vec<String> =
                addresses.iter().filter(|address| !bound.contains(address)).map(Units::to_string_lossy).collect();
            state.error = match &*missing {
                [] => String::new(),
                [address] => {
                    format!("The phone address {address} is not on this PC now. ASB listens on it when it appears.")
                }
                _ => format!(
                    "The phone addresses {} are not on this PC now. ASB listens on them when they appear.",
                    missing.join(", ")
                ),
            };
            let selected: Vec<PhoneAddress> =
                listed.into_iter().filter(|item| bound.contains(&Units::from(&*item.address))).collect();
            state.bound = bound;
            (selected, state.settings.port)
        };
        if selected.is_empty() {
            return Ok(());
        }
        // Phones send no client certificate; group members send theirs, and the peer routes check it.
        let Ok(credentials) = self.certificate().await else {
            let mut state = self.state_mut();
            state.fingerprint.clear();
            state.error = if self.options().platform.is_windows() {
                "ASB cannot create the phone certificate. Windows PowerShell failed.".into()
            } else {
                "ASB cannot create the phone certificate. Install openssl.".into()
            };
            return Ok(());
        };
        let config = blocking(move || credentials.server_config()).await.map_err(internal)?;
        let generation = self.state().generation;
        for PhoneAddress { address, kind, .. } in selected {
            let gateway = Rc::downgrade(&self.0);
            let handler = move |request, response| {
                let gateway = gateway.upgrade().map(Self);
                async move {
                    if let Some(gateway) = gateway {
                        gateway.handle(request, response, generation, kind).await;
                    }
                }
            };
            let result = match address.parse::<IpAddr>() {
                Ok(ip) => {
                    let target = SocketAddr::new(ip, port);
                    Server::listen(target, self.options().server, Some(config.clone()), handler).await
                }
                Err(_) => Err(std::io::ErrorKind::AddrNotAvailable.into()),
            };
            let mut state = self.state_mut();
            match result {
                Ok(server) => state.listeners.push(Listener { server, address, kind }),
                Err(error) => {
                    let text = if error.kind() == std::io::ErrorKind::AddrInUse {
                        format!("Port {port} is in use.")
                    } else {
                        "ASB cannot start phone access.".into()
                    };
                    if !state.error.contains(&text) {
                        let space = if state.error.is_empty() { "" } else { " " };
                        state.error.push_str(space);
                        state.error.push_str(&text);
                    }
                }
            }
        }
        Ok(())
    }

    fn start_file_sweep(&self) {
        let sweep = |files: PhoneFiles| drop(spawn_blocking(move || files.sweep()));
        sweep(self.files().clone());
        let files = self.files().clone();
        let period = Duration::from_millis(SWEEP_INTERVAL_MS.unsigned_abs());
        self.state_mut().file_sweep.get_or_insert_with(|| Interval::new(period, move || sweep(files.clone())));
    }

    /// An address can come or go after the start (ZeroTier often starts after ASB), so the listeners follow it.
    fn check_addresses(&self) {
        let gateway = self.clone();
        let step = async move {
            if gateway.state().address_check.is_none() || !gateway.needs_listener() {
                return;
            }
            let Ok(listed) = (gateway.options().list_addresses)() else { return };
            if gateway.available(&listed) != gateway.state().bound {
                let _ = gateway.restart().await;
            }
        };
        drop(self.queued(step));
    }

    pub async fn start(&self) -> Result<PhoneStatus, HttpError> {
        let gateway = self.clone();
        self.queued(async move {
            gateway.load().await?;
            gateway.start_file_sweep();
            gateway.restart().await?;
            let weak = Rc::downgrade(&gateway.0);
            gateway.state_mut().address_check.get_or_insert_with(|| {
                Interval::new(ADDRESS_CHECK_PERIOD, move || {
                    if let Some(gateway) = weak.upgrade() {
                        Self(gateway).check_addresses();
                    }
                })
            });
            gateway.current_status()
        })
        .await
    }

    /// The group loads after `start`. Keeps only the peer routes when phone access is off.
    pub async fn refresh_peer_listener(&self) -> Result<(), HttpError> {
        let gateway = self.clone();
        self.queued(async move {
            let is_wanted = gateway.state().address_check.is_some() && !gateway.state().settings.enabled;
            if is_wanted { gateway.restart().await } else { Ok(()) }
        })
        .await
    }

    pub async fn stop(&self) -> Result<(), HttpError> {
        let gateway = self.clone();
        self.queued(async move {
            {
                let mut state = gateway.state_mut();
                state.address_check = None;
                state.file_sweep = None;
            }
            gateway.close_listeners().await;
            let unsaved = Some(gateway.state()).filter(|state| state.is_dirty).map(|state| state.settings.clone());
            match unsaved {
                Some(settings) => gateway.save(settings).await,
                None => Ok(()),
            }
        })
        .await
    }

    pub async fn status(&self) -> Result<PhoneStatus, HttpError> {
        let gateway = self.clone();
        self.queued(async move {
            gateway.load().await?;
            gateway.current_status()
        })
        .await
    }

    /// The certificate files and the fingerprint now, also while phone access is off.
    pub async fn credentials(&self) -> Result<Credentials, HttpError> {
        let gateway = self.clone();
        self.queued(async move { gateway.certificate().await.map_err(internal) }).await
    }

    /// The certificate is the machine identity: the ID is its first 16 fingerprint characters, or empty with no certificate.
    pub async fn identity(&self) -> String {
        self.credentials().await.map(|own| own.fingerprint[..16].to_owned()).unwrap_or_default()
    }

    /// The scope-tag function of the same identity, or `None` with no identity.
    pub async fn reference_scopes(&self) -> Option<ReferenceScopes> {
        ReferenceScopes::new(self.credentials().await.ok()?.secret())
    }

    /// The key of the reader positions file, or `None` with no identity.
    pub async fn reader_positions_key(&self) -> Option<[u8; 32]> {
        reader_positions_key(self.credentials().await.ok()?.secret())
    }

    /// Changes the settings: `enabled`, `bindAddresses`, and `port`, and the switches that the value has. The errors have the status 400.
    pub async fn update_settings(&self, value: Lossless) -> Result<PhoneStatus, HttpError> {
        let gateway = self.clone();
        self.queued(async move { gateway.update(&value).await }).await
    }

    async fn update(&self, value: &Lossless) -> Result<PhoneStatus, HttpError> {
        const SHAPE: &str = "Invalid phone settings.";
        const PORT: &str = "The phone port must be from 1024 to 65535 and different from the ASB port.";
        const ADDRESS: &str = "Choose a phone address on this PC.";
        self.load().await?;
        // The switches are optional; without them the saved values stay.
        let mut names = vec!["enabled", "bindAddresses", "port"];
        let mut switches = [None; 4];
        for (place, name) in ["sendText", "answer", "approve", "message"].into_iter().enumerate() {
            if let Some(switch) = value.get(name) {
                names.push(name);
                switches[place] = Some(bool_of(Some(switch)).ok_or_else(|| invalid(SHAPE))?);
            }
        }
        let [send_text, answer, approve, message] = switches;
        let enabled = bool_of(value.get("enabled")).filter(|_| has_fields(value, &names));
        let (Some(enabled), Some(bind_addresses)) = (enabled, addresses_of(value.get("bindAddresses"))) else {
            return Err(invalid(SHAPE));
        };
        let (before, message_before) = (self.state().settings.clone(), self.state().message_on);
        let send_text = send_text.unwrap_or(before.send_text);
        if answer == Some(true) && !send_text {
            return Err(invalid("Turn on message text first."));
        }
        let answer = send_text && answer.unwrap_or(before.answer);
        if approve == Some(true) && !answer {
            return Err(invalid("Turn on question answers first."));
        }
        let (answer, approve) = if send_text {
            (answer, answer && approve.unwrap_or(before.approve))
        } else {
            // Message text was off and stays off: the two switches keep their saved values, so the defaults of a new install last until it is on.
            (!before.send_text && before.answer, !before.send_text && before.approve)
        };
        // The message switch lives in its own file, never in phone.json.
        let message = message.unwrap_or(message_before);
        let port = port_of(value.get("port")).filter(|port| *port != self.options().local_port);
        let port = port.ok_or_else(|| invalid(PORT))?;
        let listed = (self.options().list_addresses)().map_err(internal)?;
        // A saved address that is absent now can stay selected; it is bound only when it is on this PC again.
        let is_known = |address: &Units| {
            listed.iter().any(|item| Units::from(&*item.address) == *address) || before.bind_addresses.contains(address)
        };
        if (enabled && bind_addresses.is_empty()) || !bind_addresses.iter().all(is_known) {
            return Err(invalid(ADDRESS));
        }
        let next = Settings { enabled, bind_addresses, port, send_text, answer, approve, ..before.clone() };
        let switches = |settings: &Settings| (settings.send_text, settings.answer, settings.approve);
        // Only a switch changed: the routes read them per request, so the listeners and their sockets stay.
        let is_switch_only = (switches(&next) != switches(&before) || message != message_before)
            && (next.enabled, next.port) == (before.enabled, before.port)
            && joined(&next.bind_addresses) == joined(&before.bind_addresses);
        self.save(next).await?;
        if message != message_before {
            let file = self.message_path();
            if message {
                write_file(file, message_switch_text()).await?;
            } else {
                blocking(move || remove_file(file)).await.map_err(internal)?;
            }
            self.state_mut().message_on = message;
            self.options().events.message(message);
        }
        if !is_switch_only {
            self.restart().await?;
        }
        self.current_status()
    }

    /// A new pairing code. It ends the one before it.
    pub async fn create_pairing(&self) -> Result<PairingLink, HttpError> {
        let gateway = self.clone();
        self.queued(async move {
            let listening = gateway.listening();
            if !gateway.state().settings.enabled || listening.is_empty() {
                return Err(invalid("Turn on phone access first."));
            }
            let code = BASE64_URL_SAFE_NO_PAD.encode(random_bytes::<20>());
            let expires_at_ms = gateway.now() + PAIRING_MS;
            let addresses: Vec<String> =
                listening.iter().map(|item| format!("{}:{}", item.kind.name(), item.address)).collect();
            let mut state = gateway.state_mut();
            let uri = format!(
                "asb://pair?v=2&a={}&p={}&f={}&c={code}&n={}",
                encode_component(&addresses.join(",")),
                state.settings.port,
                state.fingerprint,
                encode_component(&gateway.options().host_name)
            );
            state.pairing = Some(Pairing { code, expires_at_ms, failures: 0 });
            Ok(PairingLink { uri, expires_at_ms })
        })
        .await
    }

    pub async fn update_device_permissions(&self, id: &str, rights: Lossless) -> Result<PhoneStatus, HttpError> {
        let (gateway, id) = (self.clone(), id.to_owned());
        self.queued(async move {
            gateway.load().await?;
            if gateway.state().settings.device(&id).is_none() {
                return Err(invalid(NOT_PAIRED));
            }
            let rights = Rights::read(&rights).ok_or_else(|| invalid("Invalid phone permissions."))?;
            let next = gateway.state().permissions.with(&id, rights);
            gateway.save_permissions(next).await?;
            gateway.current_status()
        })
        .await
    }

    /// Removes a phone and its rights. It also runs to its end when the caller goes away, with the event.
    pub async fn revoke_device(&self, id: &str) -> Result<PhoneStatus, HttpError> {
        let (gateway, id) = (self.clone(), id.to_owned());
        let step = gateway.clone().queued(gateway.clone().revoke(id.clone()));
        let task = spawn_local(async move {
            let status = step.await?;
            gateway.options().events.phone_revoked(id).await;
            Ok(status)
        });
        task.await.unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
    }

    async fn revoke(self, id: String) -> Result<PhoneStatus, HttpError> {
        self.load().await?;
        if !is_device_id(&id) {
            return Err(invalid("Invalid phone ID."));
        }
        let mut next = self.state().settings.clone();
        next.devices.retain(|device| device.id != id);
        self.save(next).await?;
        self.state_mut().seen_saved_at.remove(&id);
        if self.state().permissions.has(&id) {
            let next = self.state().permissions.without(&id);
            if self.save_permissions(next.clone()).await.is_err() {
                let mut state = self.state_mut();
                state.permissions = next;
                state.warning = "ASB cannot remove saved phone permissions.".into();
            }
        }
        self.state_mut().older_chat_reads.remove(&id);
        self.current_status()
    }

    /// The paired phones of this machine with the hashes of their tokens, for the group.
    pub async fn devices(&self) -> Result<Vec<Rc<Device>>, HttpError> {
        let gateway = self.clone();
        self.queued(async move {
            gateway.load().await?;
            Ok(gateway.state().settings.devices.clone())
        })
        .await
    }

    fn is_throttled(&self, address: &str) -> bool {
        let now = self.now();
        self.state().failures.iter().any(|item| item.address == address && item.blocked_until > now)
    }

    fn count_failure(&self, address: &str) {
        let now = self.now();
        let failures = &mut self.state_mut().failures;
        let place = failures.iter().position(|item| item.address == address).unwrap_or_else(|| {
            if failures.len() >= MAX_FAILING_ADDRESSES {
                failures.remove(0);
            }
            failures.push(Failures { address: address.to_owned(), times: Vec::new(), blocked_until: 0 });
            failures.len() - 1
        });
        let record = &mut failures[place];
        record.times.retain(|at| *at > now - FAILURE_WINDOW_MS);
        record.times.push(now);
        if record.times.len() >= MAX_FAILURES {
            record.blocked_until = now + FAILURE_WINDOW_MS;
        }
    }
}

/// `addresses.join()`, as the inside of a JSON text. A damaged file can have an address with a comma.
fn joined(addresses: &[Units]) -> String {
    let texts = addresses.iter().map(|address| js::stringify_lossless(&Lossless::String(address.clone())));
    texts.map(|text| text[1..text.len() - 1].to_owned()).collect::<Vec<_>>().join(",")
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system has a random source");
    bytes
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;

    /// The callers of a test have one address, so this list has its own test. Baseline bug kept: a full list drops the address that came first, also while
    /// it is blocked.
    #[test]
    fn a_full_list_of_failures_drops_the_address_that_came_first() {
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let now = clock.clone();
        let options = GatewayOptions {
            now: Arc::new(move || now.load(Ordering::Relaxed)),
            ..GatewayOptions::new(1, "", "", Env::new(), "/nonexistent")
        };
        let gateway = Gateway::new(options).unwrap();
        for _ in 0..MAX_FAILURES {
            gateway.count_failure("first");
        }
        for number in 1..MAX_FAILING_ADDRESSES {
            gateway.count_failure(&number.to_string());
        }
        // A new failure of an address that is there changes no place.
        gateway.count_failure("first");
        assert!(gateway.is_throttled("first") && !gateway.is_throttled("1"));
        gateway.count_failure("one more");
        assert!(!gateway.is_throttled("first"));
        assert_eq!(gateway.state().failures.len(), MAX_FAILING_ADDRESSES);
        assert_eq!(gateway.state().failures[0].address, "1");
        // The window slides: 19 failures and one after a minute do not block.
        for _ in 1..MAX_FAILURES {
            gateway.count_failure("slow");
        }
        clock.fetch_add(FAILURE_WINDOW_MS, Ordering::Relaxed);
        gateway.count_failure("slow");
        assert!(!gateway.is_throttled("slow"));
    }
}
