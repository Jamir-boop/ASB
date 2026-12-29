//! `test/linux-system.test.mjs`. No test runs a real tray program: the program runner is a fake, and PATH holds stub files that no test runs.
//! "only the window launcher asks for the kept board check" reads the JavaScript sources: `asb/tests/process/command.rs` has it for the Rust ones.
//! 2.0.0 asks `asb-tray --probe` in place of a Python (C-14), so a test about the Python candidates has the library folders of Windows here.

#![cfg(unix)]

use std::fs;
use std::time::{Duration, UNIX_EPOCH};

use asb_core::data_cache::mtime_ms;
use asb_core::js;
use asb_core::linux_system::*;
use asb_core::platform::Env;
use asb_core::platform::Platform::{self, Linux, Windows};
use asb_core::process::{RunError, RunOptions, RunOutput, Runner, error_code};
use asb_core::safe_file::{mode, set_mode};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::{FakeRun, at, env, names};

fn stub(file: &str) {
    fs::write(file, "#!/bin/sh\nexit 0\n").unwrap();
    set_mode(file, 0o755).unwrap();
}

/// A folder with `bin`, which has a stub for each name.
fn stubs(programs: &[&str]) -> (TempDir, String) {
    let directory = tempfile::tempdir().unwrap();
    let bin = at(&directory, "bin");
    fs::create_dir(&bin).unwrap();
    for name in programs {
        stub(&at(&bin, name));
    }
    (directory, bin)
}

fn probe(values: Value) -> String {
    let mut result = json!({ "gtk": [4, 18, 6], "adw": [1, 7, 6], "glib": [2, 84, 4], "trayHost": true });
    for (name, value) in values.as_object().unwrap() {
        result[name] = value.clone();
    }
    result.to_string()
}

fn versions(values: Value) -> BoardVersions {
    serde_json::from_str(&probe(values)).unwrap()
}

fn no_gtk() -> Value {
    json!({ "gtk": null, "adw": null })
}

const NO_LIBRARIES: &str = "GTK 4 is not installed. Libadwaita is not installed.";
const TRAY: &str = "/opt/asb/bin/asb-tray";

fn check_with(run: Runner, env: &Env, folders: &[String]) -> BoardCheck {
    board_check(BoardProbe { env, run, program: TRAY, folders })
}

/// `python_candidates_asb_python_alone_else_usr_bin_python3_then_path_without_duplicates`
#[test]
fn library_folders_asb_python_alone_else_msys2_then_path_without_duplicates() {
    let (directory, bin) = stubs(&["python.exe"]);
    let system = at(&directory, "system");
    fs::create_dir(&system).unwrap();
    let missing = at(&directory, "missing");
    let folders = |values: &[(&str, &str)], system: &str| library_folders(&env(values), Windows, system).unwrap();
    let chosen = "C:\\msys64\\mingw64\\bin\\python.exe";
    assert_eq!(folders(&[("ASB_PYTHON", chosen), ("Path", &bin)], &system), ["C:\\msys64\\mingw64\\bin"]);
    assert_eq!(folders(&[("Path", &bin)], &system), [system.as_str(), &bin]);
    assert_eq!(folders(&[("Path", &bin)], &bin), [bin.as_str()]);
    assert_eq!(folders(&[("Path", &bin)], &missing), [bin.as_str()]);
    // A relative ASB_PYTHON is ignored.
    assert_eq!(folders(&[("ASB_PYTHON", "python.exe"), ("PATH", &bin)], &system), [system.as_str(), &bin]);
    assert!(folders(&[("PATH", "")], &missing).is_empty());
    // Linux: the loader finds GTK by itself.
    let linux = library_folders(&env(&[("ASB_PYTHON", "/usr/bin/python3"), ("PATH", &bin)]), Linux, &system).unwrap();
    assert!(linux.is_empty());
    assert_eq!(MSYS2_FOLDER, "C:\\msys64\\ucrt64\\bin");
}

#[test]
fn the_library_folder_goes_first_in_path_and_path_keeps_its_name() {
    let with = |values: &[(&str, &str)], folder| with_library_folder(&env(values), folder);
    assert_eq!(with(&[("Path", "C:\\a")], Some("C:\\gtk")), env(&[("Path", "C:\\gtk;C:\\a")]));
    assert_eq!(with(&[("PATH", "")], Some("C:\\gtk")), env(&[("PATH", "C:\\gtk")]));
    assert_eq!(with(&[], Some("C:\\gtk")), env(&[("PATH", "C:\\gtk")]));
    assert_eq!(with(&[("PATH", "/bin")], None), env(&[("PATH", "/bin")]));
    assert_eq!(package_program("C:\\asb", "asb-tray", Windows), "C:\\asb\\bin\\asb-tray.exe");
    assert_eq!(package_program("/opt/asb", "asb-board", Linux), "/opt/asb/bin/asb-board");
}

/// `probe_python_runs_the_probe_with_a_5_s_timeout_and_reads_one_json_object`
#[test]
fn the_board_check_runs_the_probe_with_a_5_s_timeout_and_reads_one_json_object() {
    let env = env(&[("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus")]);
    let read = |answer: Option<String>| {
        let fake = FakeRun::new(|_| answer.clone());
        let run = |program: &str, args: &[&str], options: &RunOptions| fake.run(program, args, options);
        (check_with(&run, &env, &[]).versions, fake.calls())
    };
    let (result, calls) = read(Some(format!("{}\n", probe(json!({})))));
    assert_eq!(result, versions(json!({})));
    assert_eq!(calls.len(), 1);
    assert_eq!((calls[0].program.as_str(), calls[0].timeout_ms), (TRAY, Some(5000)));
    assert_eq!(calls[0].args, ["--probe"]);
    assert_eq!(calls[0].env.as_ref(), Some(&env));
    let bad = ["", "Traceback", "null", "[]", "{\"gtk\":3}", "{\"gtk\":[4,18]}", "{\"gtk\":[4,18,6],\"adw\":[1,-7,6]}"];
    for answer in [None].into_iter().chain(bad.map(|text| Some(text.to_owned()))) {
        assert_eq!(read(answer.clone()).0, BoardVersions::default(), "{answer:?}");
    }
}

/// `board_check_uses_the_first_python_with_pygobject_and_checks_the_floors`
#[test]
fn board_check_uses_the_first_folder_with_gtk_and_checks_the_floors() {
    assert_eq!((GTK_FLOOR, ADW_FLOOR), ([4, 14], [1, 5]));
    // The probe of each folder, by the first folder of PATH.
    let check = |outputs: &[(&str, Value)]| {
        let run = |_: &str, _: &[&str], options: &RunOptions| {
            let path = &options.env.unwrap()["PATH"];
            let answer = outputs.iter().find(|(folder, _)| path.split(';').next() == Some(*folder));
            answer
                .map(|(_, values)| RunOutput { stdout: probe(values.clone()), stderr: String::new() })
                .ok_or_else(RunError::default)
        };
        let folders: Vec<String> = outputs.iter().map(|(folder, _)| (*folder).to_owned()).collect();
        check_with(&run, &env(&[("PATH", "/rest")]), &folders)
    };
    let result = |folder: Option<&str>, versions, reason: &str| BoardCheck {
        ok: reason.is_empty(),
        versions,
        reason: reason.into(),
        folder: folder.map(str::to_owned),
    };
    assert_eq!(check(&[("/a", json!({}))]), result(Some("/a"), versions(json!({})), ""));
    // No GTK: the next folder has it.
    let newer = json!({ "gtk": [4, 20, 1] });
    assert_eq!(check(&[("/a", no_gtk()), ("/b", newer.clone())]), result(Some("/b"), versions(newer), ""));
    let without = check(&[("/a", no_gtk()), ("/b", json!({ "gtk": null, "adw": null, "glib": null }))]);
    assert_eq!(without, result(Some("/a"), versions(no_gtk()), NO_LIBRARIES));
    for (values, reason) in [
        (
            json!({ "gtk": [4, 8, 3], "adw": [1, 2, 2] }),
            "GTK 4.8 is older than 4.14. Libadwaita 1.2 is older than 1.5.",
        ),
        (json!({ "gtk": [4, 13, 9] }), "GTK 4.13 is older than 4.14."),
        (json!({ "gtk": [4, 14, 0], "adw": [1, 5, 0] }), ""),
        (json!({ "gtk": [5, 0, 0], "adw": [2, 0, 0] }), ""),
        (json!({ "gtk": [3, 24, 0] }), "GTK 3.24 is older than 4.14."),
        (json!({ "adw": [1, 4, 9] }), "Libadwaita 1.4 is older than 1.5."),
        (json!({ "adw": null }), "Libadwaita is not installed."),
        (json!({ "gtk": null }), "GTK 4 is not installed."),
        // The tray and the board need different libraries.
        (json!({ "glib": null, "trayHost": null }), ""),
    ] {
        assert_eq!(check(&[("/a", values.clone())]), result(Some("/a"), versions(values), reason));
    }
    let nothing = result(None, BoardVersions::default(), NO_LIBRARIES);
    assert_eq!(check(&[]), nothing);
}

/// `engineCheck needs Node.js 20, SQLite, openssl, and xdg-open on PATH`: 2.0.0 needs the last two.
#[test]
fn engine_check_needs_openssl_and_xdg_open_on_path() {
    let (_directory, bin) = stubs(&["openssl", "xdg-open"]);
    let check = |path: &str| engine_check(&env(&[("PATH", path)])).unwrap();
    let expected =
        EngineCheck { ok: true, reason: String::new(), openssl: at(&bin, "openssl"), xdg_open: at(&bin, "xdg-open") };
    assert_eq!(check(&bin), expected);
    let empty = check("");
    assert!(!empty.ok);
    assert_eq!(empty.reason, "openssl is not installed. xdg-open is not installed (xdg-utils).");
}

/// The kept board check (the window launcher only). The fake runner counts the probes.
struct Kept {
    directory: TempDir,
    program: String,
    file: String,
}

/// The parts of a call that a test changes.
#[derive(Clone)]
struct Options {
    platform: Platform,
    folders: Vec<String>,
    file: String,
    version: String,
    answer: Value,
}

impl Kept {
    fn new() -> Self {
        let (directory, _) = stubs(&[]);
        let program = at(&directory, "asb-tray");
        stub(&program);
        let file = at(&directory, "cache/asb/board-check.json");
        Self { directory, program, file }
    }

    fn options(&self) -> Options {
        Options {
            platform: Linux,
            folders: vec![],
            file: self.file.clone(),
            version: "1.10.0".into(),
            answer: json!({}),
        }
    }

    /// The result and the number of probes.
    fn run(&self, options: &Options) -> (BoardCheck, usize) {
        let fake = FakeRun::new(|program| (program == self.program).then(|| probe(options.answer.clone())));
        let run = |program: &str, args: &[&str], options: &RunOptions| fake.run(program, args, options);
        let Options { platform, folders, file, version, .. } = options;
        let env = Env::new();
        let probe = BoardProbe { env: &env, run: &run, program: &self.program, folders };
        let board = cached_board_check(CachedBoardCheck { probe, platform: *platform, file, version });
        (board, fake.count())
    }

    fn probes(&self) -> usize {
        self.run(&self.options()).1
    }

    fn read(&self) -> Value {
        js::parse(&fs::read_to_string(&self.file).unwrap()).unwrap()
    }
}

#[test]
fn the_kept_board_check_file_is_board_check_json_in_the_cache_folder() {
    let linux = env(&[("XDG_CACHE_HOME", "/x/cache")]);
    assert_eq!(board_check_file(&linux, Linux).unwrap(), "/x/cache/asb/board-check.json");
    let windows = env(&[("LOCALAPPDATA", "C:\\Users\\a\\AppData\\Local")]);
    let expected = "C:\\Users\\a\\AppData\\Local\\asb\\cache\\board-check.json";
    assert_eq!(board_check_file(&windows, Windows).unwrap(), expected);
}

#[test]
fn a_good_board_check_is_kept_with_its_key_and_the_next_start_skips_the_probe() {
    let kept = Kept::new();
    let (first, probes) = kept.run(&kept.options());
    assert_eq!((first.ok, probes), (true, 1));
    let info = fs::metadata(&kept.program).unwrap();
    // The form of the baseline: one line with the versions and this key order.
    let expected = format!(
        "{{\"program\":\"{0}\",\"versions\":{1},\"folder\":null,\"key\":{{\"version\":\"1.10.0\",\"platform\":\"linux\",\"candidates\":[],\"size\":{2},\"mtimeMs\":{3}}}}}\n",
        kept.program,
        probe(json!({})),
        info.len(),
        js::number_text(mtime_ms(&info))
    );
    assert_eq!(fs::read_to_string(&kept.file).unwrap(), expected);
    assert_eq!(mode(&fs::metadata(&kept.file).unwrap()), 0o600);
    let folder = at(&kept.directory, "cache/asb");
    assert_eq!(mode(&fs::metadata(&folder).unwrap()) & 0o700, 0o700);
    // No temporary file stays.
    assert_eq!(names(&folder), ["board-check.json"]);
    assert_eq!(kept.run(&kept.options()), (first, 0));
}

#[test]
fn the_kept_board_check_uses_the_cache_folder_and_the_asb_version_of_the_package_by_default() {
    let kept = Kept::new();
    let env = env(&[("XDG_CACHE_HOME", &at(&kept.directory, "xdg"))]);
    let options = Options { file: board_check_file(&env, Linux).unwrap(), version: VERSION.into(), ..kept.options() };
    assert_eq!(kept.run(&options).1, 1);
    assert_eq!(kept.run(&options).1, 0);
    let text = fs::read_to_string(at(&kept.directory, "xdg/asb/board-check.json")).unwrap();
    assert_eq!(js::parse(&text).unwrap()["key"]["version"], VERSION);
}

#[test]
fn each_part_of_the_key_makes_the_next_start_probe_again() {
    let kept = Kept::new();
    let start = kept.options();
    // After each change, the first call probes and keeps a new file; the next call uses it.
    let changes: [(&str, Options, &dyn Fn()); 5] = [
        ("the ASB version", Options { version: "1.11.0".into(), ..start.clone() }, &|| {}),
        ("the system", Options { platform: Windows, ..start.clone() }, &|| {}),
        ("the library folders", Options { folders: vec!["C:\\gtk".into()], ..start.clone() }, &|| {}),
        ("the size of the tray program", start.clone(), &|| {
            fs::write(&kept.program, "#!/bin/sh\n# one more line\n").unwrap();
        }),
        ("the time of the tray program", start.clone(), &|| {
            let time = UNIX_EPOCH + Duration::from_secs(1_577_836_800);
            fs::File::options().write(true).open(&kept.program).unwrap().set_modified(time).unwrap();
        }),
    ];
    for (name, options, change) in changes {
        kept.run(&start);
        assert_eq!(kept.probes(), 0, "{name}: the start key is good");
        change();
        assert_eq!(kept.run(&options).1, 1, "{name}");
        assert_eq!(kept.run(&options).1, 0, "{name}: a new key is kept");
    }
}

/// `a_kept_file_that_names_a_python_outside_the_candidates_or_a_python_file_that_is_gone_makes_the_next_start_probe`
#[test]
fn a_kept_file_that_names_another_program_or_folder_or_a_program_that_is_gone_makes_the_next_start_probe() {
    let kept = Kept::new();
    kept.probes();
    for (name, other) in [("program", "/opt/other/asb-tray"), ("folder", "C:\\other")] {
        let mut value = kept.read();
        value[name] = other.into();
        fs::write(&kept.file, js::stringify(&value)).unwrap();
        assert_eq!(kept.probes(), 1, "{name}");
        assert_eq!(kept.probes(), 0, "{name}");
    }
    assert_eq!(kept.read()["program"], *kept.program);
    fs::remove_file(&kept.program).unwrap();
    assert_eq!((kept.probes(), kept.probes()), (1, 1));
}

/// No baseline test: the way to 2.0.0 and back (C-14 point 5). 1.26.0 looks for its own Python in `python`, which a file of 2.0.0 does not have.
#[test]
fn a_file_of_1_26_0_makes_the_next_start_probe() {
    let kept = Kept::new();
    kept.probes();
    let info = fs::metadata(&kept.program).unwrap();
    let key = json!({ "version": "1.10.0", "platform": "linux", "candidates": ["/usr/bin/python3"], "size": info.len(), "mtimeMs": 1 });
    let versions = json!({ "python": "3.13.5", "gi": "3.50.0", "gtk": [4, 18, 6], "adw": [1, 7, 6], "glib": [2, 84, 4],
        "cairo": true, "qrcode": true, "trayHost": true });
    let old = json!({ "python": "/usr/bin/python3", "versions": versions, "key": key });
    fs::write(&kept.file, js::stringify(&old)).unwrap();
    assert_eq!((kept.probes(), kept.probes()), (1, 0));
    assert!(kept.read().get("python").is_none());
}

#[test]
fn a_missing_damaged_or_other_file_makes_the_next_start_probe_and_keep_a_good_file() {
    let kept = Kept::new();
    kept.probes();
    let good = kept.read();
    let with = |changes: Value| {
        let mut value = good.clone();
        for (name, change) in changes.as_object().unwrap() {
            value[name] = change.clone();
        }
        js::stringify(&value)
    };
    let mut size_key = good["key"].clone();
    size_key["size"] = (-1).into();
    let bad = [
        "",
        "{",
        "null",
        "[]",
        "{}",
        "\"text\"",
        &with(json!({ "key": null })),
        &with(json!({ "key": size_key })),
        &with(json!({ "versions": null })),
        &with(json!({ "versions": {} })),
        &with(json!({ "versions": { "gtk": [4, 8, 3], "adw": [1, 7, 6] } })),
        &with(json!({ "versions": { "gtk": "4.18", "adw": [1, 7, 6] } })),
        &with(json!({ "program": 5 })),
        &with(json!({ "program": "/bin/sh" })),
        &js::stringify(&json!({ "key": good["key"] })),
    ];
    for text in [None].into_iter().chain(bad.into_iter().map(Some)) {
        match text {
            None => fs::remove_file(&kept.file).unwrap(),
            Some(text) => fs::write(&kept.file, text).unwrap(),
        }
        assert_eq!(kept.probes(), 1, "{text:?}");
        assert_eq!(kept.read(), good, "{text:?}");
        assert_eq!(kept.probes(), 0);
    }
}

#[test]
fn a_file_that_cannot_be_read_or_written_never_stops_the_check() {
    let kept = Kept::new();
    // A folder in place of the file.
    fs::create_dir_all(&kept.file).unwrap();
    for _ in 0..2 {
        let (board, probes) = kept.run(&kept.options());
        assert_eq!((board.ok, probes), (true, 1));
        assert!(names(&kept.file).is_empty());
    }
    // A cache folder that cannot exist.
    let blocker = at(&kept.directory, "blocker");
    fs::write(&blocker, "").unwrap();
    let options = Options { file: at(&blocker, "cache/board-check.json"), ..kept.options() };
    let (blocked, probes) = kept.run(&options);
    assert_eq!((blocked.ok, probes), (true, 1));
    assert_eq!(names(&kept.directory), ["asb-tray", "bin", "blocker", "cache"]);
    assert_eq!(names(at(&kept.directory, "cache/asb")), ["board-check.json"]);
}

#[test]
fn a_failed_board_check_is_never_kept() {
    let kept = Kept::new();
    let failing = Options { answer: no_gtk(), ..kept.options() };
    for _ in 0..2 {
        let (board, probes) = kept.run(&failing);
        assert_eq!((board.ok, board.reason.as_str(), probes), (false, NO_LIBRARIES, 1));
        assert!(!fs::exists(&kept.file).unwrap());
    }
    // A good file is not used again after the libraries are gone and the tray program changed.
    kept.probes();
    fs::write(&kept.program, "#!/bin/sh\n# changed\n").unwrap();
    assert!(!kept.run(&failing).0.ok);
}

#[test]
fn board_check_which_doctor_setup_and_the_tray_start_use_neither_reads_nor_writes_the_kept_file() {
    let kept = Kept::new();
    kept.probes();
    let before = fs::read_to_string(&kept.file).unwrap();
    let env = env(&[("XDG_CACHE_HOME", &at(&kept.directory, "cache"))]);
    assert_eq!(board_check_file(&env, Linux).unwrap(), kept.file);
    let fake = FakeRun::new(|_| Some(probe(json!({}))));
    let run = |program: &str, args: &[&str], options: &RunOptions| fake.run(program, args, options);
    for count in 1..=2 {
        assert!(check_with(&run, &env, &[]).ok);
        assert_eq!(fake.count(), count);
    }
    assert_eq!(fs::read_to_string(&kept.file).unwrap(), before);
    fs::remove_file(&kept.file).unwrap();
    assert!(check_with(&run, &env, &[]).ok);
    assert!(!fs::exists(&kept.file).unwrap());
}

#[test]
fn forget_board_check_deletes_the_kept_file_and_accepts_a_missing_file() {
    let kept = Kept::new();
    kept.probes();
    assert!(fs::exists(&kept.file).unwrap());
    forget_board_check(&kept.file).unwrap();
    assert!(!fs::exists(&kept.file).unwrap());
    forget_board_check(&kept.file).unwrap();
    // The default file, in the cache folder.
    let env = env(&[("XDG_CACHE_HOME", &at(&kept.directory, "xdg"))]);
    let file = board_check_file(&env, Linux).unwrap();
    kept.run(&Options { file: file.clone(), ..kept.options() });
    assert!(fs::exists(at(&kept.directory, "xdg/asb/board-check.json")).unwrap());
    forget_board_check(&file).unwrap();
    assert!(!fs::exists(&file).unwrap());
    // A folder is no file: the error comes back to the caller.
    fs::create_dir(&kept.file).unwrap();
    let error = forget_board_check(&kept.file).unwrap_err();
    assert_eq!(error_code(&error), "ERR_FS_EISDIR");
    assert_eq!(error.to_string(), format!("Path is a directory: rm returned EISDIR (is a directory) {}", kept.file));
}

/// No baseline test: `readFile` gives an error for a read that the disk interrupts.
#[cfg(target_os = "linux")]
#[test]
fn a_kept_board_check_with_an_interrupted_read_makes_the_next_start_probe() {
    let name = "linux_system::a_kept_board_check_with_an_interrupted_read_makes_the_next_start_probe";
    if crate::runtime_text::with_interrupts(name).is_none() {
        return;
    }
    let kept = Kept::new();
    let options = Options { file: at(&kept.directory, "state-eintr-read/board-check.json"), ..kept.options() };
    assert_eq!([(); 3].map(|()| kept.run(&options).1), [1, 1, 0]);
}

/// No baseline test: the launcher shows the text of the error, and `rmSync` of Node.js has two of them for EACCES.
#[test]
fn a_kept_board_check_in_a_closed_folder_gives_the_error_of_rm_sync() {
    if rustix::process::getuid().is_root() {
        return;
    }
    let kept = Kept::new();
    kept.probes();
    let folder = at(&kept.directory, "cache/asb");
    set_mode(&folder, 0o555).unwrap();
    let cannot_delete = forget_board_check(&kept.file).unwrap_err();
    let missing = forget_board_check(&at(&folder, "missing"));
    set_mode(&folder, 0).unwrap();
    let cannot_look = forget_board_check(&kept.file).unwrap_err();
    set_mode(&folder, 0o700).unwrap();
    assert_eq!(cannot_delete.to_string(), format!("EACCES, Permission denied: {0} '{0}'", kept.file));
    assert_eq!((error_code(&cannot_delete), error_code(&cannot_look)), ("EACCES".into(), "EACCES".into()));
    assert_eq!(cannot_look.to_string(), format!("EACCES: permission denied, lstat '{}'", kept.file));
    missing.unwrap();
}

/// No baseline test: Node.js has own words for three codes of the delete, and no code for the others.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn a_kept_board_check_that_the_system_does_not_delete_gives_the_error_of_rm_sync() {
    use rustix::io::Errno;
    let kept = Kept::new();
    kept.probes();
    let file = &kept.file;
    for (errno, code, text) in [
        (Errno::PERM, "EPERM", format!("EPERM, Operation not permitted: {file} '{file}'")),
        (Errno::ROFS, "", format!(", Unknown error: Read-only file system '{file}'")),
        (Errno::BUSY, "", format!(", Unknown error: Device or resource busy '{file}'")),
    ] {
        let error = crate::support::with_refused_call("unlink", errno, || forget_board_check(file)).unwrap_err();
        assert_eq!((error_code(&error).as_str(), error.to_string()), (code, text));
    }
}
