//! Proxy rows, placeholder processes, stale-row cleanup, and serialized row updates (`bridge/src/relay.ts`).

use std::cell::{Cell, RefCell};
use std::future::{Future as _, poll_fn, ready};
use std::io;
use std::pin::pin;
use std::rc::Rc;
use std::sync::LazyLock;
use std::task::{Context, Poll, Waker};

use asb_core::folder::read_dir_sorted;
use asb_core::js::{self, Lossless, Units};
use asb_core::path::join;
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::strip_windows_verbatim_path;
use asb_core::process::{pid_error, random_hex, random_uuid};
use asb_core::program::log_error;
use asb_core::runtime_text::{bun, uninterrupted};
use asb_core::safe_file::write_new_file;
use indexmap::IndexMap;
use regex::Regex;
use tokio::process::{Child, ChildStdin};
use tokio::sync::Mutex;
use tokio::task::spawn_local;

use super::plan::{RemoteAgent, RemotePeer, ReverseNeed, phone_name, proxy_name, row_key};
use super::receipts::{EXACT_IDS, ExactEntry};
use crate::host::LocalFuture;
use crate::peer::{
    Frame, Inbox, Peer, inbox, is_connector_name, peer_address, peers, remove_peer_key, socket_path, write_peer_key,
};
use crate::placeholder::{placeholder_command, spawn_placeholder};
use crate::platform::{key_name, owned_json, pid_domain, private_directory, process_start, rename, unlink};
use crate::zod::{self, Field, Schema, number_of, pattern, text_of};

const MAX_ROW_BYTES: u64 = 256 * 1024;
const MAX_UNIX_SOCKET_BYTES: usize = 103;

/// Validated sender metadata from `POST /deliver` or `POST /deliver-bound`.
#[derive(Clone, Debug)]
pub struct DeliverSender {
    pub machine_id: String,
    pub session_id: String,
    pub name: Units,
    pub mode: String,
    pub agent: RemoteAgent,
}

/// One live proxy row owned by the relay.
pub struct Row {
    pub key: String,
    pub home: String,
    pub peer: RemotePeer,
    pub path: String,
    pub key_path: Option<String>,
    pub address: String,
    pub inbox: Option<Inbox>,
    pub child: Option<Placeholder>,
    pub pid: u32,
    pub proc_start: String,
    pub name: String,
    pub status: Units,
    pub session_id: String,
    pub messaging_socket_path: String,
    pub started_at: f64,
    pub pid_domain: Option<String>,
}

impl Row {
    /// Returns a `Peer` snapshot of this row's registry fields (used by `phone_input_frame`).
    pub fn as_peer(&self) -> Peer {
        Peer {
            pid: self.pid,
            session_id: self.session_id.clone(),
            messaging_socket_path: self.messaging_socket_path.clone(),
            name: Units::from(self.name.as_str()),
            cwd: Units::from(""),
            status: self.status.clone(),
            proc_start: Some(self.proc_start.clone()),
            entrypoint: Some("asb-relay".into()),
            started_at: Some(self.started_at),
            peer_features: Vec::new(),
            bridge_session_id: None,
            opencode_session_id: None,
            agy_conversation_id: None,
            host_session_id: None,
        }
    }

    fn record_json(&self, status_updated_at: f64) -> String {
        let mut map = IndexMap::new();
        map.insert(Units::from("pid"), Lossless::Number(f64::from(self.pid)));
        map.insert(Units::from("sessionId"), Units::from(self.session_id.as_str()).into());
        map.insert(Units::from("cwd"), Units::from("").into());
        map.insert(Units::from("name"), Units::from(self.name.as_str()).into());
        map.insert(Units::from("startedAt"), Lossless::Number(self.started_at));
        map.insert(Units::from("procStart"), Units::from(self.proc_start.as_str()).into());
        map.insert(Units::from("peerProtocol"), Lossless::Number(1.0));
        if let Some(ref d) = self.pid_domain {
            map.insert(Units::from("pidDomain"), Units::from(d.as_str()).into());
        }
        map.insert(Units::from("kind"), Units::from("interactive").into());
        map.insert(Units::from("entrypoint"), Units::from("asb-relay").into());
        map.insert(Units::from("messagingSocketPath"), Units::from(self.messaging_socket_path.as_str()).into());
        map.insert(Units::from("status"), self.status.clone().into());
        map.insert(Units::from("statusUpdatedAt"), Lossless::Number(status_updated_at));
        map.insert(Units::from("peerFeatures"), Lossless::Array(Vec::new()));
        js::stringify_lossless(&Lossless::Object(map))
    }
}

/// Callback invoked for each frame received on a proxy row's inbox socket.
pub type FrameHandler = Rc<dyn Fn(Rc<RefCell<Row>>, Frame)>;

/// Reads live local peers of `home`, returning empty on any error (BRR-119).
pub fn live_peers(home: &str) -> Vec<Peer> {
    peers(home).unwrap_or_default()
}

/// Checks if a PID is alive; on Unix `EPERM` counts as alive (BRR-103).
fn pid_alive_including_eperm(pid: u32) -> bool {
    pid_error(pid).is_none_or(|code| code == "EPERM")
}

/// Removes stale `asb-relay` rows left by a previous relay whose placeholder exited (BRR-101..103).
pub async fn remove_stale_rows(home: &str, platform: Platform) {
    static ROW_FILE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[1-9][0-9]*\.json$"));
    static STALE_SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![
            ("pid", Field::Needed(zod::positive_int())),
            ("entrypoint", Field::Needed(zod::literal("asb-relay"))),
            ("procStart", Field::Needed(zod::text())),
            ("messagingSocketPath", Field::Needed(zod::text())),
        ])
    });

    let directory = join(&[home, "sessions"]);
    let Ok(files) = read_dir_sorted(&directory) else { return };
    for file in files {
        if !ROW_FILE.is_match(&file) {
            continue;
        }
        let path = join(&[&directory, &file]);
        let Ok(raw) = owned_json(&path, MAX_ROW_BYTES, platform) else { continue };
        let Some(row) = STALE_SCHEMA.fit(&raw) else { continue };
        let Some(pid_f) = number_of(&row, "pid") else { continue };
        let pid = pid_f as u32;
        if file != format!("{pid}.json") {
            continue;
        }
        let Some(proc_start) = text_of(&row, "procStart") else { continue };
        let Some(sock) = text_of(&row, "messagingSocketPath") else { continue };
        if pid_alive_including_eperm(pid) && process_start(pid).await.ok().as_deref() == Some(proc_start.as_str()) {
            continue;
        }
        // Only remove the key file if the row file was actually deleted (matches unlinkSync throwing first in 1.26.0).
        if unlink(&path).is_ok() {
            remove_peer_key(&join(&[&directory, &key_name(pid, &sock)]), &proc_start);
        }
    }
}

/// Finds the verified live non-relay local session that owns `from` in `home` (BRR-156).
pub async fn find_sender(home: &str, from: &str) -> Option<Peer> {
    for peer in live_peers(home) {
        if peer.is_relay() {
            continue;
        }
        let Some(ref expected_start) = peer.proc_start else { continue };
        if expected_start.is_empty() || peer_address(&peer.messaging_socket_path) != from {
            continue;
        }
        if process_start(peer.pid).await.ok().as_deref() == Some(expected_start.as_str()) {
            return Some(peer);
        }
    }
    None
}

/// Removes all `*.sock` files in `relay_dir`. Propagates an error when `relay_dir` itself cannot be read (BRR-099, BRR-362).
pub fn remove_sockets(relay_dir: &str) -> io::Result<()> {
    for file in read_dir_sorted(relay_dir)? {
        if file.ends_with(".sock") {
            let _ = unlink(&join(&[relay_dir, &file]));
        }
    }
    Ok(())
}

/// The placeholder of a row. Its drop closes the input and ends it at once: the relay can end directly after that.
pub struct Placeholder {
    _input: Option<ChildStdin>,
    child: Rc<RefCell<Child>>,
}

impl Placeholder {
    fn start(command: &[String], env: &Env) -> io::Result<(u32, Self)> {
        let mut child = spawn_placeholder(command, env)?;
        let pid = child.id().ok_or_else(|| io::Error::other("The placeholder has no ID."))?;
        let input = child.stdin.take();
        let child = Rc::new(RefCell::new(child));
        let waiting = child.clone();
        // An ended program that nobody waits for keeps its PID and start time, and its row would stay live.
        spawn_local(poll_fn(move |context| {
            let mut child = waiting.borrow_mut();
            pin!(child.wait()).poll(context).map(drop)
        }));
        Ok((pid, Self { _input: input, child }))
    }
}

impl Drop for Placeholder {
    fn drop(&mut self) {
        let _ = self.child.borrow_mut().start_kill();
    }
}

/// Mutable state of all proxy rows, remote peer list, reverse needs, and exact IDs owned by one relay instance.
pub struct RowStore {
    pub relay_dir: String,
    pub platform: Platform,
    pub placeholder_env: Env,
    pub closing: Rc<Cell<bool>>,
    /// FIFO async lock serializing all row mutations.
    pub queue: Mutex<()>,
    pub remote: RefCell<Vec<RemotePeer>>,
    pub rows: RefCell<IndexMap<String, Rc<RefCell<Row>>>>,
    pub needs: RefCell<IndexMap<String, ReverseNeed>>,
    pub exact_ids: RefCell<IndexMap<String, ExactEntry>>,
}

impl RowStore {
    pub fn new(relay_dir: String, platform: Platform, placeholder_env: Env, closing: Rc<Cell<bool>>) -> Self {
        Self {
            relay_dir,
            platform,
            placeholder_env,
            closing,
            queue: Mutex::new(()),
            remote: RefCell::new(Vec::new()),
            rows: RefCell::new(IndexMap::new()),
            needs: RefCell::new(IndexMap::new()),
            exact_ids: RefCell::new(IndexMap::new()),
        }
    }

    /// Keeps an exact send ID, moving an existing ID to the end and evicting the oldest past `EXACT_IDS` (BRR-186).
    pub fn keep_exact(&self, id: String, entry: ExactEntry) {
        let mut map = self.exact_ids.borrow_mut();
        map.shift_remove(&id);
        map.insert(id, entry);
        while map.len() > EXACT_IDS {
            map.shift_remove_index(0);
        }
    }

    /// Creates one proxy row (placeholder process, inbox socket, optional Windows key file, and `<pid>.json`).
    pub async fn add_row(&self, home: &str, peer: RemotePeer, on_frame: &FrameHandler) -> io::Result<Rc<RefCell<Row>>> {
        let sessions = join(&[home, "sessions"]);
        bun::create_private_dir(&sessions)?;
        let real_path = uninterrupted(|| std::fs::canonicalize(&sessions))?;
        let real = strip_windows_verbatim_path(&real_path.to_string_lossy());
        private_directory(&real, self.platform)?;

        let cmd = placeholder_command(self.platform, &self.placeholder_env);
        let (pid, child) = Placeholder::start(&cmd, &self.placeholder_env)?;

        let mut child_opt = Some(child);
        let mut key_path: Option<String> = None;
        let mut proc_start = String::new();
        let mut inbox_opt: Option<Inbox> = None;

        let result: io::Result<Rc<RefCell<Row>>> = async {
            proc_start = process_start(pid).await?;
            let sock_name = format!("{pid}.sock");
            if !self.platform.is_windows() && join(&[&self.relay_dir, &sock_name]).len() > MAX_UNIX_SOCKET_BYTES {
                return Err(io::Error::other("The relay socket path is too long."));
            }
            let token = self.platform.is_windows().then(|| random_hex(16));
            let row_slot: Rc<RefCell<Option<Rc<RefCell<Row>>>>> = Rc::new(RefCell::new(None));
            let slot_cb = Rc::clone(&row_slot);
            let handler = Rc::clone(on_frame);
            // Never return Err from the inbox callback (part-5a.md section 4): drop frames before row is ready (BRR-366).
            let socket = inbox(
                &self.relay_dir,
                move |frame| {
                    if let Some(row) = slot_cb.borrow().as_ref().cloned() {
                        handler(row, frame);
                    }
                    Ok(())
                },
                Some(&sock_name),
                token.as_deref(),
            )?;
            let address = socket.address.clone();
            let messaging_socket_path = socket_path(&address)?;
            inbox_opt = Some(socket);
            if let Some(ref tok) = token {
                key_path = Some(write_peer_key(&real, pid, &messaging_socket_path, tok, &proc_start)?);
            }
            let now = js::now_ms() as f64;
            let domain = pid_domain(self.platform);
            let existing_peers = live_peers(home);
            let taken: Vec<String> = existing_peers.iter().map(|p| p.name.to_string_lossy()).collect();
            let taken_refs: Vec<&str> = taken.iter().map(String::as_str).collect();
            let name = if peer.agent == RemoteAgent::Phone {
                let raw_name = peer.name.to_string_lossy();
                let base = if is_connector_name(&raw_name) { raw_name.as_str() } else { "user" };
                phone_name(taken_refs, base)
            } else {
                proxy_name(&peer.machine_name.to_string_lossy(), &peer.name.to_string_lossy(), taken_refs)
            };
            let path = join(&[&real, &format!("{pid}.json")]);
            let key = row_key(home, &peer.machine_id, &peer.session_id);
            let mut row = Row {
                key: key.clone(),
                home: home.to_owned(),
                session_id: peer.session_id.clone(),
                status: peer.status.clone(),
                peer,
                path: path.clone(),
                key_path: None,
                address,
                inbox: None,
                child: None,
                pid,
                proc_start: proc_start.clone(),
                name,
                messaging_socket_path,
                started_at: now,
                pid_domain: domain,
            };
            // Write the row file BEFORE moving key_path/inbox_opt/child_opt into Row so any write failure cleans all up.
            write_new_file(&path, row.record_json(now).as_bytes(), 0o600)?;
            row.key_path = key_path.take();
            row.inbox = inbox_opt.take();
            row.child = child_opt.take();
            let row = Rc::new(RefCell::new(row));
            row_slot.replace(Some(Rc::clone(&row)));
            self.rows.borrow_mut().insert(key, Rc::clone(&row));
            Ok(row)
        }
        .await;

        match result {
            Ok(row) => Ok(row),
            Err(err) => {
                if let Some(kp) = key_path {
                    remove_peer_key(&kp, &proc_start);
                }
                if let Some(sock) = inbox_opt {
                    let _ = sock.close().await;
                }
                drop(child_opt);
                Err(err)
            }
        }
    }

    /// Removes one proxy row, invalidating its exact IDs without letting them fall back to legacy (BRR-155, BRR-187).
    pub async fn remove_row(&self, row: Rc<RefCell<Row>>) {
        static CHECK: LazyLock<Schema> = LazyLock::new(|| {
            Schema::Object(vec![("pid", Field::Needed(zod::positive_int())), ("procStart", Field::Needed(zod::text()))])
        });

        let (key, path, key_path, pid, proc_start, sock_path, inbox, child) = {
            let mut r = row.borrow_mut();
            (
                r.key.clone(),
                r.path.clone(),
                r.key_path.clone(),
                r.pid,
                r.proc_start.clone(),
                r.messaging_socket_path.clone(),
                r.inbox.take(),
                r.child.take(),
            )
        };
        self.rows.borrow_mut().shift_remove(&key);
        for entry in self.exact_ids.borrow_mut().values_mut() {
            if entry.row_key == key {
                entry.row_key.clear();
            }
        }
        if let Ok(raw) = owned_json(&path, MAX_ROW_BYTES, self.platform)
            && let Some(cur) = CHECK.fit(&raw)
            && number_of(&cur, "pid") == Some(f64::from(pid))
            && text_of(&cur, "procStart").as_deref() == Some(proc_start.as_str())
        {
            let _ = unlink(&path);
        }
        if let Some(kp) = key_path {
            remove_peer_key(&kp, &proc_start);
        }
        if let Some(ib) = inbox {
            let _ = ib.close().await;
        }
        let _ = unlink(&sock_path);
        drop(child);
    }

    /// Removes all currently active proxy rows in order.
    pub async fn remove_all_rows(&self) {
        let all: Vec<Rc<RefCell<Row>>> = self.rows.borrow().values().cloned().collect();
        for row in all {
            self.remove_row(row).await;
        }
    }

    /// The removal of all rows at the stop. It has its place in the queue at once, and nobody gets one after it. So a message that comes after the
    /// stop has no reply, as in 1.26.0, and the engine does not take it as not sent.
    pub fn begin_last_removal(self: &Rc<Self>) -> LocalFuture<'static, ()> {
        let store = Rc::clone(self);
        let mut removal: LocalFuture<'static, ()> = Box::pin(async move {
            std::mem::forget(store.queue.lock().await);
            store.remove_all_rows().await;
        });
        match removal.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(()) => Box::pin(ready(())),
            Poll::Pending => removal,
        }
    }

    /// Updates a row's status in memory first, then atomically rewrites its file (baseline-bugs.md:371, BRR-153).
    pub fn set_status(&self, row: &Rc<RefCell<Row>>, status: Units) -> io::Result<()> {
        let now = js::now_ms() as f64;
        let (path, body) = {
            let mut r = row.borrow_mut();
            r.status = status;
            (r.path.clone(), r.record_json(now))
        };
        let temporary = format!("{path}.{}.tmp", random_uuid());
        write_new_file(&temporary, body.as_bytes(), 0o600)?;
        rename(&temporary, &path)
    }

    /// Applies `plan` inside the serialized queue: removes unneeded rows first, then adds/updates in plan order (BRR-138, BRR-140).
    pub async fn apply(&self, plan: IndexMap<String, Vec<RemotePeer>>, on_frame: &FrameHandler) {
        if self.closing.get() {
            return;
        }
        let mut wanted: IndexMap<String, (String, RemotePeer)> = IndexMap::new();
        for (home, list) in plan {
            for peer in list {
                let key = row_key(&home, &peer.machine_id, &peer.session_id);
                wanted.insert(key, (home.clone(), peer));
            }
        }
        let stale: Vec<Rc<RefCell<Row>>> =
            self.rows.borrow().values().filter(|r| !wanted.contains_key(&r.borrow().key)).cloned().collect();
        for row in stale {
            self.remove_row(row).await;
        }
        for (key, (home, peer)) in wanted {
            let existing = self.rows.borrow().get(&key).cloned();
            let res: io::Result<()> = match existing {
                None => self.add_row(&home, peer, on_frame).await.map(|_| ()),
                Some(row) => {
                    let status_changed = {
                        let mut r = row.borrow_mut();
                        let changed = r.status != peer.status;
                        r.peer = peer.clone();
                        changed
                    };
                    if status_changed { self.set_status(&row, peer.status) } else { Ok(()) }
                }
            };
            if res.is_err() {
                log_error("ASB relay: cannot write a proxy row.");
            }
        }
    }

    /// Creates or refreshes the reverse row for `sender` in `home`, reading `self.remote` inside the queue (BRR-134, BRR-198..200, baseline-bugs.md:370).
    pub async fn reverse_row(
        &self,
        home: &str,
        sender: &DeliverSender,
        on_frame: &FrameHandler,
    ) -> io::Result<Rc<RefCell<Row>>> {
        let _turn = self.queue.lock().await;
        let key = row_key(home, &sender.machine_id, &sender.session_id);
        let peer = {
            let remote = self.remote.borrow();
            let listed = remote.iter().find(|p| p.machine_id == sender.machine_id && p.session_id == sender.session_id);
            let machine_name = remote
                .iter()
                .find(|p| p.machine_id == sender.machine_id)
                .map(|p| p.machine_name.clone())
                .unwrap_or_else(|| {
                    let prefix = &sender.machine_id[..sender.machine_id.len().min(8)];
                    Units::from(prefix)
                });
            match listed {
                Some(p) if sender.agent == RemoteAgent::Phone => {
                    RemotePeer { name: sender.name.clone(), agent: RemoteAgent::Phone, ..p.clone() }
                }
                Some(p) => p.clone(),
                None => RemotePeer {
                    machine_id: sender.machine_id.clone(),
                    machine_name,
                    online: true,
                    session_id: sender.session_id.clone(),
                    name: sender.name.clone(),
                    agent: sender.agent,
                    status: Units::from("idle"),
                    remote_control: false,
                },
            }
        };
        // baseline-bugs.md:370: saves new sender data BEFORE checking sender type change.
        self.needs.borrow_mut().insert(
            key.clone(),
            ReverseNeed {
                home: home.to_owned(),
                machine_id: sender.machine_id.clone(),
                session_id: sender.session_id.clone(),
                at_ms: js::now_ms() as f64,
                peer: peer.clone(),
                agy_phone_until: None,
            },
        );
        if let Some(existing) = self.rows.borrow().get(&key).cloned() {
            if (existing.borrow().peer.agent == RemoteAgent::Phone) != (sender.agent == RemoteAgent::Phone) {
                return Err(io::Error::other("Sender type changed."));
            }
            return Ok(existing);
        }
        if self.closing.get() {
            return Err(io::Error::other("The relay is stopping."));
        }
        self.add_row(home, peer, on_frame).await
    }
}
