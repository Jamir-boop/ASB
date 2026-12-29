//! The checks of one source from a request or from `sources.json`.

use std::fmt;
use std::fs;
use std::io;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::json;

use super::{AppSource, CLAUDE, PROVIDERS, SOURCE_FIELDS, default_source_color, key};
use crate::js::{Lossless, Units};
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

/// The text of a value that is a text.
pub(super) fn text_of(value: Option<&Lossless>) -> Option<&Units> {
    if let Some(Lossless::String(text)) = value { Some(text) } else { None }
}

/// U+0000 to U+001F and U+007F
fn has_control_char(text: &Units) -> bool {
    text.as_slice().iter().any(|unit| matches!(unit, 0..=0x1f | 0x7f))
}

/// `path.resolve(path)`, which keeps a lone surrogate.
pub(super) fn resolve(path: &Units) -> io::Result<Units> {
    if path.is_well_formed() {
        return Ok(Units::from(&*path::resolve_here(&path.to_string_lossy())?));
    }
    // The rules of a path look only at ASCII characters, so a private character can stand for each surrogate. Both halves of a pair get one too: a
    // real character of this range is then never taken for a stand-in.
    const STAND_IN: u32 = 0x10_0000 - 0xd800;
    let stand_in = |unit: &u16| {
        let unit = u32::from(*unit);
        char::from_u32(unit).or_else(|| char::from_u32(STAND_IN + unit)).unwrap_or(char::REPLACEMENT_CHARACTER)
    };
    let text: String = path.as_slice().iter().map(stand_in).collect();
    let mut units = Vec::new();
    for char in path::resolve_here(&text)?.chars() {
        match u32::from(char).wrapping_sub(STAND_IN) {
            lone @ 0xd800..=0xdfff => units.push(lone as u16),
            _ => units.extend(char.encode_utf16(&mut [0; 2]).iter()),
        }
    }
    Ok(Units::from(units))
}

pub(super) fn absolute(value: Option<&Lossless>, field: &str) -> Result<Units, SourceError> {
    let good = text_of(value).filter(|value| {
        let text = value.to_string_lossy();
        path::is_absolute(&text) && !has_control_char(value) && text.len() <= MAX_PATH_BYTES
    });
    let Some(good) = good else {
        return Err(invalid(format!(
            "{field} must be an absolute local path with no control characters and at most 4096 bytes."
        )));
    };
    Ok(resolve(good)?)
}

fn valid_color(value: &Lossless) -> Result<String, SourceError> {
    let color = text_of(Some(value)).map(Units::to_string_lossy).filter(|color| {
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
pub fn validate_source_launcher(launcher: &Units, platform: Platform) -> Result<Units, SourceError> {
    if launcher.is_empty() {
        return Ok(launcher.clone());
    }
    let launcher = absolute(Some(&launcher.clone().into()), "Launcher")?;
    let file = launcher.to_string_lossy();
    if !is_launcher(path::basename(&file), platform) {
        return Err(invalid("Select an installed ChatGPT, Codex, or Claude launcher."));
    }
    if !is_launcher_file(&file, platform) {
        return Err(invalid("The app launcher must be an existing executable app file."));
    }
    Ok(launcher)
}

/// `^[a-z0-9][a-z0-9-]{0,79}$`
fn is_source_id(id: &Units) -> bool {
    let is_name = |unit: &u16| matches!(u8::try_from(*unit), Ok(b'a'..=b'z' | b'0'..=b'9'));
    let id = id.as_slice();
    (1..=80).contains(&id.len()) && is_name(&id[0]) && id.iter().all(|unit| is_name(unit) || *unit == u16::from(b'-'))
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
fn checked_fields(source: &Lossless, check: Check) -> Option<&Units> {
    let Lossless::Object(fields) = source else { return None };
    let is_stored = check == Check::Stored;
    let is_known = |name: &Units| {
        let name = name.to_string_lossy();
        SOURCE_FIELDS.contains(&&*name) || (is_stored && name == key::BUILTIN)
    };
    let is_provider = |provider: &Units| PROVIDERS.contains(&&*provider.to_string_lossy());
    let is_id = match source.get(key::ID) {
        None => !is_stored,
        id => text_of(id).is_some_and(is_source_id),
    };
    let label = text_of(source.get(key::LABEL))?;
    let is_good = fields.keys().all(is_known)
        && text_of(source.get(key::PROVIDER)).is_some_and(is_provider)
        && !label.trim().is_empty()
        && label.len() <= MAX_LABEL
        && !has_control_char(label)
        && matches!(source.get(key::ENABLED), Some(Lossless::Bool(_)))
        && matches!(source.get(key::LAUNCHER), Some(Lossless::String(_)))
        && matches!(source.get(key::SHOW_MARKER), None | Some(Lossless::Bool(_)))
        && is_id;
    is_good.then_some(label)
}

/// The source with its texts and paths in their saved form. The first failed check gives the error.
pub(super) fn checked_source(source: &Lossless, check: Check) -> Result<AppSource, SourceError> {
    let (Some(label), Lossless::Object(fields)) = (checked_fields(source, check), source) else {
        return Err(invalid("Invalid profile fields."));
    };
    let data_dir = absolute(source.get(key::DATA_DIR), "Data folder")?;
    let launcher = text_of(source.get(key::LAUNCHER)).cloned().unwrap_or_else(|| Units::from(""));
    let launcher = match check {
        Check::Request { check_launcher: true } => validate_source_launcher(&launcher, Platform::CURRENT)?,
        _ if launcher.is_empty() => launcher,
        _ => absolute(Some(&launcher.into()), "Launcher")?,
    };
    if !launcher.is_empty() && !is_launcher_name(path::basename(&launcher.to_string_lossy())) {
        return Err(invalid("Invalid app launcher."));
    }
    let is_claude = text_of(source.get(key::PROVIDER)).is_some_and(|provider| *provider == Units::from(CLAUDE));
    if source.get(key::PROJECTS_DIR).is_some() && !is_claude {
        return Err(invalid("Only Claude profiles have a transcript folder."));
    }
    if let Some(remote_claude) = source.get(key::REMOTE_CLAUDE) {
        if !is_claude {
            return Err(invalid("Only Claude profiles have a remote Claude setting."));
        }
        if !text_of(Some(remote_claude)).is_some_and(|mode| REMOTE_CLAUDE.contains(&&*mode.to_string_lossy())) {
            return Err(invalid(
                "Remote Claude sessions must be Automatic, Through ASB, or Claude Remote Control only.",
            ));
        }
    }
    let color = match source.get(key::COLOR) {
        Some(color) => Some(valid_color(color)?),
        None if check == Check::Stored => {
            let id = text_of(source.get(key::ID)).map(Units::to_string_lossy).unwrap_or_default();
            Some(default_source_color(&id).to_owned())
        }
        None => None,
    };
    let mut checked = AppSource { fields: fields.clone() };
    checked.set(key::LABEL, label.trim());
    checked.set(key::DATA_DIR, data_dir);
    checked.set(key::LAUNCHER, launcher);
    if let Some(color) = color {
        checked.set(key::COLOR, json!(color));
    }
    if check == Check::Stored && !checked.has(key::SHOW_MARKER) {
        checked.set(key::SHOW_MARKER, json!(true));
    }
    if let Some(projects_dir) = source.get(key::PROJECTS_DIR) {
        checked.set(key::PROJECTS_DIR, absolute(Some(projects_dir), "Transcript folder")?);
    }
    Ok(checked)
}
