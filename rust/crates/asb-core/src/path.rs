//! `node:path` for text paths. `posix` and `win32` work on every system, and the functions of this module use the rules of the
//! running system. The Windows rules follow lib/path.js of Node.js 24 (MIT License).

use std::sync::OnceLock;

use crate::runtime_text::SystemCall as _;

#[cfg(not(windows))]
pub use posix::{basename, dirname, extname, is_absolute, join, normalize, resolve};
#[cfg(windows)]
pub use win32::{basename, dirname, extname, is_absolute, join, normalize, resolve};

/// `path.sep`
pub const SEP: char = std::path::MAIN_SEPARATOR;
/// `path.delimiter`
pub const DELIMITER: char = if cfg!(windows) { ';' } else { ':' };

static FIRST_FOLDER: OnceLock<String> = OnceLock::new();
static START_FOLDER: OnceLock<String> = OnceLock::new();

/// `process.cwd()`. The first answer counts for the life of the process, also when the folder then gets another name or goes away.
pub fn current_dir() -> std::io::Result<String> {
    if let Some(folder) = FIRST_FOLDER.get() {
        return Ok(folder.clone());
    }
    let folder = system_dir()?;
    Ok(FIRST_FOLDER.get_or_init(|| folder).clone())
}

/// The process folder for `resolve` without an absolute part. In Node.js it is `process.cwd()`. Bun takes the folder of its start, also when
/// `process.cwd()` has another one; only `resolve()`, `resolve('')`, and `resolve('.')` give `process.cwd()` there.
///
/// It fails in a start folder that is gone, and neither runtime asks for the folder when a path is absolute. So a caller checks `is_absolute` first:
/// `resolve_here` does it. For a relative path the error stays (D-40; Bun takes the folder of its own program file).
pub fn resolve_dir() -> std::io::Result<String> {
    START_FOLDER.get().map_or_else(current_dir, |folder| Ok(folder.clone()))
}

/// `path.resolve(path)`. On Windows, an absolute path can take its drive from the process folder (`\pi`), and that folder cannot go away.
pub fn resolve_here(path: &str) -> std::io::Result<String> {
    let folder = if cfg!(not(windows)) && is_absolute(path) { String::new() } else { resolve_dir()? };
    Ok(resolve(&folder, &[path]))
}

/// For the start of a Bridge process.
pub(crate) fn keep_start_dir() {
    if let Ok(folder) = system_dir() {
        let _ = START_FOLDER.set(folder);
    }
}

/// The process folder as the system has it now.
pub(crate) fn system_dir() -> std::io::Result<String> {
    Ok(std::env::current_dir().with_call("getcwd")?.to_string_lossy().into_owned())
}

/// The path without `.` parts, empty parts, and the `..` parts that it can resolve.
fn normalize_parts(path: &str, above_root: bool, sep: char, is_sep: fn(char) -> bool) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(is_sep) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            ".." if !above_root => {}
            part => parts.push(part),
        }
    }
    parts.join(sep.encode_utf8(&mut [0; 4]))
}

fn extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(dot) if dot > 0 && name != ".." => &name[dot..],
        _ => "",
    }
}

pub mod posix {
    use super::normalize_parts;

    fn is_sep(char: char) -> bool {
        char == '/'
    }

    pub fn is_absolute(path: &str) -> bool {
        path.starts_with('/')
    }

    pub fn normalize(path: &str) -> String {
        if path.is_empty() {
            return ".".into();
        }
        let root = if is_absolute(path) { "/" } else { "" };
        let mut tail = normalize_parts(path, root.is_empty(), '/', is_sep);
        if tail.is_empty() && root.is_empty() {
            tail.push('.');
        }
        if path.ends_with('/') && !tail.is_empty() {
            tail.push('/');
        }
        format!("{root}{tail}")
    }

    pub fn join(parts: &[&str]) -> String {
        let parts: Vec<_> = parts.iter().copied().filter(|part| !part.is_empty()).collect();
        normalize(&parts.join("/"))
    }

    /// `path.resolve(...parts)`; `cwd` is the process folder.
    pub fn resolve(cwd: &str, parts: &[&str]) -> String {
        let mut joined = String::new();
        for part in parts.iter().rev().copied().chain([cwd]) {
            if part.is_empty() {
                continue;
            }
            joined = format!("{part}/{joined}");
            if is_absolute(part) {
                break;
            }
        }
        let root = if is_absolute(&joined) { "/" } else { "" };
        let tail = normalize_parts(&joined, root.is_empty(), '/', is_sep);
        if tail.is_empty() && root.is_empty() { ".".into() } else { format!("{root}{tail}") }
    }

    pub fn basename(path: &str) -> &str {
        let path = path.trim_end_matches('/');
        path.rfind('/').map_or(path, |slash| &path[slash + 1..])
    }

    pub fn dirname(path: &str) -> &str {
        if path.is_empty() {
            return ".";
        }
        // The first character is never the slash that ends the folder.
        let trimmed = path.trim_end_matches('/');
        match trimmed.rfind('/') {
            Some(1) if is_absolute(path) => "//",
            Some(slash) if slash > 0 => &path[..slash],
            _ if is_absolute(path) => "/",
            _ => ".",
        }
    }

    pub fn extname(path: &str) -> &str {
        super::extension(basename(path))
    }
}

pub mod win32 {
    use super::normalize_parts;

    fn is_sep(char: char) -> bool {
        matches!(char, '/' | '\\')
    }

    fn sep_at(path: &str, index: usize) -> bool {
        path.as_bytes().get(index).is_some_and(|byte| is_sep(char::from(*byte)))
    }

    /// `C:` at the start.
    fn has_drive(path: &str) -> bool {
        let bytes = path.as_bytes();
        bytes.len() > 1 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
    }

    /// The index of the first character from `at` that is (or is not) a separator, or the end.
    fn find_sep(path: &str, at: usize, separator: bool) -> usize {
        path[at..].find(|char| is_sep(char) == separator).map_or(path.len(), |found| at + found)
    }

    /// `\\server\share`: the server, and the start and end of the share.
    fn unc_root(path: &str) -> Option<(&str, usize, usize)> {
        if !sep_at(path, 0) || !sep_at(path, 1) {
            return None;
        }
        let server_end = find_sep(path, 2, true);
        if server_end == 2 || server_end == path.len() {
            return None;
        }
        let share = find_sep(path, server_end, false);
        if share == path.len() {
            return None;
        }
        Some((&path[2..server_end], share, find_sep(path, share, true)))
    }

    fn is_reserved_name(name: &str) -> bool {
        let name = name.to_uppercase();
        matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ["COM", "LPT"].iter().any(|port| {
                name.strip_prefix(port).is_some_and(|number| {
                    matches!(
                        number,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{b9}" | "\u{b2}" | "\u{b3}"
                    )
                })
            })
    }

    pub fn is_absolute(path: &str) -> bool {
        sep_at(path, 0) || (has_drive(path) && sep_at(path, 2))
    }

    pub fn normalize(path: &str) -> String {
        if path.is_empty() {
            return ".".into();
        }
        if path.len() == 1 {
            return if path == "/" { "\\".into() } else { path.into() };
        }
        let colon = path.find(':');
        let mut device: Option<String> = None;
        let mut root_end = 0;
        let mut absolute = false;
        if sep_at(path, 0) {
            absolute = true;
            if !sep_at(path, 1) {
                root_end = 1;
            } else if let Some((server, share, share_end)) = unc_root(path) {
                if matches!(server, "." | "?") {
                    device = Some(format!("\\\\{server}"));
                    root_end = 4;
                    let name = colon.and_then(|colon| path.get(4..colon)).unwrap_or("");
                    if is_reserved_name(name) {
                        device = Some(format!("\\\\?\\{name}:"));
                        root_end = 5 + name.len();
                    }
                } else if share_end == path.len() {
                    return format!("\\\\{server}\\{}\\", &path[share..]);
                } else {
                    device = Some(format!("\\\\{server}\\{}", &path[share..share_end]));
                    root_end = share_end;
                }
            }
        } else if has_drive(path) {
            device = Some(path[..2].into());
            absolute = sep_at(path, 2);
            root_end = if absolute { 3 } else { 2 };
        } else if let Some(colon) = colon.filter(|colon| is_reserved_name(&path[..*colon])) {
            device = Some(path[..=colon].into());
            root_end = colon + 1;
        }

        let rest = path.get(root_end..).unwrap_or("");
        let mut tail = normalize_parts(rest, !absolute, '\\', is_sep);
        if tail.is_empty() && !absolute {
            tail.push('.');
        }
        if !tail.is_empty() && path.ends_with(is_sep) {
            tail.push('\\');
        }
        // A relative path must not become one that Windows reads as absolute (CVE-2024-36139).
        if !absolute
            && device.is_none()
            && (has_drive(&tail) && colon.is_some()
                || path.match_indices(':').any(|(at, _)| at + 1 == path.len() || sep_at(path, at + 1)))
        {
            return format!(".\\{tail}");
        }
        let device = device.unwrap_or_default();
        // Without a colon, Node.js checks the path without its last character.
        let name_end = colon.or_else(|| path.char_indices().next_back().map(|(last, _)| last));
        if is_reserved_name(&path[..name_end.unwrap_or(0)]) {
            return format!(".\\{device}{tail}");
        }
        if absolute { format!("{device}\\{tail}") } else { format!("{device}{tail}") }
    }

    pub fn join(parts: &[&str]) -> String {
        let parts: Vec<_> = parts.iter().copied().filter(|part| !part.is_empty()).collect();
        let Some(first) = parts.first() else { return ".".into() };
        let mut joined = parts.join("\\");
        // Only a first part that starts with exactly two separators and a name is a UNC path.
        let is_unc = sep_at(first, 0) && sep_at(first, 1) && first.len() > 2 && !sep_at(first, 2);
        if !is_unc {
            let separators = find_sep(&joined, 0, false);
            if separators >= 2 {
                joined = format!("\\{}", &joined[separators..]);
            }
        }
        let has_reserved =
            joined.split('\\').any(|part| part.split_once(':').is_some_and(|(name, _)| is_reserved_name(name)));
        if has_reserved { joined.replace('/', "\\") } else { normalize(&joined) }
    }

    /// `path.resolve(...parts)`; `cwd` is the process folder. The folders that Windows keeps for each drive are not used.
    pub fn resolve(cwd: &str, parts: &[&str]) -> String {
        let mut device = String::new();
        let mut tail = String::new();
        let mut absolute = false;
        for index in (0..=parts.len()).rev() {
            let drive_root;
            let part = if index > 0 {
                parts[index - 1]
            } else {
                // The folder of another drive is its root.
                let other_drive = !device.is_empty()
                    && cwd.get(..2).is_none_or(|drive| !drive.eq_ignore_ascii_case(&device))
                    && cwd.as_bytes().get(2) == Some(&b'\\');
                drive_root = format!("{device}\\");
                if other_drive { &drive_root } else { cwd }
            };
            if part.is_empty() {
                continue;
            }
            let (part_device, root_end, part_absolute) = if sep_at(part, 0) {
                match unc_root(part) {
                    Some((server @ ("." | "?"), ..)) => (format!("\\\\{server}"), 4, true),
                    Some((server, share, end)) => (format!("\\\\{server}\\{}", &part[share..end]), end, true),
                    None => (String::new(), usize::from(!sep_at(part, 1)), true),
                }
            } else if has_drive(part) {
                let absolute = sep_at(part, 2);
                (part[..2].into(), if absolute { 3 } else { 2 }, absolute)
            } else {
                (String::new(), 0, false)
            };
            if !part_device.is_empty() {
                if device.is_empty() {
                    device = part_device;
                } else if part_device.to_lowercase() != device.to_lowercase() {
                    continue;
                }
            }
            if !absolute {
                tail = format!("{}\\{tail}", part.get(root_end..).unwrap_or(""));
                absolute = part_absolute;
            }
            if absolute && !device.is_empty() {
                break;
            }
        }
        let tail = normalize_parts(&tail, !absolute, '\\', is_sep);
        let root = if absolute { "\\" } else { "" };
        let resolved = format!("{device}{root}{tail}");
        if resolved.is_empty() { ".".into() } else { resolved }
    }

    pub fn basename(path: &str) -> &str {
        let path = if has_drive(path) { &path[2..] } else { path };
        let path = path.trim_end_matches(is_sep);
        path.rfind(is_sep).map_or(path, |sep| &path[sep + 1..])
    }

    pub fn dirname(path: &str) -> &str {
        if path.is_empty() {
            return ".";
        }
        if path.len() == 1 {
            return if sep_at(path, 0) { path } else { "." };
        }
        let root_end = if sep_at(path, 0) {
            match unc_root(path) {
                Some((.., end)) if end == path.len() => return path,
                Some((.., end)) => end + 1,
                None => 1,
            }
        } else if has_drive(path) {
            if sep_at(path, 2) { 3 } else { 2 }
        } else {
            0
        };
        let rest = path.get(root_end..).unwrap_or("").trim_end_matches(is_sep);
        match rest.rfind(is_sep) {
            Some(sep) => &path[..root_end + sep],
            None if root_end == 0 => ".",
            None => &path[..root_end.min(path.len())],
        }
    }

    pub fn extname(path: &str) -> &str {
        super::extension(basename(path))
    }
}
