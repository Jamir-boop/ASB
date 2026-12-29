//! `test/opencode-rune.test.mjs`. In later parts: the rows ("a local OpenCode row opens in Rune ...", 2A), the load ("the load gives rows
//! the found scheme ...", and the rows of "live Rune windows ...", 2C), the open of a row ("openSwitchboardThread opens ...", and the row
//! without a Rune flag of "the open runs xdg-open ...", 2D), and "a member OpenCode row ..." (2G).
//!
//! The handler cache and the session scan are one for the program, so only one test here uses each.
#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};

use asb_core::opencode_app::{
    RUNE_SCHEMES, cached_open_code_rune_handler, find_open_code_rune_handler, invalidate_open_code_rune,
    is_open_code_rune_link, open_code_rune_link, open_code_rune_sessions,
};
use asb_core::opener::{OpenError, OpenerOptions, open_thread_in_codex, open_thread_in_rune};
use asb_core::platform::Platform::{self, Linux, MacOs, Windows};
use asb_core::uri::encode_component;
use tempfile::TempDir;

use crate::support::{at, env};

const NOW_MS: i64 = 1_796_032_800_000;
/// The one extra line that the desktop file of the official OpenCode app (its dev channel) needs for the scheme `opencode`.
const OFFICIAL_APP: &str = "StartupWMClass=ai.opencode.desktop.dev\n";

/// A desktop file in one applications folder, with its MimeType lines.
fn desktop_file(root: &str, name: &str, mime_type: &str, extra: &str) {
    let folder = at(root, "applications");
    fs::create_dir_all(&folder).unwrap();
    let text = format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/made-up/{name} %u\n{mime_type}\n{extra}");
    fs::write(at(folder, &format!("{name}.desktop")), text).unwrap();
}

fn scheme_file(root: &str, name: &str, scheme: &str, extra: &str) {
    desktop_file(root, name, &format!("MimeType=x-scheme-handler/{scheme};"), extra);
}

/// Detection with made-up application folders only.
fn detect(data_home: &str, data_dirs: &str) -> Option<&'static str> {
    let env = env(&[("XDG_DATA_HOME", data_home), ("XDG_DATA_DIRS", data_dirs)]);
    find_open_code_rune_handler(&env, "/made-up/home", Linux)
}

fn window_class(scheme: &str) -> &'static str {
    if scheme == "opencode" { OFFICIAL_APP } else { "" }
}

#[test]
fn detection_finds_each_app_scheme_prefers_the_official_app_then_stable_beta_dev_local_and_reads_xdg_data_dirs() {
    let temp = TempDir::new().unwrap();
    let (data, system) = (at(&temp, "data"), at(&temp, "system"));
    scheme_file(&data, "rune", "opencode-rune", "");
    assert_eq!(detect(&data, &system), Some("opencode-rune"));
    // Each scheme alone, then all five together.
    let all = at(&temp, "all");
    for scheme in RUNE_SCHEMES {
        let root = at(&temp, scheme);
        scheme_file(&root, "rune", scheme, window_class(scheme));
        assert_eq!(detect(&root, "/made-up/none"), Some(scheme));
        scheme_file(&all, scheme, scheme, window_class(scheme));
    }
    assert_eq!(detect(&all, "/made-up/none"), Some("opencode"));
    // Without the official app, stable is first.
    fs::remove_file(at(&all, "applications/opencode.desktop")).unwrap();
    assert_eq!(detect(&all, "/made-up/none"), Some("opencode-rune-stable"));
    // A scheme only in XDG_DATA_DIRS counts.
    scheme_file(&system, "system-rune", "opencode-rune-beta", "");
    assert_eq!(detect(&at(&temp, "empty"), &system), Some("opencode-rune-beta"));
    let schemes = ["opencode", "opencode-rune-stable", "opencode-rune-beta", "opencode-rune", "opencode-rune-dev"];
    assert_eq!(RUNE_SCHEMES, schemes);
}

#[test]
fn the_scheme_opencode_counts_only_with_the_window_class_of_the_official_app_and_the_rune_schemes_need_none() {
    // The files of one case: name, MimeType value, and the extra lines.
    let handler = |files: &[(&str, &str, &str)]| {
        let temp = TempDir::new().unwrap();
        let root = temp.path().to_str().unwrap();
        for (name, schemes, extra) in files {
            let mimes: String = schemes.split(' ').map(|scheme| format!("x-scheme-handler/{scheme};")).collect();
            desktop_file(root, name, &format!("MimeType={mimes}"), extra);
        }
        detect(root, "/made-up/none")
    };
    // The dev channel and the stable channel of the official app.
    for class in ["ai.opencode.desktop.dev", "ai.opencode.desktop"] {
        let found = handler(&[("opencode", "opencode", &format!("StartupWMClass={class}\n"))]);
        assert_eq!(found, Some("opencode"), "{class}");
    }
    // Another app can claim the generic scheme.
    for extra in [
        "",
        "StartupWMClass=other.app\n",
        "StartupWMClass=ai.opencode.desktopx\n",
        "StartupWMClass=ai.opencode.desktop.\n",
        "StartupWMClass=ai.opencode.desktop.dev.x\n",
        "StartupWMClass=xai.opencode.desktop\n",
        "Comment=StartupWMClass=ai.opencode.desktop\n",
        // The window class does not rescue a hidden file.
        "StartupWMClass=ai.opencode.desktop\nHidden=true\n",
    ] {
        assert_eq!(handler(&[("opencode", "opencode", extra)]), None, "{extra:?}");
    }
    let other_app = "StartupWMClass=other.app\n";
    assert_eq!(handler(&[("rune", "opencode-rune-dev", other_app)]), Some("opencode-rune-dev"));
    // A generic claim does not hide a Rune scheme that the same file registers.
    assert_eq!(handler(&[("both", "opencode opencode-rune-beta", "")]), Some("opencode-rune-beta"));
    // The official app wins over Rune; the generic claim of another app does not.
    let rune = ("rune", "opencode-rune-stable", "");
    assert_eq!(handler(&[("opencode-dev", "opencode", OFFICIAL_APP), rune]), Some("opencode"));
    assert_eq!(handler(&[("other", "opencode", other_app), rune]), Some("opencode-rune-stable"));
}

#[test]
fn detection_needs_a_desktop_mime_type() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().to_str().unwrap();
    let none = "/made-up/none";
    assert_eq!(detect(root, none), None);
    scheme_file(root, "other", "other", "");
    desktop_file(root, "text", "MimeType=text/plain;", "");
    assert_eq!(detect(root, none), None);
    scheme_file(root, "hidden", "opencode-rune", "Hidden=true\n");
    assert_eq!(detect(root, none), None);
    desktop_file(root, "multi", "MimeType=text/plain;x-scheme-handler/OPENCODE-RUNE-DEV;", "");
    assert_eq!(detect(root, none), Some("opencode-rune-dev"));
    // A relative value is ignored, as the spec says.
    let relative = env(&[("XDG_DATA_HOME", "relative"), ("XDG_DATA_DIRS", "also-relative")]);
    assert_eq!(find_open_code_rune_handler(&relative, root, Linux), None);
}

#[test]
fn win32_and_darwin_never_find_a_handler() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().to_str().unwrap();
    scheme_file(root, "rune", "opencode-rune", "");
    let env = env(&[("XDG_DATA_HOME", root)]);
    for platform in [Windows, MacOs] {
        assert_eq!(find_open_code_rune_handler(&env, "/made-up/home", platform), None);
        assert_eq!(cached_open_code_rune_handler(&env, "/made-up/home", platform, 0), None);
    }
}

#[test]
fn the_handler_is_cached_for_60_s_the_clock_expires_it_and_the_source_checks_clear_the_cache() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().to_str().unwrap();
    let env = env(&[("XDG_DATA_HOME", root), ("XDG_DATA_DIRS", "/made-up/none")]);
    let clock = |now_ms| cached_open_code_rune_handler(&env, "/made-up/home", Linux, now_ms);
    invalidate_open_code_rune();
    assert_eq!(clock(0), None);
    scheme_file(root, "rune", "opencode-rune-stable", "");
    // The kept miss holds for the 60 s.
    assert_eq!(clock(59_999), None);
    assert_eq!(clock(60_000), Some("opencode-rune-stable"));
    // A kept hit also expires.
    fs::remove_dir_all(at(root, "applications")).unwrap();
    assert_eq!(clock(119_999), Some("opencode-rune-stable"));
    assert_eq!(clock(120_000), None);
    // The source checks clear it at once, whatever the clock.
    scheme_file(root, "rune", "opencode-rune-dev", "");
    assert_eq!(clock(120_001), None);
    invalidate_open_code_rune();
    assert_eq!(clock(120_001), Some("opencode-rune-dev"));
    invalidate_open_code_rune();
}

/// The inputs and results of `findOpenCodeRuneHandler` and `findDesktopAppId`: a file above the limits of Node.js is skipped.
#[cfg(target_os = "linux")]
#[test]
fn a_desktop_file_or_a_default_list_with_no_end_is_skipped() {
    use asb_core::app_raise::{AppQuery, find_desktop_app_id};
    if crate::support::in_own_process("opencode_rune::a_desktop_file_or_a_default_list_with_no_end_is_skipped", &[])
        .is_none()
    {
        return;
    }
    crate::support::limit_memory(3 << 30);
    let temp = TempDir::new().unwrap();
    let [data, config] = ["data", "config"].map(|name| at(&temp, name));
    let env = env(&[("XDG_DATA_HOME", &data), ("XDG_DATA_DIRS", "/made-up/none"), ("XDG_CONFIG_DIRS", &config)]);
    let app =
        || find_desktop_app_id(&AppQuery { provider: "codex", ..AppQuery::default() }, &env, "/made-up/home", Linux);
    scheme_file(&data, "a", "opencode-rune", "");
    let zero = at(&data, "applications/b.desktop");
    std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
    assert_eq!(find_open_code_rune_handler(&env, "/made-up/home", Linux), Some("opencode-rune"));
    fs::remove_file(&zero).unwrap();
    // A file with the right first line and 600 MB more, or 2.2 GB more.
    desktop_file(&data, "large", "MimeType=x-scheme-handler/codex;", "");
    assert_eq!(app().as_deref(), Some("large.desktop"));
    for size in [600_000_000, 2_200_000_000] {
        fs::File::options().write(true).open(at(&data, "applications/large.desktop")).unwrap().set_len(size).unwrap();
        assert_eq!(app(), None, "{size}");
    }
    fs::remove_file(at(&data, "applications/large.desktop")).unwrap();
    // The first list has no end, and the second one names the default.
    for name in ["a", "b"] {
        desktop_file(&data, name, "MimeType=x-scheme-handler/codex;", "");
    }
    fs::create_dir(&config).unwrap();
    std::os::unix::fs::symlink("/dev/zero", at(&config, "mimeapps.list")).unwrap();
    let list = "[Default Applications]\nx-scheme-handler/codex=b.desktop\n";
    fs::write(at(&data, "applications/mimeapps.list"), list).unwrap();
    assert_eq!(app().as_deref(), Some("b.desktop"));
}

/// A pipe with no writer in the place of a desktop file. The results are the ones of `cachedOpenCodeRuneHandler`.
#[cfg(target_os = "linux")]
#[test]
fn a_lookup_that_does_not_end_stops_no_clear_and_no_later_lookup() {
    use std::time::{Duration, Instant};
    let name = "opencode_rune::a_lookup_that_does_not_end_stops_no_clear_and_no_later_lookup";
    if crate::support::in_own_process(name, &[]).is_none() {
        return;
    }
    let temp = TempDir::new().unwrap();
    let root = temp.path().to_str().unwrap().to_owned();
    let pipe = at(&temp, "applications/rune.desktop");
    fs::create_dir(at(&temp, "applications")).unwrap();
    let lookup = move |now_ms| {
        let env = env(&[("XDG_DATA_HOME", &root), ("XDG_DATA_DIRS", "/made-up/none")]);
        std::thread::spawn(move || cached_open_code_rune_handler(&env, "/made-up/home", Linux, now_ms))
    };
    let get = |lookup: std::thread::JoinHandle<Option<&'static str>>| {
        let start = Instant::now();
        while !lookup.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(20), "the lookup waits");
            std::thread::sleep(Duration::from_millis(1));
        }
        lookup.join().unwrap()
    };
    // With no limit of time, a clear that waits would stop the whole test run.
    let clear = || {
        get(std::thread::spawn(|| {
            invalidate_open_code_rune();
            None
        }))
    };
    for clears in [true, false] {
        rustix::fs::mkfifoat(rustix::fs::CWD, &pipe, rustix::fs::Mode::RWXU).unwrap();
        let first = lookup(1000);
        // This open waits for the read of the first lookup, which goes on until the end of the file.
        let writer = fs::File::options().write(true).open(&pipe).unwrap();
        fs::remove_file(&pipe).unwrap();
        fs::write(&pipe, "[Desktop Entry]\nMimeType=x-scheme-handler/opencode-rune\n").unwrap();
        if clears {
            clear();
            assert_eq!(get(lookup(1002)), Some("opencode-rune"));
        }
        assert_eq!(get(lookup(61_000)), Some("opencode-rune"));
        assert!(!first.is_finished());
        (&writer).write_all(b"MimeType=x-scheme-handler/opencode-rune-beta\n").unwrap();
        drop(writer);
        assert_eq!(get(first), Some("opencode-rune-beta"));
        // The late result is not the kept one.
        assert_eq!(get(lookup(61_001)), Some("opencode-rune"));
        fs::remove_file(&pipe).unwrap();
        clear();
    }
    // Two calls in the 60 s are one lookup: a second read of this pipe has no end.
    rustix::fs::mkfifoat(rustix::fs::CWD, &pipe, rustix::fs::Mode::RWXU).unwrap();
    let first = lookup(1000);
    let mut writer = fs::File::options().write(true).open(&pipe).unwrap();
    let second = lookup(1001);
    writer.write_all(b"MimeType=x-scheme-handler/opencode-rune-beta\n").unwrap();
    drop(writer);
    assert_eq!((get(first), get(second)), (Some("opencode-rune-beta"), Some("opencode-rune-beta")));
}

#[test]
fn a_link_needs_an_opencode_app_scheme_1_to_256_utf_8_bytes_no_control_character_and_a_well_formed_id_and_the_id_is_percent_encoded()
 {
    let link = |scheme: &str, id: &str| open_code_rune_link(scheme, id);
    let text = |text: &str| Some(text.to_owned());
    assert_eq!(link("opencode", "ses_x"), text("opencode://session?id=ses_x"));
    assert_eq!(link("opencode-rune", "ses_abc"), text("opencode-rune://session?id=ses_abc"));
    let encoded = "opencode-rune-dev://session?id=a%20b%2Fc%3Fd%26e%3Df%23g";
    assert_eq!(link("opencode-rune-dev", "a b/c?d&e=f#g"), text(encoded));
    assert_eq!(link("opencode-rune-stable", "\u{e9}"), text("opencode-rune-stable://session?id=%C3%A9"));
    assert!(RUNE_SCHEMES.iter().all(|scheme| link(scheme, "x").is_some()));
    // The ID limits, by UTF-8 bytes.
    for (part, count) in [("a", 256), ("\u{e9}", 128), ("\u{1f600}", 64)] {
        let id = part.repeat(count);
        let wanted = format!("opencode-rune://session?id={}", encode_component(&id));
        assert_eq!(link("opencode-rune", &id), Some(wanted));
        assert_eq!(link("opencode-rune", &part.repeat(count + 1)), None);
    }
    for id in ["", "\0", "ses\nabc", "ses\tabc", "\u{7f}"] {
        assert_eq!(link("opencode-rune", id), None, "{id:?}");
    }
    // A lone surrogate stops before the text exists. The U+FFFD of a database is a valid ID.
    assert_eq!(String::from_utf16(&[0xd800]).ok().and_then(|id| link("opencode-rune", &id)), None);
    assert_eq!(link("opencode-rune", "\u{fffd}"), text("opencode-rune://session?id=%EF%BF%BD"));
    for id in ["", "\0", &"a".repeat(257)] {
        assert_eq!(link("opencode", id), None, "{id:?}");
    }
    for scheme in ["opencodex", "opencode-rune-x", "opencode-x", "rune", "", "OPENCODE-RUNE", "OPENCODE"] {
        assert_eq!(link(scheme, "ses_a"), None, "{scheme}");
    }
    // Only the canonical link of this ID passes.
    assert!(is_open_code_rune_link("opencode-rune://session?id=ses_a", "ses_a"));
    assert!(is_open_code_rune_link("opencode://session?id=ses_x", "ses_x"));
    for (link, id) in [
        ("opencode-rune://session?id=ses_b", "ses_a"),
        ("opencode-rune://session?id=ses_a", "ses_b"),
        ("opencode-rune://session?id=ses%5Fa", "ses_a"),
        ("opencode-rune://session/id=ses_a", "ses_a"),
        ("https://session?id=ses_a", "ses_a"),
        ("opencode-rune://session?id=ses_a&x=1", "ses_a"),
        ("", ""),
        ("opencodex://session?id=ses_x", "ses_x"),
        ("opencode-rune-x://session?id=ses_x", "ses_x"),
        ("opencode://session?id=ses_y", "ses_x"),
        ("opencode://session?id=ses_x&x=1", "ses_x"),
        ("opencode:session?id=ses_x", "ses_x"),
        ("OPENCODE://session?id=ses_x", "ses_x"),
    ] {
        assert!(!is_open_code_rune_link(link, id), "{link}");
    }
}

/// The scans of one process keep one result, so both scan tests share this lock.
#[cfg(target_os = "linux")]
static ONE_SCAN: Mutex<()> = Mutex::new(());

#[cfg(target_os = "linux")]
#[test]
fn live_rune_windows_contribute_sessions_independently_with_an_absolute_data_home_or_the_default() {
    let _one = ONE_SCAN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let temp = TempDir::new().unwrap();
    let proc_dir = temp.path().to_str().unwrap();
    let data_home = at(proc_dir, ".local/share");
    let store = at(&data_home, "rune-opencode");
    fs::create_dir_all(&store).unwrap();
    let clock = AtomicI64::new(NOW_MS);
    let sessions = |data_home: &str| {
        let env = env(&[("XDG_DATA_HOME", data_home)]);
        let found = open_code_rune_sessions(Linux, proc_dir, &env, proc_dir, clock.load(SeqCst));
        let mut found: Vec<String> = found.iter().cloned().collect();
        found.sort();
        found
    };
    let scan = |data_home: &str| {
        clock.fetch_add(5000, SeqCst);
        sessions(data_home)
    };
    let none: [&str; 0] = [];
    let database = rusqlite::Connection::open(at(&store, "opencode.sqlite")).unwrap();
    fs::create_dir(at(proc_dir, "42")).unwrap();
    let comm = at(proc_dir, "42/comm");
    fs::write(&comm, "opencode-rune\n").unwrap();
    assert_eq!(scan(&data_home), none);
    database.execute_batch("CREATE TABLE state(name TEXT, key TEXT, value TEXT, PRIMARY KEY(name,key))").unwrap();
    let put = |name: &str, key: &str, value: Option<&str>| {
        database.execute("INSERT OR REPLACE INTO state VALUES(?,?,?)", (name, key, value)).unwrap();
    };
    let set_windows = |value: &str| put("opencode.settings", "windowIds", Some(value));
    let set_url = |window: &str, value: Option<&str>| {
        put(&format!("opencode.window.{window}.dat"), "lastActiveUrl", value);
    };
    put("opencode.window.ab12.dat", "prompt-history", Some("\"/session/ses_wrong\""));
    set_windows("[\"ab12\"]");
    set_url("ab12", Some("\"/server/example/session/ses_one\""));
    assert_eq!(scan(&data_home), ["ses_one"]);
    fs::write(&comm, "other").unwrap();
    // The kept scan, then a new one.
    assert_eq!(sessions(&data_home), ["ses_one"]);
    assert_eq!(scan(&data_home), none);
    fs::write(&comm, "opencode-rune").unwrap();
    assert_eq!(scan("relative"), ["ses_one"]);
    set_windows("[\"ab12\",\"other\"]");
    assert_eq!(scan("relative"), ["ses_one"]);
    let long = |id: &str, size: usize| format!("\"{}/session/{id}\"", "x".repeat(size));
    for value in [Some("\"/server/x/home\""), Some("bad"), None, Some("42"), Some(&long("ses_two", 4096))] {
        set_url("other", value);
        assert_eq!(scan("relative"), ["ses_one"], "{value:?}");
    }
    let many = format!("[{}]", ["\"ab12\""; 17].join(","));
    for value in ["bad", "[\"bad-id\"]", &many] {
        set_windows(value);
        assert_eq!(scan("relative"), none, "{value}");
    }
    set_windows("[\"ab12\"]");
    for value in ["bad", "\"/session/ses_one?x\"", &long("ses_one", 4096)] {
        set_url("ab12", Some(value));
        assert_eq!(scan("relative"), none, "{value}");
    }
}

/// Not a test of the baseline: its `typeof value === 'string'` refuses a BLOB.
#[cfg(target_os = "linux")]
#[test]
fn a_blob_in_the_ui_store_gives_no_session() {
    let _one = ONE_SCAN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let list = "'[\"a1\"]'";
    let url = "'\"/x/session/ses_1\"'";
    let blob = |text: &str| format!("CAST({text} AS BLOB)");
    for (windows, last_url, wanted) in [
        (list.to_owned(), url.to_owned(), vec!["ses_1"]),
        (blob(list), url.to_owned(), vec![]),
        (list.to_owned(), blob(url), vec![]),
        (blob(list), blob(url), vec![]),
    ] {
        let temp = TempDir::new().unwrap();
        let proc_dir = temp.path().to_str().unwrap();
        fs::create_dir_all(at(proc_dir, "42")).unwrap();
        fs::write(at(proc_dir, "42/comm"), "opencode-rune\n").unwrap();
        fs::create_dir_all(at(proc_dir, "data/rune-opencode")).unwrap();
        let database = rusqlite::Connection::open(at(proc_dir, "data/rune-opencode/opencode.sqlite")).unwrap();
        let sql = format!(
            "CREATE TABLE state(name TEXT, key TEXT, value TEXT, PRIMARY KEY(name,key));
             INSERT INTO state VALUES('opencode.settings', 'windowIds', {windows}),
               ('opencode.window.a1.dat', 'lastActiveUrl', {last_url});"
        );
        database.execute_batch(&sql).unwrap();
        let env = env(&[("XDG_DATA_HOME", &at(proc_dir, "data"))]);
        let found = open_code_rune_sessions(Linux, proc_dir, &env, proc_dir, NOW_MS);
        assert_eq!(found.iter().collect::<Vec<_>>(), wanted, "{sql}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_official_app_counts_only_with_its_bundled_cli_beside_it_and_each_running_app_adds_its_own_store() {
    let _one = ONE_SCAN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let temp = TempDir::new().unwrap();
    let (data_home, root) = (at(&temp, "data"), at(&temp, "root"));
    for (folder, id) in [("rune-opencode.stable", "ses_stable"), ("rune-opencode", "ses_dev")] {
        fs::create_dir_all(at(&data_home, folder)).unwrap();
        let database = rusqlite::Connection::open(at(&data_home, &format!("{folder}/opencode.sqlite"))).unwrap();
        let text = format!(
            "CREATE TABLE state(name TEXT, key TEXT, value TEXT, PRIMARY KEY(name,key));
             INSERT INTO state VALUES('opencode.settings', 'windowIds', '[\"w1\"]'),
               ('opencode.window.w1.dat', 'lastActiveUrl', '\"/server/eA/session/{id}\"');"
        );
        database.execute_batch(&text).unwrap();
    }
    fs::create_dir_all(at(&root, "bin")).unwrap();
    let clock = AtomicI64::new(NOW_MS);
    // Each case has its own fake proc folder with these processes: PID, exe link, and comm.
    let scan = |name: &str, processes: &[(&str, &str, &str)]| {
        let proc_dir = at(&temp, name);
        for (pid, exe, comm) in processes {
            fs::create_dir_all(at(&proc_dir, pid)).unwrap();
            fs::write(at(&proc_dir, &format!("{pid}/comm")), comm).unwrap();
            if !exe.is_empty() {
                std::os::unix::fs::symlink(exe, at(&proc_dir, &format!("{pid}/exe"))).unwrap();
            }
        }
        let env = env(&[("XDG_DATA_HOME", &data_home)]);
        let now_ms = clock.fetch_add(5000, SeqCst);
        let found = open_code_rune_sessions(Linux, &proc_dir, &env, temp.path().to_str().unwrap(), now_ms);
        let mut found: Vec<String> = found.iter().cloned().collect();
        found.sort();
        found
    };
    let none: [&str; 0] = [];
    let app = at(&root, "bin/opencode");
    // The standalone CLI has the same exe path, but no `share/opencode/opencode-cli`.
    assert_eq!(scan("proc-standalone", &[("50", &app, "other\n")]), none);
    // The background server of the app outlives the window and never counts.
    let server = at(&data_home, "rune-opencode.stable/cli/x/opencode-cli");
    assert_eq!(scan("proc-server", &[("51", &server, "opencode-cli\n")]), none);
    // The stable app with its bundled CLI.
    let bundle = |slug: &str| {
        fs::create_dir_all(at(&root, &format!("share/{slug}"))).unwrap();
        fs::write(at(&root, &format!("share/{slug}/opencode-cli")), "").unwrap();
    };
    bundle("opencode");
    assert_eq!(scan("proc-stable", &[("50", &app, "other\n")]), ["ses_stable"]);
    // A replaced binary still counts.
    assert_eq!(scan("proc-deleted", &[("52", &format!("{app} (deleted)"), "other\n")]), ["ses_stable"]);
    bundle("opencode-dev");
    assert_eq!(scan("proc-dev", &[("53", &at(&root, "bin/opencode-dev"), "other\n")]), ["ses_dev"]);
    // The stable app and the old Rune are both live: both stores.
    let both = [("50", &*app, "other\n"), ("60", "", "opencode-rune\n")];
    assert_eq!(scan("proc-both", &both), ["ses_dev", "ses_stable"]);
    // A broken stable store gives no IDs for that store only.
    fs::write(at(&data_home, "rune-opencode.stable/opencode.sqlite"), "not a database").unwrap();
    assert_eq!(scan("proc-both", &[]), ["ses_dev"]);
}

/// One open with a fake opener: its result, and each call as the program with its arguments.
fn open(
    run_open: impl Fn(
        &(dyn Fn(&str, &[&str], &OpenerOptions) -> Result<(), OpenError> + Sync),
    ) -> Result<&'static str, OpenError>,
) -> (Result<&'static str, OpenError>, Vec<Vec<String>>) {
    let calls = Mutex::new(Vec::new());
    let result = run_open(&|command, args, options| {
        assert_eq!(options.timeout.unwrap().as_millis(), 5000);
        assert_eq!(options.activation_token, "");
        calls.lock().unwrap().push([&[command], args].concat().iter().map(|part| (*part).to_owned()).collect());
        Ok(())
    });
    (result, calls.into_inner().unwrap())
}

#[test]
fn the_open_runs_xdg_open_with_exactly_the_link_as_one_argv_item_and_refuses_every_other_link() {
    let rune =
        |id: &str, scheme: &str, platform: Platform| open(|run| open_thread_in_rune(id, scheme, platform, run, ""));
    for scheme in RUNE_SCHEMES {
        let (result, calls) = rune("ses_open", scheme, Linux);
        assert_eq!(result, Ok("opencode-rune"));
        assert_eq!(calls, [["xdg-open", &format!("{scheme}://session?id=ses_open")]]);
    }
    // A percent-encoded ID stays one argv item.
    assert_eq!(rune("a b/c", "opencode-rune", Linux).1, [["xdg-open", "opencode-rune://session?id=a%20b%2Fc"]]);
    let long = "a".repeat(257);
    for (scheme, id) in [
        ("opencodex", "ses_a"),
        ("opencode-rune-x", "ses_a"),
        ("", "ses_a"),
        ("opencode-rune", ""),
        ("opencode-rune", &long),
        ("opencode", ""),
    ] {
        let (result, calls) = rune(id, scheme, Linux);
        assert_eq!(result.unwrap_err().to_string(), "OpenCode cannot open one session from a link.");
        assert!(calls.is_empty());
    }
    let link = "opencode-rune://session?id=ses_open";
    assert_eq!(rune("ses_open", "opencode-rune", MacOs).1, [["open", link]]);
    assert_eq!(rune("ses_open", "opencode-rune", Windows).1, [["cmd", "/c", "start", "", link]]);
}

#[test]
fn a_codex_row_keeps_its_own_opener_with_no_rune_change() {
    let link = "codex://threads/00000000-0000-4000-8000-000000000000";
    let (result, calls) = open(|run| open_thread_in_codex(link, Linux, run, ""));
    assert_eq!(result, Ok("codex-deeplink"));
    assert_eq!(calls, [["xdg-open", link]]);
    let (result, calls) = open(|run| open_thread_in_codex("", Linux, run, ""));
    assert_eq!(result.unwrap_err().to_string(), "Thread is missing a Codex deep link");
    assert!(calls.is_empty());
}
