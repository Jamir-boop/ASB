//! `asb-phone-api.test.mjs`, and the Preferences routes of the phone files.

use super::*;

const SETTINGS: &str = "/api/phone/settings";
const REVOKE: &str = "/api/phone/devices/a1b2c3d4e5f6/revoke";
const PERMISSIONS: &str = "/api/phone/devices/a1b2c3d4e5f6/permissions";
const GETS: [&str; 3] = ["/api/phone", "/api/service", "/api/phone/files"];
const POSTS: [&str; 5] = [SETTINGS, "/api/phone/pairing", REVOKE, PERMISSIONS, "/api/phone/files/delete"];

fn configuration() -> Value {
    json!({ "enabled": true, "bindAddresses": ["192.168.50.4", "100.101.102.103"], "port": 4630 })
}

/// The settings with other fields.
fn with(change: Value) -> Value {
    let mut body = configuration();
    body.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
    body
}

/// A good body for the route.
fn body_for(path: &str) -> Value {
    match path {
        SETTINGS => configuration(),
        PERMISSIONS => json!({ "answer": true, "approve": false, "message": true }),
        _ => json!({}),
    }
}

#[test]
fn the_phone_routes_give_the_replies_of_the_gateway() {
    run(async {
        let engine = setup("phone hooks", json!([])).start().await;
        let status = engine.get("/api/phone").await;
        assert_eq!((status.status, status.header("cache-control")), (200, Some("no-store")));
        let hook = json!([{ "dir": "/made-up", "state": "installed" }]);
        let wanted = json!({ "enabled": true, "port": 4630, "devices": [], "claudeHook": hook, "codexHook": [] });
        assert_eq!(status.json(), wanted);
        // A hook that ASB cannot read gives no entry and no error.
        engine.fakes.fail("claudeHook", 0, "Private path");
        assert_eq!(engine.get("/api/phone").await.json()["claudeHook"], json!([]));
        engine.calls();
        for path in POSTS {
            let answer = engine.post(path, &body_for(path)).await;
            assert_eq!((answer.status, answer.header("cache-control")), (200, Some("no-store")), "{path}");
        }
        let wanted = [
            json!(["phoneSettings", configuration()]),
            json!(["phonePairing"]),
            json!(["phoneRevoke", services::DEVICE]),
            json!(["phoneRights", services::DEVICE, body_for(PERMISSIONS)]),
        ];
        assert_eq!(engine.calls(), wanted);
        let service = engine.get("/api/service").await;
        assert_eq!(service.json(), json!({ "service": false, "pid": std::process::id() }));
        assert_eq!(engine.loads(), 0);
        let service = Setup { is_service: true, ..setup("phone", json!([])) }.start().await;
        assert_eq!(service.get("/api/service").await.json()["service"], true);
    });
}

/// `phone-files.test.mjs` 775, its Preferences routes
#[test]
fn the_phone_files_are_counted_and_deleted_all_at_once() {
    run(async {
        let engine = setup("phone", json!([])).start().await;
        assert_eq!(engine.get("/api/phone/files").await.json(), json!({ "count": 0, "bytes": 0 }));
        let folder = at(&engine.folder, &format!("phone-files/{}", "a".repeat(32)));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(format!("{folder}/a.png"), [0; 68]).unwrap();
        assert_eq!(engine.get("/api/phone/files").await.json(), json!({ "count": 1, "bytes": 68 }));
        let deleted = engine.post("/api/phone/files/delete", &json!({})).await;
        assert_eq!((deleted.status, deleted.json()), (200, json!({ "count": 0, "bytes": 0 })));
        assert!(!std::fs::exists(folder).unwrap());
    });
}

#[test]
fn no_phone_route_exists_without_a_gateway() {
    run(async {
        let engine = Setup { is_service: true, ..setup("", json!([])) }.start().await;
        for path in GETS {
            assert_eq!(engine.get(path).await.status, 404, "{path}");
        }
        for path in POSTS {
            assert_eq!(engine.post(path, &body_for(path)).await.status, 404, "{path}");
        }
    });
}

#[test]
fn the_phone_routes_need_the_window_token_when_the_engine_has_one() {
    run(async {
        for token in [TOKEN, ""] {
            let engine = Setup { token, ..setup("phone", json!([])) }.start().await;
            let routes = GETS.map(|path| ("GET", path)).into_iter().chain(POSTS.map(|path| ("POST", path)));
            for (method, path) in routes {
                let body = js::stringify(&body_for(path));
                for given in ["", "window-tokem", "window-token-long"] {
                    let headers = [("x-asb-source-token", given)];
                    let answer = engine.request(method, path, &headers, (method == "POST").then_some(&*body)).await;
                    if token.is_empty() {
                        assert_eq!(answer.status, 200, "{path}");
                    } else {
                        let error = "Use phone access settings from the ASB window.";
                        assert_eq!(answer.error(), (403, error.to_owned()), "{path}");
                    }
                }
            }
            assert_eq!(engine.calls().is_empty(), !token.is_empty());
            assert_eq!(engine.get("/api/phone").await.status, 200);
        }
    });
}

#[test]
fn the_phone_routes_check_the_host_the_origin_the_fetch_site_and_the_method_first() {
    run(async {
        let engine = setup("phone", json!([])).start().await;
        let base = engine.base();
        let bad = [
            ("host", "example.invalid"),
            ("origin", "https://example.invalid"),
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-site", "same-site"),
        ];
        for path in GETS {
            for header in bad {
                assert_eq!(engine.get_with(path, &[header]).await.status, 403, "{path} {header:?}");
            }
            let post = engine.post(path, &json!({})).await;
            assert_eq!((post.status, post.header("allow")), (405, Some("GET")));
        }
        for path in POSTS {
            let body = js::stringify(&body_for(path));
            for header in bad.into_iter().chain([("origin", ""), ("sec-fetch-site", "none")]) {
                assert_eq!(engine.post_with(path, &body, &[header]).await.status, 403, "{path} {header:?}");
            }
            let get = engine.get(path).await;
            assert_eq!((get.status, get.header("allow")), (405, Some("POST")));
        }
        assert_eq!(engine.calls(), NONE);
        for headers in
            [&[][..], &[("origin", &*base)], &[("sec-fetch-site", "same-origin")], &[("sec-fetch-site", "none")]]
        {
            assert_eq!(engine.get_with("/api/phone", headers).await.status, 200);
        }
        let body = js::stringify(&configuration());
        assert_eq!(engine.post_with(SETTINGS, &body, &[("sec-fetch-site", "same-origin")]).await.status, 200);
    });
}

#[test]
fn a_phone_action_needs_exactly_its_own_body() {
    run(async {
        let engine = setup("phone", json!([])).start().await;
        let invalid = (400, "Invalid phone action.".to_owned());
        for path in POSTS {
            for body in ["{", "null", "[]", "false", "\"text\"", "{\"extra\":true}", "{\"enabled\":true}"] {
                assert_eq!(engine.post_with(path, body, &[]).await.error(), invalid, "{path} {body}");
            }
        }
        // `phone-files.test.mjs` 663
        for body in [
            json!({ "answer": true }),
            json!({ "answer": true, "approve": 1, "message": true }),
            json!({ "answer": true, "approve": true, "message": true, "extra": true }),
        ] {
            assert_eq!(engine.post(PERMISSIONS, &body).await.error(), invalid, "{body}");
        }
        for path in [
            "/api/transcribe",
            "/api/phone/voice",
            "/api/phone/devices/../revoke",
            "/api/phone/devices/ABCDEF123456/revoke",
        ] {
            assert_eq!(engine.post(path, &json!({})).await.status, 404, "{path}");
        }
        assert_eq!(engine.calls(), NONE);
    });
}

#[test]
fn the_phone_settings_check_the_switches_the_addresses_and_the_port() {
    run(async {
        let engine = setup("phone", json!([])).start().await;
        for change in [
            json!({ "enabled": 1 }),
            json!({ "enabled": null }),
            json!({ "bindAddresses": "192.168.50.4" }),
            json!({ "bindAddresses": [1] }),
            json!({ "bindAddresses": ["192.168.50.4", "192.168.50.4"] }),
            json!({ "bindAddresses": vec!["192.168.50.4"; 9] }),
            json!({ "bindAddress": "192.168.50.4" }),
            json!({ "port": 1023 }),
            json!({ "port": 65536 }),
            json!({ "port": 4630.5 }),
            json!({ "port": "4630" }),
            json!({ "port": engine.port }),
            json!({ "extra": true }),
            json!({ "sendText": 1 }),
            json!({ "sendText": "true" }),
            json!({ "sendText": null }),
            json!({ "sendText": true, "extra": true }),
            json!({ "answer": 1 }),
            json!({ "answer": null }),
            json!({ "approve": 1 }),
            json!({ "approve": "true" }),
            json!({ "message": 1 }),
        ] {
            assert_eq!(engine.post(SETTINGS, &with(change.clone())).await.status, 400, "{change}");
        }
        assert_eq!(engine.calls(), NONE);
        // Each set of fields goes to the gateway as it is; the gateway checks the addresses.
        for body in [
            json!({ "enabled": false, "bindAddresses": [], "port": 1024 }),
            json!({ "enabled": false, "bindAddresses": ["10.147.17.4"], "port": 1024 }),
            with(json!({ "port": 65535 })),
            with(json!({ "sendText": true })),
            with(json!({ "answer": true })),
            with(json!({ "sendText": true, "answer": false })),
            with(json!({ "sendText": true, "answer": true, "approve": false, "message": true })),
        ] {
            assert_eq!(engine.post(SETTINGS, &body).await.status, 200);
            assert_eq!(engine.calls(), [json!(["phoneSettings", body])]);
        }
    });
}

#[test]
fn an_error_for_the_user_keeps_its_text_and_another_one_is_hidden() {
    run(async {
        let engine = setup("phone", json!([])).start().await;
        let actions = [
            ("phoneStatus", "GET", "/api/phone"),
            ("phoneSettings", "POST", SETTINGS),
            ("phonePairing", "POST", "/api/phone/pairing"),
            ("phoneRevoke", "POST", REVOKE),
            ("phoneRights", "POST", PERMISSIONS),
        ];
        for (status, message, shown) in [
            (400, "Turn on phone access first.", "Turn on phone access first."),
            (0, "Private path and token", "Cannot update ASB phone access."),
        ] {
            for (name, method, path) in actions {
                engine.fakes.fail(name, status, message);
                let body = js::stringify(&body_for(path));
                let answer = engine.request(method, path, &[], (method == "POST").then_some(&*body)).await;
                let status = if status == 0 { 500 } else { status };
                assert_eq!(answer.error(), (status, shown.to_owned()), "{path}");
            }
        }
    });
}
