//! `/api/dashboard`: the tag, the compressed reply, the saved last list, the phone lists, and the request cards. Also the palette.

use std::io::Read as _;

use asb_core::js::Lossless;
use flate2::read::GzDecoder;

use super::*;

const PATH: &str = "/api/dashboard";
const DEVICE_HEADER: &str = "x-asb-phone-device-id";
const PHONE: Headers<'static> = &[(DEVICE_HEADER, "test")];

impl Engine {
    /// A list, after the check that its tag is the one of its content.
    async fn list(&self, query: &str, headers: Headers<'_>) -> Answer {
        let answer = self.get_with(&format!("{PATH}{query}"), headers).await;
        // The tag of a phone list also has the rights of the phone.
        if answer.status == 200 && !headers.iter().any(|(name, _)| *name == DEVICE_HEADER) {
            let mut content = answer.json();
            content.as_object_mut().unwrap().shift_remove("generatedAtMs");
            let content = js::stringify(&content);
            assert!([tag_of(&content), tag_of(&format!("text=1\0{content}"))].contains(&etag(&answer).to_owned()));
        }
        answer
    }

    async fn rows(&self, query: &str, headers: Headers<'_>) -> Vec<Value> {
        self.list(query, headers).await.json()["threads"].as_array().unwrap().clone()
    }
}

fn etag(answer: &Answer) -> &str {
    answer.header("etag").unwrap()
}

/// The JSON without its colors in upper case.
fn lower() -> Value {
    json!({ "mode": "gnome", "colors": {
        "background": "#242424", "text": "#ffffff", "accent": "#78aeed", "muted": "#c8c8c8", "divider": "#5b5b5b", "success": "#8ff0a4",
        "warning": "#f8e45c",
    } })
}

fn gnome() -> Value {
    let mut palette = lower();
    palette["colors"]["text"] = "#FFFFFF".into();
    palette["colors"]["accent"] = "#78AEED".into();
    palette
}

/// `asb-server.test.mjs` 283
#[test]
fn the_dashboard_reply_has_a_content_tag_and_an_equal_tag_gets_304_with_no_body() {
    run(async {
        let mut start = setup("", json!([]));
        start.board = json!({
            "providers": [{ "id": "codex", "message": "ok" }], "threads": [{ "id": "one", "title": "A" }], "refreshIntervalMs": 5_000,
            "persistentUnread": false,
        });
        let engine = start.start().await;
        let board = engine.fakes.board.borrow().clone();
        let first = engine.list("?force=1", &[]).await;
        let tag = etag(&first).to_owned();
        assert_eq!((tag.len(), first.header("cache-control")), (45, Some("no-store")));
        let mut names: Vec<String> = first.json().as_object().unwrap().keys().cloned().collect();
        names.sort_unstable();
        let wanted = [
            "generatedAtMs",
            "messages",
            "palette",
            "persistentUnread",
            "providers",
            "refreshIntervalMs",
            "summary",
            "threads",
        ];
        assert_eq!(names, wanted);
        assert_eq!(first.json()["threads"], board["threads"]);
        engine.clock.add(1);
        let second = engine.list("?force=1", &[]).await;
        assert_eq!((etag(&second), &second.json()["generatedAtMs"]), (&*tag, &json!(NOW + 1)));
        assert_eq!(etag(&engine.list("", &[]).await), tag);

        let changes: [(&str, Value); 4] = [
            ("/threads/0/title", json!("B")),
            ("/providers/0/message", json!("Not found")),
            ("/persistentUnread", json!(true)),
            ("/refreshIntervalMs", json!(2_000)),
        ];
        for (place, value) in changes {
            engine.change_board(|board| *board.pointer_mut(place).unwrap() = value);
            assert_ne!(etag(&engine.list("?force=1", &[]).await), tag, "{place}");
            engine.fakes.board.replace(board.clone());
        }
        engine.change_board(|board| board["messages"] = json!([{ "from": "two", "to": "one", "atMs": 1 }]));
        assert_ne!(etag(&engine.list("?force=1", &[]).await), tag);
        engine.fakes.board.replace(board);

        let loads = engine.loads();
        let known = [("if-none-match", &*tag)];
        let same = engine.list("?force=1", &known).await;
        assert_eq!((same.status, etag(&same), &*same.body), (304, &*tag, ""));
        assert_eq!(same.header("cache-control"), Some("no-store"));
        assert_eq!(same.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(engine.loads(), loads + 1);
        assert_eq!(engine.list("", &known).await.status, 304);
        for headers in [&[][..], &[("if-none-match", "\"other\"")], &[("if-none-match", &tag[1..tag.len() - 1])]] {
            let reply = engine.list("", headers).await;
            assert_eq!((reply.status, etag(&reply)), (200, &*tag), "{headers:?}");
        }
        let refused = engine.list("", &[known[0], ("origin", "https://example.com")]).await;
        assert_eq!((refused.header("etag"), refused.error()), (None, (403, "Use the local ASB API.".to_owned())));
        assert_eq!(engine.list("", &[known[0], ("sec-fetch-site", "cross-site")]).await.status, 403);
        engine.change_board(|board| board["threads"][0]["title"] = "B".into());
        assert_eq!(engine.list("?force=1", &known).await.status, 200);
    });
}

/// `asb-server.test.mjs` 339 and 436: each change of a cached row, the palette, and a scan.
#[test]
fn each_action_on_a_cached_row_gives_a_new_reply_and_only_some_need_a_new_scan() {
    run(async {
        let engine = setup("rows", json!([{ "id": "one" }])).start().await;
        let mut previous = engine.list("", &[]).await;
        for headers in [&[][..], &[("if-none-match", "\"other\"")]] {
            assert_eq!(engine.list("", headers).await, previous);
        }
        assert_eq!(engine.list("", &[("if-none-match", etag(&previous))]).await.status, 304);
        assert_eq!(engine.loads(), 1);
        // The action, the scans from it to the next read, and the mark of the made-up service. A scan makes new rows.
        for (action, body, scans, mark) in [
            ("mark-unread", "{}", 0, json!("unread")),
            ("drawer-in", "{}", 0, json!("drawer")),
            ("mark-read", "{}", 0, json!("read")),
            ("drawer-out", "{}", 0, json!("drawer")),
            ("mute", "{}", 1, Value::Null),
            ("unmute", "{}", 1, Value::Null),
            ("pin", "{}", 1, Value::Null),
            ("unpin", "{}", 1, Value::Null),
            ("discard-result", "{\"next\":true}", 1, json!("discard")),
            ("mark-read", "{}", 0, json!("read")),
            ("keep-result", "{}", 0, json!("discard")),
        ] {
            let loads = engine.loads();
            assert_eq!(engine.post_with(&format!("/api/threads/one/{action}"), body, &[]).await.status, 200);
            let changed = engine.list("", &[]).await;
            assert_eq!(changed.json()["threads"][0]["marked"], mark, "{action}");
            assert_eq!(engine.loads(), loads + scans, "{action}");
            assert_eq!(etag(&changed) == etag(&previous), changed.json() == previous.json(), "{action}");
            assert_eq!(engine.list("", &[("if-none-match", etag(&changed))]).await.status, 304, "{action}");
            previous = changed;
        }
        let palette = engine.post("/api/palette", &lower()).await;
        assert_eq!(palette.json(), json!({ "changed": true }));
        let themed = engine.list("", &[("if-none-match", etag(&previous))]).await;
        assert_eq!((themed.status, &themed.json()["palette"]), (200, &lower()));
        engine.clock.add(1);
        engine.change_board(|board| board["threads"][0]["marked"] = "discard".into());
        let forced = engine.list("?force=1", &[]).await;
        assert_eq!((etag(&forced), &forced.json()["generatedAtMs"]), (etag(&themed), &json!(NOW + 1)));
    });
}

/// `asb-server.test.mjs` 390
#[test]
fn the_list_goes_as_one_gzip_member_to_a_client_that_asks() {
    run(async {
        let rows = |title: &str| -> Value {
            let row = |index| json!({ "id": format!("row-{index}"), "title": format!("{title} {index}"), "cwd": format!("/made-up/{index}") });
            (0..200).map(row).collect()
        };
        let engine = setup("", rows("Made-up 1")).start().await;
        let plain = engine.list("", &[]).await;
        assert_eq!((plain.header("content-encoding"), plain.header("vary")), (None, None));
        let zipped = engine.list("", &[("accept-encoding", "gzip, deflate")]).await;
        assert_eq!((zipped.header("content-encoding"), zipped.header("vary")), (Some("gzip"), Some("Accept-Encoding")));
        assert_eq!((etag(&zipped), zipped.json()), (etag(&plain), plain.json()));
        assert!(zipped.sent.len() * 5 < plain.sent.len());
        // A browser reads only the first member.
        let mut first = String::new();
        GzDecoder::new(&*zipped.sent).read_to_string(&mut first).unwrap();
        assert_eq!(first, zipped.body);
        let known = [("accept-encoding", "gzip"), ("if-none-match", etag(&plain))];
        let same = engine.list("", &known).await;
        assert_eq!((same.status, same.sent.len(), same.header("content-encoding")), (304, 0, None));
        let refused = engine.list("", &[("accept-encoding", "gzip;q=0, identity")]).await;
        assert_eq!(refused.header("content-encoding"), None);
        engine.change_board(|board| board["threads"] = rows("Made-up 2"));
        let changed = engine.list("?force=1", &[("accept-encoding", "gzip")]).await;
        assert_eq!(changed.json()["threads"][0]["title"], "Made-up 2 0");
    });
}

/// `asb-server.test.mjs` 424 and `local-clients-contract.test.mjs` 65: the caller of the server changes a row, and tells the server.
#[test]
fn a_change_in_place_from_outside_gives_a_new_reply_and_an_event_with_a_new_panel_tag() {
    run(async {
        let engine = setup("machines", json!([{ "id": "one", "title": "A", "pending": true }])).start().await;
        let first = engine.list("", &[]).await;
        tick().await;
        let events = engine.events("").await;
        let board = engine.server.dashboard(false).await.unwrap();
        for title in ["B", "C"] {
            board.borrow_mut().threads[0].set("title", title);
            engine.server.invalidate_dashboard("title", Invalidation::IN_PLACE);
            settle().await;
        }
        let second = engine.list("", &[]).await;
        assert_eq!((second.json()["threads"][0]["title"].clone(), engine.loads()), (json!("C"), 1));
        assert_ne!(etag(&first), etag(&second));
        tick().await;
        let changes = events.data(&engine, "dashboard").await;
        assert!(!changes.is_empty());
        for change in &changes {
            assert_eq!((&change["reason"], str(&change["panel"]).len()), (&json!("title"), 16));
        }
    });
}

/// `switchboard.test.mjs` 758 and `asb-runtime.test.mjs` 162
#[test]
fn only_requests_of_this_pc_read_and_no_web_page_has_a_route() {
    run(async {
        let engine = setup("sources", json!([])).start().await;
        for path in
            ["/", "/index.html", "/app.js", "/api/reviews", "/api/search", "/api/notifications", "/api/prompt-packs"]
        {
            for method in ["GET", "POST"] {
                let answer = engine.request(method, path, &[], None).await;
                assert_eq!(answer.error(), (404, NO_ROUTE.to_owned()), "{path}");
            }
        }
        assert_eq!(engine.post(PATH, &json!({})).await.status, 405);
        let base = engine.base();
        for path in [PATH, "/api/dashboard?force=1", "/api/sources", "/api/events"] {
            for headers in [
                &[("host", "attacker.test")][..],
                &[("origin", "https://example.com")],
                &[("origin", "null")],
                &[("sec-fetch-site", "cross-site")],
                &[("sec-fetch-site", "same-site")],
                &[("origin", &base), ("sec-fetch-site", "cross-site")],
            ] {
                assert_eq!(engine.get_with(path, headers).await.status, 403, "{path} {headers:?}");
            }
            // An empty header is a header too.
            for name in ["origin", "sec-fetch-site"] {
                let headers = [("host", &*format!("127.0.0.1:{}", engine.port)), (name, "")];
                assert_eq!(engine.send("GET", path, &headers, None).await.status, 403, "{path} {name}");
            }
        }
        assert_eq!((engine.loads(), engine.calls()), (0, vec![]));
        for headers in [
            &[][..],
            &[("origin", &*base)],
            &[("origin", &base), ("sec-fetch-site", "same-origin")],
            &[("sec-fetch-site", "none")],
        ] {
            for path in [PATH, "/api/dashboard?force=1", "/api/sources"] {
                assert_eq!(engine.get_with(path, headers).await.status, 200, "{path} {headers:?}");
            }
            assert_eq!(engine.events_with("", headers).await.head.status, 200, "{headers:?}");
        }
        let malformed = engine.request("GET", "//", &[], None).await;
        assert_eq!(malformed.error(), (400, "Invalid request URL.".to_owned()));
    });
}

const MACHINE: &str = "0123456789abcdef";

fn saved_row() -> Value {
    json!({ "id": "saved-1", "title": "Saved", "state": "idle", "pending": false })
}

/// Only the owner can use the file or folder.
fn make_private(path: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if std::fs::metadata(path).unwrap().is_dir() { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// A new service engine with a saved list of these rows, whose first scan waits.
async fn with_saved_list(has: &str, saved: Value) -> Engine {
    let row = json!({ "id": "new", "title": "Fresh", "state": "idle", "pending": true });
    let start = Setup { is_service: true, holds_scan: true, ..setup(has, json!([row])) };
    start
        .start_with(|snapshot, options| {
            let folder = at(&options.env["XDG_STATE_HOME"], "asb");
            std::fs::create_dir_all(&folder).unwrap();
            make_private(&folder);
            snapshot.saved_list_file = at(&folder, "last-list.json");
            snapshot.machine_id = Rc::new(|| MACHINE.to_owned());
            let saved = json!({ "version": 1, "machineId": MACHINE, "sourcesRevision": services::hex(), "savedAtMs": NOW - 5_000, "list": {
                "threads": saved, "providers": [], "messages": [],
                "refreshIntervalMs": 5_000, "sourcesRevision": services::hex(), "summary": { "needs": 0, "working": 0, "total": saved.as_array().unwrap().len() },
            } });
            std::fs::write(&snapshot.saved_list_file, saved.to_string()).unwrap();
            make_private(&snapshot.saved_list_file);
        })
        .await
}

/// `dashboard-saved-list.test.mjs` 254, 282, and 363
#[test]
fn a_new_engine_answers_stale_1_at_once_with_a_tag_of_its_own_until_the_first_scan_ends() {
    run(async {
        let engine = with_saved_list("machines", json!([saved_row()])).await;
        let stale = engine.get("/api/dashboard?stale=1").await;
        let body = stale.json();
        assert_eq!((&body["stale"], &body["savedAtMs"]), (&json!(true), &json!(NOW - 5_000)));
        assert_eq!((&body["threads"][0]["id"], &body["threads"][1]), (&json!("saved-1"), &Value::Null));
        let mut content = body.clone();
        for name in ["stale", "savedAtMs"] {
            content.as_object_mut().unwrap().shift_remove(name);
        }
        let tag = tag_of(&format!("stale\0{}", js::stringify(&content)));
        assert_eq!((etag(&stale), stale.header("cache-control")), (&*tag, Some("no-store")));
        // The saved list asks for no panel count, and its tag never gives a 304.
        assert_eq!(engine.calls(), NONE);
        let again = engine
            .get_with("/api/dashboard?stale=1", &[("if-none-match", etag(&stale)), ("accept-encoding", "gzip")])
            .await;
        assert_eq!((again.status, etag(&again), again.header("content-encoding")), (200, etag(&stale), Some("gzip")));
        assert_eq!(again.json(), body);
        // The other reads wait: the board without `stale=1`, and each phone.
        let known = [("if-none-match", etag(&stale))];
        let (plain, phone, ()) =
            tokio::join!(engine.list("", &known), engine.list("?stale=1&force=1&text=1", PHONE), async {
                until("requests", || engine.server.snapshot().activity().clients == 0).await;
                settle_files().await;
                assert_eq!(engine.loads(), 1);
                engine.fakes.release("load");
            });
        for reply in [plain, phone, engine.list("?stale=1", &[]).await] {
            let body = reply.json();
            assert_eq!((reply.status, &body["threads"][0]["id"], body.get("stale")), (200, &json!("new"), None));
            assert_ne!(etag(&reply), etag(&stale));
        }
    });
}

/// `dashboard-saved-list.test.mjs` 342 (its route half)
#[test]
fn a_retired_duet_row_never_appears_in_the_first_list_or_the_panel() {
    run(async {
        let duet = json!({ "id": "old", "provider": "claude-duet", "state": "waiting", "pending": true });
        let engine = with_saved_list("machines", json!([saved_row(), duet])).await;
        engine.change_board(|board| board["threads"] = json!([{ "id": "fresh", "state": "idle" }]));
        let stale = engine.get("/api/dashboard?stale=1").await.json();
        assert_eq!((&stale["threads"][0]["id"], &stale["threads"][1]), (&json!("saved-1"), &Value::Null));
        assert_eq!(stale["summary"], json!({ "needs": 0, "working": 0, "total": 1 }));
        engine.fakes.release("load");
        let panel = engine.get("/api/panel").await.json();
        assert_eq!((&panel["needs"], &panel["needsRows"], &panel["total"]), (&json!(0), &json!([]), &json!(1)));
    });
}

/// `phone-messages.test.mjs` 777
#[test]
fn the_phone_lists_leave_out_only_unused_fields_and_the_archived_rows() {
    const OMITTED: [&str; 17] = [
        "sessionReference",
        "appDeepLink",
        "externalId",
        "referenceScope",
        "sourceId",
        "sourceName",
        "retainedUnreadSource",
        "questionPending",
        "retainedUnread",
        "readStatus",
        "nativeUnread",
        "remoteCache",
        "subagentCount",
        "sourceNumber",
        "opensInRune",
        "openChoice",
        "opensInKitty",
    ];
    run(async {
        let mut row = json!({
            "id": "local:1", "title": "Test", "projectName": "Project", "sourceLabel": "Local", "providerLabel": "Claude",
            "provider": "claude-desktop-code", "machineName": "PC", "state": "idle", "pending": true, "pendingSource": "question",
            "alert": "input", "updatedAtMs": 1000, "canMessage": true, "model": "made-up-model", "effort": "max",
            "hidden": { "questionText": "Ready?" },
        });
        for name in OMITTED {
            row[name] = "synthetic".into();
        }
        let mut archived = row.clone();
        archived["id"] = "local:2".into();
        archived["archived"] = true.into();
        let engine = setup("", json!([row, archived])).start().await;
        engine.fakes.turn("message", true);
        for query in ["?", "?text=1"] {
            let local = engine.list(query, &[]).await;
            let active = engine.list(query, PHONE).await;
            let all = engine.list(&format!("{query}&archived=1"), PHONE).await;
            assert!(etag(&local) != etag(&active) && etag(&active) != etag(&all) && etag(&local) != etag(&all));
            let rows = local.json()["threads"].as_array().unwrap().clone();
            assert_eq!(
                (rows.len(), &rows[0]["sessionReference"], &rows[1]["archived"]),
                (2, &json!("synthetic"), &json!(true))
            );
            assert_eq!((&rows[0]["model"], &rows[0]["effort"]), (&json!("made-up-model"), &json!("max")));
            let text = if query == "?" { None } else { Some(&json!("Ready?")).cloned() };
            assert_eq!(rows[0].get("questionText"), text.as_ref());
            let trimmed: Vec<Value> = rows
                .iter()
                .map(|row| {
                    let mut row = row.clone();
                    OMITTED.iter().for_each(|name| drop(row.as_object_mut().unwrap().shift_remove(*name)));
                    row
                })
                .collect();
            assert_eq!(active.json()["threads"], json!([trimmed[0]]));
            assert_eq!(all.json()["threads"], json!(trimmed));
            assert_eq!(engine.list(query, &[]).await, local);
        }
        // Without the switch a phone sends nothing.
        engine.fakes.turn("message", false);
        assert_eq!(engine.rows("", PHONE).await[0]["canMessage"], false);
        assert_eq!(engine.rows("", &[]).await[0]["canMessage"], true);
    });
}

fn questions() -> Value {
    json!([{ "header": "Choice", "question": "Choose one?", "options": [{ "label": "A", "description": "" }], "multiSelect": false }])
}

fn approval() -> Value {
    json!({ "kind": "tool", "title": "Allow?", "display": [{ "label": "Command", "text": "echo synthetic", "mono": true }], "note": true })
}

/// `phone-files.test.mjs` 663: the rows by the rights of the device, and with the message text off.
#[test]
fn the_rights_of_a_device_decide_which_cards_its_rows_have() {
    run(async {
        let next = json!({
            "kind": "next-step", "requestId": "f".repeat(32), "questions": questions(), "ask": "Choose one?", "live": true, "appActions": [],
        });
        let threads = json!([
            { "id": "question", "provider": "claude-desktop-code", "canMessage": true, "hidden": { "cliSessionIds": ["synthetic"] } },
            { "id": "next", "provider": "claude-desktop-code", "hidden": { "nextStep": next } },
        ]);
        let engine = setup("phone questions", threads).start().await;
        for switch in ["answer", "approve", "message"] {
            engine.fakes.turn(switch, true);
        }
        let store = engine.requests();
        let question = store.open("claude", "synthetic", Some(&Lossless::from(questions())), None).unwrap();
        let held = store.open("claude", "synthetic", None, Some(&Lossless::from(approval()))).unwrap();
        let other = engine.list("?text=1", PHONE).await;
        let rows = other.json()["threads"].clone();
        assert_eq!(
            (&rows[0]["question"]["requestId"], &rows[0]["approval"]["requestId"]),
            (&json!(question), &json!(held))
        );
        let card = json!({
            "requestId": "f".repeat(32), "kind": "next-step", "live": true, "questions": questions(), "appActions": [],
        });
        assert_eq!(rows[1]["question"], card);
        let device = (DEVICE_HEADER, services::DEVICE);
        // The rights that are off, and the question, the approval, the free message, and the next-step card of the rows.
        for (denied, wanted) in [
            (json!([]), [true, true, true, true]),
            (json!(["answer"]), [false, true, true, false]),
            (json!(["approve"]), [true, false, true, true]),
            (json!(["message"]), [true, true, false, true]),
            (json!(["answer", "approve", "message"]), [false; 4]),
        ] {
            engine.fakes.turn("denied", denied.clone());
            let list = engine.list("?text=1", &[device]).await;
            let rows = list.json()["threads"].clone();
            let got = [
                rows[0].get("question").is_some(),
                rows[0].get("approval").is_some(),
                rows[0]["canMessage"] == true,
                rows[1].get("question").is_some(),
            ];
            assert_eq!(got, wanted, "{denied}");
            assert_eq!(etag(&list) == etag(&other), denied == json!([]), "{denied}");
            assert_eq!(engine.list("?text=1", &[device, ("if-none-match", etag(&list))]).await.status, 304);
            assert_eq!(engine.list("?text=1", &[PHONE[0], ("if-none-match", etag(&other))]).await.status, 304);
        }
        // Without the text a row has no card for any device.
        let plain = engine.rows("", PHONE).await;
        assert_eq!((plain[0]["canMessage"].clone(), plain[0].get("question")), (json!(true), None));
        assert_eq!(engine.rows("", &[device]).await[0]["canMessage"], false);
        // A next-step card needs the switch, and no real question of its session.
        engine.fakes.turn("answer", false);
        assert_eq!(engine.rows("?text=1", PHONE).await[1].get("question"), None);
    });
}

/// `claude-questions.test.mjs` 215, `phone-approvals.test.mjs` 775, and `question-text.test.mjs` 175
#[test]
fn only_the_list_with_text_has_the_open_requests_and_the_question_text() {
    run(async {
        let threads = json!([
            { "id": "cli:one", "hidden": { "cliSessionIds": ["other", "one"] } },
            { "id": "offer", "hidden": { "questionText": "Start this? Synthetic side task" } },
        ]);
        let engine = setup("machines questions", threads).start().await;
        engine.fakes.turn("answer", true);
        engine.fakes.turn("approve", true);
        let (before, plain) = (engine.list("?text=1", &[]).await, engine.list("", &[]).await);
        // A question that only the app can answer has its text and no card.
        assert_eq!(
            before.json()["threads"][1],
            json!({ "id": "offer", "questionText": "Start this? Synthetic side task" })
        );
        let store = engine.requests();
        for (name, card) in [("question", json!({ "questions": questions() })), ("approval", approval())] {
            let id = match name {
                "question" => {
                    store.open("claude", "one", card.get("questions").cloned().map(Lossless::from).as_ref(), None)
                }
                _ => store.open("claude", "one", None, Some(&Lossless::from(card.clone()))),
            };
            let id = id.unwrap();
            let open = engine.list("?text=1", &[]).await;
            assert_ne!(etag(&open), etag(&before));
            let mut wanted = json!({ "requestId": id });
            wanted.as_object_mut().unwrap().extend(card.as_object().unwrap().clone());
            assert_eq!(open.json()["threads"][0], json!({ "id": "cli:one", name: wanted }));
            assert_eq!(engine.list("?text=1", &[("if-none-match", etag(&open))]).await.status, 304);
            assert_eq!(engine.list("", &[]).await, plain);
            for text in [plain.body.clone(), engine.get("/api/panel").await.body] {
                assert!(
                    !text.contains("Choose one?") && !text.contains("echo synthetic") && !text.contains("side task")
                );
            }
            store.close(&id);
            assert_eq!(engine.list("?text=1", &[]).await, before);
        }
    });
}

/// `asb-palette.test.mjs`
#[test]
fn the_palette_route_needs_the_token_the_origin_and_exactly_a_palette() {
    run(async {
        let folder = short_folder();
        let file = at(&folder, "state/asb/palette.json");
        let engine = setup("", json!([])).start_with(|_, options| options.palette_path.clone_from(&file)).await;
        let path = "/api/palette";
        let good = js::stringify(&gnome());
        for headers in [
            ("x-asb-source-token", ""),
            ("x-asb-source-token", "other-token"),
            ("origin", "http://127.0.0.1:1"),
            ("origin", ""),
            ("sec-fetch-site", "cross-site"),
            ("host", "localhost"),
        ] {
            assert_eq!(engine.post_with(path, &good, &[headers]).await.status, 403, "{headers:?}");
        }
        assert_eq!(engine.get(path).await.status, 405);
        let with = |name: &str, value: Value| {
            let mut palette = gnome();
            palette[name] = value;
            palette
        };
        let color = |name: &str, value: Value| {
            let mut palette = gnome();
            palette["colors"][name] = value;
            palette
        };
        let mut short = gnome();
        short["colors"].as_object_mut().unwrap().shift_remove("warning");
        let mut invalid = vec![
            Value::Null,
            json!([]),
            json!("text"),
            json!({}),
            json!({ "mode": "gnome" }),
            json!({ "colors": gnome()["colors"] }),
            with("extra", json!(true)),
            with("mode", json!("dark")),
            with("colors", json!([])),
            color("extra", json!("#000000")),
            short,
        ];
        let bad =
            [json!("#fff"), json!("#12345g"), json!("123456"), json!("#1234567"), json!("red"), json!(0), Value::Null];
        invalid.extend(bad.map(|value| color("success", value)));
        for body in invalid {
            assert_eq!(engine.post(path, &body).await.error(), (400, "Invalid ASB palette.".to_owned()), "{body}");
        }
        assert_eq!(engine.post_with(path, "{bad json", &[]).await.status, 400);
        assert!(!std::fs::exists(&file).unwrap());
        assert_eq!(engine.list("", &[]).await.json()["palette"], Value::Null);
    });
}

#[test]
fn a_palette_is_saved_in_lower_case_for_its_owner_only_and_a_new_engine_reads_it() {
    run(async {
        let folder = short_folder();
        let file = at(&folder, "state/asb/palette.json");
        let start =
            || setup("", json!([])).start_with(|_, options: &mut ServerOptions| options.palette_path.clone_from(&file));
        let engine = start().await;
        let before = engine.list("", &[]).await;
        let events = engine.events("").await;
        let save = async |palette: &Value| engine.post("/api/palette", palette).await.json()["changed"].clone();
        assert_eq!(save(&gnome()).await, true);
        engine.time(1000).await;
        assert_eq!(events.data(&engine, "dashboard").await[0]["reason"], "asb-palette");
        let saved = || js::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved(), lower());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let after = engine.list("", &[]).await;
        assert_eq!(after.json()["palette"], lower());
        assert_ne!(etag(&after), etag(&before));
        assert_eq!(save(&lower()).await, false);
        let mut custom = lower();
        custom["mode"] = "custom".into();
        custom["colors"]["warning"] = "#78aeed".into();
        assert_eq!(save(&custom).await, true);
        assert_ne!(etag(&engine.list("", &[]).await), etag(&after));
        assert_eq!(start().await.list("", &[]).await.json()["palette"], custom);
        // A file that is no palette gives one warning, and the next palette takes its place.
        for text in ["{bad json".to_owned(), lower().to_string().replace("#ffffff", "white")] {
            std::fs::write(&file, text).unwrap();
            let warnings = Rc::<Cell<usize>>::default();
            let count = warnings.clone();
            let engine = setup("", json!([]))
                .start_with(|_, options| {
                    options.palette_path.clone_from(&file);
                    options.log = Box::new(move |_| count.set(count.get() + 1));
                })
                .await;
            assert_eq!(warnings.get(), 1);
            assert_eq!(engine.list("", &[]).await.json()["palette"], Value::Null);
            assert_eq!(engine.post("/api/palette", &gnome()).await.json(), json!({ "changed": true }));
            assert_eq!(saved(), lower());
        }
    });
}

/// `local-clients-contract.test.mjs` 52, the half of the routes, with the other routes of RTC-010.
#[test]
fn local_clients_read_the_dashboard_activity_reports_inbox_summary_and_panel_without_credentials() {
    run(async {
        let engine = setup("machines messages usage bridge sources rows", json!([{ "id": "one" }])).start().await;
        for path in [
            "/api/dashboard",
            "/api/connector/inbox",
            "/api/activity/usage?period=91d",
            "/api/activity/messages?period=30d&text=0",
            "/api/activity/thread?seat=one",
            "/api/panel",
            "/api/bridge",
            "/api/sources",
        ] {
            let wanted = engine.get(path).await;
            assert_eq!(wanted.status, 200, "{path}");
            for token in ["", "wrong"] {
                let answer = engine.get_with(path, &[("x-asb-source-token", token)]).await;
                assert_eq!(answer, wanted, "{path} {token}");
            }
        }
        assert!(engine.get("/api/connector/inbox").await.json()["accounts"].is_array());
        for (path, body) in [
            ("/api/threads/one/open", "{}"),
            ("/api/threads/one/mark-read", "{}"),
            ("/api/threads/one/pin", "{}"),
            ("/api/threads/one/mute", "{}"),
            ("/api/settings/unread", "{\"persistentUnread\":true}"),
        ] {
            for token in ["", "wrong"] {
                let answer = engine.post_with(path, body, &[("x-asb-source-token", token)]).await;
                assert_eq!(answer.status, 200, "{path} {token}");
            }
        }
    });
}

/// `server.close()` of 1.26.0 closes the listener at the call, and `closeAllConnections()` ends what is there. So no connection that comes at the same
/// moment can hold the end of the engine.
#[test]
fn a_connection_that_comes_at_the_close_does_not_hold_the_end() {
    use std::io::Write as _;
    // The turn in which the socket becomes ready changes with the turns before it.
    for turns in 0..70 {
        run(async {
            let engine = setup("", json!([])).start().await;
            for _ in 0..turns {
                yield_now().await;
            }
            let mut stream = std::net::TcpStream::connect(("127.0.0.1", engine.port)).unwrap();
            stream.write_all(b"GET / HTTP/1.1\r\nhost:").unwrap();
            yield_now().await;
            let start = tokio::time::Instant::now();
            let closed = engine.server.close();
            engine.server.close_all_connections();
            closed.await;
            assert_eq!(start.elapsed(), Duration::ZERO, "after {turns} turns");
        });
    }
}
