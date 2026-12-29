//! The other settings: the app sources, Persistent unread, the machine group, the message relay, ASB Bridge, and the stop of the engine.

use super::*;

const SOURCES: &str = "/api/sources";
const REMOVE: &str = "/api/sources/a/remove";
const UNREAD: &str = "/api/settings/unread";
const SEND: &str = "/api/relay/send";
const RECEIPT: &str = "/api/relay/receipt";

/// `asb-server.test.mjs` 118, and the route half of `app-sources.test.mjs` 694
#[test]
fn a_change_of_an_app_source_needs_the_window_token_when_the_engine_has_one() {
    run(async {
        for token in [TOKEN, ""] {
            let engine = Setup { token, ..setup("sources", json!([])) }.start().await;
            for (path, body, call) in [
                (SOURCES, "{\"source\":{\"id\":\"a\"}}", json!(["update", { "id": "a" }, null])),
                (REMOVE, "{}", json!(["remove", "a", null])),
            ] {
                for given in ["", "window-tokem", "window-token-long"] {
                    let answer = engine.post_with(path, body, &[("x-asb-source-token", given)]).await;
                    if token.is_empty() {
                        assert_eq!(answer.status, 200);
                    } else {
                        let error = "Use app source actions from the ASB window.";
                        assert_eq!(answer.error(), (403, error.to_owned()));
                        assert_eq!(engine.calls(), NONE);
                    }
                }
                engine.calls();
                let loads = engine.loads();
                let answer = engine.post_with(path, body, &[]).await;
                let wanted = json!({
                    "changed": true, "savedRevision": "c".repeat(64), "revision": services::hex(), "sources": [],
                });
                assert_eq!((answer.status, answer.json()), (200, wanted));
                assert_eq!(engine.calls(), [call, json!(["list", 0])]);
                // The reply has the counts of a new scan.
                assert_eq!(engine.loads(), loads + 1);
            }
            assert_eq!(engine.get(SOURCES).await.status, 200);
            let foreign = engine.post_with(SOURCES, "{}", &[("origin", "https://example.com")]).await;
            assert_eq!(foreign.status, 403);
        }
    });
}

/// `asb-server.test.mjs` 141, `asb-agent-api.test.mjs` 304, and the route half of `app-sources.test.mjs` 603
#[test]
fn a_source_change_takes_an_exact_body_and_one_quoted_revision_and_hides_an_unknown_error() {
    run(async {
        let engine = setup("sources", json!([])).start().await;
        let good = "{\"source\":{}}";
        let revision = "b".repeat(64);
        let error = "If-Match must contain one quoted app source revision.";
        for given in [
            revision.clone(),
            "*".into(),
            format!("W/\"{revision}\""),
            format!("\"{revision}\", \"{revision}\""),
            "\"old\"".into(),
        ] {
            let answer = engine.post_with(SOURCES, good, &[("if-match", &given)]).await;
            assert_eq!(answer.error(), (400, error.to_owned()), "{given}");
        }
        for (path, body) in [
            (SOURCES, "null"),
            (SOURCES, "[]"),
            (SOURCES, "{}"),
            (SOURCES, "{\"source\":{},\"command\":\"run\"}"),
            (SOURCES, "{"),
            (REMOVE, "{\"force\":true}"),
            (REMOVE, "{"),
        ] {
            let answer = engine.post_with(path, body, &[]).await;
            assert_eq!(answer.error(), (400, "Invalid app source action.".to_owned()), "{path} {body}");
        }
        assert_eq!(engine.request("PUT", SOURCES, &[("origin", &engine.base())], None).await.status, 405);
        assert_eq!(engine.calls(), NONE);
        let quoted = format!("\"{revision}\"");
        for (path, body, name) in [(SOURCES, good, "update"), (REMOVE, "{}", "remove")] {
            engine.calls();
            assert_eq!(engine.post_with(path, body, &[("if-match", &quoted)]).await.status, 200);
            assert_eq!(engine.calls()[0].as_array().unwrap().last().unwrap(), &json!(revision));
            for (status, message, shown) in [
                (400, "Made up.", "Made up."),
                (409, "", "Profiles changed. Reload Profiles before saving or removing a profile."),
                (0, "Synthetic failure", "Cannot update the ASB profiles."),
            ] {
                engine.fakes.fail(name, status, message);
                let answer = engine.post_with(path, body, &[]).await;
                let status = if status == 0 { 500 } else { status };
                assert_eq!(answer.error(), (status, shown.to_owned()), "{path}");
            }
        }
    });
}

/// `asb-server.test.mjs` 263
#[test]
fn a_source_change_during_a_scan_answers_with_a_scan_from_after_the_change() {
    run(async {
        let engine = Setup { holds_scan: true, ..setup("sources", json!([])) }.start().await;
        let body = json!({ "source": { "id": "added" } });
        let (first, changed, ()) = tokio::join!(engine.get("/api/dashboard"), engine.post(SOURCES, &body), async {
            let is_changed = |call: &Value| call[0] == "update";
            until("change", || engine.fakes.calls.borrow().iter().any(is_changed)).await;
            engine.change_board(|board| board["threads"] = json!([{ "id": "new" }]));
            settle_files().await;
            engine.fakes.release("load");
        });
        assert_eq!((first.status, changed.status, engine.loads()), (200, 200, 2));
        assert_eq!(engine.calls().last().unwrap(), &json!(["list", 1]));
    });
}

/// `switchboard.test.mjs` 1058 and 1086, and `asb-server.test.mjs` 492
#[test]
fn persistent_unread_takes_exactly_one_switch_and_gives_the_cached_list() {
    run(async {
        let engine = setup("rows sources", json!([{ "id": "one" }])).start().await;
        for headers in [
            ("origin", ""),
            ("origin", "https://example.com"),
            ("sec-fetch-site", "cross-site"),
            ("host", "attacker.test"),
        ] {
            assert_eq!(engine.post_with(UNREAD, "{}", &[headers]).await.status, 403, "{headers:?}");
        }
        assert_eq!(engine.get(UNREAD).await.status, 405);
        for body in [
            "{}",
            "[]",
            "null",
            "{\"persistentUnread\":\"true\"}",
            "{\"persistentUnread\":1}",
            "{\"persistentUnread\":true,\"extra\":true}",
        ] {
            let answer = engine.post_with(UNREAD, body, &[]).await;
            assert_eq!(answer.error(), (400, "Invalid ASB unread setting.".to_owned()), "{body}");
        }
        // No error has the text of the JSON reader.
        for path in [SOURCES, REMOVE, UNREAD, "/api/threads/one/open", "/api/threads/one/mark-read"] {
            let answer = engine.post_with(path, "{", &[]).await;
            assert_eq!((answer.status, answer.body.contains("JSON")), (400, false), "{path}");
        }
        assert_eq!((engine.loads(), engine.calls()), (0, vec![]));
        assert_eq!(engine.get("/api/dashboard").await.status, 200);
        for is_on in [true, false] {
            let loads = engine.loads();
            let answer = engine.post(UNREAD, &json!({ "persistentUnread": is_on })).await.json();
            assert_eq!((&answer["changed"], &answer["persistentUnread"]), (&json!(true), &json!(is_on)));
            assert_eq!(answer["dashboard"]["threads"], json!([{ "id": "one" }]));
            assert_eq!((engine.loads(), engine.calls()), (loads, vec![json!(["setUnread", is_on, 1])]));
            // The next read has a scan with the new setting.
            engine.get("/api/dashboard").await;
            assert_eq!(engine.loads(), loads + 1);
        }
        engine.fakes.fail("setUnread", 0, "Private path");
        let failed = engine.post(UNREAD, &json!({ "persistentUnread": true })).await;
        assert_eq!(failed.error(), (500, "Cannot update the ASB unread setting.".to_owned()));
    });
}

/// `machine-relay-api.test.mjs` 480
#[test]
fn the_relay_routes_need_the_token_the_local_host_and_for_a_send_the_origin() {
    run(async {
        let engine = setup("relay", json!([])).start().await;
        for (path, wanted) in
            [("/api/relay/homes", json!({ "homes": [] })), ("/api/relay/remote-peers", json!({ "peers": [] }))]
        {
            for header in [("x-asb-source-token", ""), ("x-asb-source-token", "wrong"), ("host", "localhost")] {
                assert_eq!(engine.get_with(path, &[header]).await.status, 403, "{path} {header:?}");
            }
            assert_eq!(engine.post(path, &json!({})).await.status, 405);
            let answer = engine.get(path).await;
            assert_eq!((answer.status, answer.json()), (200, wanted));
            assert_eq!(answer.header("cache-control"), Some("no-store"));
        }
        assert_eq!(engine.calls(), [json!(["readSources"]), json!(["homes", ["codex"]])]);
        let body = json!({ "text": "x".repeat(200_000) });
        let text = js::stringify(&body);
        for header in [("origin", ""), ("origin", "http://example.com"), ("x-asb-source-token", "")] {
            assert_eq!(engine.post_with(SEND, &text, &[header]).await.status, 403, "{header:?}");
        }
        assert_eq!(engine.get(SEND).await.status, 405);
        assert_eq!(engine.post(SEND, &json!({ "text": "x".repeat(2 * 1024 * 1024) })).await.status, 413);
        assert_eq!(engine.calls(), NONE);
        let answer = engine.post(SEND, &body).await;
        assert_eq!((answer.error(), answer.header("cache-control")), ((409, "Made up.".to_owned()), Some("no-store")));
        assert_eq!(engine.calls(), [json!(["send", body])]);
        for (status, message, shown) in
            [(400, "Made up.", "Invalid relay request."), (0, "", "Cannot answer the relay request.")]
        {
            engine.fakes.fail("homes", status, message);
            let status = if status == 0 { 500 } else { status };
            assert_eq!(engine.get("/api/relay/homes").await.error(), (status, shown.to_owned()));
        }
        let plain = setup("", json!([])).start().await;
        assert_eq!(plain.get("/api/relay/homes").await.error(), (404, NO_ROUTE.to_owned()));
    });
}

/// `machine-relay-api.test.mjs` 1028: the body itself is a check of the supervisor.
#[test]
fn the_receipt_route_needs_the_same_and_takes_a_small_body() {
    run(async {
        let engine = setup("relay", json!([])).start().await;
        let body = json!({ "machineId": "b", "control": { "action": "peer_message_status", "status": "delivered" } });
        let text = js::stringify(&body);
        for header in [
            ("x-asb-source-token", ""),
            ("x-asb-source-token", "wrong"),
            ("origin", ""),
            ("origin", "http://example.com"),
            ("host", "localhost"),
        ] {
            assert_eq!(engine.post_with(RECEIPT, &text, &[header]).await.status, 403, "{header:?}");
        }
        assert_eq!(engine.get(RECEIPT).await.status, 405);
        assert_eq!(engine.post_with(RECEIPT, "{", &[]).await.error(), (400, "Invalid relay request.".to_owned()));
        assert_eq!(engine.post(RECEIPT, &json!({ "x": "x".repeat(70 * 1024) })).await.status, 413);
        assert_eq!(engine.calls(), NONE);
        let answer = engine.post(RECEIPT, &body).await;
        assert_eq!((answer.status, answer.header("cache-control")), (202, Some("no-store")));
        assert_eq!(engine.calls(), [json!(["receipt", body])]);
    });
}

/// `machine-relay-api.test.mjs` 528
#[test]
fn the_group_status_has_the_relay_state_only_with_another_machine_and_only_on_the_loopback_route() {
    run(async {
        let member = |id: &str, name: &str, is_self: bool| json!({ "machineId": id, "name": name, "online": is_self, "lastOkAtMs": 1, "addresses": [], "isSelf": is_self });
        let own = json!({ "machineId": "a".repeat(16), "name": "alpha" });
        let status = |members: Value| json!({ "groupId": "g", "self": own, "networkEnabled": true, "members": members, "phones": [] });
        let alone = status(json!([member(&"a".repeat(16), "alpha", true)]));
        let both = status(json!([member(&"a".repeat(16), "alpha", true), member(&"b".repeat(16), "beta", false)]));
        let engine = setup("group relay", json!([])).start().await;
        let reply = |name: &str, value: Value| drop(engine.fakes.replies.borrow_mut().insert(name.into(), value));
        let get = async || {
            let answer = engine.get("/api/group").await;
            (answer.status, answer.json())
        };
        let no_bun = json!({ "state": "no-bun", "bunFolders": ["/home/a/.bun/bin"] });
        reply("relayStatus", no_bun.clone());
        // A group of one machine runs no relay.
        reply("groupStatus", alone.clone());
        assert_eq!(get().await, (200, alone));
        reply("groupStatus", both.clone());
        let (status, body) = get().await;
        assert_eq!((status, &body["relay"]), (200, &no_bun));
        let mut keys: Vec<_> = body.as_object().unwrap().keys().collect();
        keys.sort_unstable();
        assert_eq!(keys, ["groupId", "members", "networkEnabled", "phones", "relay", "self"]);
        reply("relayStatus", json!({ "state": "running" }));
        assert_eq!(get().await.1["relay"], json!({ "state": "running" }));
        assert_eq!(engine.get_with("/api/group", &[("x-asb-source-token", "")]).await.status, 403);
        // A server without the relay leaves the reply as it was.
        let plain = setup("group", json!([])).start().await;
        plain.fakes.replies.borrow_mut().insert("groupStatus".into(), both.clone());
        let answer = plain.get("/api/group").await;
        assert_eq!((answer.status, answer.json()), (200, both));
    });
}

/// The group routes in `machine-link.test.mjs` and `machine-group.test.mjs`
#[test]
fn a_group_action_needs_the_token_its_own_body_and_shows_the_errors_for_the_user() {
    run(async {
        let engine = setup("group", json!([])).start().await;
        let events = engine.events("").await;
        let machine = json!({ "machineId": "bravo" });
        for (action, body, call, name) in [
            ("invite", json!({}), json!(["invite"]), "invite"),
            ("join", json!({ "link": "asb://join", "name": "home" }), json!(["join", "asb://join", "home"]), "join"),
            ("remove", machine.clone(), json!(["removeMember", "bravo"]), "removeMember"),
            ("update", machine, json!(["updateMember", "bravo"]), "updateMember"),
            (
                "settings",
                json!({ "boardSync": false }),
                json!(["groupSettings", { "boardSync": false }]),
                "groupSettings",
            ),
            (
                "settings",
                json!({ "autoUpdate": true }),
                json!(["groupSettings", { "autoUpdate": true }]),
                "groupSettings",
            ),
            ("leave", json!({}), json!(["leave"]), "leave"),
        ] {
            let path = format!("/api/group/{action}");
            for bad in
                ["null", "[]", "{\"extra\":true}", "{\"machineId\":1}", "{\"boardSync\":1}", "{\"link\":\"x\"}", "{"]
            {
                let answer = engine.post_with(&path, bad, &[]).await;
                assert_eq!(answer.error(), (400, "Invalid machine group action.".to_owned()), "{action} {bad}");
            }
            let text = js::stringify(&body);
            let refused = engine.post_with(&path, &text, &[("x-asb-source-token", "wrong")]).await;
            assert_eq!(refused.error(), (403, "Use machine group actions from ASB.".to_owned()));
            assert_eq!(engine.get(&path).await.status, 405);
            assert_eq!(engine.calls(), NONE);
            let answer = engine.post(&path, &body).await;
            assert_eq!((answer.status, answer.header("cache-control")), (200, Some("no-store")), "{action}");
            assert_eq!(engine.calls(), [call]);
            engine.time(1000).await;
            assert_eq!(events.data(&engine, "dashboard").await[0]["reason"], "asb-group");
            for (status, is_shown) in [(400, true), (409, true), (502, true), (0, false)] {
                engine.fakes.fail(name, status, "Made up.");
                let answer = engine.post(&path, &body).await;
                let wanted = if is_shown { "Made up." } else { "Cannot update the ASB machine group." };
                assert_eq!(answer.error(), (if status == 0 { 500 } else { status }, wanted.to_owned()), "{action}");
            }
            engine.fakes.faults.replace(json!({}));
            engine.calls();
        }
        for (action, bad) in [
            ("update", "{}"),
            ("update", "{\"machineId\":\"bravo\",\"extra\":1}"),
            ("settings", "{}"),
            ("settings", "{\"autoUpdate\":\"on\"}"),
            ("settings", "{\"autoUpdate\":true,\"extra\":1}"),
        ] {
            let answer = engine.post_with(&format!("/api/group/{action}"), bad, &[]).await;
            assert_eq!(answer.error(), (400, "Invalid machine group action.".to_owned()), "{action} {bad}");
        }
        assert_eq!(engine.calls(), NONE);
        assert_eq!(engine.post("/api/group/other", &json!({})).await.status, 404);
    });
}

/// `asb-server.test.mjs` 521, 558, and 588
#[test]
fn the_bridge_routes_read_the_coverage_and_install_with_the_token() {
    run(async {
        let engine = setup("bridge", json!([])).start().await;
        let (path, install) = ("/api/bridge", "/api/bridge/install");
        // A read needs no token.
        let answer = engine.get_with(path, &[("x-asb-source-token", "")]).await;
        assert_eq!((answer.json(), answer.header("cache-control")), (json!({ "api": 1 }), Some("no-store")));
        assert_eq!(engine.get("/api/bridge?refresh=1").await.status, 200);
        for header in [("origin", "http://example.test"), ("sec-fetch-site", "cross-site")] {
            assert_eq!(engine.get_with(path, &[header]).await.status, 403);
        }
        assert_eq!(engine.post(path, &json!({})).await.status, 405);
        assert_eq!(engine.calls(), [json!(["bridgeStatus", false]), json!(["bridgeStatus", true])]);
        let get = engine.get(install).await;
        assert_eq!((get.status, get.header("allow")), (405, Some("POST")));
        let good = "{\"sourceId\":\"codex\"}";
        assert_eq!(engine.post_with(install, good, &[("origin", "")]).await.status, 403);
        for token in ["", "wrong"] {
            let refused = engine.post_with(install, good, &[("x-asb-source-token", token)]).await;
            let error = "Use the current ASB source token to install ASB Bridge.";
            assert_eq!(refused.error(), (403, error.to_owned()));
        }
        let invalid = engine.post_with(install, "{bad", &[]).await;
        assert_eq!(invalid.error(), (400, "Invalid install request.".to_owned()));
        assert_eq!(engine.calls(), NONE);
        let done = engine.post_with(install, good, &[]).await;
        assert_eq!((done.status, done.json()), (202, json!({ "ok": true })));
        assert_eq!(engine.calls(), [json!(["bridgeInstall", { "sourceId": "codex" }])]);
        for name in ["bridgeStatus", "bridgeInstall"] {
            engine.fakes.fail(name, 0, "/secret/path");
        }
        assert_eq!(engine.get(path).await.error(), (500, "ASB cannot check ASB Bridge.".to_owned()));
        let failed = engine.post_with(install, good, &[]).await;
        assert_eq!(failed.error(), (500, "ASB cannot install ASB Bridge.".to_owned()));
        let plain = setup("", json!([])).start().await;
        assert_eq!(plain.get(path).await.status, 404);
        assert_eq!(plain.post(install, &json!({ "all": true })).await.status, 404);
    });
}

/// The route half of `asb-service.test.mjs` 804
#[test]
fn the_engine_stops_after_its_reply_and_only_with_the_token_and_an_empty_body() {
    run(async {
        let engine = setup("stop", json!([])).start().await;
        let path = "/api/engine/stop";
        let refused = engine.post_with(path, "{}", &[("x-asb-source-token", "")]).await;
        assert_eq!(refused.error(), (403, "Use the current ASB source token to stop ASB.".to_owned()));
        assert_eq!(engine.get(path).await.status, 405);
        assert_eq!(engine.post_with(path, "{}", &[("origin", "http://example.com")]).await.status, 403);
        for body in ["{\"x\":1}", "[]", "{"] {
            let invalid = engine.post_with(path, body, &[]).await;
            assert_eq!(invalid.error(), (400, "Invalid stop request.".to_owned()));
            assert_eq!(invalid.header("cache-control"), Some("no-store"));
        }
        assert_eq!(engine.calls(), NONE);
        let stopped = engine.post(path, &json!({})).await;
        assert_eq!((stopped.status, stopped.json()), (200, json!({ "stopping": true })));
        until("stop", || engine.fakes.calls.borrow().last() == Some(&json!(["stop"]))).await;
        let plain = setup("", json!([])).start().await;
        assert_eq!(plain.post(path, &json!({})).await.status, 404);
    });
}
