//! `asb agent open-session` and the resume of the board over the whole switchboard (`agent-open-session.test.mjs`).

use std::sync::Mutex;

use asb_core::process::random_uuid;
use asb_core::sources::{AppSourceRegistry, RegistryOptions};
use asb_engine::sources::SourceRegistry;

use super::requests::hook_record_of;
use super::world::route;
use super::*;
use crate::part_marks::iso;

const CLAUDE: &str = "claude-desktop-code";

fn row(provider: &str, surface: &str, id: &str) -> Value {
    json!({ "provider": provider, "surface": surface, "sourceId": provider, "id": id, "externalId": id, "chat": true, "state": "idle",
        "cwd": "/private", "title": "Secret" })
}

fn cli(provider: &str) -> Value {
    row(provider, "cli", &random_uuid())
}

fn mcode(digit: &str) -> Value {
    row("mcode", "cli", &format!("mvs_{}", digit.repeat(32)))
}

fn app(provider: &str) -> Value {
    match provider {
        CLAUDE => {
            let id = format!("local_{}", random_uuid());
            let link = format!("claude://code/continue?session={id}");
            with(row(provider, "app", &id), json!({ "canOpen": true, "appDeepLink": link }))
        }
        "codex" => {
            let id = random_uuid();
            let link = format!("codex://threads/{id}");
            with(row(provider, "app", &id), json!({ "canOpen": true, "appDeepLink": link }))
        }
        _ => with(row(provider, "app", "ses_abc"), json!({ "canOpen": true, "opensInRune": true })),
    }
}

fn with(mut row: Value, fields: Value) -> Value {
    row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    row
}

fn id_of(row: &Value) -> &str {
    row["id"].as_str().unwrap()
}

/// The arguments of each start: of the system opener, or of `kitty` with the two profile variables.
type Calls = Arc<Mutex<Vec<Vec<String>>>>;

struct Fixture {
    world: World,
    calls: Calls,
    /// `CLAUDE_CONFIG_DIR` and `CODEX_HOME` of each start.
    homes: Arc<Mutex<Vec<[Option<String>; 2]>>>,
    searches: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    async fn new(rows: &[Value]) -> Self {
        Self::with(Home::new(), rows, |_| {}).await
    }

    async fn with(home: Home, rows: &[Value], change: impl FnOnce(&mut SwitchboardOptions)) -> Self {
        let (calls, homes, searches) = (Calls::default(), Arc::<Mutex<Vec<_>>>::default(), Arc::default());
        let (links, starts, profiles) = (calls.clone(), calls.clone(), homes.clone());
        let names: Arc<Mutex<Vec<String>>> = Arc::clone(&searches);
        let world = World::in_home(home, rows, |home, options| {
            // Other folders than the default ones.
            let mut env = home.env();
            env.insert("CLAUDE_CONFIG_DIR".into(), home.at("config-claude"));
            env.insert("CODEX_HOME".into(), home.at("profile-codex"));
            let registry = RegistryOptions::new(home.path(), &env, Platform::Linux);
            options.registry = SourceRegistry::new(Arc::new(AppSourceRegistry::new(&registry).unwrap()));
            options.open_tools.find_rune = Arc::new(|| Some("opencode"));
            options.open_tools.run_opener = Box::new(move |_, args, _| {
                links.lock().unwrap().push(vec![args.last().unwrap().to_string()]);
                Ok(())
            });
            let tools = &mut options.resume_tools;
            tools.is_folder = Box::new(|_| true);
            tools.find_executable = Box::new(move |name| {
                names.lock().unwrap().push(name.to_owned());
                Ok(Some(format!("/fake/{name}")))
            });
            tools.start = Box::new(move |program, args, env| {
                let line = [program].iter().chain(args).map(|arg| (*arg).to_owned()).collect();
                starts.lock().unwrap().push(line);
                let of = |name: &str| env.get(name).cloned();
                profiles.lock().unwrap().push([of("CLAUDE_CONFIG_DIR"), of("CODEX_HOME")]);
                Ok(())
            });
            change(options);
        })
        .await;
        Self { world, calls, homes, searches }
    }

    async fn request(&self, body: &Value) -> Answer {
        self.world.client.post("/api/agent/open-session", body).await
    }

    async fn open(&self, row: &Value) -> Value {
        let reference = format!("{}/{}", row["provider"].as_str().unwrap(), row["externalId"].as_str().unwrap());
        let answer = self.request(&json!({ "reference": reference })).await;
        assert_eq!((answer.status, answer.header("cache-control")), (200, Some("no-store")));
        assert!(!["Secret", "private", "profile"].iter().any(|word| answer.body.contains(word)), "{}", answer.body);
        answer.json()
    }

    /// `via: 'resume'` of the board.
    async fn resume(&self, row: &Value) -> (u16, Value) {
        let (status, reply) = self.world.post(&route(id_of(row), "open"), &json!({ "via": "resume" })).await;
        (status, if status == 200 { reply } else { reply["detail"].clone() })
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }

    /// The last argument of each start.
    fn started(&self) -> Vec<String> {
        self.calls().iter().map(|call| call.last().unwrap().clone()).collect()
    }

    /// The IDs of the rows with `canResume`.
    async fn resumable(&self) -> Vec<String> {
        let rows = self.world.scan().await;
        rows.iter().filter(|row| row["canResume"] == true).map(|row| id_of(row).to_owned()).collect()
    }
}

fn ids(rows: &[&Value]) -> Vec<String> {
    rows.iter().map(|row| id_of(row).to_owned()).collect()
}

/// A receiver or a session with a socket.
fn live(entrypoint: &str, session_id: &str, more: Value) -> Value {
    with(
        json!({ "sessionId": session_id, "entrypoint": entrypoint, "peerProtocol": 1, "messagingSocketPath": "/socket", "name": "made-up" }),
        more,
    )
}

/// 64
#[test]
fn the_agent_route_requires_a_token_strict_fields_and_an_8_kib_body() {
    run(async {
        let fixture = Fixture::new(&[]).await;
        let port = fixture.world.client.port;
        let origin = format!("http://127.0.0.1:{port}");
        let headers = [("origin", &*origin)];
        let no_token = Client { token: "", ..fixture.world.client };
        let path = "/api/agent/open-session";
        assert_eq!(no_token.send("POST", path, &headers[..0], Some(r#"{"reference":"x"}"#)).await.status, 403);
        assert_eq!(fixture.request(&json!({ "reference": "x", "sourceId": "codex" })).await.status, 400);
        assert_eq!(fixture.request(&json!({ "reference": "x".repeat(8192) })).await.status, 413);
        assert_eq!(fixture.request(&json!({ "reference": "codex/missing" })).await.json()["result"], "refused");
        fixture.world.stop().await;
    });
}

/// 72
#[test]
fn an_app_and_opencode_use_the_normal_opener_with_both_desktop_notes_at_ten_inboxes() {
    run(async {
        let targets = [CLAUDE, "codex", "opencode"].map(app);
        let home = Home::with_processes(10);
        for index in 0..10 {
            let host = json!({ "hostSessionId": format!("local_{}", random_uuid()) });
            home.folder("<home>/config-claude/sessions", 0o700);
            home.record(index, "<home>/config-claude", &live("claude-desktop", &random_uuid(), host), NOW);
        }
        let fixture = Fixture::with(home, &targets, |_| {}).await;
        for target in &targets {
            let reply = fixture.open(target).await;
            assert_eq!(reply["result"], "opened", "{reply}");
            let notes = json!([
                "Claude Desktop starts it when you select it.",
                "Claude Desktop has 10 live sessions. This open can close an idle one.",
            ]);
            let wanted = (target["provider"] == CLAUDE).then_some(&notes);
            assert_eq!(reply.get("notes"), wanted);
        }
        for _ in 0..27 {
            assert_eq!(fixture.open(&targets[0]).await["result"], "opened");
        }
        assert_eq!(fixture.open(&targets[0]).await["code"], "busy");
        let link = |row: &Value| row["appDeepLink"].as_str().unwrap().to_owned();
        assert_eq!(fixture.started()[..2], [link(&targets[0]), link(&targets[1])]);
        assert!(fixture.started()[2].starts_with("opencode://") && fixture.started()[2].contains("ses_abc"));
        assert_eq!(fixture.calls().len(), 30);
        fixture.world.stop().await;
    });
}

/// 86
#[test]
fn cli_resumes_use_kitty_except_desktop_owned_ids_and_live_sessions_even_without_phone_messaging() {
    run(async {
        let targets = [CLAUDE, "codex", "antigravity"].map(cli);
        let owned = cli(CLAUDE);
        let desktop = row(CLAUDE, "app", &format!("local_{}", random_uuid()));
        let desktop = with(desktop, json!({ "hidden": { "cliSessionIds": [random_uuid(), id_of(&owned)] } }));
        let running = [cli("antigravity"), with(cli("codex"), json!({ "state": "working" })), desktop.clone()];
        let rows: Vec<Value> = targets.iter().chain([&owned]).chain(&running).cloned().collect();
        let home = Home::new();
        home.folder("<home>/.claude/sessions", 0o700);
        home.folder("<home>/config-claude/sessions", 0o700);
        // agy registers in the Claude home of the Bridge, and the app in the home of its source.
        home.record(0, "<home>/.claude", &live("agy-asb-bridge", id_of(&running[0]), json!({})), NOW);
        let host = json!({ "hostSessionId": id_of(&desktop) });
        home.record(1, "<home>/config-claude", &live("claude-desktop", &random_uuid(), host), NOW);
        let fixture = Fixture::with(home, &rows, |_| {}).await;
        assert_eq!(fixture.open(&owned).await["result"], "refused");
        for target in &running {
            assert_eq!(fixture.open(target).await["result"], "live", "{target}");
        }
        assert!(fixture.calls().is_empty());
        for target in &targets {
            assert_eq!(fixture.open(target).await["result"], "opened", "{target}");
        }
        let homes = fixture.homes.lock().unwrap().clone();
        assert_eq!(homes[0][0], Some(fixture.world.home.at("config-claude")));
        assert_eq!(homes[1][1], Some(fixture.world.home.at("profile-codex")));
        assert_eq!(fixture.started(), ids(&targets.iter().collect::<Vec<_>>()));
        let first = fixture.calls()[0].clone();
        assert_eq!(first[..5], ["/fake/kitty", "--directory", "/private", "/fake/claude", "--resume"]);
        fixture.world.stop().await;
    });
}

/// 184
#[test]
fn a_board_resume_shares_live_checks_ownership_rules_and_open_limits_with_the_agent() {
    run(async {
        let agy = with(cli("antigravity"), json!({ "cliProcessCheckAtMs": NOW + 30_000 }));
        let (running, owned) = (cli("codex"), cli(CLAUDE));
        let desktop = row(CLAUDE, "app", &format!("local_{}", random_uuid()));
        let desktop = with(desktop, json!({ "hidden": { "cliSessionIds": [id_of(&owned)] } }));
        let fixture = Fixture::new(&[agy.clone(), running.clone(), owned.clone(), desktop]).await;
        let command = ["/bin/codex", "resume", id_of(&running)].join("\0");
        fixture.world.home.put("<home>/proc/42/cmdline", &command, NOW, 0o600);
        assert_eq!(fixture.resume(&running).await, (500, json!("This session is live in another window.")));
        assert_eq!(fixture.open(&running).await["result"], "live");
        assert_eq!(fixture.resume(&owned).await, (500, json!("ASB cannot open this session.")));
        assert!(fixture.calls().is_empty());
        let (status, reply) = fixture.resume(&agy).await;
        assert_eq!((status, &reply["method"]), (200, &json!("cli-resume")));
        assert_eq!(fixture.open(&agy).await["result"], "opened");
        for _ in 0..28 {
            assert_eq!(fixture.resume(&agy).await.1["opened"], true);
        }
        assert_eq!(fixture.resume(&agy).await, (500, json!("busy")));
        assert_eq!(fixture.calls().len(), 30);
        fixture.world.stop().await;
    });
}

/// 204
#[test]
fn only_eligible_local_linux_rows_have_can_resume_also_on_the_phone_never_member_rows() {
    run(async {
        let rows = [
            cli("codex"),
            cli(CLAUDE),
            cli("antigravity"),
            with(cli(CLAUDE), json!({ "chat": false })),
            with(cli("codex"), json!({ "archived": true })),
            with(cli("antigravity"), json!({ "isSubagent": true })),
            with(cli("antigravity"), json!({ "canFocus": true })),
            with(cli("codex"), json!({ "remoteCache": true })),
        ];
        let fixture = Fixture::new(&rows).await;
        let wanted = ids(&[&rows[0], &rows[1], &rows[2]]);
        assert_eq!(fixture.resumable().await, wanted);
        assert!(fixture.world.exported().await.iter().all(|row| row.get("canResume").is_none()));
        for query in ["", "?text=1"] {
            let path = format!("/api/dashboard{query}");
            let list = fixture.world.client.send("GET", &path, &[("x-asb-phone-device-id", "test")], None).await.json();
            let list = list["threads"].as_array().unwrap().clone();
            let shown: Vec<_> = list.iter().filter(|row| row["canResume"] == true).map(id_of).collect();
            assert_eq!(shown, wanted);
        }
        // Each program is searched one time.
        let mut searches = fixture.searches.lock().unwrap().clone();
        searches.sort_unstable();
        assert_eq!(searches, ["agy", "claude", "codex", "kitty"]);
        fixture.world.stop().await;
        for is_windows in [true, false] {
            let other = Fixture::with(Home::new(), &[cli("codex")], |options| {
                if is_windows {
                    options.resume_tools.platform = Platform::Windows;
                } else {
                    options.resume_tools.find_executable = Box::new(|_| Ok(None));
                }
            })
            .await;
            assert_eq!(other.world.scan().await[0].get("canResume"), None);
            other.world.stop().await;
        }
    });
}

/// `switchboard.test.mjs` 2756, its last part
#[test]
fn a_pi_row_has_can_resume_only_where_a_terminal_and_pi_are_installed() {
    run(async {
        for (platform, programs, wanted) in [
            (Platform::Linux, &["kitty", "pi"][..], json!(true)),
            (Platform::Linux, &["kitty"], Value::Null),
            (Platform::Windows, &["wt", "pwsh", "pi"], json!(true)),
            (Platform::Windows, &["wt", "pi", "kitty"], Value::Null),
            (Platform::MacOs, &["kitty", "pi", "wt", "pwsh"], Value::Null),
        ] {
            let row = with(cli("pi"), json!({ "hidden": { "piSessionFile": "/made-up/pi.jsonl" } }));
            let fixture = Fixture::with(Home::new(), &[row], |options| {
                options.resume_tools.platform = platform;
                options.resume_tools.find_executable =
                    Box::new(move |name| Ok(programs.contains(&name).then(|| format!("/made-up/{name}"))));
            })
            .await;
            let row = fixture.world.scan().await.remove(0);
            assert_eq!(row.get("canResume").cloned().unwrap_or_default(), wanted, "{platform:?} {programs:?}");
            fixture.world.stop().await;
        }
    });
}

/// 225
#[test]
fn an_mcode_session_open_in_a_live_mcode_is_live_for_resume_and_has_no_can_resume() {
    run(async {
        let rows = ["1", "2", "3", "4", "5", "6"].map(mcode);
        let [argv, record, dead, other_ticks, older, newer] = &rows;
        let hook = |row: &Value, pid: u32, ticks: &str, at_ms: i64| {
            let more = json!({ "agyPid": pid, "agyStartTicks": ticks });
            hook_record_of(id_of(row), "working", at_ms, more)
        };
        let records = vec![
            hook(record, 5151, "777", 1),
            hook(dead, 6060, "777", 1),
            hook(other_ticks, 5151, "778", 1),
            hook(older, 7070, "9", 10),
            hook(newer, 7070, "9", 20),
        ];
        let home = Home::new();
        let command = ["/usr/bin/mcode", "--session", id_of(argv)].join("\0");
        home.put("<home>/proc/42/cmdline", &command, NOW, 0o600);
        let fixture = Fixture::with(home, &rows, |options| {
            options.mcode_tools.hook_records = Box::new(move |()| records.clone());
            options.mcode_tools.start_of = Box::new(|pid| match pid {
                5151 => Some("777".into()),
                7070 => Some("9".into()),
                _ => None,
            });
        })
        .await;
        let closed = [dead, other_ticks, older];
        assert_eq!(fixture.resumable().await, ids(&closed));
        for target in [argv, record, newer] {
            assert_eq!(fixture.open(target).await["result"], "live", "{target}");
        }
        assert!(fixture.calls().is_empty());
        for target in closed {
            assert_eq!(fixture.open(target).await["result"], "opened", "{target}");
        }
        assert_eq!(fixture.started(), ids(&closed));
        fixture.world.stop().await;
    });
}

/// 246
#[test]
fn a_working_cli_row_with_no_live_process_found_has_no_can_resume_as_its_resume_is_refused() {
    run(async {
        // A live mcode has another name in its argv, so without a hook record only the Working state shows that it is open.
        let working = [mcode("1"), cli("codex")].map(|row| with(row, json!({ "state": "working" })));
        let idle = mcode("2");
        let fixture = Fixture::new(&[working[0].clone(), working[1].clone(), idle.clone()]).await;
        assert_eq!(fixture.resumable().await, ids(&[&idle]));
        for target in &working {
            assert_eq!(fixture.open(target).await["result"], "live", "{target}");
        }
        assert!(fixture.calls().is_empty());
        fixture.world.stop().await;
    });
}

/// `pi-data.test.mjs` 305, with the readers of Pi
#[test]
fn a_live_pi_row_with_no_window_has_no_can_resume_and_never_starts_a_second_pi_and_a_stale_record_resumes() {
    run(async {
        let (home, live, stale) = (Home::new(), random_uuid(), random_uuid());
        for (id, start) in [(&live, "<start:0>"), (&stale, "1")] {
            let header =
                json!({ "type": "session", "version": 3, "id": id, "timestamp": iso(NOW - 60_000), "cwd": "/private" });
            home.put(&format!("<home>/.pi/agent/sessions/--private--/{id}.jsonl"), &format!("{header}\n"), NOW, 0o600);
            // No window of kitty, and none of Windows Terminal: ASB cannot focus it.
            let record = json!({ "sessionId": id, "sessionFile": "/x.jsonl", "cwd": "/private", "state": "idle", "lastOutcome": "",
                "stateAtMs": NOW - 30_000, "piPid": home.holders[0].child.id(), "piStartTicks": start, "receiver": true });
            home.put(&format!("<home>/.local/state/asb/pi/{id}.json"), &record.to_string(), NOW, 0o600);
        }
        let fixture = Fixture::with(home, &[], |options| options.load_rows = None).await;
        let rows = fixture.world.scan().await;
        let row = |id: &str| rows.iter().find(|row| row["externalId"] == id).unwrap();
        let (live, stale) = (row(&live), row(&stale));
        assert_eq!([live.get("canFocus"), live.get("canResume")], [None, None]);
        assert_eq!(stale["canResume"], true);
        assert_eq!(fixture.open(live).await["result"], "live");
        assert_eq!(fixture.resume(live).await, (500, json!("This session cannot open from ASB.")));
        assert!(fixture.calls().is_empty());
        assert_eq!(fixture.open(stale).await["result"], "opened");
        assert_eq!(fixture.calls().len(), 1);
        fixture.world.stop().await;
    });
}
