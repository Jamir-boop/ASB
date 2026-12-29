//! The kitty screen of an agy session: the interrupt line, the question form, and the permission dialogs, with the keys for a phone answer
//! (`src/antigravity-data.mjs`). The screen text is used only for these checks: it is never stored, logged, or put in an error.

use std::io;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

use super::records::{AgyRecord, AgyState, read_agy_record};
use super::request::{
    AnswerItem, Approval, Decision, KeyOutcome, Question, compact, compact_includes, compact_units, position_of,
    screen_text, trim_end,
};
use crate::focus::KittyTarget;
use crate::js::{self, Units};
use crate::kitty_paste::typed_as_one;
use crate::path;
use crate::platform::{Env, Platform, env_text};
use crate::platform_paths::find_executable;
use crate::process::{Input, RunError, RunOptions, pid_alive, process_start, run_command, windows_process_start};
use crate::references::is_uuid;

pub const AGY_QUIET_REASON: &str = "No news from the agy session for 10 minutes.";
pub const AGY_NO_FORM: &str = "agy shows no answer form. Answer or press Esc in the agy window on the PC.";
pub const AGY_QUESTION_OPEN: &str = "agy waits for an answer to its question. Answer it first.";
/// The time between two checks of an open approval: see `ApprovalWatch`.
pub const AGY_WATCH_INTERVAL: Duration = Duration::from_millis(1000);
const AGY_WATCH_LIMIT_MS: i64 = 10_000;
const KEY_WAIT: Duration = Duration::from_millis(150);
const CLOSE_POLL: Duration = Duration::from_millis(200);
const CLOSE_LIMIT: Duration = Duration::from_millis(2000);
const MAX_AGY_OTHER_CHARS: usize = 500;

/// Runs `kitty` with these arguments and this text on stdin, and gives its stdout.
pub type RunKitty<'a> = Box<dyn Fn(&[&str], Option<&str>) -> Result<String, RunError> + Send + Sync + 'a>;

/// What the functions for a session in kitty take from the system. Tests give their own functions.
pub struct KittyTools<'a> {
    pub home: String,
    pub proc_dir: String,
    /// The start ticks of a live process.
    pub start_of: Box<dyn Fn(u32) -> Option<String> + Send + Sync + 'a>,
    pub exec: RunKitty<'a>,
    pub wait: Box<dyn Fn(Duration) + Send + Sync + 'a>,
}

impl KittyTools<'_> {
    pub fn system(home: &str) -> Self {
        Self {
            home: home.to_owned(),
            proc_dir: "/proc".to_owned(),
            start_of: Box::new(|pid| session_start(pid, Platform::CURRENT)),
            exec: Box::new(run_kitty),
            wait: Box::new(std::thread::sleep),
        }
    }
}

/// The start ticks of the live process of a session record.
pub fn session_start(pid: u32, platform: Platform) -> Option<String> {
    if platform.is_windows() {
        windows_process_start(pid, pid_alive, &run_command, js::now_ms())
    } else {
        process_start(pid)
    }
}

/// Runs `kitty` with a limit of 3 s and 512 KiB. A text for the terminal goes on stdin: kitty parses escapes such as `\e` in an argument.
pub fn run_kitty(args: &[&str], input: Option<&str>) -> Result<String, RunError> {
    let options = RunOptions {
        input: input.map_or(Input::Open, Input::Text),
        timeout: Some(Duration::from_secs(3)),
        max_buffer: 512 * 1024,
        ..RunOptions::default()
    };
    run_command("kitty", args, &options).map(|output| output.stdout)
}

/// The remote control calls to one kitty window.
pub(crate) struct KittyWindow<'a> {
    target: &'a KittyTarget,
    tools: &'a KittyTools<'a>,
}

impl<'a> KittyWindow<'a> {
    pub fn new(target: &'a KittyTarget, tools: &'a KittyTools<'a>) -> Self {
        Self { target, tools }
    }

    pub fn call(&self, action: &str, args: &[&str], input: Option<&str>) -> Result<String, RunError> {
        let window = format!("id:{}", self.target.window_id);
        let command = ["@", "--to", &self.target.listen_on, action, "--match", &window];
        (self.tools.exec)(&[&command, args].concat(), input)
    }

    pub fn settle(&self, time: Duration) {
        (self.tools.wait)(time);
    }

    pub fn screen(&self) -> Result<String, RunError> {
        self.call("get-text", &["--extent", "screen"], None)
    }

    /// Types keys that the app reads one by one.
    pub fn type_keys(&self, keys: &str) -> Result<String, RunError> {
        self.call("send-text", &["--", keys], None)
    }

    pub fn press(&self, key: &str) -> Result<String, RunError> {
        self.call("send-key", &[key], None)
    }
}

/// A pattern with `\s`, `\S`, `\d`, `\b`, and `.*` of JavaScript.
pub(crate) fn pattern(text: &str) -> Regex {
    let text = text
        .replace(r"\s", r"[\s\u{feff}--\u{85}]")
        .replace(r"\S", r"[^[\s\u{feff}--\u{85}]]")
        .replace(r"\d", "[0-9]")
        .replace(r"\b", r"(?-u:\b)")
        .replace(".*", r"[^\n\r\u{2028}\u{2029}]*");
    Regex::new(&text).expect("a constant pattern")
}

/// The interrupt line above the current empty prompt: agy fires no hook when the user interrupts a turn.
pub fn agy_screen_interrupted(screen: &str) -> bool {
    static INTERRUPT: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^(?:⎿\s*)?Interrupted · What should Antigravity CLI do instead\?"));
    let is_border = |line: &str| line.chars().count() >= 10 && line.chars().all(|char| "─━═╭╮╰╯│┃ ".contains(char));
    let is_new_turn = |line: &str| {
        let typed = line.strip_prefix('>').map(|text| (text, text.trim_start_matches(js::is_white_space)));
        line.starts_with('●') || typed.is_some_and(|(text, words)| words.len() < text.len() && !words.is_empty())
    };
    let lines: Vec<&str> = screen.split('\n').map(js::trim).collect();
    let Some(prompt) = lines.iter().rposition(|line| *line == ">") else { return false };
    let (before, after) = (&lines[..prompt], &lines[prompt + 1..]);
    if after.iter().find(|line| !line.is_empty()).is_some_and(|footer| !is_border(footer))
        || after.iter().any(|line| is_new_turn(line))
    {
        return false;
    }
    before.iter().rfind(|line| !line.is_empty() && !is_border(line)).is_some_and(|line| INTERRUPT.is_match(line))
}

/// The header of a question form. It can also match chat text of agy that quotes it; the form then counts as shown, which is safe.
pub(crate) fn has_form_header(screen: &str) -> bool {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| pattern(r"Question \d+/\d+:"));
    HEADER.is_match(screen)
}

/// The lines of a form without the cursor mark.
fn form_lines(form: &str) -> Vec<&str> {
    let clean = |line| {
        let line = js::trim(line);
        js::trim(line.strip_prefix(['>', '›', '❯']).unwrap_or(line))
    };
    form.split('\n').map(clean).collect()
}

fn valid_agy_other(item: &AnswerItem) -> bool {
    item.other.as_ref().is_none_or(|text| {
        (1..=MAX_AGY_OTHER_CHARS).contains(&text.len())
            && !text.to_string_lossy().chars().any(|char| char.is_ascii_control())
    })
}

/// The record of a conversation when its ID is a UUID.
fn session_record(data_dir: &str, id: &str, tools: &KittyTools) -> Option<AgyRecord> {
    if !is_uuid(id) || data_dir.is_empty() {
        return None;
    }
    read_agy_record(data_dir, id, &tools.home, Platform::CURRENT)
}

fn live_target(record: &AgyRecord, tools: &KittyTools) -> Option<KittyTarget> {
    if record.is_live(&tools.start_of) { record.focus_target(&tools.proc_dir) } else { None }
}

/// Checks the agy question form on the kitty screen and types the phone answer. `Done` only when each step was checked, `Closed` when the
/// record is no question now, `NoForm` when the screen shows no first form header (`Question 1/N:`), and `Failed` on any mismatch or error.
pub fn answer_agy_in_kitty(
    data_dir: &str,
    id: &str,
    questions: &[Question],
    items: &[AnswerItem],
    tools: &KittyTools,
) -> KeyOutcome {
    if questions.is_empty() || items.len() != questions.len() || !items.iter().all(valid_agy_other) {
        return KeyOutcome::Failed;
    }
    let Some(record) = session_record(data_dir, id, tools) else { return KeyOutcome::Failed };
    if record.state != AgyState::Question {
        return KeyOutcome::Closed;
    }
    let Some(target) = live_target(&record, tools) else { return KeyOutcome::Failed };
    let form = AgyForm { window: KittyWindow::new(&target, tools), total: questions.len() };
    form.answer(questions, items).unwrap_or(KeyOutcome::Failed)
}

struct AgyForm<'a> {
    window: KittyWindow<'a>,
    total: usize,
}

impl AgyForm<'_> {
    fn header(&self, number: usize) -> String {
        format!("Question {number}/{}:", self.total)
    }

    fn settled_screen(&self) -> Result<String, RunError> {
        self.window.settle(KEY_WAIT);
        self.window.screen()
    }

    fn answer(&self, questions: &[Question], items: &[AnswerItem]) -> Result<KeyOutcome, RunError> {
        let mut screen = self.window.screen()?;
        for (index, (question, item)) in questions.iter().zip(items).enumerate() {
            let number = index + 1;
            let Some(start) = screen.rfind(&self.header(number)) else {
                return Ok(if number == 1 { KeyOutcome::NoForm } else { KeyOutcome::Failed });
            };
            if !self.shows(&screen[start..], number, question) || !self.type_answer(number, question, item)? {
                return Ok(KeyOutcome::Failed);
            }
            if number < self.total {
                screen = self.settled_screen()?;
                if !screen.contains(&self.header(number + 1)) {
                    return Ok(KeyOutcome::Failed);
                }
            }
        }
        Ok(KeyOutcome::Done)
    }

    /// The form shows the start of this question, then its options and the Write-in row in their order.
    fn shows(&self, form: &str, number: usize, question: &Question) -> bool {
        // The cut can be in the middle of an emoji, so the compare is by UTF-16 units.
        let text = compact_units(&question.question);
        let start = &text[..text.len().min(60)];
        let shown: Vec<u16> = compact(form).encode_utf16().collect();
        let header: Vec<u16> = compact(&self.header(number)).encode_utf16().collect();
        if start.is_empty() || !shown.strip_prefix(header.as_slice()).is_some_and(|rest| rest.starts_with(start)) {
            return false;
        }
        let lines = form_lines(form);
        let mut rest = lines.iter();
        let options_shown = question.options.iter().enumerate().all(|(index, label)| {
            let (digit, label) = (index + 1, screen_text(label));
            if question.multi_select {
                let (open, marked) = (format!("{digit}. [ ] {label}"), format!("{digit}. [x] {label}"));
                rest.any(|line| *line == open || *line == marked)
            } else {
                let row = format!("{digit}. {label}");
                rest.any(|line| *line == row)
            }
        });
        let write_in = format!("{}. Write-in...", question.options.len() + 1);
        options_shown && rest.any(|line| *line == write_in)
    }

    /// Types the answer to one question; `false` on a mismatch.
    fn type_answer(&self, number: usize, question: &Question, item: &AnswerItem) -> Result<bool, RunError> {
        let write_in_digit = question.options.len() + 1;
        if !question.multi_select {
            if let Some(other) = &item.other {
                return self.write_in(other, write_in_digit);
            }
            let digit = item.selected.first().map_or(0, |label| question.number_of(label));
            if digit > 0 {
                self.window.type_keys(&digit.to_string())?;
            }
            return Ok(digit > 0);
        }
        for label in &item.selected {
            let digit = question.number_of(label);
            if digit == 0 {
                return Ok(false);
            }
            self.window.type_keys(&digit.to_string())?;
            let after = self.settled_screen()?;
            let marked = format!("{digit}. [x] {}", screen_text(label));
            let form = after.rfind(&self.header(number)).map(|start| form_lines(&after[start..]));
            if !form.is_some_and(|lines| lines.contains(&marked.as_str())) {
                return Ok(false);
            }
        }
        match &item.other {
            Some(other) => self.write_in(other, write_in_digit),
            None => self.window.press("enter").map(|_| true),
        }
    }

    fn write_in(&self, text: &Units, digit: usize) -> Result<bool, RunError> {
        const FIELD: &str = "Your answer:";
        self.window.type_keys(&digit.to_string())?;
        if !self.settled_screen()?.contains(FIELD) {
            return Ok(false);
        }
        self.window.call("send-text", &["--bracketed-paste=enable", "--", &text.to_string_lossy()], None)?;
        let typed = self.settled_screen()?;
        // agy can fold the paste into `[Pasted text #1 N chars]`: check the rows after the last `Your answer:` too. Without that text, the
        // baseline cuts after 11 characters.
        let field = match typed.rfind(FIELD) {
            Some(start) => typed[start + FIELD.len()..].into(),
            None => js::utf16_slice(&typed, 11, None),
        };
        let rows: Vec<&str> = field
            .split('\n')
            .map(|line| trim_end(line.trim_start_matches([' ', '│', '┃', '>', '›', '❯'])))
            .filter(|line| !line.is_empty())
            .collect();
        if !compact_includes(&typed, text) && !typed_as_one(text.clone(), &rows) {
            return Ok(false);
        }
        self.window.press("enter")?;
        Ok(true)
    }
}

fn has_any_agy_dialog(screen: &str) -> bool {
    const HEADERS: [&str; 3] = ["Requesting permission for:", "Allow creation of this file?", "Accept this file edit?"];
    screen.rsplit('\n').take(25).any(|line| HEADERS.contains(&js::trim(line)))
}

/// The line above a file dialog names this file: its path, only its name, or a path that agy cut with `...`.
fn file_line_matches(line: &str, file_path: &str) -> bool {
    static CHANGES: LazyLock<Regex> = LazyLock::new(|| pattern(r"\s+\+\d+(?:\s+-\d+)?\s*$"));
    let shown = CHANGES.replace(line, "");
    let shown = js::trim(&shown);
    if shown.is_empty() {
        return false;
    }
    let name = path::basename(file_path);
    shown == file_path
        || (!name.is_empty() && (shown == name || (shown.contains("...") && shown.ends_with(&format!("/{name}")))))
}

/// The three permission dialogs of agy 1.5.15.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AgyDialog {
    Command,
    NewFile,
    Edit,
}

impl AgyDialog {
    fn of(approval: &Approval) -> Option<Self> {
        match approval.title.as_str() {
            "Allow a shell command?" => Some(Self::Command),
            "Allow a new file?" => Some(Self::NewFile),
            "Allow a file edit?" => Some(Self::Edit),
            _ => None,
        }
    }

    /// The line where the options of the dialog for this approval start.
    fn find(self, lines: &[&str], approval: &Approval) -> Option<usize> {
        match self {
            Self::Command => command_prompt(lines, &approval.item(&["Command"])?.text),
            Self::NewFile => file_prompt(lines, "Allow creation of this file?", &approval.item(&["File"])?.text),
            Self::Edit => file_prompt(lines, "Accept this file edit?", &approval.item(&["File"])?.text),
        }
    }

    /// The option row, whose first group is its digit. Only the command screen has numbered always-allow choices.
    fn option_row(self, always: bool) -> Option<&'static Regex> {
        macro_rules! row {
            ($text:literal) => {{
                static ROW: LazyLock<Regex> =
                    LazyLock::new(|| pattern(concat!(r"^\s*(?:[>›❯]\s*)?([2-9])\.\s*", $text)));
                Some(&*ROW)
            }};
        }
        match (self, always) {
            (Self::Command, true) => row!(r"Yes,\s*and always allow\b"),
            (_, true) => None,
            (Self::Command, false) => row!(r"No,\s*cancel$"),
            (Self::NewFile, false) => row!(r"No,\s*deny creation$"),
            (Self::Edit, false) => row!(r"No,\s*reject this change$"),
        }
    }
}

fn is_yes_row(line: &str) -> bool {
    static YES: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*[>›❯]\s*1\.\s*Yes\b"));
    YES.is_match(line)
}

fn command_prompt(lines: &[&str], command: &Units) -> Option<usize> {
    let command_units = compact_units(command);
    if command_units.is_empty() {
        return None;
    }
    let first = lines.iter().rposition(|line| js::trim(line) == "Requesting permission for:")? + 1;
    let is_end = |line: &&str| js::trim(line) == "Run this command?" || is_yes_row(line);
    let end = first + lines[first..].iter().position(is_end)?;
    let shown = compact(&lines[first..end].concat());
    if shown.is_empty() {
        return None;
    }
    // agy can show more than the card command (`rtk ls` for `ls`): its last 40 UTF-16 units decide, and the cut can be in the middle of an
    // emoji.
    let tail = &command_units[command_units.len().saturating_sub(40)..];
    let shown: Vec<u16> = shown.encode_utf16().collect();
    (position_of(&shown, tail).is_some() || position_of(&command_units, &shown).is_some()).then_some(end)
}

fn file_prompt(lines: &[&str], question: &str, file_path: &Units) -> Option<usize> {
    let file_path = screen_text(file_path);
    let prompt = lines.iter().rposition(|line| js::trim(line) == question)?;
    let named = |line: &&str| file_line_matches(line, &file_path);
    (!file_path.is_empty() && lines[prompt.saturating_sub(30)..prompt].iter().any(named)).then_some(prompt)
}

/// The digit of the deny row of the permission dialog for this approval, or of its always-allow row with `always`; `None` when the screen
/// does not show this dialog as the last thing. A file dialog has no always-allow answer here.
pub fn match_agy_approval_screen(screen: &str, approval: &Approval, always: bool) -> Option<char> {
    let dialog = AgyDialog::of(approval)?;
    let lines: Vec<&str> = screen.split('\n').collect();
    let prompt = dialog.find(&lines, approval)?;
    let yes = prompt + lines[prompt..].iter().take(6).position(|line| is_yes_row(line))?;
    let row = dialog.option_row(always)?;
    let rows = lines.iter().enumerate().skip(yes + 1).take(9);
    let (option, digit) =
        rows.filter_map(|(index, line)| Some((index, row.captures(trim_end(line))?[1].chars().next()?))).next()?;
    let below = lines[option + 1..].iter().filter(|line| !js::trim(line).is_empty()).count();
    (below <= 5).then_some(digit)
}

/// One check of an open approval: the live session shows its dialog now. Each fault counts as no dialog.
pub fn agy_approval_shown(data_dir: &str, id: &str, approval: &Approval, tools: &KittyTools) -> bool {
    let shown = || {
        let target = live_target(&session_record(data_dir, id, tools)?, tools)?;
        match_agy_approval_screen(&KittyWindow::new(&target, tools).screen().ok()?, approval, false)
    };
    shown().is_some()
}

/// The next step of a caller that watches an approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchStep {
    Wait,
    /// The dialog appeared: the card can show.
    Matched,
    /// The dialog left, or it did not appear within 10 s. The watch ends.
    Gone,
}

/// The watch of one agy approval (`watchAgyApproval`). The caller runs `agy_approval_shown` at once and then at each `AGY_WATCH_INTERVAL`,
/// but not while the last check runs, and gives its result to `next`. It asks if the approval is still open before each check and again
/// before `next`, and it ends the watch when it is not.
#[derive(Clone, Copy, Debug)]
pub struct ApprovalWatch {
    started_at_ms: i64,
    seen: bool,
}

impl ApprovalWatch {
    pub fn new(now_ms: i64) -> Self {
        Self { started_at_ms: now_ms, seen: false }
    }

    pub fn next(&mut self, shown: bool, now_ms: i64) -> WatchStep {
        match (self.seen, shown) {
            (false, true) => {
                self.seen = true;
                WatchStep::Matched
            }
            (true, false) => WatchStep::Gone,
            (false, false) if now_ms - self.started_at_ms >= AGY_WATCH_LIMIT_MS => WatchStep::Gone,
            _ => WatchStep::Wait,
        }
    }
}

/// Checks the agy permission dialog, types `1` (allow once), an always-allow digit, or the deny digit, then waits up to 2 s for it to close.
/// `Done` when it left, `Closed` when it was not there, and `Failed` on a mismatch, an error, or the time limit.
pub fn approve_agy_in_kitty(
    data_dir: &str,
    id: &str,
    approval: &Approval,
    decision: Decision,
    tools: &KittyTools,
) -> KeyOutcome {
    let target = session_record(data_dir, id, tools).and_then(|record| live_target(&record, tools));
    let Some(target) = target else { return KeyOutcome::Failed };
    let window = KittyWindow::new(&target, tools);
    type_decision(&window, approval, decision).unwrap_or(KeyOutcome::Failed)
}

fn type_decision(window: &KittyWindow, approval: &Approval, decision: Decision) -> Result<KeyOutcome, RunError> {
    let screen = window.screen()?;
    let Some(digit) = match_agy_approval_screen(&screen, approval, decision == Decision::AllowAlways) else {
        return Ok(if has_any_agy_dialog(&screen) { KeyOutcome::Failed } else { KeyOutcome::Closed });
    };
    let digit = if decision == Decision::Allow { '1' } else { digit };
    window.type_keys(digit.encode_utf8(&mut [0; 4]))?;
    let mut elapsed = Duration::ZERO;
    while elapsed < CLOSE_LIMIT {
        window.settle(CLOSE_POLL);
        if match_agy_approval_screen(&window.screen()?, approval, false).is_none() {
            return Ok(KeyOutcome::Done);
        }
        elapsed += CLOSE_POLL;
    }
    Ok(KeyOutcome::Failed)
}

/// The line of `asb doctor` for the two remote control keys of kitty.conf (check `kitty-remote`, group `Options`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyDoctor {
    /// `ok` or `info`
    pub status: &'static str,
    pub text: &'static str,
    pub advice: &'static [&'static str],
}

/// Reads kitty.conf only (`read` gives its text); no other line of the file is used. A PC without kitty gets no line and no advice.
pub fn agy_kitty_doctor(
    env: &Env,
    platform: Platform,
    home: &str,
    read: impl FnOnce(&str) -> io::Result<String>,
) -> io::Result<Option<KittyDoctor>> {
    if find_executable("kitty", platform, env)?.is_none() {
        return Ok(None);
    }
    let home = Some(env_text(env, "HOME")).filter(|home| !home.is_empty()).unwrap_or(home);
    let conf = read(&path::join(&[home, ".config", "kitty", "kitty.conf"])).unwrap_or_default();
    let (mut allows, mut listens) = (false, false);
    for line in conf.split('\n') {
        let mut words = js::trim(line).split(js::is_white_space).filter(|word| !word.is_empty());
        let (key, value) = (words.next(), words.next().unwrap_or_default());
        match key {
            Some("allow_remote_control") => allows = ["socket-only", "socket", "yes"].contains(&value),
            Some("listen_on") => listens = value.starts_with("unix:"),
            _ => {}
        }
    }
    Ok(Some(if allows && listens {
        KittyDoctor { status: "ok", text: "kitty remote control: reachable", advice: &[] }
    } else {
        KittyDoctor {
            status: "info",
            text: "kitty remote control: not set up",
            advice: &[
                "In kitty.conf:",
                "  allow_remote_control socket-only",
                "  listen_on unix:${XDG_RUNTIME_DIR}/kitty-{kitty_pid}",
            ],
        }
    }))
}
