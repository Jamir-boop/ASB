//! A Markdown subset for chat turns, as `ChatMarkdown.kt` on Android. Nothing fails, and no text gets lost.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use super::machine_text::decimal_digit;
use super::py;

/// The font sizes of the heading levels 1 to 6.
pub const MD_HEADING_PX: [i32; 6] = [17, 15, 14, 13, 13, 13];
/// Quote nesting has a limit so that a line of many `>` cannot overflow the stack; deeper text stays a paragraph.
pub const MD_MAX_QUOTE_DEPTH: usize = 8;
pub const CODE_FOLD_THRESHOLD: usize = 24;
pub const CODE_FOLD_PREVIEW: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    Start,
    Center,
    End,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    /// 0 to 3
    pub depth: usize,
    pub marker: String,
    /// The state of a `[ ]` or `[x]` item.
    pub task: Option<bool>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading { level: usize, text: String },
    Paragraph(String),
    Code { info: String, code: String },
    Items(Vec<ListItem>),
    Quote(Vec<Block>),
    Rule,
    Table { headers: Vec<String>, alignments: Vec<Alignment>, rows: Vec<Vec<String>> },
}

fn trim_start(text: &str) -> &str {
    text.trim_start_matches(py::is_space)
}

/// The blocks of a turn; text that is no other block is a paragraph. The time is linear. `quote_depth` is 0 for the text of a turn.
pub fn md_blocks(text: &str, quote_depth: usize) -> Vec<Block> {
    fn flush(out: &mut Vec<Block>, paragraph: &mut Vec<&str>) {
        if !paragraph.is_empty() {
            out.push(Block::Paragraph(paragraph.join("\n")));
            paragraph.clear();
        }
    }
    let lines: Vec<&str> = text.split('\n').map(|line| line.trim_end_matches('\r')).collect();
    let mut out = Vec::new();
    let mut paragraph = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        let trimmed = py::strip(line);
        if let Some(fence) = Fence::open(trim_start(line)) {
            flush(&mut out, &mut paragraph);
            let rest = &lines[at + 1..];
            // An unclosed fence runs to the end of the turn, as a turn cut by the PC does.
            let length = rest.iter().position(|line| fence.closes(trim_start(line))).unwrap_or(rest.len());
            out.push(Block::Code { info: fence.info.into(), code: rest[..length].join("\n") });
            at += length + 2;
        } else if trimmed.is_empty() {
            flush(&mut out, &mut paragraph);
            at += 1;
        } else if let Some((level, text)) = atx_heading(trim_start(line)) {
            flush(&mut out, &mut paragraph);
            out.push(Block::Heading { level, text: text.into() });
            at += 1;
        } else if is_thematic_break(trimmed) {
            flush(&mut out, &mut paragraph);
            out.push(Block::Rule);
            at += 1;
        } else if trimmed.starts_with('>') {
            flush(&mut out, &mut paragraph);
            let quoted = lines[at..].iter().map_while(|line| trim_start(line).strip_prefix('>'));
            let inner: Vec<&str> = quoted.map(|rest| rest.strip_prefix(' ').unwrap_or(rest)).collect();
            at += inner.len();
            let inner = inner.join("\n");
            out.push(Block::Quote(if quote_depth >= MD_MAX_QUOTE_DEPTH {
                vec![Block::Paragraph(inner)]
            } else {
                md_blocks(&inner, quote_depth + 1)
            }));
        } else if list_entry(line).is_some() {
            flush(&mut out, &mut paragraph);
            let items: Vec<ListItem> = lines[at..].iter().map_while(|line| list_entry(line)).collect();
            at += items.len();
            out.push(Block::Items(items));
        } else if let Some((headers, alignments)) = lines.get(at + 1).and_then(|next| table_header(line, next)) {
            flush(&mut out, &mut paragraph);
            at += 2;
            let body = lines[at..].iter().take_while(|line| is_table_body_line(line));
            let rows: Vec<Vec<String>> = body
                .map(|line| {
                    let mut cells = table_cells(line);
                    cells.resize(headers.len(), String::new());
                    cells
                })
                .collect();
            at += rows.len();
            out.push(Block::Table { headers, alignments, rows });
        } else {
            paragraph.push(line);
            at += 1;
        }
    }
    flush(&mut out, &mut paragraph);
    out
}

/// An opening code fence.
struct Fence<'a> {
    char: char,
    length: usize,
    info: &'a str,
}

impl<'a> Fence<'a> {
    fn open(line: &'a str) -> Option<Self> {
        let char = line.chars().next().filter(|char| matches!(char, '`' | '~'))?;
        let rest = line.trim_start_matches(char);
        let length = line.len() - rest.len();
        (length >= 3).then(|| Self { char, length, info: py::strip(rest) })
    }

    fn closes(&self, line: &str) -> bool {
        let rest = line.trim_start_matches(self.char);
        line.len() - rest.len() >= self.length && py::strip(rest).is_empty()
    }
}

/// The level and the text of a heading line.
fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let text = py::strip(rest);
    // A closing run of # is no content when a space comes before it.
    let content = text.trim_end_matches('#');
    let is_closed = content.is_empty() || content.ends_with(' ');
    Some((level, if is_closed { content.trim_end_matches(py::is_space) } else { text }))
}

fn is_thematic_break(line: &str) -> bool {
    let mut marks = line.bytes().filter(|byte| !matches!(byte, b' ' | b'\t'));
    let Some(first) = marks.next().filter(|first| matches!(first, b'-' | b'*' | b'_')) else { return false };
    marks.try_fold(1, |count, mark| (mark == first).then_some(count + 1)).is_some_and(|count| count >= 3)
}

/// A backslash escapes a pipe or a backslash after it.
fn has_unescaped_pipe(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        match (bytes[at], bytes.get(at + 1)) {
            (b'\\', Some(b'|' | b'\\')) => at += 2,
            (b'|', _) => return true,
            _ => at += 1,
        }
    }
    false
}

fn table_cells(line: &str) -> Vec<String> {
    let text = py::strip(line);
    let text = text.strip_prefix('|').unwrap_or(text);
    let mut cells = Vec::new();
    if text.is_empty() {
        return cells;
    }
    let mut cell = String::new();
    let mut chars = text.chars().peekable();
    while let Some(char) = chars.next() {
        match (char, chars.peek()) {
            ('\\', Some('|')) => {
                cell.push('|');
                chars.next();
            }
            // The inline parser takes the second backslash away.
            ('\\', Some('\\')) => {
                cell.push_str("\\\\");
                chars.next();
            }
            ('|', next) => {
                cells.push(py::strip(&cell).into());
                if next.is_none() {
                    return cells;
                }
                cell.clear();
            }
            _ => cell.push(char),
        }
    }
    cells.push(py::strip(&cell).into());
    cells
}

/// The headers and alignments when the second line is a table delimiter row with as many cells as the first one.
fn table_header(line: &str, separator: &str) -> Option<(Vec<String>, Vec<Alignment>)> {
    if !has_unescaped_pipe(line) && !has_unescaped_pipe(separator) {
        return None;
    }
    let alignment = |cell: &String| {
        let dashes = cell.strip_prefix(':').unwrap_or(cell);
        let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
        if dashes.is_empty() || dashes.contains(|char| char != '-') {
            return None;
        }
        Some(match (cell.starts_with(':'), cell.ends_with(':')) {
            (true, true) => Alignment::Center,
            (false, true) => Alignment::End,
            _ => Alignment::Start,
        })
    };
    let alignments: Vec<Alignment> = table_cells(separator).iter().map(alignment).collect::<Option<_>>()?;
    let headers = table_cells(line);
    (!headers.is_empty() && headers.len() == alignments.len()).then_some((headers, alignments))
}

fn is_table_body_line(line: &str) -> bool {
    let text = py::strip(line);
    !text.is_empty()
        && !text.starts_with('>')
        && atx_heading(text).is_none()
        && Fence::open(text).is_none()
        && !is_thematic_break(text)
        && list_entry(line).is_none()
}

/// A list line; 2 or more spaces of indent are one level, at most 4 levels (0 to 3).
fn list_entry(line: &str) -> Option<ListItem> {
    let text = trim_start(line);
    let indent = py::char_len(&line[..line.len() - text.len()]);
    let first = text.chars().next()?;
    let marker_length = if matches!(first, '-' | '*' | '+') {
        1
    } else {
        let after_digits = text.trim_start_matches(|char| decimal_digit(char).is_some());
        let digits = &text[..text.len() - after_digits.len()];
        if !(1..=9).contains(&py::char_len(digits)) || !after_digits.starts_with(['.', ')']) {
            return None;
        }
        digits.len() + 1
    };
    let (marker, rest) = text.split_at(marker_length);
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let rest = trim_start(rest);
    let task = [("[ ]", false), ("[x]", true), ("[X]", true)].into_iter().find_map(|(mark, is_done)| {
        let after = rest.strip_prefix(mark)?;
        (after.is_empty() || after.starts_with([' ', '\t'])).then(|| (is_done, trim_start(after)))
    });
    Some(ListItem {
        depth: (indent / 2).min(3),
        marker: marker.into(),
        task: task.map(|(is_done, _)| is_done),
        text: task.map_or(rest, |(_, after)| after).into(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Bold,
    Italic,
    Strike,
    Code,
    Link,
}

/// A part of [`Inline::text`] in byte offsets. Spans nest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub styles: &'static [Style],
    /// The destination of a link.
    pub href: Option<String>,
}

/// The text of one inline run without its markers, and the spans of its styles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inline {
    pub text: String,
    pub spans: Vec<Span>,
}

/// `depth` limits the nesting of styles and is 0 for the text of a block.
pub fn md_inline(text: &str, depth: usize) -> Inline {
    inline_of(&text.chars().collect::<Vec<_>>(), depth)
}

/// The deepest `md_inline` call that still reads markers.
const MAX_INLINE_DEPTH: usize = 6;
/// The most characters between the brackets of an autolink, and one more.
// shortcut: a longer autolink shows as plain text; raise when a session needs it.
const MAX_AUTOLINK: usize = 2048;

const STYLE_MARKERS: [(&str, &[Style]); 6] = [
    ("***", &[Style::Bold, Style::Italic]),
    ("**", &[Style::Bold]),
    ("__", &[Style::Bold]),
    ("~~", &[Style::Strike]),
    ("*", &[Style::Italic]),
    ("_", &[Style::Italic]),
];

fn starts_with(text: &[char], marker: &str) -> bool {
    text.len() >= marker.len() && marker.chars().eq(text[..marker.len()].iter().copied())
}

/// Finds the end markers of one run. A miss is final, and a found place stays the first one for a later start up to it, so a long line of
/// openers scans once: linear time.
struct Closers<'a> {
    text: &'a [char],
    missing: HashSet<&'static str>,
    found: HashMap<&'static str, usize>,
}

impl Closers<'_> {
    /// The first place of the closer (ASCII) at or after `start`.
    fn find(&mut self, start: usize, closer: &'static str) -> Option<usize> {
        if self.missing.contains(closer) {
            return None;
        }
        if let Some(place) = self.found.get(closer).filter(|place| **place >= start) {
            return Some(*place);
        }
        let place = (start..self.text.len()).find(|place| starts_with(&self.text[*place..], closer));
        match place {
            Some(place) => {
                self.found.insert(closer, place);
            }
            None => {
                self.missing.insert(closer);
            }
        }
        place
    }

    /// The places of the `](` and of the `)` of a link or image whose text starts at `start`.
    fn link(&mut self, start: usize) -> Option<(usize, usize)> {
        let close = self.find(start, "](")?;
        Some((close, self.find(close + 2, ")")?))
    }
}

impl Inline {
    fn push(&mut self, chars: &[char]) {
        self.text.extend(chars);
    }

    /// Adds the text between two markers with its own styles.
    fn push_inner(&mut self, chars: &[char], depth: usize) {
        if depth >= MAX_INLINE_DEPTH {
            self.push(chars);
            return;
        }
        let offset = self.text.len();
        let child = inline_of(chars, depth + 1);
        self.text += &child.text;
        self.spans.extend(child.spans.into_iter().map(|span| Span {
            start: span.start + offset,
            end: span.end + offset,
            ..span
        }));
    }

    fn push_span(&mut self, start: usize, styles: &'static [Style], href: Option<String>) {
        self.spans.push(Span { start, end: self.text.len(), styles, href });
    }
}

fn inline_of(text: &[char], depth: usize) -> Inline {
    let mut out = Inline::default();
    let mut closers = Closers { text, missing: HashSet::new(), found: HashMap::new() };
    let mut no_autolink_before = 0;
    let mut at = 0;
    while at < text.len() {
        let char = text[at];
        let offset = out.text.len();
        let can_link = !closers.missing.contains(")");
        if char == '\\' && text.get(at + 1).is_some_and(char::is_ascii_punctuation) {
            out.push(&text[at + 1..at + 2]);
            at += 2;
        } else if char == '`' {
            match closers.find(at + 1, "`") {
                Some(close) if close > at + 1 => {
                    let code = &text[at + 1..close];
                    let has_text = code.iter().any(|char| *char != ' ');
                    out.push(match code {
                        [' ', inner @ .., ' '] if has_text => inner,
                        _ => code,
                    });
                    out.push_span(offset, &[Style::Code], None);
                    at = close + 1;
                }
                _ => {
                    out.push(&['`']);
                    at += 1;
                }
            }
        } else if char == '!' && text.get(at + 1) == Some(&'[') && can_link {
            // An image shows as its alt text in brackets and is never loaded.
            if let Some((close, end)) = closers.link(at + 2) {
                out.push(&['[']);
                out.push_inner(&text[at + 2..close], depth);
                out.push(&[']']);
                at = end + 1;
            } else {
                out.push(&['!']);
                at += 1;
            }
        } else if char == '[' && can_link {
            if let Some((close, end)) = closers.link(at + 1) {
                out.push_inner(&text[at + 1..close], depth);
                let destination: String = text[close + 2..end].iter().collect();
                let href = py::split(&destination).next().unwrap_or("").to_owned();
                out.push_span(offset, &[Style::Link], Some(href));
                at = end + 1;
            } else {
                out.push(&['[']);
                at += 1;
            }
        } else if char == '<' && at >= no_autolink_before {
            let close = closers.find(at + 1, ">");
            let is_far = close.is_some_and(|close| close - at > MAX_AUTOLINK);
            let link: Option<String> = close.filter(|_| !is_far).map(|close| text[at + 1..close].iter().collect());
            if let Some(link) = link.filter(|link| is_autolink(link)) {
                out.text += &link;
                at += link.chars().count() + 2;
                out.push_span(offset, &[Style::Link], Some(link));
            } else {
                // A far `>` is the first one, so no `<` up to that distance can open an autolink: skip the search there.
                if let Some(close) = close.filter(|_| is_far) {
                    no_autolink_before = close - MAX_AUTOLINK;
                }
                out.push(&['<']);
                at += 1;
            }
        } else if let Some((marker, styles)) = STYLE_MARKERS.iter().find(|(marker, _)| starts_with(&text[at..], marker))
        {
            let start = at + marker.len();
            // An underscore is no style marker inside a word.
            let is_in_word = |close: usize| {
                let after = text.get(close + marker.len());
                char == '_' && (at > 0 && is_word(text[at - 1]) || after.is_some_and(|after| is_word(*after)))
            };
            match closers.find(start, marker).filter(|close| *close > start && !is_in_word(*close)) {
                Some(close) => {
                    out.push_inner(&text[start..close], depth);
                    out.push_span(offset, styles, None);
                    at = close + marker.len();
                }
                None => {
                    out.text += marker;
                    at = start;
                }
            }
        } else {
            out.push(&[char]);
            at += 1;
        }
    }
    out
}

/// `char.isalnum() or char == "_"`
fn is_word(char: char) -> bool {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[\p{L}\p{N}_]\z").expect("a valid pattern"));
    WORD.is_match(char.encode_utf8(&mut [0; 4])) && py::is_printable(char)
}

/// `<scheme:...>` with a letter first in the scheme and no space or bracket in the body.
fn is_autolink(body: &str) -> bool {
    static SCHEME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A\p{L}[\p{L}\p{N}+.-]*\z").expect("a valid pattern"));
    let Some((scheme, rest)) = body.split_once(':') else { return false };
    !rest.is_empty()
        && !body.contains([' ', '<', '>'])
        && SCHEME.is_match(scheme)
        && scheme.chars().all(py::is_printable)
}

/// The destination of a link that the board opens on a click: only http and https.
pub fn md_link_target(href: Option<&str>) -> Option<&str> {
    static WEB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\Ahttps?://").expect("a valid pattern"));
    href.filter(|href| WEB.is_match(href))
}

pub fn code_line_count(code: &str) -> usize {
    if code.is_empty() { 0 } else { code.matches('\n').count() + 1 }
}

/// The first `CODE_FOLD_PREVIEW` lines of a code block taller than `CODE_FOLD_THRESHOLD` while folded, or all of the code.
pub fn folded_code_text(code: &str, is_expanded: bool) -> &str {
    if is_expanded || code_line_count(code) <= CODE_FOLD_THRESHOLD {
        return code;
    }
    code.match_indices('\n').nth(CODE_FOLD_PREVIEW - 1).map_or(code, |(end, _)| &code[..end])
}

pub fn code_fold_button_text(line_count: usize, is_expanded: bool) -> String {
    if is_expanded { "Show fewer lines".into() } else { format!("Show all {line_count} lines") }
}
