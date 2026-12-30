//! The windows of the board: their reports, event streams, `show-window`, the sound, and the watch of the connector inbox.

use asb_core::local_http::DEFAULT_BODY_LIMIT;
use std::path::Path;

use asb_core::connector::{Field, LockWait, ack_inbox, connector_inbox_dir, queue_inbox_message};

use super::*;

/// The ID of a made-up window.
pub(super) fn window(number: usize) -> String {
    format!("123e4567-e89b-12d3-a456-{number:012}")
}

/// The report of a window.
pub(super) fn report(number: usize) -> Value {
    json!({
        "clientId": window(number), "sourcesRevision": services::hex(), "profilesRevision": null, "profilesVisible": false, "dirty": false,
    })
}

const UI: &str = "/api/agent/ui";

impl Engine {
    async fn report(&self, body: &Value) -> Answer {
        self.post(UI, body).await
    }

    async fn windows(&self) -> Vec<Value> {
        self.get("/api/agent/status").await.json()["ui"]["clients"].as_array().unwrap().clone()
    }

    async fn show(&self, name: &str) -> bool {
        self.post("/api/engine/show-window", &json!({ "window": name })).await.json()["shown"] == true
    }
}

fn at_time(report: Value, at_ms: i64) -> Value {
    let mut report = report;
    report["reportedAtMs"] = at_ms.into();
    report
}

fn closed(number: usize) -> Value {
    json!({ "clientId": window(number), "closed": true })
}

#[test]
fn reports_reject_unknown_fields_bad_values_malformed_json_and_large_bodies() {
    run(async {
        let engine = setup("", json!([])).start().await;
        let invalid = (400, "Invalid ASB UI report.".to_owned());
        for body in ["{", "null", "[]", "false", "{}"] {
            assert_eq!(engine.post_with(UI, body, &[]).await.error(), invalid, "{body}");
        }
        for (name, value) in [
            ("clientId", json!("not-a-uuid")),
            ("clientId", Value::Null),
            ("sourcesRevision", json!("old")),
            ("sourcesRevision", json!(1)),
            ("sourcesRevision", json!("A".repeat(64))),
            ("profilesRevision", json!("")),
            ("profilesRevision", json!([])),
            ("profilesVisible", json!(1)),
            ("dirty", json!("true")),
            ("extra", json!(true)),
        ] {
            let mut body = report(1);
            body[name] = value;
            assert_eq!(engine.report(&body).await.error(), invalid, "{body}");
        }
        assert_eq!(engine.post_with(UI, &" ".repeat(DEFAULT_BODY_LIMIT + 1), &[]).await.status, 413);
        assert_eq!(engine.windows().await, NONE);
    });
}

#[test]
fn a_report_replaces_the_last_one_of_its_window_and_16_windows_stay_for_45_seconds() {
    run(async {
        let engine = setup("", json!([])).start().await;
        let answer = engine.report(&report(0)).await;
        assert_eq!(answer.json(), json!({ "received": true, "reportedAtMs": NOW }));
        engine.clock.add(1);
        // The status has the keys in the order of the report.
        let changed = json!({
            "dirty": true, "profilesVisible": true, "clientId": window(0), "profilesRevision": "b".repeat(64), "sourcesRevision": null,
        });
        engine.report(&changed).await;
        let status = engine.get("/api/agent/status").await;
        let wanted = js::stringify(&at_time(changed, NOW + 1));
        assert!(status.body.ends_with(&format!("\"ui\":{{\"clients\":[{wanted}]}}}}")), "{}", status.body);
        for number in 1..=16 {
            engine.clock.add(1);
            engine.report(&report(number)).await;
        }
        let windows = engine.windows().await;
        assert_eq!(windows.len(), 16);
        assert!(windows.iter().all(|report| report["clientId"] != *window(0)));
        engine.clock.add(44_999);
        assert_eq!(engine.windows().await.len(), 1);
        assert!(engine.server.is_board_open());
        engine.clock.add(1);
        assert_eq!(engine.windows().await.len(), 0);
        assert!(!engine.server.is_board_open());
    });
}

#[test]
fn an_open_event_stream_keeps_its_window_and_the_45_seconds_start_at_its_end() {
    run(async {
        let engine = setup("", json!([])).start().await;
        engine.report(&report(1)).await;
        let stream = engine.events(&format!("?ui={}", window(1))).await;
        assert_eq!(stream.data(&engine, "connected").await[0]["uiClient"], true);
        let other = engine.events("?ui=not-a-uuid").await;
        assert_eq!(other.data(&engine, "connected").await[0].get("uiClient"), None);
        engine.clock.add(600_000);
        // The status shows the held report as a current one.
        assert_eq!(engine.windows().await, [at_time(report(1), NOW + 600_000)]);
        // A second stream of the window holds it when the first one ends.
        let second = engine.events(&format!("?ui={}", window(1))).await;
        engine.leave(stream).await;
        engine.clock.add(600_000);
        assert_eq!(engine.windows().await, [at_time(report(1), NOW + 1_200_000)]);
        engine.leave(second).await;
        engine.clock.add(44_999);
        assert_eq!(engine.windows().await, [at_time(report(1), NOW + 1_200_000)]);
        engine.clock.add(1);
        assert_eq!(engine.windows().await.len(), 0);
    });
}

#[test]
fn a_final_report_removes_only_its_window_and_reports_still_in_flight_do_nothing() {
    run(async {
        let engine = setup("", json!([])).start().await;
        engine.report(&report(1)).await;
        engine.report(&report(2)).await;
        let mut full = report(1);
        full["closed"] = true.into();
        for body in [
            json!({ "clientId": window(1), "closed": false }),
            json!({ "clientId": window(1), "closed": 1 }),
            json!({ "closed": true }),
            json!({ "clientId": "invalid", "closed": true }),
            json!({ "clientId": window(1), "closed": true, "dirty": false }),
            full,
        ] {
            assert_eq!(engine.report(&body).await.status, 400, "{body}");
        }
        for _ in 0..2 {
            assert_eq!(engine.report(&closed(1)).await.status, 200);
        }
        assert_eq!(engine.report(&report(1)).await.status, 200);
        assert_eq!(engine.windows().await, [at_time(report(2), NOW)]);
        engine.report(&closed(2)).await;
        engine.clock.add(44_999);
        engine.report(&report(1)).await;
        assert_eq!(engine.windows().await.len(), 0);
        engine.clock.add(1);
        engine.report(&report(1)).await;
        assert_eq!(engine.windows().await.len(), 1);
    });
}

#[test]
fn show_window_needs_the_token_and_one_known_window_and_goes_only_to_a_reporting_board() {
    run(async {
        let engine = setup("", json!([])).start().await;
        let events = engine.events("").await;
        let path = "/api/engine/show-window";
        for token in ["", "wrong"] {
            let denied = engine.post_with(path, "{\"window\":\"usage\"}", &[("x-asb-source-token", token)]).await;
            let error = "Use the current ASB source token to open an ASB window.";
            assert_eq!(denied.error(), (403, error.to_owned()));
        }
        let get = engine.get(path).await;
        assert_eq!((get.status, get.header("allow")), (405, Some("POST")));
        for body in [
            "{}",
            "{\"window\":\"x\"}",
            "{\"window\":\"Board\"}",
            "{\"window\":\"preferences\"}",
            "{\"window\":\"messages\",\"x\":1}",
            "[]",
            "null",
            "\"usage\"",
            "{",
            &" ".repeat(1025),
        ] {
            let invalid = engine.post_with(path, body, &[]).await;
            assert_eq!(invalid.error(), (400, "Invalid window request.".to_owned()), "{body}");
        }
        assert!(!engine.show("board").await);
        engine.report(&report(1)).await;
        engine.report(&report(2)).await;
        assert!(engine.show("usage").await);
        engine.report(&closed(2)).await;
        assert!(engine.show("messages").await);
        assert!(engine.show("board").await);
        // A new report of the first window after the third one moves it to the end again.
        engine.report(&report(3)).await;
        engine.report(&report(1)).await;
        engine.clock.add(3000);
        assert!(engine.show("search").await);
        engine.report(&closed(3)).await;
        engine.report(&closed(1)).await;
        assert!(!engine.show("usage").await);
        engine.report(&report(4)).await;
        engine.clock.add(45_000);
        assert!(!engine.show("usage").await);
        let shown = |name: &str, number| {
            format!("show-window\ndata: {{\"window\":\"{name}\",\"clientId\":\"{}\"}}", window(number))
        };
        let raise = "asb-raise\ndata: {\"app\":\"local.asb.AgentSwitchBoard.desktop\"}".to_owned();
        let wanted =
            [shown("usage", 2), shown("messages", 1), shown("board", 1), raise.clone(), shown("search", 1), raise];
        assert_eq!(events.take(&engine).await[1..], wanted);
    });
}

/// `asb-sounds.test.mjs` 681, 689, 716: the board that reported last plays the sound.
#[test]
fn the_sound_of_the_engine_goes_to_the_board_that_reported_last() {
    run(async {
        let engine = setup("", json!([])).start().await;
        let events = engine.events("").await;
        assert!(!engine.server.play_board_sound("/made-up/done.wav"));
        engine.report(&report(1)).await;
        engine.report(&report(2)).await;
        assert!(!engine.server.play_board_sound(""));
        assert!(engine.server.play_board_sound("/made-up/done.wav"));
        engine.report(&report(1)).await;
        assert!(engine.server.play_board_sound("/made-up/failed.wav"));
        engine.clock.add(45_000);
        assert!(!engine.server.play_board_sound("/made-up/done.wav"));
        let sound = |file: &str, number| json!({ "file": file, "clientId": window(number) });
        let wanted = [sound("/made-up/done.wav", 2), sound("/made-up/failed.wav", 1)];
        assert_eq!(events.data(&engine, "sound").await, wanted);
    });
}

#[test]
fn only_a_service_engine_tells_that_each_change_of_the_list_has_an_event() {
    run(async {
        for is_service in [true, false] {
            let engine = Setup { is_service, ..setup("", json!([])) }.start().await;
            let client = engine.events("").await;
            assert_eq!(client.data(&engine, "connected").await[0]["listEvents"], is_service);
        }
    });
}

/// `switchboard-refresh.test.mjs` 326.
#[test]
fn event_streams_enforce_the_host_the_origin_and_the_method_and_give_no_cors_permission() {
    run(async {
        let engine = setup("", json!([])).start().await;
        let path = "/api/events";
        let base = engine.base();
        for header in [
            ("host", "example.invalid"),
            ("origin", "https://example.invalid"),
            ("origin", &*base.replace("http:", "https:")),
            ("origin", "null"),
            ("sec-fetch-site", "cross-site"),
        ] {
            let refused = engine.get_with(path, &[header]).await;
            assert_eq!((refused.status, refused.header("access-control-allow-origin")), (403, None), "{header:?}");
        }
        let post = engine.post(path, &json!({})).await;
        assert_eq!((post.status, post.header("allow")), (405, Some("GET")));
        let options = engine.request("OPTIONS", path, &[("origin", &base)], None).await;
        assert_eq!((options.status, options.header("allow")), (405, Some("GET")));
        // The head of a good stream.
        let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {base}\r\n\r\n", engine.port);
        let stream = engine.connect(request.as_bytes()).await;
        let mut data = vec![0; 4096];
        let mut length = 0;
        until("head", || engine.server.snapshot().activity().clients == 1).await;
        while !data[..length].windows(4).any(|part| part == b"\r\n\r\n") {
            match stream.try_read(&mut data[length..]) {
                Ok(count) => length += count,
                Err(_) => yield_now().await,
            }
        }
        let head = String::from_utf8_lossy(&data[..length]).to_lowercase();
        for line in [
            "http/1.1 200 ok",
            "content-type: text/event-stream; charset=utf-8",
            "cache-control: no-cache, no-transform",
            "connection: keep-alive",
            // The same ones as each other reply after the checks.
            "x-content-type-options: nosniff",
            "cross-origin-resource-policy: same-origin",
            "content-security-policy: default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'",
        ] {
            assert!(head.contains(&format!("{line}\r\n")), "{line}: {head}");
        }
        assert!(!head.contains("access-control"), "{head}");
    });
}

/// The last test of `asb-server.test.mjs`.
#[test]
fn the_connector_inbox_is_read_only_and_tells_the_board_of_each_message() {
    run(async {
        let engine = setup("", json!([])).start().await;
        let path = "/api/connector/inbox";
        let env = env(&[
            ("XDG_CONFIG_HOME", &at(&engine.folder, "config")),
            ("XDG_STATE_HOME", &at(&engine.folder, "state")),
        ]);
        assert_eq!(engine.get(path).await.json(), json!({ "accounts": [] }));
        std::fs::create_dir_all(at(&engine.folder, "config/asb")).unwrap();
        let file = at(&engine.folder, "config/asb/connector.json");
        std::fs::write(&file, "{\"schema\":2,\"connectors\":{\"work\":{}}}").unwrap();
        let folder = connector_inbox_dir(&env, Platform::Linux, "");
        let is_changed = |event: &Value| event["reason"] == "connector-inbox";
        let plain = engine.events("").await;
        settle_files().await;
        assert!(!plain.data(&engine, "dashboard").await.iter().any(is_changed));
        let client = engine.events(&format!("?ui={}", window(1))).await;
        // The first scan, then one for each change of the folder. The folder above it is there first.
        let changed = async |what: &str| {
            let start = Instant::now();
            while !client.data(&engine, "dashboard").await.iter().any(is_changed) {
                assert!(start.elapsed() < Duration::from_secs(20), "no event: {what}");
                settle_files().await;
            }
        };
        changed("first scan").await;
        for step in 0..2 {
            let (folder, from) = (folder.clone(), if step == 0 { "PC" } else { "Laptop" });
            let queue = tokio::task::spawn_blocking(move || {
                let (from, text) = (Some(Field::Text(from)), Field::Text("private"));
                let wait = LockWait::blocking(2000.0);
                queue_inbox_message(Path::new(&folder), "work", from, text, NOW as f64 + step as f64, wait)
            });
            until("message", || queue.is_finished()).await;
            queue.await.unwrap().unwrap();
            // The folder came after the start of the watch, and its parent too: the timer finds it.
            if step == 0 {
                tokio::time::advance(Duration::from_secs(5)).await;
            }
            changed(["new folder", "next message"][step]).await;
        }
        let reply = engine.get(path).await;
        assert_eq!((reply.status, reply.header("cache-control")), (200, Some("no-store")));
        assert_eq!(
            reply.json(),
            json!({ "accounts": [{
            "label": "work", "app": "claude-duet", "appName": "Claude Duet", "title": "work", "waiting": 2,
            "oldestAtMs": NOW, "newestAtMs": NOW + 1, "from": ["Laptop", "PC"],
        }] })
        );
        let acknowledged = tokio::task::spawn_blocking(move || {
            ack_inbox(Path::new(&folder), "work", 2.0, NOW as f64, LockWait::blocking(2000.0))
        });
        until("acknowledgment", || acknowledged.is_finished()).await;
        acknowledged.await.unwrap().unwrap();
        changed("acknowledgment").await;
        assert_eq!(engine.post(path, &json!({})).await.status, 405);
        // No watch runs without a window.
        engine.leave(client).await;
        plain.take(&engine).await;
        std::fs::write(&file, "{}").unwrap();
        tokio::time::advance(Duration::from_secs(5)).await;
        settle_files().await;
        assert!(!plain.data(&engine, "dashboard").await.iter().any(is_changed));
    });
}

/// RTC-164, RTC-236, RTC-243. The made-up time stands still, so nothing here waits for a timer.
#[test]
fn the_end_of_the_last_window_stream_ends_the_inbox_watch_at_once() {
    run(async {
        let engine = setup("", json!([])).start().await;
        let env = env(&[("XDG_STATE_HOME", &at(&engine.folder, "state"))]);
        let folder = connector_inbox_dir(&env, Platform::Linux, "");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(at(&engine.folder, "config/asb")).unwrap();
        std::fs::write(at(&engine.folder, "config/asb/connector.json"), "{\"schema\":2,\"connectors\":{\"work\":{}}}")
            .unwrap();
        let changes = async |client: &Client| {
            settle_files().await;
            let events = client.data(&engine, "dashboard").await;
            events.iter().filter(|event| event["reason"] == "connector-inbox").count()
        };
        let plain = engine.events("").await;
        // The same window comes back at once, and then another one: each has a new watch with no last summary.
        for number in [1, 1, 2] {
            let client = engine.events(&format!("?ui={}", window(number))).await;
            assert_eq!((changes(&client).await, changes(&plain).await), (1, 1), "{number}");
            engine.leave(client).await;
        }
        let queue = tokio::task::spawn_blocking(move || {
            let (from, text) = (Some(Field::Text("PC")), Field::Text("private"));
            queue_inbox_message(Path::new(&folder), "work", from, text, NOW as f64, LockWait::blocking(2000.0))
        });
        until("message", || queue.is_finished()).await;
        queue.await.unwrap().unwrap();
        assert_eq!(changes(&plain).await, 0);
    });
}
