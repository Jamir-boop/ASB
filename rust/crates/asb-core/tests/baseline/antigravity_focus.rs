//! `test/antigravity-focus.test.mjs`, "Windows stores agy records ..." and "Windows agy process lookup ..." of
//! `test/antigravity-data.test.mjs`, and "the client walk finds the first agy ancestor ..." of `test/asb-agy-hook.test.mjs`. In later
//! parts: "the loader gives canFocus ..." (1E), "the engine row has canFocus ..." (2D), the time limit of the open and its kitty stub (the
//! `kitty` call of 1E), and the default sources of "Windows stores agy records ...".

use std::io;
use std::sync::Mutex;

use asb_core::focus::{ProcessIdentity, agy_process, agy_windows_process};
use asb_core::platform::Platform::Windows;
use asb_core::platform_paths::records_dir;
use asb_core::process::{RunError, RunOutput};
use base64::prelude::{BASE64_STANDARD, Engine as _};

use crate::support::env;

#[test]
fn windows_stores_agy_records_in_localappdata() {
    let env = env(&[("LOCALAPPDATA", "D:\\Local"), ("XDG_STATE_HOME", "/ignored")]);
    assert_eq!(records_dir("agy", &env, "C:\\Users\\test", Windows), "D:\\Local\\asb\\state\\agy");
}

#[test]
fn windows_agy_process_lookup_validates_the_pid_and_the_one_cim_reply() {
    let calls = Mutex::new(0);
    let answer = |stdout: &str| Ok(RunOutput { stdout: stdout.to_owned(), stderr: "progress".to_owned() });
    let run = |program: &str, args: &[&str], options: &asb_core::process::RunOptions| {
        *calls.lock().unwrap() += 1;
        assert_eq!(program, "powershell.exe");
        assert_eq!(args[..3], ["-NoProfile", "-NonInteractive", "-EncodedCommand"]);
        let limits = (options.windows_hide, options.timeout.unwrap().as_millis(), options.max_buffer);
        assert_eq!(limits, (true, 2000, 4096));
        let bytes = BASE64_STANDARD.decode(args[3]).unwrap();
        let units: Vec<u16> = bytes.chunks(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        let script = String::from_utf16(&units).unwrap();
        assert!(script.starts_with("$ProgressPreference='SilentlyContinue';$p = 500\n"), "{script}");
        for part in [
            "Get-CimInstance Win32_Process -Filter \"ProcessId=$p\"",
            "$i -lt 4",
            "-ieq 'agy.exe'",
            "CreationDate.ToFileTimeUtc()",
        ] {
            assert!(script.contains(part), "{part}");
        }
        answer("400 134085888000000001\r\n")
    };
    let agy = ProcessIdentity { pid: 400, start_ticks: "134085888000000001".to_owned() };
    assert_eq!(agy_windows_process(500, &run), Some(agy));
    for pid in [0, 1] {
        assert_eq!(agy_windows_process(pid, &run), None);
    }
    assert_eq!(*calls.lock().unwrap(), 1);
    for stdout in ["", "garbage", "400 1340\nextra", "1 1340", " 400 1340"] {
        assert_eq!(agy_windows_process(500, &|_, _, _| answer(stdout)), None, "{stdout:?}");
    }
    assert_eq!(agy_windows_process(500, &|_, _, _| Err(RunError::default())), None);
}

/// A process tree: PID, command name, and parent.
type Tree = Vec<(u32, &'static str, u32)>;

fn walk(parent_pid: u32, tree: &Tree, unreadable: Option<u32>) -> Option<ProcessIdentity> {
    agy_process(parent_pid, |pid, name| {
        let (_, comm, parent) = tree.iter().find(|row| row.0 == pid).ok_or(io::ErrorKind::NotFound)?;
        if name == "comm" {
            return Ok(format!("{comm}\n"));
        }
        if unreadable == Some(pid) {
            return Err(io::Error::other("read error"));
        }
        Ok(format!("{pid} ({comm}) S {parent} {} {pid}000 0 0\n", ["0"; 17].join(" ")))
    })
}

#[test]
fn the_client_walk_finds_the_first_agy_ancestor_and_stops_at_8_levels_pid_1_or_a_read_error() {
    let agy = Some(ProcessIdentity { pid: 400, start_ticks: "400000".to_owned() });
    // dash: agy -> sh -> sh (subshell) -> timeout -> sh (scripts/asb) -> node.
    let dash = vec![(504, "sh", 503), (503, "timeout", 502), (502, "sh", 501), (501, "sh", 400), (400, "agy", 300)];
    assert_eq!(walk(504, &dash, None), agy);
    // bash runs the last command of the subshell in place.
    let bash = vec![(503, "sh", 502), (502, "timeout", 501), (501, "bash", 400), (400, "agy", 300)];
    assert_eq!(walk(503, &bash, None), agy);
    assert_eq!(walk(500, &vec![(500, "sh", 400), (400, "agy", 300)], None), agy);
    // agy eight levels above the parent is the last place that counts.
    let deep = |levels: u32| {
        let shells = (0..levels).map(|level| (600 + level, "sh", if level == levels - 1 { 400 } else { 601 + level }));
        shells.chain([(400, "agy", 300)]).collect::<Tree>()
    };
    assert_eq!(walk(600, &deep(8), None), agy);
    assert_eq!(walk(600, &deep(9), None), None);
    assert_eq!(walk(502, &vec![(502, "sh", 501), (501, "bash", 1), (1, "agy", 0)], None), None);
    assert_eq!(walk(502, &vec![(502, "sh", 501), (501, "bash", 0)], None), None);
    assert_eq!(walk(502, &vec![(502, "sh", 501), (501, "bash", 450)], None), None);
    assert_eq!(walk(502, &vec![(502, "sh", 400), (400, "agy", 300)], Some(400)), None);
}

#[cfg(unix)]
mod with_a_fake_proc {
    use std::fs;
    use std::os::unix::net::UnixListener;

    use asb_core::focus::{
        AGY_FOCUS_ERROR, KittyFocus, KittyRecord, KittyTarget, focus_agy_in_kitty, kitty_ancestor, kitty_focus_target,
    };
    use asb_core::platform::Platform;
    use asb_core::safe_file::write_private_json;
    use rustix::process::getuid;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::support::at;

    const ID: &str = "00000001-b221-41ba-96c9-1c571ac0565b";
    const RECORD: KittyRecord =
        KittyRecord { pid: 400, window_id: "1", kitty_pid: "200", listen_on: "unix:@kitty-200" };

    /// A fake /proc: PID, command name, parent, and state.
    fn fake_proc(processes: &[(u32, &str, u32, &str)]) -> TempDir {
        let folder = TempDir::new().unwrap();
        for (pid, comm, parent, state) in processes {
            fs::create_dir(at(&folder, &pid.to_string())).unwrap();
            let stat = format!("{pid} ({comm}) {state} {parent} 1 1 0 -1 0 0 0 0 0 0 0 0 20 0 1 0 4377321 0\n");
            fs::write(at(&folder, &format!("{pid}/stat")), stat).unwrap();
        }
        folder
    }

    fn small_tree() -> TempDir {
        fake_proc(&[
            (400, "agy", 300, "S"),
            (300, "bash", 200, "S"),
            (200, "kitty", 1, "S"),
            (201, "bash", 1, "S"),
            (202, "kitty", 1, "Z"),
        ])
    }

    #[test]
    fn rule_2_only_a_live_kitty_of_this_user_that_is_an_ancestor_of_agy_with_a_checked_socket_can_focus() {
        let proc = small_tree();
        let target = |record: KittyRecord| kitty_focus_target(&record, proc.path().to_str().unwrap());
        let wanted = |listen_on: &str| Some(KittyTarget { listen_on: listen_on.to_owned(), window_id: "1".to_owned() });
        assert_eq!(target(RECORD), wanted("unix:@kitty-200"));
        let folder = crate::support::short_folder();
        let _server = UnixListener::bind(at(&folder, "kitty.sock")).unwrap();
        let listen_on = format!("unix:{}", at(&folder, "kitty.sock"));
        assert_eq!(target(KittyRecord { listen_on: &listen_on, ..RECORD }), wanted(&listen_on));
        fs::write(at(&folder, "plain"), "").unwrap();
        let (plain, none) = (format!("unix:{}", at(&folder, "plain")), format!("unix:{}", at(&folder, "none")));
        let kitty = |kitty_pid, listen_on| KittyRecord { kitty_pid, listen_on, ..RECORD };
        for (name, record) in [
            ("dead kitty", kitty("209", "unix:@kitty-209")),
            ("wrong comm", kitty("201", "unix:@kitty-201")),
            ("zombie kitty", kitty("202", "unix:@kitty-202")),
            ("not a socket", kitty("200", &plain)),
            ("no file", kitty("200", &none)),
            ("abstract name without the PID", kitty("200", "unix:@kitty-999")),
            ("abstract name with a longer PID", kitty("200", "unix:@kitty-2000")),
            ("non-digit window ID", KittyRecord { window_id: "1a", ..RECORD }),
            ("no window ID", KittyRecord { window_id: "", ..RECORD }),
            ("non-digit kitty PID", kitty("20x", "unix:@kitty-200")),
            ("leading dash", kitty("200", "-unix:@kitty-200")),
            ("control character", kitty("200", "unix:@kitty-200\n")),
        ] {
            assert_eq!(target(record), None, "{name}");
        }
        // A socket of another user (root's system bus here, when this system has one).
        let root_socket = "/run/dbus/system_bus_socket";
        if !getuid().is_root() && fs::exists(root_socket).unwrap() {
            assert_eq!(target(kitty("200", &format!("unix:{root_socket}"))), None);
        }
    }

    #[test]
    fn rule_2_a_kitty_that_is_not_an_ancestor_or_one_more_than_8_levels_up_cannot_focus() {
        // Kitty 200 is the 9th parent of agy 400 (301 to 308 between); kitty 210 is the 8th parent of agy 502 (511 to 517 between).
        let mut chain = vec![
            (400, "agy", 301, "S"),
            (200, "kitty", 1, "S"),
            (210, "kitty", 1, "S"),
            (220, "kitty", 1, "S"),
            (600, "agy", 1, "S"),
            (502, "agy", 511, "S"),
        ];
        chain.extend((301..=308).map(|pid| (pid, "sh", if pid == 308 { 200 } else { pid + 1 }, "S")));
        chain.extend((511..=517).map(|pid| (pid, "sh", if pid == 517 { 210 } else { pid + 1 }, "S")));
        let proc = fake_proc(&chain);
        let proc_dir = proc.path().to_str().unwrap();
        let can_focus = |pid, kitty_pid, listen_on| {
            kitty_focus_target(&KittyRecord { pid, kitty_pid, listen_on, ..RECORD }, proc_dir).is_some()
        };
        assert!(!can_focus(400, "200", "unix:@kitty-200"), "9 levels");
        assert!(!can_focus(600, "200", "unix:@kitty-200"), "not an ancestor");
        assert!(!can_focus(600, "220", "unix:@kitty-220"), "another kitty");
        assert!(can_focus(502, "210", "unix:@kitty-210"), "8 levels");
        // The same limit for the ancestor alone.
        assert_eq!([400, 502, 600].map(|pid| kitty_ancestor(pid, proc_dir)), [None, Some(210), None]);
    }

    #[test]
    fn open_focuses_the_kitty_window_with_the_exact_argv_and_failures_give_the_one_open_error() {
        let proc = small_tree();
        let data = TempDir::new().unwrap();
        let data_dir = data.path().to_str().unwrap();
        let put = |changes: &[(&str, &str)]| {
            let mut record = json!({
                "conversationId": ID, "agyPid": 400, "agyStartTicks": "4377321",
                "kittyWindowId": "7", "kittyPid": "200", "kittyListenOn": "unix:@kitty-200-synthetic",
            });
            for (key, value) in changes {
                record[*key] = (*value).into();
            }
            write_private_json(at(&data, &format!("{ID}.json")), &record, Platform::CURRENT).unwrap();
        };
        // One open with a fake kitty: the result, and the arguments of each kitty call.
        let open = |id: &str, kitty_works: bool| {
            let calls = Mutex::new(Vec::new());
            let result = focus_agy_in_kitty(
                data_dir,
                id,
                proc.path().to_str().unwrap(),
                |record: &Value, id| record["conversationId"] == id,
                |pid| (pid == 400).then(|| "4377321".to_owned()),
                |args| {
                    calls.lock().unwrap().push(args.join(" "));
                    if kitty_works { Ok(String::new()) } else { Err(()) }
                },
            );
            (result.map_err(|error| error.to_string()), calls.into_inner().unwrap())
        };
        let refused = Err(AGY_FOCUS_ERROR.to_owned());
        put(&[]);
        // The focus call, then the `ls` title read; the output is empty, so the raise has the PID only.
        let to = "@ --to unix:@kitty-200-synthetic";
        let focus = format!("{to} focus-window --match id:7");
        let (result, calls) = open(ID, true);
        assert_eq!(result, Ok(KittyFocus { kitty_pid: Some(200), title: None }));
        assert_eq!(calls, [focus.clone(), format!("{to} ls")]);
        assert_eq!(open(ID, false), (refused.clone(), vec![focus]));
        for change in [
            ("kittyListenOn", "-unix:@x"),
            ("kittyListenOn", "unix:@kitty-200\u{1b}"),
            ("agyStartTicks", "1"),
            ("kittyListenOn", "unix:@kitty-1"),
        ] {
            put(&[change]);
            assert_eq!(open(ID, true), (refused.clone(), Vec::new()), "{change:?}");
        }
        assert_eq!(open("../x", true), (refused, Vec::new()));
    }
}
