//! The rows of a group member in the list of the home, over the real merge.

use asb_engine::group::{GroupOptions, MachineGroup};
use asb_engine::sounds::Sound;

use super::world::{Members, route};
use super::*;
use crate::part_group::id;

const LOCAL: &str = "local_11111111-1111-4111-8111-111111111111";
const CLI: &str = "22222222-2222-4222-8222-222222222222";
const CLAUDE: &str = "claude-desktop-code";
/// The names of the message state of a row.
const STATE: [&str; 3] = ["chat", "canMessage", "messageReason"];

/// A row in the list of the member.
fn row(provider: &str, label: &str, surface: &str, external_id: &str) -> Value {
    json!({ "id": format!("{provider}:{external_id}"), "externalId": external_id, "provider": provider, "providerLabel": label,
        "surface": surface, "sourceId": provider, "sourceLabel": label, "title": "Member task", "state": "idle", "updatedAtMs": 1_000,
        "referenceScope": "ab".repeat(16) })
}

fn desktop() -> Value {
    row(CLAUDE, "Claude Desktop Code", "app", LOCAL)
}

fn with(mut row: Value, fields: Value) -> Value {
    row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    row
}

/// The member takes these from a phone.
fn flags(has_chat: bool, has_message: bool) -> Value {
    json!({ "phoneMessages": { "api": 1, "device": true, "chat": has_chat, "message": has_message } })
}

/// These fields of the row; `null` for one that it does not have.
fn fields<const N: usize>(row: &Value, names: [&str; N]) -> Value {
    names.map(|name| row.get(name).cloned().unwrap_or_default()).into_iter().collect()
}

/// The rows of the home for this list of the member `b`.
async fn seen(rows: &[Value], more: Value) -> Vec<Value> {
    let (world, members) = World::with_members(&[("b", "member")], |_, _| {}).await;
    members.list("b", Some((rows, more)));
    members.start(&world.board).await;
    let rows = world.scan().await;
    finish(world, &members).await;
    rows
}

async fn finish(world: World, members: &Members) {
    members.group().stop().await;
    world.stop().await;
}

/// `phone-members.test.mjs` 927
#[test]
fn the_home_keeps_the_chat_and_can_message_of_a_member_cli_row_and_an_old_member_stays_unsupported() {
    run(async {
        let app = with(desktop(), json!({ "chat": true, "canMessage": false }));
        let cli = with(row(CLAUDE, "Claude Code CLI", "cli", CLI), json!({ "chat": true, "canMessage": true }));
        for (more, wanted_app, wanted_cli) in [
            (flags(true, true), json!([true, false, null]), json!([true, true, null])),
            // Without the chat flag no row has a chat, and the message flag keeps `canMessage`.
            (flags(false, true), json!([null, false, null]), json!([null, true, null])),
            (json!({}), json!([null, false, "unsupported"]), json!([null, false, "unsupported"])),
        ] {
            let rows = seen(&[app.clone(), cli.clone()], more.clone()).await;
            let state = |id: &str| fields(rows.iter().find(|row| row["externalId"] == id).unwrap(), STATE);
            assert_eq!([state(LOCAL), state(CLI)], [wanted_app, wanted_cli], "{more}");
        }
    });
}

/// `phone-members.test.mjs` 967
#[test]
fn a_member_agy_row_retains_its_message_capability_and_reason_without_a_chat_flag() {
    run(async {
        let agy = with(row("antigravity", "Antigravity CLI", "cli", CLI), json!({ "canMessage": true }));
        let refused = with(agy.clone(), json!({ "canMessage": false, "messageReason": "not-live" }));
        for (row, has_message, wanted) in [
            (&agy, true, json!([null, true, null, null])),
            (&refused, true, json!([null, false, "not-live", null])),
            (&agy, false, json!([null, false, "unsupported", null])),
        ] {
            let rows = seen(std::slice::from_ref(row), flags(true, has_message)).await;
            assert_eq!(fields(&rows[0], ["chat", "canMessage", "messageReason", "canAttach"]), wanted);
        }
    });
}

/// `phone-members.test.mjs` 996
#[test]
fn a_member_pi_row_with_a_reader_keeps_its_chat_and_message_capability_and_without_one_it_is_unsupported() {
    run(async {
        let pi = with(row("pi", "Pi", "cli", CLI), json!({ "canMessage": true }));
        assert_eq!(
            fields(&seen(std::slice::from_ref(&pi), flags(true, true)).await[0], STATE),
            json!([null, false, "unsupported"])
        );
        let read = with(pi, json!({ "chat": true }));
        assert_eq!(fields(&seen(&[read], flags(true, true)).await[0], STATE), json!([true, true, null]));
    });
}

/// `phone-members.test.mjs` 1023
#[test]
fn a_member_row_keeps_its_can_message_false_and_its_reason_and_the_home_refuses_the_send() {
    run(async {
        let state = async |change: Value| {
            let rows = seen(&[with(desktop(), change)], flags(true, true)).await;
            assert_eq!(rows[0]["id"], format!("m:{}:{CLAUDE}:{LOCAL}", id("b")));
            fields(&rows[0], ["canMessage", "messageReason"])
        };
        for reason in ["unsupported", "not-live", "relay"] {
            assert_eq!(state(json!({ "canMessage": false, "messageReason": reason })).await, json!([false, reason]));
        }
        assert_eq!(state(json!({ "canMessage": false })).await, json!([false, null]));
        assert_eq!(state(json!({ "canMessage": true })).await, json!([true, null]));
        // Another type drops the two fields and keeps the row.
        for bad in [json!("yes"), json!(1), json!(null)] {
            let row = json!({ "canMessage": bad, "messageReason": "not-live" });
            assert_eq!(state(row).await, json!([false, "unsupported"]), "{bad}");
        }
        assert_eq!(state(json!({})).await, json!([false, "unsupported"]));
        // An app with no chat reader on the member.
        let codex = row("codex", "Codex", "app", CLI);
        let codex = with(codex, json!({ "canMessage": false, "messageReason": "not-live" }));
        let rows = seen(&[codex], flags(true, true)).await;
        assert_eq!(fields(&rows[0], ["canMessage", "messageReason"]), json!([false, "unsupported"]));

        let refused = with(desktop(), json!({ "canMessage": false, "messageReason": "not-live" }));
        let (off, members) =
            World::with_members(&[("b", "member")], |_, options| options.message_ready = Rc::new(|| false)).await;
        members.list("b", Some((std::slice::from_ref(&refused), json!({}))));
        members.start(&off.board).await;
        assert_eq!(fields(&off.scan().await[0], ["canMessage", "messageReason"]), json!([null, null]));
        finish(off, &members).await;

        let (world, members) = World::with_members(&[("b", "member")], |_, _| {}).await;
        members.list("b", Some((&[refused], flags(true, true))));
        members.start(&world.board).await;
        let row_id = world.scan().await[0]["id"].as_str().unwrap().to_owned();
        let body = json!({ "messageId": "a".repeat(32), "text": "Hello." });
        let phone = [("x-asb-phone-device-id", "a1b2c3d4e5f6"), ("x-asb-phone-device-name", "Pixel")];
        for headers in [&[][..], &phone] {
            let reply = world.client.send("POST", &route(&row_id, "message"), headers, Some(&body.to_string())).await;
            let text = "This session cannot get messages from the phone.";
            assert_eq!((reply.status, reply.json()), (409, json!({ "error": text })));
        }
        assert!(members.client.calls.borrow().iter().all(|call| call.method == "GET"));
        finish(world, &members).await;
    });
}

/// `codex-chat-wiring.test.mjs` 289
#[test]
fn a_member_codex_row_without_the_member_chat_flag_stays_unsupported_in_the_home_scan() {
    run(async {
        let codex =
            with(row("codex", "Codex", "app", CLI), json!({ "canMessage": false, "messageReason": "not-live" }));
        let rows = seen(&[codex], flags(true, true)).await;
        assert_eq!(fields(&rows[0], STATE), json!([null, false, "unsupported"]));
    });
}

/// `asb-sounds.test.mjs` 784
#[test]
fn a_task_of_a_member_that_ended_before_a_short_outage_plays_no_done_sound_again_when_the_member_is_back() {
    run(async {
        let played = Rc::<RefCell<Vec<Sound>>>::default();
        let sounds = played.clone();
        let (world, members) = World::with_members(&[("b", "engine-b")], |_, options| {
            options.play_sound = Some(Rc::new(move |sound| sounds.borrow_mut().push(sound)));
        })
        .await;
        let list = |state: &str, completion_at_ms: i64| {
            let task = with(
                row("codex", "Codex", "app", CLI),
                json!({ "state": state, "nativeUnread": null, "completionAtMs": completion_at_ms, "updatedAtMs": world.clock.now() }),
            );
            members.list("b", Some((&[task], json!({}))));
        };
        let scan = async || {
            world.clock.add(10_000);
            members.poll().await;
            world.scan().await.remove(0)
        };
        list("working", 0);
        members.start(&world.board).await;
        assert_eq!(world.scan().await[0]["state"], "working");
        list("idle", NOW + 5_000);
        assert_eq!(scan().await["completionAttention"], true);
        assert_eq!(*played.borrow(), [Sound::Done]);
        members.list("b", None);
        for _ in 0..6 {
            scan().await;
        }
        assert_eq!(world.scan().await[0]["state"], "unknown");
        list("idle", NOW + 5_000);
        let back = scan().await;
        assert_eq!(fields(&back, ["state", "completionAttention"]), json!(["idle", true]));
        assert_eq!(*played.borrow(), [Sound::Done]);
        finish(world, &members).await;
    });
}

/// `asb-server.test.mjs` 715
#[test]
fn the_switchboard_panel_lists_this_machine_first_and_sorts_members_by_lowercase_name_and_machine_id() {
    run(async {
        // A group takes no two names that differ only in their case.
        let names = [("e", "Zulu"), ("c", "bravo"), ("b", "Alpha")];
        let (world, members) = World::with_members(&names, |_, _| {}).await;
        world.rows.borrow_mut().push(json!({ "id": "local", "machineId": id("a"), "state": "idle" }));
        members.list("e", Some((&[], json!({}))));
        members.list("c", Some((&[desktop()], json!({}))));
        members.list("b", None);
        members.start(&world.board).await;
        let panel = async || {
            let answer = world.client.get("/api/panel").await;
            assert_eq!(answer.status, 200);
            answer.json()["machines"].clone()
        };
        let machine = |name: &str, is_online: bool, total: u32| json!({ "name": name, "self": name == "desk", "online": is_online, "total": total, "needs": 0, "working": 0 });
        let desk = machine("desk", true, 1);
        let wanted = [desk.clone(), machine("Alpha", false, 0), machine("bravo", true, 1), machine("Zulu", true, 0)];
        assert_eq!(panel().await, json!(wanted));
        finish(world, &members).await;
        // A group that cannot give its state, and no group.
        for is_broken in [true, false] {
            let home = Home::new();
            let group = MachineGroup::new(GroupOptions::new(&home.at("group.json"), AsbVersion::default(), "desk"));
            assert!(group.status().await.is_err());
            let own = json!({ "id": "local", "machineId": id("a"), "state": "idle" });
            let world = World::in_home(home, &[own], |_, options| options.group = is_broken.then_some(group)).await;
            assert_eq!(world.client.get("/api/panel").await.json()["machines"], json!([desk]));
            world.stop().await;
        }
    });
}

/// `pending-tracker.test.mjs` 778
#[test]
fn the_server_gives_the_tracker_the_group_members_so_the_records_of_a_member_that_left_go_at_the_next_scan() {
    run(async {
        let (world, members) = World::with_members(&[("b", "one"), ("c", "two")], |_, _| {}).await;
        world
            .rows
            .borrow_mut()
            .push(json!({ "id": "codex:local", "state": "idle", "nativeUnread": null, "completionAtMs": 0 }));
        members.list("b", Some((&[desktop()], json!({}))));
        members.list("c", Some((&[desktop()], json!({}))));
        members.start(&world.board).await;
        let saved = async || {
            world.scan().await;
            let state = js::parse(&world.home.read(".local/state/asb/pending.json")).unwrap();
            let mut ids: Vec<String> = state["records"].as_object().unwrap().keys().cloned().collect();
            ids.sort_unstable();
            ids
        };
        let of = |letter: &str| format!("m:{}:{CLAUDE}:{LOCAL}", id(letter));
        assert_eq!(saved().await, ["codex:local".to_owned(), of("b"), of("c")]);
        let removed = world.client.post("/api/group/remove", &json!({ "machineId": id("c") })).await;
        assert_eq!(removed.status, 200, "{}", removed.body);
        assert_eq!(saved().await, ["codex:local".to_owned(), of("b")]);
        finish(world, &members).await;
    });
}

/// `phone-files.test.mjs` 1000
#[test]
fn can_attach_requires_a_live_local_row_or_a_member_export_that_supports_files() {
    run(async {
        let (world, members) = World::with_members(&[("b", "member"), ("c", "newer")], |home, _| {
            home.folder("<home>/.claude/sessions", 0o700);
            let live = json!({ "sessionId": CLI, "entrypoint": "claude-desktop", "hostSessionId": LOCAL, "name": "made-up",
                "peerProtocol": 1, "messagingSocketPath": home.at("made-up.sock") });
            home.record(0, "<home>/.claude", &live, NOW);
        })
        .await;
        let dead = "local_33333333-3333-4333-8333-333333333333";
        world.rows.borrow_mut().extend([desktop(), row(CLAUDE, "Claude Desktop Code", "app", dead)]);
        let remote = with(desktop(), json!({ "canMessage": true, "canAttach": true }));
        members.list("b", Some((std::slice::from_ref(&remote), flags(true, true))));
        members.list("c", Some((&[remote], with(flags(true, true), json!({ "phoneFiles": true })))));
        members.start(&world.board).await;
        let rows = world.scan().await;
        let state = |id: String| fields(&super::world::find(&rows, &id), ["canMessage", "canAttach"]);
        assert_eq!(state(format!("{CLAUDE}:{LOCAL}")), json!([true, true]));
        assert_eq!(state(format!("{CLAUDE}:{dead}")), json!([false, null]));
        assert_eq!(state(format!("m:{}:{CLAUDE}:{LOCAL}", id("b"))), json!([true, null]));
        assert_eq!(state(format!("m:{}:{CLAUDE}:{LOCAL}", id("c"))), json!([true, true]));
        finish(world, &members).await;
    });
}
