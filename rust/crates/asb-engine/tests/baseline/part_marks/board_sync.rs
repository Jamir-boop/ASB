//! `test/board-sync.test.mjs`. The tests of the group settings and of the member export are in the parts of the machine group.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Weak;

use asb_core::js::Units;
use asb_core::limits::BOARD_SYNC_MAX_ENTRIES;
use asb_engine::board_sync::{
    BoardBody, BoardReply, BoardSync, BoardSyncOptions, MemberCall, SyncGroup, SyncMark, SyncValue, board_key,
    board_row_id, wins,
};
use asb_engine::sounds::SoundWatcher;
use asb_engine::usage::LocalFuture;

use super::*;

/// 2026-12-20T10:00:00Z
const T0: i64 = 1_797_760_800_000;

/// Machines that reach each other through their own board sync objects, with one shared clock.
struct Network {
    clock: TestClock,
    syncs: RefCell<HashMap<String, BoardSync>>,
    /// The sender, the receiver, and the status of each push.
    posts: RefCell<Vec<(String, String, u16)>>,
}

struct TestGroup {
    network: Weak<Network>,
    id: String,
    is_on: Cell<bool>,
    members: RefCell<Vec<&'static str>>,
}

impl SyncGroup for TestGroup {
    fn self_id(&self) -> String {
        self.id.clone()
    }

    fn member_ids(&self) -> HashSet<String> {
        self.members.borrow().iter().map(|id| (*id).to_owned()).collect()
    }

    fn is_board_sync_on(&self) -> bool {
        self.is_on.get()
    }

    fn online_members(&self) -> Vec<String> {
        let network = self.network.upgrade().unwrap();
        let syncs = network.syncs.borrow();
        self.members
            .borrow()
            .iter()
            .filter(|id| **id != self.id && syncs.contains_key(**id))
            .map(|id| (*id).to_owned())
            .collect()
    }

    fn fetch_member(&self, machine_id: &str, path: &str, call: MemberCall) -> LocalFuture<Option<BoardReply>> {
        let network = self.network.upgrade().unwrap();
        let (id, target, path) = (self.id.clone(), machine_id.to_owned(), path.to_owned());
        Box::pin(async move {
            let sync = network.syncs.borrow()[&target].clone();
            let Some(body) = call.body else {
                return Some(sync.peer_pull(path.split_once('=').unwrap().1.parse().unwrap()).await);
            };
            let reply = sync.peer_push(&body, &id).await;
            network.posts.borrow_mut().push((id, target, reply.status));
            Some(reply)
        })
    }
}

struct Machine {
    marks: Marks,
    group: Rc<TestGroup>,
    sync: BoardSync,
    rows: RefCell<Vec<Value>>,
    changes: Rc<Cell<u32>>,
}

impl Network {
    fn new() -> Rc<Self> {
        Rc::new(Self { clock: TestClock::at(T0), syncs: RefCell::default(), posts: RefCell::default() })
    }

    fn add(self: &Rc<Self>, id: &str, rows: &[Value]) -> Machine {
        self.add_with(id, rows, "", &[A, B])
    }

    fn add_with(self: &Rc<Self>, id: &str, rows: &[Value], file: &str, members: &[&'static str]) -> Machine {
        let marks = Marks { tracker: PendingTracker::new("", self.clock.clock()), clock: self.clock.clone() };
        let group = Rc::new(TestGroup {
            network: Rc::downgrade(self),
            id: id.to_owned(),
            is_on: Cell::new(true),
            members: RefCell::new(members.to_vec()),
        });
        let changes: Rc<Cell<u32>> = Rc::default();
        let count = changes.clone();
        let sync = BoardSync::new(BoardSyncOptions {
            file: file.to_owned(),
            tracker: marks.tracker.clone(),
            group: group.clone(),
            now: self.clock.clock(),
            on_change: Box::new(move || count.set(count.get() + 1)),
            log: Box::new(|line| panic!("{line}")),
        });
        self.syncs.borrow_mut().insert(id.to_owned(), sync.clone());
        Machine { marks, group, sync, rows: RefCell::new(rows.to_vec()), changes }
    }

    fn wait(&self, ms: i64) {
        self.clock.set(self.clock.now() + ms);
    }
}

impl Machine {
    /// One engine scan: the tracker first, then the board sync.
    async fn scan(&self) -> Board {
        let now = self.marks.clock.now();
        let base = json!({ "state": "idle", "nativeUnread": null, "completionAtMs": 0 });
        let rows: Vec<Value> = self.rows.borrow().iter().map(|row| with(&base, row)).collect();
        let mut board = board_of(now, &rows);
        self.marks.observe(&mut board, Some(&self.group.member_ids())).await;
        if self.sync.scan(&mut board).await {
            for row in &mut board.threads {
                self.marks.apply(row, now as f64);
            }
        }
        board
    }

    async fn row(&self, id: &str) -> Row {
        find(&self.scan().await, id).clone()
    }

    /// The fields of a row after one scan.
    async fn view(&self, id: &str, names: &[&str]) -> Value {
        fields(&self.row(id).await, names)
    }

    async fn record(&self, id: &str, mark: Option<SyncMark>, with_pin_order: bool) {
        self.sync.record(id, mark, with_pin_order).await.unwrap().await.unwrap();
    }

    async fn pin(&self, id: &str, is_pinned: bool) {
        self.marks.pin(id, is_pinned).await.unwrap();
        self.record(id, Some(SyncMark::Pin { is_pinned }), true).await;
    }

    async fn push(&self, body: Value) -> (u16, Value) {
        let reply = self.sync.peer_push(&Lossless::from(body), A).await;
        (reply.status, reply.body.to_value())
    }

    /// A push of one entry of `A`.
    async fn push_entry(&self, key: &str, entry: Value) {
        assert_eq!(self.push(json!({ "api": 1, "entries": { key: entry } })).await, taken());
    }

    async fn pulled(&self) -> Value {
        self.sync.peer_pull(0.0).await.body.to_value()
    }
}

fn taken() -> (u16, Value) {
    (200, json!({ "api": 1 }))
}

fn invalid() -> (u16, Value) {
    (400, json!({ "error": "Invalid board state." }))
}

fn off() -> (u16, Value) {
    (409, json!({ "error": "board-sync-off" }))
}

fn ids(ids: &[&str]) -> Vec<Value> {
    ids.iter().map(|id| json!({ "id": id })).collect()
}

fn pin(is_pinned: bool, at_ms: i64, origin: &str) -> Value {
    json!({ "pin": { "value": is_pinned, "atMs": at_ms, "origin": origin } })
}

#[test]
fn a_card_key_is_the_owning_machine_and_its_row_id_both_ways_for_local_and_member_rows() {
    let key = |row_id: &str, self_id: &str| board_key(row_id, self_id).map(|key| key.to_string_lossy());
    let row_id = |key: &str, self_id: &str| board_row_id(&Units::from(key), self_id);
    let (local, member) = (format!("{A}:claude-desktop-code:local_1"), format!("{B}:codex:019"));
    assert_eq!(key("claude-desktop-code:local_1", A).unwrap(), local);
    assert_eq!(key(&format!("m:{B}:codex:019"), A).unwrap(), member);
    assert_eq!(row_id(&local, A).unwrap(), "claude-desktop-code:local_1");
    assert_eq!(row_id(&member, A).unwrap(), format!("m:{B}:codex:019"));
    assert_eq!(row_id(&format!("{A}:x"), B).unwrap(), format!("m:{A}:x"));
    // No machine ID yet, a member row of a member, a control character, or a too long ID: no key.
    for (id, self_id) in [("x", ""), (&format!("m:{B}:m:{C}:x"), A), ("a\nb", A), (&"x".repeat(513), A)] {
        assert_eq!(key(id, self_id), None, "{id}");
    }
    assert_eq!(row_id("not-a-key", A), None);
}

#[test]
fn last_writer_wins_per_field_group_a_later_time_then_the_larger_origin_and_at_time_0_an_on_value_wins() {
    let value = |at_ms: i64, origin: &str, is_on: bool| {
        SyncValue(Lossless::from(json!({ "value": is_on, "atMs": at_ms, "origin": origin })))
    };
    assert!(wins(&value(5, A, true), None));
    assert!(!wins(&value(4, B, false), Some(&value(5, A, true))));
    assert!(wins(&value(6, A, false), Some(&value(5, B, true))));
    assert!(wins(&value(5, B, false), Some(&value(5, A, true))));
    assert!(!wins(&value(5, A, false), Some(&value(5, B, true))));
    assert!(!wins(&value(0, B, false), Some(&value(0, A, true))));
    assert!(wins(&value(0, A, true), Some(&value(0, B, false))));
    let read =
        |state: &str, origin: &str| SyncValue(Lossless::from(json!({ "value": state, "atMs": 0, "origin": origin })));
    assert!(wins(&read("unread", A), Some(&read("read", B))));
}

#[test]
fn first_sync_each_machine_keeps_its_pins_and_gets_the_other_pins_with_its_own_order_first() {
    run(async {
        let network = Network::new();
        let [a_one, a_two, b_three] = [format!("m:{A}:one"), format!("m:{A}:two"), format!("m:{B}:three")];
        let a = network.add(A, &ids(&["one", "two", &b_three]));
        let b = network.add(B, &ids(&["three", &a_one, &a_two]));
        // Each machine has its own pins from before the sync.
        for machine in [&a, &b] {
            machine.group.is_on.set(false);
            machine.scan().await;
        }
        a.marks.pin("one", true).await.unwrap();
        a.marks.pin("two", true).await.unwrap();
        b.marks.pin("three", true).await.unwrap();
        a.group.is_on.set(true);
        b.group.is_on.set(true);
        a.sync.pull(B).await;
        b.sync.pull(A).await;
        a.scan().await;
        b.scan().await;
        assert_eq!(a.marks.pinned_order(), ["one", "two", &b_three]);
        assert_eq!(b.marks.pinned_order(), ["three", &a_one, &a_two]);
        // Another round changes nothing (no ping-pong of the order at time 0).
        assert_eq!(a.changes.get() + b.changes.get(), 2);
        a.sync.pull(B).await;
        b.sync.pull(A).await;
        assert_eq!(a.changes.get() + b.changes.get(), 2);
        // Only a real action can unpin a card on the other machine.
        network.wait(1000);
        a.pin("one", false).await;
        b.scan().await;
        // The order of that action is A's order (last writer wins for the whole order).
        assert_eq!(b.marks.pinned_order(), [&*a_two, "three"]);
    });
}

#[test]
fn a_pin_on_a_shows_on_b_as_its_member_row_a_pin_on_b_shows_on_a_and_an_applied_entry_is_not_pushed_again() {
    run(async {
        let network = Network::new();
        let (a_x, b_y) = (format!("m:{A}:x"), format!("m:{B}:y"));
        let a = network.add(A, &ids(&["x", &b_y]));
        let b = network.add(B, &ids(&["y", &a_x]));
        a.scan().await;
        b.scan().await;
        network.wait(10);
        a.pin("x", true).await;
        assert_eq!(network.posts.borrow().len(), 1);
        assert_eq!(b.view(&a_x, &["pinned"]).await, json!([true]));
        network.wait(10);
        b.pin("y", true).await;
        assert_eq!(a.view(&b_y, &["pinned"]).await, json!([true]));
        // More scans and pulls send nothing: only route actions push.
        a.scan().await;
        b.scan().await;
        a.sync.pull(B).await;
        b.sync.pull(A).await;
        a.scan().await;
        b.scan().await;
        let post = |from: &str, to: &str| (from.to_owned(), to.to_owned(), 200);
        assert_eq!(*network.posts.borrow(), [post(A, B), post(B, A)]);
        assert_eq!(a.marks.pinned_order(), ["x", &b_y]);
        assert_eq!(b.marks.pinned_order(), [&*a_x, "y"]);
    });
}

#[test]
fn an_older_entry_does_not_undo_a_newer_one_and_the_pin_order_is_one_value_that_the_last_move_sets() {
    run(async {
        let network = Network::new();
        let [p, q, r] = ["p", "q", "r"].map(|id| format!("m:{A}:{id}"));
        let a = network.add(A, &ids(&["p", "q", "r"]));
        let b = network.add(B, &ids(&[&p, &q, &r]));
        a.scan().await;
        b.scan().await;
        for id in ["p", "q", "r"] {
            network.wait(10);
            a.pin(id, true).await;
        }
        b.scan().await;
        assert_eq!(b.marks.pinned_order(), [&*p, &q, &r]);
        network.wait(10);
        a.marks.move_pin("r", PinMove::Before("p")).await.unwrap();
        a.record("r", None, true).await;
        b.scan().await;
        assert_eq!(b.marks.pinned_order(), [&*r, &p, &q]);
        // An older unpin (time before the pin) changes nothing.
        b.push_entry(&format!("{A}:p"), pin(false, T0, A)).await;
        b.scan().await;
        assert!(b.marks.pinned_order().contains(&p));
        // The same time: the larger origin wins (B over A).
        let at_ms = network.clock.now() + 100;
        b.push_entry(&format!("{A}:q"), pin(false, at_ms, B)).await;
        b.push_entry(&format!("{A}:q"), pin(true, at_ms, A)).await;
        b.scan().await;
        assert_eq!(b.marks.pinned_order(), [&*r, &p]);
    });
}

#[test]
fn drawer_and_mute_go_with_their_end_times_and_mute_start_and_an_end_that_has_passed_applies_as_out_or_off() {
    run(async {
        let network = Network::new();
        let (w, m) = (format!("m:{B}:w"), format!("m:{B}:m"));
        let a = network.add(A, &[json!({ "id": w, "state": "waiting" }), json!({ "id": m })]);
        let b = network.add(B, &[json!({ "id": "w", "state": "waiting" }), json!({ "id": "m" })]);
        a.scan().await;
        b.scan().await;
        network.wait(10);
        let now = network.clock.now();
        let until = now + HOUR;
        a.record(&w, Some(SyncMark::Drawer { is_in: true, until_ms: until as f64 }), false).await;
        let mute = SyncMark::Mute { is_on: true, until_ms: until as f64, muted_at_ms: now as f64 };
        a.record(&m, Some(mute), false).await;
        assert_eq!(b.view("w", &["drawer", "drawerUntilMs"]).await, json!([true, until]));
        assert_eq!(b.view("m", &["muted", "mutedUntilMs", "mutedAtMs"]).await, json!([true, until, T0 + 10]));
        // An entry that comes after its end: out of the drawer, mute off.
        network.wait(10);
        let now = network.clock.now();
        let ended =
            |extra: Value| with(&json!({ "value": true, "untilMs": now - 1, "atMs": now, "origin": A }), &extra);
        b.push_entry(&format!("{B}:w"), json!({ "drawer": ended(json!({})) })).await;
        b.push_entry(&format!("{B}:m"), json!({ "mute": ended(json!({ "mutedAtMs": now })) })).await;
        assert_eq!(b.view("w", &["drawer"]).await, json!([false]));
        assert_eq!(b.view("m", &["muted"]).await, json!([false]));
        // A drawer-in that the tracker refuses (an Idle card that is read) stays stored and changes nothing.
        network.wait(10);
        let drawer_in = json!({ "value": true, "untilMs": 0, "atMs": network.clock.now(), "origin": A });
        b.push_entry(&format!("{B}:m"), json!({ "drawer": drawer_in })).await;
        assert_eq!(b.view("m", &["drawer"]).await, json!([false]));
    });
}

#[test]
fn a_synced_read_never_hides_a_newer_result_or_a_pending_question_and_a_synced_unread_applies_as_the_action() {
    run(async {
        let network = Network::new();
        let working = [json!({ "id": "done", "state": "working" }), json!({ "id": "ask", "state": "working" })];
        let b = network.add(B, &working);
        network.add(A, &[]);
        b.scan().await;
        b.rows.replace(vec![
            json!({ "id": "done", "completionAtMs": T0 + 500 }),
            json!({ "id": "ask", "state": "waiting", "questionPending": true }),
        ]);
        let is_done = async || b.view("done", &["completionAttention"]).await == json!([true]);
        assert!(is_done().await);
        let push = async |id: &str, state: &str, at_ms: i64| {
            let read = json!({ "read": { "value": state, "atMs": at_ms, "origin": A } });
            b.push_entry(&format!("{B}:{id}"), read).await;
        };
        push("done", "read", T0 + 400).await;
        assert!(is_done().await);
        push("ask", "read", T0 + 900).await;
        assert_eq!(b.view("ask", &["questionAttention"]).await, json!([true]));
        push("done", "read", T0 + 600).await;
        assert!(!is_done().await);
        push("done", "unread", T0 + 700).await;
        assert_eq!(b.view("done", &["manualUnread"]).await, json!([true]));
    });
}

#[test]
fn a_peer_time_is_clamped_to_the_receiver_clock_plus_5_minutes_and_the_same_clamped_entry_is_not_newer_again() {
    run(async {
        let network = Network::new();
        let b = network.add(B, &ids(&["x"]));
        network.add(A, &[]);
        b.scan().await;
        let key = format!("{B}:x");
        b.push_entry(&key, pin(true, T0 + DAY, A)).await;
        assert_eq!(b.pulled().await["entries"][&key], pin(true, T0 + 300_000, A));
        assert_eq!(b.view("x", &["pinned"]).await, json!([true]));
        let changes = b.changes.get();
        network.wait(60_000);
        b.push_entry(&key, pin(true, T0 + DAY, A)).await;
        assert_eq!(b.changes.get(), changes);
        // A local unpin later than the clamp wins.
        network.clock.set(T0 + 400_000);
        b.pin("x", false).await;
        assert_eq!(b.view("x", &["pinned"]).await, json!([false]));
        assert_eq!(b.pulled().await["entries"][&key]["pin"]["value"], false);
    });
}

#[test]
fn sync_off_the_peer_route_answers_409_no_pull_or_apply_the_local_state_stays_and_turning_it_on_pulls() {
    run(async {
        let network = Network::new();
        let a_x = format!("m:{A}:x");
        let a = network.add(A, &ids(&["x"]));
        let b = network.add(B, &ids(&[&a_x, "own"]));
        a.scan().await;
        b.scan().await;
        b.group.is_on.set(false);
        b.marks.pin("own", true).await.unwrap();
        network.wait(10);
        a.pin("x", true).await;
        assert_eq!(*network.posts.borrow(), [(A.to_owned(), B.to_owned(), 409)]);
        assert_eq!(b.push(json!({})).await, off());
        let reply = b.sync.peer_pull(0.0).await;
        assert_eq!((reply.status, reply.body.to_value()), off());
        assert!(b.sync.record("own", Some(SyncMark::Pin { is_pinned: true }), true).await.is_none());
        b.sync.pull(A).await;
        b.scan().await;
        assert_eq!(b.marks.pinned_order(), ["own"]);
        b.group.is_on.set(true);
        b.sync.resume().await;
        b.scan().await;
        // A's real pin order (after the turn-on of A) wins over the order of B at time 0; the pin of B stays.
        assert_eq!(b.marks.pinned_order(), [&*a_x, "own"]);
    });
}

#[test]
fn the_peer_body_is_schema_checked_size_keys_fields_and_origins_of_current_members_only() {
    run(async {
        let is_valid = |body: &Value| BoardBody::of(&Lossless::from(body.clone()), false).is_some();
        let cards = |count: usize| {
            let entries: Value = (0..count)
                .map(|index| (format!("{A}:s{index}"), pin(true, T0, A)))
                .collect::<serde_json::Map<_, _>>()
                .into();
            json!({ "api": 1, "entries": entries })
        };
        assert!(!is_valid(&cards(BOARD_SYNC_MAX_ENTRIES + 1)));
        assert!(is_valid(&cards(BOARD_SYNC_MAX_ENTRIES)));
        let entry = |key: String, entry: Value| json!({ "api": 1, "entries": { key: entry } });
        let value = |group: &str, value: Value| entry(format!("{A}:x"), json!({ group: value }));
        let bad = [
            json!({ "api": 2, "entries": {} }),
            json!({ "api": 1, "entries": {}, "extra": 1 }),
            json!({ "api": 1, "entries": [] }),
            entry("xyz:1".to_owned(), pin(true, T0, A)),
            entry(format!("{A}:m:{B}:x"), pin(true, T0, A)),
            entry(format!("{A}:x"), json!({})),
            value("pin", json!({ "value": true, "atMs": T0, "origin": A, "note": "x" })),
            value("label", json!({ "value": true, "atMs": T0, "origin": A })),
            value("pin", json!({ "value": "yes", "atMs": T0, "origin": A })),
            value("mute", json!({ "value": true, "untilMs": 0, "atMs": T0, "origin": A })),
            value("read", json!({ "value": "seen", "atMs": T0, "origin": A })),
            value("pin", json!({ "value": true, "atMs": -1, "origin": A })),
            json!({ "api": 1, "entries": {},
                "pinOrder": { "value": [format!("{A}:x"), format!("{A}:x")], "atMs": T0, "origin": A } }),
        ];
        for body in bad {
            assert!(!is_valid(&body), "{body}");
        }

        let network = Network::new();
        let folder = temp();
        let file = at(&folder, "board-sync.json");
        let b = network.add_with(B, &ids(&["x"]), &file, &[A, B, C]);
        b.scan().await;
        let key = format!("{B}:x");
        // SYN-034: the pattern reads the value as text, so these pass the shape, but they are no member.
        for origin in [json!(1_234_567_890_123_456_i64), json!([A])] {
            let body = entry(key.clone(), json!({ "pin": { "value": true, "atMs": T0, "origin": origin } }));
            assert!(is_valid(&body));
            assert_eq!(b.push(body).await, invalid());
        }
        assert_eq!(b.push(entry("xyz:1".to_owned(), pin(true, T0, A))).await, invalid());
        // An origin that is not a member (a machine that left) refuses the body.
        assert_eq!(b.push(entry(key.clone(), pin(true, T0, &"d".repeat(16)))).await, invalid());
        assert_eq!(b.push(entry(key.clone(), pin(true, T0, C))).await, taken());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let entries = b.pulled().await["entries"].clone();
        assert_eq!(entries.as_object().unwrap().keys().collect::<Vec<_>>(), [&key]);
        // C leaves: the pull reply and the saved file drop its entries.
        b.group.members.replace(vec![A, B]);
        assert_eq!(b.pulled().await["entries"].get(&key).and_then(|entry| entry.get("pin")), None);
        assert!(!js::stringify(&parse(&file)["entries"]).contains(C));
        assert_eq!(b.push(entry(key, pin(true, T0 + 5, C))).await, invalid());
    });
}

#[test]
fn a_key_for_a_session_that_this_machine_does_not_list_waits_and_applies_when_the_row_appears_also_after_a_restart() {
    run(async {
        let network = Network::new();
        let folder = temp();
        let file = at(&folder, "board-sync.json");
        let b = network.add_with(B, &[], &file, &[A, B]);
        network.add(A, &[]);
        b.scan().await;
        b.push_entry(&format!("{A}:later"), pin(true, T0 + 1, A)).await;
        b.scan().await;
        assert_eq!(parse(&file)["waiting"], json!([format!("{A}:later\npin")]));
        // A new engine with the same file applies it when the row appears.
        let later = format!("m:{A}:later");
        let again = network.add_with(B, &ids(&[&later]), &file, &[A, B]);
        assert_eq!(again.view(&later, &["pinned"]).await, json!([true]));
        assert_eq!(parse(&file)["waiting"], json!([]));
        // Entries that this machine stored more than 30 days ago go at the next save.
        network.wait(31 * DAY);
        again.push_entry(&format!("{A}:new"), pin(true, network.clock.now(), A)).await;
        let saved = parse(&file);
        assert_eq!(saved["entries"].as_object().unwrap().keys().collect::<Vec<_>>(), [&format!("{A}:new")]);
        assert_eq!(saved.get("pinOrder"), None);
    });
}

#[test]
fn a_quiet_sound_update_moves_the_baseline_and_plays_nothing() {
    let mut watcher = SoundWatcher::new(|sound| panic!("{sound:?}"), || true);
    let done = |is_done: bool| row(&json!({ "id": "a", "state": "idle", "completionAttention": is_done }));
    watcher.update([&done(false)], false);
    watcher.update([&done(true)], true);
    watcher.update([&done(true)], false);
}

#[test]
fn a_second_load_during_the_first_read_waits_for_the_records_so_the_first_sync_imports_the_saved_pins() {
    run(async {
        let folder = temp();
        let file = at(&folder, "pending.json");
        let records = json!({ "a": { "seen": 1, "working": 0, "pending": 0, "ack": 0 } });
        let state = json!({ "version": 1, "records": records, "pinnedOrder": ["a"], "persistentUnread": true });
        fs::write(&file, js::stringify(&state)).unwrap();
        let marks = Marks::at(&file);
        let first = marks.tracker.clone();
        let first = tokio::task::spawn_local(async move { first.load().await });
        tokio::task::yield_now().await;
        marks.load().await;
        assert_eq!(marks.pinned_order(), ["a"]);
        first.await.unwrap();
    });
}
