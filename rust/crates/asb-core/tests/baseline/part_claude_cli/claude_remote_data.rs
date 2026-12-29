//! `test/claude-remote-data.test.mjs`. The board rows, their marks, and the open of a link are in 2A, so here the tests check the thread and
//! `claude_remote_status`.
//!
//! The port parses in the thread of the load, one body at a time, so the tests of the parser worker have no form here (its queue, its time
//! limit, its restart, and the event loop during a parse). `worker_parsing_matches_the_pure_parser...` is the tables `bodies` and `sizes` of
//! the oracle.

use std::fs;

use asb_core::claude::remote::{
    BodyKind, BodyOptions, ClaudeSources, RemoteLoad, claude_remote_deep_link, claude_remote_status,
    parse_claude_remote_body,
};
use asb_core::platform::Platform::Linux;
use asb_core::reader::{FileChange, FileScan, Loaded, ProviderStatus, ReaderSource, WatchState};
use asb_core::thread::Thread;
use serde_json::{Value, json};

use super::cache::*;
use crate::support::at;

const LOCAL_ID: &str = "local_123e4567-e89b-12d3-a456-426614174000";

fn state(thread: &Thread) -> &'static str {
    claude_remote_status(thread, NOW as f64).state
}

fn thread<'a>(load: &'a RemoteLoad, id: &str) -> &'a Thread {
    load.threads.iter().find(|thread| thread.external_id == id).unwrap()
}

fn sources(cache: &Cache) -> (ClaudeSources, ReaderSource) {
    let source = ReaderSource {
        data_dir: cache.app_dir().to_owned(),
        projects_dir: at(&cache.folder, "projects"),
        ..ReaderSource::default()
    };
    (ClaudeSources::default(), source)
}

fn load_source(cache: &Cache) -> Loaded {
    let (sources, source) = sources(cache);
    let scan = FileScan::untrusted();
    let load = asb_core::claude::desktop::DesktopLoad {
        platform: Linux,
        max_count: 5000,
        strict_metadata_read: true,
        ..asb_core::claude::desktop::DesktopLoad::new(&source, &scan, NOW as f64)
    };
    sources.load_threads(&load).unwrap()
}

/// A session file of the Claude app.
fn session(cache: &Cache, fields: &Value) {
    let folder = at(&cache.folder, "claude-code-sessions");
    fs::create_dir_all(&folder).unwrap();
    fs::write(at(folder, &format!("{}.json", fields["sessionId"].as_str().unwrap())), fields.to_string()).unwrap();
}

fn all_ids(loaded: &Loaded) -> Vec<&str> {
    let mut ids: Vec<&str> = loaded.threads.iter().map(|thread| thread.external_id.as_str()).collect();
    ids.sort_unstable();
    ids
}

#[test]
fn remote_parser_projects_metadata_follows_complete_sse_frames_and_bounds_id_routes() {
    let extra = json!({
        "config": { "sources": [
            { "type": "git", "url": "https://github.com/example/orchid.git" },
            { "type": "git", "url": "https://token@github.com/example/private.git" },
        ] },
        "participants": [{ "account_id": "forbidden-account" }],
        "external_metadata": { "pending_action": { "input": "forbidden-question" } },
    });
    let mut value = row("cse_01Safe", extra);
    let first = watch(std::slice::from_ref(&value), NOW);
    value["title"] = "Newest".into();
    let half = "event: changed\ndata: {\"id\":\"cse_01Safe\",\"title\":\"half-written\"";
    let body = gzip(format!("{first}{}{half}", frame("changed", &value, "")).as_bytes());
    let parsed = parse_claude_remote_body(&body, &BodyOptions::default()).unwrap();
    let session = parsed.records["cse_01Safe"].as_ref().unwrap();
    assert_eq!([&*session.title, &session.project_name], ["Newest", "orchid"]);
    assert_eq!(parsed.observed_at_ms, NOW as f64);
    assert!(!format!("{parsed:?}").contains("forbidden"));
    assert_eq!(claude_remote_deep_link("cse_01Safe"), "claude://code/cse_01Safe");
    let long = format!("cse_{}", "a".repeat(129));
    for id in ["local_legacy", "cse_x?prompt=bad", "session_/../new", &long, "https://example.com"] {
        assert_eq!(claude_remote_deep_link(id), "");
    }
    assert_eq!(parse_claude_remote_body(&vec![0; 8 * 1024 * 1024 + 1], &BodyOptions::default()), None);
    let bomb = gzip(&vec![b'a'; 17 * 1024 * 1024]);
    assert_eq!(parse_claude_remote_body(&bomb, &BodyOptions::default()), None);
}

#[test]
fn concurrent_remote_scans_agree() {
    let cache = Cache::new();
    cache.put(WATCH, &watch(&[row("cse_01Example", json!({}))], NOW), NOW);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| assert_eq!(cache.load(NOW).threads.len(), 1));
        }
    });
}

/// The entry is a pipe, so the scan waits in the middle of its work until this test closes the pipe. No other call waits for it (C-16).
#[cfg(target_os = "linux")]
#[test]
fn shutdown_cancels_a_scan_and_no_call_waits_for_its_reads() {
    use rustix::fs::{CWD, FileType, Mode, mknodat};
    let cache = Cache::new();
    for index in 0..12 {
        let body = watch(&[row(&format!("cse_{index}"), json!({}))], NOW);
        cache.put(&watch_after(NOW - index - 1), &body, NOW);
    }
    let pipe = cache.path(WATCH);
    mknodat(CWD, &pipe, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
    std::thread::scope(|scope| {
        let load = scope.spawn(|| cache.reader.load(cache.app_dir(), Linux, &FileScan::untrusted(), NOW as f64));
        // This open ends when the reader has the pipe open.
        let writer = fs::OpenOptions::new().write(true).open(&pipe).unwrap();
        cache.reader.stop();
        cache.reader.invalidate(None);
        assert!(!cache.reader.is_cache_event(&cache.root(), "0000000000000000_0", false));
        drop(writer);
        let error = load.join().unwrap().unwrap_err();
        assert_eq!(error.message, "The remote cache parser stopped. Retry the source scan.");
    });
    fs::remove_file(&pipe).unwrap();
    assert_eq!(cache.load(NOW).threads.len(), 1);
}

#[test]
fn remote_card_times_use_the_last_event_before_record_updates_then_fall_back_when_absent() {
    let cache = Cache::new();
    let rows = [
        row("cse_01Event", json!({ "last_event_at": iso(NOW - 1000) })),
        row("cse_01Updated", json!({ "last_event_at": null })),
        row("cse_01Created", json!({ "last_event_at": null, "updated_at": null })),
    ];
    cache.put(WATCH, &watch(&rows, NOW), NOW);
    let load = cache.load(NOW);
    let times = ["cse_01Event", "cse_01Updated", "cse_01Created"].map(|id| thread(&load, id).updated_at_ms as i64);
    assert_eq!(times, [NOW - 1000, NOW, NOW - 10_000]);
}

#[test]
fn newest_cursor_chain_excludes_old_login_streams_and_applies_changes_and_deletions() {
    let cache = Cache::new();
    let rows = ["cse_01Retained", "cse_01Removed"].map(|id| row(id, json!({})));
    cache.put(LIST, &list(&rows, NOW - 2000), NOW - 2000);
    let newest = row("cse_01Retained", json!({ "worker_status": "idle", "title": "Latest title" }));
    let removed = frame("removed", &json!({ "id": "cse_01Removed" }), "");
    cache.put(&watch_after(NOW - 2000), &(frame("changed", &newest, "") + &removed + &sync(NOW)), NOW);
    let old = watch(&[row("cse_01OldLogin", json!({}))], NOW - 8000);
    cache.put(&watch_after(NOW - 9000), &old, NOW - 8000);
    let load = cache.load(NOW);
    assert!(!load.is_partial);
    assert_eq!(ids(&load), ["cse_01Retained"]);
    assert_eq!((load.threads[0].title.as_str(), state(&load.threads[0])), ("Latest title", "idle"));
    let later = watch_after(NOW + 1000);
    cache.put(&later, &watch(&[row("cse_01CurrentOnly", json!({}))], NOW + 2000), NOW + 2000);
    let current = cache.load(NOW + 2000);
    assert!(current.is_partial);
    assert_eq!(ids(&current), ["cse_01CurrentOnly"]);
    assert!(cache.reader.is_cache_event(&cache.root(), &entry_name(&later), false));
}

#[test]
fn watch_keys_accept_new_query_parameters_on_the_session_paths_and_ignore_other_paths() {
    let plain = Cache::new();
    let key = format!("{WATCH}?exclude_tags=-&keepalive_tolerance_seconds=30");
    plain.put(&key, &watch(&[row("cse_01NoCursor", json!({}))], NOW), NOW);
    let events = "1/0/https://claude.ai/v1/sessions/cse_01Events/events?keepalive_tolerance_seconds=30";
    plain.put(events, &watch(&[row("cse_01Events", json!({}))], NOW + 1000), NOW + 1000);
    assert_eq!(ids(&plain.load(NOW)), ["cse_01NoCursor"]);
    let resumed = Cache::new();
    let key = format!("{key}&resume_token={}", asb_core::uri::encode_component(&cursor(NOW - 1000)));
    resumed.put(&key, &watch(&[row("cse_01Cursor", json!({}))], NOW), NOW);
    assert_eq!(ids(&resumed.load(NOW)), ["cse_01Cursor"]);
}

#[test]
fn response_budget_retains_a_full_list_cursor_chain_and_caps_projected_unique_sessions() {
    let cache = Cache::new();
    let rows: Vec<Value> = (0..5000).map(|index| row(&format!("cse_{index}"), json!({}))).collect();
    cache.put(LIST, &list(&rows, NOW - 2000), NOW - 2000);
    let changed = row("cse_0", json!({ "title": "Updated task", "worker_status": "idle" }));
    cache.put(&watch_after(NOW - 2000), &(frame("changed", &changed, "") + &sync(NOW)), NOW);
    let check = |now_ms: i64| {
        let load = cache.load(now_ms);
        assert_eq!((load.is_partial, load.threads.len()), (false, 5000));
        load
    };
    let load = check(NOW);
    let mut unique = ids(&load);
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), 5000);
    let first = thread(&load, "cse_0");
    assert_eq!([&*first.title, &first.remote_worker_status], ["Updated task", "idle"]);
    cache.put(&watch_after(NOW), &watch(&[row("cse_5000", json!({}))], NOW + 1000), NOW + 1000);
    assert_eq!(thread(&check(NOW + 1000), "cse_0").title, "Updated task");
    let old = watch(&[row("cse_01OldLogin", json!({}))], NOW - 4000);
    cache.put(&watch_after(NOW - 5000), &old, NOW - 4000);
    check(NOW + 1000);
}

#[test]
fn open_gzip_watch_entries_are_read_without_a_closed_footer_and_unrelated_keys_are_ignored() {
    let cache = Cache::new();
    let key = format!("{WATCH}?exclude_tags=-");
    let body = watch(&[row("cse_01Example", json!({}))], NOW);
    let file = cache.write(&key, &open_entry(&key, &body), NOW);
    let tokens = "1/0/https://claude.ai/api/oauth/organizations/private/oauth_tokens";
    cache.put(tokens, r#"{"token":"forbidden-auth"}"#, NOW);
    let first = cache.load(NOW);
    assert_eq!(first.threads.len(), 1);
    let account = "1/0/https://claude.ai/api/account";
    cache.put(account, "{}", NOW);
    assert!(!cache.reader.is_cache_event(&cache.root(), &entry_name(account), false));
    cache.reader.invalidate(Some(&FileChange { file_path: file, index: false }));
    assert_eq!(cache.load(NOW + 3).threads, first.threads);
    assert!(!format!("{first:?}").contains("forbidden"));
}

/// `isClaudeRemoteCacheEvent`: a new entry counts, a name that is no entry does not, and an event with no name always does.
#[test]
fn a_cache_event_counts_for_a_new_entry_and_a_known_session_entry() {
    let cache = Cache::new();
    let is_event = |name: &str, is_rename: bool| cache.reader.is_cache_event(&cache.root(), name, is_rename);
    assert!(is_event("", false));
    assert!(is_event("0123456789abcdef_0", true));
    assert!(!is_event("0123456789abcdef_0", false));
    assert!(!is_event("0123456789abcdef_1", true) && !is_event("index-dir", true));
}

#[test]
fn remote_states_require_explicit_fresh_metadata_cloud_does_not_require_a_bridge_connection() {
    let cache = Cache::new();
    let rows = [
        ("cse_01Running", json!({}), "working"),
        ("cse_01Waiting", json!({ "worker_status": "requires_action" }), "waiting"),
        ("cse_01Idle", json!({ "worker_status": "idle" }), "idle"),
        ("cse_01Unknown", json!({ "worker_status": "WORKER_STATUS_UNSPECIFIED" }), "unknown"),
        ("cse_01Disconnected", json!({ "connection_status": "disconnected" }), "unknown"),
        ("cse_01Cloud", json!({ "environment_kind": "anthropic_cloud", "connection_status": null }), "working"),
        ("cse_01Archived", json!({ "status": "archived", "worker_status": "idle" }), "idle"),
        ("cse_01Failed", json!({ "status": "failed", "worker_status": "idle" }), "idle"),
    ];
    let values: Vec<Value> = rows.iter().map(|(id, extra, _)| row(id, extra.clone())).collect();
    cache.put(WATCH, &watch(&values, NOW), NOW);
    let load = cache.load(NOW);
    for (id, _, wanted) in &rows {
        assert_eq!(state(thread(&load, id)), *wanted, "{id}");
    }
    let failed = thread(&load, "cse_01Failed");
    let end = (failed.latest_lifecycle_kind.as_str(), failed.latest_lifecycle_at_ms, failed.latest_agent_final_at_ms);
    assert_eq!(end, ("failed", NOW as f64, 0.0));
    assert!(thread(&load, "cse_01Archived").archived);
    let running = thread(&load, "cse_01Running");
    assert_eq!([&*running.cwd, &running.project_name, &running.read_status], ["", "", "unread"]);
    let stale = cache.load(NOW + 7 * 3_600_000);
    assert_eq!(stale.threads.len(), rows.len());
    assert!(stale.threads.iter().all(|row| row.native_unread.is_none() && row.read_status == "unknown"));
}

#[test]
fn default_source_merges_local_aliases_and_retains_each_source_on_failure() {
    let cache = Cache::new();
    let rows = ["session_01Twin", "cse_01Remote"].map(|id| row(id, json!({})));
    cache.put(WATCH, &watch(&rows, NOW), NOW);
    let remote_only = load_source(&cache);
    assert_eq!((remote_only.threads.len(), remote_only.provider.status), (2, ProviderStatus::Warning));
    session(&cache, &json!({ "sessionId": LOCAL_ID, "title": "Local task", "bridgeSessionIds": ["session_01Twin"] }));
    assert_eq!(all_ids(&load_source(&cache)), ["cse_01Remote", LOCAL_ID]);
    fs::remove_dir_all(cache.root()).unwrap();
    fs::write(cache.root(), "not a directory").unwrap();
    let local_only = load_source(&cache);
    assert_eq!(all_ids(&local_only), [LOCAL_ID]);
    assert_eq!(local_only.provider.status, ProviderStatus::Warning);
}

#[test]
fn desktop_bridge_session_aliases_match_cse_cache_ids_and_keep_the_local_row_identity() {
    let cache = Cache::new();
    let config_id = "local_123e4567-e89b-12d3-a456-426614174001";
    let config_aliases =
        ["ConfigFirst", "ConfigSecond", "ConfigPrevious", "ConfigCurrent"].map(|id| format!("session_01{id}"));
    for (id, folder, aliases) in
        [(LOCAL_ID, "/work/build", json!(["session_01Build"])), (config_id, "/work/config", json!(config_aliases))]
    {
        session(
            &cache,
            &json!({
                "sessionId": id, "title": "Task", "cwd": folder, "bridgeSessionIds": aliases,
                "lastActivityAt": NOW - 60_000, "authorization": "forbidden-local-token",
                "config": { "secret": "forbidden-config" },
            }),
        );
    }
    let mut rows = ["Build", "ConfigPrevious", "ConfigCurrent", "Distinct"]
        .map(|id| row(&format!("cse_01{id}"), json!({})))
        .to_vec();
    rows.push(row("cse_01Cloud", json!({ "environment_kind": "anthropic_cloud", "connection_status": null })));
    cache.put(LIST, &list(&rows, NOW), NOW);
    assert_eq!(cache.load(NOW).threads.len(), 5);
    let merged = load_source(&cache);
    assert_eq!(all_ids(&merged), ["cse_01Cloud", "cse_01Distinct", LOCAL_ID, config_id]);
    assert_eq!(merged.provider.status, ProviderStatus::Desktop);
    for (id, folder) in [(LOCAL_ID, "/work/build"), (config_id, "/work/config")] {
        let local = merged.threads.iter().find(|thread| thread.external_id == id).unwrap();
        assert_eq!(local.cwd, folder);
        assert_eq!(local.app_deep_link, format!("claude://code/continue?session={id}"));
    }
    assert!(!format!("{merged:?}").contains("forbidden"));
}

#[test]
fn bridge_aliases_reject_malformed_links_and_preserve_remote_rows_with_ambiguous_local_owners() {
    let cache = Cache::new();
    let long = format!("session_{}", "a".repeat(129));
    let aliases = [
        json!(["session_01Ambiguous"]),
        json!(["cse_01Ambiguous"]),
        json!("session_01String"),
        json!({ "sessionId": "session_01Object" }),
        json!([
            null,
            1,
            true,
            {},
            ["session_01Nested"],
            "session_01Bad?query",
            "forbidden-alias",
            long,
            "session_01Valid",
            "session_01Valid",
            "cse_01Valid",
        ]),
        json!(["session_01Cloud", "cse_01CloudDirect", "session_session_01Other"]),
        json!(["session_01InvalidOwner"]),
    ];
    for (index, aliases) in aliases.iter().enumerate() {
        let id = if index == 6 {
            "local_legacy".to_owned()
        } else {
            format!("local_123e4567-e89b-12d3-a456-42661417400{index}")
        };
        session(&cache, &json!({ "sessionId": id, "title": "Same task", "bridgeSessionIds": aliases }));
    }
    let cloud = json!({ "environment_kind": "anthropic_cloud" });
    let mut retained = vec![
        "cse_01Ambiguous",
        "session_01Ambiguous",
        "cse_01String",
        "cse_01Object",
        "cse_01Nested",
        "cse_01Bad",
        "cse_01InvalidOwner",
        "session_01Other",
    ];
    let mut rows: Vec<Value> =
        retained.iter().chain(&["cse_01Valid", "session_01Valid"]).map(|id| row(id, json!({}))).collect();
    rows.extend(["cse_01Cloud", "cse_01CloudDirect"].map(|id| row(id, cloud.clone())));
    retained.push("cse_01Cloud");
    cache.put(LIST, &list(&rows, NOW), NOW);
    let merged = load_source(&cache);
    let is_remote = |thread: &&std::sync::Arc<Thread>| thread.source == "claude-remote-cache";
    let mut remote: Vec<&str> = merged.threads.iter().filter(is_remote).map(|thread| &*thread.external_id).collect();
    assert_eq!(merged.threads.len() - remote.len(), aliases.len());
    remote.sort_unstable();
    retained.sort_unstable();
    assert_eq!(remote, retained);
}

#[test]
fn zstd_list_responses_use_the_built_in_decoder() {
    let body = zstd::encode_all(list(&[row("cse_01Zstd", json!({}))], NOW).as_bytes(), 3).unwrap();
    let options = BodyOptions { kind: BodyKind::List, ..BodyOptions::default() };
    let parsed = parse_claude_remote_body(&body, &options).unwrap();
    assert_eq!((parsed.records.len(), parsed.observed_at_ms), (1, NOW as f64));
}

#[test]
fn partial_keys_retry_changed_targets_revalidate_their_key_and_source_order_wins_after_a_deletion() {
    let cache = Cache::new();
    let key = format!("{WATCH}?exclude_tags=-");
    let body = watch(&[row("cse_01Recovered", json!({}))], NOW);
    let file = cache.path(&key);
    fs::write(&file, [0; 10]).unwrap();
    assert_eq!(cache.load(NOW).threads.len(), 0);
    cache.put(&key, &body, NOW);
    assert_eq!(cache.load(NOW).threads.len(), 1);
    fs::write(&file, [0; 500]).unwrap();
    assert_eq!(cache.load(NOW).threads.len(), 0);
    let before = row("cse_01Readded", json!({ "title": "Before removal", "updated_at": iso(NOW - 2000) }));
    cache.put(LIST, &list(&[before], NOW - 1000), NOW - 1000);
    let after = |title: &str| row("cse_01Readded", json!({ "title": title, "updated_at": iso(NOW - 3000) }));
    let frames = [
        frame("removed", &json!({ "id": "cse_01Readded" }), ""),
        frame("added", &after("After re-add"), ""),
        frame("changed", &after("Event receipt"), &cursor(NOW)),
    ];
    cache.put(&watch_after(NOW - 1000), &frames.concat(), NOW);
    let load = cache.load(NOW);
    assert_eq!((load.threads[0].title.as_str(), load.is_partial), ("Event receipt", false));
}

/// Two entries are pipes, and the open of a pipe ends when this test opens its other end: the first pipe tells where the scan is, and the last one
/// holds the scan until the write is done. The other entries are links to one file, so one write completes all of them while the scan reads
/// them, and some of them between their read and the next step of the scan.
#[cfg(target_os = "linux")]
#[test]
fn stable_file_checks_cover_writes_during_discovery_and_response_key_validation() {
    use rustix::fs::{CWD, FileType, Mode, mknodat};
    use std::os::unix::fs::FileExt as _;
    /// Runs `write` in a scan, after the open of the first pipe and before the one of the last pipe.
    fn load_with_write(cache: &Cache, pipes: &[String; 2], write: impl FnOnce()) -> RemoteLoad {
        for (pipe, at_ms) in pipes.iter().zip([NOW + 1, NOW]) {
            mknodat(CWD, pipe, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
            // The newest reply is read first.
            asb_core::safe_file::set_file_time(pipe, at_ms).unwrap();
        }
        let open = |pipe: &String| drop(fs::OpenOptions::new().write(true).open(pipe).unwrap());
        let load = std::thread::scope(|scope| {
            let load = scope.spawn(|| cache.load(NOW));
            open(&pipes[0]);
            write();
            open(&pipes[1]);
            load.join().unwrap()
        });
        pipes.iter().for_each(|pipe| fs::remove_file(pipe).unwrap());
        load
    }
    let body = watch(&[row("cse_01Race", json!({}))], NOW);
    let complete = closed_entry(WATCH, &body);
    let names: Vec<String> = (0..300).map(|index| format!("{index:016x}_0")).collect();
    for round in 0..20 {
        // The write comes in the discovery, or in the next read of entries that were not complete.
        let is_known = round % 2 == 1;
        let cache = Cache::new();
        let pipes = [&names[0], &names[299]].map(|name| at(cache.root(), name));
        let entry = at(&cache.folder, "entry");
        fs::write(&entry, [0; 10]).unwrap();
        for name in &names[1..299] {
            fs::hard_link(&entry, at(cache.root(), name)).unwrap();
        }
        let file = fs::OpenOptions::new().write(true).open(&entry).unwrap();
        if is_known {
            pipes.iter().for_each(|pipe| fs::write(pipe, [0; 10]).unwrap());
            cache.load(NOW);
            pipes.iter().for_each(|pipe| fs::remove_file(pipe).unwrap());
            file.write_all_at(&[0; 11], 0).unwrap();
        }
        load_with_write(&cache, &pipes, || file.write_all_at(&complete, 0).unwrap());
        if is_known {
            cache.load(NOW);
        }
        let is_found = |name: &&String| cache.reader.is_cache_event(&cache.root(), name, false);
        let missed: Vec<&String> = names[1..299].iter().filter(|name| !is_found(name)).collect();
        assert!(missed.is_empty(), "round {round}: {missed:?}");
    }
    // The header changes after the discovery and before the read of the reply.
    let cache = Cache::new();
    let pipes = [LIST, &watch_after(NOW)].map(|key| cache.put(key, "", NOW));
    cache.load(NOW);
    pipes.iter().for_each(|pipe| fs::remove_file(pipe).unwrap());
    let file = cache.put(WATCH, &body, NOW - 1);
    let mut invalid = complete;
    invalid[..24].fill(0);
    let load = load_with_write(&cache, &pipes, || fs::write(&file, &invalid).unwrap());
    assert!(cache.reader.is_cache_event(&cache.root(), &entry_name(WATCH), false));
    assert_eq!(load.threads.len(), 0);
}

#[test]
fn the_newest_cache_target_beyond_512_entries_is_selected_and_future_or_invalid_receipts_are_rejected() {
    let cache = Cache::new();
    for index in 0..513 {
        let at_ms = NOW - index - 1;
        cache.put(&watch_after(at_ms), &watch(&[row(&format!("cse_{index}"), json!({}))], at_ms), at_ms);
    }
    let newest = format!("{WATCH}?include_trigger_sessions=true");
    let put = |id: &str, end: &str| {
        cache.put(&newest, &(frame("added", &row(id, json!({})), "") + end), NOW);
        cache.load(NOW)
    };
    assert_eq!(ids(&put("cse_01Newest", &sync(NOW)))[0], "cse_01Newest");
    assert!(!ids(&put("cse_01Future", &sync(NOW + 5 * 60_000 + 1))).contains(&"cse_01Future"));
    let invalid = put("cse_01Invalid", &frame("sync", &json!({}), "invalid-cursor"));
    assert!(!ids(&invalid).contains(&"cse_01Invalid"));
    assert!(cache.reader.is_cache_event(&cache.root(), &entry_name(&newest), false));
}

/// The two Discard tests: only an explicit successful end is one.
#[test]
fn remote_discard_uses_explicit_successful_ends() {
    for terminal in ["completed", "review_ready", "generic", "failed"] {
        let cache = Cache::new();
        let status = if terminal == "failed" { "failed" } else { "active" };
        let ended = json!({ "worker_status": "idle", "status": status, "status_bucket": terminal });
        cache.put(WATCH, &watch(&[row("cse_01Example", ended)], NOW), NOW);
        let load = cache.load(NOW);
        let is_success = matches!(terminal, "completed" | "review_ready");
        let final_at_ms = if is_success { NOW as f64 } else { 0.0 };
        assert_eq!((state(&load.threads[0]), load.threads[0].latest_agent_final_at_ms), ("idle", final_at_ms));
        assert_eq!(load.threads[0].native_unread, Some(true));
    }
}

#[test]
fn cloud_receipts_a_little_ahead_of_the_pc_clock_still_count() {
    let cache = Cache::new();
    cache.put(LIST, &list(&[row("cse_01Ahead", json!({}))], NOW + 30_000), NOW);
    let load = cache.load(NOW);
    assert_eq!((ids(&load), state(&load.threads[0])), (vec!["cse_01Ahead"], "working"));
}

#[test]
fn an_unchanged_trusted_remote_cache_skips_its_reads_but_keeps_future_and_skew_time_rules() {
    let cache = Cache::new();
    cache.put(LIST, &list(&[row("cse_01Old", json!({}))], NOW), NOW);
    let future = format!("{WATCH}?include_trigger_sessions=true");
    cache.put(&future, &watch(&[row("cse_01Future", json!({}))], NOW + 5 * 60_000 + 1_000), NOW);
    let trusted = || {
        let state = WatchState { directories: vec![cache.root()], ..WatchState::default() };
        FileScan::trusted(state, Linux)
    };
    assert_eq!(ids(&cache.load(NOW)), ["cse_01Old"]);
    // A new file that no watcher reported does not show: the trusted scan reads nothing.
    let later = watch(&[row("cse_01Later", json!({}))], NOW + 5 * 60_000 + 2_000);
    cache.put(&watch_after(NOW), &later, NOW);
    assert_eq!(ids(&cache.load_scan(&trusted(), NOW + 1_000)), ["cse_01Future"]);
    assert_eq!(ids(&cache.load_scan(&trusted(), NOW + 2_000)), ["cse_01Future"]);
    assert_eq!(ids(&cache.load(NOW + 2_000)), ["cse_01Old", "cse_01Later"]);
}

#[test]
fn a_watch_receipt_a_little_after_the_pc_clock_keeps_its_changes() {
    let cache = Cache::new();
    cache.put(LIST, &list(&[row("cse_01Skew", json!({}))], NOW - 2000), NOW - 2000);
    let changed = frame("changed", &row("cse_01Skew", json!({ "worker_status": "idle" })), "");
    cache.put(&watch_after(NOW - 2000), &(changed + &sync(NOW + 500)), NOW);
    assert_eq!(state(&cache.load(NOW).threads[0]), "idle");
}

/// Another thread changes the time of the file for the whole read of a large body. On a busy PC it can stand still for one read, so the read has some tries.
#[test]
fn a_response_file_that_changes_during_the_read_keeps_the_last_parse_and_is_read_again() {
    assert!((0..10).any(|_| keeps_the_last_parse_during_a_change()));
}

fn keeps_the_last_parse_during_a_change() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    let cache = Cache::new();
    let moving = |title: &str| watch(&[row("cse_01Moving", json!({ "title": title }))], NOW);
    let file = cache.put(WATCH, &moving("First"), NOW);
    let title = || cache.load(NOW).threads[0].title.clone();
    assert_eq!(title(), "First");
    // Text that gzip cannot make short, so that the read takes some time.
    let mut number = 1_u64;
    let noise: String = std::iter::repeat_with(|| {
        number = number.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        format!("{number:016x}")
    })
    .take(400_000)
    .collect();
    cache.put(WATCH, &format!(": {noise}\n\n{}", moving("Second")), NOW - 1);
    let (is_moving, is_done) = (AtomicBool::new(false), AtomicBool::new(false));
    let during = std::thread::scope(|scope| {
        scope.spawn(|| {
            let file = fs::File::options().append(true).open(&file).unwrap();
            let mut at_ms = NOW as f64;
            while !is_done.load(Ordering::Relaxed) {
                at_ms -= 1.0;
                crate::part_claude::fixture::set_open_file_time(&file, at_ms);
                is_moving.store(true, Ordering::Relaxed);
            }
        });
        while !is_moving.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        let title = title();
        is_done.store(true, Ordering::Relaxed);
        title
    });
    assert_eq!(title(), "Second");
    during == "First"
}

#[test]
fn cloud_titles_cut_on_whole_emoji() {
    let cache = Cache::new();
    let start = "x".repeat(139);
    cache.put(LIST, &list(&[row("cse_01Emoji", json!({ "title": format!("{start}😀y") }))], NOW), NOW);
    assert_eq!(cache.load(NOW).threads[0].title, format!("{start}😀"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_cli_session_with_remote_control_and_its_cloud_row_give_one_cli_row() {
    let cache = Cache::new();
    let pid = std::process::id();
    let record = json!({
        "pid": pid, "procStart": asb_core::process::process_start(pid).unwrap(), "sessionId": "cli-remote",
        "name": "CLI task", "cwd": "/work/cli", "entrypoint": "cli", "kind": "interactive",
        "startedAt": NOW - 120_000, "status": "idle", "bridgeSessionId": "session_01Rc",
    });
    fs::create_dir(at(&cache.folder, "projects")).unwrap();
    fs::create_dir(at(&cache.folder, "sessions")).unwrap();
    fs::write(at(&cache.folder, &format!("sessions/{pid}.json")), record.to_string()).unwrap();
    cache.put(LIST, &list(&[row("cse_01Rc", json!({}))], NOW), NOW);
    let threads = load_source(&cache).threads;
    assert_eq!(threads.iter().map(|thread| &*thread.source).collect::<Vec<_>>(), ["claude-cli"]);
}

/// `reader-claude-remote.md` RCR-328 and RCR-335.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_keeps_the_last_replies_and_a_scan_changes_no_file() {
    use asb_core::data_cache::path_signature;
    if rustix::process::getuid().is_root() {
        return;
    }
    let cache = Cache::new();
    let file = cache.put(WATCH, &watch(&[row("cse_01Example", json!({}))], NOW), NOW);
    let before = path_signature(&file).unwrap();
    assert_eq!(cache.load(NOW).threads.len(), 1);
    asb_core::safe_file::set_mode(cache.root(), 0o300).unwrap();
    // A change of the mode in one clock tick can keep the folder signature.
    asb_core::safe_file::set_file_time(cache.root(), NOW + 5).unwrap();
    let error = cache.reader.load(cache.app_dir(), Linux, &FileScan::untrusted(), NOW as f64).unwrap_err();
    assert_eq!(error.code.as_deref(), Some("EACCES"));
    asb_core::safe_file::set_mode(cache.root(), 0o700).unwrap();
    assert_eq!(cache.load(NOW).threads.len(), 1);
    assert_eq!(path_signature(&file).unwrap(), before);
    assert_eq!(asb_core::folder::read_dir_sorted(cache.root()).unwrap(), [entry_name(WATCH)]);
}

#[test]
fn a_source_reads_more_than_80_desktop_sessions() {
    let cache = Cache::new();
    for number in 0..81 {
        session(
            &cache,
            &json!({ "sessionId": format!("local_123e4567-e89b-12d3-a456-{number:012}"), "title": "Task" }),
        );
    }
    assert_eq!(load_source(&cache).threads.len(), 81);
}

/// The folder has one entry more than the reader keeps, and the last one is the session list. It gets the place of an entry that goes away.
#[test]
fn the_reader_knows_at_most_50_000_entries() {
    let cache = Cache::new();
    let other = header("1/0/https://claude.ai/api/account", Header::default());
    for number in 0..50_000 {
        fs::write(at(cache.root(), &format!("{number:016x}_0")), &other).unwrap();
    }
    fs::write(at(cache.root(), "ffffffffffffffff_0"), closed_entry(LIST, &list(&[row("cse_01Last", json!({}))], NOW)))
        .unwrap();
    assert!(cache.load(NOW).threads.is_empty());
    fs::remove_file(at(cache.root(), "0000000000000000_0")).unwrap();
    mark_folder_change(&cache.root());
    assert_eq!(ids(&cache.load(NOW)), ["cse_01Last"]);
}

/// The second entry is a link to a file that comes later, so the folder itself does not change.
#[cfg(unix)]
#[test]
fn only_a_change_of_the_index_lists_the_folder_again_for_a_known_entry() {
    let cache = Cache::new();
    let known = cache.put(LIST, &list(&[row("cse_01Known", json!({}))], NOW - 2000), NOW - 2000);
    let target = at(&cache.folder, "later");
    let key = watch_after(NOW - 2000);
    std::os::unix::fs::symlink(&target, cache.path(&key)).unwrap();
    assert_eq!(ids(&cache.load(NOW)), ["cse_01Known"]);
    fs::write(&target, closed_entry(&key, &watch(&[row("cse_01Later", json!({}))], NOW))).unwrap();
    let load = |index| {
        cache.reader.invalidate(Some(&FileChange { file_path: known.clone(), index }));
        cache.load(NOW).threads.len()
    };
    assert_eq!(load(false), 1);
    assert_eq!(load(true), 2);
}
