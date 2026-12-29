//! The folders that ASB owns in the agent apps: each has the record `.asb-bridge.json` with the hash of its files.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::sync::LazyLock;

use asb_core::folder::read_dir_entries;
use asb_core::js::{self, Lossless, Units, utf16_compare};
use asb_core::machine_update::sha256_hex;
use asb_core::path;
use asb_core::runtime_text::{SystemCall as _, uninterrupted};
use asb_core::safe_file::{close_file, contents, create_dir, remove_all, safe_parents};
use regex::Regex;
use serde_json::{Map, json};

use super::info;
use crate::package::make_temporary_folder;

pub(super) const RECORD: &str = ".asb-bridge.json";

/// The files of a folder by name, in the order of their write.
pub(super) type Files = Vec<(String, Vec<u8>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillState {
    Missing,
    /// Not from ASB.
    Foreign,
    /// From ASB, and changed.
    Modified,
    Ok,
}

impl SkillState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Foreign => "foreign",
            Self::Modified => "modified",
            Self::Ok => "ok",
        }
    }

    /// ASB can write the folder without `--force`.
    pub(super) fn is_free(self) -> bool {
        matches!(self, Self::Missing | Self::Ok)
    }
}

fn is_safe_relative_file(name: &str) -> bool {
    let is_safe = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    };
    name != RECORD && name.split('/').all(is_safe)
}

/// The files below a folder, sorted. A link is a file here.
fn tree_files(root: &str) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    let mut waiting = vec![String::new()];
    while let Some(prefix) = waiting.pop() {
        for entry in read_dir_entries(path::join(&[root, &prefix]))? {
            let file = if prefix.is_empty() { entry.name } else { format!("{prefix}/{}", entry.name) };
            if entry.file_type.is_dir() { waiting.push(file) } else { files.push(file) }
        }
    }
    files.sort_by(|a, b| utf16_compare(a, b));
    Ok(files)
}

/// The names and hashes of a good record.
fn read_record(directory: &str) -> Option<Vec<(String, String)>> {
    static HASH: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[a-f0-9]{64}$").unwrap());
    let bytes = contents(&path::join(&[directory, RECORD])).ok()??;
    let record = js::parse_lossless(&String::from_utf8_lossy(&bytes)).ok()?;
    if record.get("owner") != Some(&Lossless::String(Units::from("asb-bridge"))) {
        return None;
    }
    let Some(Lossless::Object(files)) = record.get("files") else { return None };
    let file = |(name, hash): (&Units, &Lossless)| {
        let Lossless::String(hash) = hash else { return None };
        let (name, hash) = (name.to_string_lossy(), hash.to_string_lossy());
        (is_safe_relative_file(&name) && HASH.is_match(&hash)).then_some((name, hash))
    };
    files.iter().map(file).collect::<Option<Vec<_>>>().filter(|files| !files.is_empty())
}

pub fn skill_state(directory: &str) -> io::Result<SkillState> {
    match info(directory)? {
        None => return Ok(SkillState::Missing),
        Some(info) if !info.is_dir() => return Ok(SkillState::Foreign),
        Some(_) => {}
    }
    let Some(mut files) = read_record(directory) else { return Ok(SkillState::Foreign) };
    files.sort_by(|(a, _), (b, _)| utf16_compare(a, b));
    let is_as_recorded = || {
        let mut found = tree_files(directory).ok()?;
        found.retain(|file| file != RECORD);
        let is_same = found.iter().eq(files.iter().map(|(name, _)| name));
        let has_hash = |(name, hash): &(String, String)| matches!(contents(&path::join(&[directory, name])), Ok(Some(bytes)) if sha256_hex(&bytes) == *hash);
        (is_same && files.iter().all(has_hash)).then_some(())
    };
    Ok(if is_as_recorded().is_some() { SkillState::Ok } else { SkillState::Modified })
}

pub(super) fn check_skill(directory: &str, force: bool) -> io::Result<()> {
    safe_parents(&path::join(&[directory, RECORD]))?;
    let state = skill_state(directory)?;
    if !force && !state.is_free() {
        return Err(io::Error::other(format!(
            "ASB will not change a {} bridge skill: {directory}. Use --force to replace it.",
            state.as_str()
        )));
    }
    Ok(())
}

pub(super) fn skill_files(source: &str) -> io::Result<Files> {
    let mut files = Files::new();
    for name in tree_files(source)? {
        if !is_safe_relative_file(&name) {
            return Err(io::Error::other(format!("Invalid bridge skill file: {name}")));
        }
        let file = path::join(&[source, &name]);
        safe_parents(&file)?;
        let missing = || io::Error::other(format!("Missing bridge skill file: {name}"));
        let bytes = contents(&file)?.ok_or_else(missing)?;
        files.push((name, bytes));
    }
    if files.is_empty() {
        return Err(io::Error::other(format!("Missing bridge skill files: {source}")));
    }
    Ok(files)
}

/// The record of the folder names exactly these files.
pub(super) fn has_files(directory: &str, files: &Files) -> bool {
    let Some(record) = read_record(directory) else { return false };
    let is_recorded = |(name, bytes): &(String, Vec<u8>)| {
        let hash = sha256_hex(bytes);
        record.iter().any(|(recorded, known)| recorded == name && *known == hash)
    };
    record.len() == files.len() && files.iter().all(is_recorded)
}

/// `None` when the installed skill is not one that ASB can compare.
pub(super) fn skill_current(directory: &str, source: &str) -> Option<bool> {
    if skill_state(directory).ok()? != SkillState::Ok {
        return None;
    }
    Some(has_files(directory, &skill_files(source).ok()?))
}

pub(super) fn copy_skill(files: &Files, directory: &str, force: bool) -> io::Result<()> {
    check_skill(directory, force)?;
    remove_all(directory)?;
    create_dir(directory, 0o777)?;
    for (name, bytes) in files {
        let file = path::join(&[directory, name]);
        create_dir(path::dirname(&file), 0o777)?;
        write_new(&file, bytes, 0o666)?;
    }
    write_record(directory, files)
}

/// A plugin folder with its owner record, staged next to it and moved in at once. `mode` is the file mode (0666: as the umask says).
pub(super) fn replace_folder(directory: &str, files: &Files, mode: u32) -> io::Result<()> {
    let parent = path::dirname(directory);
    create_dir(parent, 0o777)?;
    let staging = make_temporary_folder(&path::join(&[parent, ".asb-bridge-stage-"]))?;
    let result = (|| {
        for (name, bytes) in files {
            let file = path::join(&[&staging, name]);
            safe_parents(&file)?;
            write_new(&file, bytes, mode)?;
        }
        write_record(&staging, files)?;
        let previous = path::join(&[parent, &format!(".asb-bridge-old-{}", js::now_ms())]);
        let is_there = info(directory)?.is_some();
        if is_there {
            rename(directory, &previous)?;
        }
        rename(&staging, directory)?;
        if is_there { remove_all(&previous) } else { Ok(()) }
    })();
    let _ = remove_all(&staging);
    result
}

fn write_record(directory: &str, files: &Files) -> io::Result<()> {
    let hashes: Map<_, _> = files.iter().map(|(name, bytes)| (name.clone(), sha256_hex(bytes).into())).collect();
    let text = format!("{}\n", js::stringify_pretty(&json!({ "owner": "asb-bridge", "files": hashes })));
    write_new(&path::join(&[directory, RECORD]), text.as_bytes(), 0o600)
}

/// `writeFile(file, bytes, { flag: 'wx', mode })`
pub(super) fn write_new(file: &str, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    #[cfg(not(unix))]
    let _ = mode;
    let mut handle = options.open(file).with_path("open", file)?;
    handle.write_all(bytes).with_call("write")?;
    close_file(handle)
}

pub(super) fn rename(from: &str, to: &str) -> io::Result<()> {
    uninterrupted(|| fs::rename(from, to)).with_paths("rename", from, to)
}
