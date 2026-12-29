//! What the engine gives the tray in its environment, and what the launcher gets of it.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The environment in the order of the system
pub type Env = Vec<(OsString, OsString)>;

const ENGINE_KEYS: [&str; 4] = ["ASB_SOURCE_TOKEN", "ASB_ENGINE_PID", "ASB_ENGINE_URL", "ASB_LAUNCHER"];

/// The first entry of each name counts.
pub fn env_value<'a>(env: &'a Env, name: &str) -> &'a OsStr {
    env.iter().find(|(known, _)| known == name).map_or(OsStr::new(""), |(_, value)| value)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// At most 10 digits, so it can be larger than each PID.
    pub engine_pid: u64,
    pub url: String,
    pub token: String,
    pub launcher: PathBuf,
}

impl Settings {
    /// `None` when one value is missing or not valid.
    pub fn of_env(env: &Env) -> Option<Self> {
        let text = |name| env_value(env, name).to_str();
        let is_number = |text: &str, most_digits: usize| {
            (1..=most_digits).contains(&text.len())
                && !text.starts_with('0')
                && text.bytes().all(|byte| byte.is_ascii_digit())
        };
        let pid = text("ASB_ENGINE_PID").filter(|pid| is_number(pid, 10))?;
        let url = text("ASB_ENGINE_URL")?;
        url.strip_prefix("http://127.0.0.1:").filter(|port| is_number(port, 5))?;
        let is_hex = |token: &&str| token.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        let token = text("ASB_SOURCE_TOKEN").filter(|token| token.len() == 64).filter(is_hex)?;
        let launcher = Some(Path::new(env_value(env, "ASB_LAUNCHER"))).filter(|launcher| launcher.is_absolute())?;
        Some(Self { engine_pid: pid.parse().ok()?, url: url.into(), token: token.into(), launcher: launcher.into() })
    }
}

/// Under systemd, the window gets its own scope, so it does not live in asb.service.
pub fn launch_argv<'a>(launcher: &'a Path, env: &Env) -> Vec<&'a Path> {
    let scope: &[&str] = if env_value(env, "INVOCATION_ID").is_empty() {
        &[]
    } else {
        &["systemd-run", "--user", "--scope", "--collect", "--quiet", "--"]
    };
    scope.iter().map(Path::new).chain([launcher]).collect()
}

/// The environment of the launcher, with the window that a new board opens.
pub fn launch_env(env: &Env, open_window: Option<&str>) -> Env {
    let mut launch = Env::new();
    for (name, value) in env {
        let is_own = name == "ASB_OPEN_WINDOW" || ENGINE_KEYS.iter().any(|key| name == key);
        if !is_own && !launch.iter().any(|(known, _)| known == name) {
            launch.push((name.clone(), value.clone()));
        }
    }
    launch.extend(open_window.map(|kind| ("ASB_OPEN_WINDOW".into(), kind.into())));
    launch
}
