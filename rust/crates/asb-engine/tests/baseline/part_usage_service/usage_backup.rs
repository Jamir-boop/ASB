//! `test/usage-backup.test.mjs`. Dates and times are in UTC, except in the test of the daylight-saving changes.

use std::fs;

use asb_core::usage::ledger::ExportDocument;
use asb_engine::HttpError;
use asb_engine::usage::{
    BACKUP_CHECK_MS, BACKUP_FIRST_MS, BackupOptions, LEDGER_FIRST_MS, LocalFuture, UsageBackup, usage_backup_path,
};
use tokio::sync::Notify;

use super::*;

const MINUTE: i64 = 60_000;
const ID: &str = "5eed0c0d00000000";
const TODAY: &str = "2026-10-27";
/// 2026-10-27T00:00:00Z
const MIDNIGHT: i64 = 1_793_059_200_000;
const LOAD_ERROR: &str = "ASB cannot read its usage backup settings. It uses the defaults.";

fn at(hours: i64, minutes: i64) -> i64 {
    MIDNIGHT + hours * HOUR + minutes * MINUTE
}

fn date(days_ago: i64) -> String {
    iso(MIDNIGHT - days_ago * DAY)[..10].to_owned()
}

fn file_name(date: &str, name: &str, id8: &str) -> String {
    format!("asb-usage-{name}-{id8}-{date}.json")
}

fn today() -> String {
    file_name(TODAY, "atlas", &ID[..8])
}

fn document_at(exported_at_ms: i64) -> Value {
    export_file(
        exported_at_ms,
        json!([
            { "machineId": ID, "name": "atlas", "records": [
                [js::date_parse("2026-10-01"), "codex", "gpt-test-1", 1, 2, 3, 4],
                [js::date_parse("2026-10-01T01:00:00Z"), "claude", "claude-test-5", 1, 0, 0, 1],
            ] },
            { "machineId": MEMBER, "name": "homeLP", "records": [[js::date_parse("2026-10-02"), "codex", "gpt-test-1", 5, 0, 0, 1]] },
        ]),
    )
}

fn settings(is_enabled: bool, time: &str, keep: i64, folder: &str) -> Value {
    json!({ "enabled": is_enabled, "time": time, "keep": keep, "folder": folder })
}

type Next = Rc<dyn Fn() -> LocalFuture<Result<ExportDocument, HttpError>>>;

struct Setup {
    bench: Bench,
    calls: Rc<Cell<usize>>,
    /// The next exports in place of `document_at`.
    next: Rc<RefCell<Option<Next>>>,
}

impl Setup {
    fn new() -> Self {
        Self::with(Bench::new())
    }

    fn with(bench: Bench) -> Self {
        bench.set_clock(at(12, 0));
        Self { bench, calls: Rc::default(), next: Rc::default() }
    }

    fn options(&self) -> BackupOptions {
        let (calls, next, clock) = (Rc::clone(&self.calls), Rc::clone(&self.next), Arc::clone(&self.bench.clock));
        let export_all: Next = Rc::new(move || {
            calls.set(calls.get() + 1);
            if let Some(next) = &*next.borrow() {
                return next();
            }
            let now_ms = clock.load(Ordering::Relaxed);
            Box::pin(async move { Ok(ExportDocument::read(&document_at(now_ms), f64::INFINITY).unwrap()) })
        });
        let clock = Arc::clone(&self.bench.clock);
        let logs = Rc::clone(&self.bench.logs);
        BackupOptions {
            now: Arc::new(move || clock.load(Ordering::Relaxed)),
            time_zone: Some(TimeZone::UTC),
            log: Rc::new(move |line| logs.borrow_mut().push(line.to_owned())),
            ..BackupOptions::new(self.settings_file(), Platform::CURRENT, Rc::new(String::new), export_all)
        }
    }

    fn make(&self) -> UsageBackup {
        UsageBackup::new(self.options())
    }

    fn settings_file(&self) -> String {
        self.bench.path("config/asb/usage/usage-backup.json")
    }

    fn default_folder(&self) -> String {
        self.bench.path("config/asb/usage/backups")
    }

    /// A file of the default folder.
    fn file(&self, name: &str) -> String {
        self.bench.path(&format!("config/asb/usage/backups/{name}"))
    }

    fn names(&self) -> Vec<String> {
        read_dir_sorted(self.default_folder()).unwrap()
    }

    /// The next exports wait for the notice.
    fn hold_exports(&self) -> Rc<Notify> {
        let go = Rc::new(Notify::new());
        let (wait, now_ms) = (Rc::clone(&go), self.bench.now());
        *self.next.borrow_mut() = Some(Rc::new(move || {
            let wait = Rc::clone(&wait);
            Box::pin(async move {
                wait.notified().await;
                Ok(ExportDocument::read(&document_at(now_ms), f64::INFINITY).unwrap())
            })
        }));
        go
    }
}

#[test]
fn usage_backup_path_and_the_default_folder_on_linux_and_windows() {
    let env = |name: &str, value: &str| [(name.to_owned(), value.to_owned())].into_iter().collect::<Env>();
    let linux = usage_backup_path(&env("XDG_CONFIG_HOME", "/config"), Platform::Linux, "/home/user");
    assert_eq!(linux, "/config/asb/usage/usage-backup.json");
    let roaming = r"C:\Users\u\AppData\Roaming";
    let windows = usage_backup_path(&env("APPDATA", roaming), Platform::Windows, r"C:\Users\u");
    assert_eq!(windows, format!(r"{roaming}\asb\usage\usage-backup.json"));
    run(async {
        let setup = Setup::new();
        assert_eq!(setup.make().status().await["defaultPath"], setup.default_folder());
        let options = BackupOptions { settings_file: windows, platform: Platform::Windows, ..setup.options() };
        let status = UsageBackup::new(options).status().await;
        let folder = format!(r"{roaming}\asb\usage\backups");
        assert_eq!(
            (&status["path"], &status["defaultPath"], &status["files"]),
            (&json!(folder), &json!(folder), &json!([]))
        );
    });
}

#[test]
fn settings_defaults_without_a_file_an_invalid_file_gives_the_defaults_logs_once_and_stays_as_it_was() {
    run(async {
        let setup = Setup::new();
        let folder = setup.default_folder();
        let defaults = json!({
            "enabled": true, "time": "03:00", "keep": 5, "folder": "", "path": folder, "defaultPath": folder,
            "nextAtMs": at(3, 0), "running": false, "files": [], "lastError": null,
        });
        assert_eq!(js::stringify(&setup.make().status().await), js::stringify(&defaults));
        assert_eq!(setup.bench.take_logs(), [""; 0]);
        assert!(!fs::exists(setup.settings_file()).unwrap());
        let with = |name: &str, value: Value| {
            let mut file = json!({ "version": 1, "enabled": true, "time": "03:00", "keep": 5, "folder": "" });
            file[name] = value;
            js::stringify(&file)
        };
        let bad = [
            "{".to_owned(),
            "[]".to_owned(),
            with("time", json!("3:00")),
            with("version", json!(2)),
            with("extra", json!(1)),
            with("folder", json!("relative")),
            js::stringify(&settings(true, "03:00", 5, "")),
        ];
        for raw in bad {
            write_private(&setup.settings_file(), raw.as_bytes());
            let backup = setup.make();
            assert_eq!(backup.status().await["time"], "03:00", "{raw}");
            backup.status().await;
            assert_eq!(setup.bench.take_logs(), [LOAD_ERROR], "{raw}");
            assert_eq!(fs::read_to_string(setup.settings_file()).unwrap(), raw);
        }
    });
}

#[test]
fn save_settings_checks_every_value_and_writes_the_exact_private_file() {
    run(async {
        let setup = Setup::new();
        let backup = setup.make();
        let file = setup.bench.path("file.txt");
        fs::write(&file, "x").unwrap();
        let good = settings(false, "02:30", 3, "");
        let with = |name: &str, value: Value| {
            let mut body = good.clone();
            body[name] = value;
            body
        };
        let invalid = [
            with("extra", json!(1)),
            json!({ "enabled": false, "time": "02:30", "keep": 3 }),
            with("time", json!("3:00")),
            with("time", json!("24:00")),
            with("time", json!("02:60")),
            with("time", json!("02:30\n")),
            with("keep", json!(0)),
            with("keep", json!(31)),
            with("keep", json!(2.5)),
            with("enabled", json!("yes")),
            Value::Null,
            with("folder", json!("/a\nb")),
            with("folder", json!("/a\u{7f}b")),
            with("folder", json!(format!("/{}", "\u{1f600}".repeat(512)))),
        ];
        let others = [
            (with("folder", json!("relative/path")), "Use a full folder path."),
            (with("folder", json!(setup.bench.path("missing"))), "This folder does not exist."),
            (with("folder", json!(file)), "This folder does not exist."),
        ];
        let invalid = invalid.into_iter().map(|body| (body, "Invalid backup settings."));
        for (body, message) in invalid.chain(others) {
            assert_eq!(backup.save_settings(&body).await, Err(HttpError::new(400, message)), "{body}");
        }
        assert!(!fs::exists(setup.settings_file()).unwrap());
        let status = backup.save_settings(&good).await.unwrap();
        let saved = ["enabled", "time", "keep", "folder", "nextAtMs"].map(|name| status[name].clone());
        assert_eq!(saved, [json!(false), json!("02:30"), json!(3), json!(""), Value::Null]);
        let text = r#"{"version":1,"enabled":false,"time":"02:30","keep":3,"folder":""}"#;
        assert_eq!(fs::read_to_string(setup.settings_file()).unwrap(), text);
        #[cfg(unix)]
        assert_eq!(mode(&setup.settings_file()), 0o600);
        // A custom folder is normalized, and a new instance reads the file.
        let (root, sep) = (setup.bench.root.path().to_str().unwrap(), std::path::MAIN_SEPARATOR);
        let status = backup.save_settings(&with("folder", json!(format!("{root}{sep}.{sep}")))).await.unwrap();
        assert_eq!(status["folder"], format!("{root}{sep}"));
        assert_eq!(setup.make().status().await["folder"], status["folder"]);
    });
}

#[test]
fn the_due_rule_the_time_a_file_of_today_under_any_name_of_this_machine_the_switch_and_folders_do_not_count() {
    run(async {
        let setup = Setup::new();
        let backup = setup.make();
        setup.bench.set_clock(at(3, 0) - 1);
        backup.check().await;
        assert_eq!(setup.calls.get(), 0);
        setup.bench.set_clock(at(3, 0));
        backup.check().await;
        assert_eq!(setup.calls.get(), 1);
        assert_eq!(setup.names(), [today()]);
        backup.check().await;
        assert_eq!(setup.calls.get(), 1);
        // A renamed machine: the old file of today still counts.
        let old = file_name(TODAY, "oldname", &ID[..8]);
        fs::rename(setup.file(&today()), setup.file(&old)).unwrap();
        backup.check().await;
        assert_eq!(setup.calls.get(), 1);
        // A folder with today's name is not a backup.
        fs::remove_file(setup.file(&old)).unwrap();
        fs::create_dir(setup.file(&file_name(TODAY, "folder", &ID[..8]))).unwrap();
        setup.bench.set_clock(at(23, 59));
        backup.check().await;
        assert_eq!(setup.calls.get(), 2);
        // Off: no backup.
        let off = setup.make();
        off.save_settings(&settings(false, "03:00", 5, "")).await.unwrap();
        setup.bench.set_clock(at(28, 0));
        off.check().await;
        assert_eq!(setup.calls.get(), 2);
    });
}

#[test]
fn the_timers_the_first_check_the_next_checks_the_exact_backup_time_a_save_and_stop() {
    const { assert!(BACKUP_FIRST_MS >= LEDGER_FIRST_MS + 5 * MINUTE) };
    run(async {
        let setup = Setup::new();
        let calls = || setup.calls.get();
        // The backup is due from the start, but the first check comes later.
        let backup = setup.make();
        backup.start().await;
        backup.start().await;
        setup.bench.pass(BACKUP_FIRST_MS - 100).await;
        assert_eq!(calls(), 0);
        setup.bench.pass(100).await;
        assert_eq!(calls(), 1);
        fs::remove_file(setup.file(&today())).unwrap();
        setup.bench.pass(BACKUP_CHECK_MS - 100).await;
        assert_eq!(calls(), 1);
        setup.bench.pass(100).await;
        assert_eq!(calls(), 2);
        // The next day: 5 minutes before the backup time, the next check is at that time.
        setup.bench.set_clock(at(24 + 2, 55));
        backup.check().await;
        assert_eq!(calls(), 2);
        setup.bench.pass(5 * MINUTE).await;
        assert_eq!(calls(), 3);
        // A save reschedules with the same rule.
        setup.bench.set_clock(at(48 + 2, 55));
        backup.save_settings(&settings(true, "02:57", 5, "")).await.unwrap();
        setup.bench.pass(2 * MINUTE - 100).await;
        assert_eq!(calls(), 3);
        setup.bench.pass(100).await;
        assert_eq!(calls(), 4);
        backup.stop().await;
        setup.bench.set_clock(at(72 + 12, 0));
        setup.bench.pass(3 * BACKUP_CHECK_MS).await;
        backup.check().await;
        backup.save_settings(&settings(true, "03:00", 5, "")).await.unwrap();
        // Before `start`, a save schedules nothing.
        setup.make().save_settings(&settings(true, "03:00", 5, "")).await.unwrap();
        setup.bench.pass(3 * BACKUP_CHECK_MS).await;
        assert_eq!(calls(), 4);
    });
}

#[test]
fn the_file_name_the_content_the_modes_and_a_custom_folder_that_is_never_made_or_changed() {
    run(async {
        let setup = Setup::new();
        let backup = setup.make();
        let reply = backup.run_now().await.unwrap();
        let file = setup.file(&today());
        assert_eq!(reply["made"], json!({ "name": today(), "path": file, "machines": 2, "hours": 3 }));
        assert_eq!(reply.as_object().unwrap().keys().next_back().unwrap(), "made");
        let text = js::stringify(&document_at(setup.bench.now()));
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        assert_eq!(rows(&reply["files"], &["name", "date", "bytes"]), json!([[today(), TODAY, text.len()]]));
        #[cfg(unix)]
        assert_eq!((mode(&file), mode(&setup.default_folder())), (0o600, 0o700));
        let custom = setup.bench.path("custom");
        fs::create_dir(&custom).unwrap();
        #[cfg(unix)]
        asb_core::safe_file::set_mode(&custom, 0o755).unwrap();
        backup.save_settings(&settings(true, "03:00", 5, &custom)).await.unwrap();
        let made = backup.run_now().await.unwrap()["made"]["path"].clone();
        assert_eq!(made, setup.bench.path(&format!("custom/{}", today())));
        assert_eq!(read_dir_sorted(&custom).unwrap(), [today()]);
        assert_eq!(fs::read_to_string(made.as_str().unwrap()).unwrap(), text);
        #[cfg(unix)]
        assert_eq!((mode(made.as_str().unwrap()), mode(&custom)), (0o600, 0o755));
        // A missing custom folder is never made.
        fs::remove_dir_all(&custom).unwrap();
        let missing = HttpError::new(500, format!("The backup folder does not exist: {custom}."));
        assert_eq!(backup.run_now().await, Err(missing));
        assert!(!fs::exists(&custom).unwrap());
    });
}

#[test]
fn a_second_backup_of_the_same_day_replaces_the_file_and_rotation_touches_only_the_files_of_this_machine() {
    run(async {
        let setup = Setup::new();
        let backup = setup.make();
        backup.run_now().await.unwrap();
        setup.bench.move_clock(MINUTE);
        backup.run_now().await.unwrap();
        assert_eq!(setup.calls.get(), 2);
        assert_eq!(read_json(&setup.file(&today()))["exportedAtMs"], setup.bench.now());
        backup.save_settings(&settings(true, "03:00", 3, "")).await.unwrap();
        let older = [1, 2, 3, 4, 5, 6]
            .map(|days| file_name(&date(days), if days == 2 { "oldname" } else { "atlas" }, &ID[..8]));
        let others = [
            file_name(TODAY, "other", "bbbbbbbb"),
            file_name(&date(26), "other", "bbbbbbbb"),
            "notes.txt".into(),
            format!("{}.tmp", today()),
            file_name(&date(26), "-bad", &ID[..8]),
            file_name(&date(26), &"x".repeat(33), &ID[..8]),
            file_name("2026-1-001", "atlas", &ID[..8]),
        ];
        for name in older.iter().chain(&others) {
            fs::write(setup.file(name), "{}").unwrap();
        }
        let folder = file_name(&date(26), "atlas", &ID[..8]);
        fs::create_dir(setup.file(&folder)).unwrap();
        backup.run_now().await.unwrap();
        let kept = [today(), older[0].clone(), older[1].clone()];
        let mut expected: Vec<_> = kept.iter().cloned().chain(others).chain([folder]).collect();
        expected.sort();
        assert_eq!(setup.names(), expected);
        assert_eq!(rows(&backup.status().await["files"], &["name"]), json!(kept.map(|name| [name])));
    });
}

#[test]
fn errors_at_backup_time_set_last_error_a_success_clears_it_and_a_repeated_scheduled_failure_logs_once() {
    run(async {
        let setup = Setup::new();
        let backup = setup.make();
        let last_error = async |message: &str| {
            assert_eq!(backup.status().await["lastError"], json!({ "atMs": setup.bench.now(), "message": message }));
        };
        // A directory where today's file goes.
        fs::create_dir_all(setup.file(&today())).unwrap();
        let error = backup.run_now().await.unwrap_err();
        let start = format!("ASB cannot write the backup to {}: ", setup.default_folder());
        assert!(error.status_code == 500 && error.message.starts_with(&start));
        #[cfg(unix)]
        assert_eq!(error.message, format!("{start}error EISDIR."));
        last_error(&error.message).await;
        assert_eq!(setup.bench.take_logs(), [""; 0]);
        fs::remove_dir(setup.file(&today())).unwrap();
        let no_id = HttpError::new(409, "ASB has no machine ID yet. Start ASB again.");
        let refuse = |error: HttpError| -> Option<Next> {
            Some(Rc::new(move || {
                let error = error.clone();
                Box::pin(async move { Err(error) })
            }))
        };
        *setup.next.borrow_mut() = refuse(no_id.clone());
        assert_eq!(backup.run_now().await, Err(no_id));
        *setup.next.borrow_mut() = refuse(HttpError::new(500, "boom"));
        let failed = "ASB cannot make the usage backup.";
        assert_eq!(backup.run_now().await, Err(HttpError::new(500, failed)));
        last_error(failed).await;
        *setup.next.borrow_mut() = None;
        backup.run_now().await.unwrap();
        assert_eq!(backup.status().await["lastError"], Value::Null);
        // A missing custom folder fails before any export.
        let custom = setup.bench.path("custom");
        fs::create_dir(&custom).unwrap();
        backup.save_settings(&settings(true, "03:00", 5, &custom)).await.unwrap();
        fs::remove_dir(&custom).unwrap();
        let calls = setup.calls.get();
        setup.bench.move_clock(DAY);
        backup.check().await;
        backup.check().await;
        assert_eq!(setup.calls.get(), calls);
        let line = format!("The backup folder does not exist: {custom}.");
        assert_eq!(setup.bench.take_logs(), [&*line]);
        // A success resets the logged message, so the next failure logs again.
        fs::create_dir(&custom).unwrap();
        backup.check().await;
        assert_eq!(setup.calls.get(), calls + 1);
        fs::remove_dir_all(&custom).unwrap();
        setup.bench.move_clock(DAY);
        backup.check().await;
        assert_eq!(setup.bench.take_logs(), [line]);
    });
}

#[test]
fn two_backups_at_the_same_time_share_one_export_and_one_result() {
    run(async {
        let setup = Setup::new();
        let backup = setup.make();
        let go = setup.hold_exports();
        let release = async {
            settle().await;
            assert_eq!(backup.status().await["running"], true);
            go.notify_one();
        };
        let (first, second, ()) = tokio::join!(backup.run_now(), backup.run_now(), release);
        assert_eq!(setup.calls.get(), 1);
        assert_eq!(first.unwrap()["made"], second.unwrap()["made"]);
        assert_eq!(backup.status().await["running"], false);
    });
}

#[test]
fn stop_during_the_export_writes_nothing() {
    run(async {
        let setup = Setup::new();
        let backup = setup.make();
        let go = setup.hold_exports();
        let stop = async {
            settle().await;
            backup.stop().await;
            go.notify_one();
        };
        let (reply, ()) = tokio::join!(backup.run_now(), stop);
        assert_eq!(reply.unwrap()["made"], Value::Null);
        assert!(!fs::exists(setup.default_folder()).unwrap());
    });
}

#[test]
fn status_next_at_ms_today_or_tomorrow_null_when_off_and_at_most_100_files_newest_first() {
    run(async {
        let setup = Setup::new();
        let backup = UsageBackup::new(BackupOptions { machine_id: Rc::new(|| ID.to_owned()), ..setup.options() });
        setup.bench.set_clock(at(1, 0));
        assert_eq!(backup.status().await["nextAtMs"], at(3, 0));
        setup.bench.set_clock(at(12, 0));
        assert_eq!(backup.status().await["nextAtMs"], at(3, 0));
        fs::create_dir_all(setup.default_folder()).unwrap();
        for days in 0..105 {
            let name = file_name(&date(days), "atlas", &ID[..8]);
            fs::write(setup.file(&name), "x".repeat(days as usize)).unwrap();
        }
        let status = backup.status().await;
        assert_eq!(status["nextAtMs"], at(24 + 3, 0));
        assert_eq!(length(&status["files"]), 100);
        let info = asb_core::data_cache::path_signature(setup.file(&today())).unwrap();
        let first = json!({ "name": today(), "date": TODAY, "bytes": 0, "modifiedAtMs": info.mtime_ms.floor() as i64 });
        assert_eq!(status["files"][0], first);
        assert_eq!((&status["files"][99]["date"], &status["files"][99]["bytes"]), (&json!(date(99)), &json!(99)));
        backup.save_settings(&settings(false, "03:00", 5, "")).await.unwrap();
        assert_eq!(backup.status().await["nextAtMs"], Value::Null);
        // Without a machine ID, no files.
        assert_eq!(setup.make().status().await["files"], json!([]));
    });
}

/// No baseline test: the local day and the backup time where a day has 23 or 25 hours, and where midnight or the backup time does not exist.
#[test]
fn the_backup_time_follows_the_daylight_saving_changes() {
    run(async {
        // The zone, the time now, the backup time, the next backup today, and the one tomorrow.
        let cases = [
            ("Europe/Madrid", "2026-10-25T10:00:00Z", "03:00", "2026-10-25T02:00:00Z", "2026-10-26T02:00:00Z"),
            ("Europe/Madrid", "2026-10-25T10:00:00Z", "02:30", "2026-10-25T00:30:00Z", "2026-10-26T01:30:00Z"),
            ("Europe/Madrid", "2026-03-29T10:00:00Z", "02:30", "2026-03-29T01:30:00Z", "2026-03-30T00:30:00Z"),
            ("Europe/Madrid", "2026-03-28T23:30:00Z", "00:10", "2026-03-28T23:10:00Z", "2026-03-29T22:10:00Z"),
            ("America/Havana", "2024-03-10T12:00:00Z", "00:30", "2024-03-10T05:30:00Z", "2024-03-11T04:30:00Z"),
            ("America/Havana", "2024-11-03T12:00:00Z", "00:30", "2024-11-03T04:30:00Z", "2024-11-04T05:30:00Z"),
        ];
        for (zone, now, time, next_today, next_tomorrow) in cases {
            let setup = Setup::new();
            setup.bench.set_clock(js::date_parse(now).unwrap());
            let time_zone = Some(TimeZone::get(zone).unwrap());
            let backup = UsageBackup::new(BackupOptions { time_zone, ..setup.options() });
            let status = backup.save_settings(&settings(true, time, 5, "")).await.unwrap();
            assert_eq!(status["nextAtMs"], json!(js::date_parse(next_today)), "{zone} {now} {time}");
            let status = backup.run_now().await.unwrap();
            assert_eq!(status["nextAtMs"], json!(js::date_parse(next_tomorrow)), "{zone} {now} {time}");
        }
        // The date is the local one.
        let setup = Setup::new();
        setup.bench.set_clock(js::date_parse("2026-10-24T22:30:00Z").unwrap());
        let time_zone = Some(TimeZone::get("Europe/Madrid").unwrap());
        let backup = UsageBackup::new(BackupOptions { time_zone, ..setup.options() });
        let made = backup.run_now().await.unwrap()["made"]["name"].clone();
        assert_eq!(made, file_name("2026-10-25", "atlas", &ID[..8]));
    });
}

#[test]
fn an_unreadable_settings_path_logs_once_and_stays_unchanged() {
    run(async {
        let setup = Setup::new();
        fs::create_dir_all(setup.settings_file()).unwrap();
        let backup = setup.make();
        assert_eq!(backup.status().await["enabled"], true);
        backup.status().await;
        assert_eq!(setup.bench.take_logs(), [LOAD_ERROR]);
        assert!(fs::metadata(setup.settings_file()).unwrap().is_dir());
    });
}

/// The blocking threads take the refused call from the thread that starts them.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn write_errors_use_the_exact_user_reason_and_leave_no_temporary_file() {
    use rustix::io::Errno;
    let cases = [
        (Errno::ACCESS, "no permission"),
        (Errno::PERM, "no permission"),
        (Errno::NOSPC, "the disk is full"),
        (Errno::ROFS, "the disk is read-only"),
        (Errno::IO, "error EIO"),
    ];
    for (errno, why) in cases {
        for is_custom in [false, true] {
            crate::support::with_refused_call("fsync", errno, move || {
                run(async {
                    let setup = Setup::new();
                    let folder = if is_custom { setup.bench.path("custom") } else { setup.default_folder() };
                    fs::create_dir_all(&folder).unwrap();
                    if is_custom {
                        let mut file = settings(true, "03:00", 5, &folder);
                        file["version"] = 1.into();
                        write_private(&setup.settings_file(), js::stringify(&file).as_bytes());
                    }
                    let backup = setup.make();
                    let message = format!("ASB cannot write the backup to {folder}: {why}.");
                    assert_eq!(backup.run_now().await, Err(HttpError::new(500, &*message)));
                    let last_error = json!({ "atMs": setup.bench.now(), "message": message });
                    assert_eq!(backup.status().await["lastError"], last_error);
                    assert_eq!(read_dir_sorted(&folder).unwrap(), [""; 0]);
                });
            });
        }
    }
    // An error of ASB has no code: the default folder is a link.
    run(async {
        let setup = Setup::new();
        fs::create_dir_all(setup.bench.path("config/asb/usage")).unwrap();
        fs::create_dir(setup.bench.path("elsewhere")).unwrap();
        std::os::unix::fs::symlink(setup.bench.path("elsewhere"), setup.default_folder()).unwrap();
        let error = setup.make().run_now().await.unwrap_err();
        assert_eq!(error.message, format!("ASB cannot write the backup to {}: an error.", setup.default_folder()));
        assert_eq!(read_dir_sorted(setup.bench.path("elsewhere")).unwrap(), [""; 0]);
    });
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn rotation_logs_a_delete_failure_once_per_file_ignores_enoent_and_never_deletes_the_new_file() {
    use rustix::io::Errno;
    // With ENOENT, another program deleted the old file after the listing.
    for (errno, is_logged) in [(Errno::ACCESS, true), (Errno::NOENT, false)] {
        // The inner folder has files that no thread of the test can delete.
        let folder = tempfile::tempdir().unwrap();
        crate::support::with_refused_call("unlink", errno, || {
            run(async {
                let setup = Setup::with(Bench::in_folder(tempfile::tempdir_in(&folder).unwrap()));
                let old = file_name(&date(1), "atlas", &ID[..8]);
                fs::create_dir_all(setup.default_folder()).unwrap();
                fs::write(setup.file(&old), "{}").unwrap();
                let backup = setup.make();
                backup.save_settings(&settings(true, "03:00", 1, "")).await.unwrap();
                backup.run_now().await.unwrap();
                backup.run_now().await.unwrap();
                let line = format!("ASB cannot delete an old usage backup: {old}.");
                assert_eq!(setup.bench.take_logs(), if is_logged { vec![line] } else { Vec::new() });
                assert_eq!(setup.names(), [old, today()]);
            });
        });
    }
}

#[test]
fn stop_waits_for_a_write_and_rotation_that_already_started() {
    run_with_threads(1, async {
        let setup = Setup::new();
        let backup = setup.make();
        backup.status().await;
        // The only blocking thread is busy, so the write that starts after the export waits.
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Rc::new(RefCell::new(Some(wait)));
        let now_ms = setup.bench.now();
        *setup.next.borrow_mut() = Some(Rc::new(move || {
            let wait = wait.take().unwrap();
            tokio::task::spawn_blocking(move || wait.recv());
            Box::pin(async move { Ok(ExportDocument::read(&document_at(now_ms), f64::INFINITY).unwrap()) })
        }));
        let is_stopped = Cell::new(false);
        let stop = async {
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            backup.stop().await;
            is_stopped.set(true);
            assert_eq!(setup.names(), [today()]);
        };
        let release = async {
            for _ in 0..200 {
                tokio::task::yield_now().await;
            }
            assert!(!is_stopped.get());
            go.send(()).unwrap();
        };
        let (reply, (), ()) = tokio::join!(backup.run_now(), stop, release);
        assert_eq!(reply.unwrap()["made"]["name"], today());
    });
}
