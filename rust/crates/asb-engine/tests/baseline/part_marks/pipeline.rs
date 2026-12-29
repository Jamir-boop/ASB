//! The order of the steps of one load of the board (`src/switchboard.mjs:2035` to `2071`): the marks, the phone requests, the sounds, the board sync, and the
//! quiet sounds. Part 2C has the load itself.

use std::collections::HashSet;

use asb_core::requests::RequestKind;
use asb_engine::board_sync::{BoardReply, BoardSync, BoardSyncOptions, MemberCall, SyncGroup};
use asb_engine::questions::{RequestStore, SOCKET_GRACE};
use asb_engine::sounds::{InputChange, SoundWatcher};
use asb_engine::usage::LocalFuture;

use super::*;

/// A group of `A` (this machine) and `B`, which is offline.
struct Pair;

impl SyncGroup for Pair {
    fn self_id(&self) -> String {
        A.to_owned()
    }

    fn member_ids(&self) -> HashSet<String> {
        [A, B].map(str::to_owned).into()
    }

    fn is_board_sync_on(&self) -> bool {
        true
    }

    fn online_members(&self) -> Vec<String> {
        Vec::new()
    }

    fn fetch_member(&self, _: &str, _: &str, _: MemberCall) -> LocalFuture<Option<BoardReply>> {
        Box::pin(async { None })
    }
}

struct Engine {
    marks: Marks,
    requests: RequestStore,
    sync: BoardSync,
    watcher: SoundWatcher,
    played: Rc<RefCell<Vec<Sound>>>,
}

impl Engine {
    fn new() -> Self {
        let marks = Marks::memory();
        let sync = BoardSync::new(BoardSyncOptions {
            file: String::new(),
            tracker: marks.tracker.clone(),
            group: Rc::new(Pair),
            now: marks.clock.clock(),
            on_change: Box::new(|| {}),
            log: Box::new(|line| panic!("{line}")),
        });
        let played: Rc<RefCell<Vec<Sound>>> = Rc::default();
        let play = played.clone();
        let watcher = SoundWatcher::new(move |sound| play.borrow_mut().push(sound), || true);
        Self { requests: RequestStore::new(marks.clock.clock(), SOCKET_GRACE), marks, sync, watcher, played }
    }

    /// One load of this row, and the sounds that it plays.
    async fn load(&mut self, extra: Value) -> (Board, Vec<Sound>) {
        let now = self.marks.clock.now();
        let base = json!({ "id": "one", "externalId": "one", "provider": "antigravity", "nativeUnread": null,
            "completionAtMs": 0 });
        let mut board = board_of(now, &[with(&base, &extra)]);
        self.marks.observe(&mut board, Some(&Pair.member_ids())).await;
        let asks = |row: &&Row| row.text(key::STATE) == "waiting" && row.flag(key::QUESTION_PENDING);
        let asking = board.threads.iter().filter(asks).map(|row| row.text(key::EXTERNAL_ID)).collect();
        self.requests.reconcile("antigravity", RequestKind::Question, &asking, &HashSet::new());
        self.hear(&board, false);
        if self.sync.scan(&mut board).await {
            for row in &mut board.threads {
                self.marks.apply(row, now as f64);
            }
            board.pinned_order = Some(self.marks.pinned_order());
            self.hear(&board, true);
        }
        (board, self.played.take())
    }

    fn hear(&mut self, board: &Board, is_quiet: bool) {
        // The sound baseline keeps the marks of the rows of an offline member, so its return plays only what is new.
        self.watcher.update(board.threads.iter().filter(|row| !row.hidden.offline_member), is_quiet);
    }

    async fn push(&self, entry: Value) {
        let body = json!({ "api": 1, "entries": { format!("{A}:one"): entry } });
        assert_eq!(self.sync.peer_push(&Lossless::from(body), B).await.status, 200);
    }
}

#[test]
fn one_load_marks_the_rows_closes_the_answered_requests_plays_the_sound_and_then_applies_the_board_sync() {
    run(async {
        let mut engine = Engine::new();
        assert_eq!(engine.load(json!({ "state": "working" })).await.1, []);
        let questions = Lossless::from(json!([{ "question": "Go?", "options": [{ "label": "Yes" }] }]));
        let request = engine.requests.open("antigravity", "one", Some(&questions), None).unwrap();
        let asked = json!({ "state": "waiting", "questionPending": true, "@question": NOW });
        let (board, played) = engine.load(asked.clone()).await;
        assert_eq!(fields(&board.threads[0], &["questionAttention", "pending"]), json!([true, true]));
        assert_eq!(played, [Sound::Input(InputChange::Question)]);
        assert_eq!(engine.requests.open_requests()[0].request_id, request);
        // The task ended, and the other machine had muted the row: the sound comes first, then the mute hides the row.
        engine.marks.clock.set(NOW + 1000);
        let mute = json!({ "value": true, "untilMs": 0, "mutedAtMs": NOW + 900, "atMs": NOW + 900, "origin": B });
        let pin = json!({ "value": true, "atMs": NOW + 900, "origin": B });
        engine.push(json!({ "mute": mute, "pin": pin })).await;
        let done = json!({ "state": "idle", "completionAtMs": NOW + 500 });
        let (board, played) = engine.load(done.clone()).await;
        assert_eq!(played, [Sound::Done]);
        assert_eq!(
            fields(&board.threads[0], &["muted", "pinned", "unread", "pending"]),
            json!([true, true, false, false])
        );
        assert_eq!(pins_of(&board), ["one"]);
        // The PC answered the question: its request is closed.
        assert!(engine.requests.open_requests().is_empty());
        // A synced change plays nothing, also not at the next load.
        engine.marks.clock.set(NOW + 2000);
        let off = json!({ "value": false, "untilMs": 0, "mutedAtMs": 0, "atMs": NOW + 1900, "origin": B });
        engine.push(json!({ "mute": off })).await;
        let (board, played) = engine.load(done.clone()).await;
        assert_eq!(fields(&board.threads[0], &["muted", "completionAttention"]), json!([false, true]));
        assert_eq!(played, []);
        assert_eq!(engine.load(done).await.1, []);
    });
}
