//! The rows of this machine after a scan of the whole switchboard: if each one can take a message, its reference, its question, and what the routes make
//! of its marks.

use asb_core::codex::signals::parse_rollout_signals;
use asb_core::mcode::live::mcode_bridge_id;
use asb_core::opencode::rows::open_code_bridge_id;
use asb_core::references::parse_reference;
use asb_engine::coverage::{CliCall, CliRun, STATUS_TIMEOUT};
use asb_engine::gateway::ReferenceScopes;
use asb_engine::pending::PendingTracker;
use asb_engine::snapshot::Invalidation;
use base64::Engine as _;
use sha2::{Digest as _, Sha256};

use super::world::{find, route, with_phone};
use super::*;
use crate::part_group::id;
use crate::part_marks::{ID, codex, codex_event, codex_question, iso, jsonl};

const UUID: &str = "11111111-1111-4111-8111-111111111111";
const CLAUDE: &str = "claude-desktop-code";
const DATABASE_ID: &str = "ses_abcdef";

/// These fields of the row; `null` for one that it does not have.
fn fields<const N: usize>(row: &Value, names: [&str; N]) -> Value {
    names.map(|name| row.get(name).cloned().unwrap_or_default()).into_iter().collect()
}

fn with(mut row: Value, fields: Value) -> Value {
    row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    row
}

/// `codex-chat-wiring.test.mjs` 189, `opencode-chat.test.mjs` 226, and `phone-messages.test.mjs` 722, with the other apps of the same rule
#[test]
fn a_row_with_no_live_bridge_record_is_not_live_with_the_relay_off_it_is_relay_and_an_archived_row_is_unsupported() {
    run(async {
        let mcode_id = format!("mvs_{}", "1".repeat(32));
        for (provider, external_id, bridge_id, entrypoint, archived_chat) in [
            ("codex", UUID, UUID.to_owned(), "codex-asb-bridge", json!(null)),
            // As a row of the Claude app, an archived row of these keeps the chat.
            ("opencode", DATABASE_ID, open_code_bridge_id(DATABASE_ID), "opencode-asb-bridge", json!(true)),
            ("mcode", &mcode_id, mcode_bridge_id(&mcode_id), "mcode-asb-bridge", json!(true)),
        ] {
            let thread = json!({ "id": external_id, "externalId": external_id, "provider": provider, "source": provider, "title": "Made up",
                "updatedAtMs": NOW - 1_000, "sourceId": provider, "sourceName": provider, "sourceLabel": provider });
            let thread = match provider {
                "mcode" => with(thread, json!({ "@mcodeHistory": "/made-up/history" })),
                "codex" => {
                    with(thread, json!({ "rolloutPath": "/made-up/rollout.jsonl", "sourceDataDir": "/made-up" }))
                }
                _ => with(thread, json!({ "sourceDataDir": "/made-up" })),
            };
            let world = World::of_threads(Home::new(), std::slice::from_ref(&thread), |_, options| {
                options.message_ready = Rc::new(|| true);
            })
            .await;
            let state = async || fields(&world.scan().await[0], ["canMessage", "messageReason", "chat"]);
            assert_eq!(state().await, json!([false, "not-live", true]), "{provider}");
            world.home.folder("<home>/.claude/sessions", 0o700);
            let record = |id: &str| {
                let record = json!({ "sessionId": id, "entrypoint": entrypoint, "name": "made-up", "peerProtocol": 1,
                    "messagingSocketPath": "/made-up/bridge.sock" });
                world.home.record(0, "<home>/.claude", &record, NOW);
            };
            if bridge_id != external_id {
                record(external_id);
                assert_eq!(state().await, json!([false, "not-live", true]), "{provider}: a record with the raw ID");
            }
            record(&bridge_id);
            assert_eq!(state().await, json!([true, null, true]), "{provider}");
            world.relay.is_running.set(false);
            assert_eq!(state().await, json!([false, "relay", true]), "{provider}");
            world.relay.is_running.set(true);
            world.rows.replace(vec![with(thread, json!({ "archived": true }))]);
            assert_eq!(state().await, json!([false, "unsupported", archived_chat]), "{provider}");
            world.stop().await;
        }
    });
}

/// The registry `~/.claude` has only these records, each with a socket: the entrypoint, and the other fields.
fn register(home: &Home, records: &[(&str, Value)]) {
    for (index, _) in home.holders.iter().enumerate() {
        home.remove(&format!("<home>/.claude/sessions/<pid:{index}>.json"));
    }
    home.folder("<home>/.claude/sessions", 0o700);
    for (index, (entrypoint, fields)) in records.iter().enumerate() {
        let record = json!({ "sessionId": OTHER, "entrypoint": entrypoint, "name": format!("made-up-{index}"), "peerProtocol": 1,
            "messagingSocketPath": format!("/made-up/{index}.sock") });
        home.record(index, "<home>/.claude", &with(record, fields.clone()), NOW);
    }
}

fn claude(id: &str, external_id: &str, more: Value) -> Value {
    with(
        json!({ "id": id, "externalId": external_id, "provider": CLAUDE, "source": CLAUDE, "sourceId": CLAUDE, "sourceName": CLAUDE,
            "surface": "app", "state": "idle", "title": "Made up", "updatedAtMs": NOW - 1_000, "chat": true }),
        more,
    )
}

/// `canMessage`, `messageReason`, and `canAttach` of these rows of a new scan.
async fn message_states<const N: usize>(world: &World, ids: [&str; N]) -> [Value; N] {
    let rows = world.scan().await;
    ids.map(|id| fields(&find(&rows, id), ["canMessage", "messageReason", "canAttach"]))
}

const OTHER: &str = "99999999-9999-4999-8999-999999999999";
const LOCAL: &str = "local_11111111-1111-4111-8111-111111111111";

fn takes_messages() -> Value {
    json!([true, null, true])
}

fn refuses(reason: &str) -> Value {
    json!([false, reason, null])
}

/// `phone-messages.test.mjs` 108
#[test]
fn the_rows_carry_can_message_and_message_reason_only_while_the_message_switch_is_ready() {
    run(async {
        let is_on = Rc::new(Cell::new(false));
        let switch = is_on.clone();
        let world = World::new(&[claude("live", LOCAL, json!({}))], |_, options| {
            options.message_ready = Rc::new(move || switch.get());
        })
        .await;
        let host = |id: &str| ("claude-desktop", json!({ "hostSessionId": id }));
        register(&world.home, &[host(LOCAL)]);
        assert_eq!(message_states(&world, ["live"]).await, [json!([null, null, null])]);
        is_on.set(true);
        assert_eq!(message_states(&world, ["live"]).await, [takes_messages()]);
        world.relay.is_running.set(false);
        assert_eq!(message_states(&world, ["live"]).await, [refuses("relay")]);
        world.relay.is_running.set(true);
        register(&world.home, &[]);
        assert_eq!(message_states(&world, ["live"]).await, [refuses("not-live")]);

        // No type of row that ASB can send to, also with a live receiver.
        let mut no_surface = claude("no-surface", LOCAL, json!({}));
        no_surface.as_object_mut().unwrap().shift_remove("surface");
        world.rows.replace(vec![
            json!({ "id": "codex", "externalId": UUID, "provider": "codex", "surface": "app", "state": "idle", "archived": true }),
            claude("cli", UUID, json!({ "surface": "cli", "chat": false })),
            no_surface,
            claude("m:member", LOCAL, json!({ "remote": true, "machineId": "ffffffffffffffff", "canMessage": null })),
        ]);
        let receiver = |entrypoint| (entrypoint, json!({ "sessionId": UUID }));
        register(&world.home, &[host(LOCAL), receiver("cli"), receiver("codex-asb-bridge")]);
        let ids = ["codex", "cli", "no-surface", "m:member"];
        assert_eq!(message_states(&world, ids).await, [(); 4].map(|()| refuses("unsupported")));
        world.stop().await;
    });
}

/// `phone-messages.test.mjs` 136
#[test]
fn an_agy_row_can_message_while_its_bridge_receiver_is_live() {
    run(async {
        let agy = |id: &str, more: Value| {
            let row =
                json!({ "id": id, "externalId": UUID, "provider": "antigravity", "surface": "cli", "state": "idle" });
            with(row, more)
        };
        let rows = [
            agy("agy", json!({})),
            agy("subagent", json!({ "isSubagent": true })),
            agy("archived", json!({ "archived": true })),
        ];
        let world = World::new(&rows, |_, options| options.message_ready = Rc::new(|| true)).await;
        let states = async |wanted: Value| {
            let ids = ["agy", "subagent", "archived"];
            let wanted = [wanted, refuses("unsupported"), refuses("unsupported")];
            assert_eq!(message_states(&world, ids).await, wanted);
        };
        states(refuses("not-live")).await;
        register(&world.home, &[("agy-asb-bridge", json!({ "sessionId": UUID }))]);
        states(takes_messages()).await;
        world.relay.is_running.set(false);
        states(refuses("relay")).await;
        world.stop().await;
    });
}

/// `phone-messages.test.mjs` 633 and `switchboard.test.mjs` 2699
#[test]
fn a_claude_code_cli_row_can_message_only_from_its_one_live_cli_record() {
    run(async {
        let world = World::new(&[], |_, options| options.message_ready = Rc::new(|| true)).await;
        let cli = |more: Value| claude("cli", UUID, with(json!({ "surface": "cli", "source": "claude-cli" }), more));
        let record = |entrypoint| (entrypoint, json!({ "sessionId": UUID }));
        let live = [record("cli")];
        // The other kind of a CLI row comes from the source of the Claude app.
        for row in [cli(json!({})), cli(json!({ "source": CLAUDE }))] {
            for (records, wanted) in [
                (&live[..], takes_messages()),
                (&[], refuses("not-live")),
                (&[record("sdk-cli")], refuses("not-live")),
                (&[("cli", json!({ "sessionId": UUID, "messagingSocketPath": null }))], refuses("not-live")),
                (&[record("cli"), record("cli")], refuses("not-live")),
            ] {
                world.rows.replace(vec![row.clone()]);
                register(&world.home, records);
                assert_eq!(message_states(&world, ["cli"]).await, [wanted], "{records:?}");
            }
        }
        register(&world.home, &live);
        // Two sources list the session, so no one owns its transcript: the row keeps its chat.
        world.rows.replace(vec![cli(json!({ "hidden": { "sharedCli": true } }))]);
        assert_eq!(message_states(&world, ["cli"]).await, [refuses("unsupported")]);
        assert_eq!(world.scan().await[0]["chat"], true);
        // The rule of the double source hides this one while a record is live.
        register(&world.home, &[]);
        assert_eq!(message_states(&world, ["cli"]).await, [refuses("unsupported")]);
        register(&world.home, &live);
        let other = claude("other", UUID, json!({ "surface": "cli", "sourceId": "other" }));
        world.rows.replace(vec![cli(json!({})), other]);
        assert_eq!(message_states(&world, ["cli"]).await, [refuses("unsupported")]);
        world.rows.replace(vec![cli(json!({}))]);
        world.relay.is_running.set(false);
        assert_eq!(message_states(&world, ["cli"]).await, [refuses("relay")]);
        world.stop().await;
    });
}

/// `phone-messages.test.mjs` 613: each scan gets the rows that the last one gave.
#[test]
fn reused_rows_never_keep_can_message_or_message_reason() {
    run(async {
        let is_on = Rc::new(Cell::new(true));
        let switch = is_on.clone();
        let rows = [claude("live", LOCAL, json!({})), claude("closed", "local_other", json!({}))];
        let world = World::new(&rows, |_, options| options.message_ready = Rc::new(move || switch.get())).await;
        register(&world.home, &[("claude-desktop", json!({ "hostSessionId": LOCAL }))]);
        for (has_switch, has_relay) in [(true, false), (true, true), (false, true), (true, false), (true, true)] {
            is_on.set(has_switch);
            world.relay.is_running.set(has_relay);
            let wanted = match (has_switch, has_relay) {
                (false, _) => [(); 2].map(|()| json!([null, null, null])),
                (true, false) => [refuses("relay"), refuses("not-live")],
                (true, true) => [takes_messages(), refuses("not-live")],
            };
            assert_eq!(message_states(&world, ["live", "closed"]).await, wanted, "{has_switch} {has_relay}");
            let used = world.scan().await;
            world.rows.replace(used);
        }
        world.stop().await;
    });
}

/// A home with one session of the Claude app and this transcript.
fn with_transcript(records: &[Value]) -> Home {
    let home = Home::new();
    let session = json!({ "sessionId": LOCAL, "cliSessionId": UUID, "originCwd": "/work/synthetic", "createdAt": NOW - 120_000,
        "lastActivityAt": NOW, "permissionMode": "plan", "model": "claude-made-up-5" });
    home.put(&format!("<home>/.config/Claude/claude-code-sessions/a/b/{LOCAL}.json"), &session.to_string(), NOW, 0o600);
    let prompt = json!({ "type": "user", "timestamp": iso(NOW - 60_000), "sessionId": UUID, "cwd": "/work/synthetic", "entrypoint": "cli",
        "message": { "role": "user", "content": "Synthetic task" } });
    let records = [&[prompt], records].concat();
    home.put(&format!("<home>/.claude/projects/project-synthetic/{UUID}.jsonl"), &jsonl(&records), NOW, 0o600);
    home.folder("<home>/.claude/sessions", 0o700);
    home
}

fn tool_use(at_ms: i64, id: &str, name: &str, input: Value) -> Value {
    json!({ "type": "assistant", "timestamp": iso(at_ms),
        "message": { "role": "assistant", "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }] } })
}

/// `next-step-answer.test.mjs` 178
#[test]
fn the_row_shows_the_next_step_card_with_its_live_state_only_with_the_switch_and_no_hook_request() {
    const ASK: &str = "Synthetic wrap-up ask: which way?";
    run(async {
        let actions =
            json!([{ "label": "Go on" }, { "label": "Stop here" }, { "label": "Commit", "action": "commit" }]);
        let result = json!({ "type": "user", "timestamp": iso(NOW - 20_000),
            "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "wrap-1", "content": "ok" }] } });
        let input = json!({ "recap": "Synthetic recap", "ask": ASK, "actions": actions });
        let transcript = [tool_use(NOW - 30_000, "wrap-1", "mcp__ccd_turn__wrap_up", input), result];
        let is_on = Rc::new(Cell::new(true));
        let switch = is_on.clone();
        let world = World::of(with_transcript(&transcript), TestClock::new(), Rc::default(), |home, options| {
            with_phone(home, options);
            options.answer_ready = Rc::new(move || switch.get());
        })
        .await;
        let question = async || world.scan_with("&text=1").await[0].get("question").cloned();
        let options = json!([{ "label": "Go on", "description": "" }, { "label": "Stop here", "description": "" }]);
        // The first 32 digits of the SHA-256 of `next-step`, NUL, the session ID, NUL, and `wrap-1`.
        let live = json!({ "requestId": "bc37dda938321e043d58695e69d12da2", "kind": "next-step", "live": true, "appActions": ["Commit"],
            "questions": [{ "question": ASK, "header": "", "options": options, "multiSelect": false, "allowOther": true }] });
        let held = |reason: &str| Some(with(live.clone(), json!({ "live": false, "unavailable": reason })));
        assert_eq!(question().await, held("Open the session on the PC to answer."));
        register(&world.home, &[("claude-desktop", json!({ "sessionId": UUID, "hostSessionId": LOCAL }))]);
        assert_eq!(question().await, Some(live.clone()));
        world.relay.is_running.set(false);
        assert_eq!(question().await, held("Answer on the PC: the ASB message relay is not running."));
        // A closed session that ASB can wake: the answer starts it.
        register(&world.home, &[]);
        super::panics::put_wake_files(&world.home);
        assert_eq!(question().await, held("Answer on the PC: the ASB message relay is not running."));
        world.relay.is_running.set(true);
        assert_eq!(question().await, Some(live.clone()));
        // The switch off: phone gets no card and no text of the ask, while the desktop board still sees it.
        is_on.set(false);
        let phone = world
            .client
            .send("GET", "/api/dashboard?force=1&text=1", &[("x-asb-phone-device-id", "a1b2c3d4e5f6")], None)
            .await;
        assert_eq!(phone.json()["threads"][0].get("question"), None);
        assert!(!phone.body.contains("Synthetic wrap-up ask"));
        assert_eq!(question().await, Some(live));
        is_on.set(true);
        // An open request of the hook: its own card, never a second one.
        let asked = json!([{ "question": "Hook question?", "options": [{ "label": "Yes" }], "multiSelect": false }]);
        let id = world.requests.open("claude", UUID, Some(&asked.clone().into()), None).unwrap();
        assert_eq!(question().await, Some(json!({ "requestId": id, "questions": asked })));
        world.stop().await;
    });
}

/// `question-text.test.mjs` 175
#[test]
fn a_claude_desktop_offer_card_is_a_read_only_question_and_the_answer_route_refuses() {
    run(async {
        let input = json!({ "initiation": "offer", "title": "Synthetic side task" });
        let offer = tool_use(NOW - 30_000, "offer-1", "mcp__ccd_session__start_session", input);
        let world = World::of(with_transcript(&[offer]), TestClock::new(), Rc::default(), with_phone).await;
        let row = world.scan_with("&text=1").await.remove(0);
        assert_eq!(
            fields(&row, ["state", "questionPending", "actionRequired", "questionText"]),
            json!(["waiting", true, false, "Start this in its own session? Synthetic side task"])
        );
        // No card with buttons: the user answers on the PC.
        assert_eq!(fields(&row, ["question", "approval"]), json!([null, null]));
        let answer = json!({ "requestId": "f".repeat(32), "answers": [{ "selected": ["Do it here"] }] });
        let reply = world.post(&route(row["id"].as_str().unwrap(), "answer"), &answer).await;
        assert_eq!(reply, (409, json!({ "error": "This question is closed." })));
        world.stop().await;
    });
}

fn reference_rows() -> Vec<Value> {
    let row = |id: &str, external_id: &str, provider: &str, surface: &str| {
        json!({ "id": id, "externalId": external_id, "provider": provider, "surface": surface, "sourceId": provider, "sourceName": provider,
            "state": "idle" })
    };
    let claude = |id: &str, external_id: &str, more: Value| with(row(id, external_id, CLAUDE, "app"), more);
    let local = format!("local_{UUID}");
    vec![
        row(UUID, UUID, "codex", "cli"),
        claude("claude:local", &local, json!({})),
        claude("claude:cli", UUID, json!({ "surface": "cli" })),
        claude("claude:cse", "cse_Tok", json!({ "remoteCache": true })),
        row("opencode:ses_1", "ses_1", "opencode", "app"),
        with(row("agy", UUID, "antigravity", "cli"), json!({ "sourceName": "antigravity-cli" })),
        claude("claude:bad", "bad id", json!({})),
        claude("gone:x", &local, json!({ "sourceId": "gone" })),
        with(row("other:1", UUID, "other", "app"), json!({ "sourceId": "codex" })),
        with(row("m:x", UUID, "codex", "app"), json!({ "remote": true })),
    ]
}

const REFERENCE_NAMES: [&str; 5] =
    ["reference", "compactReference", "referenceUnavailable", "referenceScope", "sessionReference"];

/// `session-references.test.mjs` 280
#[test]
fn the_server_adds_the_reference_fields_to_local_rows_and_keeps_the_row_ids() {
    run(async {
        let world = World::new(&reference_rows(), |_, _| {}).await;
        let rows = world.scan().await;
        let ids = |rows: &[Value]| rows.iter().map(|row| row["id"].clone()).collect::<Vec<_>>();
        assert_eq!(ids(&rows), ids(&reference_rows()));
        let secret = ReferenceScopes::new(b"made-up secret").unwrap();
        let sources = world.board_sources();
        let scope = |provider: &str| {
            let source = sources.iter().find(|source| source.id() == provider).unwrap();
            secret.tag(provider, &source.units("dataDir"), &source.units("projectsDir"), world.home.path())
        };
        for (row_id, source, app_id, short) in [
            (UUID, "codex", format!("codex:{UUID}"), format!("codex/{UUID}")),
            ("claude:local", CLAUDE, format!("claude-local:local_{UUID}"), format!("{CLAUDE}/local_{UUID}")),
            ("claude:cli", CLAUDE, format!("claude-cli:{UUID}"), format!("{CLAUDE}/{UUID}")),
            ("claude:cse", CLAUDE, "claude-remote:cse_Tok".into(), format!("{CLAUDE}/cse_Tok")),
            ("opencode:ses_1", "opencode", "opencode:ses_1".into(), "opencode/ses_1".into()),
            ("agy", "antigravity", format!("agy:{UUID}"), format!("antigravity-cli/{UUID}")),
        ] {
            let full = format!("asb:1/{}/{source}/{}/{app_id}", id("a"), scope(source));
            let compact = parse_reference(&full).unwrap().compact();
            let wanted = json!([full, compact, null, scope(source), short]);
            assert_eq!(fields(&find(&rows, row_id), REFERENCE_NAMES), wanted, "{row_id}");
        }
        for (row_id, reason, scope_tag) in [
            ("claude:bad", "invalid-app-id", json!(scope(CLAUDE))),
            ("gone:x", "unknown-source", json!(null)),
            ("other:1", "unsupported-type", json!(scope("codex"))),
        ] {
            let row = fields(&find(&rows, row_id), REFERENCE_NAMES);
            assert_eq!([&row[0], &row[1], &row[2], &row[3]], [&json!(null), &json!(null), &json!(reason), &scope_tag]);
        }
        assert_eq!(find(&rows, "claude:bad").get("sessionReference"), None);
        assert_eq!(fields(&find(&rows, "m:x"), REFERENCE_NAMES), json!([null, null, null, null, null]));
        assert!(!json!(rows).to_string().contains(world.home.path()), "no folder in a row");
        let agy = find(&rows, "agy");
        for name in ["reference", "sessionReference"] {
            let body = json!({ "reference": agy[name] });
            let (_, found) = world.post("/api/agent/resolve-session", &body).await;
            assert_eq!([&found["ok"], &found["availability"]], [&json!(true), &json!("found")], "{name}");
            assert_eq!(found["identity"]["reference"], agy["reference"], "{name}");
        }
        // Another label keeps the reference, and another folder changes it.
        let codex = async |change: Value| {
            let (_, list) = (0, world.client.get("/api/sources").await.json());
            let codex = list["sources"].as_array().unwrap().iter().find(|source| source["id"] == "codex").unwrap();
            let mut source = json!({ "id": "codex", "provider": "codex", "label": codex["label"], "dataDir": codex["dataDir"],
                "launcher": "", "enabled": true });
            source.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            let (status, reply) = world.post("/api/sources", &json!({ "source": source })).await;
            assert_eq!(status, 200, "{reply}");
            find(&world.scan().await, UUID)["reference"].clone()
        };
        world.home.folder("<home>/codex-2", 0o755);
        assert_eq!(codex(json!({ "label": "Codex renamed" })).await, find(&rows, UUID)["reference"]);
        assert_ne!(codex(json!({ "dataDir": world.home.at("codex-2") })).await, find(&rows, UUID)["reference"]);
        world.stop().await;

        // No tagger, or no machine ID.
        for has_tagger in [false, true] {
            let plain = World::new(&reference_rows(), |_, options| {
                if has_tagger {
                    options.machine = Rc::new(|| asb_core::activity::messages::Machine {
                        machine_id: String::new(),
                        name: "desk".into(),
                    });
                } else {
                    options.reference_scopes = Rc::new(|| None);
                }
            })
            .await;
            let rows = plain.scan().await;
            for row in rows.iter().filter(|row| row["remote"] != true) {
                assert_eq!(row["referenceUnavailable"], "no-machine-identity", "{row}");
                assert!(row.get("reference").is_none() && row.get("compactReference").is_none(), "{row}");
            }
            assert_eq!(find(&rows, UUID)["sessionReference"], format!("codex/{UUID}"));
            plain.stop().await;
        }
    });
}

/// `session-references.test.mjs` 365: the readers give the mark of a shared session (`part_rows/stores.rs`).
#[test]
fn a_cli_session_that_two_claude_sources_list_has_no_full_reference_and_the_earlier_reasons_come_first() {
    run(async {
        let row = |is_shared: bool| {
            json!({ "id": format!("cli:{UUID}"), "externalId": UUID, "provider": CLAUDE, "surface": "cli", "sourceId": CLAUDE,
                "sourceName": "claude-a", "state": "idle", "chat": true, "hidden": { "sharedCli": is_shared } })
        };
        let machine_id = Rc::new(RefCell::new(id("a")));
        let own = machine_id.clone();
        let world = World::new(&[row(true)], |_, options| {
            options.machine = Rc::new(move || asb_core::activity::messages::Machine {
                machine_id: own.borrow().clone(),
                name: "desk".into(),
            });
        })
        .await;
        let short = format!("claude-a/{UUID}");
        let seen = async || fields(&world.scan().await[0], REFERENCE_NAMES);
        assert_eq!(seen().await, json!([null, null, "ambiguous-source", null, short]));
        let resolve = async || world.post("/api/agent/resolve-session", &json!({ "reference": short })).await.1;
        let found = resolve().await;
        assert_eq!(
            fields(&found, ["ok", "availability", "referenceUnavailable"]),
            json!([true, "found", "ambiguous-source"])
        );
        machine_id.replace(String::new());
        assert_eq!(seen().await, json!([null, null, "no-machine-identity", null, short]));
        machine_id.replace(id("a"));
        world.rows.replace(vec![row(false)]);
        let linked = seen().await;
        let reference = parse_reference(linked[0].as_str().unwrap()).unwrap();
        assert!(reference.to_string().ends_with(&format!("/claude-cli:{UUID}")));
        assert_eq!([&linked[1], &linked[2], &linked[4]], [&json!(reference.compact()), &json!(null), &json!(short)]);
        assert_eq!(resolve().await["identity"]["reference"], linked[0]);
        world.stop().await;
    });
}

/// `question-text.test.mjs` 70
#[test]
fn the_dashboard_sends_question_text_only_with_text_1_only_for_a_pending_question_and_never_elsewhere() {
    const QUESTION: &str = "Synthetic question: which made-up option?";
    run(async {
        let home = Home::new();
        let session = "cccccccc-dddd-4eee-8fff-000000000001";
        let transcript = jsonl(&[
            json!({ "type": "user", "timestamp": iso(NOW - 60_000), "sessionId": session, "cwd": "/work/synthetic", "entrypoint": "cli",
                "message": { "role": "user", "content": "Synthetic task" } }),
            json!({ "type": "assistant", "timestamp": iso(NOW - 30_000), "message": { "role": "assistant", "content": [{ "type": "tool_use",
                "id": "ask-1", "name": "AskUserQuestion", "input": { "questions": [{ "question": QUESTION }] } }] } }),
        ]);
        home.put(&format!("<home>/.claude/projects/synthetic-project/{session}.jsonl"), &transcript, NOW, 0o600);
        let mut readers = None;
        let world = World::of(home, TestClock::new(), Rc::default(), |_, options| {
            readers = Some(options.claude.local.clone());
        })
        .await;
        let use_text = |is_on: bool| {
            assert!(readers.as_ref().unwrap().use_question_text(is_on));
            world.board.server().invalidate_dashboard("phone-text", Invalidation::HARD);
        };
        // All but the time and the counters.
        let list = |answer: &Answer| {
            let mut list = answer.json();
            list.as_object_mut().unwrap().retain(|name, _| !["generatedAtMs", "performance"].contains(&&**name));
            js::stringify(&list)
        };
        let row = |answer: &Answer| {
            let rows = answer.json()["threads"].as_array().unwrap().clone();
            assert_eq!(rows.len(), 1);
            rows[0].clone()
        };
        let get = async |path: &str| world.client.get(path).await;
        let before = get("/api/dashboard").await;
        assert_eq!(row(&before)["questionPending"], true);
        assert!(!before.body.contains("questionText"));
        assert!(!get("/api/dashboard?text=1").await.body.contains("questionText"));

        use_text(true);
        let with_text = get("/api/dashboard?text=1").await;
        assert_eq!(row(&with_text)["questionText"], QUESTION);
        let plain = get("/api/dashboard").await;
        assert!(!plain.body.contains("questionText") && !plain.body.contains(QUESTION));
        // Without `text=1` the reply and its tag are the same as before, and each variant has its own tag.
        assert_eq!((list(&plain), plain.header("etag")), (list(&before), before.header("etag")));
        let hash = base64::prelude::BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(list(&plain)));
        assert_eq!(plain.header("etag"), Some(&*format!("\"{hash}\"")));
        let tag = with_text.header("etag").unwrap();
        assert_ne!(Some(tag), plain.header("etag"));
        for (path, status) in [("/api/dashboard?text=1", 304), ("/api/dashboard", 200)] {
            assert_eq!(world.client.send("GET", path, &[("if-none-match", tag)], None).await.status, status);
        }
        assert!(!get("/api/panel").await.body.contains(QUESTION));
        assert!(!json!(world.exported().await).to_string().contains(QUESTION));

        use_text(false);
        let after = get("/api/dashboard?text=1").await;
        assert!(!after.body.contains("questionText") && !after.body.contains(QUESTION));
        world.stop().await;
    });
}

/// The reply of `asb bridge status --json` with no bridge.
fn bridge_status(home: &Home, live: &[&str]) -> CliRun {
    let status = json!({ "codex": [], "claude": { "home": home.at(".claude") }, "claudeHomes": [],
        "opencode": { "plugin": "missing", "expectedVersion": "1.2.0", "liveReceiverSessions": [] }, "liveReceiverSessions": live,
        "versions": {} });
    CliRun { code: Some(0), stdout: status.to_string(), stderr: String::new() }
}

/// `asb-server.test.mjs` 568 and 596
#[test]
fn the_switchboard_has_bridge_coverage_only_with_a_bridge_runner_and_gives_it_the_rows_and_the_machine() {
    run(async {
        let row = json!({ "id": "r1", "externalId": "r1", "provider": "codex", "sourceId": "codex", "state": "idle" });
        let calls = Rc::<RefCell<Vec<CliCall>>>::default();
        let seen = calls.clone();
        let world = World::new(&[row], |home, options| {
            let status = bridge_status(home, &["r1"]);
            options.run_bridge = Some(Rc::new(move |call| {
                seen.borrow_mut().push(call);
                ready(Ok(status.clone()))
            }));
        })
        .await;
        let reply = world.client.get("/api/bridge").await.json();
        // The home of the default Claude source.
        let args = ["status", "--json", "--claude-home", &world.home.at(".claude")].map(str::to_owned).to_vec();
        let call = CliCall { args, timeout: STATUS_TIMEOUT, env: Vec::new() };
        assert_eq!(*calls.borrow(), [call]);
        assert_eq!(reply["expectedVersion"], "1.2.0");
        let machine = &reply["machines"][0];
        assert_eq!(
            fields(machine, ["machineId", "name", "asbVersion", "state"]),
            json!([id("a"), "desk", "1.26.0", "ok"])
        );
        let codex = machine["apps"].as_array().unwrap().iter().find(|app| app["sourceId"] == "codex").unwrap();
        assert_eq!(fields(codex, ["state", "live"]), json!(["missing", 1]));
        // The report to a member.
        let report = world.board.coverage().unwrap().report().await;
        let body = report.body.to_value();
        assert_eq!(
            (report.status, fields(&body, ["api", "asbVersion", "expectedVersion"])),
            (200, json!([1, "1.26.0", "1.2.0"]))
        );
        let opencode = body["apps"].as_array().unwrap().iter().find(|app| app["sourceId"] == "opencode").unwrap();
        let wanted = json!({ "sourceId": "opencode", "label": "OpenCode", "provider": "opencode", "state": "missing", "version": null,
            "live": 0, "command": "asb bridge install --opencode" });
        assert_eq!(*opencode, wanted);
        world.stop().await;

        let plain = World::new(&[], |_, _| {}).await;
        assert_eq!(plain.client.get("/api/bridge").await.status, 404);
        assert!(plain.board.coverage().is_none());
        plain.stop().await;
    });
}

/// `switchboard.test.mjs` 1301
#[test]
fn successful_opens_acknowledge_question_and_native_attention_without_changing_execution_also_after_a_restart() {
    run(async {
        let records = [codex_question("request_user_input_async", "attention"), codex_event("task_started", 1)];
        assert!(parse_rollout_signals(&jsonl(&records)).unwrap().questions.awaiting_user_input);
        let home = Home::new();
        let data_dir = home.at(".codex");
        let thread = |is_native: bool, final_at_ms: i64| {
            let more = json!({ "sourceId": "codex", "sourceDataDir": data_dir, "nativeUnread": is_native,
                "readStatus": if is_native { "unread" } else { "read" }, "latestAgentFinalAtMs": final_at_ms });
            with(codex(&records), more)
        };
        let opens = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let is_open = opens.clone();
        let world = World::of_threads(home, &[thread(true, 0)], |_, options| {
            options.open_tools.run_opener = Box::new(move |_, _, _| {
                let error = || asb_core::opener::OpenError("Made-up error.".into());
                is_open.load(Ordering::SeqCst).then_some(()).ok_or_else(error)
            });
        })
        .await;
        world.clock.add(2);
        assert_eq!(world.post("/api/settings/unread", &json!({ "persistentUnread": false })).await.0, 200);
        let scan = async || world.scan().await.remove(0);
        let open = async || world.post(&route(ID, "open"), &json!({})).await.0;
        let names = ["state", "questionAttention", "nativeAttention"];
        assert_eq!(fields(&scan().await, names), json!(["working", true, true]));
        assert_eq!(open().await, 500, "no open");
        assert_eq!(scan().await["questionAttention"], true);
        opens.store(true, Ordering::SeqCst);
        assert_eq!(open().await, 200);
        let row = scan().await;
        assert_eq!(fields(&row, names), json!(["working", false, false]));
        let more = fields(&row, ["questionPending", "nativeUnread", "unread", "pending"]);
        assert_eq!(more, json!([true, true, false, false]));
        assert!(!row.to_string().contains("latestUserQuestionAtMs"));
        let restarted = PendingTracker::new(world.home.at(".local/state/asb/pending.json"), world.clock.clock());
        let mut board = super::world::built(&world.rows, &world.clock)().await.unwrap_or_else(|_| panic!("no board"));
        restarted.observe(&mut board, None).await;
        let row = &board.threads[0].fields;
        assert_eq!([&row["questionAttention"], &row["nativeAttention"]], [false, false]);
        world.rows.replace(vec![thread(false, 0)]);
        scan().await;
        world.rows.replace(vec![thread(true, 0)]);
        assert_eq!(scan().await["nativeAttention"], true);
        assert_eq!(open().await, 200);
        world.rows.replace(vec![thread(true, NOW + 3)]);
        world.clock.add(1);
        assert_eq!(scan().await["nativeAttention"], true);
        world.stop().await;
    });
}

/// `switchboard.test.mjs` 1715
#[test]
fn keep_reuses_warm_snapshots_while_discard_rejects_the_reproduced_two_ended_task_cache_gap() {
    run(async {
        let scans = Rc::<Cell<u32>>::default();
        let count = scans.clone();
        let mut records = vec![codex_event("task_started", 0)];
        let world = World::of_threads(Home::new(), &[codex(&records)], |_, options| {
            options.on_scan_done = Box::new(move || count.set(count.get() + 1));
        })
        .await;
        world.clock.add(1_000);
        let post = async |action: &str| world.post(&route(ID, action), &json!({})).await;
        let discard = || {
            let state = js::parse(&world.home.read(".local/state/asb/pending.json")).unwrap();
            state["records"][ID]["discard"].as_i64().unwrap_or_default()
        };
        let list = async || world.client.get("/api/dashboard").await.json()["threads"][0].clone();
        assert_eq!(list().await["state"], "working");
        assert_eq!(scans.get(), 1);
        for _ in 0..3 {
            assert_eq!(post("keep-result").await.0, 200);
        }
        assert_eq!(scans.get(), 1);
        assert_eq!(post("discard-result").await.0, 200);
        assert_eq!((scans.get(), discard()), (2, 1));
        assert_eq!(post("keep-result").await.0, 200);
        assert_eq!((scans.get(), discard()), (2, 0));
        records.extend([
            codex_event("task_complete", 10),
            codex_event("task_started", 20),
            codex_event("task_complete", 30),
        ]);
        world.rows.replace(vec![codex(&records)]);
        assert_eq!(post("keep-result").await.0, 200);
        assert_eq!(scans.get(), 2);
        assert_eq!(post("discard-result").await.0, 400);
        assert_eq!((scans.get(), discard()), (3, 0));
        assert_eq!(fields(&list().await, ["state", "completionAtMs", "unread"]), json!(["idle", NOW + 30, true]));
        assert_eq!(post("keep-result").await.0, 200);
        assert_eq!(scans.get(), 3);
        world.stop().await;
    });
}

/// `switchboard.test.mjs` 1959
#[test]
fn the_mute_route_takes_exactly_one_allowed_duration_and_sets_the_end_with_the_server_clock() {
    run(async {
        let row =
            json!({ "id": ID, "state": "waiting", "questionPending": true, "nativeUnread": null, "completionAtMs": 0 });
        let world = World::new(&[row], |_, _| {}).await;
        let post = async |action: &str, body: &str| {
            let answer = world.client.send("POST", &route(ID, action), &[], Some(body)).await;
            (answer.status, answer.json())
        };
        let saved = || js::parse(&world.home.read(".local/state/asb/pending.json")).unwrap()["records"][ID].clone();
        let attention = ["pending", "questionAttention", "questionPending"];
        assert_eq!(fields(&world.scan().await[0], attention), json!([true, true, true]));
        for duration in [1_800_000, 3_600_000, 28_800_000, 86_400_000] {
            let (status, reply) = post("mute", &json!({ "durationMs": duration }).to_string()).await;
            assert_eq!((status, &reply["changed"], &reply["threadId"]), (200, &json!(true), &json!(ID)));
            let muted = fields(&reply["thread"], ["muted", "mutedUntilMs", "mutedAtMs"]);
            assert_eq!(muted, json!([true, NOW + duration, NOW]));
            assert_eq!(fields(&reply["thread"], attention), json!([false, false, true]));
            assert_eq!(fields(&saved(), ["muted", "mutedUntil", "mutedAt"]), json!([1, NOW + duration, NOW]));
        }
        let untouched = saved();
        let refused = (400, json!({ "error": "Invalid ASB session action." }));
        for body in [
            r#"{"durationMs":1000}"#,
            r#"{"durationMs":"3600000"}"#,
            r#"{"durationMs":3600000.5}"#,
            r#"{"durationMs":3600000,"x":1}"#,
            r#"{"next":true}"#,
        ] {
            assert_eq!(post("mute", body).await, refused, "{body}");
        }
        assert_eq!(post("unmute", r#"{"durationMs":3600000}"#).await, refused);
        assert_eq!(saved(), untouched);
        let (_, unmuted) = post("unmute", "{}").await;
        assert_eq!(fields(&unmuted["thread"], ["muted", "mutedUntilMs", "mutedAtMs"]), json!([false, 0, 0]));
        assert_eq!(fields(&unmuted["thread"], attention), json!([true, true, true]));
        assert_eq!(saved().get("mutedUntil"), None);
        let (_, muted) = post("mute", "{}").await;
        let names = ["muted", "mutedUntilMs", "mutedAtMs", "pending"];
        assert_eq!(fields(&muted["thread"], names), json!([true, 0, NOW, false]));
        assert_eq!(saved().get("mutedUntil"), None);
        world.stop().await;
    });
}

/// `phone-messages.test.mjs` 586: phone switches default to on and can be toggled independently.
#[test]
fn the_settings_route_toggles_phone_switches_independently() {
    run(async {
        let world = World::new(&[], |home, options| {
            let options_of_phone =
                asb_engine::gateway::GatewayOptions::new(9, "1.26.0", "desk", home.env(), home.path());
            options.phone = Some(Rc::new(asb_engine::gateway::Gateway::new(options_of_phone).unwrap()));
        })
        .await;
        let post = async |change: Value| {
            let body = with(json!({ "enabled": false, "bindAddresses": [], "port": 4630 }), change);
            world.post("/api/phone/settings", &body).await
        };
        let initial = world.client.get("/api/phone").await.json();
        assert_eq!(fields(&initial, ["sendText", "answer", "approve", "message"]), json!([true, true, true, true]));
        assert_eq!(post(json!({ "sendText": false, "answer": true })).await.0, 200);
        assert_eq!(post(json!({ "sendText": false, "message": 1 })).await.0, 400);
        assert_eq!(post(json!({ "sendText": false, "message": true })).await.0, 200);
        let status = world.client.get("/api/phone").await.json();
        assert_eq!(fields(&status, ["sendText", "answer", "message"]), json!([false, true, true]));
        world.stop().await;
    });
}

/// Writes these POST requests, each on its own open connection, with no turn of the engine between them. Then it waits for the replies.
async fn post_together(world: &World, paths: &[String]) {
    let port = world.client.port;
    let mut streams = Vec::new();
    for _ in paths {
        streams.push(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
    }
    // The server has them all.
    tokio::time::sleep(Duration::from_millis(50)).await;
    for (stream, path) in streams.iter().zip(paths) {
        let request = format!(
            "POST {path} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\norigin: http://127.0.0.1:{port}\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
        );
        assert_eq!(stream.try_write(request.as_bytes()).unwrap(), request.len());
    }
    for mut stream in streams {
        let mut data = Vec::new();
        stream.read_to_end(&mut data).await.unwrap();
        let answer = Answer::read(&data);
        assert_eq!(answer.status, 200, "{}", answer.body);
    }
}

/// Node.js handles the sockets in the order in which they got their data.
#[test]
fn pins_that_come_together_on_open_connections_have_the_order_of_the_requests() {
    run(async {
        let ids = ["one", "two", "three", "four", "five", "six"];
        let rows = ids.map(|id| json!({ "id": id, "state": "idle", "nativeUnread": false }));
        let world = World::new(&rows, |_, _| {}).await;
        world.scan().await;
        post_together(&world, &ids.map(|id| route(id, "pin"))).await;
        assert_eq!(world.client.get("/api/dashboard").await.json()["pinnedOrder"], json!(ids));
        world.stop().await;
    });
}

#[test]
fn the_last_of_two_actions_that_come_together_counts() {
    run(async {
        let world = World::new(&[json!({ "id": "one", "state": "idle", "nativeUnread": false })], |_, _| {}).await;
        world.scan().await;
        for (actions, is_muted) in [(["mute", "unmute"], false), (["unmute", "mute"], true)] {
            post_together(&world, &actions.map(|action| route("one", action))).await;
            assert_eq!(world.row("one").await["muted"], is_muted, "{actions:?}");
        }
        world.stop().await;
    });
}

/// 1.26.0 compares the missing references of two rows as equal, so such a session is not a second row of itself.
#[test]
fn a_cli_row_with_no_full_reference_can_message_from_its_live_record() {
    const BY_HAND: &str = "made-by-hand";
    run(async {
        let cli = |id: &str, source: &str| {
            claude(id, BY_HAND, json!({ "surface": "cli", "source": "claude-cli", "sourceId": source }))
        };
        let world = World::new(&[cli("cli", CLAUDE)], |_, options| options.message_ready = Rc::new(|| true)).await;
        assert_eq!(message_states(&world, ["cli"]).await, [refuses("not-live")]);
        register(&world.home, &[("cli", json!({ "sessionId": BY_HAND }))]);
        assert_eq!(message_states(&world, ["cli"]).await, [takes_messages()]);
        let row = world.row("cli").await;
        assert_eq!(fields(&row, ["reference", "referenceUnavailable"]), json!([null, "invalid-app-id"]));
        world.rows.replace(vec![cli("cli", CLAUDE), cli("other", "other")]);
        assert_eq!(message_states(&world, ["cli"]).await, [takes_messages()]);
        world.stop().await;
    });
}

/// `phone-messages.test.mjs` 676: the row. The messages have their test in `part_server/messages.rs`.
#[test]
fn a_pi_row_can_message_while_its_bridge_receiver_is_live_and_never_as_an_archived_row() {
    run(async {
        let row = |id: &str, is_archived: bool| {
            json!({ "id": format!("pi:{id}"), "externalId": id, "provider": "pi", "sourceId": "pi", "sourceName": "pi", "surface": "cli",
                "state": "idle", "archived": is_archived })
        };
        let world = World::new(&[row(UUID, false), row(OTHER, true)], |_, options| {
            options.message_ready = Rc::new(|| true);
        })
        .await;
        let ids = [&*format!("pi:{UUID}"), &*format!("pi:{OTHER}")];
        assert_eq!(message_states(&world, ids).await, [refuses("not-live"), refuses("unsupported")]);
        let message = json!({ "messageId": "a".repeat(32), "text": "Made-up text" });
        let refused = (409, json!({ "error": "Open the session on the PC to send a message." }));
        assert_eq!(world.post(&route(ids[0], "message"), &message).await, refused);
        assert!(world.relay.calls.borrow().iter().all(|call| call[0] != "deliver"));
        register(&world.home, &[UUID, OTHER].map(|id| ("pi-asb-bridge", json!({ "sessionId": id }))));
        assert_eq!(message_states(&world, ids).await, [takes_messages(), refuses("unsupported")]);
        world.stop().await;
    });
}

/// `codex-chat-wiring.test.mjs` 331
#[test]
fn a_claude_app_record_and_a_codex_receiver_in_one_claude_home_both_count() {
    run(async {
        let codex = json!({ "id": UUID, "externalId": UUID, "provider": "codex", "sourceId": "codex", "surface": "app", "state": "idle" });
        let world = World::new(&[codex, claude("claude", LOCAL, json!({}))], |_, options| {
            options.message_ready = Rc::new(|| true);
        })
        .await;
        let ids = [UUID, "claude"];
        assert_eq!(message_states(&world, ids).await, [refuses("not-live"), refuses("not-live")]);
        let records =
            [("claude-desktop", json!({ "hostSessionId": LOCAL })), ("codex-asb-bridge", json!({ "sessionId": UUID }))];
        register(&world.home, &records);
        assert_eq!(message_states(&world, ids).await, [takes_messages(), takes_messages()]);
        world.stop().await;
    });
}

/// `switchboard.test.mjs` 2373
#[test]
fn each_scan_asks_for_the_machine_again_and_its_default_is_the_name_of_the_pc_with_no_id() {
    run(async {
        let machine_id = Rc::new(RefCell::new(String::new()));
        let own = machine_id.clone();
        let world = World::of(with_transcript(&[]), TestClock::new(), Rc::default(), |_, options| {
            options.machine = Rc::new(move || asb_core::activity::messages::Machine {
                machine_id: own.borrow().clone(),
                name: "desk".into(),
            });
        })
        .await;
        let names = ["machineId", "machineName"];
        assert_eq!(fields(&world.scan().await[0], names), json!(["", "desk"]));
        machine_id.replace(id("a"));
        assert_eq!(fields(&world.scan().await[0], names), json!([id("a"), "desk"]));
        let home = world.stop().await;

        let board = Switchboard::new(options_in(&home, &TestClock::new(), &Rc::default()));
        let list = Client::of(&board).await.get("/api/dashboard").await.json();
        let pc = asb_core::row::local_machine_name(&asb_engine::gateway::host_name().unwrap());
        assert_eq!(fields(&list["threads"][0], names), json!(["", pc]));
        board.close().await;
    });
}

const VIEW: [&str; 3] = ["drawer", "unread", "pending"];

/// `drawer.test.mjs` 428: the fields. The bodies, the origins, and the unknown rows have their test in `part_server/actions.rs`.
#[test]
fn the_drawer_and_read_actions_give_the_fields_of_the_row_and_the_next_list_has_them() {
    run(async {
        let row = |state: &str, completed_at_ms: i64| json!({ "id": ID, "provider": "codex", "state": state, "nativeUnread": null, "completionAtMs": completed_at_ms });
        let world = World::new(&[row("working", 0)], |_, _| {}).await;
        world.scan().await;
        world.rows.replace(vec![row("idle", NOW)]);
        let listed = async || fields(&world.row(ID).await, VIEW);
        // The reply and the next list say the same.
        let act = async |action: &str| {
            let (status, reply) = world.post(&route(ID, action), &json!({})).await;
            let done = if action == "mark-unread" { "marked" } else { "changed" };
            assert_eq!((status, &reply[done], &reply["threadId"]), (200, &json!(true), &json!(ID)), "{action}");
            assert_eq!(fields(&reply["thread"], VIEW), listed().await, "{action}");
            reply["thread"].clone()
        };
        let (read, unread, drawer) =
            (json!([false, false, false]), json!([false, true, true]), json!([true, false, false]));
        assert_eq!(listed().await, unread);
        let refused = world.post(&route(ID, "drawer-out"), &json!({})).await;
        assert_eq!(refused, (400, json!({ "error": "Cannot update this ASB session." })));
        assert_eq!(listed().await, unread);
        assert_eq!(act("drawer-in").await["completionAttention"], true, "the mark stays");
        for (action, wanted) in [
            ("drawer-in", &drawer),
            ("drawer-out", &unread),
            ("drawer-in", &drawer),
            ("mark-read", &read),
            ("mark-unread", &unread),
            ("drawer-in", &drawer),
            ("mark-unread", &unread),
        ] {
            assert_eq!(fields(&act(action).await, VIEW), *wanted, "{action}");
        }
        world.stop().await;
    });
}

/// `switchboard.test.mjs` 1165: the order and the moves. The methods, the origins, and the bodies have their test in `part_server/actions.rs`.
#[test]
fn pins_move_by_their_full_order_and_a_move_of_or_to_a_row_that_is_no_pin_is_refused() {
    run(async {
        let row = |id: &str| json!({ "id": id, "state": "idle", "nativeUnread": false, "pinned": id == "native-pin" });
        let rows = ["a", "hidden", "b", "read", "native-pin"].map(row);
        let world = World::new(&rows, |_, _| {}).await;
        let act = async |id: &str, action: &str, body: Value| world.post(&route(id, action), &body).await;
        let order = async || world.client.get("/api/dashboard?force=1").await.json()["pinnedOrder"].clone();
        assert!(world.scan().await.iter().all(|row| row["pinned"] == false), "a pin of the app is no pin of ASB");
        for (id, action, body, wanted) in [
            ("a", "pin", json!({}), json!(["a"])),
            ("hidden", "pin", json!({}), json!(["a", "hidden"])),
            ("b", "pin", json!({}), json!(["a", "hidden", "b"])),
            ("a", "move-pin", json!({ "targetId": "b", "placement": "after" }), json!(["hidden", "b", "a"])),
            ("a", "move-pin", json!({ "direction": "up" }), json!(["hidden", "a", "b"])),
            ("hidden", "unpin", json!({}), json!(["a", "b"])),
        ] {
            let (status, reply) = act(id, action, body).await;
            assert_eq!(status, 200, "{id} {action}: {reply}");
            assert_eq!(order().await, wanted, "{id} {action}");
        }
        let saved = || js::parse(&world.home.read(".local/state/asb/pending.json")).unwrap();
        let before = saved();
        for (id, body, status, error) in [
            ("a", json!({ "targetId": "unknown", "placement": "before" }), 404, "Thread not found"),
            ("a", json!({ "targetId": "read", "placement": "before" }), 400, "Cannot update this ASB session."),
            ("read", json!({ "targetId": "a", "placement": "before" }), 400, "Cannot update this ASB session."),
            ("read", json!({ "direction": "up" }), 400, "Cannot update this ASB session."),
            ("native-pin", json!({ "direction": "up" }), 400, "Cannot update this ASB session."),
            ("a", json!({ "direction": "left" }), 400, "Invalid ASB session action."),
        ] {
            assert_eq!(act(id, "move-pin", body.clone()).await, (status, json!({ "error": error })), "{id} {body}");
        }
        assert_eq!((order().await, saved()), (json!(["a", "b"]), before));
        world.stop().await;
    });
}

/// `switchboard.test.mjs` 1893: the states. The other bodies have their test in `part_server/actions.rs`.
#[test]
fn a_discard_takes_an_empty_body_for_a_working_task_and_the_next_one_for_an_idle_task_and_refuses_each_other_state() {
    run(async {
        let row = |state: &str| json!({ "id": ID, "state": state, "nativeUnread": null, "completionAtMs": 0 });
        let remote =
            json!({ "id": "remote", "state": "idle", "remote": true, "nativeUnread": null, "completionAtMs": 0 });
        let scans = Rc::<Cell<u32>>::default();
        let count = scans.clone();
        let world = World::new(&[row("working"), remote.clone()], |_, options| {
            options.on_scan_done = Box::new(move || count.set(count.get() + 1));
        })
        .await;
        let state = |state: &str| drop(world.rows.replace(vec![row(state), remote.clone()]));
        let discard = async |id: &str, body: Value| world.post(&route(id, "discard-result"), &body).await;
        let flags = || {
            let saved = js::parse(&world.home.read(".local/state/asb/pending.json")).unwrap();
            ["discard", "discardNext"].map(|name| saved["records"][ID][name].as_i64().unwrap_or_default())
        };
        let refused = |text: &str| (400, json!({ "error": text }));
        // Only the request for the next task gets its reason.
        const WORKING_ONLY: &str = "Cannot update this ASB session.";
        const NEITHER: &str = "Mark next result read requires a Working or Idle task.";
        let next = || json!({ "next": true });

        let (status, reply) = discard(ID, json!({})).await;
        assert_eq!((status, &reply["thread"]["discardResult"], flags()), (200, &json!(true), [1, 0]));
        assert_eq!(world.post(&route(ID, "keep-result"), &json!({})).await.0, 200);
        // The task ended before the click: a new scan shows it.
        state("idle");
        let before = scans.get();
        assert_eq!(discard(ID, json!({})).await, refused(WORKING_ONLY));
        assert_eq!((scans.get(), flags()), (before + 1, [0, 0]));
        let (status, reply) = discard(ID, next()).await;
        assert_eq!((status, scans.get(), flags()), (200, before + 2, [1, 1]));
        assert_eq!(fields(&reply["thread"], ["discardResult", "state"]), json!([true, "idle"]));
        assert_eq!([&reply["changed"], &reply["threadId"]], [&json!(true), &json!(ID)]);
        let (_, kept) = world.post(&route(ID, "keep-result"), &json!({})).await;
        assert_eq!((&kept["thread"]["discardResult"], flags()), (&json!(false), [0, 0]));
        // The current task of a Working row, not the one after it.
        state("working");
        assert_eq!((discard(ID, next()).await.0, flags()), (200, [1, 0]));
        assert_eq!(world.post(&route(ID, "keep-result"), &json!({})).await.0, 200);
        for other in ["waiting", "unknown"] {
            state(other);
            assert_eq!(discard(ID, next()).await, refused(NEITHER), "{other}");
            assert_eq!(discard(ID, json!({})).await, refused(WORKING_ONLY), "{other}");
            assert_eq!(flags(), [0, 0], "{other}");
        }
        state("idle");
        let text = "Mark read when done does not work on a session on another machine.";
        assert_eq!(discard("remote", next()).await, refused(text));
        world.stop().await;
    });
}

/// `claude-remote-data.test.mjs` 206, its close of the server. The entries are pipes: an open of one waits for the other end.
#[test]
fn a_close_cancels_the_read_of_the_claude_app_cache_of_a_running_scan() {
    use rustix::fs::{CWD, FileType, Mode, OFlags, mknodat, open};
    run(async {
        for is_closed in [false, true] {
            let home = with_transcript(&[]);
            home.folder("<home>/.config/Claude/Cache/Cache_Data", 0o700);
            let pipes = ["0123456789abcdef_0", "1123456789abcdef_0"]
                .map(|name| home.at(&format!(".config/Claude/Cache/Cache_Data/{name}")));
            for pipe in &pipes {
                mknodat(CWD, &**pipe, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
            }
            let world = World::of(home, TestClock::new(), Rc::default(), |_, _| {}).await;
            let client = world.client;
            let scan = tokio::task::spawn_local(async move { client.get("/api/dashboard").await });
            // This open works only while the reader has the pipe open, and the scan cannot end before the second one opens too.
            until("the read", || open(&*pipes[0], OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()).is_ok()).await;
            let closed = is_closed.then(|| world.board.close());
            // Linux opens both ends with no wait.
            let _open = pipes.each_ref().map(|pipe| open(&**pipe, OFlags::RDWR, Mode::empty()).unwrap());
            let list = scan.await.unwrap().json();
            assert_eq!(list["threads"].as_array().unwrap().len(), 1, "the sessions on this PC stay");
            let provider = find(list["providers"].as_array().unwrap(), CLAUDE);
            assert_eq!(provider["status"], if is_closed { "warning" } else { "ready" }, "{provider}");
            if let Some(closed) = closed {
                closed.await;
            }
            world.stop().await;
        }
    });
}

/// `asb-service.test.mjs` 587
#[test]
fn a_service_with_no_client_sees_the_end_of_a_task_at_its_next_scan_and_a_close_ends_the_scans() {
    run(async {
        let row = |state: &str, at_ms: i64| json!({ "id": ID, "state": state, "nativeUnread": null, "completionAtMs": at_ms });
        let scans = Rc::<Cell<u32>>::default();
        let count = scans.clone();
        let world = World::new(&[row("working", 0)], |_, options| {
            options.is_service = true;
            options.on_scan_done = Box::new(move || count.set(count.get() + 1));
        })
        .await;
        let time = async |ms: u64| {
            // The scan before sets its timer after its end.
            tokio::time::sleep(Duration::from_millis(50)).await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_millis(ms)).await;
            tokio::time::resume();
            tokio::time::sleep(Duration::from_millis(50)).await;
            world.clock.add(ms.try_into().unwrap());
        };
        until("the first scan", || scans.get() == 1).await;
        world.rows.replace(vec![row("idle", NOW + 1)]);
        world.clock.add(1);
        time(1_500).await;
        assert_eq!(scans.get(), 1);
        time(500).await;
        until("the scan after 2 s", || scans.get() == 2).await;
        let list = world.client.get("/api/dashboard").await.json();
        assert_eq!(
            fields(&list["threads"][0], ["completionAttention", "pending", "unread"]),
            json!([true, true, true])
        );
        assert_eq!(scans.get(), 2, "the read of the list starts no scan");
        time(4_000).await;
        assert_eq!(scans.get(), 2);
        time(1_000).await;
        until("the scan after 5 s", || scans.get() == 3).await;
        world.board.close().await;
        time(600_000).await;
        assert_eq!(scans.get(), 3);
        world.stop().await;
    });
}
