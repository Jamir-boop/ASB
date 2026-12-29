//! `asb-agent-api.test.mjs`: the routes of `asb agent` and ASB Bridge that take a session reference, and the token rules of all agent routes.

use super::windows::report;
use super::*;

const SESSION: &str = "11111111-1111-4111-8111-111111111111";
const CALLER: &str = "55555555-5555-4555-8555-555555555555";
const MESSAGE: &str = "66666666-6666-4666-8666-666666666666";
const RESOLVE: &str = "/api/agent/resolve-session";
const BOUND: &str = "/api/agent/resolve-bound";
const LIST: &str = "/api/agent/list-references";
const SEND: &str = "/api/agent/send-member";

/// The body with other fields.
fn with(body: &Value, change: Value) -> Value {
    let mut body = body.clone();
    body.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
    body
}

fn without(body: &Value, name: &str) -> Value {
    let mut body = body.clone();
    body.as_object_mut().unwrap().shift_remove(name);
    body
}

fn caller() -> Value {
    json!({ "runtimeSessionId": CALLER, "configDir": "/synthetic/claude" })
}

fn bound() -> Value {
    json!({ "reference": "asb:1/x", "caller": caller(), "msgId": MESSAGE, "remainingMs": 10_000 })
}

fn sent() -> Value {
    json!({
        "reference": "asb:1/x",
        "caller": caller(),
        "mode": "prompting",
        "message": { "msgId": MESSAGE, "text": "hello", "hopChain": [] },
        "remainingMs": 10_000,
    })
}

/// A POST action that only a local program with the token can use.
async fn is_token_only(engine: &Engine, path: &str, body: &Value) {
    let text = js::stringify(body);
    for token in ["", "window-tokem", "window-token-long"] {
        assert_eq!(engine.post_with(path, &text, &[("x-asb-source-token", token)]).await.status, 403, "{path} {token}");
    }
    for header in [
        ("host", "example.invalid"),
        ("host", "127.0.0.1"),
        ("origin", ""),
        ("origin", "https://example.invalid"),
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-site", "same-site"),
        ("sec-fetch-site", "none"),
    ] {
        assert_eq!(engine.post_with(path, &text, &[header]).await.status, 403, "{path} {header:?}");
    }
    let get = engine.get(path).await;
    assert_eq!((get.status, get.header("allow")), (405, Some("POST")), "{path}");
}

async fn is_refused(engine: &Engine, path: &str, bodies: &[Value], error: &str) {
    for body in ["{", "null", "[]", "\"x\"", "{}"] {
        assert_eq!(engine.post_with(path, body, &[]).await.error(), (400, error.to_owned()), "{body}");
    }
    for body in bodies {
        assert_eq!(engine.post(path, body).await.error(), (400, error.to_owned()), "{body}");
    }
}

/// The caller of an exact send with a fault.
fn bad_callers() -> Vec<Value> {
    let caller = caller();
    vec![
        Value::Null,
        json!([]),
        with(&caller, json!({ "extra": 1 })),
        without(&caller, "runtimeSessionId"),
        with(&caller, json!({ "runtimeSessionId": "x" })),
        with(&caller, json!({ "configDir": "relative/dir" })),
        with(&caller, json!({ "configDir": 7 })),
        with(&caller, json!({ "configDir": format!("/{}", "x".repeat(4096)) })),
    ]
}

/// An engine with no token refuses the route; one with no function has none. An error of the function shows no text.
async fn needs_its_function(path: &str, name: &str, body: &Value, error: &str) {
    let engine = setup("agent", json!([])).start().await;
    engine.fakes.fail(name, 0, "/synthetic/secret");
    let failed = engine.post(path, body).await;
    assert_eq!((failed.error(), failed.header("cache-control")), ((500, error.to_owned()), Some("no-store")));
    let plain = setup("", json!([])).start().await;
    assert_eq!(plain.post(path, body).await.error(), (404, NO_ROUTE.to_owned()));
    let open = Setup { token: "", ..setup("agent", json!([])) }.start().await;
    assert_eq!(open.post(path, body).await.status, 403);
    assert_eq!(open.calls(), NONE);
}

#[test]
fn agent_status_has_the_saved_and_the_cached_revision_and_no_token() {
    run(async {
        let engine = setup("", json!([])).start().await;
        let initial = engine.get("/api/agent/status").await;
        assert_eq!((initial.status, initial.header("cache-control")), (200, Some("no-store")));
        let mut wanted = json!({
            "apiVersion": 1, "pid": std::process::id(), "mode": "desktop", "appVersion": "1.26.0", "rootDir": "/made-up/asb",
            "sourcesPath": "/made-up/sources.json", "sourcesRevision": services::hex(), "backendRevision": null, "ui": { "clients": [] },
        });
        assert_eq!(initial.body, js::stringify(&wanted));
        assert_eq!(engine.loads(), 0);
        engine.change_board(|board| board["sourcesRevision"] = "b".repeat(64).into());
        engine.get("/api/dashboard").await;
        wanted["backendRevision"] = "b".repeat(64).into();
        assert_eq!(engine.get("/api/agent/status").await.json(), wanted);
        assert_eq!(engine.loads(), 1);
    });
}

#[test]
fn agent_status_reports_the_service_mode_and_hides_internal_errors() {
    run(async {
        let engine = Setup { is_service: true, ..setup("", json!([])) }.start().await;
        assert_eq!(engine.get("/api/agent/status").await.json()["mode"], "service");
        engine.fakes.fail("revision", 0, "private token");
        let failed = engine.get("/api/agent/status").await;
        assert_eq!(failed.error(), (500, "Cannot read ASB agent state.".to_owned()));
    });
}

#[test]
fn agent_routes_need_a_token_in_the_engine_and_in_the_request() {
    run(async {
        for token in [TOKEN, ""] {
            let engine = Setup { token, ..setup("", json!([])) }.start().await;
            let body = js::stringify(&report(1));
            for (path, method) in [("/api/agent/status", "GET"), ("/api/agent/ui", "POST")] {
                let body = (method == "POST").then_some(&*body);
                for given in ["", "window-tokem", "window-token-long"] {
                    let refused = engine.request(method, path, &[("x-asb-source-token", given)], body).await;
                    assert_eq!(refused.status, 403, "{path} {given}");
                }
                let status = engine.request(method, path, &[], body).await.status;
                assert_eq!(status, if token.is_empty() { 403 } else { 200 });
            }
        }
    });
}

#[test]
fn agent_routes_enforce_the_local_host_the_origin_the_fetch_site_and_the_method() {
    run(async {
        let engine = setup("", json!([])).start().await;
        let status = "/api/agent/status";
        for header in [
            ("host", "example.invalid"),
            ("origin", "https://example.invalid"),
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-site", "same-site"),
        ] {
            assert_eq!(engine.get_with(status, &[header]).await.status, 403, "{header:?}");
        }
        let post = engine.post(status, &json!({})).await;
        assert_eq!((post.status, post.header("allow"), &*post.body), (405, Some("GET"), "Method not allowed"));
        let base = engine.base();
        for header in [("origin", ""), ("origin", &base), ("sec-fetch-site", "same-origin"), ("sec-fetch-site", "none")]
        {
            assert_eq!(engine.get_with(status, &[header]).await.status, 200, "{header:?}");
        }
        is_token_only(&engine, "/api/agent/ui", &report(1)).await;
    });
}

#[test]
fn the_resolve_route_is_a_token_only_action() {
    run(async {
        let engine = setup("agent rows sources stop", json!([])).start().await;
        let body = json!({ "reference": format!("codex/{SESSION}") });
        is_token_only(&engine, RESOLVE, &body).await;
        let bad = [
            json!({ "reference": 1 }),
            json!({ "reference": null }),
            json!({ "reference": "x", "extra": 1 }),
            json!({ "reference": "x", "sourceId": "Bad" }),
            json!({ "reference": "x", "sourceId": 1 }),
            json!({ "reference": "x", "sourceId": "" }),
            json!({ "sourceId": "codex" }),
            json!({ "reference": "x", "sourceId": "a".repeat(81) }),
            json!({ "reference": "x", "configDir": "relative" }),
            json!({ "reference": "x", "configDir": 1 }),
            json!({ "reference": "x", "configDir": format!("/{}", "x".repeat(4096)) }),
            json!({ "reference": "x", "configDir": "/synthetic/claude", "extra": true }),
        ];
        is_refused(&engine, RESOLVE, &bad, "Invalid resolve request.").await;
        assert_eq!(engine.post(RESOLVE, &json!({ "reference": "x".repeat(8 * 1024) })).await.status, 413);
        assert_eq!(engine.calls(), NONE);
        for more in [
            json!({}),
            json!({ "sourceId": "work-2" }),
            json!({ "configDir": "/synthetic/claude" }),
            json!({ "sourceId": "codex", "configDir": "/synthetic/claude" }),
        ] {
            let body = with(&body, more);
            let reply = engine.post_with(RESOLVE, &js::stringify(&body), &[("sec-fetch-site", "same-origin")]).await;
            assert_eq!((reply.status, reply.header("cache-control")), (200, Some("no-store")));
            // No other function runs.
            assert_eq!(engine.calls(), [json!(["resolveSession", body, 0])]);
        }
        needs_its_function(RESOLVE, "resolveSession", &body, "Cannot resolve the session reference.").await;
    });
}

#[test]
fn the_resolve_bound_route_is_a_token_only_action_with_an_exact_body() {
    run(async {
        let engine = setup("agent", json!([])).start().await;
        let body = bound();
        is_token_only(&engine, BOUND, &body).await;
        let mut bad = vec![
            with(&body, json!({ "extra": 1 })),
            without(&body, "remainingMs"),
            with(&body, json!({ "reference": 1 })),
            with(&body, json!({ "msgId": "x" })),
            with(&body, json!({ "msgId": null })),
        ];
        bad.extend(bad_callers().into_iter().map(|caller| with(&body, json!({ "caller": caller }))));
        for ms in [json!(-1), json!(20_001), json!(1.5), json!("10")] {
            bad.push(with(&body, json!({ "remainingMs": ms })));
        }
        for value in [json!(false), json!("true"), json!(1), Value::Null] {
            bad.extend([with(&body, json!({ "pipeProof": value })), with(&body, json!({ "hostCheck": value }))]);
        }
        is_refused(&engine, BOUND, &bad, "Invalid resolve request.").await;
        let large = with(&body, json!({ "reference": "x".repeat(8 * 1024) }));
        assert_eq!(engine.post(BOUND, &large).await.status, 413);
        assert_eq!(engine.calls(), NONE);
        for more in [
            json!({ "remainingMs": 0 }),
            json!({ "remainingMs": 20_000 }),
            json!({ "pipeProof": true }),
            json!({ "hostCheck": true }),
            json!({ "pipeProof": true, "hostCheck": true }),
        ] {
            let body = with(&body, more);
            let reply = engine.post(BOUND, &body).await;
            assert_eq!((reply.status, reply.header("cache-control")), (200, Some("no-store")));
            assert_eq!(engine.calls(), [json!(["resolveBound", body, 0])]);
        }
        needs_its_function(BOUND, "resolveBound", &body, "Cannot resolve the session reference.").await;
    });
}

#[test]
fn the_list_references_route_is_a_token_only_action_with_exactly_the_caller() {
    run(async {
        let engine = setup("agent", json!([])).start().await;
        let body = json!({ "caller": caller() });
        is_token_only(&engine, LIST, &body).await;
        let mut bad = vec![with(&body, json!({ "extra": 1 })), with(&body, json!({ "reference": "asb:1/x" }))];
        bad.extend(bad_callers().into_iter().map(|caller| json!({ "caller": caller })));
        for value in [json!(false), json!("true"), json!(1), Value::Null] {
            bad.extend(["pipeProof", "hostCheck", "compact"].map(|name| with(&body, json!({ name: value }))));
        }
        is_refused(&engine, LIST, &bad, "Invalid resolve request.").await;
        let large = json!({ "caller": with(&caller(), json!({ "configDir": format!("/{}", "x".repeat(8 * 1024)) })) });
        assert_eq!(engine.post(LIST, &large).await.status, 413);
        assert_eq!(engine.calls(), NONE);
        for more in [
            json!({}),
            json!({ "pipeProof": true }),
            json!({ "hostCheck": true }),
            json!({ "compact": true }),
            json!({ "pipeProof": true, "hostCheck": true, "compact": true }),
        ] {
            let body = with(&body, more);
            let reply = engine.post(LIST, &body).await;
            assert_eq!((reply.status, reply.header("cache-control")), (200, Some("no-store")));
            assert_eq!(engine.calls(), [json!(["listReferences", body, 0])]);
        }
        needs_its_function(LIST, "listReferences", &body, "Cannot resolve the session reference.").await;
    });
}

#[test]
fn the_send_member_route_is_a_token_only_action_with_an_exact_body_of_up_to_2_mib() {
    run(async {
        // A slow read of the board: its time comes out of the delivery budget.
        let engine = setup("agent", json!([]))
            .start_with(|snapshot, _| {
                let load = snapshot.load.clone();
                snapshot.load = Rc::new(move |scans| {
                    let load = load(scans);
                    Box::pin(async move {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        load.await
                    })
                });
            })
            .await;
        let body = sent();
        is_token_only(&engine, SEND, &body).await;
        let mut bad = vec![
            with(&body, json!({ "extra": 1 })),
            with(&body, json!({ "msgId": MESSAGE })),
            without(&body, "mode"),
            without(&body, "message"),
            with(&body, json!({ "reference": 1 })),
            with(&body, json!({ "mode": "auto" })),
            with(&body, json!({ "mode": null })),
        ];
        bad.extend(bad_callers().into_iter().map(|caller| with(&body, json!({ "caller": caller }))));
        for ms in [json!(-1), json!(20_001), json!(1.5), json!("10")] {
            bad.push(with(&body, json!({ "remainingMs": ms })));
        }
        is_refused(&engine, SEND, &bad, "Invalid send request.").await;
        let text = |length: usize| with(&body, json!({ "message": { "text": "x".repeat(length) } }));
        assert_eq!(engine.post(SEND, &text(2 * 1024 * 1024)).await.status, 413);
        assert_eq!(engine.calls(), NONE);
        let large = text(1_500_000);
        let slow = async {
            until("scan", || engine.loads() == 1).await;
            engine.clock.add(300);
            settle().await;
            tokio::time::advance(Duration::from_millis(300)).await;
        };
        let (reply, ()) = tokio::join!(engine.post(SEND, &large), slow);
        assert_eq!((reply.status, reply.header("cache-control")), (200, Some("no-store")));
        assert_eq!(engine.calls(), [json!(["sendMember", with(&large, json!({ "remainingMs": 9_700 })), 0])]);
        needs_its_function(SEND, "sendMember", &body, "Cannot send the message.").await;
    });
}

#[test]
fn the_reference_routes_take_each_combination_of_their_optional_fields_and_no_other_key() {
    run(async {
        let engine = setup("agent", json!([])).start().await;
        let flags = json!({ "hostCheck": true, "pipeProof": true });
        for (path, required, optional) in [
            (LIST, json!({ "caller": caller() }), with(&flags, json!({ "compact": true }))),
            (BOUND, bound(), flags),
            (RESOLVE, json!({ "reference": "x" }), json!({ "configDir": "/synthetic/claude", "sourceId": "codex" })),
            ("/api/agent/open-session", json!({ "reference": "x" }), json!({ "configDir": "/synthetic/claude" })),
        ] {
            let names: Vec<&String> = optional.as_object().unwrap().keys().collect();
            for set in 0..1 << names.len() {
                let chosen = names.iter().enumerate().filter(|(index, _)| set >> index & 1 == 1);
                let chosen: Map<String, Value> =
                    chosen.map(|(_, name)| ((*name).clone(), optional[*name].clone())).collect();
                let body = with(&required, chosen.into());
                assert_eq!(engine.post(path, &body).await.status, 200, "{path} {body}");
            }
            let full = with(&required, optional.clone());
            assert_eq!(engine.post(path, &with(&full, json!({ "extra": true }))).await.status, 400, "{path}");
            assert_eq!(engine.post(path, &json!([full])).await.status, 400, "{path}");
            for name in required.as_object().unwrap().keys() {
                assert_eq!(engine.post(path, &without(&full, name)).await.status, 400, "{path} without {name}");
            }
            for name in names {
                assert_eq!(engine.post(path, &with(&required, json!({ name: false }))).await.status, 400, "{name}");
            }
        }
        // Only `resolve-session` takes a source.
        let body = json!({ "reference": "x", "sourceId": "codex" });
        assert_eq!(engine.post("/api/agent/open-session", &body).await.status, 400);
    });
}
