//! Limits that more than one part uses. A limit of one part only stays with that part.

use std::sync::LazyLock;

use regex::Regex;

/// The four mutes with an end (`MUTE_DURATIONS_MS`).
pub const MUTE_DURATIONS_MS: [i64; 4] = [1_800_000, 3_600_000, 28_800_000, 86_400_000];
/// The three times in the drawer (`DRAWER_DURATIONS_MS`).
pub const DRAWER_DURATIONS_MS: [i64; 3] = [3_600_000, 28_800_000, 86_400_000];
/// Work, a question, or a permission wait with no signal in this time is not current (`ACTIVITY_WINDOW_MS`).
pub const ACTIVITY_WINDOW_MS: i64 = 6 * 60 * 60 * 1000;
/// The largest title of a row, in code points (`TITLE_LIMIT`).
pub const TITLE_LIMIT: usize = 300;
/// A record of `pending.json` that ASB did not see for this time goes (`RECORD_KEEP_MS`).
pub const RECORD_KEEP_MS: i64 = 30 * 86_400_000;
/// The time of the last sight in a record moves at most once in this time (`RECORD_TOUCH_MS`).
pub const RECORD_TOUCH_MS: i64 = 86_400_000;

/// The incoming messages of the dashboard (`MAX_SESSION_MESSAGES`), and how long each one stays (`SESSION_MESSAGE_WINDOW_MS`).
pub const MAX_SESSION_MESSAGES: usize = 50;
pub const SESSION_MESSAGE_WINDOW_MS: i64 = 120_000;

/// The messages of one activity reply between group machines (`MAX_ACTIVITY_MESSAGES`, `MAX_ACTIVITY_BYTES`).
pub const MAX_ACTIVITY_MESSAGES: usize = 20_000;
pub const MAX_ACTIVITY_BYTES: usize = 16 * 1024 * 1024;
/// The largest usual reply of a group member, in bytes (`MAX_REPLY_BYTES` of `src/machine-peers.mjs`).
pub const MAX_MEMBER_REPLY_BYTES: usize = 4 * 1024 * 1024;

/// The turns of one chat page (`CHAT_HISTORY_LIMIT`), and the largest chat reply, in bytes (`MAX_REPLY_BYTES` of the chat readers).
pub const CHAT_HISTORY_LIMIT: usize = 300;
pub const MAX_CHAT_REPLY_BYTES: usize = 256 * 1024;
/// The largest message text of the Messages window, in code points (`TEXT_LIMIT` of `src/activity-messages.mjs`).
pub const MESSAGE_TEXT_LIMIT: usize = 2_000;

/// The shared board marks of the group (`BOARD_SYNC_MAX_BYTES`, `BOARD_SYNC_MAX_ENTRIES`).
pub const BOARD_SYNC_MAX_BYTES: usize = 256 * 1024;
pub const BOARD_SYNC_MAX_ENTRIES: usize = 5000;

/// The start of the line that names the AI account of a connector message (`CONNECTOR_LINE`).
pub const CONNECTOR_LINE: &str = "[Sent from the connector account ";

/// The device name of a connector account: `CONNECTOR_DEVICE.test(name)`.
pub fn is_connector_device(name: &str) -> bool {
    static CONNECTOR_DEVICE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^Claude connector( \([a-z0-9-]{1,32}\))?$").expect("a constant pattern"));
    CONNECTOR_DEVICE.is_match(name)
}
