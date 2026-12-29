//! `test/claude-hook.test.mjs`: the parts for `writeTarget`. The tests of the hook entries go with claude-hook.

#![cfg(unix)]

use std::cell::RefCell;
use std::fs::{self, Metadata};
use std::io::Write;
use std::path::Path;

use asb_core::js::Lossless;
use asb_core::safe_file::{WriteTargetError, mode, set_mode, write_target};
use serde_json::json;

use crate::support::{at, names};

fn value() -> Lossless {
    json!({ "model": "made-up", "hooks": { "PermissionRequest": [] }, "list": [1, { "a": "é" }] }).into()
}
const TEXT: &str = "{\n  \"model\": \"made-up\",\n  \"hooks\": {\n    \"PermissionRequest\": []\n  },\n  \"list\": [\n    1,\n    {\n      \"a\": \"é\"\n    }\n  ]\n}\n";

fn file_mode(file: impl AsRef<Path>) -> u32 {
    mode(&fs::metadata(file).unwrap())
}

fn info(file: &str) -> Metadata {
    fs::metadata(file).unwrap()
}

#[test]
fn install_makes_a_missing_settings_file_with_mode_0600_and_only_the_hook_entry() {
    let config = tempfile::tempdir().unwrap();
    let file = at(&config, "settings.json");
    write_target(&file, None, &value(), |_| Ok(())).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), TEXT);
    assert_eq!(file_mode(&file), 0o600);
    assert_eq!(names(&config), ["settings.json"]);
}

/// The baseline test sets umask 022 for its process; here the umask of the test run applies.
#[test]
fn under_umask_022_the_temporary_file_the_final_file_and_the_backup_keep_mode_0600() {
    for wanted in [0o600, 0o664] {
        let config = tempfile::tempdir().unwrap();
        let file = at(&config, "settings.json");
        fs::write(&file, "{\"model\":\"made-up\"}").unwrap();
        set_mode(&file, wanted).unwrap();
        let seen = RefCell::new(Vec::new());
        let before_rename = |temporary: &Path| {
            seen.borrow_mut().push((temporary.parent().unwrap().to_owned(), file_mode(temporary)));
            Ok(())
        };
        write_target(&file, Some(&info(&file)), &value(), before_rename).unwrap();
        assert_eq!(seen.into_inner(), [(config.path().to_owned(), wanted)]);
        assert_eq!(fs::read_to_string(&file).unwrap(), TEXT);
        assert_eq!(file_mode(&file), wanted);
        let backup = at(&config, "settings.json.asb-backup");
        assert_eq!(file_mode(&backup), wanted);
        assert_eq!(fs::read_to_string(&backup).unwrap(), "{\"model\":\"made-up\"}");
        assert_eq!(names(&config), ["settings.json", "settings.json.asb-backup"]);
        // The first backup stays.
        write_target(&file, Some(&info(&file)), &json!({}).into(), |_| Ok(())).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "{}\n");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "{\"model\":\"made-up\"}");
    }
}

#[test]
fn a_write_between_the_read_and_the_rename_changes_nothing_and_asks_for_a_new_run() {
    let config = tempfile::tempdir().unwrap();
    let file = at(&config, "settings.json");
    let append = |_: &Path| fs::OpenOptions::new().append(true).create(true).open(&file)?.write_all(b" ");
    fs::write(&file, "{}").unwrap();
    let error = write_target(&file, Some(&info(&file)), &value(), append).unwrap_err();
    assert!(matches!(error, WriteTargetError::Changed));
    assert_eq!(error.to_string(), "Settings changed during the install. Run it again.");
    assert_eq!(fs::read_to_string(&file).unwrap(), "{} ");
    assert_eq!(names(&config), ["settings.json"]);
    // A file made at the same time stays.
    fs::remove_file(&file).unwrap();
    assert!(matches!(write_target(&file, None, &value(), append), Err(WriteTargetError::Changed)));
    assert_eq!(fs::read_to_string(&file).unwrap(), " ");
    assert_eq!(names(&config), ["settings.json"]);
}

/// No baseline test: the settings that ASB does not change keep the bytes of Node.js, also a lone surrogate.
#[test]
fn the_other_settings_of_the_file_keep_their_bytes() {
    let config = tempfile::tempdir().unwrap();
    let file = at(&config, "settings.json");
    let text = "{\n  \"env\": \"\\ud83d \u{fdd0} é\",\n  \"n\": 1e+21\n}\n";
    fs::write(&file, text).unwrap();
    let value = asb_core::js::parse_lossless(text).unwrap();
    write_target(&file, Some(&info(&file)), &value, |_| Ok(())).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), text);
}

/// No baseline test: `copyFile` gives the copy the group of the source. This needs a user with a second group.
#[test]
fn the_backup_has_the_group_of_the_file() {
    let own = rustix::process::getegid();
    let Some(group) = rustix::process::getgroups().unwrap().into_iter().find(|group| *group != own) else { return };
    let config = tempfile::tempdir().unwrap();
    let file = at(&config, "settings.json");
    fs::write(&file, "{}").unwrap();
    std::os::unix::fs::chown(&file, None, Some(group.as_raw())).unwrap();
    write_target(&file, Some(&info(&file)), &value(), |_| Ok(())).unwrap();
    let backup = info(&at(&config, "settings.json.asb-backup"));
    assert_eq!(std::os::unix::fs::MetadataExt::gid(&backup), group.as_raw());
}

/// No baseline test: the bytes of the first write, which `copyFile` makes with the mode first. A set-user-ID bit goes away with the write.
#[test]
fn the_backup_of_a_file_with_a_set_user_id_bit_does_not_have_the_bit() {
    if rustix::process::getuid().is_root() {
        return;
    }
    // The modes of the backups that the baseline made for these files.
    for (wanted, copied) in
        [(0o4600, 0o600), (0o4755, 0o755), (0o6777, 0o777), (0o2770, 0o770), (0o2600, 0o2600), (0o1600, 0o1600)]
    {
        let config = tempfile::tempdir().unwrap();
        let file = at(&config, "settings.json");
        fs::write(&file, "{}").unwrap();
        set_mode(&file, wanted).unwrap();
        if file_mode(&file) != wanted {
            // A folder of another group.
            continue;
        }
        write_target(&file, Some(&info(&file)), &value(), |_| Ok(())).unwrap();
        assert_eq!(file_mode(at(&config, "settings.json.asb-backup")), copied, "{wanted:o}");
    }
}
