//! The corner buttons of a Comfortable card and the marks of each card: what they show, say, and do for a session.

use serde_json::{Value, json};

use super::copy::{COPY_KIND_KEYS, COPY_KINDS, CopyKind, MUTE_TIME_KEYS, card_copy};
use super::times::{DRAWER_CHOICES, mute_active, mute_button_tip, time_choice};
use super::{
    PANEL_GONE_TEXT, REMOTE_READ_CAPTION, RowMark, attention_indicator, drawer_offer, question_wait_note, shows_action,
};
use crate::logic::row::{Row, RowRead};
use crate::logic::zoom::zoomed;

/// What the corner buttons depend on besides the session
#[derive(Clone, Debug, PartialEq)]
pub struct CornerState {
    pub zoom: i32,
    pub column_width: i32,
    pub mute_for: &'static str,
    pub drawer_for: &'static str,
    /// `CopyKind::name`
    pub copy_kind: &'static str,
    /// The card has the hover or the key focus.
    pub is_active: bool,
    /// A request for the session runs.
    pub is_pending: bool,
    /// The check mark of a Read shows.
    pub is_read_confirmed: bool,
    /// The check mark of a copy or of a mute shows.
    pub has_copy_timer: bool,
    /// The text after a mute, which the footer shows
    pub mute_done: Option<String>,
    pub is_copy_tag_shown: bool,
    /// The Copy, Mute, and Drawer buttons exist, and the Drawer button shows or not.
    pub drawer_button: Option<bool>,
    pub now_ms: f64,
}

impl CornerState {
    /// The copy and drawer buttons show from 190 px, the mute button from 240 px.
    fn has_room(&self, width: f64) -> bool {
        self.column_width >= zoomed(width, self.zoom)
    }
}

/// A corner button as it shows now
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CornerButton {
    pub is_visible: bool,
    pub is_sensitive: bool,
    /// The classes that change, and if the button has them
    pub classes: Vec<(&'static str, bool)>,
    /// The window action of a click
    pub action: Option<&'static str>,
    /// `None` for the Read button, which shows the mark of the card
    pub icon: Option<&'static str>,
    pub tooltip: String,
    /// The accessible name
    pub name: String,
    pub description: Option<&'static str>,
    /// `None`: the button has no such state.
    pub is_busy: Option<bool>,
    pub is_disabled: bool,
}

/// The buttons that a card gets at its first hover or key focus
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverButtons {
    pub drawer: CornerButton,
    pub copy: CornerButton,
    pub mute: CornerButton,
    pub copy_kind: &'static CopyKind,
    pub is_muted: bool,
    /// The text in the place of the footer
    pub feedback: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CornerButtons {
    /// The check mark of the last Read ends now: the slot offers Discard.
    pub ends_read_check: bool,
    pub read: CornerButton,
    /// A bare mark is no control.
    pub is_read_focusable: bool,
    pub pin: CornerButton,
    pub hover: Option<HoverButtons>,
}

/// The values that decide if the buttons need an update. Compare two of them with `py::equals`.
pub fn corner_signature(row: &Row, state: &CornerState) -> Value {
    let value = |key: &str| row.get(key).cloned().unwrap_or_default();
    let copy = card_copy(row, state.copy_kind);
    json!([
        state.is_active,
        state.drawer_for,
        state.mute_for,
        state.has_room(240.0),
        mute_button_tip(row, state.mute_for, state.now_ms),
        state.mute_done,
        attention_indicator(row, true).map(|mark| format!("{mark:?}")),
        value("state"),
        value("actionRequired"),
        value("actionAttention"),
        value("unread"),
        value("discardResult"),
        value("pinned"),
        value("drawer"),
        mute_active(row, state.now_ms),
        value("title"),
        state.is_pending,
        state.is_read_confirmed,
        state.has_room(190.0),
        state.has_copy_timer,
        [copy.clone().ok(), copy.err(), Some(String::from(state.copy_kind))],
        state.is_copy_tag_shown,
    ])
}

/// The mark needs a Read: a required action counts by its own attention.
fn is_unread(row: &Row, mark: Option<RowMark>) -> bool {
    if shows_action(row) {
        row.truthy("actionAttention") || row.truthy("unread")
    } else {
        matches!(mark, Some(RowMark::Question | RowMark::Alert | RowMark::Dot))
    }
}

/// `<text>: <title of the session>`
fn named(text: &str, row: &Row) -> String {
    let title = row.get("title").map_or("Untitled session", |title| title.as_str().unwrap_or(""));
    format!("{text}: {title}")
}

pub fn corner_buttons(row: &Row, state: &CornerState) -> CornerButtons {
    let mark = attention_indicator(row, true);
    let (is_pending, is_muted) = (state.is_pending, mute_active(row, state.now_ms));
    let is_unread = is_unread(row, mark);
    let is_idle = row.text("state") == "idle";
    let is_attention = matches!(mark, Some(RowMark::Question | RowMark::Alert | RowMark::Dot));
    // An Idle row offers Discard for its next task when it has no mark. The check after a Read keeps the slot until it ends.
    let is_free = mark == Some(RowMark::Discard) || mark.is_none() && !state.is_read_confirmed;
    let offers_discard =
        !is_muted && !row.truthy("remote") && (row.text("state") == "working" && !is_attention || is_idle && is_free);
    let is_confirmed = state.is_read_confirmed && !offers_discard;
    // A remote card has no Discard: its Read slot shows the unarmed ring as an unavailable control that says why.
    let is_remote_off = row.truthy("remote")
        && matches!(row.text("state"), "working" | "idle")
        && mark.is_none()
        && !is_muted
        && !is_confirmed;
    let is_passive = mark.is_some() && !is_unread && !offers_discard && !is_confirmed;
    // A "?" or "!" disc has no plate at rest; the card hover or key focus shows it.
    let is_disc =
        matches!(mark, Some(RowMark::Question | RowMark::Alert)) && !is_passive && !offers_discard && !is_confirmed;
    let is_armed = row.truthy("discardResult");
    let can_read = (is_unread || offers_discard) && !is_pending;
    let action = match (offers_discard, is_armed) {
        (true, true) => "win.keep-result",
        (true, false) => "win.discard-result",
        (false, _) => "win.mark-read",
    };
    let mut text = match mark {
        _ if offers_discard => match (is_armed, is_idle) {
            (true, true) => "Leave next result unread: the dot shows when the next task ends",
            (true, false) => "Leave unread when done: the dot shows when this task ends",
            (false, true) => "Mark next result read: no dot when the next task ends",
            (false, false) => "Mark read when done: no dot when this task ends",
        },
        _ if shows_action(row) && is_unread => "A user action is required in the original app. Mark read in ASB",
        _ if shows_action(row) => "A user action is required in the original app",
        Some(RowMark::Stop) => "Task stopped",
        _ if is_confirmed => "Read in ASB",
        _ => "Mark read in ASB",
    }
    .to_owned();
    let note = question_wait_note(row);
    let mut name = text.clone();
    let mut description = None;
    if !note.is_empty() {
        text = format!("Mark read. {note}");
        name = "Mark read".into();
        description = Some(note);
    }
    if is_remote_off {
        name = if is_idle { "Mark next result read" } else { "Mark read when done" }.into();
        text = format!("{name}. {REMOTE_READ_CAPTION}");
        description = Some(REMOTE_READ_CAPTION);
    }
    let is_pinned = row.truthy("pinned");
    let pin_text = if is_pinned { "Unpin in ASB" } else { "Pin in ASB" };
    CornerButtons {
        ends_read_check: offers_discard && state.is_read_confirmed,
        read: CornerButton {
            is_visible: mark.is_some() || offers_discard || is_confirmed || is_remote_off,
            is_sensitive: !is_remote_off,
            classes: vec![
                ("asb-passive-indicator", is_passive),
                ("asb-read-disc", is_disc),
                ("asb-discard-button", offers_discard || is_remote_off),
                ("asb-discard-offer", offers_discard && !is_armed || is_remote_off),
                ("asb-corner-off", is_remote_off),
                ("asb-read-confirmed", is_confirmed),
                ("asb-action-pending", is_pending),
            ],
            action: can_read.then_some(action),
            icon: None,
            tooltip: text,
            name: named(&name, row),
            description,
            is_busy: Some(is_pending),
            is_disabled: !can_read,
        },
        is_read_focusable: !is_passive,
        pin: CornerButton {
            is_visible: true,
            is_sensitive: true,
            classes: vec![("asb-pinned", is_pinned), ("asb-action-pending", is_pending)],
            action: (!is_pending).then_some(if is_pinned { "win.unpin" } else { "win.pin" }),
            icon: Some(if is_pinned { "asb-pin-symbolic" } else { "asb-pin-outline-symbolic" }),
            tooltip: pin_text.into(),
            name: named(pin_text, row),
            description: None,
            is_busy: Some(is_pending),
            is_disabled: is_pending,
        },
        hover: state.drawer_button.map(|is_drawer_shown| {
            let (copy, copy_kind, done) = copy_button(row, state);
            HoverButtons {
                drawer: drawer_button(row, state, is_drawer_shown),
                copy,
                mute: mute_button(row, state, is_muted),
                copy_kind,
                is_muted,
                feedback: state.mute_done.clone().or(done.map(str::to_owned)),
            }
        }),
    }
}

fn drawer_button(row: &Row, state: &CornerState, is_shown: bool) -> CornerButton {
    let is_stored = row.truthy("drawer");
    let is_offered = is_stored || drawer_offer(row);
    // A Waiting row keeps its wait in the drawer; other rows keep their unread mark.
    let name = match (is_stored, row.text("state") == "waiting") {
        (true, true) => "Take out of drawer: waits on the board again",
        (true, false) => "Take out of drawer: unread on the board again",
        (false, _) => time_choice(&DRAWER_CHOICES, state.drawer_for).tip,
    };
    let is_enabled = is_offered && !state.is_pending;
    CornerButton {
        is_visible: state.has_room(190.0) && (is_offered || is_shown && state.is_active),
        is_sensitive: is_offered,
        classes: vec![
            ("asb-corner-off", !is_offered),
            ("asb-drawer-filled", is_stored),
            ("asb-action-pending", state.is_pending),
        ],
        action: is_enabled.then_some(if is_stored { "win.drawer-out" } else { "win.drawer-in" }),
        icon: Some(if is_stored { "asb-drawer-filled-symbolic" } else { "asb-drawer-symbolic" }),
        // The unavailable drawer keeps its control name; its tooltip and description say why it is off.
        tooltip: match (is_offered, is_stored) {
            (false, _) => PANEL_GONE_TEXT.into(),
            (true, true) => name.into(),
            (true, false) => format!("{name}. Scroll to change."),
        },
        name: named(name, row),
        description: match (is_offered, is_stored) {
            (false, _) => Some(PANEL_GONE_TEXT),
            (true, true) => None,
            (true, false) => Some(MUTE_TIME_KEYS),
        },
        is_busy: Some(state.is_pending),
        is_disabled: !is_enabled,
    }
}

/// The button with its kind, and the text after a copy.
fn copy_button(row: &Row, state: &CornerState) -> (CornerButton, &'static CopyKind, Option<&'static str>) {
    let kind = COPY_KINDS.iter().find(|kind| kind.name == state.copy_kind).unwrap_or(&COPY_KINDS[0]);
    let copy = card_copy(row, kind.name);
    let is_copied = state.has_copy_timer && copy.is_ok() && state.mute_done.is_none();
    let done = is_copied.then_some(kind.done);
    let action = format!("Copy {}", kind.object);
    let button = CornerButton {
        is_visible: state.has_room(190.0),
        is_sensitive: true,
        // With no reference to copy the button keeps its place, but has no action and says why.
        classes: vec![("asb-copy-off", copy.is_err()), ("asb-copy-confirmed", is_copied)],
        action: copy.is_ok().then_some("win.copy-reference"),
        icon: Some(match (is_copied, state.is_copy_tag_shown) {
            (true, _) => "object-select-symbolic",
            (false, true) => kind.icon,
            (false, false) => "edit-copy-symbolic",
        }),
        // The footer shows the copied text, so a copy keeps the tooltip as it is.
        tooltip: format!("{} Scroll to change the kind.", copy.as_ref().err().unwrap_or(&format!("{action}."))),
        name: named(&action, row),
        description: Some(done.unwrap_or(COPY_KIND_KEYS)),
        // Copy sends no request, so it has no pending state.
        is_busy: None,
        is_disabled: copy.is_err(),
    };
    (button, kind, done)
}

fn mute_button(row: &Row, state: &CornerState, is_muted: bool) -> CornerButton {
    let tip = mute_button_tip(row, state.mute_for, state.now_ms);
    CornerButton {
        is_visible: state.has_room(240.0),
        is_sensitive: true,
        classes: vec![("asb-mute-on", is_muted), ("asb-action-pending", state.is_pending)],
        action: (!state.is_pending).then_some(if is_muted { "win.unmute" } else { "win.mute" }),
        icon: Some(if is_muted { "preferences-system-notifications-symbolic" } else { "asb-muted-symbolic" }),
        name: named(if is_muted { "Unmute" } else { &tip }, row),
        tooltip: if is_muted { tip } else { tip + ". Scroll to change." },
        description: (!is_muted).then_some(MUTE_TIME_KEYS),
        is_busy: Some(state.is_pending),
        is_disabled: state.is_pending,
    }
}

/// The classes of a card for its mark, and what the mark is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardMark {
    pub mark: Option<RowMark>,
    /// The title is bold.
    pub is_unread: bool,
    /// A drawer row shows its stored dot or Waiting "?" only in the drawer view (`asb-drawer-lit`).
    pub is_stored: bool,
    /// A read permission wait keeps a quiet "?" with no Read action, in both views. Outside the drawer view a drawer permission wait looks read, so
    /// it shows the same quiet "?" at rest (`asb-drawer-wait`).
    pub is_stored_wait: bool,
    /// The bare "?" of a wait that is read
    pub is_passive: bool,
}

impl CardMark {
    /// The letter of the mark
    pub fn glyph(&self) -> Option<&'static str> {
        match self.mark {
            Some(RowMark::Question) => Some("?"),
            Some(RowMark::Alert) => Some("!"),
            _ => None,
        }
    }
}

/// `is_lit`: the drawer rows show their marks now.
pub fn card_mark(row: &Row, is_lit: bool) -> CardMark {
    let mark = attention_indicator(row, true);
    let is_stored =
        matches!(mark, Some(RowMark::Dot | RowMark::Question)) && row.truthy("drawer") && !row.truthy("unread");
    let is_stored_wait = is_stored && row.text("state") == "waiting" && row.truthy("actionRequired");
    CardMark {
        mark,
        is_unread: matches!(mark, Some(RowMark::Dot | RowMark::Alert)),
        is_stored,
        is_stored_wait,
        is_passive: mark == Some(RowMark::Question) && (!is_unread(row, mark) || is_stored_wait && !is_lit),
    }
}

/// The Discard ring that a Comfortable card without a mark offers; a timed mute that ends brings the offer back.
pub fn shows_discard_ring(row: &Row, now_ms: f64) -> bool {
    matches!(row.text("state"), "working" | "idle")
        && attention_indicator(row, true).is_none()
        && !mute_active(row, now_ms)
        && !row.truthy("remote")
}
