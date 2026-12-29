//! Codex: its own `codex plugin` command installs the plugin, and ASB copies the skill.

use std::io::{self, Read as _};
use std::sync::LazyLock;

use asb_core::folder::{read_dir_entries, read_dir_sorted};
use asb_core::js::{self, Lossless, Units, utf16_len, utf16_slice};
use asb_core::path;
use asb_core::platform::{Env, Platform, env_text};
use asb_core::platform_paths::{find_executable_in, strip_windows_verbatim_path};
use asb_core::process::Runner;
use asb_core::runtime_text::{read_text, uninterrupted};
use asb_core::safe_file::{contents, open_no_follow, remove_all, safe_parents};
use indexmap::IndexMap;
use regex::Regex;

use super::skill::{check_skill, copy_skill, skill_files};
use super::{
    BridgeOptions, CODEX_SKILL, PLUGIN_PROGRAM, absolute, info, is_bun, package_version, read_json, run_program,
};

const OLD_PLUGIN: &str = r#"plugins."claude-uds-bridge@leonkohli""#;
pub(super) const OLD_WARNING: &str =
    "the old claude-uds-bridge plugin is installed here; run bridge/scripts/migrate-from-claude-uds-bridge.mjs first";
pub(super) const PLUGIN: &str = r#"plugins."asb-bridge@asb""#;
pub(super) const MARKETPLACE: &str = "marketplaces.asb";
const SKILL: &str = "skills/bridge";
/// The largest file of the plugin has 0.5 MB.
const MAX_PLUGIN_FILE: u64 = 4 << 20;

/// The end of a line of a pattern with the flag `m` of JavaScript. Such a pattern takes this character here, so it fits only a single search.
pub(super) const LINE_START: &str = r"(?:^|[\n\r\u{2028}\u{2029}])";
pub(super) const LINE_END: &str = r"(?:$|[\n\r\u{2028}\u{2029}])";
pub(super) const SPACE: &str = r"[\s\u{feff}--\u{85}]*";
pub(super) const COMMENT: &str = r"(?:#[^\n\r\u{2028}\u{2029}]*)?";

/// One Codex home after an install or an uninstall.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodexResult {
    Skipped { home: String, warning: String },
    Installed { home: String },
    Removed { home: String, history_kept: String },
}

struct Target {
    home: String,
    config: String,
}

/// The sections of `config.toml` by the text of their header. This is no TOML reader: it takes each line that looks like a header.
pub(super) fn sections(text: &str) -> IndexMap<String, String> {
    static HEADER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^{SPACE}\[([^\]]+)\]{SPACE}{COMMENT}$")).unwrap());
    let mut result = IndexMap::new();
    let mut current = None;
    for line in text.split('\n') {
        if let Some(header) = HEADER.captures(line) {
            result.insert(header[1].to_owned(), String::new());
            current = Some(header[1].to_owned());
        } else if let Some(body) = current.as_ref().and_then(|name| result.get_mut(name)) {
            *body += line;
            body.push('\n');
        }
    }
    result
}

pub fn has_old_plugin(config: &str) -> bool {
    sections(config).contains_key(OLD_PLUGIN)
}

pub(super) fn read_config(home: &str) -> io::Result<String> {
    let bytes = contents(&path::join(&[home, "config.toml"]))?.unwrap_or_default();
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) fn source_value(section: Option<&String>) -> Option<Units> {
    static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
        let text = r#"("(?:\\[^\n\r\u{2028}\u{2029}]|[^"\\])*"|'[^']*')"#;
        Regex::new(&format!("{LINE_START}{SPACE}source{SPACE}={SPACE}{text}{SPACE}{COMMENT}{LINE_END}")).unwrap()
    });
    let captures = SOURCE.captures(section?)?;
    let value = match captures[1].strip_prefix('\'') {
        Some(text) => Units::from(&text[..text.len() - 1]),
        None => match js::parse_lossless(&captures[1]).ok()? {
            Lossless::String(value) => value,
            _ => return None,
        },
    };
    // The prefix has no lone surrogate, so the text before the first one decides.
    let text = value.to_string_lossy();
    let start = text.split('\u{fffd}').next().unwrap_or_default();
    let rest = value.slice(utf16_len(start) as isize, None);
    Some(rest.between(&strip_windows_verbatim_path(start), ""))
}

pub(super) fn is_enabled(section: Option<&String>) -> bool {
    static ENABLED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!("{LINE_START}{SPACE}enabled{SPACE}={SPACE}(true|false){SPACE}{COMMENT}{LINE_END}")).unwrap()
    });
    section.and_then(|section| ENABLED.captures(section)).is_some_and(|captures| &captures[1] == "true")
}

/// The versions of the plugin in the cache of Codex, oldest first.
pub(super) fn cached_versions(home: &str) -> io::Result<Vec<String>> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+$").unwrap());
    let entries = super::status::entries(&path::join(&[home, "plugins/cache/asb/asb-bridge"]))?;
    let mut versions: Vec<_> = entries
        .into_iter()
        .filter(|entry| entry.file_type.is_dir() && VERSION.is_match(&entry.name))
        .map(|entry| entry.name)
        .collect();
    versions.sort_by(|a, b| js::locale_compare_numeric(a, b));
    Ok(versions)
}

/// The installed plugin of this home is one of 1.x, whose MCP server and hook start Bun.
pub(super) fn plugin_starts_bun(home: &str, config: &IndexMap<String, String>, versions: &[String]) -> bool {
    let Some(version) = versions.last().filter(|_| config.contains_key(PLUGIN)) else { return false };
    let file = path::join(&[home, "plugins/cache/asb/asb-bridge", version, ".mcp.json"]);
    let manifest = read_json(&file);
    let Some(Lossless::Object(servers)) = manifest.as_ref().and_then(|manifest| manifest.get("mcpServers")) else {
        return false;
    };
    servers.values().any(
        |server| matches!(server.get("command"), Some(Lossless::String(command)) if is_bun(&command.to_string_lossy())),
    )
}

/// The Codex homes of a user: `.codex` and `.codex-*` with a `config.toml`.
pub(super) fn detect_homes(home: &str) -> io::Result<Vec<String>> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\.codex(?:-[^\n\r\u{2028}\u{2029}]+)?$").unwrap());
    let mut homes = Vec::new();
    for entry in read_dir_entries(home)? {
        if !entry.file_type.is_dir() || !NAME.is_match(&entry.name) {
            continue;
        }
        let directory = path::join(&[home, &entry.name]);
        if info(&path::join(&[&directory, "config.toml"]))?.is_some_and(|info| info.is_file()) {
            homes.push(directory);
        }
    }
    homes.sort_by(|a, b| js::utf16_compare(a, b));
    Ok(homes)
}

/// Whether each running Codex app-server of this home finds Bun: `None` for no such process, or for one that ASB cannot read. Only for a home whose
/// plugin starts Bun. The environment of a process can have secrets: only three names of it are read, and no error has its text.
pub fn codex_bun_on_path(home: &str, options: &BridgeOptions) -> io::Result<Option<bool>> {
    if options.platform != Platform::Linux {
        return Ok(None);
    }
    let home = absolute(home)?;
    let Ok(processes) = read_dir_sorted(options.proc_root) else { return Ok(None) };
    let (mut is_found, mut is_unknown) = (false, false);
    for pid in processes.iter().filter(|name| !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit())) {
        match app_server_finds_bun(&path::join(&[options.proc_root, pid]), &home) {
            Check::OtherProcess => {}
            Check::Unknown { is_of_home } => {
                is_unknown = true;
                is_found |= is_of_home;
            }
            Check::Bun(true) => is_found = true,
            Check::Bun(false) => return Ok(Some(false)),
        }
    }
    Ok((is_found && !is_unknown).then_some(true))
}

enum Check {
    OtherProcess,
    Unknown { is_of_home: bool },
    Bun(bool),
}

fn app_server_finds_bun(directory: &str, home: &str) -> Check {
    let Ok(line) = read_text(path::join(&[directory, "cmdline"])) else { return Check::OtherProcess };
    let mut args = line.split('\0');
    if path::basename(args.next().unwrap_or_default()) != "codex" || !args.any(|arg| arg == "app-server") {
        return Check::OtherProcess;
    }
    let Ok(text) = read_text(path::join(&[directory, "environ"])) else { return Check::Unknown { is_of_home: false } };
    let env = known_variables(&text);
    let process_home = match (env_text(&env, "CODEX_HOME"), env_text(&env, "HOME")) {
        ("", home) if path::is_absolute(home) => path::join(&[home, ".codex"]),
        (home, _) => home.to_owned(),
    };
    if !path::is_absolute(&process_home) {
        return Check::Unknown { is_of_home: false };
    }
    if !path::resolve_here(&process_home).is_ok_and(|process_home| process_home == home) {
        return Check::OtherProcess;
    }
    let find = || {
        let search_path = env.get("PATH")?;
        let mut cwd = "/".to_owned();
        if search_path.split(path::DELIMITER).any(|part| !path::is_absolute(part)) {
            let link = path::join(&[directory, "cwd"]);
            cwd = uninterrupted(|| std::fs::read_link(&link)).ok()?.to_string_lossy().into_owned();
            if !path::is_absolute(&cwd) {
                return None;
            }
        }
        find_executable_in("bun", Platform::Linux, "", search_path, &cwd).ok()
    };
    find().map_or(Check::Unknown { is_of_home: true }, |file| Check::Bun(file.is_some()))
}

fn known_variables(text: &str) -> Env {
    let mut env = Env::new();
    for field in text.split('\0') {
        // A field with no `=` loses its last character here, as in the baseline.
        let name = match field.find('=') {
            Some(end) => field[..end].into(),
            None => utf16_slice(field, 0, Some(-1)),
        };
        if ["HOME", "CODEX_HOME", "PATH"].contains(&&*name) {
            let value = field.get(name.len() + 1..).unwrap_or_default().to_owned();
            env.insert(name.into_owned(), value);
        }
    }
    env
}

pub(super) fn warn_bun(home: &str, print_error: &dyn Fn(&str)) {
    let quoted = home.replace('\'', "'\\''");
    print_error(&format!(
        "Warning: {home}: bun is missing from a running Codex app-server PATH. Codex cannot start or resume tasks. \
         Run asb bridge uninstall --codex-home '{quoted}', then make bun visible to desktop apps and restart Codex."
    ));
}

/// `file` is the codex that PATH gave; Windows needs it to see a codex.cmd.
pub(super) fn run_codex(home: &str, args: &[&str], file: &str, env: &Env, run: Runner) -> io::Result<()> {
    let mut env = env.clone();
    env.insert("CODEX_HOME".into(), absolute(home)?);
    let Err(error) = run_program(run, file, args, &env, 0)? else { return Ok(()) };
    let last_line = js::trim(&error.stderr).rsplit('\n').next().unwrap_or_default();
    let reason = utf16_slice(js::trim(last_line), 0, Some(200));
    let space = if reason.is_empty() { "" } else { " " };
    Err(io::Error::other(format!("codex {} failed.{space}{reason}", args[..args.len().min(3)].join(" "))))
}

/// Checks a home before a change. The old plugin is an answer, and no error: the other targets go on.
fn check_target(home: &str, force: bool) -> io::Result<Result<Target, CodexResult>> {
    let home = absolute(home)?;
    for file in ["config.toml", "plugins/cache/asb/asb-bridge/.check", "plugins/marketplaces/asb/.check"] {
        safe_parents(&path::join(&[&home, file]))?;
    }
    let config = read_config(&home)?;
    if has_old_plugin(&config) {
        return Ok(Err(CodexResult::Skipped { home, warning: OLD_WARNING.into() }));
    }
    check_skill(&path::join(&[&home, SKILL]), force)?;
    Ok(Ok(Target { home, config }))
}

fn failure_text(error: &io::Error, platform: Platform, command: &str) -> String {
    static IN_USE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"access is denied|being used by another process|os error (?:5|32)(?-u:\b)").unwrap()
    });
    let mut warning = error.to_string();
    if platform.is_windows() && IN_USE.is_match(&warning.to_ascii_lowercase()) {
        warning += &format!(
            " On Windows, a running Codex keeps the plugin folder in use: close Codex, then run asb bridge {command} again."
        );
    }
    warning
}

/// Codex runs the plugin of this package already. `codex plugin add` takes away the trust of the hooks when a file is new, and the program is new in
/// each build of ASB, so it only has to be there. An error is a difference. The caller refused a linked folder above both sides.
fn has_current_plugin(home: &str, root: &str) -> bool {
    let Ok(Some(Lossless::String(version))) = package_version(root) else { return false };
    let version = version.to_string_lossy();
    if !cached_versions(home).is_ok_and(|versions| versions.last() == Some(&version)) {
        return false;
    }
    let folders = [path::join(&[root, "bridge"]), path::join(&[home, "plugins/cache/asb/asb-bridge", &version])];
    has_same_files(&folders, "").unwrap_or(false)
}

fn has_same_files(folders: &[String; 2], prefix: &str) -> io::Result<bool> {
    let [package, cache] = folders.each_ref().map(|folder| read_dir_entries(path::join(&[folder, prefix])));
    let (package, cache) = (package?, cache?);
    if package.len() != cache.len() {
        return Ok(false);
    }
    for (own, cached) in package.iter().zip(&cache) {
        let file = format!("{prefix}{}", own.name);
        let is_same = own.name == cached.name
            && if own.file_type.is_dir() {
                cached.file_type.is_dir() && has_same_files(folders, &format!("{file}/"))?
            } else if PLUGIN_PROGRAM.strip_prefix("bridge/") == Some(&file) {
                info(&path::join(&[&folders[1], &file]))?.is_some_and(|info| info.is_file())
            } else {
                own.file_type.is_file() && cached.file_type.is_file() && has_same_bytes(folders, &file)?
            };
        if !is_same {
            return Ok(false);
        }
    }
    Ok(true)
}

fn has_same_bytes(folders: &[String; 2], file: &str) -> io::Result<bool> {
    let [package, cache] = folders.each_ref().map(|folder| {
        let handle = open_no_follow(path::join(&[folder, file]), Platform::CURRENT)?;
        if !handle.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut bytes = Vec::new();
        handle.take(MAX_PLUGIN_FILE + 1).read_to_end(&mut bytes).map(|_| bytes)
    });
    let package = package?;
    Ok(package.len() as u64 <= MAX_PLUGIN_FILE && package == cache?)
}

pub(super) fn install_codex(home: &str, options: &BridgeOptions) -> io::Result<CodexResult> {
    let codex = options.needed_program("codex")?;
    let root = options.checked_root()?;
    let target = match check_target(home, options.force)? {
        Ok(target) => target,
        Err(skipped) => return Ok(skipped),
    };
    let files = skill_files(&path::join(&[&root, CODEX_SKILL]))?;
    let config = sections(&target.config);
    let marketplace = config.get(MARKETPLACE);
    let has_other_source =
        marketplace.is_some() && source_value(marketplace) != Some(strip_windows_verbatim_path(&root).as_str().into());
    let is_current = !options.force
        && marketplace.is_some()
        && is_enabled(config.get(PLUGIN))
        && has_current_plugin(&target.home, &root);
    let run = |args: &[&str]| run_codex(&target.home, args, &codex, options.env, options.run);
    let result = (|| {
        // Codex 0.162.1 refuses a changed source; remove the named marketplace before add.
        if has_other_source {
            run(&["plugin", "marketplace", "remove", "asb"])?;
        }
        if has_other_source || !is_current {
            run(&["plugin", "marketplace", "add", &root])?;
        }
        // Codex 0.180.0 keeps the plugin and its trust when only the source changes.
        if is_current { Ok(()) } else { run(&["plugin", "add", "asb-bridge@asb"]) }
    })();
    if let Err(error) = result {
        let warning = failure_text(&error, options.platform, "install");
        return Ok(CodexResult::Skipped { home: target.home, warning });
    }
    copy_skill(&files, &path::join(&[&target.home, SKILL]), options.force)?;
    Ok(CodexResult::Installed { home: target.home })
}

pub(super) fn uninstall_codex(home: &str, codex: &str, options: &BridgeOptions) -> io::Result<CodexResult> {
    let home = match check_target(home, options.force)? {
        Ok(target) => target.home,
        Err(skipped) => return Ok(skipped),
    };
    let run = |args: &[&str]| run_codex(&home, args, codex, options.env, options.run);
    let result =
        run(&["plugin", "remove", "asb-bridge@asb"]).and_then(|()| run(&["plugin", "marketplace", "remove", "asb"]));
    if let Err(error) = result {
        let warning = failure_text(&error, options.platform, "uninstall");
        return Ok(CodexResult::Skipped { home, warning });
    }
    let skill = path::join(&[&home, SKILL]);
    check_skill(&skill, options.force)?;
    remove_all(&skill)?;
    let history_kept = path::join(&[&home, "plugin-state/asb-bridge"]);
    Ok(CodexResult::Removed { home, history_kept })
}
