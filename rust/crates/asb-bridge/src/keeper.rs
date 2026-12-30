//! Detached receiver keeper claim file, process spawning, and handover for MiniMax Code.

use std::fs;
use std::io;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, UNIX_EPOCH};

use asb_core::agy::screen::session_start;
use asb_core::focus::ProcessIdentity;
use asb_core::js::{self, Lossless, Units};
use asb_core::mcode::live::McodeProcess;
use asb_core::path::{join, posix, win32};
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::state_dir;
use asb_core::process::{random_uuid, start_with};
use asb_core::program::own_program;
use asb_core::resume::detach;
use asb_core::runtime_text::{SystemCall as _, bun, uninterrupted};
use asb_core::safe_file::{self, write_new_file};
use indexmap::IndexMap;
use serde_json::json;
use tokio::process::Command;
use tokio::task::spawn_local;
use tokio::time::sleep;

use crate::codex_hook::kill_pid_term;
use crate::host::LocalFuture;
use crate::platform::{owned_json, private_directory, rename, unlink, user_id};
use crate::zod::{self, Field, NumberRule, Schema, TextRule, text_of};

const CLAIM_TTL_MS: f64 = 10_000.0;
const KEEPER_MAX_BYTES: u64 = 256;
const POLL_STEPS: usize = 50;
const POLL_DELAY: Duration = Duration::from_millis(100);

const UNIX_ENV_KEYS: [&str; 18] = [
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "CLAUDE_CONFIG_DIR",
    "KITTY_WINDOW_ID",
    "KITTY_PID",
    "KITTY_LISTEN_ON",
    "ASB_MCODE_SESSION",
    "ASB_MCODE_WT_WINDOW",
    "WT_SESSION",
    "MINIMAX_DATA_DIR",
    "MAVIS_DATA_DIR",
    "MINIMAX_PROFILE",
];

const WINDOWS_EXTRA_ENV_KEYS: [&str; 8] =
    ["SYSTEMROOT", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "COMSPEC", "PATHEXT"];

/// Validated parent process and terminal identity passed between an mcode server and its keeper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeeperIdentity {
    pub agy_pid: u32,
    pub agy_start_ticks: String,
    pub kitty_pid: Option<String>,
    pub kitty_window_id: Option<String>,
    pub kitty_listen_on: Option<String>,
}

impl KeeperIdentity {
    pub fn to_json_string(&self) -> String {
        let mut map = IndexMap::new();
        map.insert("agyPid".into(), Lossless::Number(f64::from(self.agy_pid)));
        map.insert("agyStartTicks".into(), Units::from(self.agy_start_ticks.as_str()).into());
        if let Some(v) = &self.kitty_pid {
            map.insert("kittyPid".into(), Units::from(v.as_str()).into());
        }
        if let Some(v) = &self.kitty_window_id {
            map.insert("kittyWindowId".into(), Units::from(v.as_str()).into());
        }
        if let Some(v) = &self.kitty_listen_on {
            map.insert("kittyListenOn".into(), Units::from(v.as_str()).into());
        }
        js::stringify_lossless(&Lossless::Object(map))
    }
}

impl From<ProcessIdentity> for KeeperIdentity {
    fn from(value: ProcessIdentity) -> Self {
        Self {
            agy_pid: value.pid,
            agy_start_ticks: value.start_ticks,
            kitty_pid: None,
            kitty_window_id: None,
            kitty_listen_on: None,
        }
    }
}

impl From<McodeProcess> for KeeperIdentity {
    fn from(value: McodeProcess) -> Self {
        Self {
            agy_pid: value.identity.pid,
            agy_start_ticks: value.identity.start_ticks,
            kitty_pid: value.kitty_pid,
            kitty_window_id: value.kitty_window_id,
            kitty_listen_on: value.kitty_listen_on,
        }
    }
}

/// Published keeper claim entry `{ pid, startTicks }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeeperOwner {
    pub pid: u32,
    pub start_ticks: String,
}

/// State of a keeper claim file on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeeperRead {
    None,
    Claim,
    Owner(KeeperOwner),
}

fn pid_schema() -> Schema {
    Schema::Number(vec![NumberRule::Int, NumberRule::Min(2.0), NumberRule::Max(f64::from(0x7fff_ffff_u32))])
}

fn ticks_schema() -> Schema {
    zod::matching_named("^[0-9]{1,20}$", r"^\d{1,20}$")
}

/// Strict schema for the `--keep` parent identity JSON argument.
pub fn keeper_parent_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        let kitty_id = || zod::matching_named("^[0-9]{1,10}$", r"^\d{1,10}$");
        let listen_on = Schema::Text(vec![
            TextRule::Max(300),
            zod::pattern_named(r"^unix:(?:/|@)[^\x00-\x1f\x7f]+$", r"^unix:(?:\/|@)[^\x00-\x1f\x7f]+$"),
        ]);
        Schema::Strict(vec![
            ("agyPid", Field::Needed(pid_schema())),
            ("agyStartTicks", Field::Needed(ticks_schema())),
            ("kittyPid", Field::Optional(kitty_id())),
            ("kittyWindowId", Field::Optional(kitty_id())),
            ("kittyListenOn", Field::Optional(listen_on)),
        ])
    });
    &SCHEMA
}

fn keeper_owner_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Strict(vec![("pid", Field::Needed(pid_schema())), ("startTicks", Field::Needed(ticks_schema()))])
    });
    &SCHEMA
}

/// Parses and validates a `--keep` parent identity value with zod rules.
pub fn parse_keeper_parent(value: Option<&Lossless>) -> io::Result<KeeperIdentity> {
    let parsed = keeper_parent_schema().parse(value)?;
    let agy_pid = match parsed.get("agyPid") {
        Some(Lossless::Number(n)) => *n as u32,
        _ => return Err(io::Error::other("Invalid keeper parent")),
    };
    Ok(KeeperIdentity {
        agy_pid,
        agy_start_ticks: text_of(&parsed, "agyStartTicks").unwrap_or_default(),
        kitty_pid: text_of(&parsed, "kittyPid"),
        kitty_window_id: text_of(&parsed, "kittyWindowId"),
        kitty_listen_on: text_of(&parsed, "kittyListenOn"),
    })
}

/// Filters `env` to the allowlist of environment variables forwarded to a detached keeper child.
pub fn keeper_env(env: &Env, platform: Platform) -> Env {
    let windows = platform.is_windows();
    env.iter()
        .filter(|(name, _)| {
            let key = if windows { name.to_uppercase() } else { (*name).clone() };
            UNIX_ENV_KEYS.contains(&key.as_str()) || (windows && WINDOWS_EXTRA_ENV_KEYS.contains(&key.as_str()))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// State directory for mcode Bridge SQLite files and keeper claim files.
pub fn mcode_state(env: &Env, home: &str, platform: Platform) -> String {
    if platform.is_windows() {
        win32::join(&[&state_dir(env, Platform::Windows, home), "asb-bridge", "mcode"])
    } else {
        posix::join(&[home, ".local", "state", "asb-bridge", "mcode"])
    }
}

pub type StartOfFn = Rc<dyn Fn(u32) -> LocalFuture<'static, Option<String>>>;
pub type SignalFn = Rc<dyn Fn(u32) -> io::Result<()>>;

/// Default async process start-ticks reader that runs Windows CIM lookups off the async thread.
pub fn default_start_of(platform: Platform) -> StartOfFn {
    Rc::new(move |pid: u32| {
        Box::pin(async move {
            if platform.is_windows() {
                tokio::task::spawn_blocking(move || session_start(pid, Platform::Windows)).await.ok().flatten()
            } else {
                session_start(pid, platform)
            }
        })
    })
}

fn mtime_ms(info: &fs::Metadata) -> f64 {
    info.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

fn owned_by(info: &fs::Metadata, platform: Platform, expected_uid: u32) -> bool {
    if platform.is_windows() {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        info.uid() == expected_uid
    }
    #[cfg(not(unix))]
    {
        let _ = (info, expected_uid);
        true
    }
}

/// Claim file coordinator for one live mcode process (`keeper-<pid>-<ticks>.json`).
#[derive(Clone)]
pub struct KeeperFile {
    file: String,
    identity: KeeperIdentity,
    platform: Platform,
    start_of: StartOfFn,
    expected_uid: u32,
}

impl KeeperFile {
    /// Creates and verifies the private state directory, returning the claim handle for `identity`.
    pub fn new(
        state: &str,
        identity: KeeperIdentity,
        platform: Platform,
        start_of: Option<StartOfFn>,
    ) -> io::Result<Self> {
        bun::create_private_dir(state)?;
        private_directory(state, platform)?;
        let file = join(&[state, &format!("keeper-{}-{}.json", identity.agy_pid, identity.agy_start_ticks)]);
        Ok(Self {
            file,
            identity,
            platform,
            start_of: start_of.unwrap_or_else(|| default_start_of(platform)),
            expected_uid: user_id(),
        })
    }

    /// Overrides the expected file owner UID on Unix (used in unit tests to simulate another user).
    pub fn with_expected_uid(mut self, uid: u32) -> Self {
        self.expected_uid = uid;
        self
    }

    pub fn path(&self) -> &str {
        &self.file
    }

    pub fn read(&self) -> KeeperRead {
        let Ok(stat) = uninterrupted(|| fs::symlink_metadata(&self.file)) else {
            return KeeperRead::None;
        };
        if !stat.is_file()
            || (!self.platform.is_windows()
                && (!owned_by(&stat, self.platform, self.expected_uid) || safe_file::mode(&stat) != 0o600))
        {
            return KeeperRead::None;
        }
        if stat.len() == 0 {
            if (js::now_ms() as f64) - mtime_ms(&stat) < CLAIM_TTL_MS {
                return KeeperRead::Claim;
            }
            return KeeperRead::None;
        }
        let Ok(json) = owned_json(&self.file, KEEPER_MAX_BYTES, self.platform) else {
            return KeeperRead::None;
        };
        let Ok(parsed) = keeper_owner_schema().parse(Some(&json)) else {
            return KeeperRead::None;
        };
        let Some(Lossless::Number(pid)) = parsed.get("pid") else {
            return KeeperRead::None;
        };
        let Some(start_ticks) = text_of(&parsed, "startTicks") else {
            return KeeperRead::None;
        };
        KeeperRead::Owner(KeeperOwner { pid: *pid as u32, start_ticks })
    }

    pub fn matches(&self, owner: &KeeperOwner) -> bool {
        self.read() == KeeperRead::Owner(owner.clone())
    }

    pub async fn published(&self) -> Option<KeeperOwner> {
        let mut row = self.read();
        for _ in 0..POLL_STEPS {
            if row != KeeperRead::Claim {
                break;
            }
            sleep(POLL_DELAY).await;
            row = self.read();
        }
        match row {
            KeeperRead::Owner(owner) => Some(owner),
            KeeperRead::Claim | KeeperRead::None => None,
        }
    }

    /// Claims the keeper slot, spawns a detached `--keep` child of `own_program()`, and atomically publishes `{ pid, startTicks }`.
    pub async fn start(&self, bundle: &str, env: &Env) -> io::Result<()> {
        let claim = || write_new_file(&self.file, b"", 0o600);
        if let Err(err) = claim() {
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
            match self.read() {
                KeeperRead::Claim => return Ok(()),
                KeeperRead::Owner(old) => {
                    if (self.start_of)(old.pid).await.as_deref() == Some(old.start_ticks.as_str())
                        || !self.matches(&old)
                    {
                        return Ok(());
                    }
                }
                KeeperRead::None => {
                    let stat = uninterrupted(|| fs::symlink_metadata(&self.file)).with_path("lstat", &self.file)?;
                    if stat.len() > 0 || !stat.is_file() || (js::now_ms() as f64) - mtime_ms(&stat) < CLAIM_TTL_MS {
                        return Ok(());
                    }
                }
            }
            bun::remove_file_sync(&self.file, false)?;
            claim()?;
        }

        let temp = format!("{}.{}.tmp", self.file, random_uuid());
        let step: io::Result<()> = async {
            let exe = own_program()?;
            let mut cmd = Command::new(exe);
            cmd.arg(bundle)
                .arg("--keep")
                .arg(self.identity.to_json_string())
                .env_clear()
                .envs(keeper_env(env, self.platform))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            detach(cmd.as_std_mut());

            let child_pid = match start_with(&mut cmd, Command::as_std_mut, Command::spawn) {
                Ok(mut child) => {
                    let pid = child.id();
                    // Reap the child if this parent stays alive so its PID never lingers as a zombie in /proc.
                    spawn_local(async move {
                        let _ = child.wait().await;
                    });
                    pid
                }
                Err(_) => None,
            };
            let start_ticks = match child_pid {
                Some(pid) => (self.start_of)(pid).await,
                None => None,
            };
            let (Some(pid), Some(ticks)) = (child_pid, start_ticks) else {
                return Ok(());
            };
            if self.read() != KeeperRead::Claim {
                return Ok(());
            }
            let body = js::stringify(&json!({ "pid": pid, "startTicks": ticks }));
            write_new_file(&temp, body.as_bytes(), 0o600)?;
            rename(&temp, &self.file)?;
            Ok(())
        }
        .await;

        let _ = bun::remove_file_sync(&temp, true);
        if self.read() == KeeperRead::Claim {
            let _ = bun::remove_file_sync(&self.file, true);
        }
        step
    }

    /// Stops an active keeper for this mcode process and waits up to 5 s for it to release the slot.
    pub async fn handover(&self, signal: Option<SignalFn>) -> io::Result<()> {
        let Some(owner) = self.published().await else {
            return Ok(());
        };
        if (self.start_of)(owner.pid).await.as_deref() != Some(owner.start_ticks.as_str()) || !self.matches(&owner) {
            return Ok(());
        }
        if self.platform.is_windows() {
            bun::remove_file_sync(&self.file, false)?;
        } else {
            let sig_res = match signal {
                Some(f) => f(owner.pid),
                None => kill_pid_term(owner.pid),
            };
            if sig_res.is_err() {
                return Ok(());
            }
        }
        for _ in 0..POLL_STEPS {
            if !self.platform.is_windows() && !self.matches(&owner) {
                break;
            }
            if (self.start_of)(owner.pid).await.as_deref() != Some(owner.start_ticks.as_str()) {
                break;
            }
            sleep(POLL_DELAY).await;
        }
        Ok(())
    }

    /// Removes the claim file only if it still names `owner`.
    pub fn remove(&self, owner: &KeeperOwner) -> io::Result<()> {
        if self.matches(owner) {
            unlink(&self.file)?;
        }
        Ok(())
    }
}
