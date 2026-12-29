//! `test/scan-read-only.test.mjs`: the tree tests. A write to a kept object is not possible here: the types refuse it. The dashboard test
//! belongs to part 2A.

use std::sync::Arc;

use asb_core::insights::{SessionTitles, ThreadTree, enrich_threads, normalize_dashboard_threads, normalize_thread};
use asb_core::sqlite::Row;
use asb_core::thread::{Thread, Threads};
use serde_json::json;

use super::support::uuid;

/// A root with a tree below it, a loop, and a thread whose parent is not in the list.
fn thread_family() -> Threads {
    let thread = |id: &str, parent: &str, updated_at_ms| Thread {
        id: id.into(),
        provider_label: "Codex".into(),
        title: format!("Title {id}"),
        project_name: format!("project-{id}"),
        is_subagent: !parent.is_empty(),
        parent_thread_id: parent.into(),
        updated_at_ms,
        ..Thread::default()
    };
    let threads = [
        thread("root", "", 100.0),
        Thread { embedded_subagent_count: 1, ..thread("a", "root", 90.0) },
        Thread { embedded_subagent_updated_at_ms: 130.0, ..thread("b", "a", 120.0) },
        thread("c", "root", 80.0),
        thread("x", "y", 50.0),
        thread("y", "x", 40.0),
        thread("o", "gone", 30.0),
    ];
    threads.map(Arc::new).into()
}

#[test]
fn the_subagent_tree_lists_the_threads_below_each_thread_also_with_a_loop() {
    let threads = thread_family();
    let mut tree = ThreadTree::new(threads.iter().map(|thread| &**thread));
    let mut ids =
        |id: &str| tree.descendants_of(id).iter().map(|&index| threads[index].id.as_str()).collect::<Vec<_>>();
    assert_eq!(ids("root"), ["a", "b", "c"]);
    assert_eq!(ids("a"), ["b"]);
    assert!(ids("b").is_empty() && ids("nobody").is_empty());
    // A loop ends at the thread that starts it, and the walk of a thread does not change the walk of the next.
    assert_eq!(ids("x"), ["y", "x"]);
    assert_eq!(ids("y"), ["x"]);
    assert_eq!(ids("gone"), ["o"]);
    assert_eq!(ids("root"), ["a", "b", "c"]);
}

#[test]
fn dashboard_threads_get_one_copy_each_and_the_input_stays_as_it_was() {
    let input = thread_family();
    let threads = normalize_dashboard_threads(&input);
    // Sorted by time, newest first.
    let ids: Vec<&str> = threads.iter().map(|thread| &*thread.id).collect();
    assert_eq!(ids, ["b", "root", "a", "c", "x", "y", "o"]);
    let by_id = |id: &str| threads.iter().find(|thread| thread.id == id).unwrap();
    let root = by_id("root");
    assert_eq!(root.child_thread_ids, ["a", "c"]);
    assert_eq!(root.descendant_thread_ids, ["a", "b", "c"]);
    // Three listed threads and one embedded subagent; the newest time of the group is the embedded time of `b`.
    assert_eq!((root.subagent_count, root.group_updated_at_ms), (4, 130.0));
    assert_eq!((&*root.host_thread_id, &*by_id("b").host_thread_id), ("root", "root"));
    let a = by_id("a");
    assert_eq!(a.parent_thread_title, "Title root");
    assert_eq!((&*a.parent_thread_project_name, &*a.parent_thread_provider_label), ("project-root", "Codex"));
    assert_eq!(root.parent_thread_title, "");
    // A thread with a missing parent, and a loop, each stop at a thread of their own.
    assert_eq!((&*by_id("o").host_thread_id, &*by_id("o").parent_thread_title), ("gone", ""));
    assert_eq!((&*by_id("x").host_thread_id, &*by_id("y").host_thread_id), ("x", "y"));
    assert_eq!(by_id("x").descendant_thread_ids, ["y", "x"]);
    assert_eq!(input, thread_family());
}

/// The baseline walks the tree with a recursion, and a stack of a Rust thread is smaller.
#[test]
fn a_deep_tree_does_not_use_up_the_stack() {
    let threads: Vec<Thread> = (0..5000)
        .map(|index| Thread {
            id: index.to_string(),
            is_subagent: index > 0,
            parent_thread_id: if index > 0 { (index - 1).to_string() } else { String::new() },
            ..Thread::default()
        })
        .collect();
    let mut tree = ThreadTree::new(&threads);
    assert_eq!(tree.descendants_of("0").len(), 4999);
}

#[test]
fn normalize_thread_builds_a_new_thread_with_the_title_of_the_index() {
    let row = json!({ "id": uuid(1), "title": "Stored", "source": "vscode", "updated_at_ms": 1_785_585_600_000_i64, "archived": 0 });
    let row = &Row(row.as_object().unwrap().clone());
    let index = SessionTitles::from([(uuid(1), "Sidebar title".into())]);
    let normalized = normalize_thread(row, Some(&index)).unwrap();
    assert_eq!(normalized.title, "Sidebar title");
    assert_eq!(enrich_threads([row], Some(&index)).unwrap(), [normalized]);
}
