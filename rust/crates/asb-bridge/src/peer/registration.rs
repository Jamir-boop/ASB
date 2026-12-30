//! The registry row and the key file of a receiver.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::LazyLock;

use asb_core::js::{self, Lossless, Units};
use asb_core::path::join;
use asb_core::platform::{Platform, current_env};
use asb_core::platform_paths::strip_windows_verbatim_path;
use asb_core::process::{random_hex, random_uuid};
use asb_core::runtime_text::{SystemCall as _, uninterrupted};
use asb_core::safe_file::{create_private_dir, write_new_file};
use indexmap::IndexMap;
use serde_json::json;

use super::frame::socket_path;
use super::registry::{MAX_ROW_BYTES, codex_name_base, peers, unique_name};
use crate::platform::{key_name, owned_json, pid_domain, private_directory, process_start, rename, unlink};
use crate::zod::{self, Field, Schema, text_of};

const MAX_KEY_BYTES: u64 = 4096;

/// Writes the key file of a row, and gives its path. Claude on Windows reads the token from it and sends it as the `auth` line.
pub fn write_peer_key(
    sessions: &str,
    pid: u32,
    socket_path: &str,
    peer_token: &str,
    proc_start: &str,
) -> io::Result<String> {
    let path = join(&[sessions, &key_name(pid, socket_path)]);
    let temporary = format!("{path}.tmp.{}", random_hex(8));
    let mut key = json!({ "peerToken": peer_token, "procStart": proc_start });
    if let Some(domain) = pid_domain(Platform::CURRENT) {
        key["pidDomain"] = domain.into();
    }
    write_new_file(&temporary, js::stringify(&key).as_bytes(), 0o600)?;
    rename(&temporary, &path)?;
    Ok(path)
}

/// Deletes a key file that still belongs to this process: a new process with the same PID writes its own key under the same name.
pub fn remove_peer_key(path: &str, proc_start: &str) {
    static KEY: LazyLock<Schema> = LazyLock::new(|| Schema::Object(vec![("procStart", Field::Needed(zod::text()))]));
    let key = owned_json(path, MAX_KEY_BYTES, Platform::CURRENT).ok().and_then(|key| KEY.fit(&key));
    if key.is_some_and(|key| key.get("procStart") == Some(&Units::from(proc_start).into())) {
        let _ = unlink(path);
    }
}

/// Deletes the row and the key file of a receiver that was killed. Another process that has the row now keeps it.
pub fn remove_receiver_files(config_dir: &str, pid: u32, proc_start: &str) {
    let path = join(&[config_dir, "sessions", &format!("{pid}.json")]);
    let schema = Schema::Object(vec![
        ("pid", Field::Needed(zod::literal(pid))),
        ("procStart", Field::Needed(zod::literal(proc_start))),
        ("messagingSocketPath", Field::Needed(zod::text())),
    ]);
    let row = owned_json(&path, MAX_ROW_BYTES, Platform::CURRENT).ok().and_then(|row| schema.fit(&row));
    let socket = row.and_then(|row| text_of(&row, "messagingSocketPath"));
    if let Some(socket) = socket
        && unlink(&path).is_ok()
    {
        remove_peer_key(&join(&[config_dir, "sessions", &key_name(pid, &socket)]), proc_start);
    }
}

/// Deletes the rows of dead receivers of this task (`None`: of each task) whose PID another process has now. That process gets no signal. Only a start time that was read
/// and differs proves that the receiver is gone: on Windows, the read can fail for a live process.
pub async fn remove_stale_receivers(config_dir: &str, thread_id: Option<&str>, entrypoint: &str) -> io::Result<()> {
    for row in peers(config_dir)? {
        let Some(known) = row.proc_start.filter(|start| !start.is_empty()) else { continue };
        if thread_id.is_none_or(|id| row.session_id == id)
            && row.entrypoint.as_deref() == Some(entrypoint)
            && process_start(row.pid).await.is_ok_and(|started| started != known)
        {
            remove_receiver_files(config_dir, row.pid, &known);
        }
    }
    Ok(())
}

/// Gives the base name of a row from its folder and its session ID.
pub type NameBase = Rc<dyn Fn(&str, &str) -> String>;

/// The process that a row names.
#[derive(Clone)]
pub struct RegisterIdentity {
    pub pid: u32,
    /// `None` reads it.
    pub proc_start: Option<String>,
    /// `None` is Codex.
    pub entrypoint: Option<String>,
    /// `None` is the rule of Codex.
    pub name_base: Option<NameBase>,
    /// More keys for the end of the row. A key that the row has already keeps its place and gets this value.
    pub extra: IndexMap<Units, Lossless>,
}

impl RegisterIdentity {
    pub fn new(pid: u32) -> Self {
        Self { pid, proc_start: None, entrypoint: None, name_base: None, extra: IndexMap::new() }
    }
}

/// The row of a receiver while it lives.
pub struct Registration {
    pub peer_token: Option<String>,
    config_dir: String,
    session_id: String,
    cwd: String,
    path: String,
    key_path: Option<String>,
    proc_start: String,
    name_of: NameBase,
    base: RefCell<String>,
    record: RefCell<IndexMap<Units, Lossless>>,
}

fn now() -> Lossless {
    Lossless::Number(js::now_ms() as f64)
}

/// Writes the row of a receiver, and its key file when it has a token. Windows always has one.
pub async fn register(
    config_dir: &str,
    session_id: &str,
    address: &str,
    cwd: &str,
    status: &str,
    peer_token: Option<String>,
    identity: RegisterIdentity,
) -> io::Result<Registration> {
    let peer_token = peer_token.or_else(|| cfg!(windows).then(|| random_hex(16)));
    let sessions = join(&[config_dir, "sessions"]);
    create_private_dir(&sessions)?;
    let directory = uninterrupted(|| std::fs::canonicalize(&sessions)).with_path("lstat", &sessions)?;
    let directory = strip_windows_verbatim_path(&directory.to_string_lossy());
    private_directory(&directory, Platform::CURRENT)?;
    let RegisterIdentity { pid, proc_start, entrypoint, name_base, extra } = identity;
    let name_of =
        name_base.unwrap_or_else(|| Rc::new(|cwd, session_id| codex_name_base(&current_env(), cwd, session_id)));
    let path = join(&[&directory, &format!("{pid}.json")]);
    let base = name_of(cwd, session_id);
    let name = unique_name(config_dir, &base, session_id)?;
    let started_at = now();
    let proc_start = match proc_start {
        Some(start) => start,
        None => process_start(pid).await?,
    };
    let text = |text: &str| Lossless::from(Units::from(text));
    let mut fields = vec![
        ("pid", Lossless::Number(f64::from(pid))),
        ("sessionId", text(session_id)),
        ("cwd", text(cwd)),
        ("name", text(&name)),
        ("startedAt", started_at),
        ("procStart", text(&proc_start)),
        ("peerProtocol", Lossless::Number(1.0)),
    ];
    fields.extend(pid_domain(Platform::CURRENT).map(|domain| ("pidDomain", text(&domain))));
    fields.extend([
        ("kind", text("interactive")),
        ("entrypoint", text(entrypoint.as_deref().unwrap_or("codex-asb-bridge"))),
        ("messagingSocketPath", text(&socket_path(address)?)),
        ("status", text(status)),
        ("statusUpdatedAt", now()),
        ("peerFeatures", json!(["notify_idle", "phone-input"]).into()),
    ]);
    let mut record: IndexMap<Units, Lossless> = fields.into_iter().map(|(key, value)| (key.into(), value)).collect();
    record.extend(extra);
    let record = Lossless::Object(record);
    let row_text = |key| text_of(&record, key).unwrap_or_default();
    let (proc_start, socket) = (row_text("procStart"), row_text("messagingSocketPath"));
    let key_path = match peer_token.as_deref().filter(|token| !token.is_empty()) {
        Some(token) => Some(write_peer_key(&directory, pid, &socket, token, &proc_start)?),
        None => None,
    };
    if let Err(error) = write_new_file(&path, js::stringify_lossless(&record).as_bytes(), 0o600) {
        if let Some(key_path) = &key_path {
            remove_peer_key(key_path, &proc_start);
        }
        return Err(error);
    }
    let Lossless::Object(record) = record else { unreachable!("it is the object of above") };
    Ok(Registration {
        peer_token,
        config_dir: config_dir.to_owned(),
        session_id: session_id.to_owned(),
        cwd: cwd.to_owned(),
        path,
        key_path,
        proc_start,
        name_of,
        base: base.into(),
        record: record.into(),
    })
}

impl Registration {
    /// The row is still the one of this receiver. An agent sees the text of a refused row (`inbox`).
    fn check(&self) -> io::Result<()> {
        static ROW: LazyLock<Schema> = LazyLock::new(|| {
            Schema::Object(vec![("sessionId", Field::Needed(zod::uuid())), ("procStart", Field::Needed(zod::text()))])
        });
        let row = ROW.parse(Some(&owned_json(&self.path, MAX_ROW_BYTES, Platform::CURRENT)?))?;
        let is = |key, text: &str| row.get(key) == Some(&Units::from(text).into());
        if is("sessionId", &self.session_id) && is("procStart", &self.proc_start) {
            Ok(())
        } else {
            Err(io::Error::other("Receiver registration changed"))
        }
    }

    /// Deletes the row, and the key file also when the row is not the own one.
    pub fn close(&self) -> io::Result<()> {
        let result = self.check().and_then(|()| unlink(&self.path));
        if let Some(key_path) = &self.key_path {
            remove_peer_key(key_path, &self.proc_start);
        }
        result
    }

    /// Writes a new status. A new task gets its title in its first turn, so the name also changes, but only with its base: the last part stays.
    pub fn update(&self, status: &str, renamed: bool) -> io::Result<()> {
        self.check()?;
        let status = Lossless::from(Units::from(status));
        let mut record = self.record.borrow_mut();
        let is_new = record.get(&Units::from("status")) != Some(&status);
        if !is_new && !renamed {
            return Ok(());
        }
        let next = (self.name_of)(&self.cwd, &self.session_id);
        if next != *self.base.borrow() {
            let name = unique_name(&self.config_dir, &next, &self.session_id);
            self.base.replace(next);
            record.insert("name".into(), Units::from(&*name?).into());
        }
        // Before the write: after a failed write, the same status is not written again.
        if is_new {
            record.insert("status".into(), status);
            record.insert("statusUpdatedAt".into(), now());
        }
        let temporary = format!("{}.{}.tmp", self.path, random_uuid());
        let text = js::stringify_lossless(&Lossless::Object(record.clone()));
        drop(record);
        write_new_file(&temporary, text.as_bytes(), 0o600)?;
        rename(&temporary, &self.path)
    }
}
