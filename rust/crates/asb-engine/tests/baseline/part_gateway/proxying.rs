//! The route allowlist, and the way of a request to the loopback server and back.

use asb_core::activity::messages::Machine;
use asb_core::row::Row;
use asb_engine::board::{Board, BuildOptions, RowState, build_switchboard_dashboard};
use asb_engine::pending::{Mark, PendingTracker};
use asb_engine::sounds::{Sound, SoundBaseline, sound_baseline, sound_events};
use flate2::Compression;
use flate2::write::GzEncoder;

use super::*;
use crate::part_rows::thread;

/// The gateway with the text switch on, and the token of its phone.
async fn with_text(answer: Answer) -> (Fixture, String) {
    let f = fixture(Setup { answer, ..Setup::default() }).await;
    let token = f.token().await;
    f.enable(json!({ "sendText": true })).await;
    (f, token)
}

/// Level 1 makes a second compression observable even when the JSON is the same.
fn zip(text: &str) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(1));
    std::io::Write::write_all(&mut encoder, text.as_bytes()).unwrap();
    encoder.finish().unwrap()
}

fn json_reply(status: u16) -> Reply {
    Reply::new(status).header("content-type", "application/json")
}

const GZIP: &[(&str, &str)] = &[("accept-encoding", "gzip")];

#[test]
fn the_route_allowlist_blocks_other_apis_and_checks_methods_before_bearer_auth() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        let long = format!("/phone/v1/threads/{}/open", "x".repeat(513));
        for path in [
            "/phone/v1/sources",
            "/api/dashboard",
            "/api/palette",
            "/phone/v1/palette",
            "/phone/v1/threads/x/delete",
            "/phone/v1/threads/x/mutes",
            "/phone/v1/settings/phone",
            "/phone/v1/threads//open",
            &long,
            "/phone/v1/threads/x/y/open",
            "/phone/v1/events",
            "/api/events",
            "/phone/v1/settings/raise",
            "/phone/v1/transcribe",
        ] {
            assert_eq!(f.post_json(path, &token, json!({})).await.both(), no_route(), "{path}");
        }
        for path in "/api/sources /api/phone /api/phone/settings /api/phone/devices/012345abcdef/permissions
            /phone/v1/devices/012345abcdef/permissions /api/palette /api/panel /phone/v1/panel /api/agent/status /api/agent/ui
            /phone/v1/agent/status /phone/v1/agent/ui /api/engine/stop /phone/v1/engine/stop /api/engine/show-window
            /phone/v1/engine/show-window /api/agent/resolve-session /phone/v1/agent/resolve-session /api/agent/resolve-bound
            /phone/v1/agent/resolve-bound /api/agent/list-references /phone/v1/agent/list-references /api/relay/homes
            /api/relay/remote-peers /api/relay/send /phone/v1/relay/send /api/bridge /api/bridge/install /phone/v1/bridge
            /phone/v1/bridge/install /api/usage/export /api/usage/import /api/usage/backup /api/usage/backup/settings
            /api/usage/backup/now /phone/v1/usage/backup /phone/v1/usage/backup/now"
            .split_whitespace()
        {
            assert_eq!(f.get(path, &token).await.both(), no_route(), "{path}");
            assert_eq!(f.post_json(path, &token, json!({})).await.both(), no_route(), "{path}");
        }
        for (path, method, allow) in [
            ("/phone/v1/hello", "POST", "GET"),
            ("/phone/v1/dashboard", "POST", "GET"),
            ("/phone/v1/pair", "GET", "POST"),
            ("/phone/v1/settings/unread", "GET", "POST"),
            ("/phone/v1/threads/x/open", "GET", "POST"),
        ] {
            let reply = f.ask(path, Ask { method: Some(method), ..Ask::default() }).await;
            assert_eq!(reply.both(), error(405, "Method not allowed."));
            assert_eq!(reply.header("allow").as_deref(), Some(allow));
        }
        assert_eq!(f.ask("http://[", Ask::default()).await.both(), error(400, "Invalid request URL."));
        assert!(f.seen().is_empty());
    });
}

/// The allowlist and the engine see the same path, so no spelling of a target reaches a route that is not on the list.
#[test]
fn no_spelling_of_a_target_leaves_the_allowlist() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        for target in [
            "/phone/v1/../../api/engine/stop",
            "/phone/v1/threads/%2e%2e/%2E./.%2e/api/engine/stop",
            "/phone/v1/threads/x/open/../../../../../api/engine/stop",
            "/phone/v1\\..\\..\\api\\engine\\stop",
            "//127.0.0.1/api/engine/stop",
            "http://127.0.0.1/api/engine/stop",
            "https://127.0.0.1/phone/v1/../../api/engine/stop",
            "/phone/v1%2fthreads/x/open",
        ] {
            assert_eq!(f.post_json(target, &token, json!({})).await.both(), no_route(), "{target}");
        }
        // The path of another scheme keeps its backslashes, and the engine would read them as slashes.
        let target = "asb://other/phone/v1/threads/..\\..\\other/open";
        assert_eq!(f.post_json(target, &token, json!({})).await.both(), error(400, "Invalid request URL."));
        assert!(f.seen().is_empty());
        for (target, forwarded) in [
            ("/phone/v1/threads/a/../b/pin", "/api/threads/b/pin"),
            ("/phone/v1/threads\\a/%2e%2e/b\\pin", "/api/threads/b/pin"),
            ("//other/phone/v1/threads/b/pin", "/api/threads/b/pin"),
            ("/phone/v1/threads/a%2f..%2f..%2fengine/pin", "/api/threads/a%2f..%2f..%2fengine/pin"),
        ] {
            assert_eq!(f.post_json(target, &token, json!({})).await.status, 200, "{target}");
            assert_eq!(f.seen_urls(), [forwarded], "{target}");
        }
    });
}

#[test]
fn phone_gateway_rejects_the_agent_route_before_forwarding() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        f.close_loopback().await;
        for path in ["/phone/v1/agent/open-session", "/api/agent/open-session", "/api/threads/x/open"] {
            assert_eq!(f.post_json(path, &token, json!({ "via": "resume" })).await.status, 404);
        }
        // The phone open route forwards a resume to the engine, which checks the row (no engine runs here).
        assert_eq!(f.post_json("/phone/v1/threads/x/open", &token, json!({ "via": "resume" })).await.status, 502);
    });
}

#[test]
fn the_proxy_adds_local_host_and_origin_strips_other_headers_and_preserves_etag_and_304() {
    local(async {
        let answer = answer(|record| {
            let status = if record.header("if-none-match") == Some("\"test\"") { 304 } else { 200 };
            json_reply(status)
                .header("etag", "\"test\"")
                .header("cache-control", "public, max-age=3600")
                .header("set-cookie", "private=1")
                .header("x-private", "hidden")
                .chunked(r#"{"ok":true}"#)
        });
        let f = fixture(Setup { answer, ..Setup::default() }).await;
        let token = f.token().await;
        let host = format!("127.0.0.1:{}", f.loopback.address().port());
        for action in
            "open mark-read mark-unread pin unpin move-pin discard-result keep-result drawer-in drawer-out".split(' ')
        {
            let body =
                if action == "move-pin" { json!({ "targetId": "next", "placement": "after" }) } else { json!({}) };
            let headers = [
                ("cookie", "secret=1"),
                ("origin", "https://untrusted.invalid"),
                ("x-asb-source-token", "secret"),
                ("sec-fetch-site", "cross-site"),
                ("x-other", "1"),
            ];
            let ask = Ask {
                method: Some("POST"),
                token: Some(&token),
                body: body_of(body.clone()),
                headers: headers.map(|(name, value)| (name, value.to_owned())).to_vec(),
                ..Ask::default()
            };
            let reply = f.ask(&format!("/phone/v1/threads/source%3Aid/{action}?ignored=1"), ask).await;
            assert_eq!((reply.status, &*reply.text()), (200, r#"{"ok":true}"#));
            assert_eq!(reply.header("cache-control").as_deref(), Some("no-store"));
            assert_eq!((reply.header("set-cookie"), reply.header("x-private")), (None, None));
            let seen = f.seen().remove(0);
            assert_eq!(seen.url, format!("/api/threads/source%3Aid/{action}"));
            assert_eq!((seen.header("host"), seen.header("origin")), (Some(&*host), Some(&*format!("http://{host}"))));
            assert_eq!(seen.header("content-type"), Some("application/json"));
            for name in ["authorization", "cookie", "x-asb-source-token", "sec-fetch-site", "x-other"] {
                assert_eq!(seen.header(name), None);
            }
            // An open from the phone sends no body; every other action keeps the phone's object.
            assert_eq!(seen.text(), if action == "open" { String::new() } else { body.to_string() });
        }
        let unread = json!({ "persistentUnread": true });
        assert_eq!(f.post_json("/phone/v1/settings/unread", &token, unread).await.status, 200);
        assert_eq!(f.seen_urls(), ["/api/settings/unread"]);
        let tag = [("if-none-match", "\"test\"")];
        let cached = f.get_with("/phone/v1/dashboard?force=1&extra=secret", &token, &tag).await;
        assert_eq!((cached.status, cached.raw.len()), (304, 0));
        assert_eq!(cached.header("etag").as_deref(), Some("\"test\""));
        assert_eq!(cached.header("cache-control").as_deref(), Some("no-store"));
        assert_eq!(cached.header("x-content-type-options").as_deref(), Some("nosniff"));
        let seen = f.seen().remove(0);
        assert_eq!((&*seen.url, seen.header("if-none-match")), ("/api/dashboard?force=1&text=1", Some("\"test\"")));
        assert_eq!(seen.header("origin"), None);
        f.get("/phone/v1/dashboard?force=1&archived=1&extra=secret", &token).await;
        f.get("/phone/v1/dashboard?force=true&archived=true&extra=secret", &token).await;
        assert_eq!(f.seen_urls(), ["/api/dashboard?force=1&text=1&archived=1", "/api/dashboard?text=1"]);
    });
}

#[test]
fn the_list_and_activity_proxy_pass_engine_gzip_bytes_unchanged_and_request_plain_for_a_plain_phone() {
    local(async {
        let rows: Vec<Value> = (0..80).map(|id| json!({ "id": id, "status": "idle" })).collect();
        let body = json!({ "rows": rows }).to_string();
        let packed = zip(&body);
        let (plain, zipped) = (body.clone(), packed.clone());
        let answer = answer(move |record| {
            let is_cached = record.header("if-none-match") == Some("\"engine\"");
            let head = json_reply(if is_cached { 304 } else { 200 }).header("etag", "\"engine\"");
            match record.header("accept-encoding") {
                _ if is_cached => head,
                Some("gzip") => head.header("content-encoding", "gzip").chunked(zipped.clone()),
                _ => head.chunked(plain.clone()),
            }
        });
        let f = fixture(Setup { answer, ..Setup::default() }).await;
        let token = f.token().await;
        for path in ["/phone/v1/dashboard", "/phone/v1/activity/messages", "/phone/v1/activity/usage"] {
            let zipped = f.get_with(path, &token, GZIP).await;
            assert_eq!(f.seen()[0].header("accept-encoding"), Some("gzip"));
            assert_eq!((zipped.status, zipped.header("content-encoding").as_deref()), (200, Some("gzip")));
            assert_eq!(zipped.header("vary").as_deref(), Some("Accept-Encoding"));
            assert_eq!(zipped.raw, packed);
            assert_eq!(zipped.unzipped(), body);
            for headers in [&[][..], &[("accept-encoding", "gzip;q=0")]] {
                let plain = f.get_with(path, &token, headers).await;
                assert_eq!(f.seen()[0].header("accept-encoding"), None);
                assert_eq!((plain.header("content-encoding"), plain.text()), (None, body.clone()));
            }
            let headers = [GZIP[0], ("if-none-match", "\"engine\"")];
            let cached = f.get_with(path, &token, &headers).await;
            assert_eq!((cached.status, cached.raw.len(), cached.header("content-encoding")), (304, 0, None));
            assert_eq!(cached.header("etag").as_deref(), Some("\"engine\""));
            f.seen();
        }
    });
}

#[test]
fn the_dashboard_reply_is_gzip_only_when_the_phone_accepts_it_and_has_vary_when_the_loopback_server_answers() {
    local(async {
        let threads: Vec<Value> =
            (0..200).map(|number| json!({ "id": format!("thread-{number}"), "state": "idle" })).collect();
        let dashboard = json!({ "threads": threads }).to_string();
        let text = dashboard.clone();
        let answer = answer(move |record| {
            if record.url.starts_with("/api/threads/") {
                return json_reply(200).chunked(text.clone());
            }
            let is_cached = record.header("if-none-match") == Some("\"v1\"");
            let head = json_reply(if is_cached { 304 } else { 200 }).header("etag", "\"v1\"");
            if is_cached { head } else { head.chunked(text.clone()) }
        });
        let f = fixture(Setup { answer, ..Setup::default() }).await;
        let token = f.token().await;
        let zipped = f.get_with("/phone/v1/dashboard", &token, GZIP).await;
        assert_eq!((zipped.status, zipped.header("content-encoding").as_deref()), (200, Some("gzip")));
        assert_eq!(zipped.header("vary").as_deref(), Some("Accept-Encoding"));
        assert_eq!(zipped.header("etag").as_deref(), Some("\"v1\""));
        assert_eq!(zipped.header("content-type").as_deref(), Some("application/json"));
        assert_eq!(zipped.unzipped(), dashboard);
        assert!(zipped.raw.len() < dashboard.len() / 5);
        for headers in [&[][..], &[("accept-encoding", "gzip;q=0")]] {
            let plain = f.get_with("/phone/v1/dashboard", &token, headers).await;
            assert_eq!((plain.status, plain.header("content-encoding"), plain.text()), (200, None, dashboard.clone()));
            assert_eq!(plain.header("vary").as_deref(), Some("Accept-Encoding"));
            assert_eq!(plain.header("etag").as_deref(), Some("\"v1\""));
        }
        let headers = [GZIP[0], ("if-none-match", "\"v1\"")];
        let cached = f.get_with("/phone/v1/dashboard", &token, &headers).await;
        assert_eq!((cached.status, cached.raw.len(), cached.header("content-encoding")), (304, 0, None));
        assert_eq!(cached.header("vary").as_deref(), Some("Accept-Encoding"));
        let ask = Ask {
            method: Some("POST"),
            token: Some(&token),
            body: body_of(json!({})),
            headers: vec![("accept-encoding", "gzip".into())],
            ..Ask::default()
        };
        let action = f.ask("/phone/v1/threads/x/open", ask).await;
        assert_eq!((action.status, action.text()), (200, dashboard));
        assert_eq!((action.header("content-encoding"), action.header("vary")), (None, None));
        f.close_loopback().await;
        let failed = f.get_with("/phone/v1/dashboard", &token, GZIP).await;
        assert_eq!(failed.both(), error(502, "ASB is not answering."));
        assert_eq!(failed.header("content-encoding"), None);
    });
}

#[test]
fn an_open_from_the_phone_drops_its_activation_token_and_forwards_only_allowed_via_values() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        // A phone body with a token is dropped, not an error; the engine gets an empty body and opens the row.
        // Only the exact body {"via":"resume"|"cli"|"rune"} goes on; every other body is dropped too.
        let resume = r#"{"via":"resume"}"#;
        let cli = r#"{"via":"cli"}"#;
        let rune = r#"{"via":"rune"}"#;
        for (body, wanted) in [
            (r#"{"activationToken":"phone-token"}"#, ""),
            ("{}", ""),
            (resume, resume),
            (r#" { "via" : "resume" } "#, resume),
            (cli, cli),
            (r#" { "via" : "cli" } "#, cli),
            (rune, rune),
            (r#" { "via" : "rune" } "#, rune),
            (r#"{"via":"other"}"#, ""),
            (r#"{"via":"resume","x":1}"#, ""),
            (r#"{"via":"resume","activationToken":"phone-token"}"#, ""),
            ("not json", ""),
        ] {
            assert_eq!(f.post("/phone/v1/threads/x/open", &token, body).await.status, 200);
            let seen = f.seen().remove(0);
            assert_eq!((&*seen.url, &*seen.text()), ("/api/threads/x/open", wanted), "{body}");
            assert_eq!(seen.header("content-length"), Some(&*wanted.len().to_string()));
        }
    });
}

#[test]
fn the_activity_routes_proxy_only_a_valid_period_ask_for_messages_with_no_text_gzip_like_the_dashboard_and_the_thread_is_off_by_default()
 {
    local(async {
        let messages: Vec<Value> =
            (0..100).map(|number| json!({ "id": format!("m-{number}"), "status": "accepted" })).collect();
        // The usage reply passes as it is, with its sessions.
        let body =
            json!({ "messages": messages, "sessions": { "rows": [{ "id": "s-1", "cost": 0.5 }], "counts": {} } });
        let body = body.to_string();
        let f = fixture(Setup { answer: json_answer(&body), ..Setup::default() }).await;
        let token = f.token().await;
        let path = "/phone/v1/activity/messages?period=24h&a=x&b=y&seat=z&force=1&text=1";
        let zipped = f.get_with(path, &token, GZIP).await;
        assert_eq!((zipped.status, zipped.unzipped()), (200, body.clone()));
        assert_eq!(zipped.header("cache-control").as_deref(), Some("no-store"));
        assert_eq!(f.get("/phone/v1/activity/usage?period=90d&period=7d&x=1", &token).await.text(), body);
        for path in ["usage?period=all", "messages", "usage"] {
            assert_eq!(f.get(&format!("/phone/v1/activity/{path}"), &token).await.status, 200);
        }
        assert_eq!(
            f.seen_urls(),
            [
                "/api/activity/messages?period=24h&text=0",
                "/api/activity/usage?period=90d",
                "/api/activity/usage?period=all",
                "/api/activity/messages?period=7d&text=0",
                "/api/activity/usage?period=30d"
            ]
        );
        for path in "messages?period=91d usage?period=91d messages?period=90d messages?period=all messages?period=1y usage?period="
            .split(' ')
        {
            let reply = f.get(&format!("/phone/v1/activity/{path}"), &token).await;
            assert_eq!(reply.both(), error(400, "Invalid period."), "{path}");
        }
        for path in ["/phone/v1/activity/messages?period=7d", "/phone/v1/activity/usage?period=7d"] {
            assert_eq!(f.ask(path, Ask::default()).await.status, 401);
            assert_eq!(f.post_json(path, &token, json!({})).await.status, 405);
        }
        f.save(json!({ "sendText": false })).await.unwrap();
        for path in [
            "/phone/v1/activity/thread?period=7d&seat=x",
            "/phone/v1/activity/thread?period=24h&all=1&from=1&to=2",
            "/api/activity/thread?period=24h&all=1&from=1&to=2",
            "/phone/v1/activity/thread",
            "/phone/v1/activity",
            "/api/activity/messages?period=7d",
            "/phone/v1/activity/messages/x",
        ] {
            assert_eq!(f.get(path, &token).await.status, 404, "{path}");
        }
        assert!(f.seen().is_empty());
    });
}

/// Sends each body to an action, and gives the bodies that the loopback server got.
async fn send_actions(f: &Fixture, token: &str, action: &str, good: &[&str], bad: &[&str]) {
    let path = format!("/phone/v1/threads/x/{action}");
    for body in good {
        assert_eq!(f.post(&path, token, *body).await.status, 200, "{action} {body}");
        let seen = f.seen().remove(0);
        assert_eq!((&*seen.url, &*seen.text()), (&*format!("/api/threads/x/{action}"), *body));
    }
    for body in bad {
        let reply = f.post(&path, token, *body).await;
        assert_eq!(reply.both(), error(400, "Invalid ASB session action."), "{action} {body}");
    }
    assert!(f.seen().is_empty());
}

#[test]
fn drawer_in_forwards_only_always_and_the_three_allowed_durations() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        let good = ["{}", r#"{"durationMs":3600000}"#, r#"{"durationMs":28800000}"#, r#"{ "durationMs": 8.64e7 }"#];
        let bad = [r#"{"durationMs":1800000}"#, r#"{"durationMs":"3600000"}"#, r#"{"durationMs":3600000,"extra":1}"#];
        send_actions(&f, &token, "drawer-in", &good, &[&bad[..], &["[]", "", "{"]].concat()).await;
    });
}

#[test]
fn mute_and_unmute_go_to_the_pc_route_only_with_the_allowed_bodies() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        let good = [
            "{}",
            r#"{"durationMs":1800000}"#,
            r#"{"durationMs":3600000}"#,
            r#"{"durationMs":28800000}"#,
            r#"{"durationMs":86400000}"#,
            // Baseline bug kept: the joined names of this object are the ones of an empty object.
            r#"{"":1}"#,
        ];
        let bad = [
            r#"{"durationMs":60000}"#,
            r#"{"durationMs":"1800000"}"#,
            r#"{"durationMs":1800000,"extra":1}"#,
            r#"{"extra":1}"#,
            "[]",
            "null",
            "1",
            "{",
            "",
        ];
        send_actions(&f, &token, "mute", &good, &bad).await;
        send_actions(&f, &token, "unmute", &["{}"], &[r#"{"durationMs":1800000}"#, r#"{"extra":1}"#, "[]", ""]).await;
        assert_eq!(f.get("/phone/v1/threads/x/mute", &token).await.status, 405);
    });
}

#[test]
fn the_thread_route_exists_only_while_the_pc_switch_for_message_text_is_on() {
    local(async {
        let is_big = Rc::new(Cell::new(false));
        let big = is_big.clone();
        let answer = answer(move |_| {
            if big.get() {
                return json_reply(200).header("etag", "\"big\"").chunked(vec![b'x'; 2 * 1024 * 1024 + 1]);
            }
            json_reply(200).sized(r#"{"total":1,"messages":[{"id":"m-1","text":"Synthetic text."}]}"#)
        });
        let f = fixture(Setup { answer, ..Setup::default() }).await;
        let token = f.token().await;
        let thread = "/phone/v1/activity/thread?period=7d&seat=x";
        // On by default; turning it off hides the thread route and writes sendText: false.
        assert!(f.gateway.status().await.unwrap().send_text);
        assert_eq!(f.hello(&token).await["sendText"], json!(true));
        assert!(!f.save(json!({ "sendText": false })).await.unwrap().send_text);
        assert_eq!(f.hello(&token).await["sendText"], json!(false));
        assert_eq!(f.get(thread, &token).await.both(), no_route());
        assert_eq!(read_json(&f.store.settings)["sendText"], json!(false));
        f.get("/phone/v1/activity/messages", &token).await;
        assert_eq!(f.seen_urls(), ["/api/activity/messages?period=7d&text=0"]);
        // On: the switch is saved, hello reports it, and only a checked query goes on.
        assert!(f.save(json!({ "sendText": true })).await.unwrap().send_text);
        assert_eq!(read_json(&f.store.settings)["sendText"], json!(true));
        // Without the field the saved value stays.
        assert!(f.save(json!({})).await.unwrap().send_text);
        assert_eq!(f.hello(&token).await["sendText"], json!(true));
        for query in [
            "?period=7d&seat=x",
            "?a=x&b=unknown%3Aaaaa",
            "?period=24h&status=held&limit=200",
            "?period=30d&all=1&from=1&to=2&limit=1",
            "?all=1",
        ] {
            let reply = f.get(&format!("/phone/v1/activity/thread{query}"), &token).await;
            assert_eq!(reply.json()["messages"][0]["text"], json!("Synthetic text."));
            assert_eq!(f.seen_urls(), [format!("/api/activity/thread{query}")]);
        }
        let long = format!("?seat={}", "x".repeat(513));
        for query in [
            "",
            "?period=7d",
            "?seat=x&extra=1",
            "?seat=x&text=0",
            "?seat=x&limit=0",
            "?seat=x&limit=201",
            "?seat=x&limit=01",
            "?seat=x&period=7d&period=24h",
            "?seat=x&period=90d",
            "?seat=x&seat=y",
            "?seat=",
            "?seat=x%0Ay",
            &long,
            "?a=x",
            "?seat=x&a=y&b=z",
            "?all=0",
            "?all=1&status=held",
            "?status=bogus",
            "?all=1&from=-1&to=2",
            "?all=1&from=1&from=1&to=2",
        ] {
            let reply = f.get(&format!("/phone/v1/activity/thread{query}"), &token).await;
            assert_eq!(reply.both(), error(400, "Invalid query."), "{query}");
        }
        assert_eq!(f.ask(thread, Ask::default()).await.status, 401);
        assert_eq!(f.post_json(thread, &token, json!({})).await.status, 405);
        assert!(f.seen().is_empty());
        // A reply above 2 MiB is refused.
        is_big.set(true);
        let refused = f.get(thread, &token).await;
        assert_eq!((refused.both(), refused.header("etag")), (error(502, "The ASB reply is too large."), None));
        is_big.set(false);
        f.seen();
        // Off again: the next thread request is 404 and does not reach the PC, and the file records false.
        assert!(!f.save(json!({ "sendText": false })).await.unwrap().send_text);
        assert_eq!(f.get(thread, &token).await.status, 404);
        assert!(f.seen().is_empty());
        assert_eq!(read_json(&f.store.settings)["sendText"], json!(false));
        assert_eq!(f.refused(json!({ "sendText": 1 })).await.0, 400);
    });
}

#[test]
fn the_dashboard_asks_for_the_question_text_only_while_the_pc_switch_for_message_text_is_on() {
    #[derive(Default)]
    struct Heard(RefCell<Vec<bool>>);
    impl PhoneEvents for Heard {
        fn send_text(&self, is_on: bool) {
            self.0.borrow_mut().push(is_on);
        }
    }
    local(async {
        let heard = Rc::new(Heard::default());
        let events = heard.clone();
        let f = fixture(Setup { change: Box::new(|options| options.events = events), ..Setup::default() }).await;
        let token = f.token().await;
        let dashboards = async || {
            for query in ["", "?force=1&text=1", "?text=1"] {
                f.get(&format!("/phone/v1/dashboard{query}"), &token).await;
            }
            f.seen_urls()
        };
        let without = ["/api/dashboard", "/api/dashboard?force=1", "/api/dashboard"];
        let with = ["/api/dashboard?text=1", "/api/dashboard?force=1&text=1", "/api/dashboard?text=1"];
        assert_eq!(dashboards().await, with);
        f.save(json!({ "sendText": false })).await.unwrap();
        assert_eq!(dashboards().await, without);
        f.save(json!({ "sendText": true })).await.unwrap();
        assert_eq!(dashboards().await, with);
        // The reader hears the switch at each save: on at the start, then off, then on.
        let heard = heard.0.borrow();
        assert!(heard[0] && heard.contains(&false) && heard[heard.len() - 1]);
    });
}

/// A loopback server that ends its connection after these bytes.
async fn cut_server(bytes: &'static [u8]) -> u16 {
    let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::task::spawn_local(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let _ = stream.read(&mut request).await;
            stream.write_all(bytes).await.unwrap();
        }
    });
    port
}

#[test]
fn an_upstream_error_after_the_gzip_headers_ends_the_phone_reply() {
    local(async {
        const HEAD: &[u8] =
            b"HTTP/1.1 200 OK\r\netag: \"cut\"\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n";
        const PART: &[u8] = b"HTTP/1.1 200 OK\r\netag: \"cut\"\r\ncontent-type: text/plain\r\ntransfer-encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n";
        for (bytes, is_part) in [(HEAD, false), (PART, true), (b"", false)] {
            let port = cut_server(bytes).await;
            let f =
                fixture(Setup { change: Box::new(move |options| options.local_port = port), ..Setup::default() }).await;
            let token = f.token().await;
            let ask = |headers: &[(&'static str, &str)]| Ask {
                token: Some(&token),
                headers: headers.iter().map(|(name, value)| (*name, (*value).to_owned())).collect(),
                ..Ask::default()
            };
            let zipped = f.try_ask("/phone/v1/dashboard", ask(GZIP)).await;
            let plain = f.try_ask("/phone/v1/dashboard", ask(&[])).await;
            if bytes.is_empty() {
                assert_eq!(zipped.unwrap().both(), error(502, "ASB is not answering."));
            } else {
                assert_eq!(zipped.err().unwrap().code, "ECONNRESET");
            }
            if is_part {
                assert_eq!(plain.err().unwrap().code, "ECONNRESET");
                continue;
            }
            let plain = plain.unwrap();
            assert_eq!(plain.both(), error(502, "ASB is not answering."));
            // Baseline bug kept: the 502 has the tag of the broken reply (PHN-397).
            let head = [plain.header("etag"), plain.header("vary"), plain.header("content-type")];
            let kept = (!bytes.is_empty()).then(|| "\"cut\"".to_owned());
            let vary = (!bytes.is_empty()).then(|| "Accept-Encoding".to_owned());
            assert_eq!(head, [kept, vary, Some("application/json; charset=utf-8".into())]);
        }
    });
}

#[test]
fn a_failed_loopback_request_gives_502_and_stopping_closes_tls_handshakes() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        f.close_loopback().await;
        assert_eq!(f.get("/phone/v1/dashboard", &token).await.both(), error(502, "ASB is not answering."));
        let mut socket = TcpStream::connect((LOOPBACK, f.port.get())).await.unwrap();
        // The listener has the connection when it answered a later one.
        f.hello(&token).await;
        f.gateway.stop().await.unwrap();
        let end = tokio::time::timeout(LIMIT, socket.read(&mut [0; 1])).await.unwrap();
        assert!(matches!(end, Ok(0) | Err(_)));
        assert!(!f.gateway.status().await.unwrap().running);
    });
}

#[test]
fn stopping_closes_a_pending_proxy_request_and_its_loopback_connection() {
    local(async {
        let left = Rc::new(Cell::new(false));
        let own = left.clone();
        let answer: Answer = Rc::new(move |_, response| {
            let left = own.clone();
            Box::pin(async move {
                response.closed().await;
                left.set(true);
            })
        });
        let f = fixture(Setup { answer, ..Setup::default() }).await;
        let token = f.token().await;
        let ask = f.try_ask("/phone/v1/dashboard", Ask { token: Some(&token), ..Ask::default() });
        let stop = async {
            until("the request", async || !f.records.borrow().is_empty()).await;
            f.gateway.stop().await.unwrap();
        };
        let (reply, ()) = tokio::join!(ask, stop);
        assert!(reply.is_err());
        until("the end of the loopback connection", async || left.get()).await;
    });
}

#[test]
fn the_session_chat_route_is_off_with_message_text_proxies_a_checked_limit_and_is_absent_for_members() {
    local(async {
        let body =
            r#"{"api":1,"threadId":"source:id","turns":[{"role":"user","text":"Synthetic chat."}],"more":false}"#;
        let f = fixture(Setup { answer: json_answer(body), ..Setup::default() }).await;
        let token = f.token().await;
        let chat = "/phone/v1/threads/source%3Aid/chat";
        // With sendText off: 404 at the match, before and after the token check, and nothing reaches the PC.
        f.save(json!({ "sendText": false })).await.unwrap();
        assert_eq!(f.ask(chat, Ask::default()).await.both(), no_route());
        assert_eq!(f.get(chat, &token).await.both(), no_route());
        assert!(f.seen().is_empty());
        f.save(json!({ "sendText": true })).await.unwrap();
        // `tools=1` once, alone or with a limit, and the rebuilt query is forwarded.
        for (query, wanted) in [
            ("?limit=7", "?limit=7"),
            ("", ""),
            ("?tools=1", "?tools=1"),
            ("?limit=5&tools=1", "?limit=5&tools=1"),
            ("?before=a%2Bb&tools=1&limit=30", "?limit=30&tools=1&before=a%2Bb"),
        ] {
            let reply = f.get(&format!("{chat}{query}"), &token).await;
            assert_eq!((reply.status, &*reply.text()), (200, body));
            assert_eq!(f.seen_urls(), [format!("/api/threads/source%3Aid/chat{wanted}")]);
        }
        let long = format!("?before={}", "x".repeat(129));
        for query in [
            "?limit=0",
            "?limit=31",
            "?limit=8&limit=9",
            "?limit=",
            "?extra=1",
            "?limit=7&extra=1",
            "?tools=0",
            "?tools=2",
            "?tools=",
            "?tools=1&tools=1",
            "?tools=1&extra=1",
            "?tools=true",
            "?before=",
            "?before=%0A",
            "?before=abc%0A",
            "?before=x&before=y",
            &long,
        ] {
            let reply = f.get(&format!("{chat}{query}"), &token).await;
            assert_eq!(reply.both(), error(400, "Invalid query."), "{query}");
        }
        assert_eq!(f.ask(chat, Ask::default()).await.status, 401);
        assert_eq!(f.post_json(chat, &token, json!({})).await.status, 405);
        // No member route and no other chat path.
        let long = format!("/phone/v1/threads/{}/chat", "x".repeat(513));
        for path in [
            "/peer/v1/threads/x/chat",
            "/peer/v1/chat",
            "/phone/v1/chat",
            "/phone/v1/threads/x/chat/y",
            "/phone/v1/threads//chat",
            &long,
            "/api/threads/x/chat",
        ] {
            assert_eq!(f.get(path, &token).await.status, 404, "{path}");
        }
        // The switch can go off after the token check is passed: the route answers 404 again.
        f.save(json!({ "sendText": false })).await.unwrap();
        assert_eq!(f.get(chat, &token).await.both(), no_route());
        assert!(f.seen().is_empty());
    });
}

#[test]
fn the_session_chat_route_refuses_a_reply_above_2_mib() {
    local(async {
        let size = Rc::new(Cell::new(2 * 1024 * 1024));
        let own = size.clone();
        let (f, token) =
            with_text(answer(move |_| json_reply(200).header("etag", "\"x\"").chunked(vec![b' '; own.get()]))).await;
        let chat = "/phone/v1/threads/source%3Aid/chat";
        let largest = f.get(chat, &token).await;
        assert_eq!((largest.status, largest.raw.len()), (200, size.get()));
        assert_eq!(largest.header("content-length").as_deref(), Some("2097152"));
        assert_eq!(largest.header("etag").as_deref(), Some("\"x\""));
        size.set(size.get() + 1);
        let refused = f.get(chat, &token).await;
        assert_eq!((refused.both(), refused.header("etag")), (error(502, "The ASB reply is too large."), None));
    });
}

/// Not in 1.26.0, which sent a chat without gzip.
#[test]
fn a_chat_is_gzip_only_when_the_phone_accepts_it_and_its_limit_counts_the_text_before_gzip() {
    local(async {
        let size = Rc::new(Cell::new(2 * 1024 * 1024));
        let own = size.clone();
        let (f, token) = with_text(answer(move |record| {
            let is_cached = record.header("if-none-match") == Some("\"x\"");
            let status = if is_cached {
                304
            } else if record.url.contains("/gone/") {
                404
            } else {
                200
            };
            let head = json_reply(status).header("etag", "\"x\"");
            if is_cached { head } else { head.chunked(vec![b' '; own.get()]) }
        }))
        .await;
        let chat = "/phone/v1/threads/source%3Aid/chat";
        let form = |reply: &Got| (reply.status, reply.header("content-encoding"), reply.header("vary"));
        let (gzip, vary) = (Some("gzip".to_owned()), Some("Accept-Encoding".to_owned()));
        let zipped = f.get_with(chat, &token, GZIP).await;
        assert_eq!(form(&zipped), (200, gzip, vary));
        assert_eq!(zipped.header("etag").as_deref(), Some("\"x\""));
        assert_eq!(zipped.unzipped().len(), size.get());
        assert!(zipped.raw.len() < size.get() / 5);
        assert_eq!(f.seen()[0].header("accept-encoding"), None);
        for headers in [&[][..], &[("accept-encoding", "gzip;q=0")]] {
            let plain = f.get_with(chat, &token, headers).await;
            assert_eq!((form(&plain), plain.raw.len()), ((200, None, None), size.get()));
        }
        let cached = f.get_with(chat, &token, &[GZIP[0], ("if-none-match", "\"x\"")]).await;
        assert_eq!((form(&cached), cached.raw.len()), ((304, None, None), 0));
        let refused = f.get_with("/phone/v1/threads/gone/chat", &token, GZIP).await;
        assert_eq!((form(&refused), refused.raw.len()), ((404, None, None), size.get()));
        // The messages of the Messages window keep their form.
        let thread = f.get_with("/phone/v1/activity/thread?all=1", &token, GZIP).await;
        assert_eq!(form(&thread), (200, None, None));
        size.set(size.get() + 1);
        let too_large = f.get_with(chat, &token, GZIP).await;
        assert_eq!(form(&too_large), (502, None, None));
        assert_eq!(too_large.both(), error(502, "The ASB reply is too large."));
    });
}

/// A loopback server that gives the JSON of this board, and one that a test can change.
fn board_answer() -> (Rc<RefCell<Board>>, Answer) {
    let board = Rc::new(RefCell::new(Board::default()));
    let own = board.clone();
    let reply = move |_: &Record| {
        Reply::new(200).header("content-type", "application/json").sized(js::stringify(&json!(*own.borrow())))
    };
    (board, answer(reply))
}

#[test]
fn the_phone_dashboard_route_carries_the_model_and_effort_of_a_row() {
    local(async {
        let thread = thread(&json!({ "id": "made-up-phone", "externalId": "123e4567-e89b-12d3-a456-426614174000",
            "provider": "claude-desktop-code", "source": "claude-desktop-code", "title": "Made-up phone session", "cwd": "/work/made-up",
            "updatedAtMs": 1_000_000, "model": "claude-fable-5-dd-rekrow", "reasoningEffort": "max" }));
        let machine = Machine { machine_id: String::new(), name: "Made-up".to_owned() };
        let options = BuildOptions {
            now_ms: 1_000_000.0,
            machine: &machine,
            has_open_code_programs: false,
            rune_scheme: None,
            next_step: &|_| None,
        };
        let (board, answer) = board_answer();
        *board.borrow_mut() =
            build_switchboard_dashboard(&vec![Arc::new(thread)], vec![], &options, &mut RowState::default());
        let f = fixture(Setup { answer, ..Setup::default() }).await;
        let token = f.token().await;
        let dashboard = f.get("/phone/v1/dashboard", &token).await.json();
        let row = &dashboard["threads"][0];
        assert_eq!((&row["model"], &row["effort"]), (&json!("claude-fable-5-dd-rekrow"), &json!("max")));
    });
}

#[test]
fn phone_dashboard_posts_needs_input_again_at_drawer_and_mute_expiry() {
    const NOW: f64 = 1_800_000_000_000.0;
    const HOUR: f64 = 3_600_000.0;
    fn row(fields: &Value) -> Row {
        let mut row = Row::default();
        fields.as_object().unwrap().iter().for_each(|(name, value)| row.set(name, value.clone()));
        row
    }
    local(async {
        let (board, answer) = board_answer();
        let f = fixture(Setup { answer, ..Setup::default() }).await;
        let token = f.token().await;
        for mark in [Mark::Drawer { until_ms: Some(NOW + HOUR) }, Mark::Mute { until_ms: Some(NOW + HOUR) }] {
            for flag in ["questionPending", "actionRequired"] {
                let tracker = PendingTracker::new("", Arc::new(|| NOW as i64));
                // The rows of the phone after one scan of the engine.
                let read = async |now_ms: f64| -> Vec<Row> {
                    let fields = json!({ "id": "one", "state": "waiting", flag: true });
                    let mut own = Board { generated_at_ms: now_ms, threads: vec![row(&fields)], ..Board::default() };
                    tracker.observe(&mut own, None).await;
                    *board.borrow_mut() = own;
                    let dashboard = f.get("/phone/v1/dashboard", &token).await.json();
                    dashboard["threads"].as_array().unwrap().iter().map(row).collect()
                };
                let mut baseline = SoundBaseline::new();
                sound_baseline(&mut baseline, &read(NOW).await);
                let shown = board.borrow().threads[0].clone();
                tracker.mark(&shown, mark, NOW).unwrap();
                let hidden = read(NOW + 1.0).await;
                let until_ms = if matches!(mark, Mark::Drawer { .. }) { NOW + HOUR } else { 0.0 };
                assert_eq!(hidden[0].fields["drawerUntilMs"].as_f64(), Some(until_ms));
                assert_eq!(sound_events(Some(&baseline), &hidden).len(), 0, "{mark:?} {flag}");
                sound_baseline(&mut baseline, &hidden);
                let sounds: Vec<_> = sound_events(Some(&baseline), &read(NOW + HOUR).await)
                    .into_iter()
                    .map(|event| matches!(event.sound, Sound::Input(_)))
                    .collect();
                assert_eq!(sounds, [true], "{mark:?} {flag}");
            }
        }
    });
}

#[test]
fn older_chat_reads_have_their_own_per_device_budget_and_do_not_throttle_polling() {
    local(async {
        let (f, token) = with_text(json_answer("{}")).await;
        let other = f.pair("Another phone").await.1;
        let chat = "/phone/v1/threads/source%3Aid/chat";
        let older = format!("{chat}?limit=5&tools=1&before=abc%2B%26xyz");
        for index in 0..120 {
            if index < 12 {
                assert_eq!(f.get(chat, &token).await.status, 200);
            }
            assert_eq!(f.get(&older, &token).await.status, 200);
            if index < 11 {
                f.advance(5_000);
            }
        }
        let urls = f.seen_urls();
        assert_eq!(
            (urls.len(), &*urls[131]),
            (132, "/api/threads/source%3Aid/chat?limit=5&tools=1&before=abc%2B%26xyz")
        );
        let refused = f.get(&older, &token).await;
        assert_eq!(refused.both(), error(429, "Too many chat requests. Try again in a minute."));
        assert_eq!(f.get(chat, &token).await.status, 200);
        assert_eq!(f.seen().len(), 1);
        assert_eq!(f.get(&older, &other).await.status, 200);
        f.advance(5_000);
        assert_eq!(f.get(&older, &token).await.status, 200);
    });
}

/// 1.26.0 gives the phone a reply of the engine that came in one packet in one step, so the end of the listener cannot come between its parts.
#[test]
fn a_reply_of_the_engine_in_one_packet_is_never_split_by_the_end_of_the_listener() {
    local(async {
        let given = Rc::new(tokio::sync::Notify::new());
        let own = given.clone();
        let answer = answer(move |_| {
            own.notify_one();
            json_reply(200).sized(r#"{"ok":true}"#)
        });
        let f = fixture(Setup { answer, ..Setup::default() }).await;
        let token = f.token().await;
        for (first_line, rest, end) in [
            ("POST /phone/v1/threads/a/pin", "Content-Length: 2\r\n\r\n{}", "\r\nb\r\n{\"ok\":true}\r\n0\r\n\r\n"),
            ("GET /phone/v1/dashboard", "Accept-Encoding: gzip\r\n\r\n", "\r\n0\r\n\r\n"),
        ] {
            let (mut whole, mut lost) = (0, 0);
            // The end comes at each turn between the reply of the engine and the last byte to the phone.
            for turns in 0..1000 {
                if turns >= 40 && whole > 0 {
                    break;
                }
                f.gateway.start().await.unwrap();
                let mut socket = f.socket().await;
                let head = format!("{first_line} HTTP/1.1\r\nHost: a\r\nAuthorization: Bearer {token}\r\n{rest}");
                socket.write(head).await;
                given.notified().await;
                for _ in 0..turns {
                    tokio::task::yield_now().await;
                }
                f.gateway.stop().await.unwrap();
                let reply = socket.rest().await;
                if reply.is_empty() {
                    lost += 1;
                } else {
                    let is_whole = reply.starts_with("HTTP/1.1 200 ") && reply.ends_with(end);
                    assert!(is_whole, "{first_line} {turns} turns: {reply:?}");
                    whole += 1;
                }
            }
            assert!(whole > 0 && lost > 0, "{first_line}: {whole} whole, {lost} lost");
        }
    });
}

/// 1.26.0 takes the old reads out of the list of the phone that asks, and it deletes the list of another phone only when its last read is old.
#[test]
fn older_chat_reads_still_count_after_another_phone_reads_and_the_clock_goes_back() {
    local(async {
        let (f, token) = with_text(json_answer("{}")).await;
        let other = f.pair("Another phone").await.1;
        let older = "/phone/v1/threads/a/chat?before=abc";
        let read = async |token: &str| f.get(older, token).await.status;
        for _ in 0..60 {
            assert_eq!(read(&token).await, 200);
        }
        f.advance(50_000);
        for _ in 0..60 {
            assert_eq!(read(&token).await, 200);
        }
        f.advance(11_000);
        assert_eq!(read(&other).await, 200);
        f.advance(-41_000);
        assert_eq!(read(&token).await, 429);
        // The last read of the first phone is old now, so its list goes away.
        f.advance(90_000);
        assert_eq!(read(&other).await, 200);
        f.advance(-90_000);
        assert_eq!(read(&token).await, 200);
    });
}

#[test]
fn only_phones_can_read_the_connector_inbox_summary() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        let inbox = "/phone/v1/connector/inbox";
        assert_eq!(f.get(&format!("{inbox}?text=1"), &token).await.status, 200);
        assert_eq!(f.seen_urls(), ["/api/connector/inbox"]);
        assert_eq!(f.get(&format!("{inbox}/other"), &token).await.status, 404);
        assert_eq!(f.post(inbox, &token, "").await.status, 405);
        let connector = f.pair("Claude connector (work)").await.1;
        let refused = f.get(inbox, &connector).await;
        assert_eq!(refused.both(), error(403, "This device cannot read AI account inbox counts."));
        assert!(f.seen().is_empty());
    });
}

#[test]
fn every_loopback_forward_carries_the_authenticated_device_never_the_supplied_header() {
    local(async {
        let f = fixture(Setup::default()).await;
        f.save(json!({ "sendText": true, "answer": true, "message": true })).await.unwrap();
        let (id, token) = f.pair("Zoë's phone (1)").await;
        let check = async |path: &str, body: Option<&str>| {
            let headers = [
                ("x-asb-phone-device-id", "fake"),
                ("x-asb-phone-device-name", "Fake%20phone"),
                ("x-asb-file-name", "a.txt"),
            ];
            let ask = Ask {
                method: body.map(|_| "POST"),
                token: Some(&token),
                body: body.map(Into::into),
                headers: headers.map(|(name, value)| (name, value.to_owned())).to_vec(),
                ..Ask::default()
            };
            f.ask(&format!("/phone/v1/{path}"), ask).await;
            let seen = f.seen();
            assert_eq!(seen.len(), 1, "{path}");
            assert_eq!(seen[0].header("x-asb-phone-device-id"), Some(&*id), "{path}");
            assert_eq!(seen[0].header("x-asb-phone-device-name"), Some("Zo%C3%AB's%20phone%20(1)"), "{path}");
        };
        for path in
            "dashboard connector/inbox threads/x/chat activity/messages activity/usage activity/thread?period=7d&seat=x"
                .split(' ')
        {
            check(path, None).await;
        }
        for action in "open mark-read mark-unread pin unpin move-pin discard-result keep-result drawer-in drawer-out mute unmute message"
            .split(' ')
        {
            check(&format!("threads/x/{action}"), Some("{}")).await;
        }
        let answer = json!({ "requestId": "a".repeat(32), "answers": [{ "selected": ["yes"] }] }).to_string();
        check("threads/x/answer", Some(&answer)).await;
        check("settings/unread", Some(r#"{"persistentUnread":true}"#)).await;
        check("files", Some("file")).await;
    });
}
