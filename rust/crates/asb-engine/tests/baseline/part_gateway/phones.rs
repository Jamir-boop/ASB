//! Pairing, the token check, the throttle, hello, and revoking.

use asb_core::local_http::DEFAULT_BODY_LIMIT;

use super::*;

#[test]
fn pairing_is_single_use_expires_replaces_old_codes_and_ends_after_eight_wrong_codes() {
    local(async {
        let f = fixture(Setup::default()).await;
        let info = f.gateway.create_pairing().await.unwrap();
        let code = link_value(&info.uri, "c");
        let first = f.pair_with(&code, "  Test\nphone\u{85}  ").await;
        assert_eq!(first.status, 200);
        let value = first.json();
        let is_base64url = |byte: u8| byte.is_ascii_alphanumeric() || b"_-".contains(&byte);
        assert!(str(&value["token"]).len() == 43 && str(&value["token"]).bytes().all(is_base64url));
        assert!(str(&value["deviceId"]).len() == 12);
        assert_eq!(
            value.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["deviceId", "token", "serverName", "asbVersion", "api"]
        );
        assert_eq!(link_value(&info.uri, "n"), "Test PC & lab");
        assert_eq!(link_value(&info.uri, "v"), "2");
        assert_eq!(link_value(&info.uri, "a"), "lan:127.0.0.1");
        let names = async || -> Vec<String> {
            f.gateway.status().await.unwrap().devices.iter().map(|device| device.name.to_string_lossy()).collect()
        };
        assert_eq!(names().await, ["Testphone"]);
        assert_eq!(f.pair_with(&code, "Phone").await.status, 403);
        let expired = f.code().await;
        f.advance(600_000);
        assert_eq!(f.pair_with(&expired, "Phone").await.status, 403);
        assert_eq!(f.gateway.status().await.unwrap().pairing_expires_at_ms, 0);
        let (replaced, active) = (f.code().await, f.code().await);
        assert_eq!(f.pair_with(&replaced, "Phone").await.status, 403);
        for _ in 0..7 {
            assert_eq!(f.pair_with("wrong", "Phone").await.status, 403);
        }
        assert_eq!(f.pair_with(&active, "Phone").await.status, 403);
        assert_eq!(names().await.len(), 1);
        f.pair("\n\0").await;
        f.pair(&"x".repeat(80)).await;
        assert_eq!(names().await, ["Testphone".to_owned(), "Phone".to_owned(), "x".repeat(64)]);
    });
}

#[test]
fn eight_paired_devices_prevent_a_ninth_device() {
    local(async {
        let f = fixture(Setup::default()).await;
        for number in 0..8 {
            f.pair(&format!("Phone {number}")).await;
        }
        let ninth = f.pair_with(&f.code().await, "Test phone").await;
        assert_eq!(ninth.both(), error(409, "Remove a paired phone in ASB first."));
        assert_eq!(f.gateway.status().await.unwrap().devices.len(), 8);
    });
}

#[test]
fn bearer_authentication_needs_the_exact_token_and_hello_reports_the_paired_device() {
    local(async {
        let f = fixture(Setup::default()).await;
        let (id, token) = f.pair("Test phone").await;
        for authorization in [
            String::new(),
            format!("Bearer {}", "a".repeat(43)),
            format!("bearer {token}"),
            format!("Bearer {token}="),
            format!("Bearer {token} extra"),
            "Basic xxx".into(),
        ] {
            let headers = vec![("authorization", authorization)];
            let reply = f.ask("/phone/v1/hello", Ask { headers, ..Ask::default() }).await;
            assert_eq!(reply.both(), error(401, "This phone is not paired with ASB."));
            assert_eq!(reply.header("cache-control").as_deref(), Some("no-store"));
            assert_eq!(reply.header("x-content-type-options").as_deref(), Some("nosniff"));
        }
        // No group: the machine ID is the first 16 fingerprint characters, and no other engine is listed.
        let machine_id = f.gateway.status().await.unwrap().fingerprint[..16].to_owned();
        let wanted = json!({
            "api": 1, "asbVersion": "1.8.1", "deviceId": id, "serverName": "Test PC & lab",
            "addresses": [{ "kind": "lan", "address": LOOPBACK }], "port": f.port.get(), "machineId": machine_id, "engines": [],
            "sendText": true, "answer": true, "approve": true, "message": true, "chatTools": true, "files": true,
        });
        assert_eq!(f.get("/phone/v1/hello", &token).await.text(), wanted.to_string());
    });
}

#[test]
fn twenty_failures_throttle_the_remote_for_one_minute_and_use_a_sliding_window() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        let fail = async || f.ask("/phone/v1/hello", Ask::default()).await.status;
        for _ in 0..10 {
            assert_eq!(fail().await, 401);
        }
        f.advance(60_000);
        for _ in 0..19 {
            assert_eq!(fail().await, 401);
        }
        assert_eq!(f.pair_with("wrong", "Phone").await.status, 403);
        let blocked = f.get("/phone/v1/hello", &token).await;
        assert_eq!(blocked.both(), error(429, "Too many failed attempts. Wait one minute."));
        f.advance(59_999);
        assert_eq!(f.get("/phone/v1/hello", &token).await.status, 429);
        f.advance(1);
        assert_eq!(f.get("/phone/v1/hello", &token).await.status, 200);
        assert_eq!(f.gateway.status().await.unwrap().devices.len(), 1);
    });
}

#[test]
fn revoking_a_device_rejects_its_old_token_and_persists_across_a_new_gateway() {
    local(async {
        let f = fixture(Setup::default()).await;
        let (id, token) = f.pair("Test phone").await;
        f.hello(&token).await;
        assert_eq!(f.gateway.revoke_device(&id).await.unwrap().devices, []);
        assert_eq!(f.get("/phone/v1/hello", &token).await.status, 401);
        assert_eq!(read_json(&f.store.settings)["devices"], json!([]));
        assert_eq!(f.store.gateway().status().await.unwrap().devices, []);
        let refused = f.gateway.revoke_device("../phone.json").await;
        assert_eq!(refused, Err(HttpError::new(400, "Invalid phone ID.")));
    });
}

#[test]
fn status_omits_pairing_codes_tokens_and_hashes_and_returns_independent_data() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        let active = f.gateway.create_pairing().await.unwrap();
        let status = f.gateway.status().await.unwrap();
        let text = js::stringify_lossless(&status.to_json());
        for secret in ["\"token\"", "tokenSha256", &token, &sha256(&token), &link_value(&active.uri, "c")] {
            assert!(!text.contains(secret), "{secret}");
        }
        assert_eq!(status.pairing_expires_at_ms, active.expires_at_ms);
        let file = read(&f.store.settings);
        assert!(!file.contains(&token) && file.contains(&sha256(&token)));
    });
}

#[test]
fn pairing_validation_and_byte_limits_reject_malformed_requests_before_proxying() {
    local(async {
        let f = fixture(Setup::default()).await;
        for body in [
            "{",
            "null",
            "[]",
            "{}",
            r#"{"code":"a"}"#,
            r#"{"code":1,"deviceName":"Phone"}"#,
            r#"{"code":"a","deviceName":null}"#,
            r#"{"code":"a","deviceName":"Phone","extra":true}"#,
        ] {
            let ask = Ask { method: Some("POST"), body: Some(body.into()), ..Ask::default() };
            assert_eq!(f.ask("/phone/v1/pair", ask).await.both(), error(400, "Invalid pairing request."), "{body}");
        }
        let token = f.token().await;
        for path in ["/phone/v1/pair", "/phone/v1/threads/x/open"] {
            let reply = f.post(path, &token, "é".repeat(DEFAULT_BODY_LIMIT / 2 + 1)).await;
            assert_eq!(reply.both(), error(413, "Request body too large."));
        }
        assert_eq!(f.post("/phone/v1/threads/x/open", &token, vec![b' '; DEFAULT_BODY_LIMIT]).await.status, 200);
        // The phone's open body is read and then dropped: the engine gets an empty body.
        assert_eq!(f.seen().iter().map(|record| record.body.len()).collect::<Vec<_>>(), [0]);
        assert_eq!(f.gateway.status().await.unwrap().devices.len(), 1);
    });
}

#[test]
fn concurrent_pairing_cannot_consume_one_code_twice_or_exceed_the_device_limit() {
    local(async {
        let f = fixture(Setup::default()).await;
        let code = f.code().await;
        let (one, two) = tokio::join!(f.pair_with(&code, "Phone"), f.pair_with(&code, "Phone"));
        let mut statuses = [one.status, two.status];
        statuses.sort_unstable();
        assert_eq!(statuses, [200, 403]);
        for _ in 0..6 {
            f.token().await;
        }
        let last = f.code().await;
        let pair = || f.pair_with(&last, "Last");
        let (one, two, three) = tokio::join!(pair(), pair(), pair());
        assert_eq!([one, two, three].iter().filter(|reply| reply.status == 200).count(), 1);
        assert_eq!(f.gateway.status().await.unwrap().devices.len(), 8);
    });
}

#[test]
fn failed_persistence_does_not_pair_or_revoke_a_device_and_leaves_pairing_retryable() {
    local(async {
        let f = fixture(Setup::default()).await;
        let code = f.code().await;
        let temporary = format!("{}.tmp", f.store.settings);
        std::fs::create_dir(&temporary).unwrap();
        let failed = f.pair_with(&code, "Phone").await;
        assert_eq!(failed.both(), error(500, "ASB cannot save phone settings."));
        assert_eq!(f.gateway.status().await.unwrap().devices.len(), 0);
        std::fs::remove_dir(&temporary).unwrap();
        assert_eq!(f.pair_with(&code, "Phone").await.status, 200);
        let (id, token) = f.pair("Test phone").await;
        std::fs::create_dir(&temporary).unwrap();
        assert!(f.gateway.revoke_device(&id).await.is_err());
        assert_eq!(f.gateway.status().await.unwrap().devices.len(), 2);
        // The last-seen time cannot be saved: the request goes on, and the status has the error.
        f.hello(&token).await;
        assert_eq!(f.gateway.status().await.unwrap().error, "ASB cannot save phone settings.");
    });
}

#[test]
fn last_seen_state_saves_at_most_once_per_ten_minutes_and_flushes_on_stop() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        let stored = || read_json(&f.store.settings)["devices"][0]["lastSeenAtMs"].as_i64().unwrap();
        let hello = async || drop(f.hello(&token).await);
        assert_eq!(stored(), 0);
        hello().await;
        assert_eq!(stored(), 1_000_000);
        f.advance(599_999);
        hello().await;
        assert_eq!(stored(), 1_000_000);
        assert_eq!(f.gateway.status().await.unwrap().devices[0].last_seen_at_ms, 1_599_999);
        assert_eq!(f.gateway.devices().await.unwrap()[0].last_seen_at_ms.get(), 1_599_999);
        f.advance(1);
        hello().await;
        assert_eq!(stored(), 1_600_000);
        f.advance(1);
        hello().await;
        f.gateway.stop().await.unwrap();
        assert_eq!(stored(), 1_600_001);
        assert!(!f.gateway.status().await.unwrap().running);
        assert!(f.try_ask("/phone/v1/hello", Ask::default()).await.is_err());
    });
}

/// Baseline bug kept (`parity/baseline-bugs.md`): a name with half an emoji pairs and stays in the file, and each forwarded route then fails.
#[test]
fn a_device_name_with_a_lone_surrogate_stays_and_its_forwards_fail() {
    local(async {
        let f = fixture(Setup::default()).await;
        let body = format!(r#"{{"code":"{}","deviceName":" a\ud83d\u0001b\ude00 "}}"#, f.code().await);
        let ask = Ask { method: Some("POST"), body: Some(body.into()), ..Ask::default() };
        let reply = f.ask("/phone/v1/pair", ask).await;
        assert_eq!(reply.status, 200);
        assert!(read(&f.store.settings).contains(r#""name": "a\ud83db\ude00""#), "{}", read(&f.store.settings));
        let token = str(&reply.json()["token"]).to_owned();
        f.hello(&token).await;
        let failed = f.get("/phone/v1/dashboard", &token).await;
        assert_eq!(failed.both(), error(500, "ASB cannot save phone settings."));
        assert!(f.seen().is_empty());
        let name = f.gateway.devices().await.unwrap()[0].name.clone();
        assert_eq!(name, Units::from(vec![0x61, 0xd83d, 0x62, 0xde00]));
    });
}

/// The control characters go before the name is cut, so an emoji whose halves they split is one character of the 64.
#[test]
fn a_device_name_is_cut_after_its_control_characters_are_gone() {
    local(async {
        let f = fixture(Setup::default()).await;
        for (size, end, kept) in [(63, "", ""), (62, "yz", "y")] {
            let start = "x".repeat(size);
            let body = format!(r#"{{"code":"{}","deviceName":"{start}\ud83d\u0001\udcf1{end}"}}"#, f.code().await);
            let ask = Ask { method: Some("POST"), body: Some(body.into()), ..Ask::default() };
            let reply = f.ask("/phone/v1/pair", ask).await.json();
            let name = f.gateway.devices().await.unwrap()[0].name.clone();
            assert_eq!(name, Units::from(&*format!("{start}\u{1f4f1}{kept}")));
            assert_eq!(f.get("/phone/v1/dashboard", str(&reply["token"])).await.status, 200);
            f.gateway.revoke_device(str(&reply["deviceId"])).await.unwrap();
        }
    });
}

/// 1.26.0 refuses only on a response that is open.
#[test]
fn a_failed_save_does_not_count_for_the_throttle_when_the_phone_left() {
    local_with_one_file_thread(async {
        for leaves in [true, false] {
            let f = fixture(Setup::default()).await;
            let token = f.token().await;
            for _ in 0..19 {
                assert_eq!(f.pair_with("wrong", "Phone").await.status, 403);
            }
            let body = json!({ "code": f.code().await, "deviceName": "Phone" }).to_string();
            let temporary = format!("{}.tmp", f.store.settings);
            std::fs::create_dir(&temporary).unwrap();
            let mut socket = f.socket().await;
            let free = hold_files();
            let head = "POST /phone/v1/pair HTTP/1.1\r\nHost: a\r\nConnection: close\r\n";
            socket.write(format!("{head}Content-Length: {}\r\n\r\n{body}", body.len())).await;
            settle().await;
            let socket = (!leaves).then_some(socket);
            settle().await;
            drop(free);
            if let Some(mut socket) = socket {
                assert!(socket.rest().await.starts_with("HTTP/1.1 500 "));
            }
            // It waits for the pairing.
            assert_eq!(f.gateway.status().await.unwrap().devices.len(), 1);
            std::fs::remove_dir(&temporary).unwrap();
            assert_eq!(f.get("/phone/v1/hello", &token).await.status, if leaves { 200 } else { 429 });
        }
    });
}
