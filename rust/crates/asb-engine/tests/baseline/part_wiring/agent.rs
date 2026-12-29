//! The routes of `asb agent` and ASB Bridge over the whole switchboard, with the real registry of the receivers (`asb-agent-api.test.mjs`).

use asb_core::references::parse_reference;
use asb_core::sources::{AppSourceRegistry, app_sources_revision};
use asb_engine::sources::SourceRegistry;
use tokio::sync::Notify;

use super::world::find;
use super::*;
use crate::part_group::id;
use crate::part_rows::stores::{self, CODEX_TABLE, OPENCODE_TABLES, open_code_row};

const SESSION: &str = "11111111-1111-4111-8111-111111111111";
const CLI: &str = "77777777-7777-4777-8777-777777777777";
const DESKTOP: &str = "88888888-8888-4888-8888-888888888888";
const CALLER: &str = "55555555-5555-4555-8555-555555555555";
const MESSAGE: &str = "66666666-6666-4666-8666-666666666666";
const CLAUDE: &str = "claude-desktop-code";
const BOUND: &str = "/api/agent/resolve-bound";
const SEND: &str = "/api/agent/send-member";
/// The process of the caller.
const OWN: usize = 4;
const TARGET: usize = 0;

fn codex_row() -> Value {
    json!({ "id": SESSION, "externalId": SESSION, "provider": "codex", "providerLabel": "Codex", "surface": "app", "sourceId": "codex",
        "sourceName": "codex", "state": "idle", "title": "Secret title", "cwd": "/synthetic/private" })
}

fn cli_row() -> Value {
    json!({ "id": format!("cli:{CLI}"), "externalId": CLI, "provider": CLAUDE, "providerLabel": "Claude Code CLI", "surface": "cli",
        "sourceId": CLAUDE, "sourceName": CLAUDE, "state": "idle", "title": "Secret title" })
}

/// Writes the record of the process N in the made-up `~/.claude`.
fn register(home: &Home, holder: usize, session_id: &str, entrypoint: &str, more: Value) {
    home.folder("<home>/.claude/sessions", 0o700);
    let mut record = json!({ "sessionId": session_id, "entrypoint": entrypoint, "name": "Secret name", "cwd": "/synthetic/private",
        "peerProtocol": 1, "messagingSocketPath": format!("/synthetic/s/<pid:{holder}>.sock") });
    record.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    home.record(holder, "<home>/.claude", &record, NOW);
}

/// The receiver record of the ASB Bridge of Codex for this process.
fn codex_receiver(home: &Home, holder: usize) {
    let file = format!("<home>/.codex/plugin-state/asb-bridge/{SESSION}.sqlite");
    home.sql(
        &file,
        &format!(
            "CREATE TABLE receiver (singleton INTEGER PRIMARY KEY CHECK(singleton=1), pid INTEGER NOT NULL, proc_start TEXT NOT NULL);
             INSERT INTO receiver VALUES (1, <pid:{holder}>, '<start:{holder}>');"
        ),
    );
}

fn caller(home: &Home) -> Value {
    json!({ "runtimeSessionId": CALLER, "configDir": home.at(".claude") })
}

fn references(rows: &[Value]) -> Vec<String> {
    rows.iter().map(|row| row["reference"].as_str().unwrap().to_owned()).collect()
}

fn pending(home: &Home) -> String {
    home.read(".local/state/asb/pending.json")
}

/// The reply of the binder for this reference.
async fn bind(world: &World, reference: &str, more: Value) -> Value {
    let mut body =
        json!({ "reference": reference, "caller": caller(&world.home), "msgId": MESSAGE, "remainingMs": 10_000 });
    body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let reply = world.client.post(BOUND, &body).await;
    assert_eq!(reply.status, 200);
    assert!(!reply.body.contains("Secret") && !reply.body.contains("private"), "{}", reply.body);
    reply.json()
}

/// The binding to the process N without its end.
fn binding(home: &Home, holder: usize, session_id: &str) -> Value {
    let folder = fs::canonicalize(home.at(".claude/sessions")).unwrap();
    let binding = json!({ "registryHome": folder, "runtimeSessionId": session_id, "pid": home.holders[holder].child.id(),
        "procStart": home.holders[holder].start, "messagingSocketPath": home.real(&format!("/synthetic/s/<pid:{holder}>.sock")),
        "msgId": MESSAGE, "expiresAtMs": 0 });
    js::parse(&binding.to_string()).unwrap()
}

fn without_end(reply: &Value) -> Value {
    let mut binding = reply["binding"].clone();
    let end = binding["expiresAtMs"].as_i64().unwrap_or_else(|| panic!("{reply}"));
    assert!(end - NOW <= 10_000, "{end}");
    binding["expiresAtMs"] = 0.into();
    binding
}

/// The sources of the made-up home, also for a change behind the back of the board.
fn registry_of(home: &Home) -> Arc<AppSourceRegistry> {
    let options = asb_core::sources::RegistryOptions::new(home.path(), &home.env(), Platform::Linux);
    Arc::new(AppSourceRegistry::new(&options).unwrap())
}

/// Gives the first source another label.
fn rename(registry: &AppSourceRegistry, label: &str) {
    let mut source = registry.read()[0].to_json().to_value();
    source.as_object_mut().unwrap().shift_remove("builtin");
    source["label"] = label.into();
    registry.update(&source.into(), None).unwrap();
}

/// 51
#[test]
fn agent_status_returns_saved_and_cached_revisions_separately_with_runtime_metadata_and_no_token() {
    run(async {
        let home = Home::new();
        let (registry, loads) = (registry_of(&home), Rc::<Cell<u32>>::default());
        let (sources, scans) = (registry.clone(), loads.clone());
        let world = World::of(home, TestClock::new(), Rc::default(), |_, options| {
            options.registry = SourceRegistry::new(sources);
            options.on_scan_done = Box::new(move || scans.set(scans.get() + 1));
        })
        .await;
        let status = async || world.client.get("/api/agent/status").await;
        let initial = status().await;
        assert_eq!((initial.status, initial.header("cache-control")), (200, Some("no-store")));
        let saved = app_sources_revision(&registry.read());
        let wanted = json!({ "apiVersion": 1, "pid": std::process::id(), "mode": "desktop", "appVersion": "1.26.0",
            "rootDir": world.home.at("asb"), "sourcesPath": registry.config_path(), "sourcesRevision": saved, "backendRevision": null,
            "ui": { "clients": [] } });
        assert_eq!(initial.json(), wanted);
        assert!(!initial.body.contains(TOKEN));
        assert_eq!(loads.get(), 0);
        let board = world.client.get("/api/dashboard").await.json();
        assert_eq!(board["sourcesRevision"], saved);
        rename(&registry, "Changed profile");
        let changed = status().await.json();
        assert_ne!(changed["sourcesRevision"], saved);
        assert_eq!(changed["backendRevision"], saved);
        assert_eq!(loads.get(), 1);
        let fresh = world.client.get("/api/dashboard?force=1").await.json();
        assert_eq!(loads.get(), 2);
        assert_eq!(fresh["sourcesRevision"], changed["sourcesRevision"]);
        let labels: Vec<_> = fresh["providers"].as_array().unwrap().iter().map(|entry| &entry["label"]).collect();
        assert!(labels.contains(&&json!("Changed profile")), "{labels:?}");
        assert_eq!(status().await.json()["backendRevision"], fresh["sourcesRevision"]);
        world.stop().await;
    });
}

/// 81
#[test]
fn a_dashboard_revision_describes_the_source_settings_received_by_its_scan() {
    run(async {
        let home = Home::new();
        let row = stores::codex_row(SESSION, "", "Made up", "cli", NOW - 1_000);
        home.sql("<home>/.codex/state_5.sqlite", &format!("{CODEX_TABLE}{row}"));
        // Each scan of an OpenCode session asks for the app of its links: there the test holds it.
        let session = open_code_row("ses_made_up", json!({}));
        home.sql("<home>/.local/share/opencode/opencode.db", &format!("{OPENCODE_TABLES}{session}"));
        let (registry, started) = (registry_of(&home), Arc::<Notify>::default());
        let (open_gate, gate) = std::sync::mpsc::channel::<()>();
        let (sources, on_start, gate) = (registry.clone(), started.clone(), std::sync::Mutex::new(gate));
        let world = World::of(home, TestClock::new(), Rc::default(), move |_, options| {
            options.registry = SourceRegistry::new(sources);
            options.load_tools.find_rune = Arc::new(move || {
                on_start.notify_one();
                gate.lock().unwrap().recv().ok()?;
                None
            });
        })
        .await;
        let before = app_sources_revision(&registry.read());
        let old_label = registry.read()[0].label().to_owned();
        let client = world.client;
        let pending = tokio::task::spawn_local(async move { client.get("/api/dashboard").await.json() });
        started.notified().await;
        rename(&registry, "New profile");
        open_gate.send(()).unwrap();
        let board = pending.await.unwrap();
        assert_eq!(find(board["threads"].as_array().unwrap(), SESSION)["sourceLabel"], old_label);
        assert_eq!(board["sourcesRevision"], before);
        assert_ne!(app_sources_revision(&registry.read()), before);
        world.stop().await;
    });
}

/// 382
#[test]
fn the_engine_resolves_a_full_reference_from_its_cached_rows_and_writes_no_state() {
    run(async {
        let loads = Rc::<Cell<u32>>::default();
        let scans = loads.clone();
        let world = World::new(&[codex_row()], |_, options| {
            options.on_scan_done = Box::new(move || scans.set(scans.get() + 1))
        })
        .await;
        let resolve = async |body: Value| world.client.post("/api/agent/resolve-session", &body).await;
        let board = world.client.get("/api/dashboard").await.json();
        let reference = board["threads"][0]["reference"].as_str().unwrap();
        let tag = board["threads"][0]["referenceScope"].as_str().unwrap();
        assert_eq!(reference, format!("asb:1/{}/codex/{tag}/codex:{SESSION}", id("a")));
        let before = pending(&world.home);
        let reply = resolve(json!({ "reference": reference })).await;
        assert_eq!(reply.status, 200);
        let wanted = json!({ "apiVersion": 1, "ok": true, "form": "full",
            "identity": { "reference": reference, "machineId": id("a"), "sourceId": "codex", "scopeTag": tag, "type": "codex", "appId": SESSION },
            "display": { "machineName": "desk", "sourceName": "codex", "providerLabel": "Codex" }, "location": "local", "availability": "found" });
        assert_eq!(reply.json(), wanted);
        assert!(!reply.body.contains("Secret title") && !reply.body.contains("/synthetic/"));
        let short = resolve(json!({ "reference": format!("codex/{SESSION}"), "sourceId": "codex" })).await.json();
        let found = [&short["form"], &short["availability"], &short["identity"]["reference"]];
        assert_eq!(found, [&json!("short"), &json!("found"), &json!(reference)]);
        let failed = resolve(json!({ "reference": reference, "sourceId": "opencode" })).await;
        let (status, failed) = (failed.status, failed.json());
        assert_eq!((status, &failed["ok"], &failed["code"]), (200, &json!(false), &json!("scope-mismatch")));
        assert_eq!(loads.get(), 1, "the resolver uses the cached dashboard");
        assert_eq!(pending(&world.home), before);
        world.stop().await;
    });
}

/// 465
#[test]
fn the_engine_binds_a_live_local_codex_or_cli_target_from_a_private_registry_and_writes_no_state() {
    run(async {
        let home = Home::new();
        register(&home, OWN, CALLER, "codex-asb-bridge", json!({}));
        register(&home, 0, SESSION, "codex-asb-bridge", json!({}));
        register(&home, 1, CLI, "cli", json!({}));
        codex_receiver(&home, 0);
        let world = World::in_home(home, &[codex_row(), cli_row()], |_, _| {}).await;
        let references = references(&world.scan().await);
        let before = pending(&world.home);
        for (holder, session_id) in [(0, SESSION), (1, CLI)] {
            let reply = bind(&world, &references[holder], json!({})).await;
            assert_eq!(reply["pid"], std::process::id());
            assert_eq!(without_end(&reply), binding(&world.home, holder, session_id));
        }
        world.home.folder("<home>/.claude/sessions", 0o755);
        assert_eq!(bind(&world, &references[1], json!({})).await["code"], "caller-unregistered");
        world.home.folder("<home>/.claude/sessions", 0o700);
        register(&world.home, 1, CLI, "cli", json!({ "peerProtocol": null }));
        assert_eq!(bind(&world, &references[1], json!({})).await["code"], "not-live");
        assert_eq!(pending(&world.home), before);
        world.stop().await;
    });
}

/// 525
#[test]
fn on_windows_the_engine_binds_a_live_local_cli_target_only_for_a_bridge_that_proves_the_pipe() {
    run(async {
        let home = Home::new();
        let pipe = |holder: usize| format!(r"\\.\pipe\LOCAL\cc-msg-{:032}", home.holders[holder].child.id());
        let start = |holder: usize| format!("13300000000{}", home.holders[holder].child.id());
        let more = |holder: usize| json!({ "messagingSocketPath": pipe(holder), "procStart": start(holder) });
        register(&home, OWN, CALLER, "codex-asb-bridge", more(OWN));
        register(&home, TARGET, CLI, "cli", more(TARGET));
        let mut wanted = binding(&home, TARGET, CLI);
        wanted["procStart"] = start(TARGET).into();
        wanted["messagingSocketPath"] = pipe(TARGET).into();
        let mut other = more(TARGET);
        other["messagingSocketPath"] = "/synthetic/s/1.sock".into();
        let world = World::in_home(home, &[cli_row()], |_, options| options.platform = Platform::Windows).await;
        let reference = &references(&world.scan().await)[0];
        let proof = || json!({ "pipeProof": true });
        assert_eq!(without_end(&bind(&world, reference, proof()).await), wanted);
        assert_eq!(bind(&world, reference, json!({})).await["code"], "bridge-upgrade-required");
        register(&world.home, TARGET, CLI, "cli", other);
        assert_eq!(bind(&world, reference, proof()).await["code"], "not-live");
        world.stop().await;
    });
}

/// 559
#[test]
fn the_engine_accepts_an_opencode_bridge_caller() {
    run(async {
        let home = Home::new();
        register(&home, OWN, CALLER, "opencode-asb-bridge", json!({}));
        register(&home, TARGET, CLI, "cli", json!({}));
        let world = World::in_home(home, &[cli_row()], |_, _| {}).await;
        let bound = bind(&world, &references(&world.scan().await)[0], json!({})).await;
        assert_eq!((&bound["ok"], &bound["binding"]["runtimeSessionId"]), (&json!(true), &json!(CLI)));
        world.stop().await;
    });
}

/// 634
#[test]
fn the_engine_lists_the_references_of_the_live_codex_and_cli_sessions_in_a_private_registry_and_writes_no_state() {
    run(async {
        let home = Home::new();
        register(&home, OWN, CALLER, "codex-asb-bridge", json!({}));
        register(&home, 0, SESSION, "codex-asb-bridge", json!({}));
        register(&home, 1, CLI, "cli", json!({}));
        register(&home, 2, DESKTOP, "claude-desktop", json!({}));
        codex_receiver(&home, 0);
        let world = World::in_home(home, &[codex_row(), cli_row()], |_, _| {}).await;
        let references = references(&world.scan().await);
        let before = pending(&world.home);
        let list = async |is_compact: bool| {
            let mut body = json!({ "caller": caller(&world.home) });
            if is_compact {
                body["compact"] = true.into();
            }
            let reply = world.client.post("/api/agent/list-references", &body).await;
            assert_eq!(reply.status, 200);
            let hidden = ["Secret", "private", "synthetic", "procStart", "messagingSocketPath", "binding", "returnTo"];
            assert!(!hidden.iter().any(|word| reply.body.contains(word)), "{}", reply.body);
            let mut reply = reply.json();
            if let Some(local) = reply["local"].as_array_mut() {
                local.sort_by_key(|entry| entry["sessionId"].as_str().unwrap().to_owned());
            }
            reply
        };
        let mut wanted = json!({ "apiVersion": 1, "ok": true, "pid": std::process::id(), "local": [
            { "sessionId": SESSION, "reference": references[0] },
            { "sessionId": CLI, "reference": references[1] },
            { "sessionId": DESKTOP, "referenceUnavailable": "unsupported-type" },
        ], "remote": [] });
        assert_eq!(list(false).await, wanted);
        for (index, reference) in references.iter().enumerate() {
            wanted["local"][index]["compactReference"] = parse_reference(reference).unwrap().compact().into();
        }
        assert_eq!(list(true).await, wanted);
        world.home.folder("<home>/.claude/sessions", 0o755);
        assert_eq!(list(false).await["code"], "caller-unregistered");
        assert_eq!(pending(&world.home), before);
        world.stop().await;
    });
}

/// A send to this reference.
fn send_body(home: &Home, reference: &str) -> Value {
    json!({ "reference": reference, "caller": caller(home), "mode": "prompting",
        "message": { "msgId": MESSAGE, "text": "hello", "hopChain": [] }, "remainingMs": 10_000 })
}

/// A session of the machine with this letter.
fn reference_at(letter: &str) -> String {
    format!("asb:1/{}/codex/{}/codex:{SESSION}", id(letter), "ab".repeat(16))
}

/// 739
#[test]
fn the_engine_answers_a_member_send_without_a_group_as_not_sent_never_404() {
    run(async {
        let world = World::new(&[codex_row()], |_, options| options.relay = None).await;
        let reply = world.client.post(SEND, &send_body(&world.home, &reference_at("b"))).await;
        assert_eq!((reply.status, reply.header("cache-control")), (200, Some("no-store")));
        let wanted = json!({ "apiVersion": 1, "pid": std::process::id(), "msgId": MESSAGE, "outcome": "not-sent", "code": "unknown-machine",
            "message": "The machine in this reference is not this machine or a member of its machine group." });
        assert_eq!(reply.json(), wanted);
        let own = references(&world.scan().await).remove(0);
        let local = world.client.post(SEND, &send_body(&world.home, &own)).await;
        assert_eq!(local.json()["code"], "local-target");
        world.stop().await;
    });
}

/// 751
#[test]
fn a_member_send_gives_send_exact_the_receiver_record_of_the_caller_as_return_to_and_the_reply_does_not_contain_it() {
    run(async {
        let (world, members) = World::with_members(&[("b", "synthetic-member")], |home, _| {
            register(home, OWN, CALLER, "codex-asb-bridge", json!({}));
        })
        .await;
        let mut row = codex_row();
        row["referenceScope"] = "ab".repeat(16).into();
        row["sourceLabel"] = "Codex".into();
        row["updatedAtMs"] = NOW.into();
        members.list("b", Some((&[row], json!({}))));
        members.start(&world.board).await;
        let full = reference_at("b");
        let compact = parse_reference(&full).unwrap().compact();
        let submitted = json!({ "apiVersion": 1, "pid": std::process::id(), "msgId": MESSAGE, "outcome": "submitted" });
        for reference in [&full, &compact] {
            let reply = world.client.post(SEND, &send_body(&world.home, reference)).await;
            assert_eq!((reply.status, reply.json()), (200, submitted.clone()));
            let calls = world.relay.calls.take();
            assert_eq!(calls.len(), 1);
            let call = &calls[0][1];
            // A compact reference is the full identity for the wire, and stays the one of the receipt.
            assert_eq!(call["identity"]["reference"], *full);
            assert_eq!(call["receiptReference"], **reference);
            let Holder { child, start } = &world.home.holders[OWN];
            let socket = format!("/synthetic/s/{}.sock", child.id());
            let receiver = json!({ "runtimeSessionId": CALLER, "pid": child.id(), "procStart": start, "messagingSocketPath": socket,
                "configDir": world.home.at(".claude") });
            assert_eq!(call["returnTo"], receiver);
            for text in [&*socket, start, "Secret", "private", "configDir", world.home.path()] {
                assert!(!reply.body.contains(text), "{text}");
            }
        }
        members.group().stop().await;
        world.stop().await;
    });
}
