use asb_core::claude::desktop::DEFAULT_MAX_JSONL_BYTES;
use asb_core::claude::group::RootSignals;
use asb_core::claude::index::{CLAUDE_SESSION_FIELDS, CLAUDE_SESSION_METADATA_FIELDS, pick_claude_session};
use asb_core::claude::rows::normalize_claude_desktop_code_session;
use asb_core::reader::ProviderStatus;
use asb_core::thread::Thread;
use serde_json::{Value, json};

use super::fixture::*;

const CLI: &str = "123e4567-e89b-12d3-a456-426614174000";

/// Many fields that no reader reads, with a marker: a copy of one in a cache entry is a leak.
fn full_session() -> Value {
    let extra = (0..200).map(|index| {
        let note = format!("PRIVATE-{index} {}", "x".repeat(500));
        (format!("extra{index}"), json!({ "note": note, "list": [1, 2, 3] }))
    });
    let session = json!({
        "sessionId": "local_full", "id": "local_other", "cliSessionId": CLI, "originCwd": "/work/origin",
        "cwd": "/work/other", "lastActivityAt": ms(-60_000), "createdAt": iso(-7_200_000), "title": "Full title",
        "name": "Name", "displayName": "Display", "conversationTitle": "Conversation", "model": "claude-synthetic",
        "effort": "max", "isArchived": true, "priorCliSessionIds": ["prior-1", "not valid!"],
        "bridgeSessionIds": ["session_abc", "wrong"], "permissionMode": "acceptEdits", "completedTurns": 7,
        "metadata": { "title": "Meta title", "name": "Meta name", "note": "PRIVATE-metadata" },
        "spawnedFrom": {
            "btw": true, "sideSession": true, "userFork": true, "sessionId": "local_parent", "taskId": "task_1",
            "title": "PRIVATE-parent (fork)", "name": "PRIVATE-fork",
        },
        "sessionSettings": { "ultracode": true, "note": "PRIVATE-settings" },
    });
    with(session, Value::Object(extra.collect()))
}

fn sorted_keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

/// The reader keeps what `pick_claude_session` gives.
#[test]
fn the_claude_session_cache_keeps_only_the_fields_that_the_readers_read() {
    let full = full_session();
    assert!(full.to_string().len() > 90_000);
    let cached = pick_claude_session(&full);
    let mut fields = [&CLAUDE_SESSION_FIELDS[..], &["metadata", "spawnedFrom", "sessionSettings"]].concat();
    fields.sort_unstable();
    assert_eq!(sorted_keys(&cached), fields);
    let mut fields = CLAUDE_SESSION_METADATA_FIELDS;
    fields.sort_unstable();
    assert_eq!(sorted_keys(&cached["metadata"]), fields);
    assert_eq!(cached["spawnedFrom"], json!({ "btw": true }));
    assert_eq!(cached["sessionSettings"], json!({ "ultracode": true }));
    assert!(cached.to_string().len() < 1000);
    assert!(!cached.to_string().contains("PRIVATE"));
    // A field that the file lacks is not added.
    let picked = pick_claude_session(&json!({ "title": "Only", "extra": 1, "metadata": { "other": 1 } }));
    assert_eq!(picked, json!({ "title": "Only", "metadata": {} }));
    let picked = pick_claude_session(&json!({ "title": null, "model": "" }));
    assert_eq!(picked, json!({ "title": null, "model": "" }));
}

fn normalize(session: &Value) -> Thread {
    normalize_claude_desktop_code_session(session, &RootSignals::default(), 0.0, NOW).unwrap()
}

#[test]
fn the_claude_readers_read_the_same_values_from_the_picked_session() {
    let mut variant = full_session();
    let expected = normalize(&variant);
    assert_eq!(expected.external_id, "local_full");
    assert_eq!(expected.title, "Full title");
    assert_eq!(expected.cwd, "/work/origin");
    assert_eq!((expected.model.as_str(), expected.reasoning_effort.as_str()), ("claude-synthetic", "max"));
    assert!(expected.archived && expected.side_chat && expected.multi_agent_mode_is_on);
    assert_eq!(expected.prior_cli_session_ids, ["prior-1"]);
    assert_eq!(expected.bridge_session_ids, ["session_abc"]);
    assert_eq!((expected.permission_mode.as_str(), expected.completed_turns), ("acceptEdits", 7.0));
    // Each step removes one more field, so the fallbacks and nested fields of the readers run.
    for name in CLAUDE_SESSION_FIELDS.into_iter().chain(["metadata", "spawnedFrom", "sessionSettings"]) {
        assert_eq!(normalize(&pick_claude_session(&variant)), normalize(&variant), "before the removal of {name}");
        variant.as_object_mut().unwrap().shift_remove(name);
    }
    assert_eq!(normalize(&pick_claude_session(&variant)).title, "General coding session");
    // Odd values of the title sources and nested fields.
    for odd in [
        json!({ "title": 42 }),
        json!({ "title": ["a", "b"] }),
        json!({ "metadata": "text", "name": "Name" }),
        json!({ "metadata": [], "name": "Name" }),
        json!({ "metadata": null, "name": "Name" }),
        json!({ "metadata": { "title": "Meta title" } }),
        json!({ "metadata": { "name": " Meta\n name " }, "title": "" }),
        json!({ "spawnedFrom": "text" }),
        json!({ "spawnedFrom": null }),
        json!({ "spawnedFrom": [] }),
        json!({ "spawnedFrom": { "btw": "true" } }),
        json!({ "spawnedFrom": { "btw": true } }),
        json!({ "sessionSettings": "text" }),
        json!({ "sessionSettings": null }),
        json!({ "sessionSettings": ["ultracode"] }),
        json!({ "sessionSettings": {} }),
        json!({ "sessionSettings": { "ultracode": "true" } }),
        json!({ "sessionSettings": { "ultracode": false } }),
        json!({ "sessionSettings": { "ultracode": true } }),
    ] {
        let session = with(json!({ "sessionId": "local_odd" }), odd.clone());
        assert_eq!(normalize(&session).side_chat, odd["spawnedFrom"]["btw"] == true, "{odd}");
        let is_on = odd["sessionSettings"]["ultracode"] == true;
        assert_eq!(normalize(&session).multi_agent_mode_is_on, is_on, "{odd}");
        assert_eq!(normalize(&pick_claude_session(&session)), normalize(&session), "{odd}");
    }
}

#[test]
fn the_claude_scan_gives_the_same_rows_from_a_large_session_file_and_fails_the_same_for_a_bad_file() {
    let fixture = Fixture { strict: true, max_bytes: DEFAULT_MAX_JSONL_BYTES, ..Fixture::new() };
    fixture.write("Claude/claude-code-sessions/account/local_full.json", full_session().to_string());
    // The transcript is found through `cliSessionId`; its Git branch shows that the scan read it.
    let record = with(end(-3_600_000), json!({ "gitBranch": "synthetic-branch" }));
    fixture.write(&format!("projects/project/{CLI}.jsonl"), jsonl(&record));
    let threads = fixture.load_all(NOW).threads;
    assert_eq!(threads.len(), 1);
    let thread = &threads[0];
    assert_eq!((thread.id.as_str(), thread.title.as_str()), ("claude-desktop-code:local_full", "Full title"));
    assert_eq!((thread.cwd.as_str(), thread.project_name.as_str()), ("/work/origin", "origin"));
    assert_eq!((thread.model.as_str(), thread.archived), ("claude-synthetic", true));
    assert_eq!(thread.cli_session_id, CLI);
    assert_eq!(thread.prior_cli_session_ids, ["prior-1"]);
    assert_eq!(thread.bridge_session_ids, ["session_abc"]);
    assert_eq!((thread.permission_mode.as_str(), thread.completed_turns), ("acceptEdits", 7.0));
    assert_eq!((thread.created_at_ms, thread.updated_at_ms), (ms(-7_200_000), ms(-60_000)));
    assert_eq!(thread.git_branch, "synthetic-branch");
    // A file that holds `null` is a read error, and a file that holds a number is skipped.
    let bad = Fixture { strict: true, ..Fixture::new() };
    for (text, errors, status) in [("null", 1, ProviderStatus::Error), ("5", 0, ProviderStatus::Desktop)] {
        bad.write("Claude/claude-code-sessions/account/local_null.json", text);
        let loaded = bad.load_all(NOW);
        assert_eq!((loaded.provider.metadata_read_errors, loaded.threads.len()), (Some(errors), 0), "{text}");
        assert_eq!(loaded.provider.status, status, "{text}");
    }
}

/// Condition C-16, which no baseline test has: a file above the text limit of Node.js does not go into the memory. Both files are sparse.
#[test]
fn a_session_file_above_the_text_limit_is_a_read_error_and_a_line_above_it_makes_the_transcript_unreadable() {
    let fixture = Fixture::with_transcript(&json!([prompt(-5000)]), 1024);
    let grow = |part: &str, size: u64| {
        std::fs::File::options().write(true).open(fixture.path(part)).unwrap().set_len(size).unwrap();
    };
    grow(ROOT, 600_000_000);
    fixture.append(ROOT, format!("\n{}", jsonl(&prompt(-4000))));
    let thread = fixture.load();
    assert_eq!((thread.lifecycle_running, thread.latest_user_message_at_ms), (UNKNOWN, 0.0));
    grow("Claude/claude-code-sessions/local_root.json", 600_000_000);
    let loaded = fixture.load_all(NOW);
    assert_eq!((loaded.provider.metadata_read_errors, loaded.threads.len()), (Some(1), 0));
}
