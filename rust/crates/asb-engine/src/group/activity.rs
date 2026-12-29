//! The check of the activity reply of a member (`validActivity` of `src/machine-peers.mjs`), and what the reports get of it.

use std::sync::Arc;

use asb_core::activity::messages::{ActivityRecord, Body, MemberActivity};
use asb_core::activity::{Direction, MessageStatus};
use asb_core::js::{Lossless, Units};
use asb_core::limits::MAX_ACTIVITY_MESSAGES;
use asb_core::machine_group::text_of;
use asb_core::usage::Tokens;
use asb_core::usage::buckets::{HourRecord, SessionUsage, valid_sessions};
use asb_core::usage::report::{Member, ScanState};

const MAX_ACTIVITY_USAGE: usize = 50_000;
/// A member that sent no scan state counts as complete.
const NO_SCAN: ScanState = ScanState { complete: true, files: 0.0, scanned_files: 0.0 };
/// The texts of `status_reason`.
const REASONS: [&str; 9] =
    ["", "Refused", "Denied", "Dropped", "Expired", "Machine offline", "Too large", "Rate limited", "Not sent"];

/// The valid records of an activity reply with only the contract fields (contract 4), so no other key goes on.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityReply {
    pub messages: Arc<Vec<ActivityRecord>>,
    pub usage: Arc<Vec<HourRecord>>,
    pub scan: ScanState,
    /// `None` from an older member: all its usage is usage with no session.
    pub sessions: Option<Arc<Vec<SessionUsage>>>,
}

fn number_of(value: Option<&Lossless>) -> Option<f64> {
    match value {
        Some(Lossless::Number(number)) if number.is_finite() => Some(*number),
        _ => None,
    }
}

fn count_of(value: Option<&Lossless>) -> Option<f64> {
    number_of(value).filter(|count| *count >= 0.0)
}

/// The text of a value with `min` to `max` UTF-16 units.
fn limited_text(value: Option<&Lossless>, min: usize, max: usize) -> Option<String> {
    match value {
        Some(Lossless::String(text)) if (min..=max).contains(&text.len()) => Some(Units::to_string_lossy(text)),
        _ => None,
    }
}

fn message_of(item: &Lossless) -> Option<ActivityRecord> {
    let reason = text_of(item.get("reason"))?;
    let is_hash =
        |hash: &String| hash.len() == 16 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    Some(ActivityRecord {
        id: limited_text(item.get("id"), 1, 128)?,
        from: limited_text(item.get("from"), 1, 300)?.into(),
        to: limited_text(item.get("to"), 1, 300)?.into(),
        at_ms: number_of(item.get("atMs"))?,
        status: MessageStatus::from_name(&text_of(item.get("status"))?)?,
        reason: REASONS.into_iter().find(|known| *known == reason)?,
        direction: Direction::from_name(&text_of(item.get("direction"))?)?,
        label: limited_text(item.get("label"), 0, 120).unwrap_or_default(),
        body: Body {
            text: text_of(item.get("text")).filter(|text| text.chars().count() <= 2001),
            hash: text_of(item.get("hash")).filter(is_hash),
            ..Body::default()
        },
    })
}

fn usage_of(item: &Lossless) -> Option<HourRecord> {
    let tokens = item.get("tokens")?;
    Some(HourRecord {
        app: limited_text(item.get("app"), 0, 200)?.into(),
        model: limited_text(item.get("model"), 0, 200)?.into(),
        hour_ms: number_of(item.get("hourMs"))?,
        tokens: Tokens {
            uncached: count_of(tokens.get("uncached"))?,
            cache_read: count_of(tokens.get("cacheRead"))?,
            cache_write: count_of(tokens.get("cacheWrite"))?,
            output: count_of(tokens.get("output"))?,
        },
    })
}

fn scan_of(scan: &Lossless) -> Option<ScanState> {
    let Some(Lossless::Bool(complete)) = scan.get("complete") else { return None };
    let (files, scanned_files) = (count_of(scan.get("files"))?, count_of(scan.get("scannedFiles"))?);
    Some(ScanState { complete: *complete, files, scanned_files })
}

impl ActivityReply {
    /// `validActivity`
    pub fn read(value: &Lossless) -> Option<Self> {
        let list = |name: &str| match value.get(name) {
            Some(Lossless::Array(items)) => Some(items),
            _ => None,
        };
        let mut messages: Vec<ActivityRecord> = list("messages")?.iter().filter_map(message_of).collect();
        messages.drain(..messages.len().saturating_sub(MAX_ACTIVITY_MESSAGES));
        let usage = list("usage")?.iter().filter_map(usage_of).take(MAX_ACTIVITY_USAGE).collect();
        let scan = value.get("scan").and_then(scan_of);
        let sessions = value.get("sessions").filter(|sessions| matches!(sessions, Lossless::Array(_)));
        Some(Self {
            messages: Arc::new(messages),
            usage: Arc::new(usage),
            scan: scan.unwrap_or(NO_SCAN),
            sessions: sessions.map(|sessions| Arc::new(valid_sessions(&sessions.to_value()))),
        })
    }
}

/// The activity of one member: its last good reply, also while it is offline.
#[derive(Clone, Debug, PartialEq)]
pub struct MemberReport {
    pub machine_id: String,
    pub name: String,
    pub is_online: bool,
    /// The time of the last good reply, or 0.
    pub last_report_at_ms: i64,
    pub reply: Option<ActivityReply>,
}

impl MemberReport {
    /// For the Messages window.
    pub fn messages(&self) -> MemberActivity {
        MemberActivity {
            machine_id: self.machine_id.clone(),
            name: self.name.clone(),
            state: if self.is_online { "online" } else { "offline" }.into(),
            last_report_at_ms: self.last_report_at_ms as f64,
            messages: self.reply.as_ref().map(|reply| reply.messages.to_vec()).unwrap_or_default(),
        }
    }

    /// For the Usage window.
    pub fn usage(&self) -> Member {
        let reply = self.reply.as_ref();
        Member {
            machine_id: self.machine_id.clone(),
            name: self.name.clone(),
            is_online: self.is_online,
            last_report_at_ms: self.last_report_at_ms as f64,
            usage: reply.map(|reply| reply.usage.clone()).unwrap_or_default(),
            sessions: reply.and_then(|reply| reply.sessions.clone()).unwrap_or_default(),
            scan: Some(reply.map_or(NO_SCAN, |reply| reply.scan)),
        }
    }
}
