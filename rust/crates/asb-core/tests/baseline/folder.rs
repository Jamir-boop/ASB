//! `asb_core::folder` against `readdir` of Node.js 24 for the same folders.

#![cfg(unix)]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;

use asb_core::folder::{is_file, is_folder, read_dir_entries, read_dir_recursive, read_dir_sorted};
use asb_core::process::error_code;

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
    for (path, code) in [(at(&folder, "none"), "ENOENT"), (at(&folder, "A"), "ENOTDIR"), (String::new(), "ENOENT")] {
        assert_eq!(error_code(&read_dir_sorted(&path).unwrap_err()), code);
        assert_eq!(error_code(&read_dir_entries(&path).unwrap_err()), code);
        assert_eq!(error_code(&read_dir_recursive(&path).unwrap_err()), code);
    }
}

#[test]
fn the_recursive_form_has_the_order_of_fs_promises() {
    let folder = tempfile::tempdir().unwrap();
    for file in
        ["b/z/1", "b/a/2", "b/a/deep/3", "b/m", "a/x/4", "a/y", "a.txt", "a-b/5", "c/6", "b/a/deep/more/7", "empty/x"]
    {
        let file = folder.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "").unwrap();
    }
    fs::remove_file(folder.path().join("empty/x")).unwrap();
    symlink("b", folder.path().join("link")).unwrap();
    symlink("nowhere", folder.path().join("dangling")).unwrap();
    symlink("../c", folder.path().join("a/up")).unwrap();
    let expected = [
        "a",
        "a-b",
        "a.txt",
        "b",
        "c",
        "dangling",
        "empty",
        "link",
        "link/a",
        "link/m",
        "link/z",
        "link/z/1",
        "link/a/2",
        "link/a/deep",
        "link/a/deep/3",
        "link/a/deep/more",
        "link/a/deep/more/7",
        "c/6",
        "b/a",
        "b/m",
        "b/z",
        "b/z/1",
        "b/a/2",
        "b/a/deep",
        "b/a/deep/3",
        "b/a/deep/more",
        "b/a/deep/more/7",
        "a-b/5",
        "a/up",
        "a/x",
        "a/y",
        "a/x/4",
        "a/up/6",
    ];
    assert_eq!(read_dir_recursive(folder.path().to_str().unwrap()).unwrap(), expected);
}
