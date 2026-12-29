//! Which sessions can take a message now: the live inboxes from one read of the Claude registry folders (`liveDesktopInboxes`, `inboxStatus`), the
//! folders where the receivers register, and the installed bridges.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::tasks::scan_work;
use asb_core::claude::registry::{ClaudeRegistry, LiveRecords};
use asb_core::folder::is_file;
use asb_core::js::{self, truthy};
use asb_core::mcode::live::mcode_bridge_id;
use asb_core::opencode::rows::open_code_bridge_id;
use asb_core::path;
use asb_core::pi::pi_agent_dir;
use asb_core::platform::{Env, Platform, env_text};
use asb_core::reader::FileScan;
use asb_core::row::{BridgeCoverage, Row, key, phone_message_source};
use asb_core::runtime_text::{read_text, uninterrupted};
use asb_core::sources::AppSource;
use regex::Regex;

use super::{Switchboard, claude_home_of};
use crate::status::CLAUDE;
use crate::targets::session_candidates;

/// The sessions with a messaging socket, by the ID that their row has.
#[derive(Default)]
pub(super) struct Inboxes {
    /// The records of each Claude source.
    claude_records: HashMap<String, LiveRecords>,
    /// The `hostSessionId` of the Claude app.
    pub desktop: HashSet<String>,
    /// Every Claude Code CLI process, also one with no socket.
    pub cli: HashSet<String>,
    /// The session IDs of the ASB Bridge receivers, by their entrypoint.
    bridges: HashMap<&'static str, HashSet<String>>,
}

/// The providers with an ASB Bridge receiver, in the order of the reads.
const RECEIVERS: [(&str, &str); 5] = [
    ("opencode", "opencode-asb-bridge"),
    ("codex", "codex-asb-bridge"),
    ("antigravity", "agy-asb-bridge"),
    ("pi", "pi-asb-bridge"),
    ("mcode", "mcode-asb-bridge"),
];

/// If a row can take a message at all, and if its receiver is live.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct InboxStatus {
    pub is_supported: bool,
    pub is_live: bool,
}

fn open_code_plugin(env: &Env, home: &str) -> String {
    let config = match env_text(env, "XDG_CONFIG_HOME") {
        "" => path::join(&[home, ".config"]),
        folder => folder.to_owned(),
    };
    path::join(&[&config, "opencode", "plugins", "asb-bridge"])
}

/// The Claude home where the receivers of Codex, agy, Pi, and mcode register, as the Bridge itself finds it.
pub(crate) fn claude_config_home(env: &Env, home: &str) -> String {
    match env_text(env, "CLAUDE_CONFIG_DIR") {
        folder if path::is_absolute(folder) => folder.to_owned(),
        _ => path::join(&[home, ".claude"]),
    }
}

/// The Claude home of the OpenCode receivers: the one of the record of the plugin, else the usual one. It reads a file.
pub(crate) fn open_code_bridge_home(env: &Env, home: &str) -> String {
    let record = read_text(path::join(&[&open_code_plugin(env, home), "asb-bridge.json"])).ok();
    let record = record.and_then(|text| js::parse(&text).ok());
    let folder = record.as_ref().and_then(|record| record.get("claudeConfigDir")?.as_str());
    folder.filter(|folder| path::is_absolute(folder)).map_or_else(|| claude_config_home(env, home), str::to_owned)
}

/// The section `[plugins."asb-bridge@asb"]` of the `config.toml` of a Codex home has `enabled = true`: the record that `asb bridge status` reads. A
/// table key with dots starts with the same text, so the name must end at `]`.
fn is_codex_bridge_on(config: &str) -> bool {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        // The baseline takes no comment before a CRLF: its `.` stops at the carriage return.
        Regex::new(r#"^[\s\u{feff}--\u{85}]*\[plugins\.(?:'asb-bridge@asb'|"asb-bridge@asb")\][\s\u{feff}--\u{85}]*(?:#[^\r\u{2028}\u{2029}]*)?$"#)
            .expect("a constant pattern")
    });
    static ENABLED: LazyLock<Regex> = LazyLock::new(|| {
        // `^` and `$` with the flag `m` of JavaScript: a line also ends at a lone carriage return, U+2028, and U+2029.
        const START: &str = r"(?:^|[\n\r\u{2028}\u{2029}])";
        const END: &str = r"(?:$|[\n\r\u{2028}\u{2029}])";
        const SPACE: &str = r"[\s\u{feff}--\u{85}]*";
        const COMMENT: &str = r"(?:#[^\n\r\u{2028}\u{2029}]*)?";
        let pattern = format!("{START}{SPACE}enabled{SPACE}={SPACE}true{SPACE}{COMMENT}{END}");
        Regex::new(&pattern).expect("a constant pattern")
    });
    let is_header = |line: &&str| HEADER.is_match(line);
    let is_section = |line: &&str| js::trim(line).starts_with('[');
    let mut lines = config.split('\n').skip_while(|line| !is_header(line));
    lines.next().is_some()
        && ENABLED.is_match(&lines.take_while(|line| !is_section(line)).collect::<Vec<_>>().join("\n"))
}

/// Which bridges are installed. It reads files.
fn installed_bridges(sources: &[AppSource], env: &Env, home: &str) -> BridgeCoverage {
    let plugin = open_code_plugin(env, home);
    let is_codex_on = |source: &AppSource| {
        let data_dir = source.data_dir();
        source.is_enabled()
            && source.provider() == "codex"
            && path::is_absolute(&data_dir)
            && read_text(path::join(&[&data_dir, "config.toml"])).is_ok_and(|config| is_codex_bridge_on(&config))
    };
    BridgeCoverage {
        opencode: ["index.js", "asb-bridge.json"].iter().all(|file| is_file(&path::join(&[&plugin, file]))),
        codex: sources.iter().any(is_codex_on),
        // The paths of the bundles are fixed by their installs.
        agy: is_file(&path::join(&[home, ".local", "share", "asb-bridge", "agy", "agy.js"])),
        pi: pi_agent_dir(env, home)
            .is_ok_and(|folder| is_file(&path::join(&[&folder, "extensions", "asb-bridge", "index.js"]))),
    }
}

/// The records of each folder, which two sources or bridges can share. A folder that cannot be read has none.
fn read_folders(folders: Vec<String>, registry: &ClaudeRegistry, platform: Platform) -> Vec<LiveRecords> {
    let mut reads: HashMap<String, LiveRecords> = HashMap::new();
    let read = |folder: String| {
        let real = uninterrupted(|| std::fs::canonicalize(&folder));
        let real = real.map_or_else(|_| folder.clone(), |real| real.to_string_lossy().into_owned());
        let records =
            || registry.read_folder(&folder, platform.is_windows(), &FileScan::untrusted()).unwrap_or_default();
        reads.entry(real).or_insert_with(records).clone()
    };
    folders.into_iter().map(read).collect()
}

/// `row[key]` is an object, a text, or a number that counts as true.
fn is_on(row: &Row, key: &str) -> bool {
    row.fields.get(key).is_some_and(truthy)
}

impl Inboxes {
    pub(super) fn status(&self, row: &Row) -> InboxStatus {
        let (provider, surface, id) = (row.text(key::PROVIDER), row.text(key::SURFACE), row.text(key::EXTERNAL_ID));
        if provider == CLAUDE {
            // A CLI session that two sources list has no single origin.
            let is_cli = surface == "cli" && row.flag(key::CHAT) && !row.hidden.shared_cli;
            let is_live = if is_cli {
                let records = self.claude_records.get(row.text(key::SOURCE_ID));
                let records = records.map_or(&[][..], |records| records.as_slice());
                let mut candidates = session_candidates(records, id, false);
                let first = candidates.next();
                first.is_some_and(|record| record.entrypoint.as_deref() == Some("cli")) && candidates.next().is_none()
            } else {
                surface == "app" && self.desktop.contains(id)
            };
            return InboxStatus { is_supported: is_cli || surface == "app", is_live };
        }
        let is_closed = is_on(row, key::ARCHIVED) || is_on(row, key::REMOTE_CACHE);
        let is_agy_child = provider == "antigravity" && row.flag("isSubagent");
        let Some((_, entrypoint)) =
            RECEIVERS.iter().find(|(known, _)| *known == provider && !is_closed && !is_agy_child)
        else {
            return InboxStatus::default();
        };
        let receiver_id = match provider {
            "opencode" => open_code_bridge_id(id),
            "mcode" => mcode_bridge_id(id),
            _ => id.to_owned(),
        };
        let is_live = self.bridges.get(entrypoint).is_some_and(|ids| ids.contains(&receiver_id));
        InboxStatus { is_supported: true, is_live }
    }
}

impl Switchboard {
    /// One read of the registry folders for these rows, without a binder call for each row; a send checks again with the binder. Without a machine ID,
    /// nothing can take a message.
    pub(super) async fn inboxes(&self, sources: &[AppSource], machine_id: &str, rows: &[&Row]) -> Inboxes {
        let mut inboxes = Inboxes::default();
        if machine_id.is_empty() {
            return inboxes;
        }
        let options = self.options();
        let is_enabled =
            |provider: &str| sources.iter().any(|source| source.is_enabled() && source.provider() == provider);
        let has_row =
            |provider: &str| rows.iter().any(|row| !row.flag(key::REMOTE) && row.text(key::PROVIDER) == provider);
        let claude: Vec<&AppSource> =
            sources.iter().filter(|source| source.is_enabled() && source.provider() == CLAUDE).collect();
        let mut folders: Vec<String> =
            claude.iter().map(|source| path::join(&[&claude_home_of(source, &options.home), "sessions"])).collect();
        // The bundles of agy, Pi, and mcode are installed for the app itself, not for a source, so a row alone asks for the read.
        let receivers: Vec<_> = RECEIVERS
            .into_iter()
            .filter(|(provider, _)| {
                has_row(provider) && (!matches!(*provider, "opencode" | "codex") || is_enabled(provider))
            })
            .collect();
        let (env, home, registry, platform) =
            (options.env.clone(), options.home.clone(), options.claude_registry.clone(), options.platform);
        let providers: Vec<&str> = receivers.iter().map(|(provider, _)| *provider).collect();
        let read = scan_work(move || {
            folders.extend(providers.into_iter().map(|provider| {
                let home = if provider == "opencode" {
                    open_code_bridge_home(&env, &home)
                } else {
                    claude_config_home(&env, &home)
                };
                path::join(&[&home, "sessions"])
            }));
            read_folders(folders, &registry, platform)
        });
        let mut reads = read.await.unwrap_or_default().into_iter();
        for (source, records) in claude.into_iter().zip(reads.by_ref()) {
            self.add_claude(&mut inboxes, source, &records, rows);
            inboxes.claude_records.insert(source.id(), records);
        }
        for ((_, entrypoint), records) in receivers.into_iter().zip(reads) {
            let is_receiver = |record: &&asb_core::claude::registry::LiveRecord| {
                record.messaging_socket_path.is_some() && record.entrypoint.as_deref() == Some(entrypoint)
            };
            let ids = records.iter().filter(is_receiver).map(|record| record.session_id.clone());
            inboxes.bridges.insert(entrypoint, ids.collect());
        }
        inboxes
    }

    fn add_claude(&self, inboxes: &mut Inboxes, source: &AppSource, records: &LiveRecords, rows: &[&Row]) {
        let mut owned = HashSet::new();
        for record in records.iter() {
            let entrypoint = record.entrypoint.as_deref();
            if entrypoint == Some("cli") {
                inboxes.cli.insert(record.session_id.clone());
            }
            if record.messaging_socket_path.is_none() {
                continue;
            }
            match entrypoint {
                Some("claude-desktop" | "claude-desktop-3p") => {
                    inboxes.desktop.extend(record.host_session_id.clone());
                }
                Some("sdk-cli") if self.wake().owned_process(&record.session_id) == Some(record.pid) => {
                    owned.insert(&*record.session_id);
                }
                _ => {}
            }
        }
        // The hidden process that ASB started for a row of the app: the binder takes its record.
        let is_owned = |row: &&&Row| {
            let ids = row.hidden.cli_session_ids.as_deref().unwrap_or_default();
            !row.flag(key::REMOTE)
                && row.text(key::SOURCE_ID) == source.id()
                && row.text(key::PROVIDER) == CLAUDE
                && row.text(key::SURFACE) == "app"
                && ids.iter().any(|id| owned.contains(&**id))
        };
        inboxes.desktop.extend(rows.iter().filter(is_owned).map(|row| row.text(key::EXTERNAL_ID).to_owned()));
    }

    /// The relay start rule of the phone messages: with no other member the relay runs only for a source that can take one.
    pub async fn has_phone_message_source(&self) -> bool {
        let sources = self.sources().await.unwrap_or_default();
        let (env, home) = (self.options().env.clone(), self.options().home.clone());
        let work = scan_work(move || {
            let installed = installed_bridges(&sources, &env, &home);
            let enabled: Vec<String> =
                sources.iter().filter(|source| source.is_enabled()).map(AppSource::provider).collect();
            phone_message_source(enabled.iter().map(String::as_str), installed)
        });
        work.await.unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same home of a Claude source and of a receiver of ASB Bridge, also through a link.
    #[test]
    fn a_folder_that_two_readers_share_is_read_one_time() {
        let home = tempfile::tempdir().unwrap();
        let folder = |name: &str| home.path().join(name).to_str().unwrap().to_owned();
        for name in ["first", "second"] {
            std::fs::create_dir(folder(name)).unwrap();
        }
        let same = if cfg!(unix) { folder("link") } else { folder("first") };
        #[cfg(unix)]
        std::os::unix::fs::symlink(folder("first"), &same).unwrap();
        let folders = vec![folder("first"), folder("first"), same, folder("second")];
        let reads = read_folders(folders, &ClaudeRegistry::default(), Platform::CURRENT);
        let is_first = |records| std::sync::Arc::ptr_eq(&reads[0], records);
        assert_eq!(reads.iter().map(is_first).collect::<Vec<_>>(), [true, true, true, false]);
    }

    #[test]
    fn only_the_own_section_of_the_bridge_plugin_turns_it_on() {
        for (config, is_on) in [
            ("\u{feff}[plugins.'asb-bridge@asb']\n\u{feff}enabled=true", true),
            ("[plugins.'asb-bridge@asb'] # x\u{2028}y\nenabled=true", false),
            ("[plugins.'asb-bridge@asb'] # x\u{2029}y\nenabled=true", false),
            ("[plugins.\"asb-bridge@asb\"]\nenabled = true\n", true),
            ("  [plugins.'asb-bridge@asb'] # own\nname = 1\n enabled=true # yes\n", true),
            ("  [plugins.'asb-bridge@asb'] \r\nname = 1\r\n enabled=true # yes\r\n", true),
            ("[plugins.'asb-bridge@asb'] # own\r\nenabled=true\r\n", false),
            ("[plugins.\"asb-bridge@asb\"]\nenabled = false\n", false),
            ("[plugins.\"asb-bridge@asb\"]\n[other]\nenabled = true\n", false),
            ("[plugins.\"asb-bridge@asb\".settings]\nenabled = true\n", false),
            ("[plugins.\"asb-bridge@asb\"]\nenabled = truely\n", false),
            ("[plugins.\"asb-bridge@asb'\"]\nenabled = true\n", false),
            ("enabled = true\n", false),
            ("", false),
            ("[plugins.\"asb-bridge@asb\"]\n# on\u{2028}enabled = true", true),
            ("[plugins.\"asb-bridge@asb\"]\n# on\u{2029}enabled = true", true),
            ("[plugins.\"asb-bridge@asb\"]\nx = 1\renabled = true", true),
            ("[plugins.\"asb-bridge@asb\"]\nenabled = true # a\rb", true),
            ("[plugins.\"asb-bridge@asb\"]\nenabled = true # a\u{2028}b", true),
            ("[plugins.\"asb-bridge@asb\"]\nx = 1 enabled = true", false),
            ("[plugins.\"asb-bridge@asb\"]\n# on\u{85}enabled = true", false),
        ] {
            assert_eq!(is_codex_bridge_on(config), is_on, "{config:?}");
        }
    }
}
