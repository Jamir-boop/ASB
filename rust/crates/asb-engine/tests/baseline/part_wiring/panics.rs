//! C-01 point 3 with the whole switchboard and the hook of the program: a panic in the work of a scan or an open ends only that work.

use std::panic::panic_any;
use std::sync::Mutex;

use asb_core::platform::Runtime;
use asb_core::program;

use super::world::{find, route};
use super::*;
use crate::part_group::id;
use crate::part_programs::desktop_wake::start_cat;
use crate::support::in_own_process;

const CODEX: &str = "00000000-0000-4000-8000-000000000001";
const CLI: &str = "00000000-0000-4000-8000-000000000002";
const DESKTOP: &str = "local_00000000-0000-4000-8000-000000000003";

/// The files of a wake of the profile `~/.claude`: its config, its key, and a made-up `claude` in the app folder.
pub(super) fn put_wake_files(home: &Home) {
    let config = json!({ "baseUrl": "http://127.0.0.1:9", "configDir": home.at(".claude") });
    home.put("<home>/.config/asb/wake.json", &config.to_string(), NOW, 0o600);
    home.put("<home>/.config/asb/wake-key", "made-up-key\n", NOW, 0o600);
    home.put("<home>/.config/Claude/claude-code/2.1.10/abc123/claude", "#!/bin/sh\n", NOW, 0o755);
    home.folder("<home>/.claude/sessions", 0o700);
    home.folder("<home>/work", 0o755);
}

#[test]
fn a_panic_in_a_scan_an_open_a_resume_or_a_wake_ends_only_that_work() {
    const NAME: &str = "part_wiring::panics::a_panic_in_a_scan_an_open_a_resume_or_a_wake_ends_only_that_work";
    if in_own_process(NAME, &[]).is_none() {
        return;
    }
    program::start(Runtime::Node);
    // The place of the next panic. Each place panics one time.
    let planted: Arc<Mutex<&'static str>> = Arc::default();
    let place = planted.clone();
    let panic_at = Arc::new(move |name: &str| {
        let is_here = {
            let mut place = place.lock().unwrap();
            let is_here = *place == name;
            if is_here {
                *place = "";
            }
            is_here
        };
        if is_here {
            panic_any("planted");
        }
    });
    let plant = |name| *planted.lock().unwrap() = name;
    let row = |id: &str, more: Value| {
        let base = json!({ "id": id, "externalId": id, "state": "idle", "title": "Made-up", "cwd": "<home>/work" });
        let mut row = base.as_object().unwrap().clone();
        row.extend(more.as_object().unwrap().clone());
        Value::Object(row)
    };
    let codex = json!({ "provider": "codex", "sourceId": "codex", "surface": "app", "canOpen": true,
        "appDeepLink": format!("codex://threads/{CODEX}") });
    let cli = json!({ "provider": "codex", "sourceId": "codex", "surface": "cli" });
    let hidden =
        json!({ "cliSessionIds": ["00000000-0000-4000-8000-000000000004"], "wakeLaunch": ["plan", "made-up"] });
    let desktop = json!({ "provider": "claude-desktop-code", "sourceId": "claude-desktop-code", "surface": "app", "hidden": hidden });
    run(async {
        let home = Home::new();
        put_wake_files(&home);
        let mut rows = vec![row(CODEX, codex), row(CLI, cli), row(DESKTOP, desktop)];
        rows.iter_mut().for_each(|row| row["cwd"] = home.at("work").into());
        let (clock, made_up_rows) = (TestClock::new(), Rc::new(RefCell::new(rows)));
        let load_rows = world::made_up(&made_up_rows, &clock);
        // The first scan of the engine finds this one.
        plant("search");
        let world = World::of(home, clock.clone(), made_up_rows, |home, options| {
            options.load_rows = Some(load_rows);
            let here = panic_at.clone();
            options.resume_tools.find_executable = Box::new(move |name| {
                here("search");
                Ok(Some(format!("/made-up/{name}")))
            });
            let here = panic_at.clone();
            options.resume_tools.start = Box::new(move |_, _, _| {
                here("start");
                Ok(())
            });
            let here = panic_at.clone();
            options.open_tools.run_opener = Box::new(move |_, _, _| {
                here("opener");
                Ok(())
            });
            let (here, logs) = (panic_at.clone(), Rc::default());
            options.wake = DesktopWake::new(WakeOptions {
                start: Box::new(move |claude| {
                    here("wake");
                    start_cat(claude)
                }),
                ..wake_options(home, &clock, &logs, options.parts.claude_registry.clone())
            });
        })
        .await;

        let first = world.client.get("/api/dashboard").await.json();
        assert_eq!(find(first["threads"].as_array().unwrap(), CLI).get("canResume"), None);
        assert_eq!(find(&world.scan().await, CLI)["canResume"], true);

        // An open in an app: the reply has the words of 1.26.0, and the next open works.
        plant("opener");
        let failed = world.post(&route(CODEX, "open"), &json!({})).await;
        assert_eq!((failed.0, &failed.1["error"]), (500, &json!("Failed to open thread")));
        assert_eq!(world.post(&route(CODEX, "open"), &json!({})).await.0, 200);

        // A resume of the board and of `asb agent open-session`.
        let resume = json!({ "via": "resume" });
        let refused = (500, json!({ "error": "Failed to open thread", "detail": "ASB cannot open this session." }));
        plant("start");
        assert_eq!(world.post(&route(CLI, "open"), &resume).await, refused);
        assert_eq!(world.post(&route(CLI, "open"), &resume).await.0, 200);
        let open = async |reference: String| {
            let (status, reply) = world.post("/api/agent/open-session", &json!({ "reference": reference })).await;
            (status, reply["result"].clone(), reply["message"].clone())
        };
        let refused = |message: &str| (200, json!("refused"), json!(message));
        plant("start");
        assert_eq!(open(format!("codex/{CLI}")).await, refused("ASB cannot open this session."));
        assert_eq!(open(format!("codex/{CLI}")).await, (200, json!("opened"), Value::Null));

        // The start of a wake.
        let desktop = format!("claude-desktop-code/{DESKTOP}");
        plant("wake");
        assert_eq!(open(desktop.clone()).await, refused("ASB cannot open this session."));
        assert_eq!(open(desktop).await, (200, json!("opened"), Value::Null));
        assert_eq!(world.scan().await.len(), 3);
        assert!(world.scan().await[0]["reference"].as_str().unwrap().contains(&id("a")));
        world.stop().await;
    });
}
