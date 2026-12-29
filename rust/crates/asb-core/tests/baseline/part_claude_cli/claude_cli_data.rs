//! `test/claude-cli-data.test.mjs`. The state, the reason, and the refresh time of a row are in 2A: here the tests check the fields of the
//! thread that give them.

use std::collections::HashSet;
use std::fs;
use std::sync::Arc;

use asb_core::claude::cli::CliLoad;
use asb_core::claude::remote::ClaudeSources;
use asb_core::platform::Platform;
use asb_core::reader::{FileScan, Loaded, ProviderStatus, SourceReader as _};
use asb_core::thread::Thread;
use serde_json::{Value, json};

use super::cache::write_in_folder;
use crate::part_claude::fixture::*;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const DESKTOP_ID: &str = "local_00000000-0000-4000-8000-000000000001";

fn file_of(id: &str) -> String {
    format!("projects/project/{id}.jsonl")
}

/// The prompt of a CLI session, with text that no title may have.
fn cli_prompt(offset: i64, entrypoint: &str) -> Value {
    let message = json!({ "role": "user", "content": "Secret prompt text" });
    event("user", offset, json!({ "cwd": "/work/cli", "entrypoint": entrypoint, "message": message }))
}

/// A turn that ended 50 s before `-age_ms`, which is the file time.
fn finished(fixture: &Fixture, id: &str, age_ms: i64) {
    write_turn(fixture, id, "cli", &json!([]), age_ms);
}

fn write_turn(fixture: &Fixture, id: &str, entrypoint: &str, before: &Value, age_ms: i64) {
    let records = json!([before, cli_prompt(-age_ms - 60_000, entrypoint), end(-age_ms - 50_000)]);
    write_in_folder(&fixture.path(&file_of(id)), || fixture.write(&file_of(id), jsonl(&records)));
    fixture.set_time(&file_of(id), ms(-age_ms));
}

/// A task that is still open since `open_ms`.
#[cfg(target_os = "linux")]
fn opened(fixture: &Fixture, id: &str, open_ms: i64) {
    fixture.write(&file_of(id), jsonl(&cli_prompt(-open_ms, "cli")));
    fixture.set_time(&file_of(id), NOW);
}

fn load_with(fixture: &Fixture, scan: &FileScan, now_ms: f64, platform: Platform, desktop: &[&str]) -> Loaded {
    let desktop_session_ids: HashSet<String> = desktop.iter().map(|id| (*id).to_owned()).collect();
    let mut load = CliLoad::new(&fixture.source, &desktop_session_ids, scan, now_ms);
    load.platform = platform;
    fixture.reader.load_cli_threads(&load)
}

fn load(fixture: &Fixture) -> Vec<Arc<Thread>> {
    load_with(fixture, &FileScan::untrusted(), NOW, Platform::CURRENT, &[]).threads
}

fn thread(threads: &[Arc<Thread>], id: &str) -> Arc<Thread> {
    threads.iter().find(|thread| thread.external_id == id).unwrap().clone()
}

fn ids(threads: &[Arc<Thread>]) -> Vec<&str> {
    let mut ids: Vec<&str> = threads.iter().map(|thread| thread.external_id.as_str()).collect();
    ids.sort_unstable();
    ids
}

/// The rows of the whole source, with the caches of the fixture.
fn load_source(fixture: &Fixture, scan: &FileScan) -> Loaded {
    let sources = ClaudeSources { local: fixture.reader.clone(), ..ClaudeSources::default() };
    sources.load(&fixture.source, scan, NOW as i64).unwrap()
}

#[cfg(target_os = "linux")]
fn record(fixture: &Fixture, peer: &Peer, fields: Value) {
    let cli = json!({
        "hostSessionId": null, "name": "", "cwd": "/work/live", "entrypoint": "cli", "kind": "interactive",
        "startedAt": ms(-120_000),
    });
    peer.write(fixture, with(cli, fields));
}

#[cfg(target_os = "linux")]
#[test]
fn claude_cli_rows_come_from_live_registry_records_and_recent_cli_transcripts_only() {
    let fixture = Fixture::new();
    let [first, second, third] = std::array::from_fn(|_| Peer::new());
    finished(&fixture, "live-with-transcript", 0);
    let named = json!({ "sessionId": "live-with-transcript", "name": "Registry name" });
    record(&fixture, &first, with(named.clone(), json!({ "bridgeSessionId": "session_01Bridge" })));
    record(&fixture, &second, json!({ "sessionId": "live-without-transcript" }));
    let desktop = json!({ "sessionId": "live-desktop", "name": "Desktop", "entrypoint": "claude-desktop" });
    record(&fixture, &third, desktop);
    finished(&fixture, "recent-cli", DAY_MS);
    finished(&fixture, "old-cli", 8 * DAY_MS);
    finished(&fixture, "desktop-owned", 0);
    write_turn(&fixture, "sdk-session", "sdk-ts", &json!([]), 0);
    let child = with(cli_prompt(-1000, "cli"), json!({ "isSidechain": true }));
    fixture.write("projects/project/recent-cli/subagents/agent-child.jsonl", jsonl(&child));
    let threads = load_with(&fixture, &FileScan::untrusted(), NOW, Platform::CURRENT, &["desktop-owned"]).threads;
    assert_eq!(ids(&threads), ["live-with-transcript", "live-without-transcript", "recent-cli"]);
    let live = thread(&threads, "live-with-transcript");
    let texts = [&live.id, &live.provider, &live.provider_label, &live.source, &live.surface, &live.title, &live.cwd];
    let wanted = [
        "cli:live-with-transcript",
        "claude-desktop-code",
        "Claude Code CLI",
        "claude-cli",
        "cli",
        "Registry name",
        "/work/live",
    ];
    assert_eq!(texts, wanted);
    assert_eq!([&live.project_name, &live.cli_session_id], ["live", "live-with-transcript"]);
    assert_eq!((live.can_open, live.cli_no_transcript), (false, false));
    assert_eq!(live.bridge_session_ids, ["session_01Bridge"]);
    let empty = thread(&threads, "live-without-transcript");
    assert!(empty.cli_no_transcript);
    assert_eq!([&empty.cwd, &empty.title], ["/work/live", "Claude Code session live-wit"]);
    let recent = thread(&threads, "recent-cli");
    assert_eq!((recent.cwd.as_str(), recent.embedded_subagent_count), ("/work/cli", 1));
    assert!(recent.bridge_session_ids.is_empty());
    assert!(threads.iter().all(|thread| !thread.title.contains("Secret prompt")));
    // A live old transcript still shows; a registry `waiting` record gives Waiting after the 10 s grace.
    finished(&fixture, "live-with-transcript", 9 * DAY_MS);
    let waits = |offset: i64| {
        let wait = json!({ "status": "waiting", "waitingFor": "permission prompt", "statusUpdatedAt": ms(offset) });
        record(&fixture, &first, with(named.clone(), wait));
        thread(&load(&fixture), "live-with-transcript").awaiting_permission
    };
    assert_eq!([waits(-1000), waits(-10_000)], [false, true]);
}

#[test]
fn claude_cli_recent_lists_use_the_last_turn_not_a_recently_touched_file() {
    let fixture = Fixture::new();
    finished(&fixture, "touched-old", 8 * DAY_MS);
    fixture.set_time(&file_of("touched-old"), NOW);
    finished(&fixture, "recent-turn", DAY_MS);
    assert_eq!(ids(&load(&fixture)), ["recent-turn"]);
}

#[cfg(target_os = "linux")]
#[test]
fn claude_cli_live_records_keep_old_turns_with_recently_touched_files() {
    let fixture = Fixture::new();
    for id in ["live-old", "not-live-old"] {
        finished(&fixture, id, 8 * DAY_MS);
        fixture.set_time(&file_of(id), NOW);
    }
    let peer = Peer::new();
    record(&fixture, &peer, json!({ "sessionId": "live-old" }));
    let threads = load(&fixture);
    assert_eq!(ids(&threads), ["live-old"]);
    assert_eq!(threads[0].updated_at_ms, ms(-8 * DAY_MS - 50_000));
}

#[cfg(target_os = "linux")]
#[test]
fn claude_cli_titles_use_the_registry_name_then_the_title_records_then_a_fallback_never_prompt_text() {
    let fixture = Fixture::new();
    let custom = |title: Value| json!({ "type": "custom-title", "customTitle": title, "sessionId": "x" });
    let agent = |name: &str| json!({ "type": "agent-name", "agentName": name, "sessionId": "x" });
    let write = |id: &str, titles: Value| write_turn(&fixture, id, "cli", &titles, 0);
    write("named", custom("Custom".into()));
    let peer = Peer::new();
    record(&fixture, &peer, json!({ "sessionId": "named", "name": "  Registry\n  name " }));
    write("custom", json!([custom("First".into()), agent("Agent"), custom("Last custom".into())]));
    write("agent", json!([agent("Agent name"), custom(42.into())]));
    write("0123456789-fallback", json!([]));
    let threads = load(&fixture);
    let titles = ["named", "custom", "agent", "0123456789-fallback"].map(|id| thread(&threads, id).title.clone());
    assert_eq!(titles, ["Registry name", "Last custom", "Agent name", "Claude Code session 01234567"]);
}

#[test]
fn claude_cli_rows_keep_the_500_newest_transcripts() {
    let fixture = Fixture::new();
    for index in 0..501 {
        finished(&fixture, &format!("session-{index:03}"), (index + 1) * 60_000);
    }
    let threads = load(&fixture);
    assert_eq!(threads.len(), 500);
    let ids = ids(&threads);
    assert!(!ids.contains(&"session-500") && ids.contains(&"session-499"));
}

#[test]
fn the_claude_source_adds_cli_rows_after_the_desktop_rows_and_keeps_desktop_transcripts_as_desktop_rows() {
    let fixture = Fixture::new();
    for id in ["cli-only", "desktop-cli", "desktop-prior"] {
        finished(&fixture, id, 0);
    }
    // No app folder: the CLI rows load with no warning.
    let check_no_desktop = || {
        let loaded = load_source(&fixture, &FileScan::untrusted());
        assert_eq!(ids(&loaded.threads), ["cli-only", "desktop-cli", "desktop-prior"]);
        assert_eq!((loaded.provider.status, loaded.provider.message.as_str()), (ProviderStatus::Desktop, ""));
    };
    check_no_desktop();
    fs::create_dir(&fixture.source.data_dir).unwrap();
    check_no_desktop();
    let session = json!({
        "sessionId": DESKTOP_ID, "cliSessionId": "desktop-cli", "priorCliSessionIds": ["desktop-prior"],
        "title": "Desktop chat", "lastActivityAt": ms(-1000),
    });
    fixture.write(&format!("Claude/claude-code-sessions/{DESKTOP_ID}.json"), session.to_string());
    let merged = load_source(&fixture, &FileScan::untrusted()).threads;
    let rows: Vec<_> = merged.iter().map(|thread| (thread.source.as_str(), thread.external_id.as_str())).collect();
    assert_eq!(rows, [("claude-desktop-code", DESKTOP_ID), ("claude-cli", "cli-only")]);
}

#[test]
fn a_desktop_read_failure_other_than_enoent_keeps_a_warning_with_cli_rows() {
    let fixture = Fixture { strict: true, ..Fixture::new() };
    finished(&fixture, "cli-only", 0);
    // stat succeeds on the file, but the directory read fails with ENOTDIR.
    fixture.write("Claude/claude-code-sessions", "synthetic");
    let desktop = fixture.load_all(NOW);
    assert_eq!((desktop.provider.status, desktop.provider.metadata_read_errors), (ProviderStatus::Error, Some(1)));
    assert!(desktop.threads.is_empty());
    let merged = load_source(&fixture, &FileScan::untrusted());
    assert_eq!(merged.provider.status, ProviderStatus::Warning);
    assert_eq!((merged.threads[0].source.as_str(), ids(&merged.threads)), ("claude-cli", vec!["cli-only"]));
}

/// `source-options` of the baseline: a trusted scan does not look at the app folder again, also after a full scan that failed.
#[cfg(unix)]
#[test]
fn a_trusted_scan_keeps_the_rows_when_the_app_folder_cannot_be_reached_and_a_full_scan_gives_the_error() {
    if rustix::process::getuid().is_root() {
        return;
    }
    let mut fixture = Fixture::new();
    fixture.source.data_dir = fixture.path("app/Claude");
    let session = json!({ "sessionId": DESKTOP_ID, "title": "Desktop chat", "lastActivityAt": ms(-1000) });
    fixture.write(&format!("app/Claude/claude-code-sessions/{DESKTOP_ID}.json"), session.to_string());
    fs::create_dir_all(fixture.path("app/Claude/Cache/Cache_Data")).unwrap();
    fs::create_dir(fixture.path("projects")).unwrap();
    let sources = ClaudeSources::default();
    let load = |scan: &FileScan| sources.load(&fixture.source, scan, NOW as i64);
    let first = load(&FileScan::untrusted()).unwrap();
    assert_eq!(ids(&first.threads), [DESKTOP_ID]);
    let set_mode = |mode: u32| asb_core::safe_file::set_mode(fixture.path("app"), mode).unwrap();
    set_mode(0);
    let results = [(); 2].map(|()| (load(&fixture.trusted_scan(&[])), load(&FileScan::untrusted())));
    set_mode(0o700);
    for (trusted, full) in results {
        assert_eq!(trusted.unwrap(), first);
        assert_eq!(full.unwrap_err().code.as_deref(), Some("EACCES"));
    }
    // A change in the sessions folder ends the trust, and so does a source that was away, but not one that was off.
    fs::remove_dir_all(&fixture.source.data_dir).unwrap();
    fs::write(&fixture.source.data_dir, "no folder").unwrap();
    assert_eq!(load(&fixture.trusted_scan(&[])).unwrap(), first);
    let error = load(&fixture.trusted_scan(&["app/Claude/claude-code-sessions"])).unwrap_err();
    assert_eq!(error.message, "The source path is not a directory.");
    sources.retain_sources(&[]);
    assert_eq!(load(&fixture.trusted_scan(&[])).unwrap(), first);
    sources.retain_kept_loads(&[]);
    assert_eq!(load(&fixture.trusted_scan(&[])).unwrap_err(), error);
}

/// The baseline test also slows the read of one folder. Here the folders come in the order of their names, so the old copy is once the
/// first and once the last one.
#[test]
fn a_claude_cli_session_with_a_transcript_copy_in_more_than_one_project_folder_gives_one_row_from_the_newest_copy() {
    for [old, current] in [["a-old", "z-new"], ["z-old", "a-new"]] {
        let fixture = Fixture::new();
        for (folder, title, age_ms) in [(old, "Old copy", 60_000), (current, "Current copy", 1000)] {
            let file = format!("projects/{folder}/moved.jsonl");
            let title = json!({ "type": "custom-title", "customTitle": title });
            fixture.write(&file, jsonl(&json!([title, cli_prompt(-age_ms, "cli")])));
            fixture.set_time(&file, ms(-age_ms));
        }
        let threads = load(&fixture);
        assert_eq!(ids(&threads), ["moved"]);
        assert_eq!(threads[0].title, "Current copy");
    }
}

/// In the baseline, the last read file wins, so a backup folder in a project folder can hide the session. Here it never does.
#[test]
fn a_backup_copy_of_a_transcript_in_a_subfolder_does_not_hide_the_session() {
    let fixture = Fixture::new();
    let write = |file: &str, title: &str| {
        let title = json!({ "type": "custom-title", "customTitle": title });
        fixture.write(file, jsonl(&json!([title, cli_prompt(-1000, "cli")])));
    };
    let titles = || {
        let threads = load(&fixture);
        let mut titles: Vec<_> = threads.iter().map(|thread| thread.title.clone()).collect();
        titles.sort_unstable();
        titles
    };
    for folder in ["a-backup", "z/backup"] {
        write(&format!("projects/project/{folder}/saved.jsonl"), "Backup");
    }
    // A file in a deeper folder alone is no session of its own.
    assert!(titles().is_empty());
    write("projects/project/saved.jsonl", "Session");
    assert_eq!(titles(), ["Session"]);
    // The app moved the session into another project folder.
    write("projects/moved/saved.jsonl", "Moved session");
    fixture.set_time("projects/project/saved.jsonl", ms(-60_000));
    fixture.set_time("projects/moved/saved.jsonl", ms(-1000));
    assert_eq!(titles(), ["Moved session"]);
    // The desktop row reads the transcript of the session too.
    std::fs::remove_dir_all(fixture.path("projects/moved")).unwrap();
    fixture.write("projects/project/a-backup/saved.jsonl", jsonl(&json!([cli_prompt(-1000, "cli")])));
    fixture.write("projects/project/saved.jsonl", jsonl(&json!([cli_prompt(-1000, "cli"), end(-500)])));
    fixture.session("one", json!({ "cliSessionId": "saved" }));
    assert_eq!(fixture.load().lifecycle_running, Some(false));
}

#[cfg(target_os = "linux")]
#[test]
fn claude_cli_rows_keep_the_time_of_the_last_turn_when_a_resume_writes_records_with_no_turn() {
    let fixture = Fixture::new();
    finished(&fixture, "resumed", DAY_MS);
    let turn_at_ms = ms(-DAY_MS - 50_000);
    let row_time = || thread(&load(&fixture), "resumed").updated_at_ms;
    assert_eq!(row_time(), turn_at_ms);
    // A resume appends records with no turn: some have a new timestamp, and the file time is new.
    let file = file_of("resumed");
    let resume = json!([
        event("attachment", -1000, json!({ "attachment": { "type": "hook_success" } })),
        event("queue-operation", -1000, json!({ "operation": "enqueue" })),
        { "type": "last-prompt", "sessionId": "resumed" },
    ]);
    fixture.append_records(&file, &resume);
    fixture.set_time(&file, NOW);
    let [peer, other] = std::array::from_fn(|_| Peer::new());
    record(&fixture, &peer, json!({ "sessionId": "resumed", "startedAt": ms(-500) }));
    assert_eq!(row_time(), turn_at_ms, "the file time, the new records, and the process start do not count");
    // A new turn is activity.
    fixture.append_records(&file, &prompt(-100));
    assert_eq!(row_time(), ms(-100));
    // A live session with no transcript has only its start.
    record(&fixture, &other, json!({ "sessionId": "fresh", "startedAt": ms(-5000) }));
    let fresh = thread(&load(&fixture), "fresh");
    assert_eq!((fresh.cli_no_transcript, fresh.updated_at_ms), (true, ms(-5000)));
}

/// Unknown is `cli_process_ended`, and the fast scan is `lifecycle_running` without it.
#[cfg(target_os = "linux")]
#[test]
fn a_claude_cli_card_with_an_open_task_shows_unknown_when_no_live_process_has_its_session_and_the_fast_scan_stops() {
    let fixture = Fixture::new();
    for id in ["dead", "alive", "desktop-process"] {
        opened(&fixture, id, 60_000);
    }
    opened(&fixture, "fresh", 2_000);
    finished(&fixture, "closed", 0);
    let [first, second, mut gone] = std::array::from_fn(|_| Peer::new());
    record(&fixture, &first, json!({ "sessionId": "alive" }));
    // A live process of another entrypoint still runs the session, so it is not an ended process.
    record(&fixture, &second, json!({ "sessionId": "desktop-process", "entrypoint": "claude-desktop" }));
    // A record of a process that is gone is not a live record.
    record(&fixture, &gone, json!({ "sessionId": "dead" }));
    gone.end();
    let check = |id: &str, platform: Platform| {
        let row = thread(&load_with(&fixture, &FileScan::untrusted(), NOW, platform, &[]).threads, id);
        (row.lifecycle_running, row.cli_process_ended, row.cli_process_check_at_ms)
    };
    assert_eq!(check("dead", Platform::Linux), (WORKING, true, 0.0));
    assert_eq!(check("alive", Platform::Linux), (WORKING, false, 0.0));
    assert_eq!(check("desktop-process", Platform::Linux), (WORKING, false, 0.0));
    // A turn of the last seconds can come before the registry record that names its session.
    assert_eq!(check("fresh", Platform::Linux), (WORKING, false, ms(8_000)));
    // No open task: the card stays Idle, with or without a process.
    assert_eq!(check("closed", Platform::Linux), (IDLE, false, 0.0));
    // Another system has no registry reader, so it keeps the state of the transcript.
    assert_eq!(check("dead", Platform::MacOs), (WORKING, false, 0.0));
    // The same transcript with no registry folder (an old CLI) keeps its state.
    fs::remove_dir_all(fixture.path("sessions")).unwrap();
    assert_eq!(check("dead", Platform::Linux), (WORKING, false, 0.0));
}

#[test]
fn on_windows_the_cli_cards_read_the_live_registry_a_permission_wait_shows_after_its_grace_and_an_open_task_with_no_live_record_ends_the_process()
 {
    const SESSION: &str = "cccccccc-dddd-4eee-8fff-000000000000";
    let fixture = Fixture::new();
    fixture.write(&file_of(SESSION), jsonl(&json!([cli_prompt(-60_000, "cli"), open_call(-30_000, "tool", "Bash")])));
    fixture.set_time(&file_of(SESSION), NOW);
    let pid = std::process::id();
    let file = format!("sessions/{pid}.json");
    let record = json!({
        "pid": pid, "procStart": "133000000000000000", "name": "synthetic-cli", "sessionId": SESSION,
        "entrypoint": "cli", "status": "waiting", "waitingFor": "permission prompt",
        "statusUpdatedAt": ms(-20_000), "startedAt": ms(-120_000),
    });
    fixture.write(&file, record.to_string());
    // On a Linux runner the pipe list cannot be read, so the PID rule applies.
    let card = |offset: i64| {
        let loaded = load_with(&fixture, &FileScan::untrusted(), ms(offset), Platform::Windows, &[]);
        thread(&loaded.threads, SESSION)
    };
    assert!(!card(-10_001).awaiting_permission);
    assert!(card(-10_000).awaiting_permission);
    fs::remove_file(fixture.path(&file)).unwrap();
    assert!(card(0).cli_process_ended);
}

#[cfg(target_os = "linux")]
#[test]
fn a_claude_cli_registry_that_cannot_be_read_does_not_end_the_open_tasks() {
    if rustix::process::getuid().is_root() {
        return;
    }
    let fixture = Fixture::new();
    opened(&fixture, "open", 60_000);
    let sessions = fixture.path("sessions");
    fs::create_dir(&sessions).unwrap();
    asb_core::safe_file::set_mode(&sessions, 0).unwrap();
    let threads = load(&fixture);
    asb_core::safe_file::set_mode(&sessions, 0o700).unwrap();
    assert_eq!((threads[0].lifecycle_running, threads[0].cli_process_ended), (WORKING, false));
}

/// The time of the record is in the future, so each read of the folder opens it again: the opens are the reads.
#[cfg(target_os = "linux")]
#[test]
fn a_dashboard_scan_shares_each_real_live_registry_folder_across_claude_sources_and_loaders() {
    let [first, second] = std::array::from_fn(|_| Fixture::new());
    for fixture in [&first, &second] {
        fs::create_dir_all(fixture.path("Claude/claude-code-sessions")).unwrap();
        fs::create_dir(fixture.path("projects")).unwrap();
    }
    let peer = Peer::new();
    record(&first, &peer, json!({ "sessionId": "shared-cli", "name": "Shared CLI" }));
    let registry = first.path("sessions");
    set_file_time(&first.path(&peer.file()), asb_core::js::now_ms() as f64 + 3_600_000.0);
    std::os::unix::fs::symlink(&registry, second.path("sessions")).unwrap();
    let opens = Opens::of(&registry);
    let sources = ClaudeSources::default();
    for _ in 0..2 {
        let scan = FileScan::untrusted();
        std::thread::scope(|scope| {
            for fixture in [&first, &second] {
                scope.spawn(|| {
                    let threads = sources.load(&fixture.source, &scan, NOW as i64).unwrap().threads;
                    let rows: Vec<_> =
                        threads.iter().map(|row| [&*row.external_id, &row.title, &row.surface]).collect();
                    assert_eq!(rows, [["shared-cli", "Shared CLI", "cli"]]);
                });
            }
        });
        assert_eq!(opens.count(), 1);
    }
}

/// The rows after a change that the watchers of a trusted scan did not report. The time goes back between the loads, so no kept load
/// gives the answer.
fn titles_after_a_change(is_trusted: bool) -> Vec<String> {
    let fixture = Fixture::new();
    for id in ["synthetic-root", "synthetic-copy"] {
        finished(&fixture, id, 0);
    }
    let copy = "projects/other-project/synthetic-copy.jsonl";
    fixture.write(copy, fs::read(fixture.path(&file_of("synthetic-copy"))).unwrap());
    fixture.set_time(copy, ms(-1000));
    let scan = || if is_trusted { fixture.trusted_scan(&[]) } else { FileScan::untrusted() };
    let titles = |now_ms: f64| {
        let threads = load_with(&fixture, &scan(), now_ms, Platform::CURRENT, &[]).threads;
        let mut titles: Vec<String> = threads.iter().map(|thread| thread.title.clone()).collect();
        titles.sort();
        titles
    };
    assert_eq!(titles(ms(1)).len(), 2);
    for file in [&file_of("synthetic-root"), copy] {
        fixture.append_records(file, &json!({ "type": "custom-title", "customTitle": "Changed" }));
        fixture.set_time(file, NOW);
    }
    finished(&fixture, "synthetic-new", 0);
    titles(NOW)
}

#[test]
fn claude_cli_file_scans_reuse_unchanged_project_and_root_stats() {
    assert_eq!(titles_after_a_change(true), ["Claude Code session syntheti"; 2]);
}

#[test]
fn claude_cli_file_scans_refresh_changed_project_and_root_stats() {
    let titles = titles_after_a_change(false);
    assert_eq!((titles.len(), titles[0].as_str()), (3, "Changed"));
}

/// The CLI loader does not see a transcript that comes after the check of the desktop loader, and the next scan does.
#[test]
fn one_scan_checks_each_claude_project_folder_once_for_the_desktop_and_the_cli_loaders_and_a_new_scan_checks_again() {
    let fixture = Fixture::new();
    fixture.session("one", json!({ "cliSessionId": "desktop-made-up", "title": "Made-up desktop task" }));
    write_turn(&fixture, "desktop-made-up", "claude-desktop", &json!([]), 0);
    finished(&fixture, "cli-made-up", 0);
    let scan = FileScan::untrusted();
    let cli = |scan: &FileScan| load_with(&fixture, scan, NOW, Platform::CURRENT, &["desktop-made-up"]).threads;
    assert_eq!(fixture.load_scan(&scan, NOW).threads.len(), 1);
    finished(&fixture, "cli-later", 0);
    assert_eq!(ids(&cli(&scan)), ["cli-made-up"]);
    assert_eq!(ids(&cli(&FileScan::untrusted())), ["cli-later", "cli-made-up"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_claude_cli_row_counts_the_background_shells_of_its_subagents_while_its_process_runs() {
    const SESSION: &str = "dddddddd-eeee-4fff-8000-111111111111";
    let fixture = Fixture::new();
    let root = json!([
        cli_prompt(-60_000, "cli"),
        agent_launch(-59_000, "kid"),
        end(-58_000),
        notice(-40_000, "kid", "completed"),
        end(-39_000),
    ]);
    fixture.write(&file_of(SESSION), jsonl(&root));
    fixture.set_time(&file_of(SESSION), NOW);
    let shell =
        "Command running in background with ID: kbash001. Output is being written to: /tmp/synthetic/kbash001.output";
    let content = json!([{ "type": "tool_result", "tool_use_id": "call-bash", "content": shell }]);
    let started = event("user", -50_000, json!({ "isSidechain": true, "message": { "content": content } }));
    let child = json!([message(-58_800), started, end(-41_000)]);
    fixture.write(&format!("projects/project/{SESSION}/subagents/agent-kid.jsonl"), jsonl(&child));
    let shells = || thread(&load(&fixture), SESSION).background_commands;
    assert_eq!(shells(), 0);
    let peer = Peer::new();
    record(&fixture, &peer, json!({ "sessionId": SESSION }));
    assert_eq!(shells(), 1);
}

/// `reader-claude.md` RCL-303: a write to a desktop transcript keeps the CLI rows, a new file or a write to a CLI transcript does not.
#[test]
fn a_kept_load_ignores_the_writes_to_desktop_transcripts() {
    let fixture = Fixture::new();
    finished(&fixture, "one", 0);
    let load = |changes: &[(&str, bool)]| {
        let changes = changes
            .iter()
            .map(|(part, index)| asb_core::reader::FileChange { file_path: fixture.path(part), index: *index });
        let state = asb_core::reader::WatchState {
            changes: changes.collect(),
            recursive: vec![fixture.source.cache_scope.clone()],
            ..Default::default()
        };
        let scan = FileScan::trusted(state, Platform::Linux);
        load_with(&fixture, &scan, NOW, Platform::Linux, &["desktop"]).threads
    };
    let first = load(&[]);
    let is_kept = |changes: &[(&str, bool)]| Arc::ptr_eq(&load(changes)[0], &first[0]);
    assert!(is_kept(&[("projects/project/desktop.jsonl", false)]));
    assert!(is_kept(&[("projects/project/desktop/subagents/agent-x.jsonl", false)]));
    let changed = ["projects/project/desktop.jsonl", "projects/project/one.jsonl"]
        .map(|part| load(&[(part, part.contains("desktop"))]));
    assert!(changed.iter().all(|threads| !Arc::ptr_eq(&threads[0], &first[0])));
}

#[test]
fn a_kept_load_ends_7_days_after_the_last_turn() {
    let fixture = Fixture::new();
    // The turn ended 50 s before the file time.
    finished(&fixture, "last-week", 7 * DAY_MS - 100_000);
    let count = |after_ms: f64| {
        load_with(&fixture, &fixture.trusted_scan(&[]), NOW + after_ms, Platform::Linux, &[]).threads.len()
    };
    assert_eq!([0.0, 50_000.0, 50_001.0].map(count), [1, 1, 0]);
}

/// Such a file is not in the last 7 days, so only a live process could show it.
#[cfg(target_os = "linux")]
#[test]
fn a_transcript_from_before_1970_gives_no_row_also_with_a_live_process() {
    let fixture = Fixture::new();
    let peer = Peer::new();
    finished(&fixture, "old", 0);
    record(&fixture, &peer, json!({ "sessionId": "old" }));
    assert_eq!(ids(&load(&fixture)), ["old"]);
    let file = fs::File::options().append(true).open(fixture.path(&file_of("old"))).unwrap();
    file.set_modified(std::time::UNIX_EPOCH - std::time::Duration::from_millis(1)).unwrap();
    assert!(load(&fixture).is_empty());
}
