//! The mailbox tests of `test/asb-agy-hook.test.mjs`: the files and their modes. The hook itself with its reply and its record is in a later
//! part. On Windows no folder is a private mailbox, so nothing is taken there.

#![cfg(unix)]

use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::time::UNIX_EPOCH;

use asb_core::agy::mailbox::{AGY_MAILBOX_TTL_MS, StopHook, take_agy_mailbox};
use asb_core::js::Units;
use asb_core::platform::Env;
use asb_core::safe_file::{mode, set_mode};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::place::write_private;
use crate::support::{at, env, names};

const ID: &str = "c3a1f0de-1111-4222-8333-944455566677";
const INPUT: &str = "16a48bd1-8ff3-41c6-8c77-fd1124d4aa7a";
const BODY: &str = "[ASB Bridge peer message from fixture.]\nSecond\tline";

struct Mailbox {
    runtime: TempDir,
    dir: String,
    env: Env,
}

impl Mailbox {
    fn new() -> Self {
        let runtime = TempDir::new().unwrap();
        let dir = at(&runtime, "asb-agy-mailbox");
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let env = env(&[("XDG_RUNTIME_DIR", runtime.path().to_str().unwrap())]);
        Self { runtime, dir, env }
    }

    fn file(&self, extension: &str) -> String {
        at(&self.dir, &format!("{ID}.{extension}"))
    }

    fn put(&self) {
        self.put_message(json!({ "id": INPUT, "text": BODY }));
    }

    fn put_message(&self, message: Value) {
        write_private(self.file("msg"), &message.to_string());
    }

    fn take(&self, hook: &StopHook) -> io::Result<Option<String>> {
        Ok(take_agy_mailbox(hook, &self.env)?.map(|text: Units| text.to_string_lossy()))
    }

    /// A Stop of the session. The hook gives its neutral reply for an error.
    fn stop(&self) -> Option<String> {
        self.take(&StopHook { conversation_id: ID, continuation_active: false }).ok().flatten()
    }

    fn message_id(&self) -> String {
        let text = fs::read_to_string(self.file("msg")).unwrap();
        asb_core::js::parse(&text).unwrap()["id"].as_str().unwrap().to_owned()
    }
}

fn file_mode(file: &str) -> u32 {
    mode(&fs::symlink_metadata(file).unwrap())
}

#[test]
fn stop_claims_once_and_its_next_stop_leaves_the_next_file_in_place() {
    let mailbox = Mailbox::new();
    mailbox.put();
    let replies = std::thread::scope(|scope| {
        let stops = [0, 1].map(|_| scope.spawn(|| mailbox.stop()));
        stops.map(|stop| stop.join().unwrap())
    });
    assert_eq!(replies.iter().flatten().collect::<Vec<_>>(), [BODY]);
    assert_eq!(fs::read_to_string(mailbox.file("taken")).unwrap(), INPUT);
    assert_eq!(file_mode(&mailbox.file("taken")), 0o600);
    // Two concurrent Stops can use up the guard. Set it again to test the next Stop in order.
    write_private(mailbox.file("continued"), "");
    fs::remove_file(mailbox.file("taken")).unwrap();
    mailbox.put();
    assert_eq!(mailbox.stop(), None);
    assert_eq!(mailbox.message_id(), INPUT);
    assert_eq!(names(&mailbox.dir), [format!("{ID}.msg")]);
    assert_eq!(mailbox.stop().as_deref(), Some(BODY));
    // The files that the Bridge and an older hook read.
    assert_eq!(names(&mailbox.dir), [format!("{ID}.continued"), format!("{ID}.taken")]);
    let guard = fs::read(mailbox.file("continued")).unwrap();
    assert_eq!((guard.len(), file_mode(&mailbox.file("continued"))), (0, 0o600));
}

/// No baseline test of its own: libuv makes the call again (D-43).
#[cfg(target_os = "linux")]
#[test]
fn stop_takes_its_message_when_the_disk_interrupts_each_change() {
    let name = "part_agy_mcode::asb_agy_hook::stop_takes_its_message_when_the_disk_interrupts_each_change";
    if crate::runtime_text::with_each_change_interrupted(name).is_none() {
        return;
    }
    let mailbox = Mailbox::new();
    mailbox.put();
    let hook = StopHook { conversation_id: ID, continuation_active: false };
    assert_eq!(mailbox.take(&hook).unwrap().as_deref(), Some(BODY));
    assert_eq!(names(&mailbox.dir), [format!("{ID}.continued"), format!("{ID}.taken")]);
    assert_eq!(mailbox.take(&hook).unwrap(), None);
    assert_eq!(names(&mailbox.dir), [format!("{ID}.taken")]);
}

#[test]
fn stop_skips_continuation_active_unsafe_files_and_controls_and_stays_neutral_on_every_fault() {
    let mailbox = Mailbox::new();
    mailbox.put();
    let skipped = [
        StopHook { conversation_id: ID, continuation_active: true },
        StopHook::default(),
        StopHook { conversation_id: "../x", continuation_active: false },
    ];
    for hook in skipped {
        assert_eq!(mailbox.take(&hook).unwrap(), None);
    }
    set_mode(&mailbox.dir, 0o755).unwrap();
    assert_eq!(mailbox.stop(), None);
    set_mode(&mailbox.dir, 0o700).unwrap();
    assert_eq!(mailbox.message_id(), INPUT);
    let outside = at(&mailbox.runtime, "untouched");
    fs::rename(mailbox.file("msg"), &outside).unwrap();
    symlink(&outside, mailbox.file("msg")).unwrap();
    assert_eq!(mailbox.stop(), None);
    assert!(fs::read_to_string(&outside).unwrap().contains(INPUT));
    write_private(mailbox.file("msg"), &"x".repeat(24 * 1024 + 1));
    assert_eq!(mailbox.stop(), None);
    mailbox.put();
    let file = fs::File::options().write(true).open(mailbox.file("msg")).unwrap();
    file.set_modified(UNIX_EPOCH).unwrap();
    assert_eq!((mailbox.stop(), AGY_MAILBOX_TTL_MS), (None, 3_600_000.0));
    mailbox.put();
    set_mode(mailbox.file("msg"), 0o644).unwrap();
    assert_eq!(mailbox.stop(), None);
    write_private(mailbox.file("msg"), "not json");
    assert_eq!(mailbox.stop(), None);
    mailbox.put_message(json!({ "id": INPUT, "text": "bad\u{9b}" }));
    assert_eq!(mailbox.stop(), None);
    mailbox.put();
    fs::create_dir(mailbox.file("taken")).unwrap();
    assert_eq!(mailbox.stop(), None);
    // Each bad message is gone, and a fault leaves no guard.
    assert_eq!(names(&mailbox.dir), [format!("{ID}.taken")]);
}

#[test]
fn stop_replaces_a_stale_taken_marker_and_continues_with_the_new_input() {
    let mailbox = Mailbox::new();
    mailbox.put();
    write_private(mailbox.file("taken"), "previous");
    // The ID of the hook can have capitals; the files have none.
    let hook = StopHook { conversation_id: &ID.to_uppercase(), continuation_active: false };
    assert_eq!(mailbox.take(&hook).unwrap().as_deref(), Some(BODY));
    assert_eq!(fs::read_to_string(mailbox.file("taken")).unwrap(), INPUT);
    assert_eq!(file_mode(&mailbox.file("taken")), 0o600);
    assert_eq!(names(&mailbox.dir), [format!("{ID}.continued"), format!("{ID}.taken")]);
}

/// Not in a baseline test: a damaged message file, whose other value is nested deeper than the lossless form reads (1000).
#[test]
fn stop_takes_a_message_next_to_a_value_of_any_depth() {
    for depth in [999, 1000, 1001, 3000] {
        let mailbox = Mailbox::new();
        let deep = "[".repeat(depth) + &"]".repeat(depth);
        write_private(mailbox.file("msg"), &format!(r#"{{"id":"{INPUT}","text":"a","x":{deep}}}"#));
        assert_eq!(mailbox.stop().as_deref(), Some("a"), "{depth}");
        assert_eq!(fs::read_to_string(mailbox.file("taken")).unwrap(), INPUT);
        assert_eq!(names(&mailbox.dir), [format!("{ID}.continued"), format!("{ID}.taken")]);
    }
}
