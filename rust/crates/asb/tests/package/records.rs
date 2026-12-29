//! The install record and the files that it names.

use std::os::unix::fs::symlink;

use asb_core::safe_file::{contents, replace, safe_parents};

use super::*;

const NAME: &str = "extras/.synthetic-managed.txt";
const TEXT: &str = "Synthetic managed file.\n";

fn seed_managed(home: &Home) -> String {
    let mut record = home.record();
    record["releases"][VERSION][NAME] = json!(sha256_hex(TEXT.as_bytes()));
    let file = format!("{}/{NAME}", home.release());
    write(&file, TEXT);
    write(home.record_file(), record.to_string());
    file
}

#[test]
fn the_shared_file_helpers_give_the_same_neutral_messages_to_the_install_the_user_service_and_asb_bridge() {
    let temporary = tempfile::tempdir().unwrap();
    let (folder, file) = (text(temporary.path()), text(temporary.path().join("file")));
    assert_eq!(contents(&file).unwrap(), None);
    let error = contents(&folder).unwrap_err().to_string();
    assert_eq!(error, format!("ASB will not use a linked or non-file path: {folder}"));
    write(&file, "old");
    let error = safe_parents(&format!("{file}/inner")).unwrap_err().to_string();
    assert_eq!(error, format!("ASB will not write through a linked or non-directory path: {file}"));
    let error = replace(&file, b"new", Some(b"other"), 0o644).unwrap_err().to_string();
    assert_eq!(error, format!("ASB did not change a file that changed during this command: {file}"));
    replace(&file, b"new", Some(b"old"), 0o644).unwrap();
    assert_eq!(fs::read_to_string(file).unwrap(), "new");
}

#[test]
fn safe_unknown_install_record_files_stay_managed_and_edited_linked_or_unlisted_files_stay_protected() {
    let home = Home::with_board();
    home.install();
    let managed = seed_managed(&home);
    home.install();
    assert!(!is_there(&managed));
    seed_managed(&home);
    write(&managed, "User edit.\n");
    let edited = format!("ASB will not replace an edited release file: {NAME}");
    assert_eq!(home.install_error(), edited);
    assert_eq!(home.uninstall().kept, [home.release()]);
    assert_eq!(fs::read_to_string(&managed).unwrap(), "User edit.\n");
    write(&managed, TEXT);
    let unlisted = home.release() + "/user-file.txt";
    write(&unlisted, "User file.\n");
    let others = format!("ASB will not replace a release that contains other files: {}", home.release());
    assert_eq!(home.install_error(), others);
    assert_eq!(home.uninstall().kept, [home.release()]);
    fs::remove_file(unlisted).unwrap();
    write(home.path("outside.txt"), "Outside file.\n");
    fs::remove_file(&managed).unwrap();
    symlink(home.path("outside.txt"), &managed).unwrap();
    assert_eq!(home.install_error(), format!("ASB will not use a linked or non-file path: {managed}"));
    assert_eq!(home.uninstall().kept, [home.release()]);
    fs::remove_file(&managed).unwrap();
    write(&managed, TEXT);
    assert!(home.uninstall().kept.is_empty());
    assert!(!is_there(home.data("asb")));
    assert_eq!(fs::read_to_string(home.path("outside.txt")).unwrap(), "Outside file.\n");
}

#[test]
fn install_records_reject_traversal_ambiguous_separators_controls_versions_and_malformed_hashes_before_removal() {
    let home = Home::new();
    write(home.path("outside.txt"), "Outside file.\n");
    let hash = "a".repeat(64);
    let release = |version: &str, name: &str, hash: Value| json!({ "appId": APP_ID, "schema": 1, "version": "1.3.0", "releases": { version: { name: hash } }, "files": {} });
    let names = [
        "",
        ".",
        "..",
        "../outside.txt",
        "src/../outside.txt",
        "/outside.txt",
        "./file",
        "src/./file",
        "src//file",
        "src/",
        "src\\file",
        "C:/file",
        "C:file",
        "src/\0file",
        "src/\nfile",
        "src/%2e%2e/file",
    ];
    let mut invalid: Vec<_> = names.iter().map(|name| release("1.3.0", name, json!(hash))).collect();
    for hash in [json!("invalid"), json!("A".repeat(64)), json!([hash]), json!(null), json!("a".repeat(65))] {
        invalid.push(release("1.3.0", "file", hash));
    }
    invalid.push(release("../outside", "file", json!(hash)));
    let mut change = |key: &str, value: Value| {
        let mut record = release("1.3.0", "file", json!(hash));
        record[key] = value;
        invalid.push(record);
    };
    change("releases", json!({ "1.3.0": null }));
    change("files", json!({ "panel/../outside": hash }));
    for (key, value) in [
        ("version", json!("../outside")),
        ("version", json!(null)),
        ("schema", json!("1")),
        ("schema", json!(2)),
        ("appId", json!("other")),
        ("releases", json!([])),
        ("releases", json!(null)),
        ("files", json!([])),
        ("files", json!("text")),
    ] {
        change(key, value);
    }
    invalid.extend([json!(null), json!([]), json!(7)]);
    for record in invalid {
        let bytes = format!("{record}\n");
        write(home.record_file(), &bytes);
        for error in [home.try_uninstall().unwrap_err(), home.try_install().unwrap_err()] {
            assert!(
                error.to_string().ends_with(&format!("install record: {}", home.record_file())),
                "{error} {record}"
            );
        }
        assert_eq!(fs::read_to_string(home.record_file()).unwrap(), bytes);
        assert_eq!(names_of(&home), ["install.json"]);
    }
    write(home.record_file(), "{\"no\": JSON}");
    let error = home.install_error();
    assert_eq!(error, "Unexpected token 'J', \"{\"no\": JSON}\" is not valid JSON");
    assert_eq!(fs::read_to_string(home.path("outside.txt")).unwrap(), "Outside file.\n");
}

fn names_of(home: &Home) -> Vec<String> {
    names(home.data("asb"))
}

#[test]
fn a_release_folder_that_asb_does_not_own_stays() {
    let home = Home::new();
    fs::create_dir_all(home.release()).unwrap();
    assert_eq!(home.install_error(), format!("ASB does not own this release directory: {}", home.release()));
    fs::remove_dir(home.release()).unwrap();
    home.install();
    fs::remove_dir_all(home.release()).unwrap();
    write(home.release(), "User file.\n");
    let launcher = fs::read(home.launcher()).unwrap();
    let error = format!("ASB will not write through a linked or non-directory path: {}", home.release());
    assert_eq!(home.install_error(), error);
    assert_eq!(home.try_uninstall().unwrap_err().to_string(), error);
    assert_eq!(fs::read(home.launcher()).unwrap(), launcher);
    // A release that is gone comes back.
    fs::remove_file(home.release()).unwrap();
    home.install();
    assert_eq!(tree(home.release()).len(), release_files(SYSTEM).len());
}
