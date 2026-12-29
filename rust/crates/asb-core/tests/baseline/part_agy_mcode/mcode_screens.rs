//! `test/mcode-screens.mjs`: made-up mcode 0.8.9 screens (launcher `Ge`, `$n`, `Ee`, `renderSingleOptions`) for the kitty and the Windows
//! console tests.

use asb_core::agy::request::{Approval, Question};

use super::place::{approval, question};

const WIDTH: usize = 72;
const BORDER: &str = "   ───────────────────────────────────────────────";

pub fn frame(title: &str, meta: &str, body: &[&str], footer: &str) -> String {
    let row = |text: &str| format!("   │ {text:<68} │");
    let size = |text: &str| text.chars().count();
    let line = |length: usize| "─".repeat(length);
    let mut lines = vec![format!("   ╭─ {title} {} {meta} ─╮", line(WIDTH - size(title) - size(meta) - 10))];
    lines.extend(body.iter().map(|text| row(text)));
    lines.extend([format!("   ├{}┤", line(WIDTH - 2)), row(footer), format!("   ╰{}╯", line(WIDTH - 2))]);
    lines.join("\n")
}

pub fn prompt() -> [&'static str; 3] {
    [BORDER, " ›  Ask Mcode to do anything", BORDER]
}

pub fn screen_of(panel: Option<&str>) -> String {
    ["case output"].into_iter().chain(panel).chain(prompt()).collect::<Vec<_>>().join("\n")
}

/// `screenOf` of a panel.
pub fn shown(panel: &str) -> String {
    screen_of(Some(panel))
}

pub fn fruit() -> Question {
    question("Synthetic: which fruit?", &["Kiwi", "Plum"], false)
}

pub fn size() -> Question {
    question("Synthetic: which size?", &["Small", "Large", "Huge"], false)
}

pub fn toppings() -> Question {
    question("Synthetic: which toppings?", &["Salt", "Pepper", "Lime"], true)
}

/// What the Ask panel shows beside its step.
#[derive(Clone, Copy, Default)]
pub struct Ask<'a> {
    pub marks: &'a [usize],
    /// The text field of Other.
    pub text: Option<&'a str>,
    pub countdown: bool,
}

/// The Ask panel of step `index` (a single or multiple choice list, or the text field of Other).
pub fn ask_panel(questions: &[Question], index: usize, ask: Ask) -> String {
    let (question, total) = (&questions[index], questions.len());
    let meta = if total == 1 { "1 of 1".to_owned() } else { format!("{index}/{total} answered") };
    let mut body = Vec::new();
    if total > 1 {
        let step = |at| format!(" {} Question {}", if at == index { "●" } else { "○" }, at + 1);
        body.push((0..total).map(step).collect::<String>());
    } else {
        body.push("Fruit".to_owned());
    }
    body.push(question.question.to_string_lossy());
    if ask.countdown {
        body.push("◷ Auto-continue in 0:42 with the recommended option".to_owned());
    }
    body.push(String::new());
    let enter = if index + 1 < total { "next" } else { "send" };
    let number = question.options.len() + 1;
    let footer = if let Some(text) = ask.text {
        body.push(format!("› {text}"));
        format!("Type your answer · Enter {enter} · Esc back")
    } else {
        for (at, label) in question.options.iter().enumerate() {
            let (first, label) = (at == 0, label.to_string_lossy());
            let mark = if ask.marks.contains(&(at + 1)) { "●" } else { "○" };
            body.push(if question.multi_select {
                format!("{} {mark} {}  {label}", if first { "→" } else { " " }, at + 1)
            } else {
                let more = if label == "Kiwi" { "      Green" } else { "" };
                format!("{} {}  {label}{more}", if first { "›" } else { " " }, at + 1)
            });
        }
        if question.multi_select {
            body.push("    o  Other…".to_owned());
            format!("↑↓ move · Space toggle · Enter {enter} · Esc cancel")
        } else {
            body.push(format!("  {number}  Other…      Type another answer"));
            format!("↑↓ move · 1-{number} select · Enter {enter} · Esc cancel")
        }
    };
    frame("Ask", &meta, &body.iter().map(String::as_str).collect::<Vec<_>>(), &footer)
}

/// The allow, always-allow, and Deny rows.
pub const ROWS: [&str; 3] = [
    "› 1 Allow for this conversation      Ask again in a new conversation",
    "  2 Always allow matching actions     Stop asking for the scope below",
    "  3 Deny and guide MCode             Add guidance for MCode",
];
/// The two-row list of a request with `allowAlwaysSupported` false: `2` is Deny there.
pub const NO_ALWAYS_ROWS: [&str; 2] = ["› 1 Allow for this conversation", "  2 Deny and guide MCode"];
/// The rows after a command that `Xk` cut to 6 rows: a description row and the `Zk` status line.
pub const CUT_AFTER: [&str; 2] = ["  Builds the synthetic package.", "Details 6 of 9 lines · Ctrl+E review all"];
const FOOTER: &str = "↑/↓ choose · Enter confirm · Esc deny · Ctrl+C stop";

/// The approval dialog (launcher `Lu`, `Xk`, `XK`): the command rows (`$` first, then the wrapped rest), the rows after them (the
/// description, `  <text>`, and the `Zk` status line), then the decision rows.
pub fn approval_dialog(tool: &str, rows: &[&str], command: &[&str], after: &[&str]) -> String {
    let command = command.iter().enumerate();
    let command: Vec<String> =
        command.map(|(at, line)| format!("  {}{line}", if at > 0 { "  " } else { "" })).collect();
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    frame("◆ Approval required", tool, &[&["Run this command?", ""], &command[..], after, &[""], rows].concat(), FOOTER)
}

/// The dialog of `ls -la`.
pub fn approval_panel(tool: &str, rows: &[&str]) -> String {
    approval_dialog(tool, rows, &["$ ls -la"], &[])
}

/// The Bash dialog of a command.
pub fn command_panel(command: &[&str], after: &[&str]) -> String {
    approval_dialog("Bash", &ROWS, command, after)
}

/// The write dialog of a file (launcher `wD`): the `┌ <path> · <lines> · Proposed` header, or a header that `tu` cut with `…`.
fn file_panel(header: &str) -> String {
    let rows = ["› 1 Allow for this conversation", "  2 Always allow matching actions", "  3 Deny and guide MCode"];
    let header = format!("  ┌ {header}");
    let text = ["Write this file?", "", &header, "  │ 1 synthetic", ""];
    frame("◆ Approval required", "Write file", &[&text[..], &rows].concat(), FOOTER)
}

/// The confirm step of `2 Always allow` (launcher `choose`, `confirmAlways`, `JK`, `zK`).
pub fn save_rule_panel(tool: &str) -> String {
    let note = "Future matching actions will continue without asking.";
    let body = ["Always allow matching actions?", "", "  Scope        - ls:*", "", note];
    frame("◆ Save permission rule", tool, &body, "Enter save and allow · Esc go back · Ctrl+C stop")
}

/// The panel that applies a decision.
pub fn applying_panel() -> String {
    frame("◌ Applying permission…", "Bash", &["Saving the permission rule and allowing this action…"], "")
}

pub fn deny_panel() -> String {
    frame("× Deny action", "Bash", &["Deny this action?"], "Enter deny · Esc go back · Ctrl+C stop")
}

pub const LONG_COMMAND: &str = "npm run build -- --filter @synthetic/package-with-a-long-name --verbose";
/// `LONG_COMMAND` on two rows.
pub const LONG_ROWS: [&str; 2] = ["$ npm run build -- --filter @synthetic/package-with-a-", "long-name --verbose"];
const LONG_FILE: &str = "/work/demo/some/long/folder/name/a-very-long-file-name.txt";

/// A command or file card with its dialog, and if that dialog gets a key: the text must be the whole text block, white space aside.
pub struct WholeCase {
    pub name: &'static str,
    pub card: Approval,
    pub dialog: String,
    pub keyed: bool,
}

pub fn whole_cases() -> Vec<WholeCase> {
    let command = |name, text, rows: &[&str], after: &[&str], keyed| WholeCase {
        name,
        card: approval("Allow bash?", &[("Tool", "bash"), ("Command", text)]),
        dialog: command_panel(rows, after),
        keyed,
    };
    let file = |name, text, header, keyed| WholeCase {
        name,
        card: approval("Allow write_file?", &[("Tool", "write_file"), ("File", text)]),
        dialog: file_panel(header),
        keyed,
    };
    vec![
        command("a command with more after it", "ls -la", &["$ ls -la; rm x"], &[], false),
        command("more on a wrapped row", "ls -la", &["$ ls -la;", "rm x"], &[], false),
        command("the card text only in the description", "ls -la", &["$ ls -la; rm x"], &["  $ ls -la"], false),
        command("the same command", "ls -la", &["$ ls -la"], &[], true),
        command("the same command wrapped over 2 rows", LONG_COMMAND, &LONG_ROWS, &[], true),
        command(
            "a cut command that starts the card",
            LONG_COMMAND,
            &["$ npm run build -- --filter @synthetic/"],
            &CUT_AFTER,
            true,
        ),
        command(
            "a cut command that is not the start of the card",
            LONG_COMMAND,
            &["$ npm run build -- --filter @another/pkg"],
            &CUT_AFTER,
            false,
        ),
        command(
            "a cut command shorter than 24 characters",
            LONG_COMMAND,
            &["$ npm run build -- --fil"],
            &CUT_AFTER,
            false,
        ),
        command(
            "a part of the card with no cut mark",
            LONG_COMMAND,
            &["$ npm run build -- --filter @synthetic/"],
            &[],
            false,
        ),
        file("the same file", "/work/demo/a.txt", "/work/demo/a.txt · 1 line · Proposed", true),
        file("a longer file name", "/work/demo/a.txt", "/work/demo/a.txt.bak · 1 line · Proposed", false),
        file("a cut file path that starts the card", LONG_FILE, "/work/demo/some/long/folder/name/a-ve…", true),
        file(
            "a cut file path that is not the start of the card",
            LONG_FILE,
            "/work/demo/some/long/folder/other/a-ve…",
            false,
        ),
    ]
}
