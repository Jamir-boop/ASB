//! The host interface that `Bridge` delivers to and reads runtime/input state from.
//! Implemented by Codex, agy, mcode, and Pi hosts, as well as test hosts.

use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::LazyLock;

use asb_core::js::{Lossless, Units};
use asb_core::path::join;
use asb_core::platform::Platform;
use asb_core::process::error_code;
use asb_core::runtime_text::ABORTED;
use indexmap::IndexMap;

pub use crate::codex_ipc::inputs::{Input, Inputs, LatestInput, WithdrawnInput};
use crate::delivery::DeliveryRefused;
use crate::peer::NameBase;
use crate::platform::CODEX_PIPE;
use crate::zod::{self, Field, Schema, text_of};

/// A single-threaded async future used by `Host` methods (runs inside a `tokio::task::LocalSet`).
pub type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Runtime state reported by a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runtime {
    /// `idle`, `busy`, or `unknown`.
    pub status: String,
    /// `prompting`, `bypass`, or `unknown`.
    pub mode: String,
    /// Codex approval wait flag (`None` for hosts without an approval field, which keep existing waits).
    pub approval: Option<bool>,
}

impl Runtime {
    pub fn new(status: impl Into<String>, mode: impl Into<String>) -> Self {
        Self { status: status.into(), mode: mode.into(), approval: None }
    }

    pub fn with_approval(status: impl Into<String>, mode: impl Into<String>, approval: bool) -> Self {
        Self { status: status.into(), mode: mode.into(), approval: Some(approval) }
    }
}

/// Stored runtime row from the state database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRuntime {
    pub status: String,
    pub mode: String,
    pub updated_at: Option<i64>,
}

/// Codex transport target stored in the `transport` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// `app-server` or `desktop`.
    pub kind: String,
    pub path: String,
}

/// Schema for `Target`: `kind` in `app-server` | `desktop`, `path` string.
pub fn target_schema() -> Schema {
    Schema::Object(vec![
        ("kind", Field::Needed(zod::one_of(&["app-server", "desktop"]))),
        ("path", Field::Needed(zod::text())),
    ])
}

impl Target {
    pub fn desktop(path: impl Into<String>) -> Self {
        Self { kind: "desktop".into(), path: path.into() }
    }

    pub fn app_server(path: impl Into<String>) -> Self {
        Self { kind: "app-server".into(), path: path.into() }
    }

    pub fn parse(value: &Lossless) -> io::Result<Self> {
        static SCHEMA: LazyLock<Schema> = LazyLock::new(target_schema);
        let parsed = SCHEMA.parse(Some(value))?;
        Ok(Self {
            kind: text_of(&parsed, "kind").unwrap_or_default(),
            path: text_of(&parsed, "path").unwrap_or_default(),
        })
    }

    pub fn validate(&self) -> io::Result<()> {
        let mut map = IndexMap::new();
        map.insert("kind".into(), Units::from(self.kind.as_str()).into());
        map.insert("path".into(), Units::from(self.path.as_str()).into());
        let _ = Self::parse(&Lossless::Object(map))?;
        Ok(())
    }
}

/// Default Codex desktop IPC path for the given platform.
pub fn codex_ipc_path(codex_home: &str, platform: Platform) -> String {
    if platform.is_windows() { CODEX_PIPE.into() } else { join(&[codex_home, "ipc", "ipc.sock"]) }
}

/// Queue metadata passed to agy and mcode hosts.
/// A deadline permits replay; `None` marks a possible handover to agy or mcode so it is never replayed.
#[derive(Clone)]
pub struct AgyQueue {
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub checkpoint: Rc<dyn Fn(Option<i64>) -> io::Result<()>>,
}

/// Arguments passed to `Host::deliver`.
pub struct Delivery {
    pub input_id: String,
    pub text: Units,
    pub named_message: bool,
    pub agy_queue: Option<AgyQueue>,
    pub phone: bool,
}

/// Result returned by a successful `Host::deliver`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivered {
    pub status: String,
    pub turn_id: Option<String>,
}

/// Error returned by `Host::deliver`. Only `Refused` proves nothing reached the task.
#[derive(Debug)]
pub enum DeliveryError {
    Refused(DeliveryRefused),
    Failed(io::Error),
}

impl DeliveryError {
    /// Node.js/Bun-style `error.code` for the underlying failure, if any.
    pub fn code(&self) -> Option<String> {
        let Self::Failed(error) = self else {
            return None;
        };
        if error.kind() == io::ErrorKind::TimedOut && error.to_string() == ABORTED.message {
            return Some(ABORTED.code.to_owned());
        }
        let code = error_code(error);
        (!code.is_empty()).then_some(code)
    }
}

impl fmt::Display for DeliveryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refused) => refused.fmt(formatter),
            Self::Failed(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for DeliveryError {}

impl From<DeliveryRefused> for DeliveryError {
    fn from(refused: DeliveryRefused) -> Self {
        Self::Refused(refused)
    }
}

impl From<io::Error> for DeliveryError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

/// Host abstraction for `Bridge`: Codex, OpenCode, agy, mcode, and Pi implement this.
pub trait Host {
    /// Registry entrypoint name, e.g. `codex-asb-bridge`, `agy-asb-bridge`, `mcode-asb-bridge`, `pi-asb-bridge`, `opencode-asb-bridge`.
    fn entrypoint(&self) -> &'static str;

    /// Current transport label shown in `status` (e.g. `desktop`, `app-server`, `agy`, `mcode`, `pi`, `opencode`).
    fn transport(&self) -> io::Result<String>;

    /// Remote relay agent name (`codex` or `claude`).
    fn remote_agent(&self) -> &'static str;

    /// PID written to the receiver claim, socket file name, and registry row.
    fn pid(&self) -> u32;

    /// Optional custom base-name rule for registration; `None` uses the Codex rule.
    fn name_base(&self) -> Option<NameBase> {
        None
    }

    /// Extra registry row fields appended at registration.
    fn extra_row(&self) -> IndexMap<Units, Lossless> {
        IndexMap::new()
    }

    /// Error text shown when the host has no active receiver registration.
    fn receiver_error(&self) -> &'static str;

    /// Reads the host's live runtime status.
    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>>;

    /// Reads consumed, lost, withdrawn, and latest inputs for the awaiting client IDs.
    fn inputs(&self, awaiting: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>>;

    /// Delivers one incoming message or notice to the host.
    fn deliver(&self, delivery: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>>;
}

/// Default Codex receiver error message.
pub const CODEX_RECEIVER_ERROR: &str = "This Codex task has no active receiver or has more than one registration. \
    The receiver starts at the first turn and when Codex loads a task that registered before. \
    If it stays inactive during a turn, the plugin hooks are not trusted or the SessionStart hook failed: \
    ask the user to check hook trust. No tool restarts it.";
