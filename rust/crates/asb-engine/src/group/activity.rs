//! The check of the activity reply of a member, and what the reports get of it.

use std::sync::Arc;

use asb_core::activity::messages::{ActivityRecord, Body, MemberActivity};
use asb_core::activity::{Direction, MessageStatus};
use asb_core::js;
use asb_core::limits::MAX_ACTIVITY_MESSAGES;
use asb_core::usage::Tokens;
use asb_core::usage::buckets::{HourRecord, SessionUsage, valid_sessions};
use asb_core::usage::report::{Member, ScanState};
use serde_json::Value;

const MAX_ACTIVITY_USAGE: usize = 50_000;
/// A member with no scan state counts as complete.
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
    pub sessions: Arc<Vec<SessionUsage>>,
}

fn count_of(value: &Value) -> Option<f64> {
    value.as_f64().filter(|count| *count >= 0.0)
}

/// The text of a value with `min` to `max` UTF-16 units.
fn limited_text(value: &Value, min: usize, max: usize) -> Option<String> {
    value.as_str().filter(|text| (min..=max).contains(&js::utf16_len(text))).map(str::to_owned)
}

fn message_of(item: &Value) -> Option<ActivityRecord> {
    let reason = item["reason"].as_str()?;
    let is_hash = |hash: &&str| hash.len() == 16 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    Some(ActivityRecord {
        id: limited_text(&item["id"], 1, 128)?,
        from: limited_text(&item["from"], 1, 300)?.into(),
        to: limited_text(&item["to"], 1, 300)?.into(),
        at_ms: item["atMs"].as_f64()?,
        status: MessageStatus::from_name(item["status"].as_str()?)?,
        reason: REASONS.into_iter().find(|known| *known == reason)?,
        direction: Direction::from_name(item["direction"].as_str()?)?,
        label: limited_text(&item["label"], 0, 120).unwrap_or_default(),
        body: Body {
            text: item["text"].as_str().filter(|text| text.chars().count() <= 2001).map(str::to_owned),
            hash: item["hash"].as_str().filter(is_hash).map(str::to_owned),
            ..Body::default()
        },
    })
}

fn usage_of(item: &Value) -> Option<HourRecord> {
    let tokens = &item["tokens"];
    Some(HourRecord {
        app: limited_text(&item["app"], 0, 200)?.into(),
        model: limited_text(&item["model"], 0, 200)?.into(),
        hour_ms: item["hourMs"].as_f64()?,
        tokens: Tokens {
            uncached: count_of(&tokens["uncached"])?,
            cache_read: count_of(&tokens["cacheRead"])?,
            cache_write: count_of(&tokens["cacheWrite"])?,
            output: count_of(&tokens["output"])?,
        },
    })
}

fn scan_of(scan: &Value) -> Option<ScanState> {
    Some(ScanState {
        complete: scan["complete"].as_bool()?,
        files: count_of(&scan["files"])?,
        scanned_files: count_of(&scan["scannedFiles"])?,
    })
}

impl ActivityReply {
    /// `validActivity`
    pub fn read(value: &Value) -> Option<Self> {
        let mut messages: Vec<ActivityRecord> = value["messages"].as_array()?.iter().filter_map(message_of).collect();
        messages.drain(..messages.len().saturating_sub(MAX_ACTIVITY_MESSAGES));
        let usage = value["usage"].as_array()?.iter().filter_map(usage_of).take(MAX_ACTIVITY_USAGE).collect();
        let sessions = value.get("sessions").map(valid_sessions);
        Some(Self {
            messages: Arc::new(messages),
            usage: Arc::new(usage),
            scan: scan_of(&value["scan"]).unwrap_or(NO_SCAN),
            sessions: Arc::new(sessions.unwrap_or_default()),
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
            sessions: reply.map(|reply| reply.sessions.clone()).unwrap_or_default(),
            scan: Some(reply.map_or(NO_SCAN, |reply| reply.scan)),
        }
    }
}
