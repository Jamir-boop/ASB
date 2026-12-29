//! `test/usage-scan-cache.test.mjs`: the test of the private files. The others go with usage-scan-cache.

#![cfg(unix)]

use std::fs;
use std::io::{self, Write};

use asb_core::platform::Platform::Linux;
use asb_core::process::error_code;
use asb_core::safe_file::{
    TemporaryFile, create_private_dir, mode, open_no_follow, open_record, read_private_json, set_mode,
    write_private_file, write_private_json,
};
use serde_json::json;

use crate::support::{at, names};

/// The baseline test counts the calls of open, write, sync, close, and rename. Here the sync fails: the data was written before it, and the old
/// file is still there. The second form is the one of `saveUsageCache`, which writes in parts.
#[test]
fn private_files_sync_to_disk_before_the_rename_and_a_failed_write_leaves_no_temporary_file() {
    let dir = tempfile::tempdir().unwrap();
    let folder = at(&dir, "usage");
    let file = at(&folder, "ledger.json");
    write_private_json(&file, &json!({ "a": 1 }), Linux).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "{\"a\":1}");
    assert_eq!(mode(&fs::metadata(&file).unwrap()), 0o600);
    assert_eq!(mode(&fs::metadata(&folder).unwrap()), 0o700);
    let failed = write_private_file(&file, Linux, |handle| {
        handle.write_all(b"half")?;
        Err(io::ErrorKind::StorageFull.into())
    });
    assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(names(&folder), ["ledger.json"]);
    assert_eq!(fs::read_to_string(&file).unwrap(), "{\"a\":1}");

    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        use crate::support::with_refused_call;
        use rustix::io::Errno;
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

        let written = AtomicU64::new(0);
        let in_parts = || {
            write_private_file(&file, Linux, |handle| {
                (0..3).try_for_each(|_| handle.write_all(b"part"))?;
                written.store(handle.metadata()?.len(), Relaxed);
                Ok(())
            })
        };
        let json = || write_private_json(&file, &json!({ "a": 2 }), Linux);
        for error in [with_refused_call("fsync", Errno::IO, json), with_refused_call("fsync", Errno::IO, in_parts)] {
            assert_eq!(error_code(&error.unwrap_err()), "EIO");
            assert_eq!(names(&folder), ["ledger.json"]);
            assert_eq!(fs::read_to_string(&file).unwrap(), "{\"a\":1}");
        }
        assert_eq!(written.load(Relaxed), 12);
        in_parts().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "partpartpart");
    }
}

/// No baseline test of its own: the read takes only a private file in a private folder.
#[test]
fn a_private_file_with_another_mode_or_behind_a_link_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let folder = at(&dir, "usage");
    let file = at(&folder, "rates.json");
    let read = |file: &str| read_private_json(file, Linux);
    assert_eq!(read(&file), None);
    write_private_json(&file, &json!([1]), Linux).unwrap();
    assert_eq!(read(&file), Some(json!([1])));
    set_mode(&file, 0o644).unwrap();
    assert_eq!(read(&file), None);
    set_mode(&file, 0o600).unwrap();
    set_mode(&folder, 0o755).unwrap();
    assert_eq!(read(&file), None);
    // A write makes the folder private again.
    write_private_json(&file, &json!([2]), Linux).unwrap();
    assert_eq!(read(&file), Some(json!([2])));
    let link = at(&folder, "link.json");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    assert_eq!(read(&link), None);
    let linked_folder = at(&dir, "linked");
    std::os::unix::fs::symlink(&folder, &linked_folder).unwrap();
    assert_eq!(read(&at(&linked_folder, "rates.json")), None);
    let error = write_private_json(at(&linked_folder, "rates.json"), &json!([3]), Linux).unwrap_err();
    assert_eq!(error.to_string(), "The usage cache folder is not a folder of this user.");
    // An `Error` of ASB has no code.
    assert_eq!(error_code(&error), "");
    // JSON of another program, with a lone surrogate.
    let text = r#"{"a":"\ud83d","b":1}"#;
    let value = asb_core::js::parse_lossless(text).unwrap();
    let json = asb_core::js::stringify_lossless(&value);
    write_private_file(&file, Linux, |handle| handle.write_all(json.as_bytes())).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), text);
}

/// No baseline test: the write of `sources.json` and `state.json`, which moves a bad old file between the two steps, and the link of
/// `service.json`.
#[test]
fn a_step_between_the_temporary_file_and_the_rename_leaves_the_old_file_when_the_write_fails() {
    let dir = tempfile::tempdir().unwrap();
    let (file, temporary) = (at(&dir, "sources.json"), at(&dir, "sources.json.1.tmp"));
    fs::write(&file, "bad").unwrap();
    let failed = TemporaryFile::create(&temporary, 0o600, |_| Err(io::ErrorKind::StorageFull.into()));
    assert!(failed.is_err());
    assert_eq!(names(&dir), ["sources.json"]);
    let new = TemporaryFile::create(&temporary, 0o600, |handle| handle.write_all(b"new")).unwrap();
    // The name is in use.
    let second = TemporaryFile::create(&temporary, 0o600, |_| Ok(()));
    assert_eq!(second.err().unwrap().kind(), io::ErrorKind::AlreadyExists);
    fs::rename(&file, at(&dir, "sources.json.bad")).unwrap();
    new.rename_to(&file).unwrap();
    assert_eq!(names(&dir), ["sources.json", "sources.json.bad"]);
    assert_eq!((fs::read_to_string(&file).unwrap().as_str(), mode(&fs::metadata(&file).unwrap())), ("new", 0o600));
    // A link in place of the rename: a file that is there stays.
    let link = TemporaryFile::create(&temporary, 0o600, |handle| handle.write_all(b"link")).unwrap();
    assert!(fs::hard_link(link.path(), &file).is_err());
    fs::hard_link(link.path(), at(&dir, "service.json")).unwrap();
    drop(link);
    assert_eq!(names(&dir), ["service.json", "sources.json", "sources.json.bad"]);
}

/// No baseline test: the opens for a reader with its own limit or its own rules.
#[test]
fn a_reader_with_its_own_limit_uses_the_same_open() {
    let dir = tempfile::tempdir().unwrap();
    let file = at(&dir, "key");
    fs::write(&file, "x".repeat(256)).unwrap();
    for platform in [Linux, asb_core::platform::Platform::Windows] {
        assert_eq!(open_record(&file, platform, 256, None).map(|(_, size)| size), Some(256));
        assert!(open_record(&file, platform, 255, None).is_none());
        assert!(open_record(dir.path(), platform, 1 << 20, None).is_none());
    }
    let link = at(&dir, "link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    assert!(open_no_follow(&file, Linux).is_ok());
    let error = open_no_follow(&link, Linux).unwrap_err();
    assert_eq!(asb_core::process::error_code(&error), "ELOOP");
    // A pipe with no writer does not stop the open.
    let pipe = at(&dir, "pipe");
    crate::support::output_of(std::process::Command::new("mkfifo").arg(&pipe)).unwrap();
    assert!(open_no_follow(&pipe, Linux).is_ok());
    assert!(open_record(&pipe, Linux, 256, None).is_none());
}

/// The errors and folders are from `mkdir(folder, { recursive: true, mode: 0o700 })` of Node.js.
#[test]
fn a_private_folder_has_the_errors_of_mkdir() {
    let dir = tempfile::tempdir().unwrap();
    let path = |part: &str| format!("{}/{part}", dir.path().to_str().unwrap());
    fs::write(path("file"), "").unwrap();
    fs::create_dir(path("folder")).unwrap();
    for (target, link) in [("nowhere", "dangling"), ("loop", "loop"), ("folder", "link"), ("file", "filelink")] {
        std::os::unix::fs::symlink(target, path(link)).unwrap();
    }
    let make = |part: &str| create_private_dir(path(part)).err().map(|error| error_code(&error));
    for (part, code) in [
        ("dangling", "ENOENT"),
        ("dangling/a", "ENOTDIR"),
        ("dangling/a/b", "ENOTDIR"),
        ("loop", "ELOOP"),
        ("loop/a", "ELOOP"),
        ("file", "EEXIST"),
        ("filelink", "EEXIST"),
        ("file/a", "ENOTDIR"),
        ("file/a/b", "ENOTDIR"),
    ] {
        assert_eq!(make(part).as_deref(), Some(code), "{part}");
    }
    for part in ["folder", "link", "link/a", "new/.", "deep/a//b/", "up/../over", "dot/./x"] {
        assert_eq!(make(part), None, "{part}");
        assert!(fs::metadata(path(part)).unwrap().is_dir(), "{part}");
    }
    assert_eq!(
        names(&dir),
        ["dangling", "deep", "dot", "file", "filelink", "folder", "link", "loop", "new", "over", "up"]
    );
    for part in ["new", "deep", "deep/a", "deep/a/b", "over"] {
        assert_eq!(mode(&fs::metadata(path(part)).unwrap()) & 0o700, 0o700, "{part}");
        assert_eq!(mode(&fs::metadata(path(part)).unwrap()) & 0o077, 0, "{part}");
    }
    // The kept file in such a folder.
    write_private_json(path("other/./c.json"), &json!(1), Linux).unwrap();
    assert_eq!(names(path("other")), ["c.json"]);
}
