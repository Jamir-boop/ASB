//! MCP event `inbox.message` (`src/connector-events.mjs`). The POST carries the sender name and the waiting count, never the text.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::LazyLock;

use asb_core::connector::{self, write_exclusive};
use asb_core::js::{self, Lossless, Units};
use asb_core::path::{posix, win32};
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::state_dir;
use asb_core::{process, runtime_text};
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, KeyInit, Mac};
use regex::Regex;
use sha2::{Digest, Sha256};

use super::gateway_client::{Device, DeviceCheck};
use super::mcp::{CurrentFn, Timers};
use super::{connectors_of, gateway_of, node_base64};

pub const INBOX_EVENT_NAME: &str = "inbox.message";
pub const DEFAULT_HOSTS: &[&str] = &["connectors.api.openai.com"];
const LIFETIME_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const MAX_SUBSCRIPTIONS: usize = 5;
const MAX_CALLS_PER_HOUR: usize = 10;
const COALESCE_MS: f64 = 60_000.0;
const SCAN_MS: f64 = 60_000.0;
const RETRY_MS: [f64; 2] = [5_000.0, 30_000.0];
const MAX_URL: usize = 2048;

pub enum EventsError {
    /// The answer to the client.
    Rpc { code: i64, message: &'static str, data: Option<Lossless> },
    /// The `error.code` of a thrown error, or an empty text: HTTP 500 for a client, one log line for a delivery.
    Fault(String),
}

impl EventsError {
    fn refused(message: &'static str) -> Self {
        Self::Rpc { code: -32602, message, data: None }
    }

    fn code(&self) -> &str {
        match self {
            Self::Fault(code) if !code.is_empty() => code,
            _ => "error",
        }
    }
}

impl From<io::Error> for EventsError {
    fn from(error: io::Error) -> Self {
        Self::Fault(process::error_code(&error))
    }
}

/// `post(url, headers, body)`: the status and the body, or `timeout` or another word.
pub type Post = Rc<
    dyn Fn(
        String,
        Vec<(&'static str, String)>,
        String,
    ) -> Pin<Box<dyn Future<Output = Result<(u16, String), &'static str>>>>,
>;

/// What the caller of `serve` gives for the events; the rest comes from the server.
pub struct EventsOptions {
    pub file: PathBuf,
    pub post: Post,
    pub hosts: Vec<String>,
    /// One line without a URL or a secret.
    pub log: Rc<dyn Fn(String)>,
}

pub struct Events {
    inner: Rc<Inner>,
}

struct Inner {
    options: EventsOptions,
    inbox_dir: PathBuf,
    current: CurrentFn,
    device: Rc<DeviceCheck>,
    now: Rc<dyn Fn() -> f64>,
    timers: Timers,
    /// The times of the subscribe calls of the last hour, by label.
    calls: RefCell<HashMap<String, Vec<f64>>>,
    last_round: RefCell<HashMap<String, f64>>,
    waits: RefCell<HashMap<String, u64>>,
    running: RefCell<HashSet<String>>,
    again: RefCell<HashSet<String>>,
    work: Work,
    stopped: Cell<bool>,
    scan_timer: Cell<Option<u64>>,
    watch: RefCell<Option<InboxWatch>>,
}

impl Events {
    pub(super) fn new(
        options: EventsOptions,
        inbox_dir: PathBuf,
        current: CurrentFn,
        device: Rc<DeviceCheck>,
        now: Rc<dyn Fn() -> f64>,
        timers: Timers,
    ) -> Self {
        Self {
            inner: Rc::new(Inner {
                options,
                inbox_dir,
                current,
                device,
                now,
                timers,
                calls: RefCell::default(),
                last_round: RefCell::default(),
                waits: RefCell::default(),
                running: RefCell::default(),
                again: RefCell::default(),
                work: Work::default(),
                stopped: Cell::new(false),
                scan_timer: Cell::new(None),
                watch: RefCell::new(None),
            }),
        }
    }

    pub(super) async fn subscribe(
        &self,
        label: &str,
        entry: &Lossless,
        params: &Lossless,
    ) -> Result<Lossless, EventsError> {
        self.inner.subscribe(label, entry, params).await
    }

    pub(super) fn unsubscribe(&self, label: &str, params: &Lossless) -> Result<Lossless, EventsError> {
        self.inner.unsubscribe(label, params)
    }

    pub fn poke(&self, label: &str) {
        self.inner.poke(label);
    }

    /// A watch on the inbox folder (the command `asb connector send` writes from another process) and a scan each 60 s as a fallback.
    pub fn start(&self) -> io::Result<()> {
        asb_core::safe_file::create_private_dir(&self.inner.inbox_dir)?;
        self.inner.arm_watch();
        self.inner.scan();
        Ok(())
    }

    pub fn stop(&self) {
        self.inner.stopped.set(true);
        self.inner.watch.borrow_mut().take();
        let waits = std::mem::take(&mut *self.inner.waits.borrow_mut());
        for id in self.inner.scan_timer.take().into_iter().chain(waits.into_values()) {
            (self.inner.timers.clear)(id);
        }
    }

    /// Waits for the open POSTs and for what they still save. A delivery that waits for its next try does not count.
    pub async fn finished(&self) {
        self.inner.work.finished().await;
    }
}

/// How many pieces of work keep the process of `run` until their end.
#[derive(Clone, Default)]
pub(crate) struct Work(Rc<tokio::sync::watch::Sender<usize>>);

impl Work {
    pub(crate) fn begin(&self) -> OpenWork {
        self.0.send_modify(|open| *open += 1);
        OpenWork(self.clone())
    }

    pub(crate) async fn finished(&self) {
        let _ = self.0.subscribe().wait_for(|open| *open == 0).await;
    }
}

pub(crate) struct OpenWork(Work);

impl Drop for OpenWork {
    fn drop(&mut self) {
        self.0.0.send_modify(|open| *open -= 1);
    }
}

pub fn events_path(env: &Env, platform: Platform, home: &str) -> String {
    let parts = [&*state_dir(env, platform, home), "connector-events.json"];
    if platform.is_windows() { win32::join(&parts) } else { posix::join(&parts) }
}

/// `whsec_` and base64 of 24 to 64 bytes.
pub fn valid_webhook_secret(value: &str) -> bool {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^whsec_[A-Za-z0-9+/]+={0,2}$").expect("a constant pattern"));
    PATTERN.is_match(value)
        && value[6..].trim_end_matches('=').len() % 4 != 1
        && (24..=64).contains(&node_base64(&value[6..]).len())
}

/// `v1,` and the base64 HMAC-SHA256 of `<id>.<timestamp>.<body>`, with the decoded key after `whsec_`.
pub fn sign_webhook(secret: &str, webhook_id: &str, timestamp: &str, body: &str) -> String {
    let key = node_base64(secret.get(6..).unwrap_or_default());
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("hmac accepts any key");
    mac.update(format!("{webhook_id}.{timestamp}.{body}").as_bytes());
    format!("v1,{}", BASE64_STANDARD.encode(mac.finalize().into_bytes()))
}

/// https, an allowed host, the default port, no user information, at most 2048 characters.
pub fn callback_allowed(text: &str, hosts: &[String]) -> bool {
    if js::utf16_len(text) > MAX_URL {
        return false;
    }
    let Some(parsed) = asb_core::node_url::NodeUrl::parse(text, None) else { return false };
    parsed.url.scheme() == "https"
        && hosts.iter().any(|host| host == parsed.url.host_str().unwrap_or(""))
        && parsed.url.port().is_none()
        && parsed.url.username().is_empty()
        && parsed.url.password().unwrap_or("").is_empty()
}

struct InboxWatch {
    _handle: crate::watchers::Watch,
    _system: crate::watchers::SystemWatch,
}

fn system_watch() -> crate::watchers::SystemWatch {
    #[cfg(target_os = "linux")]
    {
        crate::watchers::SystemWatch::default()
    }
    #[cfg(not(target_os = "linux"))]
    {
        crate::watchers::SystemWatch
    }
}

fn read_store(file: &Path) -> io::Result<Lossless> {
    let raw = match runtime_text::read_text(file) {
        Ok(raw) => raw,
        Err(error) if process::error_code(&error) == "ENOENT" => return Ok(empty_store()),
        Err(error) => return Err(error),
    };
    // A bad file is an empty store: the account makes its subscription again at its next refresh. Any other read error is not: the caller must
    // not write over the file.
    Ok(match js::parse_lossless(&raw) {
        Ok(value) => clean_store(&value),
        Err(_) => empty_store(),
    })
}

fn write_store(file: &Path, store: &Lossless) -> io::Result<()> {
    let parent = file.parent().unwrap_or(Path::new("."));
    asb_core::safe_file::create_private_dir(parent)?;
    let text = format!("{}\n", js::stringify_lossless(store));
    write_exclusive(file, text.as_bytes(), true)
}

/// `forgetConnectorEvents`. A read error that is not a missing file or bad JSON is returned, and the file stays.
pub fn forget(file: &Path, labels: &[String]) -> io::Result<()> {
    let mut store = read_store(file)?;
    let before = js::stringify_lossless(&store);
    if let Lossless::Object(map) = &mut store {
        if let Some(Lossless::Object(entries)) = map.get_mut(&Units::from("subscriptions")) {
            entries.retain(|_, value| text_of(value.get("label")).is_none_or(|label| !labels.contains(&label)));
        }
        if let Some(Lossless::Object(entries)) = map.get_mut(&Units::from("notified")) {
            for label in labels {
                entries.shift_remove(&Units::from(label.as_str()));
            }
        }
    }
    if js::stringify_lossless(&store) != before {
        write_store(file, &store)?;
    }
    Ok(())
}

fn inbox_file_label(name: &str) -> Option<&str> {
    let (label, rest) = name.split_once('.')?;
    (rest.starts_with("json") && label_ok(label)).then_some(label)
}

fn random_bytes<const SIZE: usize>() -> Result<[u8; SIZE], EventsError> {
    let mut bytes = [0; SIZE];
    getrandom::fill(&mut bytes).map_err(|_| EventsError::Fault(String::new()))?;
    Ok(bytes)
}

fn units(text: &str) -> Lossless {
    Lossless::String(Units::from(text))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The hash of the URL secret of an entry. A secret in a list is a valid entry, but the hash of the baseline refuses it.
fn owner_of(entry: &Lossless) -> Result<String, EventsError> {
    let secret = text_of(entry.get("secret")).ok_or_else(|| EventsError::Fault("ERR_INVALID_ARG_TYPE".into()))?;
    Ok(hex(&Sha256::digest(secret.as_bytes())))
}

/// The arguments are always empty (the event takes none), so their canonical JSON is `{}`.
fn subscription_id(label: &str, url: &Units, name: &str) -> String {
    let parts = vec![units(label), Lossless::String(url.clone()), units(name), object(&[])];
    let canonical = js::stringify_lossless(&Lossless::Array(parts));
    format!("sub_{}", &hex(&Sha256::digest(canonical.as_bytes()))[..32])
}

/// `record(params.delivery) ? params.delivery : {}`, and then one of its fields.
fn delivery_field<'a>(params: &'a Lossless, name: &str) -> Option<&'a Lossless> {
    params.get("delivery").and_then(|delivery| delivery.get(name))
}

impl Inner {
    fn now(&self) -> f64 {
        (self.now)()
    }

    fn log(&self, line: String) {
        (self.options.log)(line);
    }

    fn load(&self) -> io::Result<Lossless> {
        read_store(&self.options.file)
    }

    async fn connectors_now(&self) -> Lossless {
        connectors_of((self.current)().await.as_ref())
    }

    /// A watch on the inbox folder. `asb connector send` writes from another process. A failure leaves the 60 s scan.
    fn arm_watch(self: &Rc<Self>) {
        use crate::watchers::{FileWatch, WatchEvent};
        let system = system_watch();
        let inner = self.clone();
        let on_event = Rc::new(move |event: WatchEvent| {
            let name = match event {
                WatchEvent::Change(name) | WatchEvent::Rename(name) => name.unwrap_or_default(),
                WatchEvent::Failed => return,
            };
            match inbox_file_label(&name) {
                Some(label) => inner.poke(label),
                None => inner.poke_all(),
            }
        });
        let path = self.inbox_dir.to_string_lossy().into_owned();
        if let Ok(handle) = system.watch(&path, false, on_event) {
            *self.watch.borrow_mut() = Some(InboxWatch { _handle: handle, _system: system });
        }
    }

    /// One read-change-write of the store, with no wait in it. It writes only when the store changed.
    fn update<T>(&self, change: impl FnOnce(&mut Lossless) -> Result<T, EventsError>) -> Result<T, EventsError> {
        let mut store = self.load()?;
        let before = js::stringify_lossless(&store);
        let value = change(&mut store)?;
        if js::stringify_lossless(&store) != before {
            write_store(&self.options.file, &store)?;
        }
        Ok(value)
    }

    fn delete_subscriptions(&self, ids: &[&str]) -> Result<(), EventsError> {
        self.update(|store| {
            ids.iter().for_each(|id| remove_child(store, "subscriptions", id));
            Ok(())
        })
    }

    async fn subscribe(&self, label: &str, entry: &Lossless, params: &Lossless) -> Result<Lossless, EventsError> {
        const TOO_MANY: &str = "Too many subscriptions for this account.";
        let _open = self.work.begin();
        let refuse = |reason: &str, message: &'static str| {
            self.log(format!("events {label} subscribe failed {reason}"));
            EventsError::refused(message)
        };
        if text_of(params.get("name")).as_deref() != Some(INBOX_EVENT_NAME) {
            return Err(refuse("unknown_event", "Unknown event."));
        }
        if !empty_arguments(params.get("arguments")) {
            return Err(refuse("bad_arguments", "inbox.message takes no arguments."));
        }
        if text_of(delivery_field(params, "mode")).as_deref() != Some("webhook") {
            return Err(refuse("bad_delivery", "Only webhook delivery is supported."));
        }
        // The ID and the store have the text as it came; `new URL` of the check and of the POST gives U+FFFD for a lone surrogate.
        let url = match delivery_field(params, "url") {
            Some(Lossless::String(url)) if callback_allowed(&url.to_string_lossy(), &self.options.hosts) => url,
            _ => return Err(refuse("callback_not_allowed", "The callback URL is not allowed.")),
        };
        let Some(secret) = text_of(delivery_field(params, "secret")).filter(|secret| valid_webhook_secret(secret))
        else {
            return Err(refuse("bad_secret", "The delivery secret is not valid."));
        };
        let now = self.now();
        let is_full = {
            let mut calls = self.calls.borrow_mut();
            let calls = calls.entry(label.to_owned()).or_default();
            calls.retain(|at| now - at < 3_600_000.0);
            let is_full = calls.len() >= MAX_CALLS_PER_HOUR;
            if !is_full {
                calls.push(now);
            }
            is_full
        };
        if is_full {
            return Err(refuse("rate_limited", "Too many subscribe calls for this account. Try again later."));
        }
        let id = subscription_id(label, url, INBOX_EVENT_NAME);
        let owner = owner_of(entry)?;
        let too_many = |store: &Lossless, now_ms: f64| {
            !has_key(store, "subscriptions", &id) && count_of(store, label, &owner, now_ms) >= MAX_SUBSCRIPTIONS
        };
        if too_many(&self.load()?, now) {
            return Err(refuse("too_many", TOO_MANY));
        }
        if let Some(reason) = self.verify(&url.to_string_lossy(), &secret, &id).await? {
            self.log(format!("events {label} subscribe failed {reason}"));
            let data = Some(object(&[("reason", units(reason))]));
            return Err(EventsError::Rpc { code: -32015, message: "CallbackEndpointError", data });
        }
        let now_ms = self.now();
        let lifetime = match params.get("ttlMs") {
            Some(Lossless::Number(value)) if *value > 0.0 => value.min(LIFETIME_MS),
            _ => LIFETIME_MS,
        };
        let refresh = (now_ms + lifetime).floor();
        // Messages that wait now do not fire.
        let newest = connector::inbox_tail(&self.inbox_dir, label, now_ms).ok().and_then(|(newest, _)| newest);
        let baseline = newest.map_or(0.0, |message| message.id);
        let connectors = self.connectors_now().await;
        self.update(|store| {
            prune(store, &connectors, now_ms, &self.options.hosts)?;
            if too_many(store, now_ms) {
                return Err(refuse("too_many", TOO_MANY));
            }
            let subscription = object(&[
                ("label", units(label)),
                ("owner", units(&owner)),
                ("name", units(INBOX_EVENT_NAME)),
                ("url", Lossless::String(url.clone())),
                ("secret", units(&secret)),
                ("refreshBeforeMs", Lossless::Number(refresh)),
            ]);
            insert_child(store, "subscriptions", &id, subscription);
            if !has_key(store, "notified", label) {
                insert_child(store, "notified", label, Lossless::Number(baseline));
            }
            Ok(())
        })?;
        self.log(format!("events {label} subscribe ok {id}"));
        Ok(object(&[
            ("id", units(&id)),
            ("refreshBefore", units(&js::to_iso_string(refresh).unwrap_or_default())),
            ("cursor", Lossless::Null),
            ("truncated", Lossless::Bool(false)),
        ]))
    }

    /// `None` when the callback gave the challenge back, else the reason.
    async fn verify(&self, url: &str, secret: &str, id: &str) -> Result<Option<&'static str>, EventsError> {
        let challenge = BASE64_URL_SAFE_NO_PAD.encode(random_bytes::<24>()?);
        let body = js::stringify(&serde_json::json!({ "type": "verification", "challenge": challenge }));
        let webhook = format!("msg_verification_{}", hex(&random_bytes::<16>()?));
        let headers = signed_headers(secret, &webhook, id, &body, self.now());
        Ok(match (self.options.post)(url.to_owned(), headers, body).await {
            Ok((status, reply)) => {
                let reply = js::parse_lossless(&reply).ok();
                let echoed = text_of(reply.as_ref().and_then(|value| value.get("challenge"))).unwrap_or_default();
                let passed =
                    (200..300).contains(&status) && super::constant_time(echoed.as_bytes(), challenge.as_bytes());
                (!passed).then_some("challenge_failed")
            }
            Err("timeout") => Some("timeout"),
            Err(_) => Some("challenge_failed"),
        })
    }

    fn unsubscribe(&self, label: &str, params: &Lossless) -> Result<Lossless, EventsError> {
        let is_event = text_of(params.get("name")).as_deref() == Some(INBOX_EVENT_NAME)
            && empty_arguments(params.get("arguments"));
        if let Some(Lossless::String(url)) = delivery_field(params, "url").filter(|_| is_event) {
            let id = subscription_id(label, url, INBOX_EVENT_NAME);
            let removed = self.update(|store| {
                let had = has_key(store, "subscriptions", &id);
                remove_child(store, "subscriptions", &id);
                Ok(had)
            })?;
            if removed {
                self.log(format!("events {label} unsubscribe {id}"));
            }
        }
        Ok(object(&[]))
    }

    /// At most one delivery round for each label in 60 s; a message inside that time goes in the next round.
    fn poke(self: &Rc<Self>, label: &str) {
        if self.stopped.get() || !label_ok(label) {
            return;
        }
        if self.running.borrow().contains(label) {
            self.again.borrow_mut().insert(label.to_owned());
            return;
        }
        if self.waits.borrow().contains_key(label) {
            return;
        }
        let last = self.last_round.borrow().get(label).copied().unwrap_or(f64::NEG_INFINITY);
        let wait_ms = last + COALESCE_MS - self.now();
        let (inner, owned) = (self.clone(), label.to_owned());
        if wait_ms > 0.0 {
            let run = move || {
                inner.waits.borrow_mut().remove(&owned);
                inner.poke(&owned);
            };
            let id = (self.timers.later)(wait_ms, Box::new(run));
            self.waits.borrow_mut().insert(label.to_owned(), id);
            return;
        }
        self.running.borrow_mut().insert(label.to_owned());
        tokio::task::spawn_local(async move {
            if let Err(error) = inner.round(&owned).await {
                inner.log(format!("events {owned} delivery failed - {}", error.code()));
            }
            inner.running.borrow_mut().remove(&owned);
            let is_again = inner.again.borrow_mut().remove(&owned);
            if is_again {
                inner.poke(&owned);
            }
        });
    }

    fn poke_all(self: &Rc<Self>) {
        for label in self.load().map(|store| subscription_labels(&store)).unwrap_or_default() {
            self.poke(&label);
        }
    }

    fn scan(self: &Rc<Self>) {
        self.poke_all();
        let inner = self.clone();
        let id = (self.timers.later)(SCAN_MS, Box::new(move || inner.scan()));
        self.scan_timer.set(Some(id));
    }

    /// One delivery round of a label: one event to each live subscription when the inbox has a message newer than the last event.
    async fn round(self: &Rc<Self>, label: &str) -> Result<(), EventsError> {
        let open = self.work.begin();
        let connectors = self.connectors_now().await;
        let now_ms = self.now();
        let live = self.update(|store| {
            prune(store, &connectors, now_ms, &self.options.hosts)?;
            Ok(subscription_ids(store, label))
        })?;
        let Some(entry) = connectors.get(label).filter(|_| !live.is_empty()) else { return Ok(()) };
        // The event has the sender and the count of this one reading.
        let (newest, waiting) =
            connector::inbox_tail(&self.inbox_dir, label, now_ms).map_err(|error| EventsError::Fault(error.code))?;
        let notified = number_child(&self.load()?, "notified", label).unwrap_or(0.0);
        let Some(newest) = newest.filter(|newest| newest.id > notified) else { return Ok(()) };
        // Fail closed, as the inbox tools: a removed device loses its subscriptions; no answer skips this round.
        match self.device.ask(label, &gateway_of(entry)).await {
            Device::Ok => {}
            Device::Unknown => return Ok(()),
            Device::Gone => {
                self.delete_subscriptions(&live.iter().map(String::as_str).collect::<Vec<_>>())?;
                for id in live {
                    self.log(format!("events {label} delivery failed {id} device removed, subscription removed"));
                }
                return Ok(());
            }
        }
        self.last_round.borrow_mut().insert(label.to_owned(), now_ms);
        let data = object(&[("from", Lossless::String(newest.from)), ("waiting", Lossless::Number(waiting as f64))]);
        // `Promise.all`: the first fault ends the round, and the other deliveries go on.
        let (sender, mut results) = tokio::sync::mpsc::unbounded_channel();
        let mut left = live.len();
        for id in live {
            let (inner, label, data, sender) = (self.clone(), label.to_owned(), data.clone(), sender.clone());
            tokio::task::spawn_local(async move {
                let mut open = Some(inner.work.begin());
                let result = inner.deliver(&id, &label, data, &mut open).await;
                let _ = sender.send((result, open));
            });
        }
        drop((sender, open));
        // The last delivery hands its open work over to the save below.
        let mut _open = None;
        while let Some((result, open)) = results.recv().await {
            result?;
            left -= 1;
            _open = open.filter(|_| left == 0);
        }
        self.update(|store| {
            let next = number_child(store, "notified", label).unwrap_or(0.0).max(newest.id);
            insert_child(store, "notified", label, Lossless::Number(next));
            Ok(())
        })
    }

    /// One event, up to 3 attempts. Each attempt reads the subscription again (an unsubscribe, a rotate, or a refresh with a new secret can come
    /// between) and signs again with a new timestamp; the body and the event ID stay.
    async fn deliver(
        &self,
        id: &str,
        label: &str,
        data: Lossless,
        open: &mut Option<OpenWork>,
    ) -> Result<(), EventsError> {
        let event_id = format!("evt_{}", hex(&random_bytes::<16>()?));
        let body = js::stringify_lossless(&object(&[
            ("eventId", units(&event_id)),
            ("name", units(INBOX_EVENT_NAME)),
            ("timestamp", units(&js::to_iso_string(self.now()).unwrap_or_default())),
            ("data", data),
            ("cursor", Lossless::Null),
        ]));
        let mut reason = "error".to_owned();
        for attempt in 0..=RETRY_MS.len() {
            if attempt > 0 {
                let (sender, receiver) = tokio::sync::oneshot::channel();
                let run = move || {
                    let _ = sender.send(());
                };
                (self.timers.later)(RETRY_MS[attempt - 1], Box::new(run));
                open.take();
                let _ = receiver.await;
                *open = Some(self.work.begin());
            }
            let Some(subscription) = self.live_subscription(id).await? else { return Ok(()) };
            let secret = text_of(subscription.get("secret")).unwrap_or_default();
            let url = text_of(subscription.get("url")).unwrap_or_default();
            let headers = signed_headers(&secret, &event_id, id, &body, self.now());
            match (self.options.post)(url, headers, body.clone()).await {
                Ok((status, _)) if (200..300).contains(&status) => {
                    self.log(format!("events {label} delivered {id} HTTP {status}"));
                    return Ok(());
                }
                Ok((410, _)) => {
                    if self.delete_subscriptions(&[id]).is_ok() {
                        self.log(format!("events {label} delivery failed {id} HTTP 410, subscription removed"));
                        return Ok(());
                    }
                    // The delete is in the `try` of the POST.
                    reason = "network error".into();
                }
                Ok((status, _)) => {
                    reason = format!("HTTP {status}");
                    if status == 413 {
                        break;
                    }
                }
                Err("timeout") => reason = "timeout".into(),
                Err(_) => reason = "network error".into(),
            }
        }
        self.log(format!("events {label} delivery failed {id} {reason}"));
        Ok(())
    }

    /// The subscription of this ID while it is still in force.
    async fn live_subscription(&self, id: &str) -> Result<Option<Lossless>, EventsError> {
        let Some(subscription) = child(&self.load()?, "subscriptions", id).cloned() else { return Ok(None) };
        let connectors = self.connectors_now().await;
        if !callback_allowed(&text_of(subscription.get("url")).unwrap_or_default(), &self.options.hosts) {
            self.delete_subscriptions(&[id])?;
            return Ok(None);
        }
        let label = text_of(subscription.get("label")).unwrap_or_default();
        let Some(entry) = connectors.get(&label) else { return Ok(None) };
        let is_live = text_of(subscription.get("owner")) == Some(owner_of(entry)?)
            && number_of(subscription.get("refreshBeforeMs")).is_some_and(|time| time >= self.now());
        Ok(is_live.then_some(subscription))
    }
}

fn empty_store() -> Lossless {
    object(&[
        ("schema", Lossless::Number(1.0)),
        ("subscriptions", Lossless::Object(Default::default())),
        ("notified", Lossless::Object(Default::default())),
    ])
}

fn clean_store(value: &Lossless) -> Lossless {
    let Lossless::Object(map) = value else { return empty_store() };
    if number_of(map.get(&Units::from("schema"))) != Some(1.0) {
        return empty_store();
    }
    let group = |name: &str| map.get(&Units::from(name));
    let (Some(Lossless::Object(subscriptions)), Some(Lossless::Object(notified))) =
        (group("subscriptions"), group("notified"))
    else {
        return empty_store();
    };
    let (mut subscriptions, mut notified) = (subscriptions.clone(), notified.clone());
    subscriptions.retain(|id, subscription| id_ok(&id.to_string_lossy()) && valid_subscription(subscription));
    notified.retain(|label, id| {
        label_ok(&label.to_string_lossy()) && number_of(Some(id)).is_some_and(|id| is_safe(id) && id >= 0.0)
    });
    object(&[
        ("schema", Lossless::Number(1.0)),
        ("subscriptions", Lossless::Object(subscriptions)),
        ("notified", Lossless::Object(notified)),
    ])
}

fn object(entries: &[(&str, Lossless)]) -> Lossless {
    Lossless::Object(entries.iter().map(|(key, value)| (Units::from(*key), value.clone())).collect())
}

fn text_of(value: Option<&Lossless>) -> Option<String> {
    match value {
        Some(Lossless::String(units)) => Some(units.to_string_lossy()),
        _ => None,
    }
}

fn number_of(value: Option<&Lossless>) -> Option<f64> {
    match value {
        Some(Lossless::Number(value)) => Some(*value),
        _ => None,
    }
}

fn empty_arguments(value: Option<&Lossless>) -> bool {
    match value {
        None | Some(Lossless::Null) => true,
        Some(Lossless::Object(map)) => map.is_empty(),
        _ => false,
    }
}

fn label_ok(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 32
        && label.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn id_ok(id: &str) -> bool {
    id.starts_with("sub_") && id.len() == 36 && lower_hex(&id[4..])
}

fn lower_hex(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_safe(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

fn valid_subscription(value: &Lossless) -> bool {
    let Lossless::Object(map) = value else { return false };
    let text = |key: &str| text_of(map.get(&Units::from(key)));
    // As in the baseline, a pattern also takes a number or a list with one text. Such an entry belongs to no account and is dropped on the next prune (D-121).
    let tested = |key: &str| connector::tested_text(map.get(&Units::from(key))).unwrap_or_default();
    label_ok(&tested("label"))
        && tested("owner").len() == 64
        && lower_hex(&tested("owner"))
        && text("name").as_deref() == Some(INBOX_EVENT_NAME)
        && matches!(map.get(&Units::from("url")), Some(Lossless::String(_)))
        && text("secret").is_some_and(|secret| valid_webhook_secret(&secret))
        && number_of(map.get(&Units::from("refreshBeforeMs"))).is_some_and(is_safe)
}

fn child<'a>(store: &'a Lossless, group: &str, key: &str) -> Option<&'a Lossless> {
    store.get(group)?.get(key)
}

fn has_key(store: &Lossless, group: &str, key: &str) -> bool {
    child(store, group, key).is_some()
}

fn insert_child(store: &mut Lossless, group: &str, key: &str, value: Lossless) {
    let Lossless::Object(map) = store else { return };
    let Some(Lossless::Object(inner)) = map.get_mut(&Units::from(group)) else { return };
    inner.insert(Units::from(key), value);
}

fn remove_child(store: &mut Lossless, group: &str, key: &str) {
    let Lossless::Object(map) = store else { return };
    let Some(Lossless::Object(inner)) = map.get_mut(&Units::from(group)) else { return };
    inner.shift_remove(&Units::from(key));
}

fn number_child(store: &Lossless, group: &str, key: &str) -> Option<f64> {
    number_of(child(store, group, key))
}

fn count_of(store: &Lossless, label: &str, owner: &str, now_ms: f64) -> usize {
    let Some(Lossless::Object(map)) = store.get("subscriptions") else { return 0 };
    map.values()
        .filter(|subscription| {
            text_of(subscription.get("label")).as_deref() == Some(label)
                && text_of(subscription.get("owner")).as_deref() == Some(owner)
                && number_of(subscription.get("refreshBeforeMs")).unwrap_or(0.0) >= now_ms
        })
        .count()
}

fn subscription_ids(store: &Lossless, label: &str) -> Vec<String> {
    let Some(Lossless::Object(map)) = store.get("subscriptions") else { return Vec::new() };
    map.iter()
        .filter(|(_, subscription)| text_of(subscription.get("label")).as_deref() == Some(label))
        .map(|(id, _)| id.to_string_lossy())
        .collect()
}

fn subscription_labels(store: &Lossless) -> Vec<String> {
    let Some(Lossless::Object(map)) = store.get("subscriptions") else { return Vec::new() };
    let mut labels = Vec::new();
    for subscription in map.values() {
        if let Some(label) = text_of(subscription.get("label"))
            && !labels.contains(&label)
        {
            labels.push(label);
        }
    }
    labels
}

/// Deletes the subscriptions whose label is gone, whose label has a new URL secret, whose time is over, or whose callback is no longer allowed (the
/// store is a file, and the host list can change), and the marks of labels that are gone.
fn prune(store: &mut Lossless, connectors: &Lossless, now_ms: f64, hosts: &[String]) -> Result<(), EventsError> {
    for id in keys_of(store, "subscriptions") {
        let Some(subscription) = child(store, "subscriptions", &id) else { continue };
        let entry = connectors.get(&text_of(subscription.get("label")).unwrap_or_default());
        let is_live = match entry {
            None => false,
            Some(entry) => {
                text_of(subscription.get("owner")) == Some(owner_of(entry)?)
                    && number_of(subscription.get("refreshBeforeMs")).is_some_and(|time| time >= now_ms)
                    && callback_allowed(&text_of(subscription.get("url")).unwrap_or_default(), hosts)
            }
        };
        if !is_live {
            remove_child(store, "subscriptions", &id);
        }
    }
    for label in keys_of(store, "notified") {
        if connectors.get(&label).is_none() {
            remove_child(store, "notified", &label);
        }
    }
    Ok(())
}

fn keys_of(store: &Lossless, group: &str) -> Vec<String> {
    match store.get(group) {
        Some(Lossless::Object(map)) => map.keys().map(|key| key.to_string_lossy()).collect(),
        _ => Vec::new(),
    }
}

fn signed_headers(secret: &str, webhook_id: &str, id: &str, body: &str, now_ms: f64) -> Vec<(&'static str, String)> {
    let timestamp = format!("{}", (now_ms / 1000.0).floor() as i64);
    vec![
        ("content-type", "application/json".into()),
        ("webhook-id", webhook_id.into()),
        ("webhook-timestamp", timestamp.clone()),
        ("webhook-signature", sign_webhook(secret, webhook_id, &timestamp, body)),
        ("X-MCP-Subscription-Id", id.into()),
    ]
}
