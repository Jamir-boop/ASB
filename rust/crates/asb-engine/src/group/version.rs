//! The compare rule of two ASB versions, the states of an update, and the system name of this machine: the half of `src/machine-update.mjs` that the
//! machine group needs. The updater itself is not here.

use std::cmp::Ordering;
use std::fs::File;
use std::io::Read as _;

use asb_core::js::{Lossless, Units};
use asb_core::machine_group::{AsbVersion, object, text};

pub const MAX_PACKAGE_BYTES: usize = 32 * 1024 * 1024;
/// An update that runs longer than this counts as failed.
pub const UPDATE_MS: i64 = 600_000;
pub const UPDATE_RUNS: &str = "An update runs already.";
pub const NEWEST: &str = "This machine has the newest version.";
const NOT_FINISHED: &str = "The update did not finish.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateState {
    #[default]
    Idle,
    Running,
    Failed,
}

/// `{ state, error }`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateStatus {
    pub state: UpdateState,
    /// It can be the cut text of another machine, which can end with half an emoji.
    pub error: Units,
}

/// `UPDATE_IDLE`
impl Default for UpdateStatus {
    fn default() -> Self {
        Self { state: UpdateState::Idle, error: "".into() }
    }
}

impl UpdateStatus {
    /// `UPDATE_RUNNING`
    pub fn running() -> Self {
        Self { state: UpdateState::Running, error: "".into() }
    }

    /// `UPDATE_NOT_FINISHED`
    pub fn not_finished() -> Self {
        Self { state: UpdateState::Failed, error: NOT_FINISHED.into() }
    }

    pub fn is_running(&self) -> bool {
        self.state == UpdateState::Running
    }

    pub fn to_json(&self) -> Lossless {
        let state = match self.state {
            UpdateState::Idle => "idle",
            UpdateState::Running => "running",
            UpdateState::Failed => "failed",
        };
        object([("state", text(state)), ("error", self.error.clone().into())])
    }
}

/// `[major, minor, patch, 1 for a release or 0 for a prerelease]`, as in `machine_asb_relation` of the board.
/// `^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$`
fn version_key(version: &str) -> Option<[f64; 4]> {
    let is_rest = |text: &str| {
        !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    };
    let (rest, build) = version.split_once('+').map_or((version, None), |(rest, build)| (rest, Some(build)));
    let (numbers, prerelease) = rest.split_once('-').map_or((rest, None), |(numbers, name)| (numbers, Some(name)));
    if [build, prerelease].into_iter().flatten().any(|text| !is_rest(text)) {
        return None;
    }
    let number =
        |text: &str| -> Option<f64> { text.parse().ok().filter(|_| text.bytes().all(|byte| byte.is_ascii_digit())) };
    let parts: Vec<f64> = numbers.split('.').map(number).collect::<Option<_>>()?;
    let [major, minor, patch] = parts[..] else { return None };
    Some([major, minor, patch, if prerelease.is_some() { 0.0 } else { 1.0 }])
}

/// `other` has a higher version, or the same version and a later build (`newerAsb`).
pub fn newer_asb(other: &AsbVersion, own: &AsbVersion) -> bool {
    let (Some(left), Some(right)) = (version_key(&other.version), version_key(&own.version)) else { return false };
    match left.partial_cmp(&right) {
        Some(Ordering::Equal) => {
            !other.build.is_empty()
                && !own.build.is_empty()
                && other.build != own.build
                && other.build_at_ms > own.build_at_ms
        }
        order => order == Some(Ordering::Greater),
    }
}

/// The system of this machine in the package request, for example `linux-x64`, `linux-arm64-musl`, or `win32-x64`. ASB has programs for each system.
///
/// The C library is the one of the system, not the one of this program: a static program runs on each system.
pub fn system_name() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    if cfg!(windows) {
        return format!("win32-{arch}");
    }
    let mut start = Vec::new();
    // shortcut: the name of the loader stands near the start of a program, 4 KiB are enough for each known shell; read the program headers if a
    // system has it at another place.
    let shell = File::open("/bin/sh").and_then(|file| file.take(4096).read_to_end(&mut start));
    let libc = if shell.is_ok() && is_musl_program(&start) { "-musl" } else { "" };
    format!("linux-{arch}{libc}")
}

/// The loader of the program is the one of musl (`/lib/ld-musl-x86_64.so.1`).
pub fn is_musl_program(start: &[u8]) -> bool {
    const LOADER: &[u8] = b"/ld-musl-";
    start.starts_with(b"\x7fELF") && start.windows(LOADER.len()).any(|bytes| bytes == LOADER)
}
