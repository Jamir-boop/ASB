//! Pure screen parsing for agy and MiniMax Code kitty prompts.

use std::sync::LazyLock;

use asb_core::js;
use asb_core::kitty_paste::collapse;
use regex::Regex;

/// App identity for screen and host rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Agy,
    Mcode,
}

impl Provider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Mcode => "mcode",
        }
    }
}

/// Prompt field lines and the screen text above the prompt border.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptLayout {
    pub zone: Option<Vec<String>>,
    pub above: String,
}

const ABOVE_TAIL: usize = 6;

const MCODE_PANEL_PREFIXES: [&str; 6] = [
    "╭─ Ask ",
    "╭─ Cancel this question? ",
    "╭─ ◆ Approval required ",
    "╭─ ◆ Save permission rule ",
    "╭─ × Deny action ",
    "╭─ ◌ Applying permission… ",
];

static ALLOW_TOOL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u:allow calling this tool\?)").expect("a fixed pattern"));
static PROMPT_DIALOG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u:allow once|permission required|run this command\?|submit answers|select an option)")
        .expect("a fixed pattern")
});

/// True when `line` is a prompt border: at least 10 characters, all box/space characters,
/// and at least one horizontal bar (`─`, `━`, `═`).
pub fn is_prompt_border(line: &str) -> bool {
    let mut count = 0usize;
    let mut has_bar = false;
    for ch in line.chars() {
        match ch {
            '─' | '━' | '═' => has_bar = true,
            '╭' | '╮' | '╰' | '╯' | '│' | '┃' | ' ' => {}
            _ => return false,
        }
        count += 1;
    }
    count >= 10 && has_bar
}

/// Parses an mcode counted top border (`─+ ↑ <digits> more ─+`) and returns the digit slice.
fn mcode_more_border(line: &str) -> Option<&str> {
    let trimmed = js::trim(line);
    let after_left = trimmed.trim_start_matches('─');
    if after_left.len() == trimmed.len() {
        return None;
    }
    let after_arrow = after_left.strip_prefix(" ↑ ")?;
    let digit_len = after_arrow.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len == 0 {
        return None;
    }
    let (digits, rest) = after_arrow.split_at(digit_len);
    let after_more = rest.strip_prefix(" more ")?;
    if after_more.is_empty() || !after_more.chars().all(|c| c == '─') {
        return None;
    }
    Some(digits)
}

/// True when any line of `screen` opens an mcode interactive key panel (Ask or approval sub-steps).
fn has_mcode_key_panel(screen: &str) -> bool {
    screen.split(['\n', '\r', '\u{2028}', '\u{2029}']).any(|line| {
        let trimmed = line.trim_start_matches(js::is_white_space);
        MCODE_PANEL_PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix))
    })
}

struct PromptBox<'a> {
    lines: Vec<&'a str>,
    top: Option<usize>,
    zone: Option<Vec<String>>,
}

fn prompt_box(screen: &str, provider: Provider) -> PromptBox<'_> {
    let lines: Vec<&str> = screen.trim_end_matches(js::is_white_space).split('\n').collect();
    let borders: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            (is_prompt_border(line) || (provider == Provider::Mcode && mcode_more_border(line).is_some())).then_some(i)
        })
        .collect();
    let top = borders.len().checked_sub(2).map(|k| borders[k]);
    let bottom = borders.last().copied();
    let (Some(top), Some(bottom)) = (top, bottom) else {
        return PromptBox { lines, top: None, zone: None };
    };
    if bottom < top + 2
        || ALLOW_TOOL.is_match(screen)
        || (provider == Provider::Mcode && has_mcode_key_panel(screen))
        || PROMPT_DIALOG.is_match(&lines[top..].join("\n"))
    {
        return PromptBox { lines, top: None, zone: None };
    }
    let mut zone: Vec<String> = lines[top + 1..bottom]
        .iter()
        .map(|line| {
            line.trim_start_matches([' ', '│', '┃', '>', '›', '❯']).trim_end_matches([' ', '│', '┃']).to_owned()
        })
        .collect();
    if provider == Provider::Mcode {
        if let Some(more) = mcode_more_border(lines[top]) {
            zone.insert(0, format!("↑ {more} more lines"));
        } else if zone.len() == 1 && zone[0] == "Ask Mcode to do anything" {
            zone[0].clear();
        }
    }
    PromptBox { lines, top: Some(top), zone: Some(zone) }
}

/// Extracts the normalized lines inside the active prompt box, or `None` when no usable prompt is shown.
pub fn prompt_zone(screen: &str, provider: Provider) -> Option<Vec<String>> {
    prompt_box(screen, provider).zone
}

/// Extracts the prompt lines and the screen text above the prompt border (excluding the mcode hint line above it).
pub fn prompt_layout(screen: &str, provider: Provider) -> PromptLayout {
    let bx = prompt_box(screen, provider);
    let (Some(zone), Some(top)) = (bx.zone, bx.top) else {
        return PromptLayout { zone: None, above: bx.lines.join("\n") };
    };
    let hint = usize::from(provider == Provider::Mcode);
    // When mcode's top border is at line 0, `top - 1` slices to index -1 (all lines except the last).
    let end = if top >= hint { top - hint } else { bx.lines.len().saturating_sub(1) };
    PromptLayout { zone: Some(zone), above: bx.lines[..end].join("\n") }
}

/// True when the last up-to-6 non-empty collapsed lines of `before` match the tail of `after`.
/// When `before` has no non-empty collapsed line, `after` must also have none.
pub fn same_above_tail(before: &str, after: &str) -> bool {
    let non_empty =
        |text: &str| -> Vec<String> { text.split('\n').map(collapse).filter(|line| !line.is_empty()).collect() };
    let a = non_empty(before);
    let b = non_empty(after);
    let n = ABOVE_TAIL.min(a.len());
    if n == 0 {
        return b.is_empty();
    }
    b.len() >= n && a[a.len() - n..] == b[b.len() - n..]
}

/// True when the area below the last prompt border (or the whole screen if there is no border)
/// displays the agy file completion list (`enter Select`).
pub fn file_list_open(screen: &str) -> bool {
    let lines: Vec<&str> = screen.split('\n').collect();
    let start = lines.iter().rposition(|line| is_prompt_border(line)).map_or(0, |i| i + 1);
    lines[start..].iter().any(|line| line.contains("enter Select"))
}
