//! `asb agent claude-hook|codex-hook|agy-hook|mcode-hook install|remove|status`: the output of the installers in `asb_core::hook_install`.
//! `asb features` calls them too. An error is one that no code of 1.26.0 catches, for example a process folder that is gone.

use std::io;
use std::path::Path;

use asb_core::hook_install::agy::{
    NO_AGY, agy_home, agy_hook_status, agy_hooks_file, agy_launcher, agy_settings_file, agy_title_status,
    change_agy_hook, change_agy_title, usable_launcher,
};
use asb_core::hook_install::mcode::{change_mcode_hook, mcode_hook_status, mcode_hooks_file};
use asb_core::hook_install::{
    CANNOT_WRITE, HookAction, INVALID_SETTINGS, NOT_FOUND, PermissionRequestHook, QUESTIONS_ONLY, SETTINGS_CHANGED,
    claude, codex, home_form, phone_hook_launcher, read_hook_targets,
};
use asb_core::js::{Lossless, stringify_lossless};
use asb_core::mcode::live::mcode_data_dir;
use asb_core::path;
use asb_core::platform::{Env, Platform, env_text, home_dir};
use asb_core::program;
use asb_core::sources::AppSource;

use super::USAGE;
use super::text::printable;
use crate::hook::{object, text_of};

const CHANGED_MESSAGE: &str = "Settings changed during the install. Run it again.";

/// What the installers use. `asb features` and the tests give their own.
pub struct HookSetup<'a> {
    pub env: &'a Env,
    pub platform: Platform,
    pub log: &'a dyn Fn(&str),
    pub error: &'a dyn Fn(&str),
    /// Gets each temporary file; for tests.
    pub before_rename: &'a dyn Fn(&Path) -> io::Result<()>,
}

impl<'a> HookSetup<'a> {
    pub fn new(env: &'a Env) -> Self {
        Self {
            env,
            platform: Platform::CURRENT,
            log: &program::log,
            error: &program::log_error,
            before_rename: &|_| Ok(()),
        }
    }

    fn refuse(&self, code: i32, message: &str) -> io::Result<HookReply> {
        (self.error)(message);
        Ok(HookReply { code, states: Vec::new() })
    }
}

/// The result of a command: its exit code, and the state or the result of each target.
#[derive(Debug, PartialEq, Eq)]
pub struct HookReply {
    pub code: i32,
    pub states: Vec<&'static str>,
}

/// A result that needs the user.
fn is_refused(result: &str) -> bool {
    [INVALID_SETTINGS, SETTINGS_CHANGED, CANNOT_WRITE].contains(&result)
}

/// `None` is `status`.
fn action_of(word: Option<&str>) -> Option<Option<HookAction>> {
    match word? {
        "install" => Some(Some(HookAction::Install)),
        "remove" => Some(Some(HookAction::Remove)),
        "status" => Some(None),
        _ => None,
    }
}

/// The name of the field with the state or the result.
fn result_key(action: Option<HookAction>) -> &'static str {
    if action.is_none() { "state" } else { "result" }
}

/// `<action> [<option> <path>]`, with one `--json` at any place. `Err` has the text for a wrong command line.
struct SetupArgs<'a> {
    action: Option<HookAction>,
    path: Option<&'a str>,
    is_json: bool,
}

impl<'a> SetupArgs<'a> {
    fn of(args: &'a [String], option: &str) -> Result<Self, String> {
        let words: Vec<_> = args.iter().map(String::as_str).filter(|arg| *arg != "--json").collect();
        let action = action_of(words.first().copied()).filter(|_| args.len() <= words.len() + 1);
        let path = match words[..] {
            [_] => None,
            [_, flag, path] if flag == option => Some(path),
            _ => return Err(USAGE.to_owned()),
        };
        let action = action.ok_or(USAGE)?;
        if path.is_some_and(|path| !path::is_absolute(path) || path.contains(|char: char| char.is_ascii_control())) {
            return Err(format!("ASB agent: {option} needs an absolute path."));
        }
        Ok(Self { action, path, is_json: args.len() > words.len() })
    }
}

/// The permission hook of one app.
struct App {
    name: &'static str,
    /// The word of the command.
    command: &'static str,
    option: &'static str,
    hook: &'static PermissionRequestHook,
    targets: fn(&[AppSource]) -> Vec<String>,
    no_targets: &'static str,
}

static CLAUDE: App = App {
    name: "Claude",
    command: "claude-hook",
    option: "--config-dir",
    hook: &claude::HOOK,
    targets: claude::hook_targets,
    no_targets: "No Claude profiles.",
};
static CODEX: App = App {
    name: "Codex",
    command: "codex-hook",
    option: "--codex-home",
    hook: &codex::HOOK,
    targets: codex::hook_targets,
    no_targets: "No Codex homes.",
};

/// `asb agent claude-hook`. `args` start with the action.
pub fn claude_hook(args: &[String], setup: &HookSetup) -> io::Result<HookReply> {
    hook_setup(&CLAUDE, args, setup)
}

pub fn codex_hook(args: &[String], setup: &HookSetup) -> io::Result<HookReply> {
    hook_setup(&CODEX, args, setup)
}

fn hook_setup(app: &App, args: &[String], setup: &HookSetup) -> io::Result<HookReply> {
    let platform = setup.platform;
    let is_codex = app.command == CODEX.command;
    let SetupArgs { action, path, is_json } = match SetupArgs::of(args, app.option) {
        Ok(args) => args,
        Err(message) => return setup.refuse(2, &message),
    };
    let is_install = action == Some(HookAction::Install);
    let launcher =
        if action == Some(HookAction::Remove) { String::new() } else { phone_hook_launcher(setup.env, platform)? };
    if is_install && launcher.is_empty() {
        return setup.refuse(
            1,
            &match platform {
                Platform::Windows => {
                    "ASB cannot find asb.cmd. Install ASB with npm and put its launcher on PATH.".to_owned()
                }
                _ => format!("Run {} install from the installed asb (ASB_INSTALLED_LAUNCHER is not set).", app.command),
            },
        );
    }
    let has_any = |bad: &[char]| launcher.contains(|char: char| char.is_control() || bad.contains(&char));
    // A .cmd launcher is still parsed by cmd.exe when Claude starts it through PowerShell.
    if is_install && platform.is_windows() && has_any(&['"', '%', '^', '&', '|', '<', '>', '!']) {
        let message = "The installed launcher path has a shell or control character. The hook cannot use it.";
        return setup.refuse(1, message);
    }
    if is_install && !platform.is_windows() && is_codex && has_any(&['\'']) {
        let message = "The installed launcher path has a quote or a control character. The Codex hook cannot use it.";
        return setup.refuse(1, message);
    }
    let folders = match path {
        Some(folder) => vec![path::resolve_here(folder)?],
        None => read_hook_targets(setup.env, platform, app.targets)?,
    };
    let targets = match action {
        None => app.hook.status(&folders, &launcher, platform),
        Some(action) => app.hook.change(action, &folders, &launcher, platform, setup.before_rename),
    };
    let home = home_dir()?;
    let shown = |folder: &str| printable(&home_form(folder, &home));
    if is_json {
        let row = |dir: &str, state| object([("dir", text_of(dir)), (result_key(action), text_of(state))]);
        let rows = targets.iter().map(|target| row(&target.dir, target.state)).collect();
        (setup.log)(&stringify_lossless(&object([("targets", Lossless::Array(rows))])));
    } else {
        let lines = targets.iter().map(|target| {
            let state = match target.state {
                QUESTIONS_ONLY => "questions only (run asb agent claude-hook install for approvals)",
                state => state,
            };
            format!("{} {}: {state}", app.name, shown(&target.dir))
        });
        let lines = lines.collect::<Vec<_>>().join("\n");
        (setup.log)(if lines.is_empty() { app.no_targets } else { &lines });
    }
    let states = targets.iter().map(|target| target.state).collect();
    if action.is_none() {
        return Ok(HookReply { code: 0, states });
    }
    let mut is_failed = targets.iter().any(|target| is_refused(target.state));
    if is_codex && is_install {
        for target in targets.iter().filter(|target| target.state == NOT_FOUND) {
            (setup.error)(&format!("Codex has not run here (no {}).", shown(&target.dir)));
            is_failed = true;
        }
    }
    if targets.iter().any(|target| target.state == SETTINGS_CHANGED) {
        (setup.error)(CHANGED_MESSAGE);
    }
    Ok(HookReply { code: is_failed.into(), states })
}

/// `asb agent agy-hook install|remove|status [--file <path>] [--json]`. Without --file: ~/.gemini/config/hooks.json.
pub fn agy_hook_setup(args: &[String], setup: &HookSetup) -> io::Result<HookReply> {
    let platform = setup.platform;
    let SetupArgs { action, path, is_json } = match SetupArgs::of(args, "--file") {
        Ok(args) => args,
        Err(message) => return setup.refuse(2, &message),
    };
    let home = agy_home(setup.env, platform)?;
    let file = path.map_or_else(|| Ok(agy_hooks_file(&home)), path::resolve_here)?;
    let title_file = agy_settings_file(&home);
    let launcher = agy_launcher(setup.env, platform)?;
    if action == Some(HookAction::Install) && launcher.is_empty() {
        return setup.refuse(
            1,
            match platform {
                Platform::Windows => "Run agy-hook install from the installed asb (no asb.cmd found).",
                _ => "Run agy-hook install from the installed asb (ASB_INSTALLED_LAUNCHER is not set).",
            },
        );
    }
    if action == Some(HookAction::Install) && !usable_launcher(&launcher, platform) {
        return setup.refuse(1, match platform {
            Platform::Windows => {
                "The installed launcher path has a quote, a percent sign, or a control character. The agy hook cannot use it."
            }
            _ => "The installed launcher path has a quote or a control character. The agy hook cannot use it.",
        });
    }
    let shown = |file: &str| printable(&home_form(file, &home));
    let (state, title_state) = match action {
        None => (agy_hook_status(&file, &launcher, platform), agy_title_status(&title_file, &launcher, platform)),
        Some(action) => {
            let result = change_agy_hook(action, &file, &launcher, platform, setup.before_rename);
            if result == NO_AGY {
                let folder = shown(path::dirname(path::dirname(&file)));
                return setup.refuse(1, &format!("agy has not run for this user (no {folder})."));
            }
            (result, change_agy_title(action, &title_file, &launcher, platform, setup.before_rename))
        }
    };
    if is_json {
        let row = |file, state, kind| {
            object([("file", text_of(file)), (result_key(action), text_of(state)), ("kind", text_of(kind))])
        };
        let rows = vec![row(&file, state, "hooks"), row(&title_file, title_state, "title")];
        (setup.log)(&stringify_lossless(&object([("targets", Lossless::Array(rows))])));
    } else {
        let (file, title_file) = (shown(&file), shown(&title_file));
        (setup.log)(&format!("agy hook ({file}): {state}\nagy title ({title_file}): {title_state}"));
    }
    let states = vec![state, title_state];
    if action.is_none() {
        return Ok(HookReply { code: 0, states });
    }
    if [state, title_state].contains(&SETTINGS_CHANGED) {
        (setup.error)(CHANGED_MESSAGE);
    }
    Ok(HookReply { code: (is_refused(state) || is_refused(title_state)).into(), states })
}

/// `asb agent mcode-hook install|remove|status [--file <path>] [--data-dir <dir>] [--json]`
pub fn mcode_hook_setup(args: &[String], setup: &HookSetup) -> io::Result<HookReply> {
    const USAGE: &str = "Usage: asb agent mcode-hook install|remove|status [--file <path>] [--data-dir <dir>] [--json]";
    let platform = setup.platform;
    let mut words = args.iter().map(String::as_str).filter(|arg| *arg != "--json");
    let action = action_of(words.next());
    let (mut file, mut data_dir) = (None, None);
    while let Some(flag) = words.next() {
        // As in 1.26.0, an option with no value counts as absent.
        match flag {
            "--file" => file = words.next(),
            "--data-dir" => data_dir = words.next(),
            _ => return setup.refuse(2, USAGE),
        }
    }
    let [file, data_dir] = [file, data_dir].map(|path| path.filter(|path| !path.is_empty()));
    let Some(action) = action.filter(|_| [file, data_dir].into_iter().flatten().all(path::is_absolute)) else {
        return setup.refuse(2, USAGE);
    };
    let home = match env_text(setup.env, if platform.is_windows() { "USERPROFILE" } else { "HOME" }) {
        "" => home_dir()?,
        home => home.to_owned(),
    };
    let data_dir = data_dir.map_or_else(|| mcode_data_dir(setup.env, &home), path::resolve_here)?;
    let file = file.map_or_else(|| Ok(mcode_hooks_file(&data_dir)), path::resolve_here)?;
    let launcher = agy_launcher(setup.env, platform)?;
    if action == Some(HookAction::Install) && launcher.is_empty() {
        return setup.refuse(1, "Run mcode-hook install from the installed asb.");
    }
    if action == Some(HookAction::Install) && !usable_launcher(&launcher, platform) {
        return setup.refuse(1, "The installed launcher path cannot run the mcode hook.");
    }
    let state = match action {
        None => mcode_hook_status(&file, &launcher, platform),
        Some(action) => change_mcode_hook(action, &file, &launcher, platform, setup.before_rename),
    };
    (setup.log)(&if args.iter().any(|arg| arg == "--json") {
        stringify_lossless(&object([("file", text_of(&file)), (result_key(action), text_of(state))]))
    } else {
        format!("mcode hook ({file}): {state}")
    });
    Ok(HookReply { code: (action.is_some() && is_refused(state)).into(), states: vec![state] })
}
