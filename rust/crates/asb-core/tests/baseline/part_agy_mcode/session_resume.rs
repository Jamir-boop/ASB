//! `test/session-resume.test.mjs`. No real terminal or agent starts: the start is a fake one, and `start_detached` runs `/bin/sh`.

use std::io;
use std::sync::Mutex;

use asb_core::platform::{Env, Platform};
use asb_core::resume::{OpenLimit, ResumeReply, ResumeRow, ResumeTools, resume_program, resume_session};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use tempfile::TempDir;

use crate::support::{at, env};

const ID: &str = "01234567-89ab-cdef-0123-456789abcdef";
const PI_FILE: &str = "/home/o'neil/.pi/agent/sessions/--w--/1_0f1e2d3c.jsonl";
const MCODE_ID: &str = "mvs_00000000000000000000000000000001";

fn codex() -> ResumeRow<'static> {
    ResumeRow { provider: "codex", external_id: ID, cwd: "/some folder", ..ResumeRow::default() }
}

fn pi() -> ResumeRow<'static> {
    ResumeRow {
        provider: "pi",
        external_id: "0f1e2d3c-4b5a-4697-8877-665544332211",
        cwd: "/some folder",
        title: "Fix it",
        pi_session_file: Some(PI_FILE),
    }
}

fn mcode() -> ResumeRow<'static> {
    ResumeRow { provider: "mcode", external_id: MCODE_ID, cwd: "/some folder", title: "Fix it", pi_session_file: None }
}

#[derive(Clone, Debug, PartialEq)]
struct Start {
    program: String,
    args: Vec<String>,
    env: Env,
}

/// A made-up system: every folder and `.jsonl` file is there, `/bin/<name>` is each program, and the starts are kept.
struct World {
    proc: TempDir,
    starts: Mutex<Vec<Start>>,
}

fn base_env() -> Env {
    env(&[("PATH", "/made-up"), ("CLAUDE_CONFIG_DIR", "/of-asb")])
}

impl World {
    fn new() -> Self {
        Self { proc: TempDir::new().unwrap(), starts: Mutex::default() }
    }

    fn tools(&self) -> ResumeTools<'_> {
        ResumeTools {
            platform: Platform::Linux,
            home: "/home/someone".to_owned(),
            proc_dir: at(&self.proc, ""),
            env: base_env(),
            find_executable: Box::new(|name| Ok(Some(format!("/bin/{name}")))),
            is_file: Box::new(|file| file.ends_with(".jsonl")),
            is_folder: Box::new(|folder| !folder.ends_with(".jsonl")),
            start: Box::new(|program, args, env| {
                let args = args.iter().map(|arg| (*arg).to_owned()).collect();
                self.starts.lock().unwrap().push(Start { program: program.to_owned(), args, env: env.clone() });
                Ok(())
            }),
        }
    }

    /// The one start of a session that opens.
    fn open(&self, row: &ResumeRow, data_dir: &str, tools: &ResumeTools) -> Start {
        assert_eq!(resume_session(row, data_dir, tools).unwrap(), ResumeReply::Opened, "{data_dir}");
        let mut starts = std::mem::take(&mut *self.starts.lock().unwrap());
        assert_eq!(starts.len(), 1);
        starts.remove(0)
    }

    fn refuse(&self, row: &ResumeRow, tools: &ResumeTools, message: &str) {
        let refused = ResumeReply::Refused { message: message.to_owned(), code: None };
        assert_eq!(resume_session(row, "/profile", tools).unwrap(), refused, "{row:?}");
        assert_eq!(*self.starts.lock().unwrap(), []);
    }
}

fn start(program: &str, args: &[&str], more: &[(&str, &str)]) -> Start {
    let mut env = base_env();
    env.extend(crate::support::env(more));
    Start { program: program.to_owned(), args: args.iter().map(|arg| (*arg).to_owned()).collect(), env }
}

fn fixed_argv(provider: &str, name: &str, action: &str, more: &[(&str, &str)]) {
    let world = World::new();
    assert_eq!(resume_program(provider), Some(name));
    let opened = world.open(&ResumeRow { provider, ..codex() }, "/profile", &world.tools());
    let binary = format!("/bin/{name}");
    assert_eq!(opened, start("/bin/kitty", &["--directory", "/some folder", &binary, action, ID], more));
}

#[test]
fn claude_fixed_argv_no_permission_flags_and_source_environment() {
    fixed_argv("claude-desktop-code", "claude", "--resume", &[("CLAUDE_CONFIG_DIR", "/profile")]);
}

#[test]
fn codex_fixed_argv_no_permission_flags_and_source_environment() {
    fixed_argv("codex", "codex", "resume", &[("CODEX_HOME", "/profile")]);
}

#[test]
fn agy_fixed_argv_no_permission_flags_and_source_environment() {
    fixed_argv("antigravity", "agy", "--conversation", &[]);
}

#[test]
fn claude_the_default_claude_source_resumes_without_claude_config_dir_so_claude_reads_claude_json() {
    let world = World::new();
    let row = ResumeRow { provider: "claude-desktop-code", ..codex() };
    let folder = |data_dir| world.open(&row, data_dir, &world.tools()).env.get("CLAUDE_CONFIG_DIR").cloned();
    assert_eq!(folder("/home/someone/.claude"), None);
    assert_eq!(folder("/home/someone/.claude/"), None);
    assert_eq!(folder("/home/someone/.claude-proxy").as_deref(), Some("/home/someone/.claude-proxy"));
}

#[test]
fn resume_refuses_invalid_ids_folders_platforms_and_missing_programs() {
    let world = World::new();
    let tools = world.tools();
    world.refuse(&ResumeRow { external_id: "--yolo", ..codex() }, &tools, "ASB cannot open this session.");
    world.refuse(&ResumeRow { provider: "opencode", ..codex() }, &tools, "ASB cannot open this session.");
    world.refuse(&ResumeRow { cwd: "relative", ..codex() }, &tools, "The session folder is gone.");
    let gone = ResumeTools { is_folder: Box::new(|_| false), ..world.tools() };
    world.refuse(&codex(), &gone, "The session folder is gone.");
    for platform in [Platform::Windows, Platform::MacOs] {
        let tools = ResumeTools { platform, ..world.tools() };
        world.refuse(&codex(), &tools, "CLI resume needs kitty on Linux.");
    }
    let nothing = ResumeTools { find_executable: Box::new(|_| Ok(None)), ..world.tools() };
    world.refuse(&codex(), &nothing, "kitty is not installed.");
    world.refuse(&codex(), &only_kitty(&world), "codex is not installed.");
}

fn only_kitty(world: &World) -> ResumeTools<'_> {
    let find = |name: &str| Ok((name == "kitty").then(|| "/kitty".to_owned()));
    ResumeTools { find_executable: Box::new(find), ..world.tools() }
}

#[test]
fn one_pending_per_reference_and_thirty_successful_opens_per_rolling_minute() {
    let limit = OpenLimit::default();
    let busy = ResumeReply::Refused { message: "busy".to_owned(), code: Some("busy") };
    let opened =
        |reference: &str, now_ms| limit.start(reference, now_ms).unwrap().finish(Ok(ResumeReply::Opened), now_ms);
    let pending = limit.start("a", 0).unwrap();
    assert_eq!(limit.start("a", 0).unwrap_err(), busy);
    assert_eq!(pending.finish(Ok(ResumeReply::Opened), 0), ResumeReply::Opened);
    // An error does not count, and its text does not show.
    let failed = limit.start("a", 0).unwrap().finish(Err(io::Error::other("/secret")), 0);
    assert_eq!(failed, ResumeReply::Refused { message: "ASB cannot open this session.".to_owned(), code: None });
    for index in 1..30 {
        let reference = format!("ref-{index}");
        assert_eq!(opened(&reference, 0), ResumeReply::Opened);
    }
    assert_eq!(limit.start("overflow", 59_999).unwrap_err(), busy);
    assert_eq!(opened("after-minute", 60_000), ResumeReply::Opened);
    // The opens that have not ended count too, and a dropped one frees its place.
    let slots: Vec<_> = (0..29).map(|index| limit.start(&format!("slot-{index}"), 60_000).unwrap()).collect();
    assert_eq!(limit.start("overflow-2", 60_000).unwrap_err(), busy);
    drop(slots);
    assert!(limit.start("overflow-2", 60_000).is_ok());
}

#[test]
fn pi_linux_opens_the_session_file_in_kitty() {
    let world = World::new();
    assert_eq!(resume_program("pi"), Some("pi"));
    let opened = world.open(&pi(), "/sessions", &world.tools());
    assert_eq!(opened, start("/bin/kitty", &["--directory", "/some folder", "/bin/pi", "--session", PI_FILE], &[]));
}

/// The programs of a made-up Windows; `missing` is not installed.
fn windows<'a>(world: &'a World, missing: &'a str) -> ResumeTools<'a> {
    let find = move |name: &str| {
        let program = match name {
            "wt" => "C:\\wt.exe",
            "pwsh" => "C:\\pwsh.exe",
            "pi" => "C:\\o'neil\\pi.cmd",
            "mcode" => "C:\\o'neil\\npm\\mcode.cmd",
            _ => panic!("{name}"),
        };
        Ok((name != missing).then(|| program.to_owned()))
    };
    ResumeTools { platform: Platform::Windows, find_executable: Box::new(find), ..world.tools() }
}

/// The start of a named Windows Terminal window, with the script of PowerShell 7 as text.
fn wt_start(window: &str, title: &str, script: &str, variable: &str) -> Start {
    let command = BASE64_STANDARD.encode(script.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
    let args = [
        "-w",
        window,
        "new-tab",
        "-d",
        "C:\\work",
        "--title",
        title,
        "--suppressApplicationTitle",
        "C:\\pwsh.exe",
        "-NoExit",
        "-EncodedCommand",
        &command,
    ];
    start("C:\\wt.exe", &args, &[(variable, window)])
}

/// A `;` in the folder and the title does not start a second wt command, and each missing program has its text.
fn windows_limits(world: &World, row: ResumeRow, name: &str, label: &str) {
    let split = ResumeRow { cwd: "C:\\a;b", title: "x; new-tab cmd", ..row };
    let args = world.open(&split, "", &windows(world, "")).args;
    assert_eq!(args[3..7], ["-d", "C:\\a\\;b", "--title", &format!("{label}: x\\; new-tab cmd")]);
    for (missing, message) in [
        ("wt", "Windows Terminal is not installed."),
        ("pwsh", "PowerShell 7 is not installed."),
        (name, &format!("{name} is not installed.")),
    ] {
        world.refuse(&row, &windows(world, missing), message);
    }
}

#[test]
fn pi_windows_opens_a_named_windows_terminal_window_with_powershell_7_and_doubled_quotes() {
    let world = World::new();
    let (file, title) = ("C:\\Users\\o'neil\\.pi\\agent\\sessions\\1.jsonl", "x".repeat(80));
    let row = ResumeRow { cwd: "C:\\work", title: &title, pi_session_file: Some(file), ..pi() };
    let script = "& 'C:\\o''neil\\pi.cmd' --session 'C:\\Users\\o''neil\\.pi\\agent\\sessions\\1.jsonl'";
    let wanted = wt_start("asb-pi-0f1e2d3c", &format!("Pi: {}", "x".repeat(56)), script, "ASB_PI_WT_WINDOW");
    assert_eq!(world.open(&row, "", &windows(&world, "")), wanted);
    windows_limits(&world, row, "pi", "Pi");
}

#[test]
fn pi_refusals_for_a_bad_file_other_platforms_and_missing_programs() {
    let world = World::new();
    for file in [Some("relative.jsonl"), Some("/a/b.json"), None] {
        let row = ResumeRow { pi_session_file: file, ..pi() };
        world.refuse(&row, &world.tools(), "ASB cannot open this session.");
    }
    let no_file = ResumeTools { is_file: Box::new(|_| false), ..world.tools() };
    world.refuse(&pi(), &no_file, "ASB cannot open this session.");
    let mac = ResumeTools { platform: Platform::MacOs, ..world.tools() };
    world.refuse(&pi(), &mac, "Opening Pi sessions needs kitty on Linux or Windows Terminal on Windows.");
    world.refuse(&pi(), &only_kitty(&world), "pi is not installed.");
}

#[test]
fn mcode_linux_opens_the_session_id_and_passes_only_a_profile_style_source_folder() {
    let world = World::new();
    assert_eq!(resume_program("mcode"), Some("mcode"));
    for (data_dir, profile) in [("/home/test/.minimax", &[][..]), ("/home/test/.minimax-work", &["--profile", "work"])]
    {
        let args = [&["--directory", "/some folder", "/bin/mcode", "--session", MCODE_ID], profile].concat();
        let opened = world.open(&mcode(), data_dir, &world.tools());
        assert_eq!(opened, start("/bin/kitty", &args, &[("ASB_MCODE_SESSION", MCODE_ID)]));
    }
}

#[test]
fn mcode_rejects_a_bad_id_other_platforms_and_missing_programs() {
    let world = World::new();
    world.refuse(&ResumeRow { external_id: "mvs_bad", ..mcode() }, &world.tools(), "ASB cannot open this session.");
    let mac = ResumeTools { platform: Platform::MacOs, ..world.tools() };
    world.refuse(&mcode(), &mac, "Opening MiniMax Code sessions needs kitty on Linux or Windows Terminal on Windows.");
    world.refuse(&mcode(), &only_kitty(&world), "mcode is not installed.");
}

#[test]
fn mcode_windows_opens_a_named_windows_terminal_window_with_powershell_7_the_quoted_profile_and_the_window_name_in_env()
{
    let world = World::new();
    let (id, title) = ("mvs_0123abcd000000000000000000000009", "y".repeat(80));
    let row = ResumeRow { external_id: id, cwd: "C:\\work", title: &title, ..mcode() };
    for (data_dir, profile) in [
        ("C:\\Users\\o\\.minimax", ""),
        ("C:\\Users\\o\\.minimax-work.2", " --profile 'work.2'"),
        ("C:\\Users\\o\\.minimax-nul", ""),
        ("C:\\Users\\o\\.minimax-a..b", ""),
    ] {
        let script = format!(
            "$env:ASB_MCODE_SESSION = '{id}'; & 'C:\\o''neil\\npm\\mcode.cmd' --session '{id}'{profile}; Remove-Item \
             Env:ASB_MCODE_SESSION -ErrorAction Ignore"
        );
        let title = format!("MiniMax Code: {}", "y".repeat(46));
        let wanted = wt_start("asb-mcode-0123abcd", &title, &script, "ASB_MCODE_WT_WINDOW");
        assert_eq!(world.open(&row, data_dir, &windows(&world, "")), wanted);
    }
    windows_limits(&world, row, "mcode", "MiniMax Code");
}

/// `/proc` and `/bin/sh`.
#[cfg(unix)]
mod live {
    use std::fs;

    use asb_core::resume::{live_session_process, program_args, start_detached};

    use super::*;

    /// Gives process 101 of the made-up `/proc` this argv.
    fn run_as(world: &World, args: &[&str]) {
        fs::create_dir_all(world.proc.path().join("101")).unwrap();
        fs::write(world.proc.path().join("101/cmdline"), args.join("\0")).unwrap();
    }

    #[test]
    fn only_a_process_of_this_user_with_the_exact_binary_and_id_prevents_a_second_writer() {
        let world = World::new();
        let proc = at(&world.proc, "");
        fs::create_dir(world.proc.path().join("100")).unwrap();
        let is_live = || live_session_process("claude", ID, &proc).unwrap();
        let prefixed = format!("prefix{ID}");
        for args in [["/bin/claude-extra", ID], ["claude", &prefixed], ["codex", ID]] {
            run_as(&world, &args);
            assert!(!is_live(), "{args:?}");
        }
        run_as(&world, &["node", "/bin/claude", "--resume", &ID.to_uppercase()]);
        assert!(is_live());
        let row = ResumeRow { provider: "claude-desktop-code", ..codex() };
        assert_eq!(resume_session(&row, "/profile", &world.tools()).unwrap(), ResumeReply::Live);
        // A process of another user does not count: init, which belongs to root.
        let init = String::from_utf8(fs::read("/proc/1/cmdline").unwrap_or_default()).unwrap_or_default();
        let name = asb_core::path::basename(init.split('\0').next().unwrap());
        if !rustix::process::getuid().is_root() && !name.is_empty() {
            std::os::unix::fs::symlink("/proc/1", world.proc.path().join("1")).unwrap();
            assert_eq!(program_args(name, &proc).unwrap(), Vec::<Vec<String>>::new());
        }
    }

    #[test]
    fn pi_a_live_pi_process_with_the_session_file_in_its_argv_is_live() {
        let world = World::new();
        let is_live = || live_session_process("pi", PI_FILE, &at(&world.proc, "")).unwrap();
        let longer = format!("{PI_FILE}x");
        for args in [&["node", "/opt/cli.js", "--session", PI_FILE][..], &["vim", PI_FILE], &["/usr/bin/pi", &longer]] {
            run_as(&world, args);
            assert!(!is_live(), "{args:?}");
        }
        for program in [&["/usr/bin/pi"][..], &["node", "/usr/lib/node_modules/@x/pi-coding-agent/dist/cli.js"]] {
            run_as(&world, &[program, &["--session", PI_FILE]].concat());
            assert!(is_live(), "{program:?}");
        }
        assert_eq!(resume_session(&pi(), "", &world.tools()).unwrap(), ResumeReply::Live);
    }

    #[test]
    fn mcode_a_live_mcode_process_with_the_exact_session_id_is_live() {
        let world = World::new();
        let is_live = || live_session_process("mcode", MCODE_ID, &at(&world.proc, "")).unwrap();
        run_as(&world, &["/usr/bin/mcode", "--session", &format!("{MCODE_ID}x")]);
        assert!(!is_live());
        run_as(&world, &["/usr/bin/mcode", "--session", MCODE_ID]);
        assert!(is_live());
        assert_eq!(resume_session(&mcode(), "", &world.tools()).unwrap(), ResumeReply::Live);
    }

    /// Not in a baseline test: the program gets exactly the given environment and leads its own session, and a missing program is an error.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_detached_program_has_only_the_given_environment_and_its_own_session() {
        let folder = TempDir::new().unwrap();
        let (file, vars) = (at(&folder, "out"), env(&[("PATH", "/usr/bin:/bin"), ("MADE_UP", "yes")]));
        let script =
            "read -r stat < /proc/$$/stat; echo \"$$ $MADE_UP [$HOME] $stat\" > \"$0.tmp\"; mv \"$0.tmp\" \"$0\"";
        start_detached("/bin/sh", &["-c", script, &file], &vars).unwrap();
        let text = (0..500).find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            fs::read_to_string(&file).ok()
        });
        let text = text.unwrap();
        let words: Vec<&str> = text.split(' ').collect();
        // PID, the variables, and of `stat` the session.
        assert_eq!((&words[1..3], words[3 + 5]), (&["yes", "[]"][..], words[0]), "{text}");
        let missing = start_detached(&at(&folder, "none"), &[], &vars).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        // `stdio: 'ignore'`: the program can also read its outputs, and gets the end of the file.
        let file = at(&folder, "reads");
        let script = "cat <&1 && cat <&2 && : > \"$0\"";
        start_detached("/bin/sh", &["-c", script, &file], &vars).unwrap();
        let is_there = |_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            fs::exists(&file).unwrap()
        };
        assert!((0..500).any(is_there));
    }
}
