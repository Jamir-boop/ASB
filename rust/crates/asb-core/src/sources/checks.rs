//! The checks of one source from a request or from `sources.json`.

use std::fmt;
use std::fs;
use std::io;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::{AppSource, CLAUDE, PROVIDERS, SOURCE_FIELDS, default_source_color, key};
use crate::js;
use crate::path;
use crate::platform::Platform;
use crate::platform_paths::executable_file;
use crate::runtime_text::uninterrupted;

const REMOTE_CLAUDE: [&str; 3] = ["auto", "bridge", "native"];
const MAX_LABEL: usize = 80;
const MAX_PATH_BYTES: usize = 4096;

/// An update, a removal, or a source that is refused.
#[derive(Debug)]
pub enum SourceError {
    /// Status 400.
    Invalid(String),
    /// Status 409: another client saved the sources.
    Changed,
    /// A failed write of `sources.json`: no status.
    Io(io::Error),
}

impl SourceError {
    pub fn status_code(&self) -> Option<u16> {
        match self {
            Self::Invalid(_) => Some(400),
            Self::Changed => Some(409),
            Self::Io(_) => None,
        }
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Changed => {
                formatter.write_str("Profiles changed. Reload Profiles before saving or removing a profile.")
            }
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for SourceError {}

impl From<io::Error> for SourceError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub(super) fn invalid(message: impl Into<String>) -> SourceError {
    SourceError::Invalid(message.into())
}

pub(super) fn absolute(path: &Value, field: &str) -> Result<String, SourceError> {
    let is_good = |path: &&str| {
        path::is_absolute(path) && !path.contains(|char: char| char.is_ascii_control()) && path.len() <= MAX_PATH_BYTES
    };
    let good = path.as_str().filter(is_good).ok_or_else(|| {
        invalid(format!("{field} must be an absolute local path with no control characters and at most 4096 bytes."))
    })?;
    Ok(path::resolve_here(good)?)
}

fn valid_color(value: &Value) -> Result<String, SourceError> {
    let color = value.as_str().filter(|color| {
        color.strip_prefix('#').is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
    });
    let color = color.ok_or_else(|| invalid("Color must use six hex digits, for example #8296b4."))?;
    Ok(color.to_ascii_lowercase())
}

fn is_launcher_name(name: &str) -> bool {
    static APP_LAUNCHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?i-u:(?:chatgpt|codex|claude)(?:[-_.][a-z0-9][a-z0-9._-]*)?(?:\.exe)?)$")
            .expect("a constant pattern")
    });
    APP_LAUNCHER.is_match(name)
}

/// Windows has no execute bit, so there only an existing .exe file counts as a launcher.
fn is_launcher(name: &str, platform: Platform) -> bool {
    let is_exe = || name.len() >= 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".exe");
    is_launcher_name(name) && (!platform.is_windows() || is_exe())
}

fn is_launcher_file(file: &str, platform: Platform) -> bool {
    let Ok(target) = uninterrupted(|| fs::canonicalize(file)) else { return false };
    let target = target.to_string_lossy();
    is_launcher(path::basename(&target), platform) && executable_file(&target, platform).unwrap_or(false)
}

/// The launcher of a profile in its resolved form, or empty for none.
pub fn validate_source_launcher(launcher: &str, platform: Platform) -> Result<String, SourceError> {
    if launcher.is_empty() {
        return Ok(String::new());
    }
    let launcher = absolute(&launcher.into(), "Launcher")?;
    if !is_launcher(path::basename(&launcher), platform) {
        return Err(invalid("Select an installed ChatGPT, Codex, or Claude launcher."));
    }
    if !is_launcher_file(&launcher, platform) {
        return Err(invalid("The app launcher must be an existing executable app file."));
    }
    Ok(launcher)
}

/// `^[a-z0-9][a-z0-9-]{0,79}$`
fn is_source_id(id: &str) -> bool {
    let is_name = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9');
    (1..=80).contains(&id.len()) && !id.starts_with('-') && id.bytes().all(|byte| is_name(byte) || byte == b'-')
}

/// Where a source comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Check {
    /// `sources.json`: it must have an ID and can have `builtin`. Its launcher file is not looked at.
    Stored,
    /// A request. An edit that turns a profile off does not look at the launcher file.
    Request { check_launcher: bool },
}

/// The label of a source with good fields.
fn checked_fields(source: &Value, check: Check) -> Option<&str> {
    let is_stored = check == Check::Stored;
    let is_known = |name: &String| SOURCE_FIELDS.contains(&&**name) || (is_stored && name == key::BUILTIN);
    let is_id = match source.get(key::ID) {
        None => !is_stored,
        Some(id) => id.as_str().is_some_and(is_source_id),
    };
    let label = source[key::LABEL].as_str()?;
    let is_good = source.as_object()?.keys().all(is_known)
        && source[key::PROVIDER].as_str().is_some_and(|provider| PROVIDERS.contains(&provider))
        && !js::trim(label).is_empty()
        && js::utf16_len(label) <= MAX_LABEL
        && !label.contains(|char: char| char.is_ascii_control())
        && source[key::ENABLED].is_boolean()
        && source[key::LAUNCHER].is_string()
        && source.get(key::SHOW_MARKER).is_none_or(Value::is_boolean)
        && is_id;
    is_good.then_some(label)
}

/// The source with its texts and paths in their saved form. The first failed check gives the error.
pub(super) fn checked_source(source: &Value, check: Check) -> Result<AppSource, SourceError> {
    let label = checked_fields(source, check).ok_or_else(|| invalid("Invalid profile fields."))?;
    let data_dir = absolute(&source[key::DATA_DIR], "Data folder")?;
    let launcher = &source[key::LAUNCHER];
    let launcher = match check {
        Check::Request { check_launcher: true } => {
            validate_source_launcher(launcher.as_str().unwrap_or_default(), Platform::CURRENT)?
        }
        _ if launcher == "" => String::new(),
        _ => absolute(launcher, "Launcher")?,
    };
    if !launcher.is_empty() && !is_launcher_name(path::basename(&launcher)) {
        return Err(invalid("Invalid app launcher."));
    }
    let is_claude = source[key::PROVIDER] == CLAUDE;
    if source.get(key::PROJECTS_DIR).is_some() && !is_claude {
        return Err(invalid("Only Claude profiles have a transcript folder."));
    }
    if let Some(remote_claude) = source.get(key::REMOTE_CLAUDE) {
        if !is_claude {
            return Err(invalid("Only Claude profiles have a remote Claude setting."));
        }
        if !remote_claude.as_str().is_some_and(|mode| REMOTE_CLAUDE.contains(&mode)) {
            return Err(invalid(
                "Remote Claude sessions must be Automatic, Through ASB, or Claude Remote Control only.",
            ));
        }
    }
    let color = match source.get(key::COLOR) {
        Some(color) => Some(valid_color(color)?),
        None if check == Check::Stored => {
            Some(default_source_color(source[key::ID].as_str().unwrap_or_default()).to_owned())
        }
        None => None,
    };
    let mut checked = AppSource::from_fields(source);
    checked.set(key::LABEL, js::trim(label));
    checked.set(key::DATA_DIR, data_dir);
    checked.set(key::LAUNCHER, launcher);
    if let Some(color) = color {
        checked.set(key::COLOR, json!(color));
    }
    if check == Check::Stored && !checked.has(key::SHOW_MARKER) {
        checked.set(key::SHOW_MARKER, json!(true));
    }
    if let Some(projects_dir) = source.get(key::PROJECTS_DIR) {
        checked.set(key::PROJECTS_DIR, absolute(projects_dir, "Transcript folder")?);
    }
    Ok(checked)
}
