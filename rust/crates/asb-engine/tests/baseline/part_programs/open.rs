//! The opener parts of `asb-runtime`, `app-raise`, `app-sources`, `opencode-kitty`, `opencode-rune`, `switchboard`, `claude-remote-data`, `pi-data`,
//! `mcode-data`, `mcode-windows`, and `antigravity-focus` (`test/*.test.mjs`). The rows are made up: the tests of the board have their build.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asb_core::agy::records::AgyRecord;
use asb_core::agy::screen::KittyTools;
use asb_core::focus::{AGY_FOCUS_ERROR, ProcessIdentity};
use asb_core::js::now_ms;
use asb_core::mcode::rows::{MCODE_KITTY_FOCUS_ERROR, MCODE_WT_FOCUS_ERROR, McodeTools};
use asb_core::opener::OpenError;
use asb_core::pi::{PI_FOCUS_ERROR, PI_WT_FOCUS_ERROR};
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, pid_alive};
use asb_core::reader::LoadError;
use asb_core::thread::Field;
use asb_engine::load::OpenCodePrograms;
use asb_engine::open::*;
use asb_engine::snapshot::Raise;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::support::{at, env, in_own_process, short_folder};

const UUID: &str = "01234567-89ab-cdef-0123-456789abcdef";
const TOKEN: &str = "asb_token-1:2";

/// The programs that an open started: `["start", <program>, <arguments>, <token>]`, `["open", …, <time limit in ms>]` for a system opener, and
/// `["kitty", <arguments>]`.
#[derive(Clone, Default)]
pub struct Calls(Arc<Mutex<Vec<Value>>>);

impl Calls {
    fn add(&self, call: Value) {
        self.0.lock().unwrap().push(call);
    }

    pub fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// The token of an environment, in both variables.
fn token_of(env: &Env) -> &str {
    assert_eq!(env.get("XDG_ACTIVATION_TOKEN"), env.get("DESKTOP_STARTUP_ID"));
    env.get("XDG_ACTIVATION_TOKEN").map_or("", String::as_str)
}

/// A system with no record, no process, no desktop file, no kitty, and no Rune. Each start and each opener works.
pub fn closed_tools(platform: Platform, env: &Env, calls: &Calls) -> OpenTools {
    let mut env = env.clone();
    // Never the application folders of this PC.
    for name in ["XDG_DATA_HOME", "XDG_DATA_DIRS", "XDG_CONFIG_HOME", "XDG_CONFIG_DIRS"] {
        env.entry(name.to_owned()).or_insert_with(|| "/none".to_owned());
    }
    let (opened, started, mcode_started) = (calls.clone(), calls.clone(), calls.clone());
    let none = || "/none".to_owned();
    OpenTools {
        home: none(),
        env,
        platform,
        agy_records_dir: none(),
        pi_records_dir: none(),
        kitty_tools: KittyTools {
            home: none(),
            proc_dir: none(),
            start_of: Box::new(|_| None),
            exec: Box::new(|_, _| Err(RunError::default())),
            wait: Box::new(|_| {}),
        },
        mcode: McodeTools {
            platform,
            proc_dir: none(),
            records_dir: none(),
            query: Box::new(|_, _| Ok(Vec::new())),
            is_alive: Box::new(|_| false),
            hook_records: Box::new(|()| Vec::new()),
            start_of: Box::new(|_| None),
            live_sessions: Box::new(|()| Some(HashSet::new())),
            find_executable: Box::new(|_| Ok(None)),
            start: Box::new(move |program, args, env| {
                mcode_started.add(json!(["start", program, args, token_of(env)]));
                Ok(())
            }),
        },
        kitty: Arc::new(|_| Err(RunError::default())),
        agy_kitty: Arc::new(|_| Err(RunError::default())),
        find_rune: Arc::new(|| None),
        run_opener: Box::new(move |program, args, options| {
            let limit = options.timeout.map(|limit| limit.as_millis() as u64);
            opened.add(json!(["open", program, args, options.activation_token, limit]));
            Ok(())
        }),
        start: Box::new(move |program, args, env| {
            started.add(json!(["start", program, args, token_of(env)]));
            Ok(())
        }),
    }
}

/// A kitty that keeps its calls and gives this list of windows.
fn kitty(calls: &Calls, list: &'static str) -> asb_engine::load::Kitty {
    let calls = calls.clone();
    Arc::new(move |args| {
        calls.add(json!(["kitty", args]));
        Ok(if args.contains(&"ls") { list.to_owned() } else { String::new() })
    })
}

pub fn open_with(
    tools: OpenTools,
    programs: Option<OpenCodePrograms>,
    row: &Row,
    request: &OpenRequest,
) -> Result<Opened, OpenError> {
    let programs = programs.map(Rc::new);
    let opener = Opener::new(tools, Box::new(move || ready(Ok(programs.clone()))));
    run(opener.open(row, request.clone()))
}

pub fn programs() -> Option<OpenCodePrograms> {
    Some(OpenCodePrograms { kitty: "/usr/bin/kitty".into(), opencode: "/usr/bin/opencode".into() })
}

fn error(text: &str) -> Result<Opened, OpenError> {
    Err(OpenError(text.into()))
}

fn app(id: &str) -> Option<Raise> {
    Some(Raise::App(id.into()))
}

fn opened(method: &str, raise: Option<Raise>) -> Result<Opened, OpenError> {
    Ok(Opened { method: method.into(), raise })
}

/// The usual open on Linux with these tools.
fn open(tools: OpenTools, fields: &Value) -> Result<Opened, OpenError> {
    open_with(tools, None, &row(fields), &OpenRequest::default())
}

fn launcher(launcher: &str) -> OpenRequest {
    OpenRequest { launcher: launcher.into(), ..OpenRequest::default() }
}

fn via(via: &str) -> OpenRequest {
    OpenRequest { via: Some(via.into()), ..OpenRequest::default() }
}

const NO_OPEN: &str = "This session cannot open from ASB.";
const NO_LINK: &str = "This session has no direct desktop link.";
const NO_OPENCODE: &str = "OpenCode cannot open one session from a link.";

fn codex() -> Value {
    json!({ "id": UUID, "provider": "codex", "canOpen": true, "appDeepLink": format!("codex://threads/{UUID}") })
}

fn claude(id: &str) -> Value {
    let link = if id.starts_with("local_") { format!("continue?session={id}") } else { id.to_owned() };
    json!({ "id": format!("claude:{id}"), "externalId": id, "provider": "claude-desktop-code", "canOpen": true,
        "appDeepLink": format!("claude://code/{link}") })
}

fn local() -> Value {
    claude(&format!("local_{UUID}"))
}

fn sessions() -> [Value; 4] {
    [codex(), local(), claude("cse_observed-session"), claude("session_observed-session")]
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap()
}

/// `asb-runtime`; also the Claude link of `switchboard` and `claude-remote-data`.
#[test]
fn asb_keeps_all_validated_existing_session_url_commands_and_opener_results() {
    for (platform, program) in [(Platform::Linux, "xdg-open"), (Platform::MacOs, "open"), (Platform::Windows, "cmd")] {
        for row in sessions() {
            let calls = Calls::default();
            let method = if row["provider"] == "codex" { "codex-deeplink" } else { "claude-desktop-deeplink" };
            assert_eq!(open(closed_tools(platform, &Env::new(), &calls), &row), opened(method, None));
            let link = text(&row, "appDeepLink");
            let args = if platform.is_windows() { json!(["/c", "start", "", link]) } else { json!([link]) };
            assert_eq!(calls.take(), [json!(["open", program, args, "", 5000])]);
        }
    }
}

fn write(file: &str, text: &str, mode: u32) {
    fs::write(file, text).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
}

/// `asb-runtime`: the opener part. The tests of `asb_core` have the environment of `run_opener`.
#[test]
fn the_wayland_token_reaches_each_opener_as_both_variables_in_a_copy_of_the_engine_environment() {
    let folder = short_folder();
    let program = at(&folder, "claude-personal");
    write(&program, "#!/bin/sh\nexit 0\n", 0o755);
    let engine = env(&[("PATH", "/made-up"), ("XDG_ACTIVATION_TOKEN", "old"), ("DESKTOP_STARTUP_ID", "old")]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let calls = Calls::default();
    for (platform, token, wanted) in
        [(Platform::Linux, TOKEN, TOKEN), (Platform::Linux, "", "old"), (Platform::MacOs, TOKEN, "old")]
    {
        let request = OpenRequest { activation_token: token.into(), ..launcher(&program) };
        let mut tools = closed_tools(platform, &engine, &calls);
        let kept = seen.clone();
        tools.start = Box::new(move |program, args, env| {
            let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
            kept.lock().unwrap().push((program.to_owned(), args, env.clone()));
            Ok(())
        });
        assert_eq!(open_with(tools, None, &row(&codex()), &request), opened("codex-source-launcher", None));
        let mut env = closed_tools(platform, &engine, &calls).env;
        env.insert("XDG_ACTIVATION_TOKEN".into(), wanted.into());
        env.insert("DESKTOP_STARTUP_ID".into(), wanted.into());
        let link = text(&codex(), "appDeepLink").to_owned();
        assert_eq!(seen.lock().unwrap().pop(), Some((program.clone(), vec![link], env)));
    }
    for session in [codex(), local()] {
        let request = OpenRequest { activation_token: TOKEN.into(), ..OpenRequest::default() };
        let tools = closed_tools(Platform::Linux, &engine, &calls);
        open_with(tools, None, &row(&session), &request).unwrap();
        let link = text(&session, "appDeepLink");
        assert_eq!(calls.take(), [json!(["open", "xdg-open", [link], TOKEN, 5000])]);
    }
}

/// `asb-runtime`, and the ends of `switchboard` (a CLI or remote session) and `claude-remote-data`.
#[test]
fn asb_rejects_changed_ids_providers_links_and_unavailable_opens_before_it_runs_a_command() {
    let calls = Calls::default();
    let refused = |fields: &Value, wanted: &str| {
        assert_eq!(open(closed_tools(Platform::Linux, &Env::new(), &calls), fields), error(wanted), "{fields}");
        assert!(calls.take().is_empty());
    };
    for session in sessions() {
        let id = if session["provider"] == "codex" { "id" } else { "externalId" };
        for change in [
            json!({ "canOpen": false }),
            json!({ "appDeepLink": "https://example.com" }),
            json!({ "appDeepLink": "claude://code/new?prompt=bad" }),
            json!({ "appDeepLink": format!("{}?command=bad", text(&session, "appDeepLink")) }),
            json!({ id: "unknown" }),
        ] {
            refused(&with(&session, change), NO_LINK);
        }
        refused(&with(&session, json!({ "provider": "opencode" })), NO_OPENCODE);
        for change in [json!({ "surface": "cli" }), json!({ "surface": "app", "remote": true })] {
            refused(&with(&session, change), NO_OPEN);
        }
    }
}

/// A made-up desktop file in a folder of applications.
fn desktop(root: &TempDir, name: &str, body: &str) {
    let folder = at(root, "applications");
    fs::create_dir_all(&folder).unwrap();
    fs::write(at(&folder, name), format!("[Desktop Entry]\nType=Application\n{body}\n")).unwrap();
}

fn desktop_env(root: &TempDir) -> Env {
    env(&[("XDG_DATA_HOME", &at(root, "")), ("XDG_DATA_DIRS", "/made-up/dirs"), ("XDG_CONFIG_HOME", "/made-up/config")])
}

/// `app-raise`
#[test]
fn the_open_of_a_launcher_row_and_of_a_deep_link_carry_the_raise_app_id() {
    let (home, folder, calls) = (short_folder(), short_folder(), Calls::default());
    desktop(&home, "org.anthropic.claude.desktop", "MimeType=x-scheme-handler/claude;\nExec=/usr/bin/claude %u\n");
    desktop(&home, "org.openai.codex.desktop", "MimeType=x-scheme-handler/codex;\nExec=/usr/bin/codex %u\n");
    let env = desktop_env(&home);
    let tools = || closed_tools(Platform::Linux, &env, &calls);
    assert_eq!(open(tools(), &codex()), opened("codex-deeplink", app("org.openai.codex.desktop")));
    assert_eq!(open(tools(), &local()), opened("claude-desktop-deeplink", app("org.anthropic.claude.desktop")));
    // A source with a launcher: the file whose Exec first word is that launcher.
    let program = at(&folder, "claude");
    write(&program, "", 0o755);
    let body = format!("MimeType=x-scheme-handler/claude;\nExec={program} %u\n");
    desktop(&home, "org.anthropic.claude-personal.desktop", &body);
    fs::remove_file(at(&home, "applications/org.anthropic.claude.desktop")).unwrap();
    let raise = app("org.anthropic.claude-personal.desktop");
    let result = open_with(tools(), None, &row(&local()), &launcher(&program));
    assert_eq!(result, opened("claude-desktop-code-source-launcher", raise));
    // A failed open has no raise.
    assert_eq!(open(tools(), &with(&codex(), json!({ "canOpen": false }))), error(NO_LINK));
}

fn rune_row() -> Value {
    json!({ "id": "opencode:ses_x", "externalId": "ses_x", "provider": "opencode", "canOpen": true, "opensInRune": true })
}

/// `app-raise`: the Rune row, and the row of the OpenCode app.
#[test]
fn the_open_of_an_opencode_rune_row_carries_the_raise_id_of_the_file_that_registers_its_scheme() {
    let (home, calls) = (TempDir::new().unwrap(), Calls::default());
    for (name, scheme) in [
        ("opencode-rune.desktop", "opencode-rune"),
        ("org.example.rune-beta.desktop", "opencode-rune-beta"),
        ("opencode-dev.desktop", "opencode"),
    ] {
        desktop(&home, name, &format!("MimeType=x-scheme-handler/{scheme};\nExec=/made-up/{scheme} %u\n"));
    }
    let env = desktop_env(&home);
    let open_app = |scheme: &'static str| {
        let mut tools = closed_tools(Platform::Linux, &env, &calls);
        tools.find_rune = Arc::new(move || Some(scheme));
        let result = open(tools, &rune_row());
        assert_eq!(calls.take(), [json!(["open", "xdg-open", [format!("{scheme}://session?id=ses_x")], "", 5000])]);
        result
    };
    assert_eq!(open_app("opencode-rune"), opened("opencode-rune", app("opencode-rune.desktop")));
    assert_eq!(open_app("opencode-rune-beta"), opened("opencode-rune", app("org.example.rune-beta.desktop")));
    assert_eq!(open_app("opencode"), opened("opencode-rune", app("opencode-dev.desktop")));
    // No file registers the scheme: the open still works, with no raise.
    assert_eq!(open_app("opencode-rune-dev"), opened("opencode-rune", None));
    // A second file that claims `opencode://`, and no default handler: no raise.
    desktop(&home, "org.example.claims.desktop", "MimeType=x-scheme-handler/opencode;\nExec=/made-up/claims %u\n");
    assert_eq!(open_app("opencode"), opened("opencode-rune", None));
}

/// `app-raise`
#[test]
fn a_two_claim_link_type_and_a_missing_desktop_file_carry_no_raise() {
    let (home, calls) = (TempDir::new().unwrap(), Calls::default());
    desktop(&home, "a.desktop", "MimeType=x-scheme-handler/codex;\n");
    desktop(&home, "b.desktop", "MimeType=x-scheme-handler/codex;\n");
    let tools = || closed_tools(Platform::Linux, &desktop_env(&home), &calls);
    assert_eq!(open(tools(), &codex()), opened("codex-deeplink", None));
    fs::remove_dir_all(at(&home, "applications")).unwrap();
    assert_eq!(open(tools(), &codex()), opened("codex-deeplink", None));
}

/// `app-sources`; also the opener half of the profile without a launcher.
#[test]
fn source_launchers_receive_one_validated_app_url_and_default_sources_retain_xdg_open() {
    let (folder, calls) = (short_folder(), Calls::default());
    let program = at(&folder, "claude-personal");
    write(&program, "", 0o755);
    let tools = || closed_tools(Platform::Linux, &Env::new(), &calls);
    for session in sessions() {
        let result = open_with(tools(), None, &row(&session), &launcher(&program));
        assert_eq!(result, opened(&format!("{}-source-launcher", text(&session, "provider")), None));
        assert_eq!(calls.take(), [json!(["start", program, [text(&session, "appDeepLink")], ""])]);
    }
    for (change, used) in [
        (json!({ "externalId": format!("{UUID};echo bad") }), &*program),
        (json!({ "appDeepLink": "file:///tmp/private" }), &program),
        (json!({}), "/bin/sh"),
        // The row of an extra profile without a launcher.
        (json!({ "canOpen": false }), ""),
    ] {
        assert!(open_with(tools(), None, &row(&with(&codex(), change)), &launcher(used)).is_err());
    }
    assert!(calls.take().is_empty());
}

/// No baseline test: under systemd a launcher gets its own user scope. The start is made up, so no scope starts.
#[test]
fn a_launcher_under_systemd_runs_in_its_own_user_scope() {
    let (folder, calls) = (short_folder(), Calls::default());
    let program = at(&folder, "codex-personal");
    write(&program, "", 0o755);
    let tools = closed_tools(Platform::Linux, &env(&[("INVOCATION_ID", "made-up")]), &calls);
    open_with(tools, None, &row(&codex()), &launcher(&program)).unwrap();
    let link = format!("codex://threads/{UUID}");
    let args = ["--user", "--scope", "--collect", "--quiet", "--", &program, &link];
    assert_eq!(calls.take(), [json!(["start", "systemd-run", args, ""])]);
}

/// The real start of programs, for a launcher in a temporary folder.
fn real_start(folder: &str) -> OpenTools {
    let env = env(&[("PATH", &std::env::var("PATH").unwrap())]);
    let mut tools = closed_tools(Platform::Linux, &env, &Calls::default());
    tools.start = OpenTools::system(folder, &env).start;
    tools
}

/// A program that a test started. It ends with the test.
struct App(Pid);

impl Drop for App {
    fn drop(&mut self) {
        let _ = kill_process(self.0, Signal::KILL);
    }
}

/// `app-sources`. The start has no time limit, so the test does not wait for the 5 s of an opener.
#[test]
fn a_source_app_stays_alive_after_the_opener_exits() {
    const NAME: &str = "part_programs::open::a_source_app_stays_alive_after_the_opener_exits";
    const LAUNCHER: &str = "ASB_TEST_LAUNCHER";
    let folder = short_folder();
    let program = at(&folder, "codex-personal");
    let script = "#!/bin/sh\ntrap 'echo stopped > \"$0.stopped\"; exit 0' TERM\nprintf '%s\\n' $$ \"$@\" > \"$0.new\"\n\
        mv \"$0.new\" \"$0.started\"\nwhile [ -e \"$0\" ]; do sleep 0.05; done\n";
    write(&program, script, 0o755);
    if in_own_process(NAME, &[(LAUNCHER, &program)]).is_some() {
        let program = std::env::var(LAUNCHER).unwrap();
        let result = open_with(real_start("/none"), None, &row(&codex()), &launcher(&program));
        assert_eq!(result, opened("codex-source-launcher", None));
        return;
    }
    run(async {
        let started = format!("{program}.started");
        until("the start of the app", || fs::exists(&started).unwrap()).await;
        let text = fs::read_to_string(&started).unwrap();
        let (pid, args) = text.split_once('\n').unwrap();
        assert_eq!(args, format!("codex://threads/{UUID}\n"));
        let pid: u32 = pid.parse().unwrap();
        let app = App(Pid::from_raw(pid.cast_signed()).unwrap());
        assert!(pid_alive(pid));
        // It leads its own session, so an end of the terminal of ASB does not reach it.
        assert_eq!(rustix::process::getsid(Some(app.0)).unwrap(), app.0);
        kill_process(app.0, Signal::TERM).unwrap();
        until("the end of the app", || fs::exists(format!("{program}.stopped")).unwrap()).await;
    });
}

/// `app-sources`: the opener half.
#[test]
fn source_spawn_errors_and_missing_launchers_are_the_errors_of_the_open() {
    let folder = short_folder();
    let program = at(&folder, "codex-personal");
    write(&program, "#!/made-up/missing-interpreter\n", 0o755);
    let open = || open_with(real_start(&at(&folder, "")), None, &row(&codex()), &launcher(&program));
    assert_eq!(open(), error(&format!("spawn {program} ENOENT")));
    fs::remove_file(&program).unwrap();
    assert!(open().unwrap_err().0.contains("existing executable"));
}

/// A made-up process in a made-up `/proc`.
fn process(proc: &str, pid: u32, comm: &str, parent: u32, args: &[&str], env: &[(&str, &str)], cwd: Option<&str>) {
    let folder = at(proc, &pid.to_string());
    fs::create_dir_all(&folder).unwrap();
    let stat = format!("{pid} ({comm}) S {parent} 1 1 0 -1 0 0 0 0 0 0 0 0 20 0 1 0 4377321 0\n");
    fs::write(at(&folder, "stat"), stat).unwrap();
    fs::write(at(&folder, "cmdline"), args.iter().map(|arg| format!("{arg}\0")).collect::<String>()).unwrap();
    let env: String = env.iter().map(|(name, value)| format!("{name}={value}\0")).collect();
    fs::write(at(&folder, "environ"), format!("{env}SECRET_TOKEN=nope\0")).unwrap();
    if let Some(cwd) = cwd {
        symlink(cwd, at(&folder, "cwd")).unwrap();
    }
}

const IN_KITTY: [(&str, &str); 2] = [("KITTY_WINDOW_ID", "7"), ("KITTY_LISTEN_ON", "unix:@kitty-200")];
const KITTY_LIST: &str =
    r#"[{"wm_name":"kitty","tabs":[{"is_active":true,"windows":[{"id":7,"is_active":true,"title":"OC | Session"}]}]}]"#;

/// `/proc` with an OpenCode terminal in the window 7 of the kitty 200.
fn terminal(args: &[&str], cwd: Option<&str>) -> TempDir {
    let folder = TempDir::new().unwrap();
    let proc = at(&folder, "");
    process(&proc, 400, "opencode", 300, args, &IN_KITTY, cwd);
    process(&proc, 300, "bash", 200, &[], &[], None);
    process(&proc, 200, "kitty", 1, &[], &[], None);
    folder
}

fn focus_calls(socket: &str) -> [Value; 2] {
    [
        json!(["kitty", ["@", "--to", socket, "focus-window", "--match", "id:7"]]),
        json!(["kitty", ["@", "--to", socket, "ls"]]),
    ]
}

fn window(pid: u32, title: Option<&str>) -> Option<Raise> {
    Some(Raise::Window { pid, title: title.map(str::to_owned) })
}

/// `opencode-kitty`
#[test]
fn the_open_focuses_a_matching_window_and_starts_a_new_one_when_the_focus_fails_or_nothing_matches() {
    let (dir, calls) = (TempDir::new().unwrap(), Calls::default());
    let proc = terminal(&["/usr/bin/opencode", "--session", "ses_a"], None);
    let cwd = at(&dir, "");
    let row = row(
        &json!({ "id": "ses_a", "externalId": "ses_a", "provider": "opencode", "title": "A", "cwd": cwd, "opensInKitty": true }),
    );
    let open = |proc: &TempDir, kitty: Option<asb_engine::load::Kitty>| {
        let mut tools = closed_tools(Platform::Linux, &Env::new(), &calls);
        tools.kitty_tools.proc_dir = at(proc, "");
        tools.kitty = kitty.unwrap_or(tools.kitty);
        open_with(tools, programs(), &row, &OpenRequest::default())
    };
    // The focus, then the read of the window title: an empty reply gives only the PID.
    assert_eq!(open(&proc, Some(kitty(&calls, ""))), opened("opencode-kitty-focus", window(200, None)));
    assert_eq!(calls.take(), focus_calls("unix:@kitty-200"));
    let titled = window(200, Some("OC | Session"));
    assert_eq!(open(&proc, Some(kitty(&calls, KITTY_LIST))), opened("opencode-kitty-focus", titled));
    assert_eq!(calls.take(), focus_calls("unix:@kitty-200"));
    let started =
        json!(["start", "/usr/bin/kitty", ["--directory", cwd, "/usr/bin/opencode", "--session", "ses_a"], ""]);
    assert_eq!(open(&proc, None), opened("opencode-kitty", None));
    assert_eq!(calls.take(), std::slice::from_ref(&started));
    let empty = TempDir::new().unwrap();
    assert_eq!(open(&empty, Some(kitty(&calls, ""))), opened("opencode-kitty", None));
    assert_eq!(calls.take(), [started]);
}

/// `switchboard`: the terminal that the scan matched by its folder and its title has no session argument.
#[test]
fn the_open_focuses_the_terminal_that_the_scan_matched() {
    let (dir, calls) = (TempDir::new().unwrap(), Calls::default());
    let cwd = at(&dir, "");
    let open = |matched: Field<u32>, terminal_cwd: &str| {
        let proc = terminal(&["/usr/bin/opencode"], Some(terminal_cwd));
        let mut row = row(
            &json!({ "id": "ses_other", "externalId": "ses_other", "provider": "opencode", "title": "Titled session", "cwd": cwd,
            "inTerminal": true, "opensInKitty": true }),
        );
        row.hidden.terminal_pid = matched;
        let mut tools = closed_tools(Platform::Linux, &Env::new(), &calls);
        tools.kitty_tools.proc_dir = at(&proc, "");
        tools.kitty = kitty(&calls, r#"[{"tabs":[{"windows":[{"id":7,"title":"OC | Titled session"}]}]}]"#);
        (open_with(tools, programs(), &row, &OpenRequest::default()), calls.take())
    };
    let focused = opened("opencode-kitty-focus", window(200, Some("OC | Titled session")));
    // With a match of the scan, the folder does not count.
    for (matched, terminal_cwd) in [(Field::Value(400), "/elsewhere"), (Field::Absent, &*cwd)] {
        let (result, calls) = open(matched, terminal_cwd);
        assert_eq!(result, focused);
        assert!(calls.contains(&focus_calls("unix:@kitty-200")[0]));
    }
    for (matched, terminal_cwd) in [(Field::Null, &*cwd), (Field::Value(401), &cwd), (Field::Absent, "/elsewhere")] {
        assert_eq!(open(matched, terminal_cwd).0, opened("opencode-kitty", None));
    }
}

/// `opencode-rune`: the ends of both opener tests, and the first refusals of `switchboard`.
#[test]
fn an_opencode_row_opens_through_the_handler_and_in_kitty_only_by_its_flags() {
    let (dir, calls) = (TempDir::new().unwrap(), Calls::default());
    let cwd = at(&dir, "");
    let open = |change: Value, handler: Option<&'static str>, has_programs: bool, request: OpenRequest| {
        let base = json!({ "id": "ses_open", "externalId": "ses_open", "provider": "opencode", "title": "ses_open", "cwd": cwd, "canOpen": true });
        let mut tools = closed_tools(Platform::Linux, &Env::new(), &calls);
        tools.find_rune = Arc::new(move || handler);
        let result = open_with(tools, programs().filter(|_| has_programs), &row(&with(&base, change)), &request);
        (result.map(|opened| opened.method).map_err(|error| error.0), calls.take())
    };
    let method = |method: &str| Ok(method.to_owned());
    let refused = |text: &str| (Err(text.to_owned()), Vec::new());
    let link = [json!(["open", "xdg-open", ["opencode-rune://session?id=ses_open"], "", 5000])];
    let kitty =
        [json!(["start", "/usr/bin/kitty", ["--directory", cwd, "/usr/bin/opencode", "--session", "ses_open"], ""])];
    let (rune, usual) = (Some("opencode-rune"), OpenRequest::default);
    let both = json!({ "opensInRune": true, "openChoice": true });
    assert_eq!(open(both.clone(), rune, false, usual()), (method("opencode-rune"), link.to_vec()));
    // The handler is looked up again: after an uninstall the open is refused, and nothing runs.
    assert_eq!(open(both.clone(), None, false, usual()), refused(NO_OPENCODE));
    // With kitty and opencode, a row that does not run in a terminal now still opens in Rune.
    assert_eq!(open(both.clone(), rune, true, usual()), (method("opencode-rune"), link.to_vec()));
    assert_eq!(open(both.clone(), rune, true, via("cli")), (method("opencode-kitty"), kitty.to_vec()));
    assert_eq!(open(both.clone(), rune, true, via("rune")), (method("opencode-rune"), link.to_vec()));
    // A session that runs in Rune now, and one in a live terminal, have only one way.
    assert_eq!(open(json!({ "opensInRune": true }), rune, true, via("cli")), refused(NO_OPEN));
    let in_terminal = json!({ "opensInKitty": true, "inTerminal": true });
    assert_eq!(open(in_terminal.clone(), rune, true, via("rune")), refused(NO_OPEN));
    assert_eq!(open(in_terminal, rune, true, usual()), (method("opencode-kitty"), kitty.to_vec()));
    // With no handler, the row opens in a new kitty window.
    assert_eq!(open(json!({ "opensInKitty": true }), None, true, usual()), (method("opencode-kitty"), kitty.to_vec()));
    // A row with no flag, also with a link or a launcher of another source.
    assert_eq!(open(json!({ "canOpen": false }), rune, false, usual()), refused(NO_OPENCODE));
    let changed = json!({ "appDeepLink": "opencode://session/ses_open" });
    assert_eq!(open(changed.clone(), None, false, usual()), refused(NO_OPENCODE));
    assert_eq!(open(changed, None, false, launcher("/usr/bin/codex")), refused(NO_OPENCODE));
}

/// `switchboard`
#[test]
fn a_local_opencode_row_opens_in_a_new_kitty_window_only_with_kitty_and_opencode_on_linux() {
    let (dir, calls) = (TempDir::new().unwrap(), Calls::default());
    let cwd = at(&dir, "");
    let base = json!({ "id": "ses_open", "externalId": "ses_open", "provider": "opencode", "title": "Open me", "cwd": cwd, "canOpen": true,
        "opensInKitty": true });
    let open = |platform, change: Value, programs| {
        let tools = closed_tools(platform, &Env::new(), &calls);
        open_with(tools, programs, &row(&with(&base, change)), &OpenRequest::default())
    };
    assert_eq!(open(Platform::Linux, json!({}), programs()), opened("opencode-kitty", None));
    let args = ["--directory", &*cwd, "/usr/bin/opencode", "--session", "ses_open"];
    assert_eq!(calls.take(), [json!(["start", "/usr/bin/kitty", args, ""])]);
    // A missing folder, another system, and missing programs start nothing.
    let gone = json!({ "cwd": at(&dir, "gone") });
    assert_eq!(open(Platform::Linux, gone, programs()), error("The session folder is gone."));
    assert_eq!(open(Platform::MacOs, json!({}), programs()), error(NO_OPENCODE));
    assert_eq!(open(Platform::Linux, json!({}), None), error(NO_OPENCODE));
    // A row that changed after the scan.
    for change in [
        json!({ "remote": true }),
        json!({ "archived": true }),
        json!({ "externalId": "nope" }),
        json!({ "externalId": format!("ses_{}", "a".repeat(65)) }),
        json!({ "cwd": "relative/dir" }),
        json!({ "cwd": "" }),
    ] {
        assert_eq!(open(Platform::Linux, change, programs()), error(NO_OPENCODE));
    }
    assert!(calls.take().is_empty());
    // No baseline test: the lookup of the programs fails, and kitty does not start.
    let failed = || LoadError { message: "made-up".into(), code: None };
    let opener =
        Opener::new(closed_tools(Platform::Linux, &Env::new(), &calls), Box::new(move || ready(Err(failed()))));
    assert_eq!(run(opener.open(&row(&base), OpenRequest::default())), error("made-up"));
    let mut tools = closed_tools(Platform::Linux, &Env::new(), &calls);
    tools.start = Box::new(|_, _, _| Err(std::io::Error::from_raw_os_error(2)));
    let result = open_with(tools, programs(), &row(&base), &OpenRequest::default());
    assert_eq!(result, error("spawn /usr/bin/kitty ENOENT"));
}

/// The tools with the made-up kitty 300 and its process 400 (start 4377321).
fn kitty_place(calls: &Calls, comm: &str) -> (TempDir, OpenTools) {
    let folder = TempDir::new().unwrap();
    let proc = at(&folder, "proc");
    process(&proc, 400, comm, 300, &[], &[], None);
    process(&proc, 300, "kitty", 1, &[], &[], None);
    fs::create_dir(at(&folder, "records")).unwrap();
    let mut tools = closed_tools(Platform::Linux, &Env::new(), calls);
    tools.kitty_tools.proc_dir = proc;
    tools.kitty_tools.start_of = Box::new(|pid| (pid == 400).then(|| "4377321".to_owned()));
    (folder, tools)
}

const WINDOW_LIST: &str = r#"[{"id":1,"wm_class":"kitty","tabs":[{"windows":[{"id":7,"title":"made-up"}]}]}]"#;

/// `antigravity-focus` and `mcode-data`: the opener halves. Both have the same record.
#[test]
fn an_agy_or_mcode_row_focuses_its_kitty_window_after_a_new_check_of_its_record() {
    let mvs = format!("mvs_{:032}", 1);
    for (provider, id, method, text) in [
        ("antigravity", UUID, "antigravity-kitty-focus", AGY_FOCUS_ERROR),
        ("mcode", &*mvs, "mcode-kitty-focus", MCODE_KITTY_FOCUS_ERROR),
    ] {
        let calls = Calls::default();
        let focus = json!({ "id": id, "externalId": id, "provider": provider, "surface": "cli", "canFocus": true, "canOpen": true });
        let place = |start: &str, is_source_dir: bool, kitty: Option<asb_engine::load::Kitty>| {
            let (folder, mut tools) = kitty_place(&calls, "agy");
            let records = at(&folder, "records");
            let record = json!({ "conversationId": id, "workspace": "/work/demo", "state": "working", "stateAtMs": now_ms(), "createdAtMs": 1,
                "event": "PreInvocation", "agyPid": 400, "agyStartTicks": start, "kittyWindowId": "7", "kittyPid": "300",
                "kittyListenOn": "unix:@kitty-300" });
            write(&at(&records, &format!("{id}.json")), &record.to_string(), 0o600);
            let mut row = row(&focus);
            match (provider, is_source_dir) {
                ("mcode", _) => tools.mcode.records_dir = records,
                (_, true) => row.hidden.source_dir = Some(records),
                _ => tools.agy_records_dir = records,
            }
            if let Some(kitty) = kitty {
                if provider == "mcode" { tools.kitty = kitty } else { tools.agy_kitty = kitty }
            }
            let result = open_with(tools, None, &row, &OpenRequest::default());
            drop(folder);
            (result, calls.take())
        };
        for is_source_dir in [false, true] {
            let (result, calls) = place("4377321", is_source_dir, Some(kitty(&calls, WINDOW_LIST)));
            assert_eq!(result, opened(method, window(300, Some("made-up"))));
            assert_eq!(calls, focus_calls("unix:@kitty-300"));
        }
        // The process ended after the list, or kitty refuses.
        assert_eq!(place("1", false, Some(kitty(&calls, WINDOW_LIST))), (error(text), Vec::new()));
        assert_eq!(place("4377321", false, None), (error(text), Vec::new()));
        // A row that cannot focus: a CLI session with no link.
        let (_folder, tools) = kitty_place(&calls, "agy");
        assert_eq!(open(tools, &with(&focus, json!({ "canFocus": false }))), error(NO_OPEN));
        // A focusable row never takes the resume path.
        let resume = row(&with(&focus, json!({ "canResume": true })));
        assert_eq!(check_open_target(&resume, Some("resume")), Err(OpenError(NO_OPEN.into())));
        let not_live = row(&with(&focus, json!({ "canResume": true, "canFocus": false })));
        assert_eq!(check_open_target(&not_live, Some("resume")), Ok(()));
    }
}

fn pi_record(start: &str, change: Value) -> String {
    let record = json!({ "sessionId": UUID, "sessionFile": "/x.jsonl", "cwd": "/work/demo", "state": "working", "lastOutcome": "",
        "stateAtMs": now_ms(), "piPid": 400, "piStartTicks": start, "receiver": true });
    with(&record, change).to_string()
}

/// `pi-data`: on Linux in kitty, on Windows in the window that ASB opened.
#[test]
fn a_pi_row_focuses_its_window_after_a_new_check_of_its_record() {
    let calls = Calls::default();
    let focus = json!({ "id": UUID, "externalId": UUID, "provider": "pi", "surface": "cli", "canFocus": true, "canOpen": true });
    let open_pi = |platform: Platform, record: String, has_terminal: bool| {
        let (folder, mut tools) = kitty_place(&calls, "pi");
        tools.platform = platform;
        tools.pi_records_dir = at(&folder, "records");
        write(&at(&folder, &format!("records/{UUID}.json")), &record, 0o600);
        if has_terminal {
            tools.kitty = kitty(&calls, WINDOW_LIST);
            tools.mcode.find_executable = Box::new(|name| Ok((name == "wt").then(|| "C:\\wt.exe".to_owned())));
        }
        (open(tools, &focus), calls.take())
    };
    let in_kitty = json!({ "kittyWindowId": "7", "kittyListenOn": "unix:@kitty-300" });
    let (result, seen) = open_pi(Platform::Linux, pi_record("4377321", in_kitty.clone()), true);
    assert_eq!(result, opened("pi-kitty-focus", window(300, Some("made-up"))));
    assert_eq!(seen, focus_calls("unix:@kitty-300"));
    for (start, has_terminal) in [("1", true), ("4377321", false)] {
        let result = open_pi(Platform::Linux, pi_record(start, in_kitty.clone()), has_terminal);
        assert_eq!(result, (error(PI_FOCUS_ERROR), Vec::new()));
    }
    let in_window = json!({ "wtSession": UUID, "wtWindow": "asb-pi-0f1e2d3c" });
    let (result, seen) = open_pi(Platform::Windows, pi_record("4377321", in_window.clone()), true);
    assert_eq!(result, opened("pi-wt-focus", None));
    let args = ["-w", "asb-pi-0f1e2d3c", "focus-tab", "--target", "0"];
    assert_eq!(seen, [json!(["start", "C:\\wt.exe", args, ""])]);
    // A record that is not live now, no window name, and no Windows Terminal.
    for (start, change, has_terminal) in
        [("1", in_window.clone(), true), ("4377321", json!({ "wtSession": UUID }), true), ("4377321", in_window, false)]
    {
        let result = open_pi(Platform::Windows, pi_record(start, change), has_terminal);
        assert_eq!(result, (error(PI_WT_FOCUS_ERROR), Vec::new()));
    }
}

/// `mcode-windows`: the opener half.
#[test]
fn an_mcode_row_on_windows_focuses_its_named_windows_terminal_window() {
    let (folder, calls) = (TempDir::new().unwrap(), Calls::default());
    let id = format!("mvs_{}", "c".repeat(32));
    let fields = json!({ "id": id, "externalId": id, "provider": "mcode", "surface": "cli", "canFocus": true });
    let file = json!({ "agyPid": 4100, "agyStartTicks": "88", "wtWindow": "asb-mcode-cccccccc" });
    write(&at(&folder, &format!("{id}.wt.json")), &file.to_string(), 0o600);
    let open = |ticks: &'static str| {
        let mut tools = closed_tools(Platform::Windows, &Env::new(), &calls);
        let process = Some(ProcessIdentity { pid: 4100, start_ticks: "88".into() });
        let record = AgyRecord { conversation_id: id.clone(), process, state_at_ms: 1.0, ..AgyRecord::default() };
        tools.mcode.records_dir = at(&folder, "");
        tools.mcode.hook_records = Box::new(move |()| vec![record.clone()]);
        tools.mcode.start_of = Box::new(move |pid| (pid == 4100).then(|| ticks.to_owned()));
        tools.mcode.find_executable = Box::new(|name| Ok((name == "wt").then(|| "C:\\made-up\\wt.exe".to_owned())));
        (open(tools, &fields), calls.take())
    };
    let args = ["-w", "asb-mcode-cccccccc", "focus-tab", "--target", "0"];
    assert_eq!(open("88"), (opened("mcode-wt-focus", None), vec![json!(["start", "C:\\made-up\\wt.exe", args, ""])]));
    assert_eq!(open("9"), (error(MCODE_WT_FOCUS_ERROR), Vec::new()));
}

/// No baseline test: an opener that fails, with the texts of the real one. No real opener of the PC runs: the program is a script.
#[test]
fn an_opener_that_fails_or_does_not_end_is_the_error_of_the_open() {
    let folder = short_folder();
    let script = at(&folder, "opener");
    let open = |body: &str, limit: Option<Duration>| {
        write(&script, &format!("#!/bin/sh\n{body}\n"), 0o755);
        let env = env(&[("PATH", &std::env::var("PATH").unwrap())]);
        let mut tools = closed_tools(Platform::Linux, &env, &Calls::default());
        let (real, program) = (OpenTools::system("/none", &env).run_opener, script.clone());
        tools.run_opener = Box::new(move |_, args, options| {
            let options = asb_core::opener::OpenerOptions { timeout: limit.or(options.timeout), ..*options };
            real(&program, args, &options)
        });
        open(tools, &codex())
    };
    assert_eq!(open("exit 0", None), opened("codex-deeplink", None));
    assert!(open("exit 4", None).unwrap_err().0.contains("exit code 4"));
    assert!(open("exec sleep 5", Some(Duration::from_millis(100))).is_err());
}
