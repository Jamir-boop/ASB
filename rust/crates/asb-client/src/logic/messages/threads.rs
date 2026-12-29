//! The threads of the Messages window, and the texts of a message in them.

use std::collections::HashSet;

use super::buckets::{message_time_name, messages_text};
use super::{Machine, Message, PairKey, Seats, Status, UNKNOWN_SEAT};
use crate::logic::activity_text::format_count;
use crate::logic::row::BadReply;

/// An open thread: the messages that it shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Thread {
    /// The start and the end of a count strip bucket
    Time(f64, f64),
    All,
    Status(Status),
    /// The first session comes first on the circle.
    Pair(PairKey),
    Session(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThreadHeader {
    pub route: String,
    pub counts: String,
    pub total: usize,
}

/// `<text> · <n> not sent`; only the text for 0.
fn with_not_sent(text: String, count: String) -> String {
    if count == "0" { text } else { format!("{text} · {count} not sent") }
}

/// The name and the counts of a thread, from the messages of the report.
pub fn message_thread(
    records: &[Message],
    seats: &Seats,
    thread: &Thread,
    now_ms: Option<f64>,
) -> Result<ThreadHeader, BadReply> {
    let title = |id: &str| match seats.get(id).map(|seat| seat.title.as_str()) {
        None | Some("") => "This session".to_owned(),
        Some(title) => title.to_owned(),
    };
    let count = |test: &dyn Fn(&Message) -> bool| records.iter().filter(|record| test(record)).count();
    let not_sent = |record: &Message| record.status == Status::NotSent;
    Ok(match thread {
        Thread::Time(start, end) => {
            let inside = |record: &Message| *start <= record.at_ms && record.at_ms < *end;
            let total = count(&inside);
            let bad = count(&|record| inside(record) && not_sent(record));
            let counts = with_not_sent(messages_text(total), format_count(bad as i64));
            ThreadHeader { route: message_time_name((*start, *end), now_ms, true)?, counts, total }
        }
        Thread::All => {
            let ends = |record: &Message| {
                let (from, to) = (record.from.clone(), record.to.clone());
                if from <= to { (from, to) } else { (to, from) }
            };
            let pairs = records.iter().map(ends).collect::<HashSet<_>>().len();
            let plural = if pairs == 1 { "" } else { "s" };
            let counts = format!("{} · {} pair{plural}", messages_text(records.len()), format_count(pairs as i64));
            ThreadHeader { route: "All messages".into(), counts, total: records.len() }
        }
        Thread::Status(status) => {
            let total = count(&|record| record.status == *status);
            ThreadHeader { route: status.label().into(), counts: messages_text(total), total }
        }
        Thread::Pair((a, b)) => {
            let total = count(&|record| record.is_between(a, b));
            let forward = count(&|record| record.is_between(a, b) && record.from == *a);
            let counts = format!("→ {forward}  ← {}", total - forward);
            ThreadHeader { route: format!("{} ⇄ {}", title(a), title(b)), counts, total }
        }
        Thread::Session(id) => {
            let total = count(&|record| record.from == *id || record.to == *id);
            let sent = count(&|record| record.from == *id);
            let bad_sent = count(&|record| record.from == *id && not_sent(record));
            let bad_received = count(&|record| record.to == *id && not_sent(record));
            let outgoing = with_not_sent(format!("Outgoing {sent}"), bad_sent.to_string());
            let incoming = with_not_sent(format!("Incoming {}", total - sent), bad_received.to_string());
            ThreadHeader { route: title(id), counts: format!("{outgoing}   {incoming}"), total }
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    From,
    To,
}

/// The name of an end: the name from the message for an unknown end, else the session title.
pub fn message_end_title(record: &Message, end: End, seats: &Seats) -> String {
    let (id, label) = match end {
        End::From => (&record.from, &record.from_label),
        End::To => (&record.to, &record.to_label),
    };
    if id.starts_with(UNKNOWN_SEAT) && !label.is_empty() {
        return label.clone();
    }
    seats
        .get(id)
        .map(|seat| &seat.title)
        .filter(|title| !title.is_empty())
        .map_or("Unlisted sessions".into(), Clone::clone)
}

/// The reason of a not-sent message, with the name of the receiving machine where ASB knows it.
pub fn message_failure_reason(record: &Message, seats: &Seats, machines: &[Machine]) -> String {
    let machine_id = seats.get(&record.to).and_then(|seat| seat.machine_id.as_deref()).filter(|id| !id.is_empty());
    let machine_id = machine_id.or_else(|| record.to.strip_prefix(UNKNOWN_SEAT));
    let machine = machines.iter().find(|machine| Some(machine.id.as_str()) == machine_id).map(|machine| &machine.name);
    match (record.reason.as_str(), machine.filter(|name| !name.is_empty())) {
        ("Machine offline", Some(name)) => format!("{name} was not reachable"),
        ("Refused", Some(name)) => format!("Refused by {name}"),
        (reason, _) => reason.into(),
    }
}

pub fn message_reason_tip(reason: &str) -> &'static str {
    match reason {
        "Machine offline" => "The receiving machine did not answer, so ASB sent nothing.",
        "Refused" => "The receiving machine refused the message.",
        "Too large" => "The message was over the size limit, so ASB sent nothing.",
        "Rate limited" => "Too many messages went out in a short time, so ASB sent nothing.",
        _ => "ASB did not deliver this message.",
    }
}

/// The status text; a not-sent message adds its reason (Not sent · Machine offline).
pub fn message_status_label(record: &Message, seats: &Seats, machines: &[Machine]) -> String {
    if record.status == Status::NotSent && !record.reason.is_empty() {
        return format!("Not sent · {}", message_failure_reason(record, seats, machines));
    }
    record.status.label().into()
}

/// The status word of a thread block, or `None`: none for Accepted, and in a status thread none for the thread status, but a not-sent message
/// keeps its reason alone.
pub fn message_status_word(thread: &Thread, record: &Message, seats: &Seats, machines: &[Machine]) -> Option<String> {
    if record.status == Status::Accepted {
        return None;
    }
    if *thread == Thread::Status(record.status) {
        let has_reason = record.status == Status::NotSent && !record.reason.is_empty();
        return has_reason.then(|| message_failure_reason(record, seats, machines));
    }
    Some(message_status_label(record, seats, machines))
}

/// The side (`true` is the left one) and the sender line of one thread message: the first-named session or incoming messages at the left. A
/// status, all, or time thread names both ends, at the left.
pub fn message_block(thread: &Thread, record: &Message, seats: &Seats) -> (bool, String) {
    let title = |end| message_end_title(record, end, seats);
    match thread {
        Thread::Pair((first, _)) => (record.from == *first, title(End::From)),
        Thread::Session(id) if record.from == *id => (false, format!("To {}", title(End::To))),
        Thread::Session(_) => (true, format!("From {}", title(End::From))),
        _ => (true, format!("{} → {}", title(End::From), title(End::To))),
    }
}

pub const MESSAGE_NO_TEXT: &str = "Text not available";
pub const MESSAGE_NO_TEXT_TIP: &str = "ASB has no copy of this text.";
pub const MESSAGE_CENTER_HINT: &str = "Select a session or a line to read its messages";

/// The tooltip of a status row in the ledger
pub fn message_status_tip(status: Status) -> &'static str {
    match status {
        Status::Accepted => "The receiving session took the message.",
        Status::Written => "ASB sent the message to the receiver. No receipt came back.",
        Status::Held => "The receiver holds the message until its receive setting accepts it.",
        Status::NotSent => "ASB did not send the message. The thread shows the reason.",
        Status::Unknown => "The message can have gone out, but ASB has no proof.",
    }
}

/// The sentence under the count of a status thread head
pub fn message_status_head(status: Status, count: usize) -> &'static str {
    let [more, one] = match status {
        Status::Accepted => ["The receiving sessions took these messages.", "The receiving session took this message."],
        Status::Written => [
            "ASB sent these messages to the receiver. No receipt came back.",
            "ASB sent this message to the receiver. No receipt came back.",
        ],
        Status::Held => [
            "The receiver holds these messages until its setting accepts them.",
            "The receiver holds this message until its setting accepts it.",
        ],
        Status::NotSent => [
            "ASB did not send these messages. Each shows its reason, if known.",
            "ASB did not send this message. It shows its reason, if known.",
        ],
        Status::Unknown => [
            "These messages can have gone out, but ASB has no proof.",
            "This message can have gone out, but ASB has no proof.",
        ],
    };
    if count == 1 { one } else { more }
}

/// The next longer period that an empty period offers
pub fn message_next_period(period: &str) -> Option<&'static str> {
    match period {
        "24h" => Some("7d"),
        "7d" => Some("30d"),
        _ => None,
    }
}
