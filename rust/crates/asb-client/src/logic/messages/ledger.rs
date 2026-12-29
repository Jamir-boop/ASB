//! The ledger of the Messages window without widgets: the texts and the sizes of each row.

use super::buckets::messages_text;
use super::threads::{End, message_end_title, message_status_label};
use super::window::{px, seat_title};
use super::{Message, MessagesView, PairKey, Status};
use crate::logic::activity_text::{activity_app_label, format_count, format_share, message_time};
use crate::logic::row::BadReply;

/// The total and the button for the messages that were not sent
pub struct Totals {
    pub count: String,
    /// What the row with the total says: `13 messages, 1 not sent`
    pub spoken: String,
    pub has_failed: bool,
    pub failed: String,
    pub failed_tip: String,
    /// The button that opens all messages. As in 1.26.0, it says `Show all 1 messages`.
    pub all_tip: String,
    pub all_spoken: String,
}

pub fn totals(view: &MessagesView) -> Totals {
    let not_sent = view.by_status[Status::NotSent as usize];
    let count = format_count(view.total);
    let failed = format!("{} not sent", format_count(not_sent));
    let verb = if not_sent == 1 { "was" } else { "were" };
    let total = messages_text(view.total);
    Totals {
        spoken: if not_sent > 0 { format!("{total}, {failed}") } else { total },
        has_failed: not_sent > 0,
        failed,
        failed_tip: format!("Show the {} that {verb} not sent", messages_text(not_sent)),
        all_tip: format!("Show all {count} messages"),
        all_spoken: format!("All messages, {count}"),
        count,
    }
}

/// A status with messages under the status bar
pub struct Legend {
    pub status: Status,
    pub count: String,
    pub is_dim: bool,
    /// The name of its button. `Accepted` has no button.
    pub spoken: Option<String>,
}

pub fn legend(view: &MessagesView) -> impl Iterator<Item = Legend> {
    let counts = Status::ALL.into_iter().zip(view.by_status).filter(|(_, count)| *count > 0);
    counts.map(|(status, count)| {
        let count = format_count(count);
        Legend {
            status,
            is_dim: matches!(status, Status::Accepted | Status::Written),
            spoken: (status != Status::Accepted).then(|| format!("{}, {count}", status.label())),
            count,
        }
    })
}

/// The messages from one app to another
pub struct MatrixCell {
    pub count: String,
    pub is_empty: bool,
    pub spoken: String,
}

pub fn matrix_cell(from: &str, to: &str, count: usize) -> MatrixCell {
    let is_empty = count == 0;
    let number = format_count(count);
    let route = format!("{} to {}", activity_app_label(from), activity_app_label(to));
    MatrixCell {
        spoken: format!("{route}: {}", if is_empty { "none" } else { &number }),
        count: if is_empty { "–".into() } else { number },
        is_empty,
    }
}

/// A row with a bar: its share of all messages
pub struct ShareRow {
    pub total: usize,
    pub fraction: f64,
    pub count: String,
    pub tip: String,
    pub spoken: String,
    /// The margins that put the text line of the measured height into the row
    pub top: i32,
    pub bottom: i32,
    /// `3 not sent` on a second line, with the margin over it
    pub failed: Option<String>,
    pub failed_top: i32,
}

/// The names of a row: its tooltip starts with the first one, its accessible name with the second one.
struct RowNames {
    tip: String,
    spoken: String,
    /// The height of the design for the line, in px
    height: i32,
}

fn share_row(view: &MessagesView, names: &RowNames, count: usize, not_sent: usize, scale: f64, line: i32) -> ShareRow {
    let RowNames { tip, spoken, height } = names;
    let fraction = count as f64 / view.total.max(1) as f64;
    let share = format!("{} of all messages", format_share(fraction));
    let failed = (not_sent > 0).then(|| format!("{} not sent", format_count(not_sent)));
    let failure = failed.as_ref().map_or_else(String::new, |failed| format!(", {failed}"));
    let top = ((f64::from(*height) * scale - f64::from(line)) / 2.0).floor().max(0.0) as i32;
    let rest = px(scale, height + 6) - top - line - px(scale, 4) - px(scale, 3);
    ShareRow {
        total: count,
        fraction,
        count: format_count(count),
        tip: format!("{tip}, {share}"),
        spoken: format!("{spoken}, {}{failure}, {share}", messages_text(count)),
        top,
        bottom: if failed.is_some() { 0 } else { rest.max(0) },
        failed,
        failed_top: (px(scale, 26) - top - line).max(0) + 2,
    }
}

/// The messages in a machine, or between two
pub struct MachineLine {
    pub name: String,
    /// The index of the hue of each machine, and if the machine is offline
    pub dots: Vec<(usize, bool)>,
    pub bar: ShareRow,
}

/// The part of a text that a C text can hold
fn before_nul(text: &str) -> &str {
    text.split('\0').next().unwrap_or_default()
}

pub fn machine_lines(view: &MessagesView, scale: f64, line: i32) -> impl Iterator<Item = MachineLine> {
    let dot = |id: &String| {
        let known = view.machines.iter().position(|machine| machine.id == *id);
        // An unknown machine has the first hue.
        known.map_or((0, false), |index| (index, view.machines[index].is_offline()))
    };
    view.machine_rows.iter().map(move |row| {
        let name = if row.ids.len() > 1 { row.label.clone() } else { format!("Within {}", row.label) };
        // 1.26.0 reads this name back from its label.
        let names = RowNames { tip: before_nul(&name).into(), spoken: before_nul(&name).into(), height: 24 };
        let bar = share_row(view, &names, row.count, 0, scale, line);
        MachineLine { name, dots: row.ids.iter().map(dot).collect(), bar }
    })
}

pub struct BusyLine<'a> {
    pub names: [&'a str; 2],
    pub key: PairKey,
    pub bar: ShareRow,
}

pub fn busiest(view: &MessagesView, scale: f64, line: i32) -> impl Iterator<Item = BusyLine<'_>> {
    view.busiest.iter().map(move |pair| {
        let [first, second] = [&pair.key.0, &pair.key.1].map(|id| seat_title(view, id));
        let (tip, spoken) = (format!("{first} ⇄ {second}"), format!("{first} and {second}"));
        let names = RowNames { tip, spoken, height: 26 };
        let bar = share_row(view, &names, pair.total, pair.not_sent, scale, line);
        BusyLine { names: [first, second], key: pair.key.clone(), bar }
    })
}

/// A row of the newest messages
pub struct Recent {
    pub when: String,
    pub route: String,
    pub status: Status,
    pub label: String,
    pub spoken: String,
    pub pair: PairKey,
    pub message_id: String,
    /// A message that came since the last reply slides in.
    pub is_new: bool,
}

pub fn recent(
    view: &MessagesView,
    now_ms: f64,
    period: &str,
    arrivals: &[Message],
    is_live: bool,
) -> Result<Vec<Recent>, BadReply> {
    let rows = view.recent.iter().map(|message| {
        let when = message_time(message.at_ms, now_ms, period)?;
        let [from, to] = [End::From, End::To].map(|end| message_end_title(message, end, &view.seats));
        let route = format!("{from} → {to}");
        let label = message_status_label(message, &view.seats, &view.machines);
        Ok(Recent {
            spoken: format!("{when}, {}, {label}", before_nul(&route)),
            when,
            route,
            status: message.status,
            label,
            pair: view.pair_key(message),
            message_id: message.id.clone(),
            is_new: is_live && arrivals.iter().any(|arrival| arrival.id == message.id),
        })
    });
    rows.collect()
}
