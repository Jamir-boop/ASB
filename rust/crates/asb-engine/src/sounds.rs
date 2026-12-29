//! The sounds of the PC for Done, Needs input, and Failed (`src/asb-sounds.mjs`), a port of android/.../notify/Events.kt, so the PC plays the same events
//! as the phone.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::process::Stdio;
use std::rc::{Rc, Weak};
use std::time::Duration;

use asb_core::js;
use asb_core::platform::{Env, Platform};
use asb_core::process::{ignored_output, start_with};
use asb_core::resume::detach;
use asb_core::row::{Row, key};
use asb_core::runtime_text::{call_message, read_text, spawn_message};
use serde_json::Value;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::{JoinSet, spawn_local};

use crate::questions::timer;
use crate::status::or;
use crate::usage::LocalFuture;

/// What changed for a chat that needs the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum InputChange {
    Approval,
    Question,
    Both,
}

/// The kinds in the order of their rank.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sound {
    Done,
    Failed,
    Input(InputChange),
}

impl Sound {
    /// The name of its file in `assets/sounds`.
    pub fn file(self) -> &'static str {
        match self {
            Self::Done => "opencode_staplebops_01.wav",
            Self::Failed => "opencode_nope_03.wav",
            Self::Input(InputChange::Question) => "opencode_staplebops_04.wav",
            Self::Input(_) => "opencode_staplebops_02.wav",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SoundEvent {
    pub row_id: String,
    pub sound: Sound,
}

/// What a row asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SoundMark {
    pub is_done: bool,
    pub is_failed: bool,
    pub has_question: bool,
    pub has_action: bool,
    pub question_at_ms: Option<f64>,
    pub action_at_ms: Option<f64>,
    /// The time of the ask that already showed its attention: the same ask shows again after a Working turn with no new sound.
    pub asked_at_ms: Option<f64>,
}

impl SoundMark {
    fn of(row: &Row) -> Self {
        let is_active = !row.flag(key::ARCHIVED);
        // A Codex chat with native read state shows its result only as native attention; the outcome says which sound.
        let is_native = row.flag(key::NATIVE_ATTENTION) && row.text(key::STATE) == "idle";
        let is_native_failed = is_native && matches!(row.text(key::LAST_OUTCOME), "failed" | "limit");
        let (question, action) = (row.flag(key::QUESTION_ATTENTION), row.flag(key::ACTION_ATTENTION));
        let at = |is_there: bool, at_ms: f64| is_there.then_some(at_ms);
        Self {
            is_done: is_active && (row.flag(key::COMPLETION_ATTENTION) || is_native && !is_native_failed),
            is_failed: is_active && (row.flag(key::FAILED_ATTENTION) || is_native_failed),
            has_question: is_active && question,
            has_action: is_active && action,
            question_at_ms: at(row.flag(key::QUESTION_PENDING) || question, row.hidden.question_at_ms),
            action_at_ms: at(row.flag(key::ACTION_REQUIRED) || action, row.hidden.action_at_ms),
            asked_at_ms: at(is_active && question, or(row.hidden.question_at_ms, 1.0)),
        }
    }

    /// The mark after `old`, which shows what already had its sound.
    fn after(self, old: Option<&Self>, row: &Row) -> Self {
        let latest = |at_ms: Option<f64>, old_ms: Option<f64>| at_ms.map(|at_ms| at_ms.max(old_ms.unwrap_or(0.0)));
        let old = old.copied().unwrap_or_default();
        let old_ask = old.asked_at_ms.unwrap_or(0.0);
        // An ask that the drawer or a mute hides plays again at take-out or at the end, as on the phone. An ask that a Working turn
        // hides, or one that broke through the mute (newer than its start), already played and keeps its mark.
        let is_hidden = row.flag(key::DRAWER) || row.flag(key::MUTED) && old_ask <= row.ms(key::MUTED_AT_MS);
        let asked_at = self.asked_at_ms.unwrap_or(0.0).max(if is_hidden { 0.0 } else { old_ask });
        Self {
            question_at_ms: latest(self.question_at_ms, old.question_at_ms),
            action_at_ms: latest(self.action_at_ms, old.action_at_ms),
            asked_at_ms: Some(asked_at).filter(|at_ms| *at_ms != 0.0),
            ..self
        }
    }
}

/// The marks of the rows by their IDs, from the last update.
pub type SoundBaseline = HashMap<String, SoundMark>;

/// Do not replay an older pending request, or treat a late timestamp for the same request as a new one.
fn is_newer_start(at_ms: Option<f64>, before_ms: Option<f64>) -> bool {
    before_ms != Some(0.0) && at_ms.unwrap_or(0.0) > before_ms.unwrap_or(0.0)
}

/// What is new in the rows. There is nothing new before the first baseline.
pub fn sound_events<'a>(baseline: Option<&SoundBaseline>, rows: impl IntoIterator<Item = &'a Row>) -> Vec<SoundEvent> {
    let Some(baseline) = baseline else { return Vec::new() };
    let mut events = Vec::new();
    for row in rows {
        let old = baseline.get(row.text(key::ID)).copied().unwrap_or_default();
        let mark = SoundMark::of(row);
        let has_new_action =
            mark.has_action && (!old.has_action || is_newer_start(mark.action_at_ms, old.action_at_ms));
        // A question with a time that comes back after a Working turn is the same open ask: it asked once, and the mark says so.
        // A question with no time keeps the old rule (a timed mute plays it once after its end).
        let is_same_ask = mark.question_at_ms > Some(0.0)
            && old.asked_at_ms.is_some()
            && !is_newer_start(mark.question_at_ms, old.asked_at_ms);
        let has_new_question = mark.has_question
            && !is_same_ask
            && (!old.has_question || is_newer_start(mark.question_at_ms, old.question_at_ms));
        let input = match (has_new_action, has_new_question) {
            (true, true) => Some(InputChange::Both),
            (true, false) => Some(InputChange::Approval),
            (false, true) => Some(InputChange::Question),
            (false, false) => None,
        };
        let failed = (mark.is_failed && !old.is_failed).then_some(Sound::Failed);
        let done = (mark.is_done && !old.is_done).then_some(Sound::Done);
        let sounds = [input.map(Sound::Input), failed, done].into_iter().flatten();
        events.extend(sounds.map(|sound| SoundEvent { row_id: row.text(key::ID).to_owned(), sound }));
    }
    events
}

/// Rows missing from one update keep their marks, so a skipped scan cannot replay a request.
pub fn sound_baseline<'a>(baseline: &mut SoundBaseline, rows: impl IntoIterator<Item = &'a Row>) {
    // A member can send two rows with one ID: each takes the old mark from before this update, and the last one stays.
    let mark = |row: &Row| {
        let id = row.text(key::ID);
        (id.to_owned(), SoundMark::of(row).after(baseline.get(id), row))
    };
    let marks: Vec<_> = rows.into_iter().map(mark).collect();
    baseline.extend(marks);
}

/// Preferences > Appearance > Sounds saves `sounds: false` in the board's layout.json. Missing, unreadable, or any other value: on.
pub fn sounds_on(layout_file: &str) -> bool {
    let layout = read_text(layout_file).ok().and_then(|text| js::parse(&text).ok());
    layout.is_none_or(|layout| layout["sounds"] != Value::Bool(false))
}

/// Plays at most one sound for each update of the board: Needs input (approval before question), then Failed, then Done.
pub struct SoundWatcher {
    play: Box<dyn Fn(Sound)>,
    can_play: Box<dyn Fn() -> bool>,
    baseline: Option<SoundBaseline>,
    /// A member's rows can first arrive after the first update; they are its baseline, not new events.
    machines: HashSet<String>,
}

impl SoundWatcher {
    pub fn new(play: impl Fn(Sound) + 'static, can_play: impl Fn() -> bool + 'static) -> Self {
        Self { play: Box::new(play), can_play: Box::new(can_play), baseline: None, machines: HashSet::new() }
    }

    /// The baseline moves even when `can_play` is false, so a board that opens later hears only new events. `is_quiet`: the baseline takes the rows with
    /// no sound (a board sync change is not a new event).
    pub fn update<'a>(&mut self, rows: impl IntoIterator<Item = &'a Row>, is_quiet: bool) {
        let rows: Vec<&Row> = rows.into_iter().collect();
        let is_known = |row: &&Row| !row.flag(key::REMOTE) || self.machines.contains(row.text(key::MACHINE_ID));
        let events = sound_events(self.baseline.as_ref(), rows.iter().copied().filter(is_known));
        let sound = events.iter().map(|event| event.sound).reduce(|first, second| match (first, second) {
            (Sound::Input(first), Sound::Input(second)) if first != second => Sound::Input(InputChange::Both),
            _ => first.max(second),
        });
        sound_baseline(self.baseline.get_or_insert_default(), rows.iter().copied());
        let remote = rows.iter().filter(|row| row.flag(key::REMOTE));
        self.machines.extend(remote.map(|row| row.text(key::MACHINE_ID).to_owned()));
        if let Some(sound) = sound
            && !is_quiet
            && (self.can_play)()
        {
            (self.play)(sound);
        }
    }
}

/// The Linux players in the order of their use: the program and its arguments before the file. `asb doctor` looks for them too.
pub const PLAYERS: [(&str, &[&str]); 3] = [
    ("pw-play", &["--media-role", "Notification", "-P", "{ application.name = \"ASB\" }"]),
    ("paplay", &["--client-name=ASB", "--property=media.role=event"]),
    ("aplay", &["-q"]),
];

const POWERSHELL: &str = "powershell.exe";
/// Windows Media.SoundPlayer plays the PCM WAV files. A new powershell.exe costs about 280 ms for each sound, so one hidden process
/// reads one WAV path per line from stdin and plays each with PlaySync, in order. The path is data on stdin, never in the command text.
/// The script reads UTF-8 bytes from the stdin handle, because the console code page would change a path with non-ASCII letters.
/// A bad line or a missing file only skips that sound, and `exit 0` keeps the failed last sound from giving the exit code 1.
pub const WINDOWS_PLAYER_ARGS: [&str; 4] = [
    "-NoProfile",
    "-NonInteractive",
    "-Command",
    concat!(
        "$r=New-Object IO.StreamReader([Console]::OpenStandardInput(),[Text.Encoding]::UTF8);",
        "while($null -ne ($p=$r.ReadLine())){try{if($p){(New-Object Media.SoundPlayer $p).PlaySync()}}catch{}};exit 0"
    ),
];
const WINDOWS_IDLE: Duration = Duration::from_secs(5 * 60);

/// A player that runs.
pub struct PlayerProcess {
    /// Only the Windows player has one. The process ends when its input closes.
    pub input: Option<Box<dyn AsyncWrite + Unpin>>,
    /// The exit code; `None` when a signal ended the process.
    pub exit: LocalFuture<Option<i32>>,
}

/// Starts a program with these arguments, and with an input or without one: `start_player` outside tests.
pub type StartPlayer = Box<dyn Fn(&str, &[&str], bool) -> io::Result<PlayerProcess>>;

/// `spawn` with `detached: true` and `stdio: 'ignore'`, or for a player with an input with `windowsHide: true`. Nobody waits for the process: a sound goes
/// on when ASB ends.
pub fn start_player(program: &str, args: &[&str], has_input: bool, env: &Env) -> io::Result<PlayerProcess> {
    let mut command = Command::new(program);
    command.args(args).env_clear().envs(env).stdout(ignored_output()?).stderr(ignored_output()?);
    command.stdin(if has_input { Stdio::piped() } else { Stdio::null() });
    if !has_input {
        detach(command.as_std_mut());
    }
    #[cfg(windows)]
    if has_input {
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = start_with(&mut command, Command::as_std_mut, Command::spawn)?;
    let input = child.stdin.take().map(|input| Box::new(input) as Box<dyn AsyncWrite + Unpin>);
    let exit = Box::pin(async move { child.wait().await.ok().and_then(|status| status.code()) });
    Ok(PlayerProcess { input, exit })
}

pub struct SoundPlayerOptions {
    pub platform: Platform,
    /// The folder of the sound files, with a separator at its end.
    pub folder: String,
    pub start: StartPlayer,
    /// `program::log_error`, apart from tests.
    pub log: Box<dyn Fn(&str)>,
}

/// The hidden Windows process that plays each sound.
struct WindowsPlayer {
    number: u64,
    files: UnboundedSender<String>,
    /// After 5 minutes with no sound, ASB closes the process, and the next sound starts a new one.
    _idle: JoinSet<()>,
}

#[derive(Default)]
struct PlayerState {
    has_reported: bool,
    /// The index of the Linux player to use.
    player: usize,
    windows: Option<WindowsPlayer>,
    windows_starts: u64,
    has_no_powershell: bool,
}

struct Player {
    options: SoundPlayerOptions,
    state: RefCell<PlayerState>,
}

/// The player never blocks and never stops the engine. A clone is the same player.
#[derive(Clone)]
pub struct SoundPlayer(Rc<Player>);

impl SoundPlayer {
    pub fn new(options: SoundPlayerOptions) -> Self {
        Self(Rc::new(Player { options, state: RefCell::default() }))
    }

    pub fn play(&self, sound: Sound) {
        let file = format!("{}{}", self.0.options.folder, sound.file());
        if self.0.options.platform.is_windows() { self.0.play_windows(&file) } else { self.0.play_linux(&file) }
    }
}

impl Player {
    /// One line in the whole life of the player.
    fn report(&self, message: &str) {
        if !std::mem::replace(&mut self.state.borrow_mut().has_reported, true) {
            (self.options.log)(message);
        }
    }

    fn report_exit(&self, program: &str, code: Option<i32>) {
        if let Some(code) = code.filter(|code| *code != 0) {
            self.report(&format!("ASB cannot play a sound: {program} exited with code {code}."));
        }
    }

    fn report_start(&self, program: &str, error: &io::Error) {
        self.report(&format!("ASB cannot play a sound with {program}: {}", spawn_message(error, program)));
    }

    /// It falls back to paplay when pw-play is missing, then to aplay, and keeps the one that is there.
    fn play_linux(self: &Rc<Self>, file: &str) {
        loop {
            let index = self.state.borrow().player;
            let Some((program, args)) = PLAYERS.get(index) else { return };
            let args: Vec<&str> = args.iter().copied().chain([file]).collect();
            match (self.options.start)(program, &args, false) {
                Ok(process) => {
                    let player = self.clone();
                    spawn_local(async move { player.report_exit(program, process.exit.await) });
                    return;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => self.state.borrow_mut().player += 1,
                Err(error) => return self.report_start(program, &error),
            }
            if index + 1 == PLAYERS.len() {
                self.report("ASB cannot play sounds: install pw-play (PipeWire), paplay (PulseAudio), or aplay (ALSA). Run asb doctor for the command.");
            }
        }
    }

    fn play_windows(self: &Rc<Self>, file: &str) {
        if self.state.borrow().has_no_powershell {
            return;
        }
        let running = self.state.borrow_mut().windows.take();
        let (number, files) = match running {
            Some(player) => (player.number, player.files),
            None => match self.start_windows() {
                Ok(started) => started,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.state.borrow_mut().has_no_powershell = true;
                    return self.report("ASB cannot play sounds: Windows PowerShell was not found.");
                }
                Err(error) => return self.report_start(POWERSHELL, &error),
            },
        };
        // The task that writes ends only after `drop_windows`.
        let _ = files.send(format!("{file}\n"));
        let player = Rc::downgrade(self);
        let idle = timer(WINDOWS_IDLE, move || drop_windows(&player, number));
        self.state.borrow_mut().windows = Some(WindowsPlayer { number, files, _idle: idle });
    }

    fn start_windows(self: &Rc<Self>) -> io::Result<(u64, UnboundedSender<String>)> {
        let process = (self.options.start)(POWERSHELL, &WINDOWS_PLAYER_ARGS, true)?;
        let number = {
            let mut state = self.state.borrow_mut();
            state.windows_starts += 1;
            state.windows_starts
        };
        let (files, mut lines) = unbounded_channel::<String>();
        let player = self.clone();
        spawn_local(async move {
            let code = process.exit.await;
            drop_windows(&Rc::downgrade(&player), number);
            player.report_exit(POWERSHELL, code);
        });
        let player = Rc::downgrade(self);
        // The end of this task closes the input, and then the process ends.
        spawn_local(async move {
            let Some(mut input) = process.input else { return };
            while let Some(line) = lines.recv().await {
                let written = async {
                    input.write_all(line.as_bytes()).await?;
                    input.flush().await
                };
                if let Err(error) = written.await {
                    drop_windows(&player, number);
                    if let Some(player) = player.upgrade() {
                        let message = call_message(&error, "write");
                        player.report(&format!("ASB cannot play a sound with {POWERSHELL}: {message}"));
                    }
                    return;
                }
            }
        });
        Ok((number, files))
    }
}

/// Forgets the process with this number, which closes its input.
fn drop_windows(player: &Weak<Player>, number: u64) {
    let Some(player) = player.upgrade() else { return };
    let ended = player.state.borrow_mut().windows.take_if(|player| player.number == number);
    drop(ended);
}
