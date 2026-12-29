//! The parts of `test/mcode-hook.test.mjs` for the records folder, the live mcode process, the ask file, and the mailbox. The hook with its
//! records, requests, and settings file is in a later part.

use std::io;

use asb_core::focus::ProcessIdentity;
use asb_core::mcode::live::{McodeProcess, mcode_process, mcode_records_dir, read_mcode_ask_at_ms};
use asb_core::path;
use asb_core::platform::Platform;

use super::place::Place;
use crate::support::env;

const ID: &str = "mvs_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HOOK: u32 = 90;

/// This hook process, then mcode `pid`, then shell 300.
fn walk(pid: u32, ticks: &str, command: &str, environ: &str) -> Option<McodeProcess> {
    let stat = |pid: u32, comm: &str, parent: u32, ticks: &str| {
        format!("{pid} ({comm}) S {parent} {} {ticks} 0 0\n", ["0"; 17].join(" "))
    };
    mcode_process(HOOK, |asked, name| match (asked, name) {
        (HOOK, "stat") => Ok(stat(HOOK, "node", pid, "1")),
        (asked, "stat") if asked == pid => Ok(stat(pid, "mcode", 300, ticks)),
        (asked, "cmdline") if asked == pid => Ok(command.to_owned()),
        (asked, "environ") if asked == pid => Ok(environ.to_owned()),
        _ => Err(io::ErrorKind::NotFound.into()),
    })
}

const KITTY: &str = "HOME=/x\0KITTY_WINDOW_ID=7\0KITTY_PID=3100\0KITTY_LISTEN_ON=unix:/tmp/made-up.sock\0";

fn found(pid: u32, ticks: &str) -> McodeProcess {
    McodeProcess {
        identity: ProcessIdentity { pid, start_ticks: ticks.to_owned() },
        kitty_window_id: Some("7".to_owned()),
        kitty_pid: Some("3100".to_owned()),
        kitty_listen_on: Some("unix:/tmp/made-up.sock".to_owned()),
    }
}

#[test]
fn hook_records_keep_the_kitty_fields_of_the_live_mcode_process() {
    assert_eq!(walk(400, "4377321", "/usr/bin/mcode\0--session\0x\0", KITTY), Some(found(400, "4377321")));
    // A bad value of the environment is left out.
    let bad =
        walk(400, "4377321", "mcode\0", "KITTY_WINDOW_ID=x\0KITTY_PID=\0KITTY_LISTEN_ON=tcp:localhost:1\0").unwrap();
    assert_eq!((bad.kitty_window_id, bad.kitty_pid, bad.kitty_listen_on), (None, None, None));
    assert_eq!(walk(400, "4377321", "/usr/bin/other\0", KITTY), None);
}

#[test]
fn the_live_mcode_renames_its_process_to_minimax_code_and_the_hook_still_finds_it() {
    assert_eq!(walk(402, "6000000", "minimax-code\0", KITTY), Some(found(402, "6000000")));
}

#[test]
fn an_ask_user_pre_tool_use_saves_its_time_next_to_the_record() {
    let place = Place::new(&[]);
    let read = |id: &str| read_mcode_ask_at_ms(&place.records, id, Platform::CURRENT);
    assert_eq!(read(ID), None);
    for (text, at_ms) in [
        ("{\"askAtMs\":2000}", Some(2000.0)),
        ("{\"askAtMs\":\"2000\"}", None),
        ("{\"askAtMs\":1.5}", None),
        ("{\"askAtMs\":0}", None),
        ("{\"askAtMs\":9007199254740992}", None),
        ("not json", None),
    ] {
        place.write(&format!("{ID}.ask.json"), text);
        assert_eq!(read(ID), at_ms, "{text}");
    }
    assert_eq!(read("../x"), None);
}

#[test]
fn mcode_records_use_one_folder_with_and_without_xdg_state_home() {
    let home = path::resolve(&path::current_dir().unwrap(), &["/home/someone"]);
    let expected = path::join(&[&home, ".local", "state", "asb", "mcode"]);
    for values in [&[][..], &[("XDG_STATE_HOME", "/custom/state")]] {
        assert_eq!(mcode_records_dir(&env(values), &home, Platform::Linux), expected);
    }
}

#[cfg(unix)]
#[test]
fn the_mcode_stop_hook_takes_a_bridge_message_with_a_uuid_id_once_names_it_in_taken_and_refuses_other_ids() {
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;

    use asb_core::agy::mailbox::StopHook;
    use asb_core::mcode::mailbox::{mcode_mailbox_dir, take_mcode_mailbox};

    use super::place::write_private;
    use crate::support::{at, names};

    let runtime = tempfile::TempDir::new().unwrap();
    let dir = at(&runtime, "asb-mcode-mailbox");
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let env = env(&[("XDG_RUNTIME_DIR", runtime.path().to_str().unwrap())]);
    assert_eq!(mcode_mailbox_dir(&env).as_ref(), Some(&dir));
    // mcode strips the XDG variables: the standard runtime folder counts.
    let standard = format!("/run/user/{}/asb-mcode-mailbox", rustix::process::getuid().as_raw());
    assert_eq!(mcode_mailbox_dir(&crate::support::env(&[])), Some(standard));

    let (input, text) = ("16a48bd1-8ff3-41c6-8c77-fd1124d4aa7a", "[ASB Bridge peer message from fixture.]\nMade-up");
    let put = |id: &str| {
        let message = serde_json::json!({ "id": id, "text": text }).to_string();
        write_private(at(&dir, &format!("{ID}.msg")), &message);
    };
    let stop = || {
        let hook = StopHook { conversation_id: ID, continuation_active: false };
        take_mcode_mailbox(&hook, &env).unwrap().map(|text| text.to_string_lossy())
    };
    put(input);
    assert_eq!(stop().as_deref(), Some(text));
    let taken = at(&dir, &format!("{ID}.taken"));
    assert_eq!(fs::read_to_string(&taken).unwrap(), input);
    // The continued guard of the first Stop, then an empty mailbox.
    assert_eq!((stop(), stop()), (None, None));
    fs::remove_file(taken).unwrap();
    for id in [ID, "not-a-uuid"] {
        put(id);
        assert_eq!(stop(), None);
        assert_eq!(names(&dir).len(), 0);
    }
}
