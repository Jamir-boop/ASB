//! The texts of a card that follow the clock: the state, the times, the mute, the drawer, and the accessible name.

use super::times::{
    drawer_until_ms, limit_left, limit_text, mute_active, mute_flag_text, mute_left_text, mute_until_ms, row_meta,
    spoken_duration, spoken_limit, working_duration,
};
use super::{
    MORE_ID, MULTI_AGENT_MODE_TEXT, can_open_row, is_view_only, remote_machine, row_where, shows_action,
    shows_multi_agent_mode, state_word,
};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::logic::tooltip::failed_unread_note;

/// The times of a card. When they are equal, the card shows the same texts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowTimes {
    /// The Working time, or `""`
    pub duration: String,
    pub meta: String,
    /// The time until the usage limit resets, or `""`
    pub countdown: String,
    pub is_muted: bool,
    pub mute_time: String,
    pub mute_flag: String,
    pub is_in_drawer: bool,
    pub drawer_time: String,
}

impl RowTimes {
    pub fn new(row: &Row, now_ms: f64) -> Self {
        let is_muted = mute_active(row, now_ms);
        let mute_end = mute_until_ms(row).filter(|_| is_muted);
        let left = limit_left(row, now_ms);
        Self {
            duration: working_duration(row, now_ms),
            meta: row_meta(row, now_ms),
            countdown: if left == 0 { String::new() } else { limit_text(left) },
            is_muted,
            mute_time: mute_end.map(|until| mute_left_text(until, now_ms, false)).unwrap_or_default(),
            mute_flag: mute_flag_text(row, now_ms),
            is_in_drawer: row.truthy("drawer"),
            drawer_time: drawer_until_ms(row).map(|until| mute_left_text(until, now_ms, true)).unwrap_or_default(),
        }
    }

    pub fn is_limited(&self) -> bool {
        !self.countdown.is_empty()
    }

    fn age(&self) -> &str {
        self.meta.split(" · ").nth(1).unwrap_or_default()
    }

    /// The word in the place of the state
    pub fn state_text(&self, row: &Row) -> String {
        if self.is_limited() { format!("Resets in {}", self.countdown) } else { state_word(row).into() }
    }

    /// The age or the Working time of a Comfortable card
    pub fn comfortable_age(&self) -> &str {
        match (self.is_limited(), self.duration.is_empty()) {
            (true, _) => "",
            (false, true) => self.age(),
            (false, false) => &self.duration,
        }
    }

    /// The Working time after the state of a Compact card
    pub fn compact_time(&self) -> String {
        if self.is_limited() || self.duration.is_empty() { String::new() } else { format!(" · {}", self.duration) }
    }

    /// Where the session runs, for a Comfortable card. The separator goes with the age, so a limited view-only card shows only the machine or CLI.
    pub fn comfortable_where(&self, row: &Row) -> Option<String> {
        let place = row_where(row).map(|(_, place)| place).filter(|place| !place.is_empty())?;
        Some(if self.is_limited() { place } else { place + " ·" })
    }

    /// The texts of the More card. `None` for the card of a session.
    pub fn more_card(&self, row: &Row, is_comfortable: bool) -> Option<MoreCard> {
        let number = |key: &str| row.get(key).map_or("".into(), py::str_of);
        (row.text("id") == MORE_ID).then(|| MoreCard {
            age: format!("{} {}", if is_comfortable { "from" } else { "·" }, self.age()),
            accessible_name: format!(
                "More sessions. {} sessions after the first {}. Activate to show all cards.",
                number("asbMore"),
                number("asbLimit")
            ),
        })
    }

    /// The accessible name of a card, without its Working time
    pub fn accessible_name(&self, row: &Row, now_ms: f64) -> String {
        let state = row.text("state");
        let (is_unread, is_stored_wait) = (row.truthy("unread"), row.truthy("drawer") && state == "waiting");
        let mut name = String::from(if can_open_row(row) { "Open " } else { "Session " });
        name += &row.get("title").map_or("Untitled session".into(), py::str_of);
        name += " in ";
        name += &row.get("providerLabel").map_or("".into(), py::str_of);
        name += &format!(". {}.", state_word(row));
        let left = limit_left(row, now_ms);
        if left != 0 {
            name += &format!(" Usage limit. Resets in {}.", spoken_limit(left));
        }
        let mut add = |is_shown: bool, text: &str| {
            if is_shown {
                name += text;
            }
        };
        add(shows_multi_agent_mode(row), &format!(" {MULTI_AGENT_MODE_TEXT}"));
        add(is_unread && row.truthy("manualUnread"), " Marked as unread in ASB.");
        add(is_unread && row.truthy("nativeAttention"), " Unread in the original app.");
        add(row.truthy("pinned"), " Pinned in ASB.");
        if shows_action(row) || is_stored_wait && row.truthy("actionRequired") {
            add(true, " A user action is required in the original app.");
        } else {
            add(row.truthy("questionAttention") || is_stored_wait, " Question needs your answer.");
        }
        add(is_unread && row.truthy("retainedUnread"), " Unread retained in ASB. Use Read to clear it.");
        match row.text("lastOutcome") {
            "stopped" => add(true, " Task stopped."),
            "limit" => add(true, " Usage limit stopped the task."),
            _ if row.truthy("processEnded") && row.truthy("failedAttention") => {
                add(true, &format!(" {}", failed_unread_note(row)));
            }
            outcome if outcome == "failed" || row.truthy("failedAttention") => add(true, " Task failed."),
            _ => add(row.truthy("completionAttention"), " Task completed."),
        }
        let task = if state == "idle" { "the next task ends" } else { "this task ends" };
        add(row.truthy("discardResult"), &format!(" No dot when {task}."));
        let kept = if state == "waiting" { "" } else { " Still unread." };
        add(row.truthy("drawer"), &format!(" In the drawer.{kept}"));
        add(!self.mute_flag.is_empty(), &format!(" {}.", self.mute_flag));
        if row.truthy("remote") {
            add(true, &format!(" On {}.", remote_machine(row)));
        }
        add(row.text("surface") == "cli" || row.truthy("inTerminal"), " CLI session.");
        add(is_view_only(row), " View only.");
        if row.truthy("canFocus") {
            add(true, " Opens its kitty window.");
        } else {
            add(row.truthy("canResume"), " Resumes in a new kitty window.");
        }
        name
    }
}

/// What the card for the sessions after the card limit shows besides "More sessions" and "Show all"
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoreCard {
    pub age: String,
    pub accessible_name: String,
}

/// The accessible name while the session opens and with the Working time. `duration` is the Working time that the card shows.
pub fn spoken_name(name: &str, row: &Row, duration: &str, is_opening: bool, now_ms: f64) -> String {
    let mut spoken =
        if is_opening { format!("Opening {}", name.strip_prefix("Open ").unwrap_or(name)) } else { name.into() };
    if !duration.is_empty() {
        let seconds = (now_ms - row.millis("workingSinceMs").unwrap_or(now_ms)) / 1000.0;
        spoken += &format!(" Working time {}.", spoken_duration(seconds.floor() as i64, false));
    }
    spoken
}
