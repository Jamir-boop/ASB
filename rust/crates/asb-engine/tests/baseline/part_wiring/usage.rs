//! The usage and the Messages window behind the real server of the switchboard (`switchboard-usage.test.mjs`, `usage-backup-routes.test.mjs`, and
//! `activity-messages.test.mjs`).

use asb_core::usage::buckets::Period;
use asb_engine::group::GroupServer as _;
use asb_engine::usage::{LEDGER_FIRST_MS, UsageStats};

use super::world::{Members, find};
use super::*;
use crate::part_group::id;
use crate::part_marks::{ID, codex_event, jsonl};
use crate::part_rows::stores::{CODEX_TABLE, codex_row};

const HOUR: i64 = 3_600_000;
const MODEL: &str = "claude-test-5";
/// The scan cache in the folder of the usage.
const SCAN_CACHE: &str = ".cache/asb/usage/usage-cache.json.gz";
const LEDGER: &str = "usage/usage-ledger.json";

/// One reply of a made-up model an hour ago.
fn put_transcript(home: &Home) {
    let usage = json!({ "input_tokens": 10, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 50, "output_tokens": 7 });
    let line = json!({ "type": "assistant", "timestamp": js::to_iso_string((NOW - HOUR) as f64).unwrap(), "requestId": "r-1",
        "message": { "id": "m-1", "model": MODEL, "content": [], "usage": usage } });
    home.put("<home>/.claude/projects/project/a.jsonl", &format!("{line}\n"), NOW - HOUR, 0o600);
}

/// The URLs of the made-up download of the prices.
fn prices(options: &mut SwitchboardOptions) -> Rc<RefCell<Vec<String>>> {
    let urls = Rc::<RefCell<Vec<String>>>::default();
    let kept = urls.clone();
    options.fetch_rates = Rc::new(move |url, _| {
        kept.borrow_mut().push(url);
        let model = json!({ "input_cost_per_token": 5e-6, "output_cost_per_token": 2.5e-5, "cache_read_input_token_cost": 5e-7,
            "cache_creation_input_token_cost": 6.25e-6 });
        ready(Some(json!({ MODEL: model }).to_string().into_bytes()))
    });
    urls
}

/// The machine `a` with one transcript, these members, and made-up prices.
async fn with_usage(
    members: &[(&str, &str)],
    change: impl FnOnce(&Home, &mut SwitchboardOptions),
) -> (World, Members, Rc<RefCell<Vec<String>>>) {
    let mut urls = Rc::default();
    let (world, members) = World::with_members(members, |home, options| {
        put_transcript(home);
        urls = prices(options);
        change(home, options);
    })
    .await;
    (world, members, urls)
}

impl World {
    /// The report after the end of the scan and of the download.
    async fn usage(&self, period: &str) -> Value {
        for _ in 0..1_000 {
            let answer = self.client.get(&format!("/api/activity/usage?period={period}")).await;
            assert_eq!(answer.status, 200, "{}", answer.body);
            let report = answer.json();
            if report["scan"]["complete"] == true && report["prices"]["status"] == "fresh" {
                return report;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the usage scan did not end");
    }
}

/// The names of the fields, sorted.
fn names(value: &Value) -> Vec<&str> {
    let mut names: Vec<_> = value.as_object().unwrap().keys().map(String::as_str).collect();
    names.sort_unstable();
    names
}

/// These fields of each item.
fn items<const N: usize>(list: &Value, names: [&str; N]) -> Value {
    list.as_array()
        .unwrap()
        .iter()
        .map(|item| names.iter().map(|name| item[*name].clone()).collect::<Value>())
        .collect()
}

async fn finish(world: World, members: &Members) {
    world.board.usage().idle().await;
    members.group().stop().await;
    world.stop().await;
}

/// `switchboard-usage.test.mjs` 60 and 76
#[test]
fn the_usage_route_reads_the_registered_claude_source_and_prices_it_and_only_usage_takes_91_days() {
    run(async {
        let (world, members, urls) = with_usage(&[], |_, _| {}).await;
        let week = world.usage("7d").await;
        let fields = ["buckets", "machines", "nowMs", "period", "prices", "records", "scan", "sessions"];
        assert_eq!((names(&week), &week["period"]), (fields.to_vec(), &json!("7d")));
        let own = json!({ "machineId": id("a"), "name": "desk", "self": true, "state": "local", "lastReportAtMs": 0 });
        assert_eq!(week["machines"], json!([own]));
        let tokens = json!({ "uncached": 10, "cacheRead": 1000, "cacheWrite": 50, "output": 7 });
        let records = items(&week["records"], ["machineId", "app", "model", "tokens"]);
        assert_eq!(records, json!([[id("a"), "claude", MODEL, tokens]]));
        assert!(week["records"][0]["cost"]["total"].as_f64().unwrap() > 0.0);
        assert_eq!(week["prices"]["models"], 1);
        assert_eq!(urls.borrow().len(), 1);
        assert!(urls.borrow()[0].contains("litellm"));

        let year = world.usage("91d").await;
        assert_eq!((&year["period"], &year["buckets"]["unit"]), (&json!("91d"), &json!("day")));
        assert_eq!(year["buckets"]["startsMs"].as_array().unwrap().len(), 91);
        assert_eq!(year["firstDayIncomplete"], json!([]));
        let quarter = world.usage("90d").await;
        let mut fields = [names(&quarter), vec!["firstDayIncomplete"]].concat();
        fields.sort_unstable();
        assert_eq!(names(&year), fields);
        let messages = world.client.get("/api/activity/messages?period=91d").await;
        assert_eq!((messages.status, messages.json()), (400, json!({ "error": "Invalid period." })));
        finish(world, &members).await;
    });
}

/// `switchboard-usage.test.mjs` 89
#[test]
fn the_usage_report_adds_the_members_of_the_group_and_a_member_that_does_not_answer_adds_no_records() {
    run(async {
        let tokens = json!({ "uncached": 1, "cacheRead": 2, "cacheWrite": 3, "output": 4 });
        let record = json!({ "app": "codex", "model": "gpt-test-1", "hourMs": NOW - HOUR, "tokens": tokens });
        for is_answering in [true, false] {
            let (world, members, _) = with_usage(&[("b", "engine-b")], |_, _| {}).await;
            members.list("b", is_answering.then_some((&[], json!({}))));
            members.activity.replace(Some(json!({ "messages": [], "usage": [record] })));
            members.start(&world.board).await;
            let report = world.usage("7d").await;
            let state = if is_answering { "online" } else { "offline" };
            let machines = items(&report["machines"], ["machineId", "name", "self", "state"]);
            assert_eq!(machines, json!([[id("a"), "desk", true, "local"], [id("b"), "engine-b", false, state]]));
            let mut wanted = vec![json!([id("a"), "claude", MODEL])];
            if is_answering {
                wanted.push(json!([id("b"), "codex", "gpt-test-1"]));
                let member = report["records"].as_array().unwrap().iter().find(|item| item["machineId"] == id("b"));
                assert_eq!(member.unwrap()["tokens"], tokens);
            }
            assert_eq!(items(&report["records"], ["machineId", "app", "model"]), Value::from(wanted));
            let asked = members.asked("/peer/v1/activity");
            assert_eq!(asked.is_empty(), !is_answering);
            assert!(asked.iter().all(|path| path == "/peer/v1/activity?period=7d"), "{asked:?}");
            finish(world, &members).await;
        }
    });
}

/// `switchboard-usage.test.mjs` 107
#[test]
fn the_ledger_waits_for_the_working_rows_of_this_machine_and_loads_no_dashboard() {
    run(async {
        let loads = Rc::<Cell<u32>>::default();
        let count = loads.clone();
        let (world, members, _) = with_usage(&[("b", "engine-b")], |home, options| {
            let rollout = home.at("rollout.jsonl");
            home.put(&rollout, &jsonl(&[codex_event("task_started", -10_000)]), NOW - 10_000, 0o600);
            let row = codex_row(ID, &rollout, "Synthetic", "cli", NOW - 10_000);
            home.sql("<home>/.codex/state_5.sqlite", &format!("{CODEX_TABLE}{row}"));
            // The rows of the real readers.
            options.load_rows = None;
            options.usage_ledger_file = home.at(LEDGER);
            options.on_scan_done = Box::new(move || count.set(count.get() + 1));
        })
        .await;
        let working = json!({ "id": "codex:made-up", "externalId": "made-up", "provider": "codex", "surface": "cli", "title": "Member task",
            "state": "working", "updatedAtMs": NOW });
        members.list("b", Some((&[working], json!({}))));
        members.start(&world.board).await;
        let own = |rows: &[Value]| [&find(rows, ID)["state"], &find(rows, ID)["archived"]].map(Value::clone);
        assert_eq!(own(&world.scan().await), [json!("working"), json!(false)]);
        let before = loads.get();
        let is_saved = || fs::exists(world.home.at(SCAN_CACHE)).unwrap();
        world.board.start_usage();
        // Its timer starts before the time goes on.
        tokio::time::sleep(Duration::from_millis(1)).await;
        pass(LEDGER_FIRST_MS as u64).await;
        assert_eq!((world.board.usage().stats(), is_saved()), (UsageStats::default(), false));
        assert_eq!(loads.get(), before);
        // An archived row and a Working row of a member do not hold it.
        world.home.sql("<home>/.codex/state_5.sqlite", "update threads set archived = 1;");
        let rows = world.scan().await;
        assert_eq!(own(&rows)[1], true);
        assert!(rows.iter().any(|row| row["remote"] == true && row["state"] == "working"), "{rows:?}");
        let before = loads.get();
        pass(59_000).await;
        assert_eq!(world.board.usage().stats().scans, 0);
        pass(1_000).await;
        until("the scan of the ledger", is_saved).await;
        assert_eq!(loads.get(), before);
        world.board.stop_usage().await;
        assert!(fs::exists(world.home.at(LEDGER)).unwrap());
        finish(world, &members).await;
    });
}

/// `switchboard-usage.test.mjs` 147
#[test]
fn a_new_switchboard_starts_no_usage_scan_and_no_download_of_the_prices() {
    run(async {
        let (world, members, urls) = with_usage(&[], |_, _| {}).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!((world.board.usage().stats(), urls.borrow().len()), (UsageStats::default(), 0));
        assert!(!fs::exists(world.home.at(".cache/asb/usage")).unwrap());
        finish(world, &members).await;
    });
}

type Change<'a> = &'a dyn Fn(&mut Vec<Value>);

/// `switchboard-usage.test.mjs` 155
#[test]
fn only_a_change_of_the_id_the_state_the_time_or_the_archive_of_a_local_row_makes_a_usage_request_scan() {
    run(async {
        let (world, members, _) =
            with_usage(&[("b", "engine-b")], |home, options| options.usage_ledger_file = home.at(LEDGER)).await;
        let member = |at_ms: i64| {
            let row = json!({ "id": "codex:made-up", "externalId": "made-up", "provider": "codex", "surface": "cli", "title": "Member task",
                "state": "idle", "updatedAtMs": at_ms });
            members.list("b", Some((&[row], json!({}))));
        };
        member(NOW);
        members.start(&world.board).await;
        let row = |id: &str, state: &str| json!({ "id": id, "state": state, "updatedAtMs": NOW, "archived": false });
        world.rows.replace(vec![row("local-a", "working")]);
        let scans = async || {
            let rows = world.scan().await;
            world.usage("7d").await;
            world.board.usage().idle().await;
            world.clock.add(10_000);
            let remote = rows.iter().find(|row| row["remote"] == true).unwrap()["updatedAtMs"].as_i64().unwrap();
            (world.board.usage().stats().scans, remote - NOW)
        };
        assert_eq!(scans().await, (1, 0));
        assert_eq!(scans().await, (1, 0));
        member(NOW + 1_000);
        members.poll().await;
        assert_eq!(scans().await, (1, 1_000));
        let changes: [Change<'_>; 5] = [
            &|rows| rows[0]["state"] = "idle".into(),
            &|rows| rows.push(row("local-b", "idle")),
            &|rows| drop(rows.pop()),
            &|rows| rows[0]["archived"] = true.into(),
            &|rows| rows[0]["updatedAtMs"] = (NOW + 1_000).into(),
        ];
        for (index, change) in changes.iter().enumerate() {
            change(&mut world.rows.borrow_mut());
            assert_eq!(scans().await.0, index as u64 + 2, "change {index}");
        }
        finish(world, &members).await;
    });
}

/// `usage-backup-routes.test.mjs` 122
#[test]
fn a_backup_has_the_members_of_the_group_also_while_a_saved_member_is_offline() {
    run(async {
        let (world, members, _) = with_usage(&[("b", "homeLP")], |home, options| {
            options.usage_ledger_file = home.at(LEDGER);
            options.usage_backup_file = home.at("usage/usage-backup.json");
        })
        .await;
        let tokens = json!({ "uncached": 1, "cacheRead": 2, "cacheWrite": 3, "output": 4 });
        let record = json!({ "app": "codex", "model": "gpt-test-1", "hourMs": NOW - HOUR, "tokens": tokens });
        members.activity.replace(Some(json!({ "messages": [], "usage": [record] })));
        members.list("b", Some((&[], json!({}))));
        members.start(&world.board).await;
        for is_online in [true, false] {
            if !is_online {
                members.list("b", None);
                for _ in 0..6 {
                    // The group keeps a reply for 30 s.
                    world.clock.add(10_000);
                    members.poll().await;
                }
            }
            assert_eq!(members.group().pollers()[0].state().is_online, is_online);
            let (status, reply) = world.post("/api/usage/backup/now", &json!({})).await;
            assert_eq!(status, 200, "{reply}");
            assert_eq!([&reply["made"]["machines"], &reply["made"]["hours"]], [2, 2], "{is_online}");
            let document = js::parse(&fs::read_to_string(reply["made"]["path"].as_str().unwrap()).unwrap()).unwrap();
            assert_eq!(
                document["machines"],
                json!([{ "machineId": id("a"), "name": "desk", "records": [[NOW - HOUR, "claude", MODEL, 10, 1000, 50, 7]] },
                    { "machineId": id("b"), "name": "homeLP", "records": [[NOW - HOUR, "codex", "gpt-test-1", 1, 2, 3, 4]] }])
            );
            let wanted: &[&str] = if is_online { &["/peer/v1/activity?period=all"] } else { &[] };
            assert_eq!(members.asked("/peer/v1/activity"), wanted);
        }
        finish(world, &members).await;
    });
}

/// `activity-messages.test.mjs` 409. The usage of the same server has its tests above.
#[test]
fn the_messages_window_reads_the_bridge_folders_of_the_registered_sources() {
    let uuid = |start: &str, number: u32| format!("{start}0000000-0000-4000-8000-{number:012}");
    let (x, y, message) = (uuid("0", 1), uuid("0", 2), uuid("1", 500));
    run(async {
        let task = |id: &str, title: &str| json!({ "id": id, "externalId": id, "provider": "codex", "title": title, "updatedAtMs": NOW });
        let world = World::of_threads(Home::new(), &[task(&x, "beta task"), task(&y, "Alpha task")], |_, _| {}).await;
        let text = format!("Synthetic text {message}.");
        let at_s = (NOW - 60_000) / 1000;
        let table = "create table messages (id text primary key, peer_id text not null, direction text not null, text text not null, \
             status text not null, turn_id text, created_at integer not null, kind text not null default 'message', status_reason text);";
        world.home.sql(
            &format!("<home>/.codex/plugin-state/asb-bridge/{x}.sqlite"),
            &format!(
                "{table} insert into messages (id, peer_id, direction, text, status, created_at) \
                 values ('{message}', '{y}', 'out', '{text}', 'delivered', {at_s});"
            ),
        );
        let get = async |query: &str| {
            let answer = world.client.get(&format!("/api/activity/{query}")).await;
            assert_eq!(answer.status, 200, "{}", answer.body);
            answer.json()
        };
        let report = get("messages?period=30d").await;
        assert_eq!(items(&report["messages"], ["id", "from", "to"]), json!([[message, x, y]]));
        let own = json!({ "machineId": id("a"), "name": "desk", "self": true, "state": "local", "lastReportAtMs": 0 });
        assert_eq!(report["machines"], json!([own]));
        assert!(report["messages"][0].get("text").is_none());
        for query in [format!("a={x}&b={y}"), "all=1".to_owned()] {
            let thread = get(&format!("thread?period=30d&{query}")).await;
            let found = (thread["total"].clone(), items(&thread["messages"], ["id", "text"]));
            assert_eq!(found, (json!(1), json!([[message, text]])), "{query}");
        }
        let member = world.board.activity_member(Period::Hours24).await.unwrap().unwrap();
        assert_eq!(items(&js::parse(&member).unwrap()["messages"], ["id", "direction"]), json!([[message, "out"]]));
        world.stop().await;
    });
}
