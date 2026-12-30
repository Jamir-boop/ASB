use std::sync::Arc;

use asb_core::insights::{normalize_dashboard_threads, normalize_thread};
use asb_core::sqlite::Row;
use asb_core::thread::Thread;
use serde_json::{Value, json};

const ID: &str = "123e4567-e89b-12d3-a456-426614174000";
const NOW: i64 = 1_777_427_200_000;

fn normalize(row: Value) -> Thread {
    normalize_thread(&Row(row.as_object().unwrap().clone()), None).unwrap()
}

#[test]
fn normalizes_windows_verbatim_drive_folders_for_display() {
    assert_eq!(normalize(json!({ "cwd": r"\\?\C:\Users\example\project" })).cwd, r"C:\Users\example\project");
}

#[test]
fn normalizes_windows_verbatim_unc_folders_for_display() {
    assert_eq!(normalize(json!({ "cwd": r"\\?\UNC\server\share\project" })).cwd, r"\\server\share\project");
}

#[test]
fn keeps_other_folders_unchanged_for_display() {
    for cwd in ["/home/example/project", "", r"\\?\Volume{example}\project", r"\\?\relative"] {
        assert_eq!(normalize(json!({ "cwd": cwd })).cwd, cwd);
    }
    assert_eq!(normalize(json!({ "cwd": "" })).project_name, "未知项目");
}

#[test]
fn normalizes_sqlite_thread_rows_into_dashboard_thread_objects() {
    let thread = normalize(json!({
        "id": ID,
        "title": "Build report",
        "cwd": "/Users/example/Documents/bilibili toy",
        "source": "vscode",
        "model": "gpt-5.5",
        "reasoning_effort": "medium",
        "tokens_used": 1200,
        "has_unread_turn": 1,
        "archived": 0,
        "created_at": 1_777_420_000,
        "updated_at": 1_777_423_600,
        "rollout_path": "/tmp/rollout.jsonl",
        "git_branch": "main",
    }));
    let wanted = Thread {
        id: ID.into(),
        external_id: ID.into(),
        provider: "codex".into(),
        provider_label: "Codex".into(),
        title: "Build report".into(),
        cwd: "/Users/example/Documents/bilibili toy".into(),
        project_name: "bilibili toy".into(),
        source: "vscode".into(),
        model: "gpt-5.5".into(),
        reasoning_effort: "medium".into(),
        tokens_used: 1200.0,
        created_at_ms: 1_777_420_000_000.0,
        updated_at_ms: 1_777_423_600_000.0,
        rollout_path: "/tmp/rollout.jsonl".into(),
        git_branch: "main".into(),
        app_deep_link: format!("codex://threads/{ID}"),
        can_open: true,
        ..Thread::default()
    };
    assert_eq!(thread, wanted);
    // The row model is the Codex `model` column only: `model_provider` (the provider) is not a model ID.
    assert_eq!(normalize(json!({ "id": ID, "model_provider": "openai", "reasoning_effort": "" })).model, "");
    for (effort, is_on) in [("ultra", true), ("max", false), ("xhigh", false)] {
        let thread = normalize(json!({ "id": ID, "reasoning_effort": effort }));
        assert_eq!(thread.multi_agent_mode_is_on, is_on, "{effort}");
    }
}

#[test]
fn uses_the_desktop_deep_link_for_a_codex_thread_that_the_sidebar_index_does_not_have() {
    let thread = normalize(json!({ "id": ID, "title": "Old hidden thread", "source": "vscode", "archived": 0 }));
    assert_eq!((&*thread.provider, thread.app_deep_link), ("codex", format!("codex://threads/{ID}")));
}

#[test]
fn prefers_codex_sidebar_thread_names_over_stale_sqlite_titles() {
    let row = json!({ "id": ID, "title": "OK，上述信息生成html并发布toy", "thread_name": "调研 /goal 新命令" });
    assert_eq!(normalize(row).title, "调研 /goal 新命令");
}

#[test]
fn normalizes_codex_sub_agent_spawn_metadata() {
    let source = json!({ "subagent": { "thread_spawn": { "parent_thread_id": ID, "depth": 1, "agent_nickname": "Dirac", "agent_role": "explorer" } } });
    let thread = normalize(json!({ "id": "223e4567-e89b-12d3-a456-426614174000", "source": source.to_string() }));
    assert!(thread.is_subagent);
    assert_eq!((&*thread.parent_thread_id, thread.subagent_depth), (ID, Some(1.0)));
    assert_eq!((&*thread.agent_nickname, &*thread.agent_role), ("Dirac", "explorer"));
}

#[test]
fn uses_active_codex_goals_as_an_explicit_running_signal() {
    let thread = normalize(json!({
        "id": ID,
        "source": "cli",
        "created_at_ms": NOW - 4 * 60 * 60 * 1000,
        "updated_at_ms": NOW - 60_000,
        "goal_id": "goal-1",
        "goal_status": "active",
        "goal_created_at_ms": NOW - 2 * 60 * 60 * 1000,
        "goal_updated_at_ms": NOW - 30_000,
        "goal_tokens_used": 1000,
        "goal_time_used_seconds": 7200,
    }));
    assert_eq!(thread.provider, "codex-cli");
    assert!(thread.active_goal && thread.agent_running);
    assert_eq!(thread.agent_started_at_ms, (NOW - 2 * 60 * 60 * 1000) as f64);
    assert_eq!(thread.agent_activity_at_ms, Some((NOW - 30_000) as f64));
}

fn thread(id: &str, parent: &str, updated_at_ms: i64) -> Thread {
    Thread {
        id: id.into(),
        project_name: "a".into(),
        is_subagent: !parent.is_empty(),
        parent_thread_id: parent.into(),
        updated_at_ms: updated_at_ms as f64,
        ..Thread::default()
    }
}

fn normalized(threads: Vec<Thread>) -> impl Fn(&str) -> Thread {
    let threads = normalize_dashboard_threads(&threads.into_iter().map(Arc::new).collect());
    move |id| threads.iter().find(|thread| thread.id == id).unwrap().clone()
}

#[test]
fn attaches_sub_agent_threads_to_their_host_thread_metadata() {
    let host = Thread { title: "Host task".into(), ..thread("host-thread", "", NOW - 120_000) };
    let by_id = normalized(vec![host, thread("subagent-thread", "host-thread", NOW - 30_000)]);
    let (host, subagent) = (by_id("host-thread"), by_id("subagent-thread"));
    assert_eq!((host.subagent_count, host.child_thread_ids), (1, vec!["subagent-thread".to_owned()]));
    assert_eq!(host.group_updated_at_ms, (NOW - 30_000) as f64);
    assert_eq!((&*subagent.parent_thread_title, &*subagent.parent_thread_project_name), ("Host task", "a"));
}

#[test]
fn rolls_embedded_and_nested_sub_agent_activity_up_to_the_root_host() {
    let embedded = |thread: Thread, count, updated_at_ms: i64| Thread {
        embedded_subagent_count: count,
        embedded_subagent_updated_at_ms: updated_at_ms as f64,
        ..thread
    };
    let by_id = normalized(vec![
        embedded(thread("host-thread", "", NOW - 180_000), 2, NOW - 40_000),
        embedded(thread("subagent-a", "host-thread", NOW - 120_000), 1, NOW - 20_000),
        thread("subagent-b", "subagent-a", NOW - 10_000),
    ]);
    let host = by_id("host-thread");
    assert_eq!(host.subagent_count, 5);
    assert_eq!(host.child_thread_ids, ["subagent-a"]);
    assert_eq!(host.descendant_thread_ids, ["subagent-a", "subagent-b"]);
    assert_eq!(host.group_updated_at_ms, (NOW - 10_000) as f64);
    assert_eq!(by_id("subagent-b").host_thread_id, "host-thread");
}

/// `coerceNumber`: a damaged database of another app can give such a time.
#[test]
fn a_time_that_is_not_finite_counts_as_zero() {
    for time in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        let odd = |id| Thread { updated_at_ms: time, ..thread(id, "", 0) };
        let embedded = Thread { embedded_subagent_updated_at_ms: time, ..thread("embedded", "", 5) };
        let threads = vec![odd("host"), thread("first", "", 9), thread("child", "host", 7), odd("alone"), embedded];
        let threads = normalize_dashboard_threads(&threads.into_iter().map(Arc::new).collect());
        let rows: Vec<_> = threads.iter().map(|thread| (&*thread.id, thread.group_updated_at_ms)).collect();
        assert_eq!(rows, [("first", 9.0), ("child", 7.0), ("embedded", 5.0), ("host", 7.0), ("alone", 0.0)]);
    }
}
