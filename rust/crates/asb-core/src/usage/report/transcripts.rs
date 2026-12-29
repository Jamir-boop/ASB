//! The places of the usage: the transcript folders, their files, and the databases of the enabled sources.

use std::collections::{HashMap, HashSet};
use std::{io, vec};

use crate::data_cache::{StatSignature, path_signature};
use crate::folder::{FolderEntry, read_dir_entries};
use crate::js;
use crate::path::{self, basename, dirname};
use crate::pi::pi_sessions_dir;
use crate::platform::{Env, env_text};
use crate::platform_paths::expand_home;
use crate::reader::ReaderSource;
use crate::usage::scan::FileApp;

/// An app source of the settings, as `readSources` gives it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageSource {
    pub is_enabled: bool,
    pub provider: String,
    pub source: ReaderSource,
}

/// A folder with transcripts of one app.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptRoot {
    pub root: String,
    pub app: FileApp,
    /// The only file name that counts (Grok).
    pub file_name: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DatabaseProvider {
    OpenCode,
    Mcode,
}

/// The data folder of an app that keeps its sessions in databases.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DatabaseRoot {
    pub provider: DatabaseProvider,
    pub data_dir: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageRoots {
    pub transcripts: Vec<TranscriptRoot>,
    pub databases: Vec<DatabaseRoot>,
}

/// The first source of each resolved transcript root owns that root. An error is a relative path in a process folder that is gone.
pub fn usage_roots(sources: &[UsageSource], home: &str, env: &Env) -> io::Result<UsageRoots> {
    let mut roots = UsageRoots::default();
    let mut add = |root: &str, app: FileApp, file_name: Option<&'static str>| {
        let root = path::resolve_here(root)?;
        if roots.transcripts.iter().all(|other| other.root != root) {
            roots.transcripts.push(TranscriptRoot { root, app, file_name });
        }
        io::Result::Ok(())
    };
    let mut databases = Vec::new();
    for UsageSource { provider, source, .. } in sources.iter().filter(|source| source.is_enabled) {
        let mut add_database = |provider: DatabaseProvider| {
            let database = DatabaseRoot { provider, data_dir: path::resolve_here(&source.data_dir)? };
            if !databases.contains(&database) {
                databases.push(database);
            }
            io::Result::Ok(())
        };
        match provider.as_str() {
            "codex" => {
                add(&path::join(&[&source.data_dir, "sessions"]), FileApp::Codex, None)?;
                add(&path::join(&[&source.data_dir, "archived_sessions"]), FileApp::Codex, None)?;
            }
            "claude-desktop-code" if source.projects_dir.is_empty() => {
                add(&path::join(&[home, ".claude", "projects"]), FileApp::Claude, None)?;
            }
            "claude-desktop-code" => add(&source.projects_dir, FileApp::Claude, None)?,
            "opencode" => add_database(DatabaseProvider::OpenCode)?,
            "mcode" => add_database(DatabaseProvider::Mcode)?,
            _ => {}
        }
    }
    let grok_home = match js::trim(env_text(env, "GROK_HOME")) {
        "" => path::join(&[home, ".grok"]),
        folder => folder.to_owned(),
    };
    let grok_home = path::resolve_here(&expand_home(&grok_home, home))?;
    add(&path::join(&[&grok_home, "sessions"]), FileApp::Grok, Some("updates.jsonl"))?;
    add(&pi_sessions_dir(env, home)?, FileApp::Pi, None)?;
    roots.databases = databases;
    Ok(roots)
}

/// A transcript file with its size and change time at the listing.
#[derive(Clone, Debug, PartialEq)]
pub struct Transcript {
    pub file: String,
    pub app: FileApp,
    pub info: StatSignature,
}

/// An open folder of the listing.
struct OpenFolder {
    path: String,
    /// The names of its files.
    names: HashSet<String>,
    entries: vec::IntoIter<FolderEntry>,
}

/// Adds the transcripts below a root, each folder in the order of its names. An unreadable folder or file has no usage.
pub fn list_transcripts(root: &TranscriptRoot, transcripts: &mut Vec<Transcript>, pause: &mut dyn FnMut()) {
    let open = |path: String| -> Option<OpenFolder> {
        let entries = read_dir_entries(&path).ok()?;
        let files = entries.iter().filter(|entry| entry.file_type.is_file());
        let names = files.map(|entry| entry.name.clone()).collect();
        Some(OpenFolder { path, names, entries: entries.into_iter() })
    };
    // A list of the open folders, not a recursion: a folder tree has no limit for its depth on Windows.
    let mut folders: Vec<_> = open(root.root.clone()).into_iter().collect();
    while let Some(folder) = folders.last_mut() {
        let Some(FolderEntry { name, file_type }) = folder.entries.next() else {
            folders.pop();
            continue;
        };
        let file = path::join(&[&folder.path, &name]);
        if file_type.is_dir() {
            folders.extend(open(file));
        } else if file_type.is_file() {
            let is_transcript = match root.file_name {
                Some(file_name) => name == file_name,
                None => {
                    name.ends_with(".jsonl")
                        || name
                            .strip_suffix(".zst")
                            .is_some_and(|plain| plain.ends_with(".jsonl") && !folder.names.contains(plain))
                }
            };
            if is_transcript && let Ok(info) = path_signature(&file) {
                transcripts.push(Transcript { file, app: root.app, info });
            }
        }
        pause();
    }
}

fn plain_name(file: &str) -> &str {
    let name = basename(file);
    name.strip_suffix(".zst").unwrap_or(name)
}

/// The newest `max_count` transcripts, newest first.
pub fn select_transcripts(mut transcripts: Vec<Transcript>, max_count: usize) -> Vec<Transcript> {
    // Archiving can move a rollout between the two root listings; the archived path owns that file name.
    let mut codex_files = HashMap::new();
    for (index, Transcript { file, .. }) in
        transcripts.iter().enumerate().filter(|(_, transcript)| transcript.app == FileApp::Codex)
    {
        let owner = codex_files.entry(plain_name(file).to_owned()).or_insert(index);
        if file.split(path::SEP).any(|part| part == "archived_sessions") {
            *owner = index;
        }
    }
    let mut index = 0;
    transcripts.retain(|transcript| {
        index += 1;
        transcript.app != FileApp::Codex || codex_files.get(plain_name(&transcript.file)) == Some(&(index - 1))
    });
    // shortcut: only the 10,000 newest transcript files count, so the scan and the cache stay bounded; raise MAX_CACHE_FILES if All time needs more.
    transcripts
        .sort_by(|a, b| b.info.mtime_ms.total_cmp(&a.info.mtime_ms).then_with(|| js::locale_compare(&a.file, &b.file)));
    transcripts.truncate(max_count);
    transcripts
}

/// The UUID at the end of a name.
fn uuid_at_end(name: &str) -> Option<&str> {
    let uuid = name.get(name.len().checked_sub(36)?..)?;
    let is_uuid = uuid.bytes().enumerate().all(|(at, byte)| match at {
        8 | 13 | 18 | 23 => byte == b'-',
        _ => byte.is_ascii_hexdigit(),
    });
    is_uuid.then_some(uuid)
}

/// The session ID of a transcript file, from its path (empty when the path has none): the UUID at the end of a Codex rollout name, the Claude
/// transcript name (a subagent transcript belongs to the session folder above `subagents`), the Grok session folder, and the Pi session file
/// name (its UUID after the time).
pub fn session_id_of(file: &str, app: FileApp) -> &str {
    let name = plain_name(file);
    let name = name.strip_suffix(".jsonl").unwrap_or(name);
    let folder = dirname(file);
    match app {
        FileApp::Codex => uuid_at_end(name).unwrap_or_default(),
        FileApp::Claude if basename(folder) == "subagents" => basename(dirname(folder)),
        FileApp::Claude => name,
        FileApp::Grok => basename(folder),
        FileApp::Pi => uuid_at_end(name).unwrap_or(name),
    }
}
