//! What the row panel of a card shows, and which presses on it count.

use std::borrow::Borrow;

use super::copy::{COPY_KINDS, card_copy, safe_copy_line};
use super::times::{
    DRAWER_CHOICES, MUTE_CHOICES, drawer_caption_text, mute_active, mute_end_text, mute_flag_text, mute_until_ms,
    time_choice,
};
use super::{
    PANEL_GONE_TEXT, PANEL_MUTE_KEYS, PANEL_MUTE_TIP, PIN_MOVE_ENDS, PanelControls, RESUME_CAPTION, RESUME_LABEL,
    RowMark, attention_indicator, can_open_row, is_view_only, pin_moves, provider_icon, question_wait_note,
    remote_machine, row_panel_controls, row_where,
};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::logic::tooltip::{TooltipModel, tooltip_model};

/// The action rows of the panel, in their order
pub const PANEL_SLOTS: [&str; 7] = ["read", "mute", "pin", "drawer", "pin-up", "pin-down", "discard"];

/// What the board knows for the panel besides the session
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelState {
    pub mute_for: &'static str,
    pub drawer_for: &'static str,
    pub copy_kind: &'static str,
    /// The time list is the one of the drawer.
    pub is_drawer_times: bool,
    /// An action of the session runs.
    pub is_pending: bool,
    pub is_opening: bool,
    pub open_error: String,
    /// The copy row that shows its check
    pub copied: Option<&'static str>,
    pub copy_error: String,
}

/// The clock and the options for the texts of the panel
#[derive(Clone, Copy, Debug)]
pub struct PanelView<'a> {
    pub now_ms: f64,
    pub home_folder: &'a str,
    pub is_drawer_view: bool,
    pub has_background_counts: bool,
}

/// The data of the panel. While they are equal, the panel keeps every widget as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelData {
    pub state: PanelState,
    pub controls: PanelControls,
    /// For Unmute: when the mute ends
    pub mute_caption: String,
    read_note: &'static str,
    unread_caption: &'static str,
    drawer_caption: String,
    pub open_caption: String,
    pub title: String,
    path: String,
    app: String,
    pub background: String,
    can_open: bool,
    can_resume: bool,
    pub has_open_choice: bool,
    is_action_required: bool,
    is_question_pending: bool,
    copies: [Result<String, String>; COPY_KINDS.len()],
    place: Option<(&'static str, String)>,
    moves: Option<(bool, bool)>,
}

/// The rows Open and Open on the CLI
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenRow {
    pub label: String,
    pub icon: &'static str,
    pub is_sensitive: bool,
    /// The look of a row that says where the session runs, because it cannot open.
    pub has_where_look: bool,
}

/// A row for one action. `None` keeps what the row has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRow {
    pub is_visible: bool,
    pub label: Option<(&'static str, &'static str)>,
    /// The accessible name, when it is not the label
    pub accessible_name: Option<&'static str>,
    pub caption: Option<String>,
    pub tooltip: Option<&'static str>,
    /// The row does nothing now.
    pub is_off: bool,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyRow {
    pub note: String,
    /// The text of the copy, or why there is none
    pub tip: String,
    pub description: String,
    pub is_available: bool,
    pub is_copied: bool,
}

/// Why the session does not open, or how it opens. `note` is the note of its tooltip.
fn open_caption(row: &Row, note: &str) -> String {
    let provider = row.text("provider");
    let caption: &str = if row.truthy("actionRequired") {
        "Waits for your permission."
    } else if row.truthy("questionPending") {
        Some(row.text("questionUnavailable")).filter(|text| !text.is_empty()).unwrap_or("Waits for your answer.")
    } else if row.truthy("processEnded") && attention_indicator(row, true) == Some(RowMark::Alert) {
        note
    } else if row.text("state") == "unknown" {
        row.text("reason")
    } else {
        ""
    };
    if !caption.is_empty() {
        return caption.into();
    }
    if row.truthy("canResume") {
        RESUME_CAPTION
    } else if row.truthy("inRune") {
        "Open in Rune now."
    } else if row.truthy("canFocus") {
        "CLI session. Opens its kitty window."
    } else if row.truthy("opensInKitty") {
        if row.truthy("inTerminal") { "CLI session. Opens in kitty." } else { "Opens in kitty." }
    } else if row.truthy("opensInRune") {
        "Opens in the OpenCode app."
    } else if row.truthy("canOpen") {
        ""
    } else if row.truthy("remote") {
        return format!("Open it on {}.", remote_machine(row));
    } else {
        match provider {
            "pi" => "ASB cannot open this Pi session. Open Pi in a terminal.",
            "mcode" => "ASB cannot open this MiniMax Code session. Open MiniMax Code in a terminal.",
            _ if row.text("surface") == "cli" => "ASB does not open CLI sessions.",
            "opencode" => "ASB cannot open OpenCode sessions.",
            _ => "ASB cannot open this session.",
        }
    }
    .into()
}

fn mute_caption(row: &Row, controls: &PanelControls, now_ms: f64) -> String {
    if controls.get("mute").is_none_or(|mute| mute.name != "unmute") || !mute_active(row, now_ms) {
        String::new()
    } else if mute_until_ms(row).is_some() {
        let flag = mute_flag_text(row, now_ms);
        format!("Until {}", flag.strip_prefix("Muted until ").unwrap_or(&flag))
    } else {
        "Until you unmute".into()
    }
}

impl PanelData {
    /// `rows` are the sessions that pass the filters. `old_controls` are the ones that the panel shows: they stay while an action of the session
    /// runs, so the rows keep their labels.
    pub fn new(
        row: &Row,
        rows: &[impl Borrow<Row>],
        state: PanelState,
        old_controls: Option<&PanelControls>,
        view: PanelView,
    ) -> Self {
        let now_ms = view.now_ms;
        let mut controls =
            old_controls.filter(|_| state.is_pending).cloned().unwrap_or_else(|| row_panel_controls(row, now_ms));
        // The only visible pin has no moves; at an end of the pins its move is unavailable.
        let moves = controls.get("pin-up").and_then(|_| pin_moves(rows, row.text("id")));
        if moves.is_none() {
            controls.0.retain(|control| !matches!(control.slot, "pin-up" | "pin-down"));
        }
        let TooltipModel { title, path, app, background, note, .. } =
            tooltip_model(row, now_ms, view.home_folder, "", view.is_drawer_view, view.has_background_counts);
        let has = |slot: &str, name: &str| controls.get(slot).is_some_and(|control| control.name == name);
        let ends_unread = row.text("state") == "working" && has("read", "mark-unread");
        Self {
            mute_caption: mute_caption(row, &controls, now_ms),
            read_note: if has("read", "mark-read") { question_wait_note(row) } else { "" },
            unread_caption: if ends_unread { "The dot shows when this task ends." } else { "" },
            drawer_caption: if has("drawer", "drawer-out") { drawer_caption_text(row, now_ms) } else { String::new() },
            open_caption: open_caption(row, &note),
            title,
            path,
            app,
            background,
            can_open: row.truthy("canOpen"),
            can_resume: row.truthy("canResume"),
            has_open_choice: row.truthy("openChoice"),
            is_action_required: row.truthy("actionRequired"),
            is_question_pending: row.truthy("questionPending"),
            copies: COPY_KINDS.map(|kind| card_copy(row, kind.name)),
            place: row_where(row),
            moves,
            state,
            controls,
        }
    }

    pub fn has_same_copies(&self, other: &Self) -> bool {
        self.copies == other.copies
    }

    /// The text of a copy row, or why there is none
    pub fn copy_value(&self, kind: &str) -> Result<&str, &str> {
        let place = COPY_KINDS.iter().position(|known| known.name == kind).unwrap_or_default();
        self.copies[place].as_deref().map_err(String::as_str)
    }

    pub fn title_line(&self) -> String {
        py::split_whitespace_join(&self.title)
    }

    pub fn title_tooltip(&self, row: &Row) -> String {
        let app_id = row.text("externalId");
        if safe_copy_line(app_id) { format!("{}\n{app_id}", self.path) } else { self.path.clone() }
    }

    pub fn error(&self) -> &str {
        if self.state.open_error.is_empty() { &self.state.copy_error } else { &self.state.open_error }
    }

    pub fn open_row(&self, row: &Row) -> OpenRow {
        let icon = provider_icon(row.text("provider"));
        if is_view_only(row) {
            let place = self.place.as_ref().map_or("", |(_, place)| place);
            let label = if row.truthy("remote") { format!("Runs on {place}") } else { "Runs in a terminal".into() };
            return OpenRow { label, icon, is_sensitive: false, has_where_look: true };
        }
        let label = if self.can_resume {
            RESUME_LABEL.into()
        } else if row.truthy("opensInRune") {
            "Open in the OpenCode app".into()
        } else {
            format!("{}{}", if self.can_open { "Open in " } else { "Opens only in " }, self.app)
        };
        // A row that cannot open has the where look; a row that opens now keeps the GTK insensitive look.
        let can_open = can_open_row(row);
        OpenRow { label, icon, is_sensitive: can_open && !self.state.is_opening, has_where_look: !can_open }
    }

    /// The panel offers the drawer now.
    pub fn has_drawer_offer(&self) -> bool {
        self.controls.get("drawer").is_some_and(|drawer| drawer.name == "drawer-in")
    }

    /// The selected choice of the time list
    pub fn selected_time(&self) -> &'static str {
        if self.state.is_drawer_times { self.state.drawer_for } else { self.state.mute_for }
    }

    /// The time list can stay open.
    pub fn can_pick_time(&self) -> bool {
        if self.state.is_drawer_times { self.has_drawer_offer() } else { self.mute_caption.is_empty() }
    }

    /// `first_slots` are the slots at the open of the panel: they keep their places until it closes, and a new one shows at the next open.
    pub fn action_row(&self, slot: &'static str, first_slots: &[&str]) -> ActionRow {
        let is_visible = first_slots.contains(&slot);
        let control = self.controls.get(slot);
        // A row whose action is no longer offered stays in its place, unavailable, with its last label and icon.
        let is_gone = is_visible && control.is_none();
        // A pin move at an end stays focusable with no action, as an unavailable copy row.
        let end = match (self.moves, slot) {
            (Some((false, _)), "pin-up") => Some(PIN_MOVE_ENDS[0].1),
            (Some((_, false)), "pin-down") => Some(PIN_MOVE_ENDS[1].1),
            _ => None,
        };
        let text = |text: &'static str| Some(text).filter(|text| !text.is_empty());
        let time_tip = |choices, name| Some(time_choice(choices, name).tip);
        let or_keys = |caption: &str| Some(if caption.is_empty() { PANEL_MUTE_KEYS } else { caption }.to_owned());
        let (mut accessible_name, mut caption, mut tooltip, mut description) = (None, None, end, None);
        match slot {
            "read" => {
                caption = (!is_gone).then(|| self.unread_caption.into());
                // Mark read on an unread "?" says that the session still waits; the row keeps one line.
                tooltip = text(self.read_note);
                description = text(self.read_note).or(text(self.unread_caption)).map(Into::into);
            }
            "drawer" => {
                caption = (!is_gone).then(|| self.drawer_caption.clone());
                tooltip = self.has_drawer_offer().then(|| time_tip(&DRAWER_CHOICES, self.state.drawer_for)).flatten();
                accessible_name = tooltip;
                description = or_keys(&self.drawer_caption);
            }
            "mute" => {
                caption = Some(self.mute_caption.clone());
                if self.mute_caption.is_empty() {
                    tooltip = Some(PANEL_MUTE_TIP);
                    accessible_name = time_tip(&MUTE_CHOICES, self.state.mute_for);
                }
                description = or_keys(&self.mute_caption);
            }
            _ => {}
        }
        ActionRow {
            is_visible,
            label: control.map(|control| (control.title, control.icon)),
            accessible_name,
            caption,
            tooltip,
            is_off: self.state.is_pending || end.is_some() || is_gone,
            description: if is_gone { Some(PANEL_GONE_TEXT.into()) } else { description },
        }
    }

    /// The copy row from the checked value: the caption or the reason, the tooltip, the description, and the copied check.
    pub fn copy_row(&self, kind: &str, copied: Option<&str>) -> CopyRow {
        let is_copied = copied == Some(kind);
        let kind = COPY_KINDS.iter().find(|known| known.name == kind).unwrap_or(&COPY_KINDS[0]);
        let value = self.copy_value(kind.name);
        let note = if is_copied { kind.done } else { value.map_or_else(|reason| reason, |_| kind.caption) };
        // The caption shows the copied text, so the tooltip keeps the reference.
        let tip = value.unwrap_or_else(|reason| reason);
        CopyRow {
            note: note.into(),
            tip: tip.into(),
            description: if is_copied { note } else { tip }.into(),
            is_available: value.is_ok(),
            is_copied,
        }
    }
}

/// When a mute or a stay in the drawer that starts now would end
pub fn time_end_text(is_drawer: bool, choice: &str, now_ms: f64) -> String {
    if is_drawer && choice == "always" { String::new() } else { mute_end_text(choice, now_ms) }
}

/// The time to the next change of the end times: just after the next minute
pub fn time_end_wait_ms(now_ms: f64) -> u64 {
    60_000 - (now_ms.max(0.0) as u64) % 60_000 + 20
}

/// A press: its time in s, and its place in the panel or in the window
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Press {
    pub at: f64,
    pub x: f64,
    pub y: f64,
}

/// The time in ms and the distance in px of a double click
#[derive(Clone, Copy, Debug)]
pub struct DoubleClick {
    pub time_ms: i32,
    pub distance: i32,
}

impl DoubleClick {
    pub fn is_in_time(self, press: Press, now: f64) -> bool {
        (now - press.at) * 1000.0 < f64::from(self.time_ms)
    }

    pub fn is_near(self, press: Press, x: f64, y: f64) -> bool {
        (x - press.x).abs() <= f64::from(self.distance) && (y - press.y).abs() <= f64::from(self.distance)
    }
}

/// The presses on the panel
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PanelPresses {
    /// `None` after a key
    pub last: Option<Press>,
    /// The press that changed the page
    pub page: Option<Press>,
}

impl PanelPresses {
    /// Keeps a press. `true` for the second press of a double click after a page change: it must do nothing.
    pub fn is_dropped(&mut self, press: Press, limit: DoubleClick) -> bool {
        let previous = self.last.replace(press);
        if let (Some(page), Some(previous)) = (self.page, previous)
            && limit.is_in_time(previous, press.at)
            && limit.is_near(page, press.x, press.y)
        {
            return true;
        }
        self.page = None;
        false
    }
}
