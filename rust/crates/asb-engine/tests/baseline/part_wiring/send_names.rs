//! The name that a native SendMessage of the caller takes for a session (`switchboard.test.mjs` 2412): the one live record of the session in the registry
//! of the caller, and a name that no other record has.

use asb_core::mcode::live::mcode_bridge_id;
use asb_core::opencode::rows::open_code_bridge_id;

use super::*;

const CLAUDE: &str = "claude-desktop-code";
const ID: &str = "11111111-1111-4111-8111-111111111111";
const PRIOR: &str = "22222222-2222-4222-8222-222222222222";

fn thread(provider: &str, surface: &str, external_id: &str) -> Value {
    json!({ "id": format!("{provider}:{external_id}"), "externalId": external_id, "provider": provider, "source": provider,
        "sourceId": provider, "sourceLabel": provider, "surface": surface, "title": "Made up", "updatedAtMs": NOW - 1_000,
        "cliSessionId": ID, "priorCliSessionIds": [PRIOR] })
}

/// The registry of the caller has only these records: the entrypoint, the session, and the name.
fn register(home: &Home, records: &[(&str, &str, &str)]) {
    for (index, _) in home.holders.iter().enumerate() {
        home.remove(&format!("<home>/caller/sessions/<pid:{index}>.json"));
    }
    home.folder("<home>/caller/sessions", 0o700);
    for (index, (entrypoint, session_id, name)) in records.iter().enumerate() {
        let record = json!({ "entrypoint": entrypoint, "sessionId": session_id, "name": name });
        home.record(index, "<home>/caller", &record, NOW);
    }
}

/// The `sendName` of this reference for the caller with this folder.
async fn name_of(world: &World, reference: &str, folder: Option<&str>) -> Option<String> {
    let mut body = json!({ "reference": reference });
    if let Some(folder) = folder {
        body["configDir"] = world.home.at(folder).into();
    }
    let (status, reply) = world.post("/api/agent/resolve-session", &body).await;
    assert_eq!(status, 200, "{reply}");
    reply.get("sendName").map(|name| name.as_str().unwrap().to_owned())
}

/// The full reference of the first row of a new scan, and the short one.
async fn references(world: &World) -> [String; 2] {
    let row = world.scan().await.remove(0);
    ["reference", "sessionReference"].map(|name| row[name].as_str().unwrap_or_else(|| panic!("{row}")).to_owned())
}

/// The subtests of 2474
#[test]
fn send_name_t2_engine_selects_one_live_unique_local_registry_name() {
    run(async {
        let world = World::of_threads(Home::new(), &[], |_, _| {}).await;
        let (local, open_code, mcode) =
            (format!("local_{ID}"), "ses_asbTestOpenCode01", format!("mvs_{}", "c".repeat(32)));
        for (provider, surface, external_id, session_id, entrypoint, name) in [
            ("codex", "app", ID, ID.to_owned(), "cli", "sample"),
            (CLAUDE, "app", &local, ID.to_owned(), "cli", "sample"),
            (CLAUDE, "app", &local, PRIOR.to_owned(), "cli", "sample"),
            (CLAUDE, "cli", ID, ID.to_owned(), "cli", "sample"),
            ("opencode", "app", open_code, open_code_bridge_id(open_code), "cli", "sample"),
            ("antigravity", "cli", ID, ID.to_owned(), "agy-asb-bridge", "agy-asb-af"),
            ("mcode", "cli", &mcode, mcode_bridge_id(&mcode), "mcode-asb-bridge", "mcode-asb-ac"),
        ] {
            world.rows.replace(vec![thread(provider, surface, external_id)]);
            register(&world.home, &[(entrypoint, &session_id, name)]);
            for reference in references(&world).await {
                let found = name_of(&world, &reference, Some("caller")).await;
                assert_eq!(found.as_deref(), Some(name), "{provider} {session_id} {reference}");
            }
        }
        world.stop().await;
    });
}

/// The subtest of 2495
#[test]
fn no_send_name_for_unsafe_or_ambiguous_registry_matches() {
    run(async {
        let world = World::of_threads(Home::new(), &[thread("codex", "app", ID)], |_, _| {}).await;
        let [reference, _] = references(&world).await;
        for records in [
            &[("cli", ID, "user")][..],
            &[("cli", ID, "user-2")],
            &[("cli", ID, "Phone")],
            // A relay record is only for a session of another machine.
            &[("asb-relay", ID, "sample")],
            &[("cli", PRIOR, "sample")],
            &[("cli", ID, "")],
            // Two records of the session, and one name in two records.
            &[("cli", ID, "sample"), ("cli", ID, "second")],
            &[("cli", ID, "sample"), ("asb-relay", PRIOR, "sample")],
        ] {
            register(&world.home, records);
            assert_eq!(name_of(&world, &reference, Some("caller")).await, None, "{records:?}");
        }
        register(&world.home, &[("cli", ID, "sample")]);
        world.home.folder("<home>/other/sessions", 0o700);
        for (folder, wanted) in [(Some("caller"), Some("sample")), (None, None), (Some("other"), None)] {
            assert_eq!(name_of(&world, &reference, folder).await.as_deref(), wanted, "{folder:?}");
        }
        assert_eq!(name_of(&world, &reference.replace(ID, PRIOR), Some("caller")).await, None);
        world.home.folder("<home>/caller/sessions", 0o755);
        assert_eq!(name_of(&world, &reference, Some("caller")).await, None, "a folder that others can read");
        world.stop().await;
    });
}

/// The subtest of 2483
#[test]
fn a_member_row_takes_its_send_name_only_from_a_relay_record_while_the_member_is_online() {
    run(async {
        let away = World::of_threads(Home::new(), &[thread("codex", "app", ID)], |_, _| {}).await;
        let export = away.export().await;
        let (world, members) = World::with_members(&[("b", "homelp")], |_, _| {}).await;
        members.list("b", Some((export["rows"].as_array().unwrap(), json!({ "keys": export["keys"] }))));
        members.start(&world.board).await;
        let [reference, _] = references(&world).await;
        for (entrypoint, wanted) in [("asb-relay", Some("homelp-sample")), ("cli", None)] {
            register(&world.home, &[(entrypoint, ID, "homelp-sample")]);
            assert_eq!(name_of(&world, &reference, Some("caller")).await.as_deref(), wanted, "{entrypoint}");
        }
        register(&world.home, &[("asb-relay", ID, "homelp-sample")]);
        members.list("b", None);
        for _ in 0..20 {
            world.clock.add(10_000);
            members.poll().await;
        }
        assert!(!members.group().pollers()[0].state().is_online);
        assert_eq!(world.scan().await[0]["remote"], true, "the row stays");
        assert_eq!(name_of(&world, &reference, Some("caller")).await, None);
        members.group().stop().await;
        world.stop().await;
        away.stop().await;
    });
}
