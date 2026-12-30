//! `SystemWatch` with real folders: the same events as `fs.watch` of Node.js, and the snapshot that follows them. The tests wait for the event itself.

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use asb_core::path;
use asb_core::platform::{Env, Platform};
use asb_engine::board::Board;
use asb_engine::snapshot::{Snapshot, SnapshotOptions};
use asb_engine::watchers::{FileWatch as _, SystemWatch, WatchedPath};
#[cfg(windows)]
use asb_engine::watchers::{OnEvent, WatchEvent};
use tempfile::TempDir;

type Events = Rc<RefCell<Vec<String>>>;

fn run<T>(test: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(test))
}

async fn until(what: &str, is_done: impl Fn() -> bool) {
    let wait = async {
        while !is_done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), wait).await.unwrap_or_else(|_| panic!("no {what}"));
}

/// `<label> <kind> <name>` of each event.
#[cfg(windows)]
fn logged(events: &Events, label: &str) -> OnEvent {
    let (events, label) = (events.clone(), label.to_owned());
    Rc::new(move |event| {
        let (kind, name) = match event {
            WatchEvent::Change(name) => ("change", name),
            WatchEvent::Rename(name) => ("rename", name),
            WatchEvent::Failed => ("failed", None),
        };
        events.borrow_mut().push(format!("{label} {kind} {}", name.as_deref().unwrap_or("null")));
    })
}

/// An open app can use all inotify instances of the user. Then the system gives no watch, and there is nothing to test.
fn has_watches(system: &SystemWatch, folder: &TempDir) -> bool {
    match system.watch(folder.path().to_str().unwrap(), false, Rc::new(|_| {})) {
        Ok(_) => true,
        Err(error) if cfg!(unix) && matches!(error.raw_os_error(), Some(24 | 28)) => {
            eprintln!("skipped, the inotify limit is reached: {error}");
            false
        }
        Err(error) => panic!("{error}"),
    }
}

/// `real linux watches follow a new directory, a file written into it at once, and a replaced root`, on Windows too.
#[test]
fn real_watches_follow_a_new_directory_a_file_written_into_it_at_once_and_a_replaced_root() {
    run(async {
        let folder = TempDir::new().unwrap();
        // The short names of Windows are not the names of the events.
        let home = fs::canonicalize(folder.path()).unwrap().to_str().unwrap().trim_start_matches(r"\\?\").to_owned();
        let root = path::join(&[&home, "sessions"]);
        fs::create_dir_all(path::join(&[&root, "a", "b"])).unwrap();
        let system = Rc::<SystemWatch>::default();
        if !has_watches(&system, &folder) {
            return;
        }
        let load = Rc::new(|_| -> asb_engine::usage::LocalFuture<_> { Box::pin(async { Ok(Board::default()) }) });
        let mut options = SnapshotOptions::new(&Env::new(), system, Arc::new(|| 1_791_381_600_000), load);
        let watched = WatchedPath {
            path: root.clone(),
            source: Some("codex"),
            recursive: true,
            optional: false,
            accepts: Rc::new(|_, _| true),
        };
        options.watch_paths = Some(Rc::new(move || {
            let paths = vec![watched.clone()];
            Box::pin(async { Ok(paths) })
        }));
        options.debounce_ms = 1.0;
        options.platform = Platform::CURRENT;
        let hints = Events::default();
        let log = hints.clone();
        // A scan calls this after the watches are up to date.
        options.source_changed = Box::new(move |_, change| log.borrow_mut().push(change.file_path.clone()));
        let snapshot = Snapshot::new(options);
        snapshot.start();
        // Until all folders have a watch, the engine scans each 5 s.
        until("full watch coverage", || snapshot.activity().timers[2].is_some_and(|left| left.as_secs() > 5)).await;
        let saw = async |parts: &[&str]| {
            let file = path::join(&[&[&*root], parts].concat());
            until(&file, || hints.borrow().contains(&file)).await;
            hints.take();
        };
        let created = path::join(&[&root, "2026"]);
        fs::create_dir(&created).unwrap();
        fs::write(path::join(&[&created, "rollout-early.jsonl"]), "{}\n").unwrap();
        saw(&["2026"]).await;
        fs::write(path::join(&[&created, "rollout-late.jsonl"]), "{}\n").unwrap();
        saw(&["2026", "rollout-late.jsonl"]).await;
        fs::remove_dir_all(&created).unwrap();
        saw(&["2026"]).await;
        // Windows does not move a folder with an open watch of a folder below it.
        if cfg!(unix) {
            fs::rename(&root, format!("{root}-old")).unwrap();
            fs::create_dir(&root).unwrap();
            saw(&["sessions"]).await;
            fs::write(path::join(&[&root, "rollout-new-root.jsonl"]), "{}\n").unwrap();
            saw(&["rollout-new-root.jsonl"]).await;
        }
        snapshot.close();
        assert_eq!(snapshot.activity().timers, [None; 4]);
    });
}

/// The names of a watch of a whole tree of Windows have the path below the watched folder.
#[cfg(windows)]
#[test]
fn a_recursive_watch_of_windows_reports_the_files_of_all_folders_below() {
    run(async {
        let folder = TempDir::new().unwrap();
        fs::create_dir(folder.path().join("sub")).unwrap();
        let (system, events) = (SystemWatch, Events::default());
        let has = |event: &str| events.borrow().iter().any(|seen| seen == event);
        let watch = system.watch(folder.path().to_str().unwrap(), true, logged(&events, "all")).unwrap();
        fs::write(folder.path().join("a"), "x").unwrap();
        until("new file", || has("all rename a") && has("all change a")).await;
        fs::write(folder.path().join("sub").join("deep"), "x").unwrap();
        until("file below", || has(r"all rename sub\deep") && has(r"all change sub\deep")).await;
        fs::rename(folder.path().join("a"), folder.path().join("b")).unwrap();
        until("new name", || has("all rename b")).await;
        fs::remove_file(folder.path().join("b")).unwrap();
        drop(watch);
        events.take();
        fs::write(folder.path().join("late"), "x").unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(events.take(), [""; 0]);
    });
}

/// Two watches of one folder are one watch of the system. It ends with the last one.
#[cfg(target_os = "linux")]
#[test]
fn an_ended_watch_leaves_the_system() {
    use std::os::unix::fs::MetadataExt as _;

    run(async {
        let folder = TempDir::new().unwrap();
        let system = SystemWatch::default();
        if !has_watches(&system, &folder) {
            return;
        }
        let watched = folder.path().join("watched");
        fs::create_dir(&watched).unwrap();
        let inode = format!(" ino:{:x} ", fs::metadata(&watched).unwrap().ino());
        let count = || {
            let files = asb_core::folder::read_dir_sorted("/proc/self/fdinfo").unwrap().into_iter();
            let texts = files
                .filter_map(|file| fs::read_to_string(format!("/proc/self/fdinfo/{file}")).ok())
                .collect::<String>();
            texts.lines().filter(|line| line.starts_with("inotify wd:") && line.contains(&inode)).count()
        };
        let watch = || system.watch(watched.to_str().unwrap(), false, Rc::new(|_| {})).unwrap();
        let (one, two) = (watch(), watch());
        assert_eq!(count(), 1);
        drop(one);
        assert_eq!(count(), 1);
        drop(two);
        assert_eq!(count(), 0);
    });
}
