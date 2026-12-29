//! The top bar: `asb-panel.test.mjs`, and the panel route and its tag in `asb-server.test.mjs`.

use asb_engine::server::panel_summary;
use asb_engine::targets::GroupMember;

use super::*;

const PANEL: &str = "/api/panel";

fn machine(id: &str, name: &str, is_self: bool) -> GroupMember {
    GroupMember { machine_id: id.to_owned(), name: name.to_owned(), is_online: is_self, is_self }
}

fn machines() -> [GroupMember; 2] {
    [machine("alpha", "Alpha", true), machine("bravo", "Bravo", false)]
}

fn summary(threads: Value) -> Value {
    panel_summary(&board_of(&json!({ "threads": threads }), NOW), &machines())
}

/// These fields of each row of a list.
fn rows(summary: &Value, list: &str, names: &[&str]) -> Value {
    let row = |row: &Value| names.iter().map(|name| row[name].clone()).collect::<Value>();
    summary[list].as_array().unwrap().iter().map(row).collect()
}

/// Rows that need the user and work, with these other fields.
fn busy(rows: Value) -> Value {
    let row = |row: &Value| {
        let mut busy = json!({ "pending": true, "state": "working" });
        busy.as_object_mut().unwrap().extend(row.as_object().unwrap().clone());
        busy
    };
    rows.as_array().unwrap().iter().map(row).collect()
}

#[test]
fn the_summary_leaves_out_archives_counts_all_rows_and_shows_machines_only_by_their_place() {
    let summary = summary(json!([
        { "id": "a", "machineId": "bravo", "pending": true, "state": "working", "remote": true },
        { "id": "b", "machineId": "unknown", "pending": true, "state": "idle" },
        { "id": "c", "machineId": "unknown", "remote": true, "state": "working" },
        { "id": "d", "machineId": "alpha", "pending": "true", "state": "idle", "archived": false },
        { "id": "e", "machineId": "bravo", "pending": true, "state": "working", "archived": true },
        { "id": "f", "machineId": "alpha", "pending": true, "state": "working", "archived": "true" },
    ]));
    assert_eq!(json!([summary["needs"], summary["working"], summary["total"]]), json!([3, 3, 5]));
    assert_eq!(rows(&summary, "needsRows", &["id", "machine"]), json!([["a", 1], ["b", 0], ["f", 0]]));
    assert_eq!(rows(&summary, "workingRows", &["id", "machine"]), json!([["a", 1], ["c", -1], ["f", 0]]));
    let wanted = json!([
        { "name": "Alpha", "self": true, "online": true, "total": 3, "needs": 2, "working": 1 },
        { "name": "Bravo", "self": false, "online": false, "total": 1, "needs": 1, "working": 1 },
    ]);
    assert_eq!(summary["machines"], wanted);
    assert!(!summary.to_string().contains("machineId"));
}

#[test]
fn a_list_has_the_newest_six_rows_and_then_the_order_of_the_ids() {
    let summary = summary(busy(json!([
        { "id": "g", "updatedAtMs": 20.1 }, { "id": "f", "updatedAtMs": 15 }, { "id": "e", "updatedAtMs": 10.9 },
        { "id": "d", "updatedAtMs": 10.9 }, { "id": "c", "updatedAtMs": 10.9 }, { "id": "a", "updatedAtMs": 10.9 },
        { "id": "B", "updatedAtMs": 10.9 },
    ])));
    assert_eq!(json!([summary["needs"], summary["working"], summary["total"]]), json!([7, 7, 7]));
    let wanted = json!([["g", 20], ["f", 15], ["B", 10], ["a", 10], ["c", 10], ["d", 10]]);
    for list in ["needsRows", "workingRows"] {
        assert_eq!(rows(&summary, list, &["id", "atMs"]), wanted);
    }
}

#[test]
fn a_working_row_has_the_start_of_its_work_or_its_last_change() {
    let working = summary(busy(json!([
        { "id": "a", "workingSinceMs": 31.9, "updatedAtMs": 90 }, { "id": "b", "workingSinceMs": 0, "updatedAtMs": 21.9 },
        { "id": "c", "updatedAtMs": 11.9 }, { "id": "d", "workingSinceMs": null, "updatedAtMs": "10" },
        { "id": "e", "workingSinceMs": -1, "updatedAtMs": -1 }, { "id": "f", "workingSinceMs": "99", "updatedAtMs": null },
    ])));
    let wanted = json!([["a", 31], ["b", 21], ["c", 11], ["d", 0], ["e", 0], ["f", 0]]);
    assert_eq!(rows(&working, "workingRows", &["id", "atMs"]), wanted);
    assert_eq!(working["needsRows"][0]["atMs"], 90);
    for updated_at_ms in [json!(-1), json!("12"), Value::Null] {
        let pending = summary(json!([{ "id": "a", "pending": true, "updatedAtMs": updated_at_ms }]));
        assert_eq!(pending["needsRows"][0]["atMs"], 0, "{updated_at_ms}");
    }
}

/// `activity-messages.test.mjs` 331
#[test]
fn the_summary_has_no_message_text_of_a_row() {
    let secret = "Secret made-up text.";
    let messages = json!([{ "id": "m", "text": secret }]);
    let row = json!({ "id": "a", "title": "beta task", "text": secret, "lastMessage": secret, "preview": secret, "messages": messages });
    let summary = summary(busy(json!([row])));
    assert_eq!((&summary["total"], &summary["needs"], &summary["working"]), (&json!(1), &json!(1), &json!(1)));
    assert!(!summary.to_string().contains(secret), "{summary}");
}

#[test]
fn missing_threads_give_empty_lists_and_machines_with_zero_counts() {
    let empty = |name: &str, is_self: bool| json!({ "name": name, "self": is_self, "online": is_self, "total": 0, "needs": 0, "working": 0 });
    let wanted = json!({
        "needs": 0, "working": 0, "total": 0, "needsRows": [], "workingRows": [], "machines": [empty("Alpha", true), empty("Bravo", false)],
    });
    for threads in [Value::Null, json!([]), json!({}), json!("alpha")] {
        assert_eq!(summary(threads), wanted);
    }
}

#[test]
fn an_approval_and_a_question_come_before_a_failed_task() {
    let summary = summary(busy(json!([
        { "id": "a", "pendingSource": "user-action", "alert": true }, { "id": "b", "pendingSource": "user-question", "alert": true },
        { "id": "c", "alert": true }, { "id": "d", "alert": "true" }, { "id": "e", "pendingSource": "user-question" },
    ])));
    let kinds = json!([["approval"], ["question"], ["failed"], ["done"], ["question"]]);
    assert_eq!(rows(&summary, "needsRows", &["kind"]), kinds);
    assert_eq!(rows(&summary, "workingRows", &["id"]), rows(&summary, "needsRows", &["id"]));
    assert!(summary["workingRows"].as_array().unwrap().iter().all(|row| row.get("kind").is_none()));
}

#[test]
fn the_texts_of_a_row_have_fallbacks_and_the_reply_has_exactly_its_keys_in_order() {
    let summary = summary(json!([
        {
            "id": "1", "pending": true, "title": "Alpha", "projectName": "ignored", "sourceLabel": "App", "providerLabel": "ignored",
            "provider": "bravo", "canOpen": true, "updatedAtMs": "99",
        },
        { "id": "2", "pending": true, "title": "", "projectName": "Bravo", "sourceLabel": 1, "providerLabel": "Provider", "provider": "", "canOpen": 1 },
        { "id": "3", "pending": true, "title": false, "projectName": "", "sourceLabel": "", "providerLabel": false, "provider": null, "canOpen": "true" },
    ]));
    let wanted = json!([
        { "id": "1", "title": "Alpha", "app": "App", "provider": "bravo", "kind": "done", "machine": 0, "atMs": 0, "canOpen": true },
        { "id": "2", "title": "Bravo", "app": "Provider", "provider": "codex", "kind": "done", "machine": 0, "atMs": 0, "canOpen": false },
        { "id": "3", "title": "Untitled session", "app": "", "provider": "codex", "kind": "done", "machine": 0, "atMs": 0, "canOpen": false },
    ]);
    assert_eq!(summary["needsRows"], wanted);
    let threads = json!([{
        "id": "a", "title": "Alpha", "sourceLabel": "App", "provider": "bravo", "pending": true, "state": "working", "updatedAtMs": 12.9,
        "workingSinceMs": 10.9, "canOpen": true,
    }]);
    let one = panel_summary(&board_of(&json!({ "threads": threads }), NOW), &machines()[..1]);
    let text = r#"{"needs":1,"working":1,"total":1,"needsRows":[{"id":"a","title":"Alpha","app":"App","provider":"bravo","kind":"done","machine":0,"atMs":12,"canOpen":true}],"workingRows":[{"id":"a","title":"Alpha","app":"App","provider":"bravo","machine":0,"atMs":10,"canOpen":true}],"machines":[{"name":"Alpha","self":true,"online":true,"total":1,"needs":1,"working":1}]}"#;
    assert_eq!(js::stringify(&one), text);
}

/// `asb-server.test.mjs` 630
#[test]
fn the_panel_is_a_local_get_route_with_the_summary_of_the_shared_list() {
    run(async {
        let threads =
            json!([{ "id": "alpha", "title": "Alpha", "pending": true, "state": "working", "updatedAtMs": 12 }]);
        let engine = setup("machines", threads.clone()).start().await;
        let machines = [machine("alpha", "Alpha é", true), machine("bravo", "Bravo", false)];
        let mut wanted = panel_summary(&board_of(&json!({ "threads": threads }), NOW), &machines);
        wanted["accent"] = "".into();
        let base = engine.base();
        for headers in
            [&[][..], &[("origin", &*base), ("sec-fetch-site", "same-origin")], &[("sec-fetch-site", "none")]]
        {
            let answer = engine.get_with("/api/panel?force=1", headers).await;
            assert_eq!((answer.status, &*answer.body), (200, &*js::stringify(&wanted)));
            assert_eq!(answer.header("cache-control"), Some("no-store"));
            assert_eq!(answer.header("content-type"), Some("application/json; charset=utf-8"));
        }
        assert_eq!(engine.loads(), 1);
        let post = engine.post(PANEL, &json!({})).await;
        assert_eq!((post.status, post.header("allow")), (405, Some("GET")));
        for (header, error) in [
            (("host", "example.test"), "Use the local ASB address."),
            (("origin", "http://example.test"), "Use the local ASB API."),
            (("sec-fetch-site", "cross-site"), "Use the local ASB API."),
        ] {
            assert_eq!(engine.get_with(PANEL, &[header]).await.error(), (403, error.to_owned()));
        }
    });
}

/// `asb-server.test.mjs` 664 and 743
#[test]
fn each_dashboard_event_has_the_tag_of_the_panel_reply_with_the_current_accent() {
    run(async {
        let threads =
            json!([{ "id": "alpha", "title": "Alpha", "pending": true, "state": "working", "updatedAtMs": 12 }]);
        let engine = setup("machines", threads).start().await;
        let board = engine.server.dashboard(false).await.unwrap();
        tick().await;
        let events = engine.events("").await;
        let next = async || {
            engine.server.invalidate_dashboard("made-up", Invalidation::IN_PLACE);
            tick().await;
            let changes = events.data(&engine, "dashboard").await;
            let panel = engine.get(PANEL).await;
            let tag = str(&changes[0]["panel"]).to_owned();
            assert_eq!((changes.len(), &*tag), (1, &tag_of(&panel.body)[1..17]));
            tag
        };
        let first = next().await;
        assert_eq!(next().await, first);
        board.borrow_mut().threads[0].set("pending", false);
        let counted = next().await;
        assert_ne!(counted, first);
        for accent in ["#3584E4", "#ABCDEF"] {
            let mut colors = Map::new();
            for name in ["background", "text", "accent", "muted", "divider", "success", "warning"] {
                colors.insert(name.to_owned(), if name == "accent" { accent.into() } else { "#101010".into() });
            }
            let palette = json!({ "mode": "custom", "colors": colors });
            assert_eq!(engine.post("/api/palette", &palette).await.status, 200);
            tick().await;
            events.take(&engine).await;
            assert_ne!(next().await, counted);
            assert_eq!(engine.get(PANEL).await.json()["accent"], accent.to_lowercase());
        }
    });
}

/// `asb-server.test.mjs` 700
#[test]
fn the_panel_needs_its_machines_and_hides_the_error_of_a_read() {
    run(async {
        let plain = setup("", json!([])).start().await;
        assert_eq!(plain.get(PANEL).await.error(), (404, NO_ROUTE.to_owned()));
        for name in ["machines", "load"] {
            let engine = setup("machines", json!([])).start().await;
            engine.fakes.fail(name, 0, "synthetic failure");
            let failed = engine.get(PANEL).await;
            assert_eq!(failed.error(), (500, "ASB cannot read the sessions.".to_owned()));
            assert_eq!(failed.header("cache-control"), Some("no-store"));
        }
    });
}
