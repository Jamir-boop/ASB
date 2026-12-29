//! Which program plays a sound: the tests of `asb-sounds.test.mjs` that need the server.

use asb_engine::sounds::Sound;

use super::*;

const CLIENT_A: &str = "123e4567-e89b-12d3-a456-426614174000";
const CLIENT_B: &str = "223e4567-e89b-12d3-a456-426614174000";

fn row(id: &str, state: &str) -> Value {
    json!({ "id": id, "state": state, "nativeUnread": null, "completionAtMs": 0 })
}

fn with(mut row: Value, more: &Value) -> Value {
    row.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    row
}

/// An engine whose first scan has a working row, with an open stream of events.
struct SoundWorld {
    world: World,
    played: Rc<RefCell<Vec<Sound>>>,
    events: TcpStream,
}

impl SoundWorld {
    async fn new(clients: &[&str], change: impl FnOnce(&Home, &mut SwitchboardOptions)) -> Self {
        let played = Rc::<RefCell<Vec<Sound>>>::default();
        let list = played.clone();
        let world = World::new(&[row("a", "working")], |home, options| {
            options.play_sound = Some(Rc::new(move |sound| list.borrow_mut().push(sound)));
            change(home, options);
        })
        .await;
        let events = world.client.stream("/api/events").await;
        assert_eq!(world.row("a").await["state"], "working");
        for client in clients {
            let report = json!({ "clientId": client, "sourcesRevision": null, "profilesRevision": null,
                "profilesVisible": false, "dirty": false });
            assert_eq!(world.post("/api/agent/ui", &report).await.0, 200);
            world.clock.add(1);
        }
        assert!(played.borrow().is_empty());
        Self { world, played, events }
    }

    async fn to(&self, rows: &[Value]) {
        self.world.rows.replace(rows.to_vec());
        for _ in 0..2 {
            self.world.clock.add(2_000);
            self.world.scan().await;
        }
    }

    /// The task of the first row ends.
    async fn done(&self) {
        let ended = with(row("a", "idle"), &json!({ "completionAtMs": self.world.clock.now() }));
        self.to(&[ended]).await;
        assert_eq!(self.world.row("a").await["completionAttention"], true);
    }

    /// The data of the `sound` events, and what the engine played itself. The end of the engine closes the stream.
    async fn end(self) -> (Vec<String>, Vec<Sound>) {
        let Self { world, played, mut events } = self;
        drop(world.stop().await);
        let mut bytes = Vec::new();
        events.read_to_end(&mut bytes).await.unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let data = text.split("event: sound\ndata: ").skip(1).map(|rest| rest.lines().next().unwrap().to_owned());
        (data.collect(), played.take())
    }
}

fn service_on(platform: Platform) -> impl FnOnce(&Home, &mut SwitchboardOptions) {
    move |_, options| {
        options.is_service = true;
        options.platform = platform;
    }
}

fn event(file: &str, client: &str) -> String {
    format!(r#"{{"file":"{file}","clientId":"{client}"}}"#)
}

/// 409
#[test]
fn the_switchboard_server_plays_the_injected_player_once_after_a_working_to_idle_completion() {
    run(async {
        let sounds = SoundWorld::new(&[], |_, _| {}).await;
        sounds.done().await;
        assert_eq!(sounds.end().await, (vec![], vec![Sound::Done]));
    });
}

/// 432
#[test]
fn the_engine_obeys_the_sounds_switch_of_layout_json() {
    run(async {
        // No file, a file that is not JSON, and any value but false: on.
        for (text, wanted) in [
            (Some(r#"{"version":1,"columnWidth":240,"sounds":false}"#), vec![]),
            (None, vec![Sound::Done]),
            (Some("{"), vec![Sound::Done]),
            (Some(r#"{"version":1,"columnWidth":240}"#), vec![Sound::Done]),
            (Some(r#"{"version":1,"columnWidth":240,"sounds":"off"}"#), vec![Sound::Done]),
        ] {
            let sounds = SoundWorld::new(&[], |home, options| {
                options.layout_file = home.at("layout.json");
                if let Some(text) = text {
                    home.put("<home>/layout.json", text, NOW, 0o600);
                }
            })
            .await;
            sounds.done().await;
            assert_eq!(sounds.end().await, (vec![], wanted), "{text:?}");
        }
    });
}

/// 608, 723
#[test]
fn the_engine_plays_a_completion_sound_only_with_a_reporting_window() {
    run(async {
        for (clients, wanted) in [(&[][..], vec![]), (&[CLIENT_A][..], vec![Sound::Done])] {
            let sounds = SoundWorld::new(clients, service_on(Platform::Linux)).await;
            sounds.done().await;
            assert_eq!(sounds.end().await, (vec![], wanted), "{clients:?}");
        }
    });
}

/// 681, 689
#[test]
fn the_windows_engine_sends_its_sound_to_the_board_that_reported_last_and_does_not_play_it() {
    run(async {
        for clients in [&[CLIENT_A][..], &[CLIENT_A, CLIENT_B]] {
            let sounds = SoundWorld::new(clients, service_on(Platform::Windows)).await;
            sounds.done().await;
            let last = clients.last().unwrap();
            assert_eq!(sounds.end().await, (vec![event("opencode_staplebops_01.wav", last)], vec![]));
        }
    });
}

/// 696
#[test]
fn the_windows_engine_sends_the_question_approval_and_failed_files_in_priority_order() {
    run(async {
        let sounds = SoundWorld::new(&[CLIENT_A], service_on(Platform::Windows)).await;
        let live = row("w", "working");
        let question = with(row("a", "waiting"), &json!({ "questionPending": true }));
        let failed = |id, after| with(row(id, "idle"), &json!({ "failedAtMs": NOW + after }));
        let approval = with(row("d", "waiting"), &json!({ "actionRequired": true }));
        let both = with(row("e", "waiting"), &json!({ "questionPending": true, "actionRequired": true }));
        let mut rows = vec![live, question, failed("b", 1), row("c", "working")];
        sounds.to(&rows).await;
        rows[3] = failed("c", 2);
        sounds.to(&rows).await;
        rows.push(approval);
        sounds.to(&rows).await;
        rows.push(both);
        sounds.to(&rows).await;
        let files = ["staplebops_04", "nope_03", "staplebops_02", "staplebops_02"];
        let wanted = files.map(|name| event(&format!("opencode_{name}.wav"), CLIENT_A)).to_vec();
        assert_eq!(sounds.end().await, (wanted, vec![]));
    });
}

/// 716
#[test]
fn the_windows_engine_sends_no_sound_without_a_reporting_board() {
    run(async {
        let sounds = SoundWorld::new(&[], service_on(Platform::Windows)).await;
        sounds.done().await;
        assert!(!sounds.world.board.server().play_board_sound("opencode_staplebops_01.wav"));
        assert_eq!(sounds.end().await, (vec![], vec![]));
    });
}

/// 729
#[test]
fn windows_without_service_mode_keeps_the_injected_player() {
    run(async {
        let sounds = SoundWorld::new(&[], |_, options| options.platform = Platform::Windows).await;
        sounds.done().await;
        assert_eq!(sounds.end().await, (vec![], vec![Sound::Done]));
    });
}
