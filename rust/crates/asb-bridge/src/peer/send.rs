//! Sends to the inbox of a peer.

use std::fmt;
use std::future::pending;
use std::io;
use std::pin::pin;
#[cfg(windows)]
use std::rc::Rc;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::path::join;
use asb_core::platform::Platform;
use asb_core::process::error_code;
use serde_json::json;
use tokio::io::AsyncWriteExt as _;
use tokio::time::{Instant, sleep, timeout_at};

use super::frame::{Frame, FrameKind, serialize_frame};
use super::registry::{Peer, PeerProcess};
use crate::abort::timed_out;
use crate::guard::BurstBudget;
use crate::platform::{check_peer_socket, key_name, owned_json, process_start};
use crate::sockets::{call_error, connect, drain};
use crate::zod::{self, Field, Schema, text_of};

/// `SendRefused`: the text of a send that proves that nothing went out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendRefused {
    pub message: String,
    /// The code of an exact send, for example `target-changed`.
    pub code: Option<&'static str>,
}

impl SendRefused {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None }
    }
}

/// The error of a send. Only `Refused` proves that nothing went out.
#[derive(Debug)]
pub enum SendError {
    Refused(SendRefused),
    Failed(io::Error),
}

impl fmt::Display for SendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refused) => formatter.write_str(&refused.message),
            Self::Failed(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for SendError {}

impl From<SendRefused> for SendError {
    fn from(refused: SendRefused) -> Self {
        Self::Refused(refused)
    }
}

impl From<io::Error> for SendError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

/// The budget of this process for each receiver.
fn send_budget() -> MutexGuard<'static, BurstBudget> {
    static BUDGET: LazyLock<Mutex<BurstBudget>> = LazyLock::new(Mutex::default);
    BUDGET.lock().unwrap_or_else(PoisonError::into_inner)
}

fn budget_key(peer: &Peer) -> String {
    format!("{}:{}", peer.messaging_socket_path, peer.proc_start.as_deref().unwrap_or(""))
}

/// A message that the receiver holds gives its token back, and its later delivery takes it again.
pub fn account_receipt(peer: &Peer, status: &str, previous: &str) {
    let key = budget_key(peer);
    if status == "held" && previous != "held" {
        send_budget().credit(&key, js::now_ms());
    } else if status == "delivered" && previous == "held" {
        send_budget().debit(&key, js::now_ms());
    }
}

/// The tokens of a send. They go back at the end of the scope when nothing was written.
struct Reservation {
    key: String,
    count: usize,
    is_written: bool,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.is_written {
            for _ in 0..self.count {
                send_budget().credit(&self.key, js::now_ms());
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct SendOptions<'a> {
    /// The last check, after the connect and before the first byte. `Ok(false)` ends the send with `Ok(false)`; an error stops it with nothing written.
    pub can_write: Option<&'a dyn Fn() -> io::Result<bool>>,
    /// The time for the connect and the write; 5 s when it is `None`.
    pub timeout: Option<Duration>,
    /// Windows: the bytes go only to the process of the registry row, because any process can serve a free pipe name.
    pub prove: bool,
}

/// Writes frames to the inbox of a peer. After the first byte, an error does not tell if the peer got them.
pub async fn send_frames(
    config_dir: &str,
    peer: &Peer,
    frames: &[Lossless],
    options: SendOptions<'_>,
) -> Result<bool, SendError> {
    let mut lines = String::new();
    for frame in frames {
        lines += &serialize_frame(frame)?;
        lines.push('\n');
    }
    let is_user = |frame: &&Lossless| Frame::parse(frame).is_some_and(|frame| frame.kind == FrameKind::User);
    let users = frames.iter().filter(is_user).count();
    let mut reservation = Reservation { key: budget_key(peer), count: 0, is_written: false };
    while reservation.count < users {
        if !send_budget().reserve(&reservation.key, js::now_ms()) {
            return Err(SendRefused::new("Too many messages to this session just now: its 30-message burst budget is exhausted. Nothing sent; batch the remaining text or wait.").into());
        }
        reservation.count += 1;
    }
    let proc_start = peer.proc_start.as_deref().filter(|start| !start.is_empty());
    if let Some(start) = proc_start
        && process_start(peer.pid).await? != start
    {
        return Err(io::Error::other("Peer process identity changed; list sessions again").into());
    }
    check_peer_socket(&peer.messaging_socket_path, Platform::CURRENT)?;
    if let Some(token) = peer_key(config_dir, &peer.process())? {
        lines = format!("{}\n{lines}", auth_line(&token));
    }
    // One deadline for the connect (or the proof) and the write, so a receiver that stops reading cannot hold the sender.
    let deadline = Instant::now() + options.timeout.unwrap_or(Duration::from_secs(5));
    let can_write = || options.can_write.map_or(Ok(true), |can_write| can_write());
    #[cfg(windows)]
    if options.prove {
        use crate::pipe_proof::{System, pipe_proof};
        let start = proc_start.unwrap_or("");
        let pipe = pipe_proof(&peer.messaging_socket_path, peer.pid, start, &Rc::new(System))?;
        if !can_write()? {
            return Ok(false);
        }
        reservation.is_written = true;
        pipe.write(lines.as_bytes(), deadline).await?;
        sleep(FLUSH).await;
        return Ok(true);
    }
    let connection = connect(&peer.messaging_socket_path, deadline).await?;
    if !can_write()? {
        return Ok(false);
    }
    reservation.is_written = true;
    let (mut reader, mut writer) = tokio::io::split(connection);
    // The baseline also reads all the time, and an error of the connection counts until the end of the flush.
    let mut received = pin!(drain(&mut reader));
    let mut end = None;
    let write = async {
        let bytes = lines.as_bytes();
        let count = writer.write(bytes).await.map_err(|error| call_error("write", &error))?;
        // A connection that ends in the middle of a write: Bun does not end the write, so the send waits for its deadline.
        if writer.write_all(&bytes[count..]).await.is_err() {
            pending::<()>().await;
        }
        Ok::<_, io::Error>(())
    };
    let mut write = pin!(timeout_at(deadline, write));
    let written = loop {
        tokio::select! {
            written = &mut write => break written,
            result = &mut received, if end.is_none() => end = Some(result),
        }
    };
    written.map_err(|_| timed_out())??;
    let mut flush = pin!(sleep(FLUSH));
    loop {
        tokio::select! {
            () = &mut flush => break,
            result = &mut received, if end.is_none() => end = Some(result),
        }
    }
    end.transpose()?;
    let _ = writer.shutdown().await;
    Ok(true)
}

/// Claude's receiver on macOS can lose the last frame when the sender closes at once.
const FLUSH: Duration = Duration::from_millis(150);

pub(crate) fn auth_line(token: &str) -> String {
    js::stringify(&json!({ "type": "auth", "token": token }))
}

/// The token in the key file of a peer. Claude on Windows always writes one; elsewhere a missing file sends without `auth`. An agent sees the texts
/// (`inbox` on Windows).
pub fn peer_key(config_dir: &str, peer: &PeerProcess) -> io::Result<Option<String>> {
    static KEY: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![
            ("peerToken", Field::Needed(zod::matching("^[a-f0-9]{32}$"))),
            ("procStart", Field::Optional(zod::text())),
            ("procStartFt", Field::Optional(zod::text())),
        ])
    });
    let path = join(&[config_dir, "sessions", &key_name(peer.pid, peer.messaging_socket_path)]);
    let key = match owned_json(&path, 4096, Platform::CURRENT) {
        Err(error) if error_code(&error) == "ENOENT" => {
            return if cfg!(windows) {
                Err(io::Error::other("Claude peer key is missing; list sessions again"))
            } else {
                Ok(None)
            };
        }
        key => KEY.parse(Some(&key?))?,
    };
    // Claude Code 2.1.304 on Windows has the start time as `procStartFt`.
    let start = text_of(&key, "procStartFt").or_else(|| text_of(&key, "procStart"));
    if peer.proc_start.is_some_and(|known| !known.is_empty() && start.as_deref() != Some(known)) {
        return Err(io::Error::other("Claude peer key belongs to a different process"));
    }
    Ok(text_of(&key, "peerToken"))
}
