//! `test/mcode-windows.test.mjs`: the Windows branches with injected processes. The install tests, the hook records, and the Bridge are in
//! later parts, and so is the board open of a focusable row.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::sync::Mutex;

use asb_core::agy::records::AgyRecord;
use asb_core::focus::ProcessIdentity;
use asb_core::mcode::live::{
    McodeWt, mcode_store_file, mcode_windows_process, mcode_windows_sessions, read_mcode_records, read_mcode_wt,
};
use asb_core::mcode::rows::{
    MCODE_WT_FOCUS_ERROR, McodeOpenCheck, McodeReader, McodeTools, focus_mcode_in_windows_terminal, live_sessions,
};
use asb_core::opener::OpenError;
use asb_core::path;
use asb_core::platform::Platform;
use asb_core::process::RunOptions;
use asb_core::sqlite::Row;
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde_json::json;
use tempfile::TempDir;

use super::mcode_data::{by_id, closed_tools};
use super::place::{Place, live_record};
use crate::support::{FakeRun, at};

const ID: &str = "mvs_cccccccccccccccccccccccccccccccc";
const OTHER: &str = "mvs_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const TICKS: &str = "134085888000000001";

/// The script of each PowerShell run.
fn scripts<F: Fn(&str) -> Option<String>>(run: &FakeRun<F>) -> Vec<String> {
    let script = |encoded: &String| {
        let bytes = BASE64_STANDARD.decode(encoded).unwrap();
        String::from_utf16(&bytes.chunks(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>())
            .unwrap()
    };
    let calls = run.calls();
    assert!(calls.iter().all(|call| call.program == "powershell.exe"));
    calls.iter().map(|call| script(call.args.last().unwrap())).collect()
}

fn identity() -> ProcessIdentity {
    ProcessIdentity { pid: 4100, start_ticks: TICKS.to_owned() }
}

#[test]
fn the_windows_mcode_walk_asks_for_the_first_node_exe_that_runs_the_mcode_package_from_the_given_pid_up() {
    let fake = FakeRun::new(|_| Some(format!("4100 {TICKS}\r\n")));
    let run = |program: &str, args: &[&str], options: &RunOptions| fake.run(program, args, options);
    assert_eq!(mcode_windows_process(5200, &run), Some(identity()));
    for pid in [1, 0] {
        assert_eq!(mcode_windows_process(pid, &run), None);
    }
    let scripts = scripts(&fake);
    assert_eq!(scripts.len(), 1);
    for part in [
        "$p = 5200\n",
        "$i -lt 5 ",
        r"$x.Name -ieq 'node.exe' -and $x.CommandLine -match '[\\/]@minimax-ai[\\/]code[\\/]'",
        "CreationDate.ToFileTimeUtc()",
    ] {
        assert!(scripts[0].contains(part), "{part}");
    }
    let none = FakeRun::new(|_| Some(String::new()));
    assert_eq!(mcode_windows_process(5200, &|program, args, options| none.run(program, args, options)), None);
}

#[test]
fn the_wt_file_names_the_same_mcode_process() {
    let place = Place::new(&[]);
    let guid = "0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b";
    let put = |window: &str, session: &str| {
        let value = json!({ "agyPid": 4100, "agyStartTicks": TICKS, "wtWindow": window, "wtSession": session });
        place.write(&format!("{ID}.wt.json"), &value.to_string());
    };
    let read = |identity: &ProcessIdentity| read_mcode_wt(&place.records, ID, identity, Platform::CURRENT);
    put("asb-mcode-cccccccc", guid);
    let wanted = McodeWt { window: Some("asb-mcode-cccccccc".to_owned()), session: Some(guid.to_owned()) };
    assert_eq!(read(&identity()), Some(wanted));
    assert_eq!(read(&ProcessIdentity { start_ticks: "9".to_owned(), ..identity() }), None);
    assert_eq!(read(&ProcessIdentity { pid: 4101, ..identity() }), None);
    put("asb-pi-cccccccc", "made-up");
    assert_eq!(read(&identity()), None);
}

#[test]
fn the_windows_session_scan_reads_only_mcode_ids_after_session_from_node_exe_command_lines() {
    let (upper, lower) = (format!("MVS_{}", "A".repeat(32)), format!("mvs_{}", "b".repeat(32)));
    let fake = FakeRun::new(|_| Some(format!("{upper}\r\n{lower}\r\nmade-up line\r\nmvs_short\r\n")));
    let sessions = mcode_windows_sessions(&|program, args, options| fake.run(program, args, options)).unwrap();
    assert_eq!(sessions, HashSet::from([upper.to_lowercase(), lower.clone()]));
    let script = &scripts(&fake)[0];
    for part in [
        "Get-CimInstance Win32_Process -Filter \"Name='node.exe'\"",
        r"-match '[\\/]@minimax-ai[\\/]code[\\/]'",
        r#"'\s--session\s+["'']?(mvs_[0-9a-fA-F]{32})(?![0-9a-zA-Z_])'"#,
        "{ $Matches[1] }",
    ] {
        assert!(script.contains(part), "{part}");
    }
}

fn hook_record() -> AgyRecord {
    AgyRecord { conversation_id: ID.to_owned(), process: Some(identity()), state_at_ms: 1.0, ..AgyRecord::default() }
}

#[test]
fn the_windows_open_check_a_live_hook_record_first_else_one_session_scan_per_check() {
    let fake = FakeRun::new(|_| Some(format!("{OTHER}\r\n")));
    let tools = |ticks: &'static str| McodeTools {
        hook_records: Box::new(|()| vec![hook_record()]),
        start_of: Box::new(move |pid| (pid == 4100).then(|| ticks.to_owned())),
        live_sessions: Box::new(|()| {
            live_sessions(Platform::Windows, "/none", &|program, args, options| fake.run(program, args, options))
        }),
        ..closed_tools(Platform::Windows)
    };
    let live = tools(TICKS);
    let check = McodeOpenCheck::new(&live);
    assert!(check.is_open(ID));
    assert_eq!(fake.count(), 0);
    assert!(check.is_open(OTHER));
    assert!(!check.is_open(&format!("mvs_{}", "f".repeat(32))));
    assert_eq!(fake.count(), 1);
    assert!(!McodeOpenCheck::new(&tools("9")).is_open(ID));
}

/// A made-up hook record and WT file of a live mcode; `pid` is the process of the WT file.
fn focus_place(window: Option<&str>, pid: u32) -> Place {
    let place = Place::new(&[]);
    let changes = json!({
        "agyPid": 4100, "agyStartTicks": TICKS, "kittyWindowId": null, "kittyPid": null, "kittyListenOn": null,
    });
    place.put(ID, live_record(ID), changes);
    let window = window.map_or_else(|| json!({}), |window| json!({ "wtWindow": window }));
    let mut wt = json!({ "agyPid": pid, "agyStartTicks": TICKS });
    wt.as_object_mut().unwrap().extend(window.as_object().unwrap().clone());
    place.write(&format!("{ID}.wt.json"), &wt.to_string());
    place
}

type Started = Mutex<Vec<(String, Vec<String>)>>;

fn focus_tools<'a>(
    place: &'a Place,
    ticks: &'static str,
    wt: Option<&'static str>,
    started: &'a Started,
) -> McodeTools<'a> {
    McodeTools {
        records_dir: place.records.clone(),
        hook_records: Box::new(|()| read_mcode_records(&place.records, &place.home())),
        start_of: Box::new(move |pid| (pid == 4100).then(|| ticks.to_owned())),
        find_executable: Box::new(move |name| Ok(wt.filter(|_| name == "wt").map(str::to_owned))),
        start: Box::new(|program, args, _| {
            started.lock().unwrap().push((program.to_owned(), args.iter().map(|arg| (*arg).to_owned()).collect()));
            Ok(())
        }),
        ..closed_tools(Platform::Windows)
    }
}

const WINDOW: Option<&str> = Some("asb-mcode-cccccccc");
const WT: Option<&str> = Some("C:\\made-up\\wt.exe");

#[test]
fn focus_brings_the_named_windows_terminal_window_of_a_live_mcode_to_the_front_and_fails_closed_on_any_mismatch() {
    let started = Started::default();
    let good = focus_place(WINDOW, 4100);
    assert_eq!(focus_mcode_in_windows_terminal(ID, &focus_tools(&good, TICKS, WT, &started)), Ok(()));
    let args = ["-w", "asb-mcode-cccccccc", "focus-tab", "--target", "0"].map(str::to_owned).to_vec();
    assert_eq!(std::mem::take(&mut *started.lock().unwrap()), [("C:\\made-up\\wt.exe".to_owned(), args)]);
    let error = Err(OpenError(MCODE_WT_FOCUS_ERROR.to_owned()));
    let (no_window, other_process) = (focus_place(None, 4100), focus_place(WINDOW, 4101));
    for (id, place, ticks, wt) in [
        (ID, &no_window, TICKS, WT),
        (ID, &other_process, TICKS, WT),
        (ID, &good, "9", WT),
        (ID, &good, TICKS, None),
        ("mvs_bad", &good, TICKS, WT),
    ] {
        assert_eq!(focus_mcode_in_windows_terminal(id, &focus_tools(place, ticks, wt, &started)), error);
    }
    assert!(started.lock().unwrap().is_empty());
    // A Windows Terminal that does not start is the same error.
    let mut tools = focus_tools(&good, TICKS, WT, &started);
    tools.start = Box::new(|_, _, _| Err(io::ErrorKind::NotFound.into()));
    assert_eq!(focus_mcode_in_windows_terminal(ID, &tools), error);
}

#[test]
fn the_windows_dashboard_marks_only_a_live_session_with_an_asb_windows_terminal_window_as_focusable() {
    let (place, started, data) = (focus_place(WINDOW, 4100), Started::default(), TempDir::new().unwrap());
    let data_dir = at(&data, "");
    let store = mcode_store_file(&data_dir);
    fs::create_dir_all(path::dirname(&store)).unwrap();
    fs::write(&store, "").unwrap();
    let now_ms = 1_797_508_800_000_i64;
    let session = |id: &str| -> Row {
        let row = json!({
            "session_id": id, "workspace_dir": "/work/demo", "title": "Made-up", "status": "idle", "archived": 0, "created_at_ms": 1,
            "updated_at_ms": now_ms, "extra_data_json": "{}", "history_relative_dir": "x",
        });
        Row(row.as_object().unwrap().clone())
    };
    let can_focus = |wt| {
        let mut tools = focus_tools(&place, TICKS, wt, &started);
        tools.query = Box::new(|_, sql| {
            let is_sessions = sql.contains("select session_id, workspace_dir");
            Ok(if is_sessions { vec![session(ID), session(OTHER)] } else { Vec::new() })
        });
        let rows = by_id(&McodeReader::new(tools).load_store(&data_dir, now_ms).unwrap());
        (rows[ID].can_focus, rows[OTHER].can_focus)
    };
    assert_eq!(can_focus(WT), (true, false));
    assert_eq!(can_focus(None), (false, false));
}
