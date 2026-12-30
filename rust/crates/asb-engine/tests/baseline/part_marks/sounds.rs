//! The sounds. The tests that need the server are in the parts with the dashboard.

use std::cell::Cell;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use asb_core::bridge_rows::{BridgeWaits, apply_bridge_waits};
use asb_core::platform::Platform::{self, Linux, Windows};
use asb_engine::sounds::{
    InputChange::{Approval, Both, Question},
    PLAYERS, PlayerProcess, SoundPlayer, SoundPlayerOptions, SoundWatcher, WINDOWS_PLAYER_ARGS, sound_baseline,
    sounds_on,
};
use tokio::io::AsyncWrite;
use tokio::sync::oneshot;

use super::*;

const INPUT: Sound = Sound::Input(Approval);
const DONE_FILE: &str = "opencode_staplebops_01.wav";
const APPROVAL_FILE: &str = "opencode_staplebops_02.wav";
const QUESTION_FILE: &str = "opencode_staplebops_04.wav";
const FAILED_FILE: &str = "opencode_nope_03.wav";

/// `row(fields)`: a row with the ID `a`.
fn sound_row(extra: Value) -> Row {
    row(&with(&json!({ "id": "a" }), &extra))
}

/// The IDs and the sounds that are new after `before`.
fn new_sounds(before: &SoundBaseline, rows: &[Row]) -> Vec<(String, Sound)> {
    sound_events(Some(before), rows).into_iter().map(|event| (event.row_id, event.sound)).collect()
}

fn after(before: &SoundBaseline, rows: &[Row]) -> SoundBaseline {
    let mut baseline = before.clone();
    sound_baseline(&mut baseline, rows);
    baseline
}

fn event(id: &str, sound: Sound) -> (String, Sound) {
    (id.to_owned(), sound)
}

/// A watcher and what it played.
struct Watch {
    watcher: SoundWatcher,
    played: Rc<RefCell<Vec<Sound>>>,
}

impl Watch {
    fn new() -> Self {
        Self::when(|| true)
    }

    fn when(can_play: impl Fn() -> bool + 'static) -> Self {
        let played: Rc<RefCell<Vec<Sound>>> = Rc::default();
        let play = played.clone();
        Self { watcher: SoundWatcher::new(move |sound| play.borrow_mut().push(sound), can_play), played }
    }

    /// The sounds that this update plays.
    fn see(&mut self, rows: &[Row]) -> Vec<Sound> {
        self.watcher.update(rows, false);
        self.played.take()
    }

    fn see_fields(&mut self, rows: &[Value]) -> Vec<Sound> {
        self.see(&rows.iter().cloned().map(sound_row).collect::<Vec<_>>())
    }
}

#[test]
fn sound_marks_follow_the_phone_rules() {
    let sounds = |extra: Value| sounds_of(&sound_row(extra));
    assert_eq!(sounds(json!({ "completionAttention": true })), [Sound::Done]);
    assert_eq!(sounds(json!({ "failedAttention": true })), [Sound::Failed]);
    assert_eq!(sounds(json!({ "questionAttention": true })), [Sound::Input(Question)]);
    assert_eq!(sounds(json!({ "actionRequired": true, "actionAttention": true })), [Sound::Input(Approval)]);
    // A read approval keeps its required action but plays nothing.
    assert_eq!(sounds(json!({ "actionRequired": true, "actionAttention": false })), []);
    assert_eq!(sounds(json!({ "archived": true, "completionAttention": true, "actionAttention": true })), []);
    assert_eq!(sounds(json!({ "nativeAttention": true, "state": "idle" })), [Sound::Done]);
    assert_eq!(sounds(json!({ "nativeAttention": true, "state": "working" })), []);
    for outcome in ["failed", "limit"] {
        let native = json!({ "nativeAttention": true, "state": "idle", "lastOutcome": outcome });
        assert_eq!(sounds(native), [Sound::Failed], "{outcome}");
    }
}

#[test]
fn a_row_missing_from_one_update_keeps_its_baseline_marks() {
    let done = [sound_row(json!({ "completionAttention": true })), sound_row(json!({ "id": "b" }))];
    let skipped = after(&after(&SoundBaseline::new(), &done), &done[1..]);
    assert!(skipped["a"].is_done);
    assert_eq!(new_sounds(&skipped, &done), []);
}

#[test]
fn sound_events_need_a_baseline_and_fire_only_newly_set_marks() {
    let none = SoundBaseline::new();
    let done = [sound_row(json!({ "completionAttention": true }))];
    assert_eq!(sound_events(None, &done), []);
    assert_eq!(new_sounds(&none, &done), [event("a", Sound::Done)]);
    assert_eq!(new_sounds(&after(&none, &done), &done), []);
    let both = [
        sound_row(json!({ "completionAttention": true, "actionAttention": true })),
        sound_row(json!({ "id": "b", "failedAttention": true })),
    ];
    assert_eq!(new_sounds(&after(&none, &done), &both), [event("a", INPUT), event("b", Sound::Failed)]);
    assert_eq!(new_sounds(&none, &[sound_row(json!({ "archived": true, "completionAttention": true }))]), []);
}

#[test]
fn a_second_question_or_approval_sounds_once_when_the_row_stays_in_needs_input() {
    run(async {
        for (tool, sound) in [("AskUserQuestion", Sound::Input(Question)), ("Bash", INPUT)] {
            let marks = Marks::memory();
            let mut watch = Watch::new();
            let mut scan = async |asked_at: Option<i64>, scan_at: i64| {
                let mut thread = json!({ "id": "a", "externalId": "local_a", "provider": "claude-desktop-code",
                    "lifecycleRunning": true, "agentActivityAtMs": scan_at });
                if let Some(at_ms) = asked_at {
                    let wait = json!({ "awaitingPermission": true, "pendingTools": [{ "tool": tool }],
                        "pendingToolAtMs": at_ms });
                    thread = with(&thread, &wait);
                    if tool == "AskUserQuestion" {
                        let question = json!({ "awaitingUserInput": true, "latestUserQuestionAtMs": at_ms });
                        thread = with(&thread, &question);
                    }
                }
                let board = marks.scan_board(built(&[thread], scan_at)).await;
                let sounds = watch.see(&board.threads);
                watch.see(&[]);
                (sounds_of(&board.threads[0]), sounds)
            };
            scan(None, NOW).await;
            assert_eq!(scan(Some(NOW + 1), NOW + 1).await, (vec![sound], vec![sound]), "{tool}");
            assert_eq!(scan(Some(NOW + 1), NOW + 2).await.1, [], "{tool}");
            assert_eq!(scan(Some(NOW + 3), NOW + 3).await, (vec![sound], vec![sound]), "{tool}");
            assert_eq!(scan(Some(NOW + 3), NOW + 4).await.1, [], "{tool}");
            // A newer request can close before an older one, which must not replay.
            assert_eq!(scan(Some(NOW + 1), NOW + 5).await.1, [], "{tool}");
            assert_eq!(scan(Some(NOW + 3), NOW + 6).await.1, [], "{tool}");
        }
    });
}

#[test]
fn a_next_step_ask_that_a_working_turn_hides_and_then_shows_again_sounds_once() {
    let mut watch = Watch::new();
    let mut see = |extra: Value| {
        let ask =
            json!({ "state": "idle", "questionPending": true, "questionAttention": false, "@question": NOW + 1000 });
        watch.see_fields(&[with(&ask, &extra)])
    };
    let question = [Sound::Input(Question)];
    // The row works: the card shows, but no attention and no sound.
    assert_eq!(see(json!({ "state": "working" })), []);
    // The turn ends: the same ask shows again, and its sound plays once.
    assert_eq!(see(json!({ "questionAttention": true })), question);
    // A Working interlude and a second show: the same ask does not play again.
    assert_eq!(see(json!({ "state": "working" })), []);
    assert_eq!(see(json!({ "questionAttention": true })), []);
    // A newer ask plays once, at its own time.
    assert_eq!(see(json!({ "@question": NOW + 6000 })), []);
    assert_eq!(see(json!({ "questionAttention": true, "@question": NOW + 6000 })), question);
}

#[test]
fn a_muted_ask_one_from_before_the_mute_plays_at_the_end_one_that_broke_through_plays_once() {
    let mut watch = Watch::new();
    let muted = json!({ "muted": true, "mutedAtMs": NOW + 1000 });
    watch.see(&[]);
    let mut see = |at_ms: i64, has_attention: bool, extra: &Value| {
        let ask = json!({ "state": "idle", "questionPending": true, "questionAttention": has_attention,
            "@question": at_ms });
        watch.see_fields(&[with(&ask, extra)])
    };
    let question = [Sound::Input(Question)];
    // An ask before the mute sounds, the mute hides it, and it sounds again as new when the mute ends.
    assert_eq!(see(NOW, true, &json!({})), question);
    assert_eq!(see(NOW, false, &muted), []);
    assert_eq!(see(NOW, true, &json!({})), question);
    // An ask after the mute start breaks through once; a Working turn and a second show do not replay it.
    let late = NOW + 6000;
    assert_eq!(see(late, true, &muted), question);
    assert_eq!(see(late, false, &with(&muted, &json!({ "state": "working" }))), []);
    assert_eq!(see(late, true, &muted), []);
}

#[test]
fn a_wait_that_gets_a_timestamp_late_does_not_replay() {
    let mut watch = Watch::new();
    let ask = json!({ "questionPending": true, "questionAttention": true });
    assert_eq!(watch.see_fields(&[json!({})]), []);
    assert_eq!(watch.see_fields(std::slice::from_ref(&ask)), [Sound::Input(Question)]);
    assert_eq!(watch.see_fields(&[with(&ask, &json!({ "@question": NOW }))]), []);
}

#[test]
fn a_usage_limit_stop_plays_failed_once_and_the_reset_plays_nothing() {
    let limit = NOW + 60_000;
    let stopped = |resets_at: i64| {
        [sound_row(json!({ "state": "idle", "lastOutcome": "limit", "failedAttention": true,
            "limitResetsAtMs": resets_at }))]
    };
    let baseline = after(&SoundBaseline::new(), &[sound_row(json!({ "state": "working" }))]);
    assert_eq!(new_sounds(&baseline, &stopped(limit)), [event("a", Sound::Failed)]);
    let during = after(&baseline, &stopped(limit));
    assert_eq!(new_sounds(&during, &stopped(limit)), []);
    assert_eq!(new_sounds(&during, &stopped(0)), []);
    let waiting = [sound_row(json!({ "actionAttention": true, "limitResetsAtMs": limit }))];
    assert_eq!(new_sounds(&SoundBaseline::new(), &waiting), [event("a", INPUT)]);
}

#[test]
fn the_watcher_plays_one_sound_per_update_with_needs_input_first_and_the_first_update_silent() {
    let mut watch = Watch::new();
    let done = |id: &str| json!({ "id": id, "completionAttention": true });
    let failed = |id: &str| json!({ "id": id, "failedAttention": true });
    let question = || json!({ "id": "c", "questionAttention": true });
    assert_eq!(watch.see_fields(&[done("a")]), []);
    assert_eq!(watch.see_fields(&[done("a"), failed("b"), question()]), [Sound::Input(Question)]);
    assert_eq!(watch.see_fields(&[done("a"), failed("b"), question(), done("d"), failed("e")]), [Sound::Failed]);
    assert_eq!(watch.see_fields(&[done("f")]), [Sound::Done]);
    assert_eq!(watch.see_fields(&[done("f")]), []);
}

#[test]
fn question_only_approval_only_both_and_question_plus_done_pick_the_right_sound_file() {
    assert_eq!(Sound::Input(Question).file(), QUESTION_FILE);
    assert_eq!(Sound::Input(Approval).file(), APPROVAL_FILE);
    assert_eq!(Sound::Input(Both).file(), APPROVAL_FILE);
    assert_eq!(Sound::Failed.file(), FAILED_FILE);
    assert_eq!(Sound::Done.file(), DONE_FILE);

    let mut watch = Watch::new();
    let mut files = |rows: &[Value]| watch.see_fields(rows).into_iter().map(Sound::file).collect::<Vec<_>>();
    let question = |at_ms: i64| json!({ "questionPending": true, "questionAttention": true, "@question": at_ms });
    let action = |at_ms: i64| json!({ "actionRequired": true, "actionAttention": true, "@action": at_ms });
    assert_eq!(files(&[json!({})]), Vec::<&str>::new());
    assert_eq!(files(&[question(NOW + 1)]), [QUESTION_FILE]);
    // A new approval while the question stays open, then a new question while the approval stays open.
    assert_eq!(files(&[with(&question(NOW + 1), &action(NOW + 2))]), [APPROVAL_FILE]);
    assert_eq!(files(&[with(&question(NOW + 3), &action(NOW + 2))]), [QUESTION_FILE]);
    // Both new on one row.
    let both = with(&with(&question(NOW + 4), &action(NOW + 4)), &json!({ "id": "b" }));
    assert_eq!(files(&[both]), [APPROVAL_FILE]);
    // A new question on one row and a new approval on another row in one update.
    let two = [json!({ "id": "c", "questionAttention": true }), json!({ "id": "d", "actionAttention": true })];
    assert_eq!(files(&two), [APPROVAL_FILE]);
    let with_done =
        [json!({ "id": "e", "questionAttention": true }), json!({ "id": "f", "completionAttention": true })];
    assert_eq!(files(&with_done), [QUESTION_FILE]);
    assert_eq!(files(&[json!({ "id": "g", "actionAttention": true })]), [APPROVAL_FILE]);

    // `sound_events` gives the change of each row by the rule of the Android app.
    let sounds = |extra: Value| sounds_of(&sound_row(extra));
    assert_eq!(sounds(json!({ "questionAttention": true })), [Sound::Input(Question)]);
    assert_eq!(sounds(json!({ "actionAttention": true })), [Sound::Input(Approval)]);
    assert_eq!(sounds(json!({ "questionAttention": true, "actionAttention": true })), [Sound::Input(Both)]);
}

/// A started process of a made-up system.
struct FakeProcess {
    line: Vec<String>,
    has_input: bool,
    written: Rc<RefCell<String>>,
    is_closed: Rc<Cell<bool>>,
    is_broken: Rc<Cell<bool>>,
    exit: Option<oneshot::Sender<i32>>,
}

struct FakeInput {
    written: Rc<RefCell<String>>,
    is_closed: Rc<Cell<bool>>,
    is_broken: Rc<Cell<bool>>,
}

impl AsyncWrite for FakeInput {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        if self.is_broken.get() {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        self.written.borrow_mut().push_str(std::str::from_utf8(bytes).unwrap());
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl Drop for FakeInput {
    fn drop(&mut self) {
        self.is_closed.set(true);
    }
}

/// A made-up system: the player, the processes that it started, and its log.
struct System {
    player: SoundPlayer,
    processes: Rc<RefCell<Vec<FakeProcess>>>,
    log: Lines,
}

impl System {
    /// A start of a program fails with the error that `failure` gives.
    fn new(platform: Platform, folder: &str, failure: impl Fn(&str) -> Option<io::ErrorKind> + 'static) -> Self {
        let processes: Rc<RefCell<Vec<FakeProcess>>> = Rc::default();
        let log = Lines::default();
        let (started, lines) = (processes.clone(), log.clone());
        let start = move |program: &str, args: &[&str], has_input: bool| {
            let (exit, code) = oneshot::channel();
            let input = FakeInput { written: Rc::default(), is_closed: Rc::default(), is_broken: Rc::default() };
            started.borrow_mut().push(FakeProcess {
                line: [program].iter().chain(args).map(|part| (*part).to_owned()).collect(),
                has_input,
                written: input.written.clone(),
                is_closed: input.is_closed.clone(),
                is_broken: input.is_broken.clone(),
                exit: Some(exit),
            });
            if let Some(kind) = failure(program) {
                return Err(kind.into());
            }
            let input = has_input.then(|| Box::new(input) as Box<dyn AsyncWrite + Unpin>);
            Ok(PlayerProcess { input, exit: Box::pin(async move { code.await.ok() }) })
        };
        let options = SoundPlayerOptions {
            platform,
            folder: folder.to_owned(),
            start: Box::new(start),
            log: Box::new(move |line| lines.push(line)),
        };
        Self { player: SoundPlayer::new(options), processes, log }
    }

    async fn play(&self, sound: Sound) {
        self.player.play(sound);
        settle().await;
    }

    async fn end(&self, index: usize, code: i32) {
        let exit = self.processes.borrow_mut()[index].exit.take().unwrap();
        let _ = exit.send(code);
        settle().await;
    }

    fn count(&self) -> usize {
        self.processes.borrow().len()
    }

    fn lines(&self) -> Vec<Vec<String>> {
        self.processes.borrow().iter().map(|process| process.line.clone()).collect()
    }

    fn written(&self, index: usize) -> String {
        self.processes.borrow()[index].written.borrow().clone()
    }
}

/// The command line of a Linux player.
fn linux_line(program: &str, file: &str) -> Vec<String> {
    let (_, args) = PLAYERS.iter().find(|(name, _)| *name == program).unwrap();
    let mut line: Vec<String> = [program].iter().chain(*args).map(|part| (*part).to_owned()).collect();
    line.push(format!("/sounds/{file}"));
    line
}

#[test]
fn the_player_runs_pw_play_detached_with_the_asb_name_and_the_phone_file_for_each_kind() {
    run(async {
        let system = System::new(Linux, "/sounds/", |_| None);
        for sound in [Sound::Done, INPUT, Sound::Input(Question), Sound::Input(Both), Sound::Failed] {
            system.play(sound).await;
        }
        let files = [DONE_FILE, APPROVAL_FILE, QUESTION_FILE, APPROVAL_FILE, FAILED_FILE];
        assert_eq!(system.lines(), files.map(|file| linux_line("pw-play", file)));
        assert_eq!(
            system.lines()[0][..5],
            ["pw-play", "--media-role", "Notification", "-P", "{ application.name = \"ASB\" }"]
        );
        assert!(!system.processes.borrow()[0].has_input);
        system.end(0, 0).await;
        assert!(system.log.take().is_empty());
        // Only the first failure is a line.
        system.end(1, 3).await;
        system.end(2, 4).await;
        assert_eq!(system.log.take(), ["ASB cannot play a sound: pw-play exited with code 3."]);
    });
}

fn missing(names: &'static [&'static str]) -> impl Fn(&str) -> Option<io::ErrorKind> {
    move |program| names.contains(&program).then_some(io::ErrorKind::NotFound)
}

#[test]
fn the_player_falls_back_to_paplay_and_reports_one_line_when_no_player_exists() {
    run(async {
        let fallback = System::new(Linux, "/sounds/", missing(&["pw-play"]));
        fallback.play(Sound::Done).await;
        fallback.play(Sound::Failed).await;
        let lines =
            [linux_line("pw-play", DONE_FILE), linux_line("paplay", DONE_FILE), linux_line("paplay", FAILED_FILE)];
        assert_eq!(fallback.lines(), lines);
        assert_eq!(lines[1][..3], ["paplay", "--client-name=ASB", "--property=media.role=event"]);
        assert!(fallback.log.take().is_empty());
        let none = System::new(Linux, "/sounds/", missing(&["pw-play", "paplay", "aplay"]));
        none.play(Sound::Done).await;
        none.play(INPUT).await;
        assert_eq!(none.count(), 3);
        assert_eq!(
            none.log.take(),
            [
                "ASB cannot play sounds: install pw-play (PipeWire), paplay (PulseAudio), or aplay (ALSA). Run asb doctor for the command."
            ]
        );
        let refused = System::new(Linux, "/sounds/", |_| Some(io::ErrorKind::PermissionDenied));
        refused.play(Sound::Done).await;
        refused.play(Sound::Done).await;
        assert_eq!(refused.log.take(), ["ASB cannot play a sound. Cannot start pw-play: permission denied"]);
    });
}

#[test]
fn the_player_tries_pw_play_then_paplay_then_aplay_and_keeps_aplay_for_later_sounds() {
    run(async {
        let system = System::new(Linux, "/sounds/", missing(&["pw-play", "paplay"]));
        system.play(Sound::Done).await;
        system.play(Sound::Failed).await;
        let lines = [
            linux_line("pw-play", DONE_FILE),
            linux_line("paplay", DONE_FILE),
            linux_line("aplay", DONE_FILE),
            linux_line("aplay", FAILED_FILE),
        ];
        assert_eq!(system.lines(), lines);
        assert_eq!(lines[2][..2], ["aplay", "-q"]);
        assert!(system.log.take().is_empty());
    });
}

const WINDOWS_FOLDER: &str = "C:\\asb\\assets\\sounds\\";

fn windows_lines(files: &[&str]) -> String {
    files.iter().map(|file| format!("{WINDOWS_FOLDER}{file}\n")).collect()
}

fn windows() -> System {
    System::new(Windows, WINDOWS_FOLDER, |_| None)
}

#[test]
fn the_win32_player_keeps_one_hidden_powershell_and_sends_it_each_path_on_stdin_never_in_the_arguments() {
    run(async {
        let system = windows();
        for sound in [Sound::Done, INPUT, Sound::Input(Question), Sound::Input(Both), Sound::Failed, Sound::Done] {
            system.play(sound).await;
        }
        assert_eq!(system.count(), 1);
        let line = &system.lines()[0];
        assert_eq!(line[0], "powershell.exe");
        assert_eq!(line[1..], WINDOWS_PLAYER_ARGS);
        assert_eq!(WINDOWS_PLAYER_ARGS[..3], ["-NoProfile", "-NonInteractive", "-Command"]);
        let args = WINDOWS_PLAYER_ARGS.join(" ").to_lowercase();
        assert!([".wav", "asb", "sounds"].iter().all(|text| !args.contains(text)));
        assert!(system.processes.borrow()[0].has_input);
        let files = [DONE_FILE, APPROVAL_FILE, QUESTION_FILE, APPROVAL_FILE, FAILED_FILE, DONE_FILE];
        assert_eq!(system.written(0), windows_lines(&files));
        assert!(system.log.take().is_empty());
    });
}

#[test]
fn the_win32_player_closes_its_process_after_5_minutes_with_no_sound_and_the_next_sound_starts_a_new_one() {
    run(async {
        let system = windows();
        let is_closed = |index: usize| system.processes.borrow()[index].is_closed.get();
        system.play(Sound::Done).await;
        sleep_ms(299_000).await;
        system.play(Sound::Done).await;
        // The second sound restarts the idle time.
        sleep_ms(299_000).await;
        settle().await;
        assert!(!is_closed(0));
        sleep_ms(1_001).await;
        settle().await;
        assert!(is_closed(0));
        assert_eq!(system.count(), 1);
        system.play(Sound::Failed).await;
        assert_eq!(system.count(), 2);
        assert_eq!(system.written(1), windows_lines(&[FAILED_FILE]));
        // The first process exits late. That must not touch the second one.
        system.end(0, 0).await;
        system.play(Sound::Done).await;
        assert_eq!((system.count(), system.written(1)), (2, windows_lines(&[FAILED_FILE, DONE_FILE])));
        assert!(system.log.take().is_empty());
    });
}

#[test]
fn the_win32_player_starts_a_new_process_after_an_exit_or_a_stdin_error_and_reports_a_failure_once() {
    run(async {
        let system = windows();
        system.play(Sound::Done).await;
        system.end(0, 0).await;
        system.play(Sound::Done).await;
        assert_eq!((system.count(), system.log.take()), (2, vec![]));
        // The write of the next sound fails, and the sound after it has a new process.
        system.processes.borrow()[1].is_broken.set(true);
        system.play(Sound::Done).await;
        assert_eq!(
            system.log.take(),
            [format!(
                "ASB cannot play a sound with powershell.exe: {}",
                std::io::Error::from(std::io::ErrorKind::BrokenPipe)
            )]
        );
        system.play(Sound::Done).await;
        assert_eq!((system.count(), system.written(2)), (3, windows_lines(&[DONE_FILE])));
        system.end(2, 1).await;
        system.play(Sound::Done).await;
        system.end(3, 2).await;
        assert_eq!((system.count(), system.log.take()), (4, vec![]));

        let failed = windows();
        for index in 0..2 {
            failed.play(Sound::Done).await;
            failed.end(index, 1).await;
        }
        assert_eq!(failed.log.take(), ["ASB cannot play a sound: powershell.exe exited with code 1."]);
    });
}

#[test]
fn the_win32_player_reports_windows_powershell_once_when_it_is_missing() {
    run(async {
        let system = System::new(Windows, WINDOWS_FOLDER, missing(&["powershell.exe"]));
        system.play(Sound::Done).await;
        system.play(Sound::Failed).await;
        assert_eq!(system.count(), 1);
        assert_eq!(system.log.take(), ["ASB cannot play sounds: Windows PowerShell was not found."]);
        let refused = System::new(Windows, WINDOWS_FOLDER, |_| Some(io::ErrorKind::PermissionDenied));
        refused.play(Sound::Done).await;
        refused.play(Sound::Done).await;
        assert_eq!(refused.count(), 2);
        assert_eq!(refused.log.take(), ["ASB cannot play a sound. Cannot start powershell.exe: permission denied"]);
    });
}

/// Real child processes check what a made-up one cannot: the session, the arguments, the missing program, and the end of the input.
#[cfg(target_os = "linux")]
#[test]
fn a_real_player_gets_its_arguments_in_its_own_session_and_ends_with_its_input() {
    use std::os::unix::fs::PermissionsExt;

    use asb_core::platform::Env;
    use asb_engine::sounds::start_player;

    run(async {
        let folder = temp();
        let env: Env = [("PATH".to_owned(), at(&folder, ""))].into_iter().collect();
        let script = |name: &str, body: &str| {
            let file = at(&folder, name);
            // Another test can start a process while this file is open for writing: a new name has no such writer.
            fs::write(format!("{file}.new"), format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(format!("{file}.new"), fs::Permissions::from_mode(0o700)).unwrap();
            fs::rename(format!("{file}.new"), file).unwrap();
        };
        let output = at(&folder, "output");
        script(
            "pw-play",
            &format!("read -r stat < /proc/$$/stat\nprintf '%s\\n' \"$$\" \"$stat\" \"$@\" > '{output}'\nexit 5"),
        );
        let start = async |program: &str, args: &[&str], has_input: bool| {
            // A fork of another test can hold the script open for writing for a moment (ETXTBSY).
            loop {
                match start_player(program, args, has_input, &env) {
                    Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy => tokio::task::yield_now().await,
                    started => return started,
                }
            }
        };
        let process = start("pw-play", &["-P", "{ a = \"b c\" }", "/sounds/x.wav"], false).await.unwrap();
        assert!(process.input.is_none());
        assert_eq!(process.exit.await, Some(5));
        let text = fs::read_to_string(&output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[2..], ["-P", "{ a = \"b c\" }", "/sounds/x.wav"]);
        // The sixth field is the session. A detached process leads its own one.
        assert_eq!(lines[1].rsplit_once(") ").unwrap().1.split(' ').nth(3), Some(lines[0]));

        script("reader", &format!("while read -r line; do printf '%s' \"$line\" > '{output}'; done; exit 0"));
        let mut process = start("reader", &[], true).await.unwrap();
        let mut input = process.input.take().unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut input, b"/sounds/y.wav\n").await.unwrap();
        drop(input);
        assert_eq!(process.exit.await, Some(0));
        assert_eq!(fs::read_to_string(&output).unwrap(), "/sounds/y.wav");

        let missing = start("asb-missing-program", &[], true).await.err().unwrap();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    });
}

/// Runs itself again as the program: a player that waits for more paths must not hold it.
#[cfg(target_os = "linux")]
#[test]
fn a_process_that_played_a_windows_sound_exits_at_once_while_its_player_waits_for_more_paths() {
    use asb_core::platform::current_env;
    use asb_engine::sounds::start_player;

    const IS_PROGRAM: &str = "ASB_SOUND_PROGRAM";
    if std::env::var(IS_PROGRAM).is_ok() {
        let started = Rc::new(Cell::new(0));
        let count = started.clone();
        let start = move |_: &str, _: &[&str], has_input: bool| {
            count.set(count.get() + 1);
            start_player("sh", &["-c", "while read -r line; do :; done"], has_input, &current_env())
        };
        let runtime = asb_engine::runtime().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let player = SoundPlayer::new(SoundPlayerOptions {
                platform: Windows,
                folder: String::new(),
                start: Box::new(start),
                log: Box::new(|line| panic!("{line}")),
            });
            player.play(Sound::Done);
            settle().await;
        });
        return assert_eq!(started.get(), 1);
    }
    let name =
        "part_marks::sounds::a_process_that_played_a_windows_sound_exits_at_once_while_its_player_waits_for_more_paths";
    let mut command = std::process::Command::new("timeout");
    command.arg("10").arg(std::env::current_exe().unwrap()).args(["--exact", name]).env(IS_PROGRAM, "1");
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && text.contains("1 passed"), "{} {text}", output.status);
}

#[test]
fn sounds_on_reads_the_file_at_each_call() {
    let folder = temp();
    let file = at(&folder, "layout.json");
    assert!(sounds_on(&file));
    // Not JSON, no field, and any value but false: on.
    for (text, is_on) in [
        (r#"{"version":1,"columnWidth":240,"sounds":false}"#, false),
        (r#"{"sounds":true}"#, true),
        ("{", true),
        (r#"{"version":1,"columnWidth":240}"#, true),
        (r#"{"sounds":"off"}"#, true),
    ] {
        fs::write(&file, text).unwrap();
        assert_eq!(sounds_on(&file), is_on, "{text}");
    }
}

fn thread_row(state: &str, extra: &Value) -> Value {
    with(&json!({ "id": "a", "state": state, "nativeUnread": null, "completionAtMs": 0 }), extra)
}

#[test]
fn a_muted_session_plays_no_done_or_failed_sound_and_no_needs_input_for_a_question_with_no_time() {
    run(async {
        let ends = [
            thread_row("idle", &json!({ "completionAtMs": 10 })),
            thread_row("idle", &json!({ "completionAtMs": 10, "nativeUnread": true })),
            thread_row("idle", &json!({ "failedAtMs": 10 })),
            thread_row("waiting", &json!({ "questionPending": true })),
        ];
        for end in ends {
            let marks = Marks::memory();
            let mut first = marks.scan_board(board_of(0, &[thread_row("idle", &json!({}))])).await;
            marks.mute(&mut first.threads[0], ALWAYS, NOW).await;
            let working = marks.scan_board(board_of(0, &[thread_row("working", &json!({}))])).await;
            let baseline = after(&SoundBaseline::new(), &working.threads);
            let ended = marks.scan_board(board_of(0, std::slice::from_ref(&end))).await;
            assert_eq!(new_sounds(&baseline, &ended.threads), [], "{end}");
        }
    });
}

#[test]
fn a_timed_muted_session_plays_done_only_for_a_task_that_ends_after_its_end_and_the_rest_only_after_its_end() {
    run(async {
        let until = NOW + HOUR;
        let completed = |at_ms: i64| ("idle", json!({ "completionAtMs": at_ms }));
        let failed = || ("idle", json!({ "failedAtMs": until - 1 }));
        let asked = || ("waiting", json!({ "questionPending": true }));
        let cases = [
            (completed(until - 1), until - 1, None),
            (completed(until - 1), until + 1, None),
            (completed(until), until, Some(Sound::Done)),
            (completed(until + 1), until + 1, Some(Sound::Done)),
            (failed(), until - 1, None),
            (failed(), until, Some(Sound::Failed)),
            (asked(), until - 1, None),
            (asked(), until, Some(Sound::Input(Question))),
        ];
        for ((state, extra), at_ms, sound) in cases {
            let marks = Marks::memory();
            let mut first = marks.scan_board(board_of(NOW, &[thread_row("idle", &json!({}))])).await;
            marks.mute(&mut first.threads[0], Some(until), NOW).await;
            let working = marks.scan_board(board_of(NOW, &[thread_row("working", &json!({}))])).await;
            let baseline = after(&SoundBaseline::new(), &working.threads);
            let ended = marks.scan_board(board_of(at_ms, &[thread_row(state, &extra)])).await;
            let sounds: Vec<Sound> =
                new_sounds(&baseline, &ended.threads).into_iter().map(|(_, sound)| sound).collect();
            assert_eq!(sounds, Vec::from_iter(sound), "{extra} {at_ms}");
        }
    });
}

#[test]
fn the_watcher_plays_nothing_for_a_question_with_no_time_during_a_timed_mute_and_needs_input_once_after_its_end() {
    run(async {
        let until = NOW + HOUR;
        let marks = Marks::memory();
        let mut watch = Watch::new();
        let asked = |at_ms: i64| board_of(at_ms, &[thread_row("waiting", &json!({ "questionPending": true }))]);
        let names = ["muted", "questionAttention"];
        let mut before = marks.scan_board(asked(NOW)).await;
        assert_eq!(fields(&before.threads[0], &["questionAttention"]), json!([true]));
        assert_eq!(watch.see(&before.threads), []);
        marks.mute(&mut before.threads[0], Some(until), NOW).await;
        let during = marks.scan_board(asked(NOW + 10)).await;
        assert_eq!(fields(&during.threads[0], &names), json!([true, false]));
        assert_eq!(watch.see(&during.threads), []);
        let after = marks.scan_board(asked(until)).await;
        assert_eq!(fields(&after.threads[0], &names), json!([false, true]));
        assert_eq!(watch.see(&after.threads), [Sound::Input(Question)]);
    });
}

#[test]
fn the_watcher_plays_needs_input_once_for_a_question_or_request_of_a_muted_session_and_nothing_again_at_the_end() {
    run(async {
        let until = NOW + HOUR;
        let thread = |extra: Value| {
            let base = json!({ "id": "a", "externalId": "local_a", "provider": "claude-desktop-code",
                "nativeUnread": null });
            with(&base, &extra)
        };
        for (tool, requested_at) in [("AskUserQuestion", NOW + 10), ("Bash", NOW - 10), ("Bash", NOW + 10)] {
            let is_question = tool == "AskUserQuestion";
            let request = thread(json!({ "lifecycleRunning": true, "agentActivityAtMs": requested_at,
                "awaitingPermission": true, "pendingToolCount": 1, "pendingTools": [{ "tool": tool }],
                "pendingToolAtMs": requested_at, "awaitingUserInput": is_question,
                "latestUserQuestionAtMs": if is_question { requested_at } else { 0 } }));
            let marks = Marks::memory();
            let mut watch = Watch::new();
            let first = if requested_at < NOW { request.clone() } else { thread(json!({})) };
            let mut before = marks.scan_board(built(&[first], NOW)).await;
            watch.see(&before.threads);
            marks.mute(&mut before.threads[0], Some(until), NOW).await;
            let during = marks.scan_board(built(std::slice::from_ref(&request), NOW + 20)).await;
            let sound = Sound::Input(if is_question { Question } else { Approval });
            let expected = Vec::from_iter((requested_at > NOW).then_some(sound));
            assert_eq!(watch.see(&during.threads), expected, "{tool} {requested_at}");
            if requested_at > NOW {
                let after = marks.scan_board(built(&[request], until)).await;
                assert_eq!(watch.see(&after.threads), [], "{tool}");
            }
        }
    });
}

#[test]
fn a_next_task_discard_on_an_idle_session_plays_no_done_sound_but_still_plays_failed() {
    run(async {
        let cases = [
            (json!({ "completionAtMs": 10 }), None),
            (json!({ "completionAtMs": 10, "nativeUnread": true }), None),
            (json!({ "failedAtMs": 10, "lastOutcome": "failed" }), Some(event("a", Sound::Failed))),
        ];
        for (extra, sound) in cases {
            for state in ["working", "idle"] {
                let marks = Marks::memory();
                let mut first = marks.scan_board(board_of(0, &[thread_row("idle", &json!({}))])).await;
                marks.discard(&mut first.threads[0], true, true).await.unwrap();
                let seen = marks.scan_board(board_of(0, &[thread_row(state, &json!({}))])).await;
                let baseline = after(&SoundBaseline::new(), &seen.threads);
                let ended = marks.scan_board(board_of(0, &[thread_row("idle", &extra)])).await;
                assert_eq!(new_sounds(&baseline, &ended.threads), Vec::from_iter(sound.clone()), "{extra} {state}");
            }
        }
    });
}

#[test]
fn a_watcher_that_cannot_play_moves_its_baseline_and_plays_only_new_events_later() {
    let is_open = Rc::new(Cell::new(false));
    let switch = is_open.clone();
    let mut watch = Watch::when(move || switch.get());
    let done = json!({ "completionAttention": true });
    assert_eq!(watch.see(&[]), []);
    assert_eq!(watch.see_fields(std::slice::from_ref(&done)), []);
    is_open.set(true);
    assert_eq!(watch.see_fields(std::slice::from_ref(&done)), []);
    assert_eq!(watch.see_fields(&[done, json!({ "id": "b", "failedAttention": true })]), [Sound::Failed]);
}

#[test]
fn the_first_rows_of_a_member_machine_are_its_baseline_and_its_later_rows_play() {
    let mut watch = Watch::new();
    let own = json!({ "id": "own" });
    let member = json!({ "id": "m:b:1", "remote": true, "machineId": "b", "completionAttention": true });
    let later = json!({ "id": "m:b:2", "remote": true, "machineId": "b", "questionAttention": true });
    assert_eq!(watch.see_fields(std::slice::from_ref(&own)), []);
    assert_eq!(watch.see_fields(&[own.clone(), member.clone()]), []);
    assert_eq!(watch.see_fields(&[own, member, later]), [Sound::Input(Question)]);
}

#[test]
fn drawer_and_mute_expiry_restore_the_same_attention_and_play_each_sound_once() {
    run(async {
        let cases = [
            (json!({ "state": "waiting", "questionPending": true, "@question": NOW - 1 }), Sound::Input(Question)),
            (json!({ "state": "waiting", "actionRequired": true, "@action": NOW - 1 }), INPUT),
            (json!({ "nativeUnread": true }), Sound::Done),
            (json!({ "nativeUnread": true, "lastOutcome": "failed" }), Sound::Failed),
        ];
        for (extra, sound) in cases {
            for is_mute in [false, true] {
                let marks = Marks::memory();
                let mut watch = Watch::new();
                let mut scan = async |at_ms: i64| {
                    let mut board = marks.scan_board(board_of(at_ms, &[thread_row("idle", &extra)])).await;
                    let played = watch.see(&board.threads);
                    (board.threads.remove(0), played)
                };
                let (mut before, played) = scan(NOW).await;
                assert_eq!((sounds_of(&before), played), (vec![sound], vec![]), "{extra}");
                let until = Some(NOW + HOUR);
                if is_mute {
                    marks.mute(&mut before, until, NOW).await;
                } else {
                    marks.drawer_at(&mut before, until, NOW).await.unwrap();
                }
                let (hidden, played) = scan(NOW + 1).await;
                assert_eq!((sounds_of(&hidden), played), (vec![], vec![]), "{extra} {is_mute}");
                let (back, played) = scan(NOW + HOUR).await;
                assert_eq!((sounds_of(&back), played), (vec![sound], vec![sound]), "{extra} {is_mute}");
                assert_eq!(scan(NOW + HOUR + 1).await.1, [], "{extra} {is_mute}");
            }
        }
    });
}

/// A phone hold and a wait of ASB Bridge make the same change to the thread.
#[test]
fn a_bridge_approval_wait_gives_a_waiting_codex_row_and_one_input_sound() {
    run(async {
        let fields_of_thread = json!({ "id": "codex-row", "externalId": "codex-key", "provider": "codex-cli", "source": "cli",
            "lifecycleRunning": true, "updatedAtMs": NOW - 10_000, "latestLifecycleAtMs": NOW - 10_000,
            "agentStartedAtMs": NOW - 10_000 });
        let marks = Marks::memory();
        let mut watch = Watch::new();
        let mut scan = async |has_approval: bool| {
            let mut thread = thread(&fields_of_thread);
            if has_approval {
                let waits = BridgeWaits { approvals: 1, approval_at_ms: NOW as f64, ..BridgeWaits::default() };
                apply_bridge_waits(&mut thread, &waits);
            }
            let mut board = marks.scan_board(built_of(&vec![Arc::new(thread)], NOW)).await;
            let played = watch.see(&board.threads);
            (board.threads.remove(0), played)
        };
        let (baseline, _) = scan(false).await;
        assert_eq!(fields(&baseline, &["state"]), json!(["working"]));
        let (waiting, played) = scan(true).await;
        assert_eq!(
            fields(&waiting, &["state", "pending", "actionRequired", "actionAttention"]),
            json!(["waiting", true, true, true])
        );
        assert_eq!(waiting.hidden.action_at_ms, NOW as f64);
        assert_eq!(played, [INPUT]);
        let (ended, played) = scan(false).await;
        assert_eq!((json!(ended), played), (json!(baseline), vec![]));
    });
}

#[test]
fn a_turn_that_ends_under_a_live_pi_record_raises_one_done_and_one_sound_and_a_stale_record_raises_none() {
    run(async {
        let marks = Marks::memory();
        let mut watch = Watch::new();
        let mut scan = async |live: Value, scan_at: i64| {
            let base = |id: &str| json!({ "id": id, "externalId": id, "provider": "pi" });
            let board = marks.scan_board(built(&[with(&base("live"), &live), base("stale")], scan_at)).await;
            let played = watch.see(&board.threads);
            (find(&board, "live").clone(), find(&board, "stale").clone(), played)
        };
        let working = json!({ "piStatus": { "state": "working", "reason": "" }, "lifecycleRunning": true,
            "agentStartedAtMs": NOW - 10_000, "agentActivityAtMs": NOW - 10_000 });
        let done = || {
            json!({ "piStatus": { "state": "idle", "reason": "The last task ended." }, "lifecycleRunning": false,
                "latestLifecycleKind": "task_complete", "latestLifecycleAtMs": NOW + 500,
                "latestAgentFinalAtMs": NOW + 500 })
        };
        let (live, stale, _) = scan(working, NOW).await;
        assert_eq!([live.text(key::STATE), stale.text(key::STATE)], ["working", "unknown"]);
        let (live, stale, played) = scan(done(), NOW + 1000).await;
        assert_eq!(
            fields(&live, &["state", "reason", "completionAttention", "pending"]),
            json!(["idle", "The last task ended.", true, true])
        );
        assert_eq!(fields(&stale, &["state", "pending"]), json!(["unknown", false]));
        assert_eq!((sounds_of(&stale), played), (vec![], vec![Sound::Done]));
        assert_eq!(scan(done(), NOW + 2000).await.2, []);
    });
}
