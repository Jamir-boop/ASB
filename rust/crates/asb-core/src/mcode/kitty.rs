//! Phone answers for MiniMax Code (mcode) questions and approvals, typed as keys into the kitty window of the live mcode TUI
//! (`src/mcode-kitty.mjs`). Each key comes only after a fresh screen read shows the prompt of that request. The screen text is used only for
//! that check: it is never stored, logged, or put in an error. Strings and keys: mcode 0.8.9 `chunks/launcher-OLUE7ZOX.js` line 258.

use std::collections::BTreeSet;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

use super::live::{is_mcode_session_id, read_mcode_ask_at_ms};
use super::marks::mark_above;
use crate::agy::records::{AgyRecord, AgyState, read_agy_record};
use crate::agy::request::{
    AnswerItem, Approval, Decision, DisplayItem, KeyOutcome, Question, compact_includes, compact_units, position_of,
    screen_text, trim_end, trim_start,
};
use crate::agy::screen::{KittyTools, KittyWindow, pattern};
use crate::focus::KittyTarget;
use crate::js::{self, Units};
use crate::kitty_paste::typed_as_one;
use crate::platform::Platform;
use crate::process::RunError;

const SETTLE: Duration = Duration::from_millis(300);
const MAX_OTHER: usize = 500;
/// The compacted characters of a cut Command or File text that must show.
pub const MCODE_TEXT_PREFIX: usize = 24;

// These three are the texts of the patterns that the Windows helper gets, as .NET and JavaScript read them.
/// The panels that take a decision key: the Ask panel and the approval dialog with its sub-steps.
pub const MCODE_CHOICE_PANEL_ROW: &str =
    r"\s*╭─ (?:Ask|Cancel this question\?|◆ Approval required|◆ Save permission rule|× Deny action) .*";
/// Also the panel that applies a decision: a message typed under one of these panels would answer it.
pub const MCODE_KEY_PANEL_ROW: &str = r"\s*╭─ (?:Ask|Cancel this question\?|◆ Approval required|◆ Save permission rule|× Deny action|◌ Applying permission…) .*";
/// The status line of `Zk` when `Xk` cut the evidence to 6 rows: `Details 6 of 9 lines · Ctrl+E review all`, `6/9 · Ctrl+E`, or the forms
/// with `PgUp/PgDn` while it scrolls.
pub const MCODE_DETAILS: &str = r"(?:Details )?\d+(?:-\d+)?(?: of |/)\d+\b.*(?:Ctrl\+E|PgUp/PgDn).*";

/// The last frame with a title on the screen: `╭─ <title> … ╮`, `│ body │`, `├─┤`, `│ footer │`, `╰─╯`.
struct Frame {
    title: String,
    body: Vec<String>,
    footer: String,
}

impl Frame {
    fn last(screen: &str, title: &str) -> Option<Self> {
        let starts = |line: &str, start: &str| trim_start(line).starts_with(start);
        let lines: Vec<&str> = screen.split('\n').collect();
        let top = lines.iter().rposition(|line| starts(line, &format!("╭─ {title} ")))?;
        let inner = &lines[top + 1..];
        let inner = &inner[..inner.iter().position(|line| starts(line, "╰"))?];
        let split = inner.iter().position(|line| starts(line, "├"));
        let (body, footer) = split.map_or((inner, &[][..]), |split| (&inner[..split], &inner[split + 1..]));
        let content = |lines: &[&str]| lines.iter().map(|line| frame_content(line).to_owned()).collect::<Vec<_>>();
        Some(Self { title: lines[top].to_owned(), body: content(body), footer: content(footer).join(" ") })
    }

    /// The title ends with exactly this tool label: ` Bash ─╮` of `Mcp x Bash` is another tool.
    fn is_of_tool(&self, tool: &Units) -> bool {
        trim_end(&self.title).ends_with(&format!("─ {} ─╮", screen_text(&mcode_tool_label(tool))))
    }
}

/// A row without its borders and the spaces before the right one.
fn frame_content(line: &str) -> &str {
    let line = trim_start(line).strip_prefix("│ ").unwrap_or(line);
    trim_end(line).strip_suffix('│').map_or(line, trim_end)
}

/// The Ask panel of one step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AskView {
    /// The option list, with the selected option numbers of a multiple choice step.
    List(BTreeSet<usize>),
    /// The text field of Other: the compacted text after the question, and the field rows without the `›` marker, so that a folded paste
    /// (`[paste #1 +24 lines]`) can be checked.
    Text { typed: Units, lines: Vec<String> },
}

/// An option row: its mark (a multiple choice), its digit, and the text after it.
fn option_row(line: &str, multi_select: bool) -> Option<(bool, usize, &str)> {
    let line = line.strip_prefix(if multi_select { ['→', ' '] } else { ['›', ' '] })?.strip_prefix(' ')?;
    let (marked, line) = match line.strip_prefix("● ") {
        Some(rest) if multi_select => (true, rest),
        _ if multi_select => (false, line.strip_prefix("○ ")?),
        _ => (false, line),
    };
    let digit = line.chars().next()?.to_digit(10).filter(|digit| *digit > 0)?;
    let text = line[1..].strip_prefix("  ")?;
    let one_line = !text.contains(['\n', '\r', '\u{2028}', '\u{2029}']);
    (!text.is_empty() && one_line).then_some((marked, digit as usize, text))
}

/// The Ask panel of step `index` of these questions: the step count in the title, the question text, the option rows in order with their
/// numbers, the Other row, and no goal countdown.
pub fn mcode_ask_view(screen: &str, questions: &[Question], index: usize) -> Option<AskView> {
    let frame = Frame::last(screen, "Ask")?;
    let question = questions.get(index)?;
    let steps = match questions.len() {
        1 => " 1 of 1 ─╮".to_owned(),
        total => format!("/{total} answered ─╮"),
    };
    let counts_down = |line: &String| line.contains("Auto-continue in ") || line.contains("Time is up");
    if !frame.title.contains(&steps) || frame.body.iter().any(counts_down) {
        return None;
    }
    let row = |line: &String| option_row(line, question.multi_select).is_some();
    let first = frame.body.iter().position(row);
    if !compact_includes(&frame.body[..first.unwrap_or(frame.body.len())].concat(), &question.question) {
        return None;
    }
    if frame.footer.contains("Type your answer") {
        return text_view(&frame.body, &question.question);
    }
    list_view(&frame, question, first?)
}

/// In the text field mode the body shows the typed text after the question.
fn text_view(body: &[String], asked: &Units) -> Option<AskView> {
    let (text, asked_units) = (compact_units(&Units::from(body.concat().as_str())), compact_units(asked));
    let typed = Units::from(text[position_of(&text, &asked_units)? + asked_units.len()..].to_vec());
    let asked_rows = (1..=body.len()).find(|rows| compact_includes(&body[..*rows].concat(), asked)).unwrap_or(0);
    let field = body[asked_rows..].iter().map(|line| line.trim_start_matches([' ', '│', '┃', '>', '›', '❯']));
    Some(AskView::Text { typed, lines: field.filter(|line| !line.is_empty()).map(str::to_owned).collect() })
}

fn list_view(frame: &Frame, question: &Question, first: usize) -> Option<AskView> {
    let row = |line: &'_ String| option_row(line, question.multi_select).is_some();
    let mut marks = BTreeSet::new();
    let mut next = first;
    for (index, label) in question.options.iter().enumerate() {
        let found = next + frame.body[next..].iter().position(row)?;
        let (marked, digit, text) = option_row(&frame.body[found], question.multi_select)?;
        let rest = text.strip_prefix(&screen_text(label))?;
        if digit != index + 1 || !(rest.is_empty() || rest.starts_with("  ")) {
            return None;
        }
        if marked {
            marks.insert(digit);
        }
        next = found + 1;
    }
    let other = if question.multi_select {
        "   o  Other…".to_owned()
    } else {
        format!(" {}  Other…", question.options.len() + 1)
    };
    let cursor = if question.multi_select { ['→', ' '] } else { ['›', ' '] };
    let is_other = |line: &String| line.strip_prefix(cursor).is_some_and(|line| line.starts_with(&other));
    let rest = &frame.body[next..];
    let keys = if question.multi_select { "Space toggle" } else { " select " };
    let complete = rest.iter().any(is_other)
        && !rest.iter().any(|line| row(line) && !is_other(line))
        && frame.footer.contains(keys);
    complete.then_some(AskView::List(marks))
}

/// The mcode tool label of the approval title: `-` and `_` become spaces, then the first letter is upper case (`$K`).
pub fn mcode_tool_label(name: &Units) -> Units {
    static LOWER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Ll}").expect("a constant pattern"));
    let is_mark = |unit: u16| unit == u16::from(b'-') || unit == u16::from(b'_');
    let mut units = Vec::new();
    let mut after_mark = false;
    for &unit in name.as_slice() {
        if !is_mark(unit) {
            units.push(unit);
        } else if !after_mark {
            units.push(u16::from(b' '));
        }
        after_mark = is_mark(unit);
    }
    let text = Units::from(units).trim();
    let units = text.as_slice();
    if units.is_empty() {
        return Units::from("Unknown");
    }
    match char::decode_utf16(units.iter().copied()).next() {
        Some(Ok(first)) if LOWER.is_match(first.encode_utf8(&mut [0; 4])) => {
            let upper = first.to_uppercase().flat_map(|char| char.encode_utf16(&mut [0; 2]).to_vec());
            Units::from(upper.chain(units[first.len_utf16()..].iter().copied()).collect::<Vec<_>>())
        }
        _ => text,
    }
}

/// A row of the approval list. A description can follow after two spaces.
fn list_row(text: &str) -> Regex {
    pattern(&format!(r"^(?:› |  ){text}(?:\s{{2,}}\S.*)?$"))
}

static ALLOW_ONCE: LazyLock<Regex> =
    LazyLock::new(|| list_row("1 Allow(?: for this conversation| this conversation| conversation)?"));
static ALWAYS: LazyLock<Regex> = LazyLock::new(|| list_row("2 Always allow(?: matching actions| matching)?"));
static DENY: LazyLock<Regex> = LazyLock::new(|| list_row("([23]) Deny(?: and guide MCode| and guide)?"));

/// A row of a panel that takes a decision key.
fn shows_choice_panel(screen: &str) -> bool {
    static PANEL: LazyLock<Regex> =
        LazyLock::new(|| pattern(&format!(r"(?:^|[\n\r\u{{2028}}\u{{2029}}]){MCODE_CHOICE_PANEL_ROW}")));
    PANEL.is_match(screen)
}

/// A text as the check compares it: no white space, and no control character (mcode strips them before it shows a text).
pub(super) fn mcode_squeeze(text: &str) -> String {
    text.chars().filter(|char| !js::is_white_space(*char) && !char.is_control()).collect()
}

/// The Command or File item of an mcode approval card.
pub fn mcode_approval_item(approval: &Approval) -> Option<&DisplayItem> {
    approval.item(&["Command", "File"])
}

/// The Command or File text of the dialog as mcode shows it, and if mcode cut it. A command: the `  $ ` (or `  › `) row and its wrapped rows,
/// without the marker column (`XK`), cut when the `Zk` status line follows. A file: the path of the first `  ┌ <path> · …` header row
/// (launcher `wD`), cut when `tu` ended the row with `…` before the first ` · `.
fn dialog_text(rows: &[String], is_file: bool) -> Option<(String, bool)> {
    static DETAILS: LazyLock<Regex> = LazyLock::new(|| pattern(&format!(r"^\s*{MCODE_DETAILS}$")));
    if is_file {
        let shown = rows.iter().find_map(|row| row.strip_prefix("  ┌ "))?;
        return match shown.split_once(" · ") {
            Some((path, _)) => Some((path.to_owned(), false)),
            None => shown.strip_suffix('…').map(|path| (path.to_owned(), true)),
        };
    }
    // A wrapped row has four spaces in place of `  $ `.
    let wrapped = |row: &&String| {
        row.strip_prefix("    ")
            .is_some_and(|row| row.trim_start_matches(' ').starts_with(|char| !js::is_white_space(char)))
    };
    let start = |row: &String| row.starts_with("  $ ") || row.starts_with("  › ");
    let first = rows.iter().position(start)?;
    let end = first + 1 + rows[first + 1..].iter().take_while(wrapped).count();
    let text = rows[first..end].iter().map(|row| row.chars().skip(4).collect::<String>()).collect();
    Some((text, rows[end..].iter().any(|row| DETAILS.is_match(row))))
}

/// These body rows show the Command or File text of the card: the whole text, white space aside. Only when mcode cut it, the shown text may be
/// a part of it from the start, with at least `MCODE_TEXT_PREFIX` characters.
fn text_shown(rows: &[String], item: Option<&DisplayItem>) -> bool {
    let shown = || {
        let item = item?;
        let want = mcode_squeeze(&screen_text(&item.text));
        if want.is_empty() {
            return None;
        }
        let (text, cut) = dialog_text(rows, item.label == "File")?;
        let seen = mcode_squeeze(&text);
        let is_start = js::utf16_len(&seen) >= MCODE_TEXT_PREFIX && seen.len() < want.len() && want.starts_with(&seen);
        Some(seen == want || (cut && is_start))
    };
    shown().unwrap_or(false)
}

const APPROVAL: &str = "◆ Approval required";

/// The approval list of this tool and this Command or File text: the `◆ Approval required` title with exactly the tool label, the text in the
/// body above the rows, the last rows `1 Allow…`, an optional `2 Always allow…`, and the Deny row with the next number, and `Esc deny` in the
/// footer. The result tells if the list has the `2 Always allow…` row.
pub fn mcode_approval_view(screen: &str, tool: &Units, item: Option<&DisplayItem>) -> Option<bool> {
    let Frame { body, footer, .. } = Frame::last(screen, APPROVAL).filter(|frame| frame.is_of_tool(tool))?;
    if !footer.contains("Esc deny") {
        return None;
    }
    let deny = body.iter().rposition(|line| DENY.is_match(line))?;
    let always = &DENY.captures(&body[deny])?[1] == "3";
    let allow = deny.checked_sub(if always { 2 } else { 1 })?;
    let listed = ALLOW_ONCE.is_match(&body[allow]) && (!always || ALWAYS.is_match(&body[deny - 1]));
    (listed && text_shown(&body[..allow], item)).then_some(always)
}

/// The confirm step of `2 Always allow` for this tool: `◆ Save permission rule`, `Always allow matching actions?`, `Enter save…`.
pub fn mcode_save_rule_view(screen: &str, tool: &Units) -> bool {
    Frame::last(screen, "◆ Save permission rule").is_some_and(|frame| {
        frame.is_of_tool(tool)
            && frame.body.iter().any(|line| js::trim(line) == "Always allow matching actions?")
            && frame.footer.contains("Enter save")
    })
}

/// The kitty window of a live mcode, with its hook record: the mcode PID with its start ticks, and the kitty checks of agy (an ancestor kitty
/// and a socket of this user). A record without kitty remote control gives `None` with no kitty call.
pub fn mcode_target(records_dir: &str, id: &str, tools: &KittyTools) -> Option<(AgyRecord, KittyTarget)> {
    if !is_mcode_session_id(id) || records_dir.is_empty() {
        return None;
    }
    let record = read_agy_record(records_dir, id, &tools.home, Platform::CURRENT)
        .filter(|record| record.is_live(&tools.start_of))?;
    let target = record.focus_target(&tools.proc_dir)?;
    Some((record, target))
}

/// `part.toLocaleLowerCase()` of V8, where `part` is `whole` or a cut of it (`split`, `trim`), and `whole` comes from JSON. V8 uses the rules of the
/// system language only for a text with a character above U+00FF and for a cut of 13 or more units, which points into its source
/// (`SlicedString`). So in Turkish the label `INDIGO COLOR ONE` gets an `i`, and the same text before a comma gets an `ı`.
fn locale_lower_case(part: &str, whole: &str) -> String {
    const MIN_SLICE: usize = 13;
    let is_slice = part.len() < whole.len() && js::utf16_len(part) >= MIN_SLICE;
    if !is_slice && part.chars().all(|char| char <= '\u{ff}') {
        return part.to_lowercase();
    }
    match system_language(|name| std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())).as_str() {
        "tr" | "tur" | "az" | "aze" => turkish_dots(part).to_lowercase(),
        "lt" | "lit" => lithuanian_dots(part).to_lowercase(),
        _ => part.to_lowercase(),
    }
}

/// The language of the locale variables that ICU reads in Node, as it is written there: also a code of three letters, for example `tur`. The sort
/// order of `js::locale_compare` does not tell it: the collator has no Azerbaijani order in az_IR (D-17). Windows has no such variables, but there
/// ASB refuses each Other text (`mcode_answer_input`).
fn system_language(variable: impl Fn(&str) -> Option<String>) -> String {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(variable).unwrap_or_default();
    let name = locale.split(['.', '@']).next().unwrap_or_default();
    name.split(['_', '-']).next().unwrap_or_default().to_ascii_lowercase()
}

/// The capitals whose dot has a rule in Turkish and Azerbaijani (`tr` and `az` in `SpecialCasing.txt`), in lower case: `I` is the capital of `ı`, or
/// of `i` when a dot follows, which then goes away.
fn turkish_dots(text: &str) -> String {
    let mut result = String::new();
    let mut chars = text.chars();
    while let Some(char) = chars.next() {
        match char {
            'İ' => result.push('i'),
            'I' => {
                let rest = chars.as_str();
                if let Some((at, DOT_ABOVE)) = mark_above(rest) {
                    result.push('i');
                    result.push_str(&rest[..at]);
                    chars = rest[at + DOT_ABOVE.len_utf8()..].chars();
                } else {
                    result.push('ı');
                }
            }
            _ => result.push(char),
        }
    }
    result
}

/// The same for Lithuanian (`lt`): the dot stays before another accent above.
fn lithuanian_dots(text: &str) -> String {
    let mut result = String::new();
    for (index, char) in text.char_indices() {
        let accent = match char {
            'Ì' => Some('\u{300}'),
            'Í' => Some('\u{301}'),
            'Ĩ' => Some('\u{303}'),
            _ => None,
        };
        let has_accent = || mark_above(&text[index + char.len_utf8()..]).is_some();
        if accent.is_some() {
            result.extend(['i', DOT_ABOVE]);
            result.extend(accent);
        } else if matches!(char, 'I' | 'J' | 'Į') && has_accent() {
            result.extend(char.to_lowercase());
            result.push(DOT_ABOVE);
        } else {
            result.push(char);
        }
    }
    result
}

const DOT_ABOVE: char = '\u{307}';

/// mcode reads an Other text that is an option number, label, or a comma list of them as those options (`Z3`): such a text is refused.
fn is_other_text(value: &Units, question: &Question) -> bool {
    let text = screen_text(value);
    if js::trim(&text).is_empty() || value.len() > MAX_OTHER || text.chars().any(char::is_control) {
        return false;
    }
    let count = question.options.len() as f64;
    let is_option = |part: &str| {
        let number = js::parse_number(part);
        let lower = locale_lower_case(part, &text);
        let is_label = |label| {
            let label = screen_text(label);
            locale_lower_case(js::trim(&label), &label) == lower
        };
        (number.fract() == 0.0 && (1.0..=count).contains(&number)) || question.options.iter().any(is_label)
    };
    if question.multi_select {
        !text.split([',', '，', '、']).map(js::trim).filter(|part| !part.is_empty()).all(is_option)
    } else {
        !is_option(js::trim(&text))
    }
}

/// These answer items fit the steps: known option labels, and either marked options or one usable Other text for each step.
pub fn mcode_answer_fits(questions: &[Question], items: &[AnswerItem]) -> bool {
    let fits = |(question, item): (&Question, &AnswerItem)| {
        // The panel keeps either the marked options or one Other text.
        item.other.as_ref().is_none_or(|other| item.selected.is_empty() && is_other_text(other, question))
            && item.selected.iter().all(|label| question.number_of(label) > 0)
    };
    !questions.is_empty() && items.len() == questions.len() && questions.iter().zip(items).all(fits)
}

/// The event that opened a request is not newer than the request: a newer one is another request, whose POST can have failed.
pub(super) fn is_of_request(at_ms: f64, request_at_ms: Option<f64>) -> bool {
    request_at_ms.is_some_and(|request_at_ms| at_ms <= request_at_ms)
}

/// The window with the memory that a key went out. A key counts as sent before kitty answers: a failed call can still have typed it.
struct Keys<'a> {
    window: KittyWindow<'a>,
    sent: bool,
}

impl<'a> Keys<'a> {
    fn new(target: &'a KittyTarget, tools: &'a KittyTools<'a>) -> Self {
        Self { window: KittyWindow::new(target, tools), sent: false }
    }

    fn type_keys(&mut self, keys: &str) -> Result<(), RunError> {
        self.sent = true;
        self.window.type_keys(keys).map(drop)
    }

    fn press(&mut self, key: &str) -> Result<(), RunError> {
        self.sent = true;
        self.window.press(key).map(drop)
    }

    fn paste(&mut self, text: &str) -> Result<(), RunError> {
        self.sent = true;
        self.window.call("send-text", &["--bracketed-paste=enable", "--stdin"], Some(text)).map(drop)
    }

    fn settled_screen(&self) -> Result<String, RunError> {
        self.window.settle(SETTLE);
        self.window.screen()
    }

    /// The outcome of a mismatch or an error.
    fn stop(&self) -> KeyOutcome {
        if self.sent { KeyOutcome::Unknown } else { KeyOutcome::Failed }
    }
}

/// Types a phone answer into the mcode Ask panel. `Done` when the panel left each step after its key, `Closed` when no Ask panel shows before
/// the first key or the last `ask_user` call is newer than the request (`request_at_ms`) or unknown, `Failed` (nothing typed) on a mismatch
/// before the first key, and `Unknown` once a key went out without that proof.
pub fn answer_mcode_in_kitty(
    records_dir: &str,
    id: &str,
    questions: &[Question],
    items: &[AnswerItem],
    request_at_ms: Option<f64>,
    tools: &KittyTools,
) -> KeyOutcome {
    if !mcode_answer_fits(questions, items) {
        return KeyOutcome::Failed;
    }
    let Some((_, target)) = mcode_target(records_dir, id, tools) else { return KeyOutcome::Failed };
    // The hook saves the time of each `ask_user` call before its POST.
    let ask_at_ms = read_mcode_ask_at_ms(records_dir, id, Platform::CURRENT);
    if !ask_at_ms.is_some_and(|at_ms| is_of_request(at_ms, request_at_ms)) {
        return KeyOutcome::Closed;
    }
    let mut keys = Keys::new(&target, tools);
    type_answers(&mut keys, questions, items).ok().flatten().unwrap_or_else(|| keys.stop())
}

/// `None` is a mismatch.
fn type_answers(keys: &mut Keys, questions: &[Question], items: &[AnswerItem]) -> Result<Option<KeyOutcome>, RunError> {
    let mut screen = keys.window.screen()?;
    for (index, item) in items.iter().enumerate() {
        let Some(AskView::List(marks)) = mcode_ask_view(&screen, questions, index) else {
            let closed = index == 0 && Frame::last(&screen, "Ask").is_none();
            return Ok(closed.then_some(KeyOutcome::Closed));
        };
        if !type_step(keys, questions, index, item, marks)? {
            return Ok(None);
        }
        screen = keys.settled_screen()?;
        let next_shows = index + 1 == questions.len() || mcode_ask_view(&screen, questions, index + 1).is_some();
        if mcode_ask_view(&screen, questions, index).is_some() || !next_shows {
            return Ok(Some(KeyOutcome::Unknown));
        }
    }
    Ok(Some(KeyOutcome::Done))
}

/// Types the answer to one step; `false` on a mismatch.
fn type_step(
    keys: &mut Keys,
    questions: &[Question],
    index: usize,
    item: &AnswerItem,
    mut marks: BTreeSet<usize>,
) -> Result<bool, RunError> {
    let question = &questions[index];
    if let Some(other) = &item.other {
        keys.type_keys("o")?;
        if !matches!(mcode_ask_view(&keys.settled_screen()?, questions, index), Some(AskView::Text { .. })) {
            return Ok(false);
        }
        keys.paste(&other.to_string_lossy())?;
        let Some(AskView::Text { typed, lines }) = mcode_ask_view(&keys.settled_screen()?, questions, index) else {
            return Ok(false);
        };
        let shown = position_of(typed.as_slice(), &compact_units(other)).is_some();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        if !shown && !typed_as_one(other.clone(), &lines) {
            return Ok(false);
        }
        return keys.press("enter").map(|()| true);
    }
    if !question.multi_select {
        let number = item.selected.first().map_or(0, |label| question.number_of(label));
        return keys.type_keys(&number.to_string()).map(|()| true);
    }
    let wanted: BTreeSet<usize> = item.selected.iter().map(|label| question.number_of(label)).collect();
    for number in 1..=question.options.len() {
        if marks.contains(&number) == wanted.contains(&number) {
            continue;
        }
        keys.type_keys(&number.to_string())?;
        match mcode_ask_view(&keys.settled_screen()?, questions, index) {
            Some(AskView::List(after)) if after.contains(&number) == wanted.contains(&number) => marks = after,
            _ => return Ok(false),
        }
    }
    if marks != wanted {
        return Ok(false);
    }
    keys.press("enter").map(|()| true)
}

/// Allows (key `2`, `Always allow matching actions`, then Enter on its confirm step) or denies (Esc) the mcode approval list of this tool and
/// this Command or File text. mcode has no one-time allow: key `1` would save a conversation rule, so it is never typed, and a list without the
/// `2 Always allow…` row (where `2` denies) gets no key. `Done` when the list or its confirm step left after the keys, `Closed` when the session
/// asks no approval now or the hook record is newer than the request, `Failed` when no key went out, and `Unknown` once a key went out without
/// that proof.
pub fn approve_mcode_in_kitty(
    records_dir: &str,
    id: &str,
    approval: &Approval,
    decision: Decision,
    request_at_ms: Option<f64>,
    tools: &KittyTools,
) -> KeyOutcome {
    let Some(tool) = approval.item(&["Tool"]).filter(|_| decision != Decision::AllowAlways) else {
        return KeyOutcome::Failed;
    };
    let Some((record, target)) = mcode_target(records_dir, id, tools) else { return KeyOutcome::Failed };
    if !waits_for_decision(&record, request_at_ms) {
        return KeyOutcome::Closed;
    }
    let mut keys = Keys::new(&target, tools);
    type_decision(&mut keys, &tool.text, mcode_approval_item(approval), decision).unwrap_or_else(|_| keys.stop())
}

/// The hook writes a `question` record at PermissionRequest. A later event of the session ends the approval, and a newer PermissionRequest
/// writes the record after this request opened (its wait POST can fail): the dialog is then another request.
pub(super) fn waits_for_decision(record: &AgyRecord, request_at_ms: Option<f64>) -> bool {
    record.state == AgyState::Question && is_of_request(record.state_at_ms, request_at_ms)
}

fn type_decision(
    keys: &mut Keys,
    tool: &Units,
    item: Option<&DisplayItem>,
    decision: Decision,
) -> Result<KeyOutcome, RunError> {
    let done_unless = |stays: bool| if stays { KeyOutcome::Unknown } else { KeyOutcome::Done };
    let screen = keys.window.screen()?;
    let Some(always) = mcode_approval_view(&screen, tool, item) else {
        let shown = Frame::last(&screen, APPROVAL).is_some();
        return Ok(if shown { KeyOutcome::Failed } else { KeyOutcome::Closed });
    };
    if decision == Decision::Deny {
        keys.press("escape")?;
        return Ok(done_unless(mcode_approval_view(&keys.settled_screen()?, tool, item).is_some()));
    }
    if !always {
        return Ok(KeyOutcome::Failed);
    }
    keys.type_keys("2")?;
    let after = keys.settled_screen()?;
    // No decision panel left: mcode took the rule at once (its `◌ Applying permission…` panel can show).
    if !shows_choice_panel(&after) {
        return Ok(KeyOutcome::Done);
    }
    if !mcode_save_rule_view(&after, tool) {
        return Ok(KeyOutcome::Unknown);
    }
    keys.press("enter")?;
    Ok(done_unless(mcode_save_rule_view(&keys.settled_screen()?, tool)))
}

#[cfg(test)]
mod tests {
    use super::system_language;

    /// The language of `Intl.DateTimeFormat().resolvedOptions().locale` of Node.js 24 with only these variables, where it is Turkish or not.
    #[test]
    fn the_first_locale_variable_that_is_set_gives_the_language() {
        for (variables, expected) in [
            (&[][..], ""),
            (&[("LANG", "tr_TR.UTF-8")], "tr"),
            (&[("LC_CTYPE", "tr_TR.UTF-8")], ""),
            (&[("LC_MESSAGES", "tr"), ("LANG", "en_US.UTF-8")], "tr"),
            (&[("LC_ALL", "C.UTF-8"), ("LC_MESSAGES", "tr_TR")], "c"),
            (&[("LC_ALL", ""), ("LANG", "tr_TR.UTF-8")], ""),
            (&[("LC_ALL", "tr@x.UTF-8")], "tr"),
            (&[("LC_ALL", "tr TR")], "tr tr"),
        ] {
            let variable =
                |name: &str| variables.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned());
            assert_eq!(system_language(variable), expected, "{variables:?}");
        }
    }
}
