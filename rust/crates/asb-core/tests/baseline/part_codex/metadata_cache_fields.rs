//! `test/metadata-cache-fields.test.mjs`: the Codex tests. The key list of the baseline is the type `GlobalState` here, which can hold only the
//! unread list; `oracle` has the states.

use std::sync::Arc;

use asb_core::codex::database::StateFiles;
use asb_core::codex::native_read::{GlobalState, parse_codex_global_state};
use tempfile::TempDir;

use super::support::set_file_time;
use crate::support::at;

const STATE: &str = r#"{"extra-key":{"note":"PRIVATE"},"electron-thread-read-state-v1":{"version":1,"legacyMigration":{"note":"PRIVATE"},
  "unreadByIdentity":{"identity-a":{"local:092af2cb59bdd804c6f7f1cd1d85464b682974e43cd517397d25510024034d1c":["aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"]}}}}"#;

#[test]
fn the_codex_global_state_cache_keeps_only_the_keys_that_the_reader_reads() {
    let folder = TempDir::new().unwrap();
    let path = at(&folder, ".codex-global-state.json");
    std::fs::write(&path, STATE).unwrap();
    let files = StateFiles::default();
    let cached = files.read_global_state(&path, "");
    assert_eq!(*cached, parse_codex_global_state(STATE).unwrap());
    assert_ne!(*cached, GlobalState::default());
    assert!(!format!("{cached:?}").contains("PRIVATE"));
    // The same file is not parsed again, a changed one is, and an event drops the kept result.
    assert!(Arc::ptr_eq(&cached, &files.read_global_state(&path, "")));
    set_file_time(&path, 1_766_400_000_000);
    let changed = files.read_global_state(&path, "");
    assert!(!Arc::ptr_eq(&cached, &changed));
    files.invalidate(Some(&path));
    assert!(!Arc::ptr_eq(&changed, &files.read_global_state(&path, "")));

    // A file without the key, a missing file, a damaged file, and a value that is not an object are empty.
    for text in ["{\"extra-key\":1}", "[1, 2]", "null", "5"] {
        assert_eq!(parse_codex_global_state(text).unwrap(), GlobalState::default());
    }
    let absent = at(&folder, "absent");
    // A missing file gives a new value at each load, so the last load is not used again (RCX-312).
    assert!(!Arc::ptr_eq(&files.read_global_state(&absent, ""), &files.read_global_state(&absent, "")));
    std::fs::write(&path, "{bad").unwrap();
    assert_eq!(*files.read_global_state(&path, ""), GlobalState::default());
}
