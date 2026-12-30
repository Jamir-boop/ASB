//! `asb_core::folder` against `readdir` of Node.js 24 for the same folders.

#![cfg(unix)]

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind::{NotADirectory, NotFound};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;

use asb_core::folder::{is_file, is_folder, read_dir_entries, read_dir_recursive, read_dir_sorted};

use crate::support::at;

/// The folder of the usage backups can be on a network disk.
#[cfg(target_os = "linux")]
#[test]
fn a_file_check_that_the_disk_interrupts_runs_again() {
    if crate::runtime_text::with_interrupts("folder::a_file_check_that_the_disk_interrupts_runs_again").is_none() {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    // Each `state-` folder has one interrupt.
    let [first, second] = ["a/state-eintr-stat", "b/state-eintr-stat"].map(|name| at(&folder, name));
    for place in [&first, &second] {
        fs::create_dir_all(format!("{place}/folder")).unwrap();
        fs::write(format!("{place}/file"), "").unwrap();
    }
    assert!(is_folder(&format!("{first}/folder")) && !is_folder(&format!("{first}/file")));
    assert!(is_file(&format!("{second}/file")) && !is_file(&format!("{second}/folder")));
    assert!(!is_folder(&format!("{first}/none")) && !is_file(&format!("{first}/none")));
}

#[cfg(target_os = "linux")]
#[test]
fn names_come_in_byte_order_with_the_type_of_the_entry_itself() {
    let folder = tempfile::tempdir().unwrap();
    for name in ["z10", "9", "é", "zz", "A", "Z", "a", "10", "a-b", "a_b", ".h", "😀", "\u{ffee}", "B"] {
        fs::write(folder.path().join(name), "").unwrap();
    }
    fs::write(folder.path().join(OsStr::from_bytes(b"b\xffc")), "").unwrap();
    fs::create_dir(folder.path().join("dir")).unwrap();
    symlink("dir", folder.path().join("link")).unwrap();
    symlink("nowhere", folder.path().join("dangling")).unwrap();
    let expected = [
        ".h",
        "10",
        "9",
        "A",
        "B",
        "Z",
        "a",
        "a-b",
        "a_b",
        "b\u{fffd}c",
        "dangling",
        "dir",
        "link",
        "z10",
        "zz",
        "é",
        "\u{ffee}",
        "😀",
    ];
    assert_eq!(read_dir_sorted(&folder).unwrap(), expected);
    let entries = read_dir_entries(&folder).unwrap();
    assert_eq!(entries.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(), expected);
    for entry in entries {
        let kind = (entry.file_type.is_file(), entry.file_type.is_dir(), entry.file_type.is_symlink());
        let expected = match entry.name.as_str() {
            "dir" => (false, true, false),
            "link" | "dangling" => (false, false, true),
            _ => (true, false, false),
        };
        assert_eq!(kind, expected, "{}", entry.name);
    }
    for (path, kind) in [(at(&folder, "none"), NotFound), (at(&folder, "A"), NotADirectory), (String::new(), NotFound)]
    {
        assert_eq!(read_dir_sorted(&path).unwrap_err().kind(), kind);
        assert_eq!(read_dir_entries(&path).unwrap_err().kind(), kind);
        assert_eq!(read_dir_recursive(&path).unwrap_err().kind(), kind);
    }
}
