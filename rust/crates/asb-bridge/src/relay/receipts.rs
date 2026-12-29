//! Pure receipt splitting, agy phone drop validation, and forward outcome classification (`bridge/src/relay.ts`).

use std::sync::LazyLock;

use asb_core::js::{Lossless, Units};
use indexmap::{IndexMap, IndexSet};

use super::plan::AGY_PHONE_RECEIPT_MS;
use crate::bridge::object;
use crate::peer::Peer;
use crate::zod::{self, Field, Schema, text_of};

/// Maximum number of exact message IDs kept by the relay (oldest evicted first).
pub const EXACT_IDS: usize = 1024;
/// Receipt validity window for exact member sends (30 minutes).
pub const EXACT_RECEIPT_MS: f64 = 30.0 * 60_000.0;
/// Drop reasons accepted on a write-only phone reverse row from an agy receiver.
pub const AGY_DROP_REASONS: [&str; 4] =
    ["agy-not-at-stop", "expired-in-mailbox", "paste-unverified", "receiver-closed"];

/// One exact member send tracked for receipt routing.
#[derive(Clone, Debug, PartialEq)]
pub struct ExactEntry {
    pub row_key: String,
    pub machine_id: String,
    pub pid: u32,
    pub proc_start: String,
    pub messaging_socket_path: String,
    pub at_ms: f64,
    pub agy_phone_session: Option<String>,
}

/// Relevant fields of an incoming `peer_message_status` control frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusFrameData {
    pub action: String,
    pub orig_msg_id: String,
    pub status: String,
    pub status_detail: Option<Units>,
    pub reason: Option<Units>,
    pub drop_reason: Option<Units>,
    pub dropped_msg_ids: Option<Vec<String>>,
}

/// Exact receipt payload routed to `POST /api/relay/receipt`.
#[derive(Clone, Debug, PartialEq)]
pub struct ExactReceiptOut {
    pub machine_id: String,
    pub control: Lossless,
}

/// Result of splitting a `peer_message_status` frame into exact and legacy parts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReceiptSplit {
    pub exact: Option<ExactReceiptOut>,
    pub legacy: Option<Lossless>,
}

/// Outcome of forwarding a local peer message through `POST /api/relay/send`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardOutcome {
    Sent,
    MachineOffline,
    TooLarge,
    RateLimited,
    Refused,
    Unknown,
}

/// Transport or HTTP error returned when calling `POST /api/relay/send`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardError {
    ConnectionRefused,
    HttpStatus(u16),
    Other,
}

fn slice_units(units: &Units, max_len: usize) -> Units {
    let slice = units.as_slice();
    Units::from(slice[..slice.len().min(max_len)].to_vec())
}

/// Validates a `dropped` receipt on a phone reverse row from an `agy-asb-bridge` receiver.
pub fn agy_phone_drop(
    frame: &StatusFrameData,
    row_key: &str,
    writer: &Peer,
    exact: &IndexMap<String, ExactEntry>,
    now_ms: f64,
) -> Option<ExactReceiptOut> {
    let drop_reason = frame.drop_reason.as_ref()?;
    let drop_reason_str = drop_reason.to_string_lossy();
    let entry = exact.get(&frame.orig_msg_id)?;
    // A restarted receiver can still withdraw an input for the same agy conversation.
    if frame.status != "dropped"
        || !AGY_DROP_REASONS.contains(&drop_reason_str.as_str())
        || writer.entrypoint.as_deref() != Some("agy-asb-bridge")
        || entry.agy_phone_session.as_deref() != Some(writer.session_id.as_str())
        || entry.row_key != row_key
        || now_ms - entry.at_ms >= AGY_PHONE_RECEIPT_MS
    {
        return None;
    }
    let control = object([
        ("action", Units::from(frame.action.as_str()).into()),
        ("orig_msg_id", Units::from(frame.orig_msg_id.as_str()).into()),
        ("status", Units::from(frame.status.as_str()).into()),
        ("drop_reason", drop_reason.clone().into()),
    ]);
    Some(ExactReceiptOut { machine_id: entry.machine_id.clone(), control })
}

/// Splits one receipt frame into its exact part (for one sending machine) and its legacy part.
/// An exact ID never goes on the legacy path: an exact ID that is not valid is dropped.
pub fn receipt_parts(
    frame: &StatusFrameData,
    row_key: &str,
    writer: &Peer,
    exact: &IndexMap<String, ExactEntry>,
    now_ms: f64,
) -> ReceiptSplit {
    let status_detail = frame.status_detail.as_ref().map(|u| slice_units(u, 64));
    let reason = frame.reason.as_ref().map(|u| slice_units(u, 1000));
    let drop_reason = frame.drop_reason.as_ref().map(|u| slice_units(u, 64));

    let mut ids = IndexSet::new();
    ids.insert(frame.orig_msg_id.clone());
    if frame.status == "dropped"
        && let Some(dropped) = &frame.dropped_msg_ids
    {
        for id in dropped {
            ids.insert(id.clone());
        }
    }

    let is_valid = |id: &str| {
        let Some(entry) = exact.get(id) else { return false };
        entry.row_key == row_key
            && entry.pid == writer.pid
            && writer.proc_start.as_deref() == Some(entry.proc_start.as_str())
            && entry.messaging_socket_path == writer.messaging_socket_path
            && now_ms - entry.at_ms < EXACT_RECEIPT_MS
    };

    let build_control = |orig: &str, dropped_list: Option<&[String]>| {
        let mut map = IndexMap::new();
        map.insert(Units::from("action"), Units::from(frame.action.as_str()).into());
        map.insert(Units::from("orig_msg_id"), Units::from(orig).into());
        map.insert(Units::from("status"), Units::from(frame.status.as_str()).into());
        if let Some(ref sd) = status_detail {
            map.insert(Units::from("status_detail"), sd.clone().into());
        }
        if let Some(ref r) = reason {
            map.insert(Units::from("reason"), r.clone().into());
        }
        if let Some(ref dr) = drop_reason {
            map.insert(Units::from("drop_reason"), dr.clone().into());
        }
        if let Some(list) = dropped_list {
            let arr = list.iter().map(|id| Units::from(id.as_str()).into()).collect();
            map.insert(Units::from("dropped_msg_ids"), Lossless::Array(arr));
        }
        Lossless::Object(map)
    };

    let machine_id = ids.iter().find(|id| is_valid(id)).and_then(|id| exact.get(id.as_str())).map(|e| &e.machine_id);
    let exact_out = machine_id.map(|mid| {
        let mine: Vec<String> = ids
            .iter()
            .filter(|id| is_valid(id) && exact.get(id.as_str()).is_some_and(|e| &e.machine_id == mid))
            .cloned()
            .collect();
        let dropped = (frame.status == "dropped").then_some(mine.as_slice());
        ExactReceiptOut { machine_id: mid.clone(), control: build_control(&mine[0], dropped) }
    });

    let legacy_dropped: Option<Vec<String>> = frame
        .dropped_msg_ids
        .as_ref()
        .map(|list| list.iter().filter(|id| !exact.contains_key(id.as_str())).cloned().collect());

    let legacy_out = if !exact.contains_key(&frame.orig_msg_id) {
        Some(build_control(&frame.orig_msg_id, legacy_dropped.as_deref()))
    } else if frame.status == "dropped"
        && let Some(ref ld) = legacy_dropped
        && !ld.is_empty()
    {
        Some(build_control(&ld[0], Some(ld.as_slice())))
    } else {
        None
    };

    ReceiptSplit { exact: exact_out, legacy: legacy_out }
}

static SEND_REPLY_SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Union(vec![
        Schema::Strict(vec![
            ("ok", Field::Needed(zod::literal(true))),
            ("outcome", Field::Needed(zod::literal("socket-written"))),
        ]),
        Schema::Strict(vec![
            ("ok", Field::Needed(zod::literal(false))),
            (
                "reason",
                Field::Needed(zod::one_of(&[
                    "machine-offline",
                    "target-unavailable",
                    "too-large",
                    "rate-limited",
                    "refused",
                    "unknown",
                ])),
            ),
        ]),
    ])
});

/// Classifies the result of `POST /api/relay/send`: only a proved not-sent result yields a refusal receipt.
pub fn forward_outcome(result: Result<&Lossless, ForwardError>) -> ForwardOutcome {
    let reply = match result {
        Err(ForwardError::ConnectionRefused) => return ForwardOutcome::MachineOffline,
        Err(ForwardError::HttpStatus(s)) if (400..500).contains(&s) => return ForwardOutcome::MachineOffline,
        Err(_) => return ForwardOutcome::Unknown,
        Ok(value) => match SEND_REPLY_SCHEMA.fit(value) {
            Some(parsed) => parsed,
            None => return ForwardOutcome::Unknown,
        },
    };
    if reply.get("ok") == Some(&Lossless::Bool(true)) {
        return ForwardOutcome::Sent;
    }
    match text_of(&reply, "reason").as_deref() {
        Some("machine-offline") => ForwardOutcome::MachineOffline,
        Some("too-large") => ForwardOutcome::TooLarge,
        Some("rate-limited") => ForwardOutcome::RateLimited,
        Some("refused") => ForwardOutcome::Refused,
        _ => ForwardOutcome::Unknown,
    }
}

/// Refusal text sent back to the local Claude sender for a proved not-sent outcome.
pub fn refusal_reason_text(outcome: ForwardOutcome, machine_name: &str) -> Option<String> {
    match outcome {
        ForwardOutcome::MachineOffline => Some(format!("{machine_name} is not reachable.")),
        ForwardOutcome::TooLarge => Some("The message is too large.".into()),
        ForwardOutcome::RateLimited => Some("Too many messages to this session just now.".into()),
        ForwardOutcome::Refused => Some(format!("{machine_name} refused the message.")),
        ForwardOutcome::Sent | ForwardOutcome::Unknown => None,
    }
}
