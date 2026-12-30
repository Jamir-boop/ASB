//! The follow mode of the board.

use std::io::{self, Read};
use std::time::Duration;

use asb_core::js;
use asb_core::linux_system::VERSION;
use asb_core::path::resolve_here;
use asb_core::platform::{Env, Platform};
use asb_core::process::{PidState, pid_state};
use asb_core::program;
use asb_engine::instance::{
    QuitMarker, RequestOptions, ServiceRuntime, find_running_service, read_quit_marker, request_instance,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, sleep};

use crate::engine::FindFn;
use crate::service::BoxFuture;

const MAX_LINE: usize = 4096;

/// The engine that the board had, from its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OldEngine {
    pub pid: u32,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowState {
    Alive,
    Quit,
    Moved(ServiceRuntime),
}

impl FollowState {
    fn line(&self) -> String {
        let value = match self {
            Self::Alive => json!({ "state": "alive" }),
            Self::Quit => json!({ "state": "quit" }),
            Self::Moved(next) => {
                json!({ "state": "moved", "url": format!("http://127.0.0.1:{}", next.port),
                "token": next.source_token, "pid": next.pid })
            }
        };
        format!("{}\n", js::stringify(&value))
    }
}

#[derive(Clone, Copy)]
pub struct FollowTools<'a> {
    pub find: FindFn<'a>,
    pub marker: &'a dyn Fn() -> Option<QuitMarker>,
    /// The body of `/api/agent/status`, or `None` when the engine gives none.
    pub status: &'a dyn Fn(ServiceRuntime) -> BoxFuture<'a, Option<Value>>,
    pub pid_state: &'a dyn Fn(u32) -> PidState,
    pub version: &'a str,
    pub root: &'a str,
}

/// After its engine went away, the board asks whether that engine still runs ("alive"), quit ("quit"), or another engine of this package
/// answers ("moved"). Discovery never starts an engine: an update must be able to stop and replace the installed engine.
pub async fn follow_engine(old: &OldEngine, tools: FollowTools<'_>) -> FollowState {
    // A stopping engine closes its streams first and saves its state after that: its PID can live on for a second or more.
    let end = Instant::now() + Duration::from_secs(5);
    while (tools.pid_state)(old.pid) != PidState::Gone {
        if Instant::now() >= end {
            return FollowState::Alive;
        }
        sleep(Duration::from_millis(100)).await;
    }
    let token: String = Sha256::digest(&old.token).iter().map(|byte| format!("{byte:02x}")).collect();
    if (tools.marker)().is_some_and(|marker| marker.token == token) {
        return FollowState::Quit;
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(next) = (tools.find)().await.filter(|next| next.pid != old.pid) {
            let info = (tools.status)(next.clone()).await;
            let is_own = info.is_some_and(|info| is_same_package(&info, tools.version, tools.root));
            return if is_own { FollowState::Moved(next) } else { FollowState::Quit };
        }
        if Instant::now() >= deadline {
            return FollowState::Quit;
        }
        sleep(Duration::from_millis(500)).await;
    }
}

fn is_same_package(info: &Value, version: &str, root: &str) -> bool {
    let is_root = |folder| Some(resolve_here(folder).ok()? == resolve_here(root).ok()?);
    info["appVersion"] == version && info["rootDir"].as_str().and_then(is_root) == Some(true)
}

/// The line {"pid","token"} of the board, at most 4096 bytes.
pub fn read_old_engine(mut input: impl Read) -> Option<OldEngine> {
    let (mut bytes, mut chunk) = (Vec::new(), [0; MAX_LINE]);
    let line = loop {
        let count = input.read(&mut chunk).ok()?;
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            break &bytes[..end];
        }
        if count == 0 || bytes.len() > MAX_LINE {
            break &bytes[..];
        }
    };
    let value = js::parse(&String::from_utf8_lossy((line.len() <= MAX_LINE).then_some(line)?)).ok()?;
    let pid = value["pid"].as_u64().filter(|pid| (1..=2_147_483_647).contains(pid))? as u32;
    let token = value["token"].as_str().filter(|token| !token.is_empty())?.to_owned();
    Some(OldEngine { pid, token })
}

/// `asb --follow`: prints the state as one JSON line; a bad line of the board gives exit code 2.
pub async fn main(env: &Env, home: &str, platform: Platform, root: &str) -> i32 {
    let Some(old) = read_old_engine(io::stdin().lock()) else {
        program::log_error("ASB follow mode needs one JSON line with the engine pid and token on stdin.");
        return 2;
    };
    let find = || -> BoxFuture<'_, _> { Box::pin(find_running_service(env, platform, home)) };
    let status = |runtime: ServiceRuntime| -> BoxFuture<'_, _> {
        Box::pin(async move {
            let reply = request_instance(&runtime, "/api/agent/status", RequestOptions::default()).await.ok()?;
            (reply.status_code == 200).then(|| reply.body.to_value())
        })
    };
    let marker = || read_quit_marker(env, platform, home);
    let tools =
        FollowTools { find: &find, marker: &marker, status: &status, pid_state: &pid_state, version: VERSION, root };
    program::write_stdout(&follow_engine(&old, tools).await.line());
    0
}
