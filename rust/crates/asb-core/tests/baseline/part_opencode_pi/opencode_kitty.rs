//! `test/opencode-kitty.test.mjs`. In later parts: the `openSwitchboardThread` results of "the open focuses a matching window ..." and the
//! start of a new window (2D); the focus itself is here.

use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::symlink;

use asb_core::focus::{KittyFocus, KittyTarget};
use asb_core::opencode::kitty::{
    OpenCodeWindow, ShownTui, WantedSession, find_open_code_kitty_window, focus_open_code_kitty_window,
    open_code_terminal_sessions, open_code_window_title,
};
use asb_core::thread::Field;
use serde_json::json;
use tempfile::TempDir;

use crate::support::at;

/// A process of a made-up `/proc`.
#[derive(Clone, Default)]
struct Process {
    pid: u32,
    comm: &'static str,
    parent: u32,
    args: Vec<&'static str>,
    kitty: Option<(u32, &'static str)>,
    cwd: &'static str,
}

fn fake_proc(processes: &[Process]) -> TempDir {
    let folder = TempDir::new().unwrap();
    for Process { pid, comm, parent, args, kitty, cwd } in processes {
        let file = |name: &str| at(&folder, &format!("{pid}/{name}"));
        fs::create_dir(at(&folder, &pid.to_string())).unwrap();
        let stat = format!("{pid} ({comm}) S {parent} 1 1 0 -1 0 0 0 0 0 0 0 0 20 0 1 0 4377321 0\n");
        fs::write(file("stat"), stat).unwrap();
        fs::write(file("cmdline"), args.iter().map(|arg| format!("{arg}\0")).collect::<String>()).unwrap();
        let kitty = kitty.map_or_else(String::new, |(kitty_pid, window_id)| {
            format!("KITTY_WINDOW_ID={window_id}\0KITTY_LISTEN_ON=unix:@kitty-{kitty_pid}\0")
        });
        fs::write(file("environ"), format!("{kitty}HOME=/home/x\0SECRET_TOKEN=nope\0")).unwrap();
        if !cwd.is_empty() {
            symlink(cwd, file("cwd")).unwrap();
        }
    }
    folder
}

/// An OpenCode TUI below the shell 300.
fn tui(pid: u32, args: &[&'static str], kitty_pid: u32, window_id: &'static str, cwd: &'static str) -> Process {
    let args = [&["/usr/bin/opencode"], args].concat();
    Process { pid, comm: "opencode", parent: 300, args, kitty: Some((kitty_pid, window_id)), cwd }
}

/// The shell 300 in the kitty 200.
fn chain() -> [Process; 2] {
    [
        Process { pid: 300, comm: "bash", parent: 200, ..Process::default() },
        Process { pid: 200, comm: "kitty", parent: 1, ..Process::default() },
    ]
}

fn with_chain(processes: &[Process]) -> TempDir {
    fake_proc(&[processes, &chain()].concat())
}

/// A `kitty` that must not run.
fn no_kitty(args: &[&str]) -> Result<String, String> {
    panic!("{args:?}")
}

fn find(
    proc_dir: &TempDir,
    (id, title, cwd): (&str, &str, &str),
    exec: impl Fn(&[&str]) -> Result<String, String>,
) -> Option<OpenCodeWindow> {
    let session = WantedSession { id, title, cwd, matched_pid: Field::Absent };
    find_open_code_kitty_window(&session, proc_dir.path().to_str().unwrap(), exec)
}

fn ls(windows: &[(u32, &str)]) -> String {
    let windows: Vec<_> = windows.iter().map(|(id, title)| json!({ "id": id, "title": title })).collect();
    json!([{ "tabs": [{ "windows": windows }] }]).to_string()
}

#[test]
fn a_tui_with_the_session_argument_matches_with_each_accepted_form() {
    for args in [&["--session", "ses_a"][..], &["--session=ses_a"], &["-s", "ses_a"], &["-s=ses_a"]] {
        let proc_dir = with_chain(&[tui(400, args, 200, "7", "")]);
        let wanted = OpenCodeWindow {
            pid: 400,
            args: [&["/usr/bin/opencode"], args].concat().iter().map(ToString::to_string).collect(),
            target: KittyTarget { listen_on: "unix:@kitty-200".into(), window_id: "7".into() },
            kitty_pid: 200,
        };
        assert_eq!(find(&proc_dir, ("ses_a", "A", "/work"), no_kitty), Some(wanted), "{args:?}");
        assert_eq!(find(&proc_dir, ("ses_b", "", "/work"), no_kitty), None, "{args:?}");
    }
}

#[test]
fn rule_2_matches_by_folder_and_window_title_with_the_40_character_cut() {
    let long = "x".repeat(50);
    let proc_dir = with_chain(&[tui(400, &[], 200, "7", "/work/a")]);
    let title_of = |title: &str| open_code_window_title(title).to_string_lossy();
    let exec = |title: String| {
        move |args: &[&str]| {
            assert_eq!(args, ["@", "--to", "unix:@kitty-200", "ls", "--match", "id:7"]);
            Ok(ls(&[(7, &title)]))
        }
    };
    let window_id =
        |session, title: &str| find(&proc_dir, session, exec(title_of(title))).map(|found| found.target.window_id);
    assert_eq!(window_id(("ses_a", "Fix the parser", "/work/a"), "Fix the parser").as_deref(), Some("7"));
    assert_eq!(window_id(("ses_a", "Another title", "/work/a"), "Fix the parser"), None);
    assert_eq!(window_id(("ses_a", "Fix the parser", "/work/b"), "Fix the parser"), None);
    assert_eq!(window_id(("ses_a", "", "/work/a"), "Fix the parser"), None);
    assert_eq!(title_of(&long), format!("OC | {}…", "x".repeat(37)));
    assert_eq!(window_id(("ses_a", &long, "/work/a"), &long).as_deref(), Some("7"));
    // The cut splits the emoji: the title of the TUI has half of it, so not even a window title with a replacement character is equal.
    let emoji = format!("{}😀{}", "x".repeat(36), "y".repeat(9));
    assert_eq!(window_id(("ses_a", &emoji, "/work/a"), &emoji), None);
}

#[test]
fn a_serve_process_a_non_kitty_parent_and_a_bad_listen_on_give_no_match() {
    let session = ("ses_a", "A", "/work");
    let exec = |_: &[&str]| Ok(ls(&[(7, "OC | A")]));
    let good = tui(400, &[], 200, "7", "/work");
    assert!(find(&with_chain(std::slice::from_ref(&good)), session, exec).is_some());
    let serve = with_chain(&[tui(400, &["serve", "--service"], 200, "7", "/work")]);
    assert_eq!(find(&serve, session, exec), None);
    let shell = Process { pid: 300, comm: "bash", parent: 1, ..Process::default() };
    assert_eq!(find(&fake_proc(&[good, shell]), session, exec), None);
    let other_kitty = with_chain(&[tui(400, &[], 999, "7", "/work")]);
    assert_eq!(find(&other_kitty, session, exec), None);
}

#[test]
fn the_caller_sees_only_a_match_or_null_never_another_environment_key() {
    let proc_dir = with_chain(&[tui(400, &["--session", "ses_a"], 200, "7", "")]);
    let found = format!("{:?}", find(&proc_dir, ("ses_a", "A", "/work"), no_kitty).unwrap());
    assert!(!found.contains("SECRET_TOKEN") && !found.contains("HOME"), "{found}");
}

#[test]
fn terminal_sessions_take_the_session_argument_in_kitty_or_without_and_other_tuis_give_their_folder_and_window_title() {
    let calls: RefCell<Vec<String>> = RefCell::default();
    let exec = |args: &[&str]| {
        calls.borrow_mut().push(args.join(" "));
        assert_eq!(args[2], "unix:@kitty-200");
        Ok::<_, String>(ls(&[(7, "OC | A"), (8, "OC | B")]))
    };
    let outside = Process {
        pid: 402,
        comm: "opencode",
        parent: 1,
        args: vec!["/usr/bin/opencode", "-s=ses_c"],
        cwd: "/work/c",
        ..Process::default()
    };
    let proc_dir =
        with_chain(&[tui(400, &["--session", "ses_a"], 200, "7", ""), tui(401, &[], 200, "8", "/work/b"), outside]);
    let sessions = open_code_terminal_sessions(proc_dir.path().to_str().unwrap(), exec);
    let mut ids: Vec<&str> = sessions.ids.iter().map(String::as_str).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["ses_a", "ses_c"]);
    assert_eq!(sessions.shown, [ShownTui { pid: 401, cwd: "/work/b".into(), title: "OC | B".into() }]);
    assert_eq!(calls.take(), ["@ --to unix:@kitty-200 ls"]);

    // One ls per socket for two kitty windows, and a serve process, a bad ID, and a kitty error skip only those.
    let proc_dir = with_chain(&[
        tui(400, &[], 200, "7", "/work/a"),
        tui(401, &[], 200, "8", "/work/b"),
        tui(402, &["serve"], 200, "7", ""),
        tui(403, &["--session", "not-a-session"], 200, "7", ""),
    ]);
    let proc_dir = proc_dir.path().to_str().unwrap();
    let sessions = open_code_terminal_sessions(proc_dir, exec);
    assert_eq!(calls.take().len(), 1);
    assert!(sessions.ids.is_empty());
    let folders: Vec<&str> = sessions.shown.iter().map(|shown| &*shown.cwd).collect();
    assert_eq!(folders, ["/work/a", "/work/b"]);
    let failing = open_code_terminal_sessions(proc_dir, |args| {
        calls.borrow_mut().push(args.join(" "));
        Err("kitty refused")
    });
    assert!(failing.ids.is_empty() && failing.shown.is_empty());
    // A failed call is not made again in the same scan.
    assert_eq!(calls.take().len(), 1);
}

#[test]
fn the_open_focuses_a_matching_window_and_starts_a_new_one_when_the_focus_fails_or_nothing_matches() {
    let proc_dir = with_chain(&[tui(400, &["--session", "ses_a"], 200, "7", "")]);
    let window = find(&proc_dir, ("ses_a", "A", "/work"), no_kitty).unwrap();
    let calls: RefCell<Vec<String>> = RefCell::default();
    let focus = |list: Result<&str, &'static str>| {
        focus_open_code_kitty_window(&window, |args| {
            calls.borrow_mut().push(args.join(" "));
            if args[3] == "ls" { list.map(str::to_owned) } else { Ok(String::new()) }
        })
    };
    // The focus, then the OS window title read (`ls`); the empty reply gives the PID-only raise.
    let no_title = Some(KittyFocus { kitty_pid: Some(200), title: None });
    assert_eq!(focus(Ok("")), no_title);
    let wanted = ["@ --to unix:@kitty-200 focus-window --match id:7", "@ --to unix:@kitty-200 ls"];
    assert_eq!(calls.take(), wanted);
    // A title in the ls reply goes into the raise data after the focus.
    let list = r#"[{"wm_name":"kitty","tabs":[{"is_active":true,"windows":[{"id":7,"is_active":true,"title":"OC | Session"}]}]}]"#;
    assert_eq!(focus(Ok(list)), Some(KittyFocus { kitty_pid: Some(200), title: Some("OC | Session".into()) }));
    assert_eq!(calls.take(), wanted);
    assert_eq!(focus(Err("no list")), no_title);
    // The caller starts a new window then.
    assert_eq!(focus_open_code_kitty_window(&window, |_| Err("kitty refused")), None);
    let empty = fake_proc(&[Process { pid: 300, comm: "bash", parent: 1, ..Process::default() }]);
    assert_eq!(find(&empty, ("ses_a", "A", "/work"), no_kitty), None);
}

// The next tests are not in the baseline.

#[test]
fn the_first_process_in_the_byte_order_of_the_folder_wins() {
    // 1000 is before 400.
    let proc_dir = with_chain(&[
        tui(400, &["-s", "ses_a"], 200, "7", "/work"),
        tui(1000, &["-s", "ses_a"], 200, "8", "/work"),
        tui(401, &[], 200, "7", "/work"),
        tui(1001, &[], 200, "8", "/work"),
    ]);
    assert_eq!(find(&proc_dir, ("ses_a", "A", "/work"), no_kitty).unwrap().pid, 1000);
    let exec = |_: &[&str]| Ok(ls(&[(7, "OC | A"), (8, "OC | A")]));
    assert_eq!(find(&proc_dir, ("ses_b", "A", "/work"), exec).unwrap().pid, 1001);
}

#[test]
fn a_process_with_no_environ_file_still_gives_its_session() {
    let proc_dir = with_chain(&[tui(400, &["-s", "ses_a"], 200, "7", ""), tui(401, &["-s", "ses_b"], 200, "7", "")]);
    fs::remove_file(at(&proc_dir, "400/environ")).unwrap();
    fs::remove_file(at(&proc_dir, "401/cmdline")).unwrap();
    let sessions = open_code_terminal_sessions(proc_dir.path().to_str().unwrap(), no_kitty);
    assert_eq!(sessions.ids, ["ses_a".to_owned()].into());
    assert_eq!(find(&proc_dir, ("ses_a", "A", "/work"), no_kitty), None);
    let missing = open_code_terminal_sessions(&at(&proc_dir, "none"), no_kitty);
    assert!(missing.ids.is_empty() && missing.shown.is_empty());
}

/// The entry D-36: replies that kitty does not write. The baseline gives the results in the comments where they are not the ones here.
#[test]
fn a_kitty_reply_of_another_form_has_a_result_and_no_panic() {
    let proc_dir = with_chain(&[tui(400, &[], 200, "7", "/work/a")]);
    let title = "Fix the parser";
    let good = json!({ "id": 7, "title": format!("OC | {title}") });
    let os_window = json!({ "tabs": [{ "windows": [good] }] });
    let other = json!({ "id": 7, "title": "Another" });
    let to_string = json!({ "id": { "toString": 1 }, "title": "x" });
    let windows = |windows: serde_json::Value| json!([{ "tabs": [{ "windows": windows }] }]);
    let half = |escape: &str| format!(r#"[{{"tabs":[{{"windows":[{{"id":7,"title":"OC | {escape}"}}]}}]}}]"#);
    let cases = [
        // The scan, then the open.
        (json!([{ "tabs": "text" }, os_window]).to_string(), false, false), // the open finds it
        (json!([{ "tabs": 5 }, os_window]).to_string(), false, false),      // the open finds it
        (json!([{ "tabs": { "windows": [] } }, os_window]).to_string(), false, false), // the open finds it
        (json!([{ "tabs": [{ "windows": "text" }] }, os_window]).to_string(), false, false), // the open finds it
        (json!([{ "tabs": [{ "windows": 5 }] }, os_window]).to_string(), false, false), // the open finds it
        (json!([{ "tabs": [{ "windows": other }] }, os_window]).to_string(), false, false), // see D-36
        (windows(json!([{ "id": 7, "title": [format!("OC | {title}")] }])).to_string(), false, false), // the open finds it
        (windows(json!([good, other])).to_string(), false, false), // the open finds it
        (windows(json!([other, good])).to_string(), true, true),   // the open does not find it
        (windows(json!([good, null])).to_string(), false, false),  // the open finds it
        (windows(json!([to_string, good])).to_string(), true, true), // both do not find it
        (half(title), true, true),
        // No JSON of the right kind at all.
        ("5".into(), false, false),
        ("null".into(), false, false),
        ("[null]".into(), false, false),
        ("[[[]]]".into(), false, false),
        ("".into(), false, false),
    ];
    let proc_text = proc_dir.path().to_str().unwrap();
    for (reply, is_shown, is_found) in cases {
        let exec = |_: &[&str]| Ok::<_, String>(reply.clone());
        let shown = open_code_terminal_sessions(proc_text, exec).shown;
        assert_eq!(shown.iter().any(|tui| tui.title == format!("OC | {title}")), is_shown, "{reply}");
        assert_eq!(find(&proc_dir, ("ses_a", title, "/work/a"), exec).is_some(), is_found, "{reply}");
    }
    // The cut of the session title splits the emoji. The baseline finds the same half emoji, and the port does not.
    let start = "x".repeat(36);
    let reply = half(&format!(r"{start}\ud83d…"));
    let exec = |_: &[&str]| Ok::<_, String>(reply.clone());
    assert_eq!(find(&proc_dir, ("ses_a", &format!("{start}😀yyyy"), "/work/a"), exec), None);
}
