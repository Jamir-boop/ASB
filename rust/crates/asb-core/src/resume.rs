//! Opens a CLI session again in a terminal of its own: kitty on Linux, and Windows Terminal for Pi and mcode on Windows
//! (`src/session-resume.mjs`).

use std::collections::HashSet;
use std::fs;
use std::io;
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};

use base64::prelude::{BASE64_STANDARD, Engine as _};

use crate::folder::{is_file, is_folder, read_dir_sorted};
use crate::js;
use crate::mcode::live::is_mcode_session_id;
use crate::path::{self, posix, win32};
use crate::platform::{Env, Platform, current_env};
use crate::platform_paths;
use crate::process::{ignored_output, start};
use crate::program::for_thread;
use crate::references::is_uuid;
use crate::runtime_text::uninterrupted;
use crate::safe_file::owned;

const OPEN_LIMIT: usize = 30;
const OPEN_LIMIT_MS: i64 = 60_000;
const CANNOT_OPEN: &str = "ASB cannot open this session.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResumeReply {
    Opened,
    /// A process runs the session now.
    Live,
    Refused {
        message: String,
        code: Option<&'static str>,
    },
}

fn refused(message: impl Into<String>) -> ResumeReply {
    ResumeReply::Refused { message: message.into(), code: None }
}

/// At most one open of a session at a time, and at most three opens in 60 s, with the ones that have not ended yet.
#[derive(Debug, Default)]
pub struct OpenLimit(Mutex<Opens>);

#[derive(Debug, Default)]
struct Opens {
    pending: HashSet<String>,
    opened_at_ms: Vec<i64>,
}

impl OpenLimit {
    fn opens(&self) -> MutexGuard<'_, Opens> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The place of one open, or the refusal `busy`.
    pub fn start(&self, reference: &str, now_ms: i64) -> Result<OpenSlot<'_>, ResumeReply> {
        let mut opens = self.opens();
        opens.opened_at_ms.retain(|at_ms| *at_ms > now_ms - OPEN_LIMIT_MS);
        if opens.pending.contains(reference) || opens.pending.len() + opens.opened_at_ms.len() >= OPEN_LIMIT {
            return Err(ResumeReply::Refused { message: "busy".to_owned(), code: Some("busy") });
        }
        opens.pending.insert(reference.to_owned());
        Ok(OpenSlot { limit: self, reference: reference.to_owned() })
    }
}

/// An open that has not ended. A drop frees its place.
#[derive(Debug)]
pub struct OpenSlot<'a> {
    limit: &'a OpenLimit,
    reference: String,
}

impl OpenSlot<'_> {
    /// Ends the open. Only an opened session counts for the limit, and an error is a refusal with no detail.
    pub fn finish(mut self, reply: io::Result<ResumeReply>, now_ms: i64) -> ResumeReply {
        let reply = reply.unwrap_or_else(|_| refused(CANNOT_OPEN));
        let mut opens = self.limit.opens();
        // In one step: between two, another open would count this one twice. The drop then finds no place, also not the one of a later open.
        opens.pending.remove(&std::mem::take(&mut self.reference));
        if reply == ResumeReply::Opened {
            opens.opened_at_ms.push(now_ms);
        }
        drop(opens);
        reply
    }
}

impl Drop for OpenSlot<'_> {
    fn drop(&mut self) {
        self.limit.opens().pending.remove(&self.reference);
    }
}

/// The program that resumes a session of this provider.
pub fn resume_program(provider: &str) -> Option<&'static str> {
    match provider {
        "claude-desktop-code" => Some("claude"),
        "codex" => Some("codex"),
        "antigravity" => Some("agy"),
        "pi" => Some("pi"),
        "mcode" => Some("mcode"),
        _ => None,
    }
}

/// The argv of each process of this user that runs the program `name`. `proc_dir` is `/proc` outside tests.
pub fn program_args(name: &str, proc_dir: &str) -> io::Result<Vec<Vec<String>>> {
    let is_program = |arg: &String| {
        // A Node-run Pi has argv like `node .../cli.js --session <file>`; its session key is the file path.
        path::basename(arg) == name || (name == "pi" && (arg.ends_with("/pi") || arg.contains("pi-coding-agent")))
    };
    let argv_of = |pid: &String| {
        let folder = path::join(&[proc_dir, pid]);
        if !owned(&uninterrupted(|| fs::metadata(&folder)).ok()?, Platform::CURRENT) {
            return None;
        }
        // The process ended or its command line is private.
        let line = fs::read(path::join(&[&folder, "cmdline"])).ok()?;
        let argv: Vec<String> = String::from_utf8_lossy(&line).split('\0').map(str::to_owned).collect();
        argv.iter().any(is_program).then_some(argv)
    };
    let is_pid = |name: &&String| !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit());
    Ok(read_dir_sorted(proc_dir)?.iter().filter(is_pid).filter_map(argv_of).collect())
}

/// A process of the program `name` has this session ID (for Pi, this session file) as an argument.
pub fn live_session_process(name: &str, id: &str, proc_dir: &str) -> io::Result<bool> {
    let wanted = id.to_lowercase();
    let is_session = |arg: &String| if name == "pi" { arg == id } else { arg.to_lowercase() == wanted };
    Ok(program_args(name, proc_dir)?.iter().flatten().any(is_session))
}

/// mcode refuses a profile name that is a Windows device name.
fn is_mcode_profile(profile: &str) -> bool {
    let device = profile.split('.').next().unwrap_or_default().to_ascii_lowercase();
    let is_device = match device.as_bytes() {
        b"con" | b"prn" | b"aux" | b"nul" => true,
        [b'c', b'o', b'm', digit] | [b'l', b'p', b't', digit] => matches!(digit, b'1'..=b'9'),
        _ => false,
    };
    (1..=64).contains(&profile.len())
        && profile.starts_with(|char: char| char.is_ascii_alphanumeric())
        && profile.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && !profile.contains("..")
        && !profile.ends_with('.')
        && !is_device
}

/// The profile of the data folder `.minimax-<profile>`.
fn mcode_profile(data_dir: &str, platform: Platform) -> Option<&str> {
    let base = if platform.is_windows() { win32::basename(data_dir) } else { posix::basename(data_dir) };
    base.strip_prefix(".minimax-").filter(|profile| is_mcode_profile(profile))
}

/// The session that opens again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResumeRow<'a> {
    pub provider: &'a str,
    pub external_id: &'a str,
    pub cwd: &'a str,
    pub title: &'a str,
    pub pi_session_file: Option<&'a str>,
}

/// Finds a program by its name.
pub type FindExecutable<'a> = Box<dyn Fn(&str) -> io::Result<Option<String>> + Send + Sync + 'a>;
/// Starts a program with these arguments and exactly this environment, apart from ASB: `start_detached` outside tests.
pub type StartProgram<'a> = Box<dyn Fn(&str, &[&str], &Env) -> io::Result<()> + Send + Sync + 'a>;
type FileCheck<'a> = Box<dyn Fn(&str) -> bool + Send + Sync + 'a>;

/// What an open takes from the system. Tests give their own functions.
pub struct ResumeTools<'a> {
    pub platform: Platform,
    pub home: String,
    pub proc_dir: String,
    /// The environment of ASB: the terminal gets it, with the variables of the session.
    pub env: Env,
    pub find_executable: FindExecutable<'a>,
    pub is_file: FileCheck<'a>,
    pub is_folder: FileCheck<'a>,
    pub start: StartProgram<'a>,
}

impl ResumeTools<'_> {
    pub fn system(home: &str) -> Self {
        let env = current_env();
        let search_env = env.clone();
        Self {
            platform: Platform::CURRENT,
            home: home.to_owned(),
            proc_dir: "/proc".to_owned(),
            env,
            find_executable: Box::new(move |name| {
                platform_paths::find_executable(name, Platform::CURRENT, &search_env)
            }),
            is_file: Box::new(is_file),
            is_folder: Box::new(is_folder),
            start: Box::new(start_detached),
        }
    }

    fn is_absolute(&self, file: &str) -> bool {
        if self.platform.is_windows() { win32::is_absolute(file) } else { posix::is_absolute(file) }
    }
}

/// Starts a program that goes on when ASB ends: `spawn` with `detached: true` and `stdio: 'ignore'`, then `unref`. An error is a program
/// that did not start.
pub fn start_detached(program: &str, args: &[&str], env: &Env) -> io::Result<()> {
    let mut command = Command::new(program);
    command.args(args).env_clear().envs(env);
    command.stdin(Stdio::null()).stdout(ignored_output()?).stderr(ignored_output()?);
    detach(&mut command);
    let mut child = start(&mut command)?;
    // Without a wait, the ended program stays as a zombie while ASB runs.
    let _ = std::thread::Builder::new().name("asb-child".to_owned()).spawn(for_thread(move || child.wait()));
    Ok(())
}

/// `detached: true` of a program start.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // std has no stable call for a new session. After `fork`, only async-signal-safe calls are allowed: `setsid` is one system call.
    unsafe {
        command.pre_exec(|| rustix::process::setsid().map(drop).map_err(io::Error::from));
    }
}

/// `detached: true` of a program start.
#[cfg(not(unix))]
pub fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x0000_0208); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
}

/// Opens a session in a new terminal window. `data_dir` is the folder of its app source. An error is a check or a start that failed: the
/// caller gives it to `OpenSlot::finish`.
pub fn resume_session(row: &ResumeRow, data_dir: &str, tools: &ResumeTools) -> io::Result<ResumeReply> {
    let ResumeRow { provider, external_id, cwd, .. } = *row;
    let (pi, mcode) = (provider == "pi", provider == "mcode");
    if tools.platform != Platform::Linux && !((pi || mcode) && tools.platform.is_windows()) {
        return Ok(refused(match provider {
            "pi" => "Opening Pi sessions needs kitty on Linux or Windows Terminal on Windows.",
            "mcode" => "Opening MiniMax Code sessions needs kitty on Linux or Windows Terminal on Windows.",
            _ => "CLI resume needs kitty on Linux.",
        }));
    }
    let pi_file = row.pi_session_file.unwrap_or_default();
    let valid = match provider {
        "pi" => tools.is_absolute(pi_file) && pi_file.ends_with(".jsonl") && (tools.is_file)(pi_file),
        "mcode" => is_mcode_session_id(external_id),
        _ => is_uuid(external_id),
    };
    let Some(name) = resume_program(provider).filter(|_| valid) else { return Ok(refused(CANNOT_OPEN)) };
    let session = if pi { pi_file } else { external_id };
    if tools.platform == Platform::Linux && live_session_process(name, session, &tools.proc_dir)? {
        return Ok(ResumeReply::Live);
    }
    if !tools.is_absolute(cwd) || !(tools.is_folder)(cwd) {
        return Ok(refused("The session folder is gone."));
    }
    if tools.platform.is_windows() {
        return resume_on_windows(row, name, session, data_dir, tools);
    }
    let Some(kitty) = (tools.find_executable)("kitty")? else { return Ok(refused("kitty is not installed.")) };
    let Some(binary) = (tools.find_executable)(name)? else {
        return Ok(refused(format!("{name} is not installed.")));
    };
    let mut env = tools.env.clone();
    let mut set = |key: &str, value: &str| drop(env.insert(key.to_owned(), value.to_owned()));
    let action = match name {
        "claude" => {
            // Claude reads ~/.claude.json only without CLAUDE_CONFIG_DIR. Set to ~/.claude, it reads ~/.claude/.claude.json and starts a first
            // run.
            let folder = path::current_dir().unwrap_or_default();
            if path::resolve(&folder, &[data_dir]) == path::resolve(&folder, &[&tools.home, ".claude"]) {
                env.shift_remove("CLAUDE_CONFIG_DIR");
            } else {
                set("CLAUDE_CONFIG_DIR", data_dir);
            }
            "--resume"
        }
        "codex" => {
            set("CODEX_HOME", data_dir);
            "resume"
        }
        "mcode" => {
            set("ASB_MCODE_SESSION", external_id);
            "--session"
        }
        "pi" => "--session",
        _ => "--conversation",
    };
    let mut args = vec!["--directory", cwd, &binary, action, session];
    if let Some(profile) = mcode_profile(data_dir, tools.platform).filter(|_| mcode) {
        args.extend(["--profile", profile]);
    }
    (tools.start)(&kitty, &args, &env)?;
    Ok(ResumeReply::Opened)
}

/// A Pi or mcode session opens in a new tab of its own Windows Terminal window, so ASB can find that window by name.
fn resume_on_windows(
    row: &ResumeRow,
    name: &str,
    session: &str,
    data_dir: &str,
    tools: &ResumeTools,
) -> io::Result<ResumeReply> {
    let id = row.external_id;
    let Some(wt) = (tools.find_executable)("wt")? else {
        return Ok(refused("Windows Terminal is not installed."));
    };
    let Some(pwsh) = (tools.find_executable)("pwsh")? else {
        return Ok(refused("PowerShell 7 is not installed."));
    };
    let Some(binary) = (tools.find_executable)(name)? else {
        return Ok(refused(format!("{name} is not installed.")));
    };
    let quote = |value: &str| format!("'{}'", value.replace('\'', "''"));
    let run = format!("& {} --session {}", quote(&binary), quote(session));
    let (script, window, window_variable, label) = if name == "pi" {
        let window = format!("asb-pi-{}", js::utf16_slice(id, 0, Some(8)));
        (run, window, "ASB_PI_WT_WINDOW", "Pi")
    } else {
        let profile = mcode_profile(data_dir, Platform::Windows)
            .map_or_else(String::new, |profile| format!(" --profile {}", quote(profile)));
        // The mcode session ID is set only for this one mcode: the tab stays open (-NoExit), and a later mcode there must not take it.
        let script = format!(
            "$env:ASB_MCODE_SESSION = {}; {run}{profile}; Remove-Item Env:ASB_MCODE_SESSION -ErrorAction Ignore",
            quote(id)
        );
        (script, format!("asb-mcode-{}", &id[4..12]), "ASB_MCODE_WT_WINDOW", "MiniMax Code")
    };
    let command = BASE64_STANDARD.encode(script.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
    // wt splits its command line at each `;`, so a folder or a session name must not start a second wt command.
    let wt_text = |value: &str| value.replace(';', r"\;");
    let title: String = format!("{label}: {}", row.title).chars().take(60).collect();
    let (cwd, title) = (wt_text(row.cwd), wt_text(&title));
    let mut env = tools.env.clone();
    env.insert(window_variable.to_owned(), window.clone());
    let tab = ["-w", &window, "new-tab", "-d", &cwd, "--title", &title, "--suppressApplicationTitle"];
    (tools.start)(&wt, &[&tab[..], &[&pwsh, "-NoExit", "-EncodedCommand", &command]].concat(), &env)?;
    Ok(ResumeReply::Opened)
}
