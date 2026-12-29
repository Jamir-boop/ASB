//! The move from the old plugin `claude-uds-bridge` to ASB Bridge (`bridge/scripts/migrate-from-claude-uds-bridge.mjs`). Only a checkout has the script.

use std::fs::{self, Metadata};
use std::io;
use std::sync::LazyLock;

use asb_core::folder::{read_dir_entries, read_dir_sorted};
use asb_core::js;
use asb_core::path::{basename, dirname, join};
use asb_core::runtime_text::{SystemCall as _, read_text, uninterrupted};
use asb_core::safe_file::create_dir;
use regex::Regex;

use super::claude::install_claude;
use super::codex::{COMMENT, LINE_END, LINE_START, SPACE, install_codex, run_codex};
use super::{
    BridgeOptions, CodexResult, PLUGIN_PROGRAM, SkillState, absolute, has_old_plugin, info, is_real_folder, next_steps,
    run_program, skill_state,
};

/// The word before the arguments of the script.
pub const MIGRATE_COMMAND: &str = "migrate-from-claude-uds-bridge";
const USAGE: &str = "Use: node bridge/scripts/migrate-from-claude-uds-bridge.mjs [--apply] [--codex-home <path> ...]";
const OLD_STATE: &str = "plugin-state/claude-uds-bridge";
const NEW_STATE: &str = "plugin-state/asb-bridge";
const REMOVE_PLUGIN: &[&str] = &["plugin", "remove", "claude-uds-bridge@leonkohli"];
const REMOVE_MARKETPLACE: &[&str] = &["plugin", "marketplace", "remove", "leonkohli"];

fn failure(message: String) -> io::Error {
    io::Error::other(message)
}

fn safe_parents(file: &str) -> io::Result<()> {
    let mut folder = dirname(file);
    while folder != dirname(folder) {
        if info(folder)?.is_some_and(|info| !info.is_dir()) {
            return Err(failure(format!("Migration will not use a linked or non-directory path: {folder}")));
        }
        folder = dirname(folder);
    }
    Ok(())
}

#[cfg(unix)]
fn link_count(_file: &str, info: &Metadata) -> io::Result<u64> {
    Ok(std::os::unix::fs::MetadataExt::nlink(info))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn link_count(file: &str, _info: &Metadata) -> io::Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let handle = fs::File::open(file).with_path("open", file)?;
    let mut data = BY_HANDLE_FILE_INFORMATION::default();
    // std has no stable call for this number. The handle is open, and the structure is complete.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut data) } == 0 {
        return Err(io::Error::last_os_error()).with_path("lstat", file);
    }
    Ok(data.nNumberOfLinks.into())
}

/// A file with one name.
fn is_single_file(file: &str, info: &Metadata) -> io::Result<bool> {
    Ok(info.is_file() && link_count(file, info)? == 1)
}

/// The file is there. A link or another non-file is an error.
fn safe_file(file: &str) -> io::Result<bool> {
    safe_parents(file)?;
    match info(file)? {
        None => Ok(false),
        Some(info) if is_single_file(file, &info)? => Ok(true),
        Some(_) => Err(failure(format!("Migration will not use a linked or non-file path: {file}"))),
    }
}

fn check_state(folder: &str) -> io::Result<()> {
    safe_parents(folder)?;
    match info(folder)? {
        None => return Ok(()),
        Some(info) if info.is_dir() => {}
        Some(_) => {
            return Err(failure(format!("Migration will not use a linked or non-directory state path: {folder}")));
        }
    }
    for name in read_dir_sorted(folder)? {
        let file = join(&[folder, &name]);
        match info(&file)? {
            Some(info) if info.is_dir() => check_state(&file)?,
            Some(info) if is_single_file(&file, &info)? => {}
            _ => return Err(failure(format!("Migration will not use a linked or non-file state path: {file}"))),
        }
    }
    Ok(())
}

fn check_empty(folder: &str) -> io::Result<()> {
    if is_real_folder(folder)? && !read_dir_sorted(folder)?.is_empty() {
        return Err(failure(format!("Target state folder is not empty: {folder}")));
    }
    Ok(())
}

fn check_skill(home: &str) -> io::Result<()> {
    let folder = join(&[home, "skills/bridge"]);
    safe_parents(&join(&[&folder, ".asb-bridge.json"]))?;
    match skill_state(&folder)? {
        SkillState::Ok | SkillState::Missing => Ok(()),
        state => Err(failure(format!("Migration will not change a {} bridge skill: {folder}", state.as_str()))),
    }
}

fn check_runtime_file(root: &str, name: &str) -> io::Result<()> {
    let file = join(&[root, name]);
    let is_there = if name == PLUGIN_PROGRAM {
        // A package has it as a second name of `bin/asb`.
        safe_parents(&file)?;
        info(&file)?.is_some_and(|info| info.is_file())
    } else {
        safe_file(&file)?
    };
    if is_there { Ok(()) } else { Err(failure(format!("Missing ASB Bridge runtime file: {name}"))) }
}

/// A line of `ps -eo pid,args` with a Codex, or with a receiver of the old plugin.
fn is_codex_process(line: &str) -> bool {
    let words: Vec<&str> = line.split(js::is_white_space).filter(|word| !word.is_empty()).collect();
    let [pid, program, args @ ..] = &words[..] else { return false };
    let command = line.trim_start_matches(js::is_white_space).strip_prefix(*pid).unwrap_or_default();
    let command = command.trim_start_matches(js::is_white_space);
    let name = basename(program);
    pid.bytes().all(|byte| byte.is_ascii_digit())
        && !command.contains(['\r', '\u{2028}', '\u{2029}'])
        && (*program == "/usr/lib/chatgpt/ChatGPT"
            || name == "codex"
            || matches!(name, "node" | "bun") && args.iter().any(|arg| matches!(basename(arg), "codex" | "codex.js"))
            || words[1..].contains(&"--receive")
                && words[1..].iter().any(|word| word.contains("claude-uds-bridge") && word.ends_with("/dist/hook.js")))
}

fn check_processes(options: &BridgeOptions) -> io::Result<()> {
    let Ok(Ok(output)) = run_program(options.run, "ps", &["-eo", "pid,args"], options.env, 0) else {
        return Err(failure("Migration cannot check running processes with ps.".into()));
    };
    let lines: Vec<_> = output.stdout.split('\n').filter(|line| is_codex_process(line)).collect();
    if lines.is_empty() {
        return Ok(());
    }
    Err(failure(format!("Codex processes are running. Quit them before migration:\n{}", lines.join("\n"))))
}

/// A Codex home with something of the old plugin.
struct OldHome {
    path: String,
    has_plugin: bool,
    has_marketplace: bool,
}

impl OldHome {
    fn find(path: String) -> io::Result<Option<Self>> {
        static MARKETPLACE: LazyLock<Regex> = LazyLock::new(|| {
            let header = r"\[marketplaces\.leonkohli\]";
            Regex::new(&format!("{LINE_START}{SPACE}{header}{SPACE}{COMMENT}{LINE_END}")).unwrap()
        });
        let file = join(&[&path, "config.toml"]);
        let config = if safe_file(&file)? { read_text(&file)? } else { String::new() };
        let home = Self { has_plugin: has_old_plugin(&config), has_marketplace: MARKETPLACE.is_match(&config), path };
        let is_old = home.has_plugin || home.has_marketplace || info(&home.old_state())?.is_some();
        Ok(is_old.then_some(home))
    }

    fn old_state(&self) -> String {
        join(&[&self.path, OLD_STATE])
    }

    fn new_state(&self) -> String {
        join(&[&self.path, NEW_STATE])
    }

    /// The arguments of the Codex commands that remove the old plugin.
    fn removals(&self) -> impl Iterator<Item = &'static [&'static str]> {
        let commands = [(self.has_plugin, REMOVE_PLUGIN), (self.has_marketplace, REMOVE_MARKETPLACE)];
        commands.into_iter().filter_map(|(is_needed, args)| is_needed.then_some(args))
    }

    fn check(&self, refusals: &mut Refusals) {
        let new_state = self.new_state();
        refusals.check(check_state(&self.old_state()));
        refusals.check(check_state(&new_state));
        refusals.check(check_empty(&new_state));
        for folder in [
            "plugins/cache/leonkohli/claude-uds-bridge",
            "plugins/marketplaces/leonkohli",
            "plugins/cache/asb/asb-bridge",
            "plugins/marketplaces/asb",
        ] {
            refusals.check(safe_parents(&join(&[&self.path, folder, ".check"])));
        }
        refusals.check(check_skill(&self.path));
    }

    fn install(&self, codex: &str, options: &BridgeOptions) -> io::Result<()> {
        // The old folder stays until all installs succeed, so that a failed one can run again.
        create_dir(self.old_state(), 0o700)?;
        for args in self.removals() {
            run_codex(&self.path, args, codex, options.env, options.run)?;
        }
        match install_codex(&self.path, options)? {
            CodexResult::Skipped { warning, .. } => {
                Err(failure(format!("Codex did not remove the old plugin from {}: {warning}", self.path)))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Default)]
struct Refusals(Vec<String>);

impl Refusals {
    fn check<T>(&mut self, result: io::Result<T>) -> Option<T> {
        result.map_err(|error| self.0.push(error.to_string())).ok()
    }
}

/// `.codex` and `.codex-<name>` in the home folder.
fn find_homes(options: &BridgeOptions) -> io::Result<Vec<String>> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\.codex(?:-[^\n\r\u{2028}\u{2029}]+)?$").expect("a constant pattern"));
    let home = options.home()?;
    let entries = read_dir_entries(&home)?.into_iter();
    let folders = entries.filter(|entry| entry.file_type.is_dir() && NAME.is_match(&entry.name));
    let mut homes: Vec<_> = folders.map(|entry| join(&[&home, &entry.name])).collect();
    homes.sort_by(|a, b| js::utf16_compare(a, b));
    Ok(homes)
}

/// Moves each Codex home, or prints what it would do. The result is the exit code.
pub fn migrate(args: &[&str], options: &BridgeOptions) -> io::Result<i32> {
    let print = options.print;
    let (mut is_applied, mut paths) = (false, Vec::new());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match (*arg, args.as_slice().first()) {
            ("--apply", _) => is_applied = true,
            ("--codex-home", Some(home)) if !home.is_empty() && !home.starts_with("--") => {
                let home = absolute(home)?;
                if !paths.contains(&home) {
                    paths.push(home);
                }
                args.next();
            }
            _ => return Err(failure(USAGE.into())),
        }
    }

    let mut refusals = Refusals::default();
    if paths.is_empty() {
        paths = refusals.check(find_homes(options)).unwrap_or_default();
    }
    let homes = paths.into_iter().filter_map(|path| refusals.check(OldHome::find(path)).flatten());
    let homes: Vec<_> = homes.collect();
    if homes.is_empty() && refusals.0.is_empty() {
        print("Nothing to migrate.");
        return Ok(0);
    }
    let claude_home = options.claude_home()?;
    for home in &homes {
        print(&format!(
            "Codex {}:\n  Keep {} until all installs succeed; create it if missing.",
            home.path,
            home.old_state()
        ));
        for args in home.removals() {
            print(&format!("  codex {}", args.join(" ")));
        }
        print("  Install ASB Bridge and the $bridge skill.");
    }
    if !homes.is_empty() {
        print(&format!("Claude {claude_home}: install the /bridge skill once."));
    }
    for home in &homes {
        print(&format!("  After all installs succeed: Rename {} to {}.", home.old_state(), home.new_state()));
    }

    refusals.check(check_processes(options));
    let codex = refusals.check(options.needed_program("codex")).unwrap_or_default();
    let root = options.root()?;
    for file in [
        ".agents/plugins/marketplace.json",
        PLUGIN_PROGRAM,
        "bridge/agent-skills/codex/bridge/SKILL.md",
        "bridge/agent-skills/codex/bridge/agents/openai.yaml",
        "bridge/agent-skills/claude/bridge/SKILL.md",
    ] {
        refusals.check(check_runtime_file(&root, file));
    }
    for home in &homes {
        home.check(&mut refusals);
    }
    if !homes.is_empty() {
        refusals.check(check_skill(&claude_home));
    }
    if !refusals.0.is_empty() {
        for reason in &refusals.0 {
            (options.print_error)(&format!("Refused: {reason}"));
        }
        return Ok(1);
    }
    if !is_applied {
        print("Dry run only. Use --apply to migrate.");
        return Ok(0);
    }

    for home in &homes {
        home.install(&codex, options)?;
    }
    install_claude(&claude_home, options)?;
    // A closed stdout ends the program at a print, so all moves come before it.
    let mut moved = Vec::new();
    let result = homes.iter().try_for_each(|home| {
        let (from, to) = (home.old_state(), home.new_state());
        uninterrupted(|| fs::rename(&from, &to)).with_paths("rename", &from, &to)?;
        moved.push(&home.path);
        Ok::<_, io::Error>(())
    });
    for path in moved {
        print(&format!("Codex {path}: migrated."));
    }
    result?;
    print(&next_steps(true, true, false));
    Ok(0)
}
