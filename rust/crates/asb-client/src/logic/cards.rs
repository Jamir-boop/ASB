//! The rules of a card: its mark, its words, its actions, and the tables of names, icons, and sizes.

pub mod actions;
pub mod address;
pub mod bridge;
mod combining;
pub mod copy;
pub mod corner;
pub mod ellipsis;
pub mod motion;
pub mod panel;
pub mod plan;
pub mod row_text;
pub mod source_form;
pub mod start;
pub mod times;

use std::borrow::Borrow;

use serde_json::{Value, json};

use super::colors::validate_source_color;
use super::layout_file::BoardView;
use super::py;
use super::row::{Row, RowRead};
use times::{counted, limit_left, mute_active, now_ms};

pub const APP_ID: &str = "local.asb.AgentSwitchBoard";

pub const ROW_HEIGHT: i32 = 22;
pub const COMFORTABLE_ROW_HEIGHT: i32 = 68;
/// The hover pocket ends between title lines 1 and 2 (measured in Cascadia Code NF 11 and Cantarell 11).
pub const POCKET_BOTTOM: i32 = 8;
/// With a tag out the pocket starts at the end of the provider mark (8 px inset and the 14 px mark) and fades over
/// the 7 px gap to the text edge at 29 px.
pub const POCKET_TAG_START: i32 = 22;
pub const POCKET_TAG_FADE: i32 = 7;
/// The whole-pixel ink moves of a disc glyph, in px; each has a CSS class (asb-ink-x-1, asb-ink-y2, ...).
pub const INK_MOVES: [i32; 4] = [-2, -1, 1, 2];
pub const DEFAULT_COLUMN_WIDTH: i32 = 240;
pub const TOOLTIP_WIDTH: i32 = 300;
/// Cards on the board (Preferences > Sessions); 0 shows all cards.
pub const CARD_LIMITS: [(usize, &str); 5] = [(50, "50"), (100, "100"), (200, "200"), (500, "500"), (0, "All")];
pub const DEFAULT_CARD_LIMIT: usize = 100;
// shortcut: a row ID "asb:more" (a source ID "asb" that a person typed into the source settings, with a thread "more") would show as the More
// card; app-made source IDs are "codex-<uuid>" or "claude-<uuid>", so change this ID only if a source can make it.
pub const MORE_ID: &str = "asb:more";
pub const NUMBER_HOLD_MS: u32 = 400;
pub const INACTIVE_POPOVER_MS: u32 = 100;

pub const STATES: [&str; 4] = ["working", "waiting", "idle", "unknown"];
/// The apps of a new profile
pub const SOURCE_PROVIDERS: [&str; 2] = ["codex", "claude-desktop-code"];

pub fn app_name(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "codex" => "Codex",
        "claude-desktop-code" => "Claude Desktop Code",
        "opencode" => "OpenCode",
        "antigravity" => "Antigravity CLI",
        "pi" => "Pi",
        "mcode" => "MiniMax Code",
        _ => return None,
    })
}

pub fn provider_icon(provider: &str) -> &'static str {
    match provider {
        "codex" => "asb-openai-symbolic",
        "opencode" => "asb-opencode-symbolic",
        "antigravity" => "asb-antigravity-symbolic",
        "pi" => "asb-pi-symbolic",
        "mcode" => "asb-mcode-symbolic",
        _ => "asb-claude-symbolic",
    }
}

/// The color of the profile dot, or `None` when the card has no dot.
pub fn source_marker_color(row: &Row) -> Option<String> {
    let has_more_sources =
        row.get("sourceCount").is_some_and(|count| py::is_int(count) && py::float_of(count) > Some(1.0));
    let is_shown = row.get("sourceShowMarker").is_none_or(|shown| *shown == Value::Bool(true));
    if has_more_sources && is_shown { validate_source_color(row.get("sourceColor")?).ok() } else { None }
}

/// The ms between two reads of the dashboard.
pub fn refresh_interval(dashboard: &Row) -> u32 {
    let is_fast = dashboard.get("refreshIntervalMs").is_some_and(|ms| py::is_int(ms) && ms.as_i64() == Some(2000));
    if is_fast { 2000 } else { 5000 }
}

/// `row.get(key) is True`
pub(super) fn is_true(row: &Row, key: &str) -> bool {
    row.get(key) == Some(&Value::Bool(true))
}

/// The mark of a card
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowMark {
    /// `?`
    Question,
    /// `!`
    Alert,
    /// The unread dot
    Dot,
    /// The ring of a result that counts as read
    Discard,
    /// The square of a stopped task
    Stop,
}

/// A required action shows its "?" mark; on a muted or drawer row, only a request that came after the start of the mute
/// or after the row went in the drawer (the engine then takes the row out of the drawer).
pub fn shows_action(row: &Row) -> bool {
    row.truthy("actionRequired") && (!(row.truthy("muted") || row.truthy("drawer")) || row.truthy("actionAttention"))
}

/// Return the row mark in question, alert, unread, discard, then stopped order. With drawer, a drawer row shows its stored unread mark.
/// A usage-limit stop shows the stop square only after the reset, not during the countdown.
pub fn attention_indicator(row: &Row, drawer: bool) -> Option<RowMark> {
    let state = row.text("state");
    let is_limited = || limit_left(row, now_ms()) != 0;
    let in_drawer = drawer && row.truthy("drawer");
    if shows_action(row) || row.truthy("questionAttention") || in_drawer && state == "waiting" {
        Some(RowMark::Question)
    } else if row.truthy("alert") {
        Some(RowMark::Alert)
    } else if row.truthy("unread") || in_drawer && state != "working" && !is_limited() {
        Some(RowMark::Dot)
    } else if matches!(state, "working" | "idle") && row.truthy("discardResult") {
        Some(RowMark::Discard)
    } else {
        let is_stopped = match row.text("lastOutcome") {
            "stopped" => true,
            "limit" => !is_limited(),
            _ => false,
        };
        (state == "idle" && is_stopped).then_some(RowMark::Stop)
    }
}

/// Put in drawer applies to a row with an unread dot or "!", and to a row that waits for an answer ("?").
pub fn drawer_offer(row: &Row) -> bool {
    let is_offered = match attention_indicator(row, false) {
        Some(RowMark::Dot | RowMark::Alert) => true,
        Some(RowMark::Question) => row.text("state") == "waiting",
        _ => false,
    };
    is_offered && !row.truthy("drawer")
}

/// An action of a card: `name` is the action of the window, `slot` its row in the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuAction {
    pub title: &'static str,
    pub name: &'static str,
    pub slot: &'static str,
    pub icon: &'static str,
}

fn menu_action(title: &'static str, name: &'static str) -> MenuAction {
    let (slot, icon) = match name {
        "mark-read" => ("read", "object-select-symbolic"),
        "mark-unread" => ("read", "mail-unread-symbolic"),
        "unmute" => ("mute", "preferences-system-notifications-symbolic"),
        "mute" => ("mute", "asb-muted-symbolic"),
        "unpin" => ("pin", "asb-unpin-symbolic"),
        "pin" => ("pin", "asb-pin-symbolic"),
        "pin-up" => ("pin-up", "go-up-symbolic"),
        "pin-down" => ("pin-down", "go-down-symbolic"),
        "keep-result" => ("discard", "asb-keep-symbolic"),
        "discard-result" => ("discard", "asb-discard-symbolic"),
        // drawer-out and drawer-in
        _ => ("drawer", "asb-drawer-symbolic"),
    };
    MenuAction { title, name, slot, icon }
}

pub fn row_menu_actions(row: &Row, now_ms: f64) -> Vec<MenuAction> {
    // A required action keeps its "?" mark after Read, so its own attention decides between Read and Unread.
    let is_unread = if shows_action(row) {
        row.truthy("actionAttention") || row.truthy("unread")
    } else {
        matches!(attention_indicator(row, false), Some(RowMark::Question | RowMark::Alert | RowMark::Dot))
    };
    let choose = |on: bool, yes: (&'static str, &'static str), no: (&'static str, &'static str)| {
        let (title, name) = if on { yes } else { no };
        menu_action(title, name)
    };
    let (in_drawer, is_pinned, is_muted) = (row.truthy("drawer"), row.truthy("pinned"), mute_active(row, now_ms));
    let mut actions = vec![
        choose(in_drawer || is_unread, ("Read", "mark-read"), ("Unread", "mark-unread")),
        choose(is_muted, ("Unmute", "unmute"), ("Mute", "mute")),
        choose(is_pinned, ("Unpin", "unpin"), ("Pin", "pin")),
    ];
    // The drawer comes after Pin, so Mute and Pin have the same panel rows on every card.
    if in_drawer {
        actions.push(menu_action("Take out of drawer", "drawer-out"));
    } else if drawer_offer(row) {
        actions.push(menu_action("Put in drawer", "drawer-in"));
    }
    if is_pinned {
        actions.extend([menu_action("Move pin earlier", "pin-up"), menu_action("Move pin later", "pin-down")]);
    }
    if !is_muted && !row.truthy("remote") {
        let is_armed = row.truthy("discardResult");
        if row.text("state") == "working" {
            let read = ("Mark read when done", "discard-result");
            actions.push(choose(is_armed, ("Leave unread when done", "keep-result"), read));
        // An Idle row arms its next task: when it has no mark, or when the arm is on (Keep clears it).
        } else if row.text("state") == "idle" && (is_armed || attention_indicator(row, true).is_none()) {
            let read = ("Mark next result read", "discard-result");
            actions.push(choose(is_armed, ("Leave next result unread", "keep-result"), read));
        }
    }
    actions
}

/// The action rows of the row panel, in their order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelControls(pub Vec<MenuAction>);

impl PanelControls {
    pub fn get(&self, slot: &str) -> Option<&MenuAction> {
        self.0.iter().find(|control| control.slot == slot)
    }
}

/// The row panel action rows from row_menu_actions, in its order.
pub fn row_panel_controls(row: &Row, now_ms: f64) -> PanelControls {
    let mut controls = row_menu_actions(row, now_ms);
    for control in &mut controls {
        control.title = match control.name {
            "mark-read" => "Mark read",
            "mark-unread" => "Mark unread",
            _ => control.title,
        };
    }
    PanelControls(controls)
}

pub const REMOTE_READ_CAPTION: &str = "Only for a session on this machine.";
/// The tooltips of `pin-up` on the first pin and of `pin-down` on the last pin.
pub const PIN_MOVE_ENDS: [(&str, &str); 2] =
    [("pin-up", "Already the first pin"), ("pin-down", "Already the last pin")];
pub const PANEL_MUTE_TIP: &str = "Click the time to choose it. Scroll or press Left and Right to change it.";
pub const PANEL_MUTE_KEYS: &str = "Left or Right changes the time.";
pub const PANEL_GONE_TEXT: &str = "Not available now.";
/// The key of each panel slot, and of the copy button
pub const CARD_ACTION_KEYS: [(&str, &str); 6] = [
    ("read", "Alt+R"),
    ("drawer", "Alt+D"),
    ("mute", "Alt+M"),
    ("pin", "Alt+P"),
    ("copy", "Alt+C"),
    ("discard", "Alt+W"),
];
/// Every label that a row panel slot can show while the panel is open; the panel width fits the longest at open.
pub const PANEL_SLOT_LABELS: [(&str, &[&str]); 5] = [
    ("read", &["Mark read", "Mark unread"]),
    ("mute", &["Mute", "Unmute"]),
    ("pin", &["Pin", "Unpin"]),
    ("drawer", &["Put in drawer", "Take out of drawer"]),
    (
        "discard",
        &["Mark read when done", "Leave unread when done", "Mark next result read", "Leave next result unread"],
    ),
];

/// The IDs of the visible pins, and the place of a row in them.
fn visible_pins<'a>(rows: &'a [impl Borrow<Row>], identity: &str) -> (Vec<&'a str>, Option<usize>) {
    let pins: Vec<&str> =
        rows.iter().map(Borrow::borrow).filter(|row| row.truthy("pinned")).map(|row| row.text("id")).collect();
    let index = pins.iter().position(|pin| *pin == identity);
    (pins, index)
}

/// Return the move-pin body for the visible pinned neighbor, or None at the end of the visible pins.
pub fn pin_move_body(rows: &[impl Borrow<Row>], identity: &str, is_up: bool) -> Option<Value> {
    let (pins, index) = visible_pins(rows, identity);
    let target = if is_up { index?.checked_sub(1)? } else { index? + 1 };
    Some(json!({ "targetId": pins.get(target)?, "placement": if is_up { "before" } else { "after" } }))
}

/// (earlier, later): whether each pin move has a visible neighbor; None when the row is the only visible pin.
pub fn pin_moves(rows: &[impl Borrow<Row>], identity: &str) -> Option<(bool, bool)> {
    let (pins, index) = visible_pins(rows, identity);
    let index = index.filter(|_| pins.len() >= 2)?;
    Some((index > 0, index < pins.len() - 1))
}

/// The values that decide if the attention of a row changed while a Read request ran.
pub fn attention_signature(row: &Row) -> [Value; 22] {
    [
        "unread",
        "alert",
        "questionAttention",
        "nativeUnread",
        "manualUnread",
        "nativeAttention",
        "completionAttention",
        "failedAttention",
        "retainedUnread",
        "retainedUnreadSource",
        "completionAtMs",
        "failedAtMs",
        "lastOutcome",
        "actionRequired",
        "actionAttention",
        "discardResult",
        "updatedAtMs",
        "state",
        "workingSinceMs",
        "questionPending",
        "drawer",
        "muted",
    ]
    .map(|key| row.get(key).cloned().unwrap_or_default())
}

/// The second sentence of the card "?" button and of the panel Mark read row, while the row has an unread "?".
pub fn question_wait_note(row: &Row) -> &'static str {
    const PERMISSION: &str = "The session still waits for your permission.";
    const ANSWER: &str = "The session still waits for your answer.";
    if attention_indicator(row, true) != Some(RowMark::Question) {
        ""
    } else if row.truthy("drawer") && row.text("state") == "waiting" {
        if row.truthy("actionRequired") { PERMISSION } else { ANSWER }
    } else if !shows_action(row) {
        ANSWER
    } else if row.truthy("actionAttention") || row.truthy("unread") {
        PERMISSION
    } else {
        ""
    }
}

pub fn quiet_card(row: &Row) -> bool {
    let is_waiting_for_user = ["unread", "questionAttention", "pending"].iter().any(|key| row.truthy(key));
    let is_at_rest = match row.text("state") {
        "idle" | "waiting" => true,
        "unknown" => attention_indicator(row, true).is_none(),
        _ => false,
    };
    is_at_rest && !is_waiting_for_user
}

/// The word of a state name, or Unknown.
pub(super) fn state_name_word(state: &str) -> &'static str {
    match state {
        "working" => "Working",
        "waiting" => "Waiting",
        "idle" => "Idle",
        _ => "Unknown",
    }
}

/// The card state word. An Idle row says Failed after a failed task, and Stopped after a user stop or a usage limit stop,
/// until the next task starts, also after Read. Filters and sorting keep the state names.
pub fn state_word(row: &Row) -> &'static str {
    match (row.text("state"), row.text("lastOutcome")) {
        ("idle", "failed") => "Failed",
        ("idle", "stopped" | "limit") => "Stopped",
        (state, _) => state_name_word(state),
    }
}

/// A keep or a discard just after a Read is a second press of the same button. The times are of a monotonic clock in s.
pub fn ignore_discard_after_read(action: &str, last_read_at: Option<f64>, now: f64) -> bool {
    matches!(action, "discard-result" | "keep-result") && last_read_at.is_some_and(|read_at| now - read_at < 0.5)
}

/// The GNOME text scale: gtk-xft-dpi is 1024 times the dots per inch, and 96 dpi is 1.0; unset is 1.0.
pub fn text_scale(xft_dpi: i32) -> f64 {
    if xft_dpi > 0 { f64::from(xft_dpi) / (96.0 * 1024.0) } else { 1.0 }
}

pub fn can_open_row(row: &Row) -> bool {
    row.truthy("canOpen") || row.truthy("canResume")
}

pub const RESUME_LABEL: &str = "Resume in kitty";
pub const RESUME_CAPTION: &str = "CLI session. Resumes in a new kitty window.";

pub fn is_view_only(row: &Row) -> bool {
    row.truthy("remote") || row.text("surface") == "cli" && !row.truthy("canFocus") && !row.truthy("canResume")
}

/// The name of the machine of a remote row
pub(super) fn remote_machine(row: &Row) -> String {
    let name = row.get("machineName").filter(|name| py::truthy(name));
    name.map_or("another machine".into(), py::str_of).into_owned()
}

/// The (icon, text) that says where a session runs: its machine, the CLI of a CLI session, or the terminal of an OpenCode session in one;
/// None for other rows.
pub fn row_where(row: &Row) -> Option<(&'static str, String)> {
    if row.truthy("remote") {
        Some(("asb-machine-symbolic", remote_machine(row)))
    } else if row.text("surface") == "cli" || row.truthy("inTerminal") {
        Some(("asb-terminal-symbolic", "CLI".into()))
    } else {
        row.truthy("inRune").then(|| ("asb-opencode-symbolic", "Rune".into()))
    }
}

/// The ink rows of the 12-unit footer glyphs in assets/icons: the terminal from 1 to 11, the machine from 1 to 11.5,
/// the filled command window from 2 to 10, and the filled robot from the antenna top 1 to the head bottom 11.
pub const WHERE_GLYPH_INK: [(&str, (f64, f64)); 4] = [
    ("asb-terminal-symbolic", (1.0, 11.0)),
    ("asb-machine-symbolic", (1.0, 11.5)),
    ("asb-command-symbolic", (2.0, 10.0)),
    ("asb-agent-symbolic", (1.0, 11.0)),
];

/// The background counter gaps in px at zoom 100: after the state, between the kinds, and from glyph to count.
pub fn background_gaps(view: BoardView) -> [i32; 3] {
    match view {
        BoardView::Comfortable => [12, 10, 4],
        BoardView::Compact => [10, 8, 3],
    }
}

/// A kind of background work of a row
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundCount {
    /// `command` or `agent`
    pub kind: &'static str,
    pub count: i64,
    /// `2 agents`
    pub words: String,
}

/// The background work of a row, commands first; a kind at 0 has no item.
pub fn background_counts(row: &Row) -> Vec<BackgroundCount> {
    let kinds = [("backgroundCommands", "command"), ("backgroundAgents", "agent")];
    let item = |(key, kind): (&str, &'static str)| {
        let count = row.get(key).filter(|count| py::is_int(count))?.as_i64().filter(|count| *count > 0)?;
        Some(BackgroundCount { kind, count, words: counted(count, kind) })
    };
    kinds.into_iter().filter_map(item).collect()
}

/// `1 command, 2 agents in the background.`, or "" when the row runs nothing in the background.
pub fn background_sentence(row: &Row) -> String {
    let words: Vec<String> = background_counts(row).into_iter().map(|item| item.words).collect();
    if words.is_empty() { String::new() } else { format!("{} in the background.", words.join(", ")) }
}

pub const MULTI_AGENT_MODE_TEXT: &str = "Multi-agent mode is on.";
/// The time of one step of the light on the line under the app icon
pub const THREAD_STEP_MS: u64 = 200;
/// The steps of one way of the light
pub const THREAD_STEPS: u64 = 42;
/// The length of the light in parts of the line
const THREAD_LIGHT: f64 = 0.45;

/// A Working session that can start many agents by itself
pub fn shows_multi_agent_mode(row: &Row) -> bool {
    row.text("state") == "working" && row.truthy("multiAgentModeIsOn")
}

/// The top and the bottom of the light on a line of this height. It starts just above the line.
pub fn thread_light(step: u64, height: f64) -> [f64; 2] {
    let light = THREAD_LIGHT * height;
    let top = (step % THREAD_STEPS) as f64 / THREAD_STEPS as f64 * (height + light) - light;
    [top, top + light]
}

/// The toast title that says why ASB does not open a card: the first rule that applies.
pub fn no_open_title(row: &Row) -> String {
    let provider = row.text("provider");
    if row.truthy("remote") {
        let machine = remote_machine(row);
        return format!("Runs on {machine}. Open it on {machine}.");
    }
    match provider {
        "pi" => "ASB cannot open this Pi session. Open Pi in a terminal.".into(),
        "mcode" => "ASB cannot open this MiniMax Code session. Open MiniMax Code in a terminal.".into(),
        _ if row.text("surface") == "cli" => "Runs in a terminal. ASB does not open CLI sessions.".into(),
        "opencode" => "ASB cannot open OpenCode sessions. Open it in OpenCode.".into(),
        _ => {
            let label = row.text("providerLabel");
            let app = if label.is_empty() { app_name(provider).unwrap_or("") } else { label };
            let hint = if app.is_empty() { String::new() } else { format!(" Open it in {app}.") };
            format!("ASB cannot open this session.{hint}")
        }
    }
}

/// The Grey tone of a view-only row with no attention: "quiet" keeps the Working color, "rest" also dims the state.
pub fn view_only_tone(row: &Row) -> Option<&'static str> {
    let has_attention = ["unread", "questionAttention", "pending"].iter().any(|key| row.truthy(key))
        || row.millis("limitResetsAtMs") > Some(0.0)
        || is_true(row, "limitResetsAtMs");
    let tone = if row.text("state") == "working" { "quiet" } else { "rest" };
    (is_view_only(row) && !has_attention).then_some(tone)
}
