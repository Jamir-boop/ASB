//! `test/machine-group.test.mjs` from the orchestrator on. The first tests of that file are in `asb-core`.

use super::*;
use crate::part_group::version::UpdateStatus;

fn two() -> Value {
    group(json!([member("a", "debian"), member("b", "homeLP")]), json!({}))
}

#[test]
fn a_tombstone_for_this_machine_makes_the_engine_leave_at_once_from_a_member_or_at_start() {
    run(async {
        let world = World::with_group(&two());
        let removed = with(&two(), json!({ "removed": [tombstone("a", "b")] }));
        let sent = without(&removed, &["self"]);
        world.client.answers(move |call| {
            Some(if call.path == "/peer/v1/group" { reply(200, sent.clone()) } else { reply(503, Value::Null) })
        });
        let machine = world.started().await;
        let names = |machine: &MachineGroup| -> Vec<String> {
            machine.pollers().iter().map(|poller| poller.state().member.name.clone()).collect()
        };
        assert_eq!((machine.self_name(), names(&machine)), ("debian".into(), vec!["homeLP".into()]));
        world.timers.fire(30_000).await;
        until("the machine leaves", || !world.logs.borrow().is_empty()).await;
        assert_eq!(*world.logs.borrow(), ["ASB: this machine was removed from the machine group."]);
        assert!(!world.has_file());
        assert_eq!((machine.self_name(), machine.own(), names(&machine)), ("pc".into(), None, vec![]));
        assert_eq!(world.timers.delays(), [] as [u64; 0]);
        // A saved group.json that already has the tombstone.
        world.save(&removed);
        let again = world.started().await;
        assert_eq!(world.logs.borrow().len(), 2);
        assert!(!world.has_file());
        assert_eq!(status(&again).await["groupId"], "");
        assert_eq!(refused(again.remove(&id("b")).await), refusal(409, "This machine is not in a group."));
    });
}

#[test]
fn member_ids_gives_the_active_members_to_the_tracker_none_before_the_start_and_an_empty_list_with_no_group() {
    run(async {
        let ids = |machine: &MachineGroup| {
            machine.known_member_ids().map(|ids| {
                let mut ids: Vec<String> = ids.into_iter().collect();
                ids.sort();
                ids
            })
        };
        let members = json!([member("a", "debian"), member("b", "homeLP"), member("c", "workLP")]);
        let world = World::with_group(&group(members, json!({ "removed": [tombstone("c", "a")] })));
        let machine = world.group();
        assert_eq!(ids(&machine), None);
        machine.start().await.unwrap();
        assert_eq!(ids(&machine), Some(vec![id("a"), id("b")]));
        machine.remove(&id("b")).await.unwrap();
        assert_eq!(ids(&machine), Some(vec![id("a")]));
        machine.leave_group().await.unwrap();
        assert_eq!(ids(&machine), Some(vec![]));
        let again = world.group();
        assert_eq!(ids(&again), None);
        again.start().await.unwrap();
        assert_eq!(ids(&again), Some(vec![]));
        again.stop().await;
        assert_eq!(ids(&again), None);
    });
}

#[test]
fn an_invite_after_a_port_or_address_change_saves_them_in_the_entry_of_this_machine_so_a_new_member_polls_the_new_ones()
{
    run(async {
        let world = World::new();
        let machine = world.group_with(|options| options.host_name = "debian".into());
        let values = async || link_values(&machine.invite().await.unwrap().link);
        let join = async |name: &str, letter: &str, address: &str, port: u16| {
            let code = values().await.code;
            let body = json!({ "code": code, "name": name, "addresses": [lan(address)], "port": port });
            machine.join(body.into(), pin(letter)).await.unwrap()
        };
        // The first invite makes the group with the current values.
        assert_eq!(values().await.addresses.to_value(), json!([lan("192.168.1.10")]));
        let first = world.saved_member("a");
        assert_eq!([&first["addresses"], &first["port"]], [&json!([lan("192.168.1.10")]), &json!(4630)]);
        // The same values save nothing.
        world.changes.set(0);
        values().await;
        assert_eq!((world.changes.get(), world.saved_member("a")), (0, first.clone()));
        // A member joins, then this machine changes its port and its addresses.
        assert_eq!(join("homeLP", "b", "192.168.1.30", 4631).await.status, 200);
        let network = json!([lan("192.168.1.20"), { "kind": "zerotier", "address": "10.147.17.5" }]);
        world.gateway.listens(network.clone(), 4700);
        world.changes.set(0);
        let link = values().await;
        assert_eq!((link.addresses.to_value(), link.port, world.changes.get()), (network.clone(), 4700, 1));
        // The saved entry has the new values and keeps its time and author. The entry of the other member does not change.
        let saved = world.saved();
        let entry = |member: &Value| json!([member["name"], member["addresses"], member["port"], member["addedBy"]]);
        let entries: Value = saved["members"].as_array().unwrap().iter().map(entry).collect();
        assert_eq!(
            entries,
            json!([["debian", network, 4700, id("a")], ["homeLP", [lan("192.168.1.30")], 4631, id("a")]])
        );
        assert_eq!(saved["members"][0]["addedAtMs"], first["addedAtMs"]);
        // A machine that joins now gets the new values in the group that this machine sends.
        let joined = join("workLP", "c", "192.168.1.40", 4632).await.body.to_value();
        let inviter = &joined["group"]["members"][0];
        assert_eq!(
            [&inviter["machineId"], &inviter["addresses"], &inviter["port"]],
            [&json!(id("a")), &network, &json!(4700)]
        );
        // A list that the group cannot hold is refused, and the saved entry stays.
        let many = (0..9).map(|index| lan(&format!("192.168.1.{}", 50 + index))).collect();
        world.gateway.listens(many, 4700);
        let wanted = refusal(409, "ASB cannot save these network addresses in the group.");
        assert_eq!(refused(machine.invite().await), wanted);
        assert_eq!(world.saved_member("a")["port"], 4700);
    });
}

fn query(text: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(text.as_bytes()).into_owned().collect()
}

#[test]
fn a_hello_query_saves_the_new_network_of_the_calling_member_in_its_own_entry_only_and_its_running_poller_uses_it() {
    run(async {
        let home_lp = with(&member("b", "homeLP"), json!({ "addedBy": id("c"), "addedAtMs": 15 }));
        let members = json!([member("a", "debian"), home_lp, member("c", "workLP")]);
        let world = World::with_group(&group(members, json!({ "removed": [tombstone("c", "a")] })));
        let zerotier = |address: &str| json!({ "kind": "zerotier", "address": address });
        world.gateway.listens(json!([lan("10.0.0.1"), zerotier("10.147.17.1")]), 4630);
        world.client.answers(|call| {
            let body = json!({ "machineId": id("b"), "addresses": [lan("10.0.0.7")], "port": 4800 });
            Some(if call.path.starts_with("/peer/v1/hello") { reply(200, body) } else { reply(503, Value::Null) })
        });
        let hellos = || -> Vec<String> {
            world.client.paths().into_iter().filter(|path| path.starts_with("/peer/v1/hello")).collect()
        };
        let machine = world.started().await;
        // The hello carries this machine's network in the join-link form.
        let with_network = "/peer/v1/hello?a=lan%3A10.0.0.1%2Czerotier%3A10.147.17.1&p=4630";
        assert_eq!(hellos(), [with_network]);
        let learned = json!([[lan("10.0.0.7")], 4800]);
        assert_eq!(network_of(&machine, "b"), learned);
        // A save that does not change the entry of the member keeps what the poller learned from the hello reply.
        machine
            .phone_paired(PairedPhone { id: "0123456789ab".into(), name: "Phone".into(), token_hash: pin("f") })
            .await;
        assert_eq!(world.saved()["phones"].as_array().unwrap().len(), 1);
        assert_eq!(network_of(&machine, "b"), learned);
        // A peer-only listener still advertises its addresses. No query with no listener or an invalid network.
        let next_hello = async || {
            world.timers.fire(60_000).await;
            hellos().pop().unwrap()
        };
        world.gateway.network.borrow_mut().is_running = false;
        assert_eq!(next_hello().await, with_network);
        world.gateway.listens(json!([]), 4630);
        assert_eq!(next_hello().await, "/peer/v1/hello");
        world.gateway.network.borrow_mut().is_running = true;
        world.gateway.listens((1..=9).map(|index| lan(&format!("10.0.0.{index}"))).collect(), 4630);
        assert_eq!(next_hello().await, "/peer/v1/hello");
        // Invalid values, an unknown, removed, or own certificate, and unchanged values save nothing.
        let before = world.text();
        world.changes.set(0);
        let seen = async |letter: &str, text: &str| machine.seen(pin(letter), query(text)).await;
        for text in [
            "",
            "p=4631",
            "a=lan%3A10.0.0.8",
            "a=lan%3A10.0.0.8&p=80",
            "a=lan%3A10.0.0.8&p=04631",
            "a=lan%3A10.0.0.8&p=4631x",
            "a=lan%3A10.0.0.8&p=70000",
            "a=lan%3A8.8.8.8&p=4631",
            "a=wifi%3A10.0.0.8&p=4631",
            "a=&p=4631",
            "a=10.0.0.8&p=4631",
            "a=lan%3A10.0.0.8%2Czerotier%3A10.0.0.8&p=4631",
            // The values that the entry has.
            "a=lan%3A192.168.1.10&p=4630",
        ] {
            seen("b", text).await;
        }
        for letter in ["a", "c", "d"] {
            seen(letter, "a=lan%3A10.0.0.8&p=4631").await;
        }
        assert_eq!((world.text(), world.changes.get()), (before.clone(), 0));
        // A valid new network saves only the addresses and port of the caller and reaches its poller.
        let saved = world.saved_member("b");
        seen("b", "a=lan%3A10.0.0.8%2Ctailscale%3A100.64.0.8&p=4631").await;
        let network = json!([lan("10.0.0.8"), { "kind": "tailscale", "address": "100.64.0.8" }]);
        assert_eq!(world.saved_member("b"), with(&saved, json!({ "addresses": network, "port": 4631 })));
        let others = |text: &str| {
            let mut members = js::parse(text).unwrap()["members"].take();
            members.as_array_mut().unwrap().retain(|member| member["machineId"] != *id("b"));
            members
        };
        assert_eq!(others(&world.text()), others(&before));
        assert_eq!((world.changes.get(), network_of(&machine, "b")), (1, json!([network, 4631])));
        machine.stop().await;
    });
}

#[test]
fn a_joiner_whose_join_reply_was_lost_joins_again_with_a_new_invite_and_gets_its_saved_name() {
    run(async {
        let (desk, laptop) = (World::of("a", "10.0.0.1"), World::of("b", "10.0.0.2"));
        let inviter = desk.group_with(|options| options.host_name = "desk".into());
        let joiner = laptop.group_with(|options| options.host_name = "laptop".into());
        let (other, loses) = (inviter.clone(), Rc::new(Cell::new(true)));
        laptop.client.answers_later(move |call| {
            let (other, loses) = (other.clone(), loses.clone());
            Box::pin(async move {
                if call.path != "/peer/v1/join" {
                    return Ok(reply(503, Value::Null));
                }
                let Some(PeerBody::Json(body)) = call.body else { panic!("no body") };
                let answer = other.join(body, pin("b")).await.unwrap();
                if loses.take() { Err(down("timeout")) } else { Ok(reply(answer.status, answer.body)) }
            })
        });
        inviter.start().await.unwrap();
        joiner.start().await.unwrap();
        let link = async || inviter.invite().await.unwrap().link;
        let error = joiner.join_group(&link().await, "laptop").await.unwrap_err();
        assert_eq!(error, GroupError::from(HttpError::new(502, "The other machine did not answer.")));
        assert_eq!(status(&joiner).await["groupId"], "");
        let names = async |group: &MachineGroup| of_members(&status(group).await, &["name"]);
        assert_eq!(names(&inviter).await, json!([["desk"], ["laptop"]]));
        // The second join asks for another name; the joiner keeps the name that the inviter saved.
        let group_id = joiner.join_group(&link().await, "other").await.unwrap();
        assert_eq!(status(&inviter).await["groupId"], group_id);
        let own = joiner.own().unwrap();
        assert_eq!((own.machine_id, own.name), (id("b"), "laptop".into()));
        assert_eq!(names(&joiner).await, json!([["desk"], ["laptop"]]));
        assert_eq!(laptop.saved()["self"], json!({ "machineId": id("b"), "name": "laptop" }));
        inviter.stop().await;
        joiner.stop().await;
    });
}

#[test]
fn status_gives_the_asb_version_of_each_member_and_fetch_member_asks_only_an_online_member() {
    run(async {
        let members = json!([member("a", "debian"), member("b", "homeLP"), member("c", "workLP")]);
        let world = World::with_group(&group(members, json!({})));
        let is_up = Rc::new(Cell::new(false));
        let up = is_up.clone();
        world.client.answers(move |call| {
            let is_b = call.fingerprint == pin("b");
            Some(match &*call.path {
                "/peer/v1/bridge" => reply(200, json!({ "api": 1 })),
                "/peer/v1/sessions" if is_b && up.get() => {
                    ClientReply { address: "192.168.1.10".into(), ..reply(200, empty_export("b")) }
                }
                path if path.starts_with("/peer/v1/hello") => {
                    let version = if is_b { "1.11.0" } else { "bad" };
                    reply(200, json!({ "machineId": &call.fingerprint[..16], "asbVersion": version }))
                }
                _ => reply(503, Value::Null),
            })
        });
        let machine =
            world.group_with(|options| options.asb = AsbVersion { version: "1.12.0".into(), ..options.asb.clone() });
        machine.start().await.unwrap();
        settle().await;
        let versions = of_members(&status(&machine).await, &["name", "asbVersion"]);
        assert_eq!(versions, json!([["debian", "1.12.0"], ["homeLP", "1.11.0"], ["workLP", ""]]));
        let fetch = async |letter: &str, timeout_ms: Option<u64>| {
            let change = |call: PeerCall| {
                let timeout = timeout_ms.map_or(call.timeout, Duration::from_millis);
                PeerCall { timeout, ..call }
            };
            machine.fetch_from(&id(letter), "/peer/v1/bridge", change).await
        };
        for letter in ["b", "c", "d"] {
            assert_eq!(fetch(letter, None).await.unwrap_err().message, "offline");
        }
        is_up.set(true);
        while !poller(&machine, "b").state().is_online {
            world.timers.fire(5000).await;
        }
        let state = || format!("{:?}", poller(&machine, "b").state());
        let before = state();
        world.client.calls.take();
        assert_eq!(fetch("b", Some(1234)).await.unwrap(), reply(200, json!({ "api": 1 })));
        fetch("b", None).await.unwrap();
        let calls = world.client.calls.take();
        let first = &calls[0];
        assert_eq!((&*first.path, &*first.last_address, first.port), ("/peer/v1/bridge", "192.168.1.10", 4630));
        assert_eq!((&first.fingerprint, &first.tls.fingerprint, first.method), (&pin("b"), &pin("a"), "GET"));
        assert_eq!(calls.iter().map(|call| call.timeout.as_millis()).collect::<Vec<_>>(), [1234, 4000]);
        assert_eq!(state(), before);
        machine.stop().await;
    });
}

/// The session list of a member with no session.
pub fn empty_export(letter: &str) -> Value {
    json!({ "api": 1, "machineId": id(letter), "name": "other", "generatedAtMs": NOW, "refreshIntervalMs": 5000, "rows": [], "keys": {},
        "incoming": [] })
}

#[test]
fn a_member_that_was_offline_at_an_activity_check_is_asked_again_30_s_later() {
    run(async {
        let world = World::with_group(&two());
        let is_up = Rc::new(Cell::new(false));
        let up = is_up.clone();
        world.client.answers(move |call| {
            let activity =
                json!({ "messages": [], "usage": [], "scan": { "complete": true, "files": 3, "scannedFiles": 3 } });
            Some(match &*call.path {
                "/peer/v1/sessions" if up.get() => reply(200, empty_export("b")),
                path if path.starts_with("/peer/v1/activity") => reply(200, activity),
                _ => reply(503, Value::Null),
            })
        });
        let machine = world.started().await;
        let activity = async |period: Period| -> Vec<(bool, f64)> {
            let members = machine.activity(period).await;
            members.iter().map(|member| (member.is_online, member.usage().scan.unwrap().files)).collect()
        };
        assert_eq!(activity(Period::All).await, [(false, 0.0)]);
        // The offline check ends before any await; the period must not stay blocked after it.
        is_up.set(true);
        world.timers.fire(5000).await;
        world.advance(ACTIVITY_KEEP_MS);
        assert_eq!(activity(Period::All).await, [(true, 3.0)]);
        let asked = || world.client.take("/peer/v1/activity").into_iter().map(|call| call.path).collect::<Vec<_>>();
        assert_eq!(asked(), ["/peer/v1/activity?period=all"]);
        // 91d asks with all and shares its cached reply.
        assert_eq!(activity(Period::Days91).await, [(true, 3.0)]);
        assert_eq!(asked(), [] as [&str; 0]);
        world.advance(ACTIVITY_KEEP_MS);
        activity(Period::Days91).await;
        assert_eq!(asked(), ["/peer/v1/activity?period=all"]);
        machine.stop().await;
    });
}

pub fn asb(version: &str, build: &str, build_at_ms: i64) -> AsbVersion {
    AsbVersion { version: version.into(), build: build.into(), build_at_ms }
}

#[test]
fn group_status_and_hello_carry_asb_builds_with_empty_builds_before_a_member_hello() {
    run(async {
        const NAMES: [&str; 3] = ["asbVersion", "asbBuild", "asbBuildAtMs"];
        let world = World::with_group(&group(json!([member("a", "studio"), member("b", "office")]), json!({})));
        world.gateway.listens(json!([]), 4630);
        let (send, receive) = tokio::sync::oneshot::channel::<ClientReply>();
        let receive = Cell::new(Some(receive));
        world.client.answers_later(move |call| {
            let hello = if call.path.starts_with("/peer/v1/hello") { receive.take() } else { None };
            Box::pin(async {
                match hello {
                    Some(hello) => Ok(hello.await.unwrap()),
                    None => Ok(reply(503, Value::Null)),
                }
            })
        });
        let machine = world.group_with(|options| options.asb = asb("1.15.0", &"a".repeat(40), 2000));
        machine.start().await.unwrap();
        let own = json!(["1.15.0", "a".repeat(40), 2000]);
        let before = status(&machine).await;
        assert_eq!(of_members(&before, &NAMES), json!([own, ["", "", 0]]));
        let fields = |value: &Value| NAMES.iter().map(|name| value[*name].clone()).collect::<Value>();
        assert_eq!(fields(&before["self"]), own);
        assert_eq!(fields(&machine.hello().await.unwrap().to_value()), own);
        let remote =
            json!({ "machineId": id("b"), "asbVersion": "1.15.0", "asbBuild": "b".repeat(40), "asbBuildAtMs": 1000 });
        send.send(reply(200, remote)).unwrap();
        settle().await;
        assert_eq!(of_members(&status(&machine).await, &NAMES), json!([own, ["1.15.0", "b".repeat(40), 1000]]));
        assert!(world.saved_member("b").get("asbBuild").is_none());
        machine.stop().await;
    });
}

#[test]
fn an_ungrouped_machine_reports_its_own_build_without_adding_members() {
    run(async {
        let world = World::new();
        let machine = world.group_with(|options| {
            options.asb = asb("1.15.0", &"a".repeat(40), 2000);
            options.host_name = "studio".into();
        });
        let status = status(&machine).await;
        let update = UpdateStatus::default().to_json().to_value();
        assert_eq!(
            status["self"],
            json!({ "machineId": id("a"), "name": "studio", "asbVersion": "1.15.0", "asbBuild": "a".repeat(40), "asbBuildAtMs": 2000,
                "canUpdate": false, "update": update })
        );
        assert_eq!(update, json!({ "state": "idle", "error": "" }));
        assert_eq!(status["members"], json!([]));
        machine.stop().await;
    });
}

#[test]
fn a_group_update_with_colliding_member_names_keeps_the_valid_saved_group() {
    run(async {
        let local = group(json!([member("a", "desk"), member("b", "tower"), member("c", "laptop")]), json!({}));
        let world = World::with_group(&local);
        let remote = group(json!([member("a", "desk"), member("b", "tower"), member("d", "Laptop")]), json!({}));
        let remote = without(&remote, &["self"]);
        world.client.answers(move |call| {
            Some(if call.path == "/peer/v1/group" { reply(200, remote.clone()) } else { reply(503, Value::Null) })
        });
        let original = world.text();
        let machine = world.started().await;
        world.timers.fire(30_000).await;
        // The next group timer is set only after the merge finishes.
        let polls = || world.timers.delays().into_iter().filter(|ms| *ms == 30_000).count();
        until("the group poll", || polls() == 2).await;
        assert_eq!(world.text(), original);
        assert_eq!(
            *world.logs.borrow(),
            ["ASB did not apply a group update from another machine: the merged group is not valid."]
        );
        let names: Vec<String> = machine.pollers().iter().map(|poller| poller.state().member.name.clone()).collect();
        assert_eq!(names, ["tower", "laptop"]);
        machine.stop().await;
    });
}

/// `test/board-sync.test.mjs`
#[test]
fn board_sync_is_on_by_default_no_settings_file_or_a_file_without_the_key() {
    run(async {
        for (text, is_on) in [("", true), ("{\"schema\":1}", true), ("{\"boardSync\":false}", false)] {
            let world = World::with_group(&two());
            if !text.is_empty() {
                fs::write(group_settings_path(&world.file), text).unwrap();
            }
            assert_eq!(GroupSettings::load(&world.file).board_sync(), is_on);
            let machine = world.started().await;
            assert_eq!(asb_engine::board_sync::SyncGroup::is_board_sync_on(&machine), is_on);
            assert_eq!(status(&machine).await["boardSync"], is_on);
            machine.stop().await;
        }
    });
}

#[test]
fn a_refused_join_tells_why_and_leaves_both_machines_as_they_were() {
    run(async {
        let (desk, laptop) = (World::of("a", "10.0.0.1"), World::of("b", "10.0.0.2"));
        let (inviter, joiner) = (desk.group(), laptop.group());
        inviter.start().await.unwrap();
        joiner.start().await.unwrap();
        let link = inviter.invite().await.unwrap().link;
        for (status_code, body, wanted, text) in [
            (401, json!({}), 409, "The join code is not valid or has expired. Make a new invite on the other machine."),
            (429, json!({}), 409, "The other machine refused too many attempts. Wait one minute."),
            (409, json!({ "error": "The group is full." }), 409, "The group is full."),
            (200, json!({}), 502, "The other machine sent an invalid reply."),
            (500, json!({ "error": "secret" }), 502, "The other machine sent an invalid reply."),
        ] {
            laptop.client.answers(move |_| Some(reply(status_code, body.clone())));
            let error = joiner.join_group(&link, "laptop").await.unwrap_err();
            assert_eq!(error, GroupError::from(HttpError::new(wanted, text)));
            assert!(!laptop.has_file());
        }
        // The same certificate as the inviter, and no group of its own.
        let own = World::of("a", "10.0.0.1").group();
        let error = own.join_group(&link, "desk").await.unwrap_err();
        assert_eq!(error, GroupError::from(HttpError::new(409, "This link is from this machine.")));

        let code = link_values(&link).code;
        let lan = json!([{ "kind": "lan", "address": "10.0.0.2" }]);
        for (change, status_code, text) in [
            (json!({ "name": "bad name!" }), 409, "This machine name is not valid."),
            (json!({ "addresses": [] }), 400, "Invalid join request."),
            (json!({ "port": 0 }), 400, "Invalid join request."),
            (json!({ "code": "wrong" }), 401, "This join code is not valid. Make a new invite."),
        ] {
            let body = with(&json!({ "code": code, "name": "laptop", "addresses": lan, "port": 4630 }), change);
            let answer = inviter.join(body.into(), pin("b")).await.unwrap();
            assert_eq!((answer.status, &answer.body.to_value()["error"]), (status_code, &json!(text)));
            assert_eq!(desk.saved()["members"].as_array().unwrap().len(), 1);
        }
        inviter.stop().await;
        joiner.stop().await;
    });
}
