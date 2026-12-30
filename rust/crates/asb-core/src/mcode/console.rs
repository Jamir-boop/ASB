//! MiniMax Code (mcode) on Windows: phone answers, approvals, and messages typed as keys into the console of the live mcode by
//! `scripts/asb-console-input.ps1` (`src/mcode-console.mjs`). The engine gives the helper the rows to expect (patterns as .NET reads them, made
//! here from the rules of `kitty`) and the keys, on stdin; the helper types only after the visible window matches, and never returns screen
//! text.

use std::collections::BTreeSet;
use std::io::{self, ErrorKind, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread::Builder;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::kitty::{
    MCODE_CHOICE_PANEL_ROW, MCODE_DETAILS, MCODE_KEY_PANEL_ROW, MCODE_TEXT_PREFIX, is_of_request, mcode_answer_fits,
    mcode_approval_item, mcode_squeeze, mcode_tool_label, waits_for_decision,
};
use super::live::{is_mcode_session_id, read_mcode_ask_at_ms};
use crate::agy::records::{AgyRecord, read_agy_record};
use crate::agy::request::{AnswerItem, Approval, Decision, DisplayItem, KeyOutcome, Question, compact_units};
use crate::js::{self, Lossless, Units};
use crate::platform::{Platform, current_env};
use crate::process::{end_process, start, wait_until};

/// A message of 6000 typed characters, its checks, and the PowerShell start.
pub const HELPER_TIMEOUT: Duration = Duration::from_secs(60);
const TYPED_TAIL: usize = 40;

pub const PROMPT_BORDER_ROW: &str = r"(?=[^\n]*[─━═])[─━═╭╮╰╯│┃ ]{10,}";
const FRAME_SPLIT: &str = r"\s*├─+┤";
const BOTTOM: &str = r"\s*╰─+╯";

fn text(value: &str) -> Lossless {
    Lossless::String(Units::from(value))
}

fn object(entries: Vec<(&str, Lossless)>) -> Lossless {
    Lossless::Object(entries.into_iter().map(|(key, value)| (Units::from(key), value)).collect())
}

/// The characters of a text, each with its escape, and `between` between them. A lone surrogate is one character.
fn escaped(units: &[u16], special: &str, between: &str) -> Units {
    let is_special = |unit: u16| char::from_u32(u32::from(unit)).is_some_and(|char| special.contains(char));
    let is_pair = |index: usize| index > 0 && matches!(units[index - 1..=index], [0xd800..0xdc00, 0xdc00..0xe000]);
    let mut result = Vec::new();
    for (index, unit) in units.iter().enumerate() {
        if index > 0 && !is_pair(index) {
            result.extend(between.encode_utf16());
        }
        if is_special(*unit) {
            result.push(u16::from(b'\\'));
        }
        result.push(*unit);
    }
    Units::from(result)
}

const SPECIAL: &str = r"\*+?|{}[]()^$.";
/// The same characters, `/`, and `-`, for a text that is compared character by character.
const SPANNED_SPECIAL: &str = r"\*+?|{}[]()^$./-";

/// The characters of a text without white space, each escaped, with any white space or frame border between them: the text can wrap.
fn spanned(value: &Units) -> Units {
    escaped(&compact_units(value), SPANNED_SPECIAL, r"[\s│]*")
}

fn escape(value: &Units) -> Units {
    escaped(value.as_slice(), SPECIAL, "")
}

fn row(content: &str) -> String {
    format!(r"\s*│ {content}\s*│")
}

/// The Ask panel of step `index`; a multiple choice step shows the options in `marks` as marked (●) and the others as open (○).
pub fn mcode_ask_expect(questions: &[Question], index: usize, marks: &BTreeSet<usize>) -> Lossless {
    let (question, total) = (&questions[index], questions.len());
    let multi = question.multi_select;
    let option = |(at, label): (usize, &Units)| {
        let number = at + 1;
        let start = match (multi, marks.contains(&number)) {
            (true, true) => "(?:→| ) ● ",
            (true, false) => "(?:→| ) ○ ",
            (false, _) => "(?:›| ) ",
        };
        Lossless::String(escape(label).between(&format!(r"\s*│ {start}{number}  "), r"(?:  .*?)?\s*│"))
    };
    let steps = if total == 1 { "1 of 1".to_owned() } else { format!(r"\d+/{total} answered") };
    let mut lines = vec![
        text(&format!(r"\s*╭─ Ask ─+ {steps} ─╮")),
        Lossless::Null,
        Lossless::String(spanned(&question.question).between(r"[^\n]*", r"[^\n]*")),
    ];
    for option in question.options.iter().enumerate().map(option) {
        lines.extend([Lossless::Null, option]);
    }
    let (other, keys) = if multi {
        ("(?:→| )   o  Other….*?".to_owned(), ".*Space toggle.*?")
    } else {
        (format!("(?:›| ) {}  Other….*?", question.options.len() + 1), ".* select .*?")
    };
    if question.options.is_empty() {
        lines.push(Lossless::Null);
    }
    lines.extend([
        Lossless::Null,
        text(&row(&other)),
        Lossless::Null,
        text(FRAME_SPLIT),
        text(&row(keys)),
        text(BOTTOM),
    ]);
    object(vec![
        ("region", text("bottom")),
        ("absent", Lossless::Array(vec![text(".*(?:Auto-continue in |Time is up).*")])),
        ("lines", Lossless::Array(lines)),
    ])
}

/// The pattern of the Command or File text block of an approval, as the kitty rule reads it: from the first marker row, the whole block, its
/// characters in order with only spaces between them (and for a command the breaks into its wrapped rows), and nothing after it. When the text is
/// longer than `MCODE_TEXT_PREFIX` characters, also the block that mcode cut, in the group `cut`, with the `Zk` status line below it (a command)
/// or `…` at the end of the row (a file): the helper then checks `cutOf`, so the shown part must start the card text, with at least
/// `MCODE_TEXT_PREFIX` characters.
fn approval_text_rows(item: Option<&DisplayItem>) -> Option<(Units, Option<Lossless>)> {
    let item = item?;
    let units = squeezed_units(&item.text);
    let is_file = item.label == "File";
    // A file path with the ` · ` separator of the header cannot be read back.
    if units.is_empty() || (is_file && units.contains(&0xb7)) {
        return Some((Units::from("(?!)"), None));
    }
    // Between two characters: spaces, and for a command the end of a row and the four spaces of its next wrapped row.
    const WRAPPED: &str = r"[ ]*│\n[ ]*│ {5}(?= *[^ │\n])";
    let between = if is_file { " *".to_owned() } else { format!("(?: |{WRAPPED})*") };
    let marker = if is_file { r"[ ]*│ {3}┌ " } else { r"[ ]*│ {3}[$›] " };
    // The first marker row after the title, as the kitty rule: a later row (model text of the description) never counts.
    let start = format!(r"(?:(?!{marker})[^\n]*\n)*?{marker}");
    // The block ends: the next row is not a wrapped row of it.
    const END: &str = r"[ ]*│(?=\n(?![ ]*│ {5} *[^ │\n]))";
    let characters = escaped(&units, SPANNED_SPECIAL, &between);
    let whole = characters.between(&start, if is_file { r" · [^\n]*" } else { END });
    let count = char::decode_utf16(units.iter().copied()).count();
    if count <= MCODE_TEXT_PREFIX {
        return Some((whole, None));
    }
    let cut = if is_file {
        format!(r"{start}(?<cut>[^\n│…]*)…[ ]*│")
    } else {
        format!(r"{start}(?<cut>[^\n│]*(?:{WRAPPED}[^\n│]*)*){END}\n(?:[^\n]*\n)*?[ ]*│ {MCODE_DETAILS}")
    };
    let cut_of = object(vec![
        ("text", Lossless::String(Units::from(units))),
        ("min", Lossless::Number(MCODE_TEXT_PREFIX as f64)),
    ]);
    Some((whole.between("(?:", &format!("|{cut})")), Some(cut_of)))
}

/// `mcode_squeeze` with each lone surrogate.
fn squeezed_units(value: &Units) -> Vec<u16> {
    let kept =
        |unit: &u16| char::from_u32(u32::from(*unit)).is_none_or(|char| !mcode_squeeze(&char.to_string()).is_empty());
    value.as_slice().iter().copied().filter(kept).collect()
}

fn frame_title(title: &str, tool: &Units) -> Lossless {
    Lossless::String(escape(&mcode_tool_label(tool)).between(&format!(r"\s*╭─ {title} ─+ "), " ─╮"))
}

/// The approval list of this tool with optional Command or File text: the allow row `1`, the optional always-allow row `2`, and the Deny row.
pub fn mcode_approval_expect(tool: &Units, item: Option<&DisplayItem>, always: bool) -> Lossless {
    const TAIL: &str = r"(?:\s{2,}\S.*?)?";
    let text_rows = approval_text_rows(item);
    let allow = row(&format!("(?:› |  )1 Allow(?: for this conversation| this conversation| conversation)?{TAIL}"));
    let always_row = row(&format!("(?:› |  )2 Always allow(?: matching actions| matching)?{TAIL}"));
    let deny = |number: u8| row(&format!("(?:› |  ){number} Deny(?: and guide MCode| and guide)?{TAIL}"));
    let with_always = format!("{allow}\n{always_row}\n{}", deny(3));
    let list = if always { with_always } else { format!("(?:{with_always}|{allow}\n{})", deny(2)) };
    let mut lines = vec![frame_title("◆ Approval required", tool)];
    let cut_of = if let Some((pattern, cut_of)) = text_rows {
        lines.push(Lossless::String(pattern));
        cut_of
    } else {
        None
    };
    lines.extend([
        Lossless::Null,
        text(&list),
        Lossless::Null,
        text(FRAME_SPLIT),
        text(&row(".*Esc deny.*?")),
        text(BOTTOM),
    ]);
    let mut entries = vec![("region", text("bottom"))];
    entries.extend(cut_of.map(|cut_of| ("cutOf", cut_of)));
    entries.push(("lines", Lossless::Array(lines)));
    object(entries)
}

/// The confirm step of `2 Always allow` for this tool.
pub fn mcode_save_rule_expect(tool: &Units) -> Lossless {
    let lines = vec![
        frame_title("◆ Save permission rule", tool),
        Lossless::Null,
        text(&row(r"Always allow matching actions\?")),
        Lossless::Null,
        text(FRAME_SPLIT),
        text(&row(".*Enter save.*?")),
        text(BOTTOM),
    ];
    object(vec![("region", text("bottom")), ("lines", Lossless::Array(lines))])
}

/// No panel that takes a decision key on the visible window (`◌ Applying permission…` can show).
fn no_choice_panel() -> Lossless {
    json!({ "lines": [".*"], "absent": [MCODE_CHOICE_PANEL_ROW] }).into()
}

/// The empty mcode prompt (the placeholder between the two borders) at the bottom, with no panel that takes keys.
pub fn mcode_prompt_expect() -> Lossless {
    let lines = [PROMPT_BORDER_ROW, "[ │┃>›❯]*Ask Mcode to do anything[ │┃]*", PROMPT_BORDER_ROW];
    json!({ "region": "bottom", "absent": [MCODE_KEY_PANEL_ROW], "lines": lines }).into()
}

/// The prompt after the text keys: the last characters of the text (without spaces, which a wrap can move) right above the border.
pub fn mcode_typed_expect(value: &Units) -> Lossless {
    let units = compact_units(value);
    let mut start = units.len();
    for char in char::decode_utf16(units.iter().copied()).collect::<Vec<_>>().iter().rev().take(TYPED_TAIL) {
        start -= char.as_ref().map_or(1, |char| char.len_utf16());
    }
    let tail = escaped(&units[start..], SPECIAL, r"[\s│┃>›❯]*").between(r"[^\n]*", "[ │┃]*");
    object(vec![
        ("region", text("bottom")),
        ("absent", Lossless::Array(vec![text(MCODE_KEY_PANEL_ROW)])),
        ("lines", Lossless::Array(vec![Lossless::String(tail), text(PROMPT_BORDER_ROW)])),
    ])
}

/// A message that the console can type: one line, and no character that the screen read shows as U+FFFD. Tabs become spaces.
pub fn mcode_console_text(value: &Units) -> Option<Units> {
    let units: Vec<u16> = value
        .as_slice()
        .iter()
        .flat_map(|&unit| if unit == 9 { vec![u16::from(b' '); 4] } else { vec![unit] })
        .collect();
    let typed = Units::from(units);
    let refused = |char: char| matches!(char, '\n' | '\r' | '\u{10000}'..);
    (!typed.trim().is_empty() && !typed.to_string_lossy().contains(refused)).then_some(typed)
}

fn key_text(keys: &str) -> Lossless {
    object(vec![("text", text(keys))])
}

fn key(name: &str) -> Lossless {
    object(vec![("key", text(name))])
}

fn check(expect: Lossless) -> Lossless {
    object(vec![("check", expect)])
}

/// The helper input: the process that must have the console, the rows to expect before the first key, and the keys.
fn helper_input(record: &AgyRecord, expect: Lossless, keys: Vec<Lossless>) -> Lossless {
    let process =
        record.process.clone().unwrap_or(crate::focus::ProcessIdentity { pid: 0, start_ticks: String::new() });
    object(vec![
        ("pid", Lossless::Number(f64::from(process.pid))),
        ("startTicks", text(&process.start_ticks)),
        ("expect", expect),
        ("keys", Lossless::Array(keys)),
    ])
}

/// The helper input of a message to an idle session: the empty prompt, the text, the text on screen, then Enter.
pub fn mcode_message_input(record: &AgyRecord, message: &Units) -> Lossless {
    let typed = object(vec![("text", Lossless::String(message.clone()))]);
    helper_input(record, mcode_prompt_expect(), vec![typed, check(mcode_typed_expect(message)), key("enter")])
}

/// The helper input of a question answer: per step its one digit, or the marks, a check of them, and Enter; the next step is checked before its
/// keys. The Other text is not typed on Windows.
pub fn mcode_answer_input(record: &AgyRecord, questions: &[Question], items: &[AnswerItem]) -> Option<Lossless> {
    if !mcode_answer_fits(questions, items) || items.iter().any(|item| item.other.is_some() || item.selected.is_empty())
    {
        return None;
    }
    let open = BTreeSet::new();
    let mut keys = Vec::new();
    for (index, (question, item)) in questions.iter().zip(items).enumerate() {
        if index > 0 {
            keys.push(check(mcode_ask_expect(questions, index, &open)));
        }
        let numbers = item.selected.iter().map(|label| question.number_of(label));
        if !question.multi_select {
            if item.selected.len() != 1 {
                return None;
            }
            keys.extend(numbers.map(|number| key_text(&number.to_string())));
            continue;
        }
        let wanted: BTreeSet<usize> = numbers.collect();
        // `sort()` of the baseline has the order of the texts.
        let digits: BTreeSet<String> = wanted.iter().map(usize::to_string).collect();
        keys.extend(digits.iter().map(|digit| key_text(digit)));
        keys.extend([check(mcode_ask_expect(questions, index, &wanted)), key("enter")]);
    }
    Some(helper_input(record, mcode_ask_expect(questions, 0, &open), keys))
}

/// `Allow` is `1` (`Allow for this conversation`), `AllowAlways` is `2` (`Always allow matching actions`) + Enter on confirm, `Deny` is Esc.
pub fn mcode_approval_decision_input(
    record: &AgyRecord,
    tool: &Units,
    item: Option<&DisplayItem>,
    decision: Decision,
) -> Lossless {
    let (always, keys) = match decision {
        Decision::Allow => (false, vec![key_text("1")]),
        Decision::AllowAlways => {
            let confirm = object(vec![("check", mcode_save_rule_expect(tool)), ("done", no_choice_panel())]);
            (true, vec![key_text("2"), confirm, key("enter")])
        }
        Decision::Deny => (false, vec![key("escape")]),
    };
    helper_input(record, mcode_approval_expect(tool, item, always), keys)
}

/// Backwards-compatible wrapper (`allow: true` maps to `AllowAlways`, `false` to `Deny`).
pub fn mcode_approval_input(record: &AgyRecord, tool: &Units, item: Option<&DisplayItem>, allow: bool) -> Lossless {
    mcode_approval_decision_input(record, tool, item, if allow { Decision::AllowAlways } else { Decision::Deny })
}

/// What the helper says of its run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperOutcome {
    pub ok: bool,
    pub reason: String,
    pub typed: bool,
    pub complete: bool,
    /// The prompt after the keys: `gone`, `same`, or `changed`.
    pub after: Option<String>,
}

impl HelperOutcome {
    /// A helper that may have typed (a timeout, a crash, an output that does not parse) counts as typed and not complete.
    fn unsure() -> Self {
        Self { ok: false, reason: "helper".to_owned(), typed: true, complete: false, after: None }
    }

    fn from_output(stdout: &str) -> Option<Self> {
        let line = js::trim(stdout).rsplit('\n').next()?;
        let value = js::parse(line).ok()?;
        let flag = |key: &str| value.get(key)?.as_bool();
        let after = match value.get("after")? {
            Value::Null => None,
            Value::String(after) if matches!(after.as_str(), "gone" | "same" | "changed") => Some(after.clone()),
            _ => return None,
        };
        let reason = value.get("reason")?.as_str()?.to_owned();
        Some(Self { ok: flag("ok")?, reason, typed: flag("typed")?, complete: flag("complete")?, after })
    }
}

/// One run of the helper script: PowerShell 7 when found, else Windows PowerShell 5.1. The input goes on stdin, never in argv or a file. Outside
/// tests, `run` is `run_helper_program` and `timeout` is `HELPER_TIMEOUT`.
pub fn run_console_helper(
    input: &Lossless,
    helper: &str,
    find_executable: impl FnOnce(&str) -> io::Result<Option<String>>,
    run: impl FnOnce(&str, &[&str], &str, Duration) -> io::Result<Option<String>>,
    timeout: Duration,
) -> io::Result<HelperOutcome> {
    let shell = find_executable("pwsh")?.unwrap_or_else(|| "powershell.exe".to_owned());
    let args = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", helper];
    Ok(match run(&shell, &args, &js::stringify_lossless(input), timeout) {
        Ok(stdout) => stdout.as_deref().and_then(HelperOutcome::from_output).unwrap_or_else(HelperOutcome::unsure),
        Err(_) => HelperOutcome { typed: false, ..HelperOutcome::unsure() },
    })
}

/// Runs the helper program and gives the start of its stdout (`read_start`) with any exit code, or `None` at the time limit. An error is a
/// program that did not start. `run_command` is no use here: its output limit would end the helper in the middle of the keys, and it reads stderr.
pub fn run_helper_program(program: &str, args: &[&str], input: &str, timeout: Duration) -> io::Result<Option<String>> {
    let deadline = Instant::now() + timeout;
    let mut command = Command::new(program);
    command.args(args).env_clear().envs(&current_env());
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // CREATE_NO_WINDOW
    let mut child = start(&mut command)?;
    let (stdin, stdout, input) = (child.stdin.take(), child.stdout.take(), input.to_owned());
    let (sender, receiver) = mpsc::channel();
    let read = move || sender.send(stdout.map(read_start).unwrap_or_default());
    // A helper that does not read its input to the end is no error.
    let write = move || stdin.map(|mut stdin| stdin.write_all(input.as_bytes()));
    // Without a thread, the helper ends as at its time limit.
    let has_threads = Builder::new().spawn(read).is_ok() && Builder::new().spawn(write).is_ok();
    let left = if has_threads { deadline.saturating_duration_since(Instant::now()) } else { Duration::ZERO };
    if let Ok(stdout) = receiver.recv_timeout(left)
        && !matches!(wait_until(&mut child, deadline), Ok(None))
    {
        return Ok(Some(stdout));
    }
    let _ = end_process(&mut child);
    // The time limit does not wait for the end of the helper.
    let _ = Builder::new().spawn(move || child.wait());
    Ok(None)
}

/// The stdout of the helper until it has 4096 characters. The later chunks are read and dropped, so that the helper can go on.
fn read_start(mut stdout: impl Read) -> String {
    const ENOUGH: usize = 4096;
    let mut text = String::new();
    let mut length = 0;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match stdout.read(&mut buffer) {
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Ok(0) | Err(_) => return text,
            Ok(size) if length < ENOUGH => {
                let chunk = String::from_utf8_lossy(&buffer[..size]);
                length += js::utf16_len(&chunk);
                text.push_str(&chunk);
            }
            Ok(_) => {}
        }
    }
}

/// The results of the kitty path: `Done` (the prompt left after the keys), `Unknown` (a key went out, but the end is not proven), or `Failed`
/// (nothing typed: no target, no match, another session, a resize before the keys).
fn key_outcome(result: &HelperOutcome) -> KeyOutcome {
    if !result.typed {
        KeyOutcome::Failed
    } else if result.complete && result.ok && result.after.as_deref() == Some("gone") {
        KeyOutcome::Done
    } else {
        KeyOutcome::Unknown
    }
}

fn live_record(records_dir: &str, id: &str, home: &str) -> Option<AgyRecord> {
    if !is_mcode_session_id(id) || records_dir.is_empty() {
        return None;
    }
    read_agy_record(records_dir, id, home, Platform::CURRENT).filter(|record| record.process.is_some())
}

/// `run` is `run_console_helper` with the script of ASB outside tests.
pub fn answer_mcode_in_console(
    records_dir: &str,
    id: &str,
    questions: &[Question],
    items: &[AnswerItem],
    request_at_ms: Option<f64>,
    home: &str,
    run: impl FnOnce(&Lossless) -> io::Result<HelperOutcome>,
) -> io::Result<KeyOutcome> {
    let Some(record) = live_record(records_dir, id, home) else { return Ok(KeyOutcome::Failed) };
    // The hook saves the time of each `ask_user` call before its POST.
    let ask_at_ms = read_mcode_ask_at_ms(records_dir, id, Platform::CURRENT);
    if !ask_at_ms.is_some_and(|at_ms| is_of_request(at_ms, request_at_ms)) {
        return Ok(KeyOutcome::Closed);
    }
    let Some(input) = mcode_answer_input(&record, questions, items) else { return Ok(KeyOutcome::Failed) };
    Ok(key_outcome(&run(&input)?))
}

/// The same for an approval: supports Allow (`1`), AllowAlways (`2` + Enter), and Deny (`Esc`), with or without Command/File text.
pub fn approve_mcode_in_console(
    records_dir: &str,
    id: &str,
    approval: &Approval,
    decision: Decision,
    request_at_ms: Option<f64>,
    home: &str,
    run: impl FnOnce(&Lossless) -> io::Result<HelperOutcome>,
) -> io::Result<KeyOutcome> {
    let Some(tool) = approval.item(&["Tool"]) else {
        return Ok(KeyOutcome::Failed);
    };
    let item = mcode_approval_item(approval).filter(|item| !item.text.trim().is_empty());
    let Some(record) = live_record(records_dir, id, home) else { return Ok(KeyOutcome::Failed) };
    if !waits_for_decision(&record, request_at_ms) {
        return Ok(KeyOutcome::Closed);
    }
    let input = mcode_approval_decision_input(&record, &tool.text, item, decision);
    Ok(key_outcome(&run(&input)?))
}
