use std::cell::RefCell;
use std::fs;

use asb_board::logic::backup::{
    BackupStatus, backup_error_text, backup_made_text, backup_next_text, backup_refresh_delay, backup_settings_body,
    backup_size, backup_when, count_text, export_usage_file, import_usage_file, usage_export_name,
};
use asb_board::logic::py;
use asb_core::js;
use serde_json::{Value, json};

fn status(changes: Value) -> Value {
    let mut status = json!({
        "enabled": true,
        "time": "03:00",
        "keep": 5,
        "folder": "",
        "path": "/example/home/.config/asb/usage/backups",
        "defaultPath": "/example/home/.config/asb/usage/backups",
        "nextAtMs": 1_793_260_800_000_i64,
        "running": false,
        "files": [{
            "name": "asb-usage-atlas-5eed0c0d-2026-10-27.json",
            "date": "2026-10-27",
            "bytes": 1_234_567,
            "modifiedAtMs": 1_793_174_400_000_i64
        }],
        "lastError": null
    });
    status.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    status
}

fn local_ms(day: i64, hour: i64, minute: i64) -> f64 {
    js::local_ms(2026, 9, day, hour, minute, 0, 0) as f64
}

#[test]
fn backup_refresh_runs_after_midnight_and_after_the_next_backup() {
    let delay =
        |next: f64, now: f64, expected: f64| assert_eq!(backup_refresh_delay(next, now).unwrap() as f64, expected);
    let (evening, next) = (local_ms(27, 23, 50), local_ms(28, 3, 0));
    let after_midnight = local_ms(28, 0, 0) + 1000.0;
    delay(next, evening, after_midnight - evening);
    delay(next, after_midnight, next + 5000.0 - after_midnight);
    // A due backup still reads the status 5 s after its time, at least 1 s from now.
    delay(next, next - 1000.0, 6000.0);
    delay(next, next + 4500.0, 1000.0);
    // A late backup (no file today after its time) is read again every 60 s, and at midnight at the latest.
    delay(next, next + 5000.0, 60_000.0);
    delay(next, local_ms(28, 12, 0), 60_000.0);
    let late_evening = local_ms(28, 23, 59) + 30_000.0;
    delay(next, late_evening, local_ms(29, 0, 0) + 1000.0 - late_evening);
}

#[test]
fn backup_status_valid_takes_only_the_exact_shape() {
    let file = status(json!({}))["files"][0].clone();
    let made = json!({ "name": "asb-usage-atlas-5eed0c0d-2026-10-27.json", "path": "/example/b/x.json", "machines": 3, "hours": 3071 });
    let with = |object: &Value, key: &str, value: Value| {
        let mut object = object.clone();
        object[key] = value;
        object
    };
    for changes in [
        json!({}),
        json!({ "nextAtMs": null, "files": [] }),
        json!({ "lastError": { "atMs": 1, "message": "Disk full." } }),
        json!({ "made": made }),
        json!({ "keep": 1, "time": "23:59" }),
        json!({ "keep": 30, "time": "00:00" }),
    ] {
        assert!(BackupStatus::read(&status(changes.clone())).is_some(), "{changes}");
    }
    for changes in [
        json!({ "extra": 1 }),
        json!({ "enabled": 1 }),
        json!({ "running": null }),
        json!({ "time": "3:00" }),
        json!({ "time": "24:00" }),
        json!({ "time": "12:60" }),
        json!({ "keep": 0 }),
        json!({ "keep": 31 }),
        json!({ "keep": true }),
        json!({ "keep": 5.0 }),
        json!({ "folder": null }),
        json!({ "path": 1 }),
        json!({ "defaultPath": null }),
        json!({ "nextAtMs": "1" }),
        json!({ "nextAtMs": true }),
        json!({ "files": {} }),
        json!({ "files": [with(&file, "bytes", json!("1"))] }),
        json!({ "files": [with(&file, "extra", json!(1))] }),
        json!({ "files": [["x"]] }),
        json!({ "lastError": "failed" }),
        json!({ "lastError": { "atMs": 1 } }),
        json!({ "lastError": { "atMs": true, "message": "x" } }),
        json!({ "made": with(&made, "hours", json!(null)) }),
        json!({ "made": with(&made, "extra", json!(1)) }),
        json!({ "made": null }),
    ] {
        assert_eq!(BackupStatus::read(&status(changes.clone())), None, "{changes}");
    }
    let mut short = status(json!({}));
    short.as_object_mut().unwrap().remove("running");
    for value in [json!(null), json!([]), json!({}), short] {
        assert_eq!(BackupStatus::read(&value), None);
    }
}

#[test]
fn backup_texts_sizes_counts_and_bodies() {
    let now = local_ms(27, 12, 0);
    let when = |ms| backup_when(ms, now).unwrap();
    assert_eq!(when(local_ms(27, 3, 0)), "Today at 03:00");
    assert_eq!(when(local_ms(26, 23, 59)), "Yesterday at 23:59");
    assert_eq!(when(local_ms(25, 3, 0)), "2026-10-25 03:00");
    let sizes = [512, 1023, 980 * 1024 + 300, 1_234_567].map(backup_size);
    assert_eq!(sizes, ["512 bytes", "1023 bytes", "980 KB", "1.2 MB"]);
    // The size of a sparse file of 2^63 - 1 bytes, as Node.js writes it
    assert_eq!(backup_size(9_223_372_036_854_776_000), "8796093022208.0 MB");
    let read = |changes| BackupStatus::read(&status(changes)).unwrap();
    let next = |changes| backup_next_text(&read(changes), now).unwrap();
    let at = |ms: f64| next(json!({ "nextAtMs": ms as i64 }));
    assert_eq!(next(json!({ "enabled": false, "nextAtMs": null })), "Daily backup is off.");
    assert_eq!(next(json!({ "running": true })), "A backup is running…");
    assert_eq!(at(now), "Next backup: in a few minutes.");
    assert_eq!(at(now - 60_000.0), "Next backup: in a few minutes.");
    assert_eq!(at(local_ms(27, 15, 0)), "Next backup: today at 15:00.");
    assert_eq!(at(local_ms(28, 3, 0)), "Next backup: tomorrow at 03:00.");
    assert_eq!(at(local_ms(29, 3, 0)), "Next backup: 2026-10-29 03:00.");
    assert_eq!(backup_error_text(&read(json!({}))), "");
    let failed = read(json!({ "lastError": { "atMs": 1, "message": "Disk full." } }));
    assert_eq!(backup_error_text(&failed), "Last backup failed: Disk full.");
    let counts = [count_text(1, "machine"), count_text(2, "machine"), count_text(3071, "hour")];
    assert_eq!(counts, ["1 machine", "2 machines", "3,071 hours"]);
    let made = "Saved the usage of 3 machines (3,071 hours) to asb-usage-2026-10-27.json.";
    assert_eq!(backup_made_text(3, 3071, "asb-usage-2026-10-27.json"), made);
    assert_eq!(backup_made_text(1, 1, "a.json"), "Saved the usage of 1 machine (1 hour) to a.json.");
    let body = backup_settings_body(true, 4, 30, 3, "");
    assert_eq!(py::json_dumps(&body), r#"{"enabled": true, "time": "04:30", "keep": 3, "folder": ""}"#);
    let body = backup_settings_body(false, 0, 5, 30, "/x");
    assert_eq!(py::json_dumps(&body), r#"{"enabled": false, "time": "00:05", "keep": 30, "folder": "/x"}"#);
    assert_eq!(usage_export_name(local_ms(27, 0, 30)), "asb-usage-2026-10-27.json");
}

fn names(folder: &tempfile::TempDir) -> Vec<String> {
    asb_core::folder::read_dir_sorted(folder.path()).unwrap()
}

#[test]
fn export_usage_file_writes_through_a_private_temporary_file() {
    let source = r#"{"format":"asb-usage-export","version":1,"exportedAtMs":1.0,"machines":[{"machineId":"a","name":"caf\u00e9 \ud83d","records":[[1],[2],[3]]},{"machineId":"b","name":"homeLP","records":[[4]]}]}"#;
    let document = py::json_loads_lossless(source).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let target = folder.path().join("asb-usage-2026-10-27.json");
    let route = RefCell::new(String::new());
    let request = |path: &str| {
        path.clone_into(&mut route.borrow_mut());
        Ok(document.clone())
    };
    fs::write(&target, "old").unwrap();
    let text = "Saved the usage of 2 machines (4 hours) to asb-usage-2026-10-27.json.";
    assert_eq!(export_usage_file(request, &target).unwrap(), text);
    assert_eq!(*route.borrow(), "/api/usage/export");
    assert_eq!(fs::read_to_string(&target).unwrap(), source);
    #[cfg(unix)]
    assert_eq!(asb_core::safe_file::mode(&fs::metadata(&target).unwrap()) & 0o777, 0o600);
    assert_eq!(names(&folder), ["asb-usage-2026-10-27.json"]);
    // A folder in the place of the file: the replace fails, and the temporary file goes.
    let blocked = folder.path().join("blocked.json");
    fs::create_dir(&blocked).unwrap();
    let error = export_usage_file(request, &blocked).unwrap_err();
    assert!(error.starts_with("Cannot save blocked.json: ") && error.ends_with('.'), "{error}");
    assert!(!error.contains("os error") && !error.ends_with(".."), "{error}");
    let missing = folder.path().join("missing").join("x.json");
    assert_eq!(export_usage_file(request, &missing).unwrap_err(), "Cannot save x.json: No such file or directory.");
    #[cfg(unix)]
    assert_eq!(
        export_usage_file(request, &folder.path().join("asb-usage-2026-10-27.json/")).unwrap_err(),
        "Cannot save : Not a directory."
    );
    // An error that the system does not name
    let bad_name = folder.path().join("x\0.json");
    assert_eq!(export_usage_file(request, &bad_name).unwrap_err(), "Cannot save x\0.json: an error.");
    let mut other_format = document.clone();
    other_format["format"] = json!("other");
    for value in [
        other_format,
        json!({ "format": "asb-usage-export", "machines": {} }),
        json!({ "format": "asb-usage-export", "machines": [{ "records": {} }] }),
        json!({ "format": "asb-usage-export", "machines": [5] }),
        json!({ "machines": [] }),
        json!(null),
        json!([]),
        json!("not an object"),
    ] {
        let error = export_usage_file(|_| Ok(value.clone()), &folder.path().join("y.json")).unwrap_err();
        assert_eq!(error, "This ASB engine gave an invalid usage export.", "{value}");
    }
    let error = "This ASB engine has no usage backups.";
    assert_eq!(export_usage_file(|_| Err(error.into()), &folder.path().join("y.json")).unwrap_err(), error);
    assert_eq!(names(&folder), ["asb-usage-2026-10-27.json", "blocked.json"]);
}

#[test]
fn import_usage_file_checks_the_file_and_posts_the_document() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("usage.json");
    let document = r#"{"format": "asb-usage-export", "version": 1.0, "name": "\ud83d", "big": 123456789012345678901234567890, "machines": []}"#;
    let result = json!({ "machines": [
        { "machineId": "a", "name": "homeLP", "hours": 1497 },
        { "machineId": "b", "name": "workLP", "hours": 62 }
    ] });
    let utf16: Vec<u8> = document.encode_utf16().flat_map(u16::to_le_bytes).collect();
    for bytes in [document.as_bytes().to_vec(), [b"\xef\xbb\xbf", document.as_bytes()].concat(), utf16] {
        fs::write(&path, bytes).unwrap();
        let request = |route: &str, body: Vec<u8>| {
            assert_eq!((route, String::from_utf8(body).unwrap().as_str()), ("/api/usage/import", document));
            Ok(result.clone())
        };
        let text = "Imported the usage of 2 machines: homeLP (1,497 hours), workLP (62 hours).";
        assert_eq!(import_usage_file(request, &path).unwrap(), text);
    }
    let one = json!({ "machines": [{ "machineId": "a", "name": "atlas", "hours": 1 }] });
    assert_eq!(import_usage_file(|_, _| Ok(one), &path).unwrap(), "Imported the usage of 1 machine: atlas (1 hour).");
    let many =
        py::json_loads(r#"{"machines": [{"machineId": "a", "name": "b", "hours": 123456789012345678901}]}"#).unwrap();
    let text = "Imported the usage of 1 machine: b (123,456,789,012,345,678,901 hours).";
    assert_eq!(import_usage_file(|_, _| Ok(many), &path).unwrap(), text);
    let none = json!({ "machines": [] });
    assert_eq!(import_usage_file(|_, _| Ok(none), &path).unwrap(), "Imported the usage of 0 machines.");
    for reply in [
        json!(null),
        json!([]),
        json!({}),
        json!({ "machines": {} }),
        json!({ "machines": [{ "name": "x" }] }),
        json!({ "machines": [{ "name": 1, "hours": 1 }] }),
        json!({ "machines": [{ "machineId": 1, "name": "atlas", "hours": 1 }] }),
        json!({ "machines": [{ "machineId": "a", "name": "atlas", "hours": true }] }),
    ] {
        let error = import_usage_file(|_, _| Ok(reply.clone()), &path).unwrap_err();
        assert_eq!(error, "The usage import response is not valid.", "{reply}");
    }
    const NOT_AN_EXPORT: &str = "This file is not an ASB usage export.";
    assert_eq!(import_usage_file(|_, _| Err(NOT_AN_EXPORT.into()), &path).unwrap_err(), NOT_AN_EXPORT);
    fs::File::create(folder.path().join("large.json")).unwrap().set_len(64 * 1024 * 1024 + 1).unwrap();
    fs::create_dir(folder.path().join("sub")).unwrap();
    // JSON numbers that `serde_json` cannot hold
    for number in
        ["NaN", "Infinity", "-Infinity", "1e400", "123456789012345678901234567890", "-99999999999999999999", " 1e400\n"]
    {
        fs::write(folder.path().join("number.json"), number).unwrap();
        let request = |_: &str, _| panic!("{number}: no request goes out.");
        assert_eq!(
            import_usage_file(request, &folder.path().join("number.json")).unwrap_err(),
            NOT_AN_EXPORT,
            "{number}"
        );
    }
    let files: [(&str, &[u8]); 4] = [
        ("text.json", b"not json"),
        ("list.json", b"[1, 2]"),
        ("bytes.json", b"\xff\xfe"),
        ("deep.json", &[b'['; 200_000]),
    ];
    for (name, content) in files {
        fs::write(folder.path().join(name), content).unwrap();
    }
    for (name, text) in [
        ("large.json", "The file is too large for an ASB usage export."),
        ("missing.json", "Cannot read missing.json."),
        ("sub", "Cannot read sub."),
        ("text.json", NOT_AN_EXPORT),
        ("list.json", NOT_AN_EXPORT),
        ("bytes.json", NOT_AN_EXPORT),
        ("deep.json", NOT_AN_EXPORT),
    ] {
        let request = |_: &str, _| panic!("{name}: no request goes out.");
        assert_eq!(import_usage_file(request, &folder.path().join(name)).unwrap_err(), text);
    }
}
