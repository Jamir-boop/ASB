//! The texts of the card tooltip and of the accessible description of a card.

use super::cards::times::{age_text, is_same_day, limit_left, local_clock_text, mute_flag_text, working_duration};
use super::cards::{
    MULTI_AGENT_MODE_TEXT, RESUME_CAPTION, RowMark, STATES, app_name, attention_indicator, background_sentence,
    is_view_only, no_open_title, remote_machine, shows_action, shows_multi_agent_mode, source_marker_color, state_word,
};
use super::layout_file::posix_path_text;
use super::py;
use super::py::time::local_time;
use super::row::{Row, RowRead};

/// The path with `~` for the home folder.
pub fn short_home_path(path: &str, home_folder: &str) -> String {
    let home_folder = if cfg!(windows) { home_folder.into() } else { posix_path_text(home_folder) };
    let mut start = home_folder.chars();
    // A Windows home (a drive or UNC root) uses a backslash; in a Linux path a backslash is part of a file name.
    let is_windows_home = match (start.next(), start.next()) {
        (Some('\\' | '/'), second) => matches!(second, Some('\\' | '/')),
        (_, second) => second == Some(':'),
    };
    let (home, separator) = if is_windows_home {
        // `str(Path(home_folder))`, which changes a Windows path only on Windows
        let home = if cfg!(windows) { home_folder.replace('/', "\\") } else { home_folder };
        let is_done = cfg!(not(windows)) || home.len() == 3;
        (if is_done { home } else { home.trim_end_matches('\\').into() }, '\\')
    } else {
        (posix_path_text(&home_folder), '/')
    };
    if path == home {
        return "~".into();
    }
    let inside = path.strip_prefix(home.trim_end_matches(separator)).filter(|rest| rest.starts_with(separator));
    inside.map_or_else(|| path.into(), |rest| format!("~{rest}"))
}

/// The note of an unread failed result: a Claude Code process that ended during a task says so.
pub fn failed_unread_note(row: &Row) -> &'static str {
    if row.truthy("processEnded") {
        "The Claude Code process ended during a task. Not read yet."
    } else {
        "Failed. Not read yet."
    }
}

/// Keep a leading '/' and '-', '_', '.' glued inside components, and allow breaks after later slashes.
pub fn tooltip_path_text(path: &str) -> String {
    let mut result = String::with_capacity(path.len() * 2);
    let is_short = path.chars().nth(1).is_none();
    for (index, char) in path.char_indices() {
        result.push(char);
        match char {
            _ if is_short => {}
            '/' if index > 0 => result.push('\u{200b}'),
            '/' | '-' | '_' | '.' => result.push('\u{2060}'),
            _ => {}
        }
    }
    result
}

/// Join the last two words with a no-break space so a wrapped tooltip note never ends with one word alone.
pub fn tooltip_note_text(value: &str) -> String {
    match value.rsplit_once(' ') {
        Some((head, tail)) if !head.is_empty() => format!("{head}\u{a0}{tail}"),
        _ => value.into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TooltipModel {
    pub path: String,
    pub full_path: String,
    pub title: String,
    /// One of `STATES`
    pub state: &'static str,
    pub state_text: String,
    pub app: String,
    pub app_color: Option<String>,
    pub indicator: Option<RowMark>,
    pub note: String,
    pub flags: String,
    pub error: String,
    pub reason: String,
    pub source: String,
    pub limit: String,
    pub background: String,
    /// `MULTI_AGENT_MODE_TEXT`, or `""`
    pub mode: String,
}

pub fn tooltip_model(
    row: &Row,
    now_ms: f64,
    home_folder: &str,
    error: &str,
    drawer_view: bool,
    background: bool,
) -> TooltipModel {
    let full_path =
        [row.text("cwd"), row.text("projectName"), "No project folder"].into_iter().find(|text| !text.is_empty());
    let full_path = full_path.unwrap_or_default();
    let working = working_duration(row, now_ms);
    let time = if working.is_empty() { age_text(row.millis("updatedAtMs"), now_ms) } else { working };
    let label = row.text("providerLabel");
    let provider = if label.is_empty() { app_name(row.text("provider")).unwrap_or("Unknown app") } else { label };
    let source_label = row.text("sourceLabel");
    let has_other_label = !source_label.is_empty() && source_label != provider;
    let mark = attention_indicator(row, true);
    // A drawer row has its unread note in each view, and its dot only where the row shows it.
    let is_hidden = matches!(mark, Some(RowMark::Dot | RowMark::Question))
        && row.truthy("drawer")
        && !row.truthy("unread")
        && !drawer_view;
    let app_color = source_marker_color(row);
    let title = row.text("title");
    TooltipModel {
        path: short_home_path(full_path, home_folder),
        full_path: full_path.into(),
        title: if title.is_empty() { "Untitled session" } else { title }.into(),
        state: STATES.into_iter().find(|state| *state == row.text("state")).unwrap_or("unknown"),
        state_text: format!("{} · {time}", state_word(row)),
        app: if has_other_label { format!("{provider} · {source_label}") } else { provider.into() },
        indicator: mark.filter(|_| !is_hidden),
        note: note_text(row, mark),
        flags: flags_text(row, now_ms),
        error: error.into(),
        reason: row.text("reason").into(),
        source: source_text(row, app_color.as_deref()),
        limit: limit_note(row, now_ms, if source_label.is_empty() { provider } else { source_label }),
        background: if background { background_sentence(row) } else { String::new() },
        mode: if shows_multi_agent_mode(row) { MULTI_AGENT_MODE_TEXT } else { "" }.into(),
        app_color,
    }
}

fn note_text(row: &Row, mark: Option<RowMark>) -> String {
    let state = row.text("state");
    let outcome = row.text("lastOutcome");
    let note = match mark {
        Some(RowMark::Question) => {
            let is_in_drawer = row.truthy("drawer") && state == "waiting";
            let needs_permission = if is_in_drawer { row.truthy("actionRequired") } else { shows_action(row) };
            if needs_permission { "Waits for your permission." } else { "Asks a question. Open the chat to answer." }
        }
        Some(RowMark::Alert) if outcome == "limit" => "Usage limit stopped the task. Not read yet.",
        Some(RowMark::Alert) => failed_unread_note(row),
        Some(RowMark::Dot) => unread_note(row),
        Some(RowMark::Stop) if outcome == "limit" => "The usage limit stopped this task.",
        Some(RowMark::Stop) => "You stopped this task.",
        Some(RowMark::Discard) if state == "idle" => "Mark next result read: no dot when the next task ends.",
        Some(RowMark::Discard) => "Mark read when done: no dot when this task ends.",
        None if row.truthy("questionPending") => "A question is still open in the chat.",
        None if matches!(state, "working" | "waiting" | "idle") => "",
        // An Unknown card says why, in the engine's words.
        None => row.text("reason"),
    };
    note.into()
}

/// Why a row has the unread dot
fn unread_note(row: &Row) -> &'static str {
    const KEPT: &str = "Unread kept in ASB. Use Read to clear it.";
    let source = row.text("pendingSource");
    let is_kept = row.truthy("retainedUnread");
    match source {
        "manual-unread" => "Marked unread in ASB.",
        "native-unread" if is_kept && !row.truthy("nativeAttention") => KEPT,
        "native-unread" => "Unread in the original app.",
        "observed-completion" if is_kept && !row.truthy("completionAttention") => KEPT,
        "observed-completion" => "Finished. Not read yet.",
        "observed-failure" => failed_unread_note(row),
        _ if is_kept && !source.is_empty() => KEPT,
        _ if row.truthy("manualUnread") => "Marked unread in ASB.",
        _ if row.truthy("failedAttention") => failed_unread_note(row),
        _ if row.truthy("nativeAttention") => "Unread in the original app.",
        _ if row.truthy("completionAttention") => "Finished. Not read yet.",
        _ => KEPT,
    }
}

/// The marks of the row, and how it opens.
fn flags_text(row: &Row, now_ms: f64) -> String {
    let words = [("pinned", "Pinned"), ("archived", "Archived"), ("drawer", "In the drawer")];
    let words = words.into_iter().filter(|(key, _)| row.truthy(key)).map(|(_, word)| word.to_owned());
    let parts = words.chain([mute_flag_text(row, now_ms)]).filter(|part| !part.is_empty());
    let mut flags = parts.collect::<Vec<_>>().join(" · ");
    if let Some(open) = open_text(row) {
        if !flags.is_empty() {
            flags += " · ";
        }
        flags += &open;
    }
    flags
}

fn open_text(row: &Row) -> Option<String> {
    let can_open = row.truthy("canOpen");
    let is_remote = row.truthy("remote");
    if is_view_only(row) || row.truthy("canFocus") {
        let machine = remote_machine(row);
        let is_cli = row.text("surface") == "cli" || row.truthy("inTerminal");
        let place = [is_remote.then(|| format!("On {machine}")), is_cli.then(|| "CLI session".into())];
        let place = place.into_iter().flatten().collect::<Vec<_>>().join(" · ");
        return Some(if is_remote {
            format!("{place}. Open it on {machine}.")
        } else if row.truthy("canFocus") {
            format!("{place}. Opens its kitty window.")
        } else {
            format!("{place}. Runs in a terminal. ASB does not open CLI sessions.")
        });
    }
    Some(if row.truthy("canResume") {
        RESUME_CAPTION.into()
    } else if row.truthy("inRune") {
        "Open in Rune now.".into()
    } else if can_open && row.truthy("opensInKitty") {
        format!("{}Opens in kitty.", if row.truthy("inTerminal") { "CLI session. " } else { "" })
    } else if can_open && row.truthy("opensInRune") {
        let choice = if row.truthy("openChoice") { " Can open on the CLI." } else { "" };
        format!("Opens in the OpenCode app.{choice}")
    } else if !can_open {
        format!("No direct link. {}", no_open_title(row))
    } else {
        return None;
    })
}

fn source_text(row: &Row, app_color: Option<&str>) -> String {
    let profile = match (row.text("sourceLabel"), row.text("sourceId")) {
        ("", "") => None,
        (label, "") => Some(format!("Profile: {label}")),
        ("", id) => Some(format!("Profile: {id}")),
        (label, id) => Some(format!("Profile: {label} ({id})")),
    };
    let marker = app_color.map(|color| format!("Profile color marker: {color}"));
    [profile, marker].into_iter().flatten().collect::<Vec<_>>().join(". ")
}

/// When the usage limit of the row resets, or nothing.
fn limit_note(row: &Row, now_ms: f64, name: &str) -> String {
    let Some(reset_ms) = row.millis("limitResetsAtMs").filter(|_| limit_left(row, now_ms) != 0) else {
        return String::new();
    };
    let (reset, now) = (local_time(reset_ms), local_time(now_ms));
    let day = if is_same_day(&reset, &now) {
        String::new()
    } else if reset.weekday == now.weekday {
        // A reset 6 to 7 days away has the weekday of today, so it also needs the date.
        format!(" {} {} {}", py::strftime("%A", &reset), reset.day, py::strftime("%B", &reset))
    } else {
        format!(" {}", py::strftime("%A", &reset))
    };
    format!("{name} is out of usage. It resets{day} at {}.", local_clock_text(reset_ms))
}

/// The accessible description of a card.
pub fn tooltip_description(model: &TooltipModel) -> String {
    let lines = [
        model.title.as_str(),
        &model.full_path,
        &model.state_text,
        &model.background,
        &model.mode,
        &model.app,
        &model.reason,
        &model.source,
        &model.limit,
        if model.note == model.reason { "" } else { &model.note },
        &model.flags,
        &model.error,
    ];
    lines.into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
}
