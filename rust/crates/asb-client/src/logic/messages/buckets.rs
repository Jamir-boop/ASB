//! The count strip: the messages of each hour or day of a reply.

use super::{MessagesReply, Status};
use crate::logic::activity_text::{format_clock, format_count, format_day, weekday};
use crate::logic::py::time::{datetime_at, local_day, next_midnight_ms};
use crate::logic::row::BadReply;

const HOUR_MS: f64 = 3_600_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bucket {
    pub start_ms: f64,
    pub count: usize,
    pub not_sent: usize,
}

/// The message and not-sent counts of each reply bucket: a message goes in the last bucket whose start is at or before it, so the local starts
/// of the reply decide each bucket (also over a daylight saving change).
pub fn message_buckets(reply: &MessagesReply) -> Vec<Bucket> {
    let mut buckets: Vec<Bucket> =
        reply.starts.iter().map(|start_ms| Bucket { start_ms: *start_ms, count: 0, not_sent: 0 }).collect();
    for record in &reply.messages {
        let after = reply.starts.partition_point(|start| *start <= record.at_ms);
        if let Some(bucket) = after.checked_sub(1).map(|index| &mut buckets[index]) {
            bucket.count += 1;
            bucket.not_sent += usize::from(record.status == Status::NotSent);
        }
    }
    buckets
}

/// `1 message`, `1,234 messages`
pub(super) fn messages_text(count: usize) -> String {
    format!("{} message{}", format_count(count as i64), if count == 1 { "" } else { "s" })
}

fn bucket_text(bucket: Bucket, unit: &str, partial: bool, [colon, comma]: [&str; 2]) -> Result<String, BadReply> {
    let when = if unit == "hour" { format_clock(bucket.start_ms)? } else { format_day(bucket.start_ms)? };
    let so_far = if partial { " so far" } else { "" };
    let not_sent = match bucket.not_sent {
        0 => String::new(),
        count => format!("{comma}{} not sent", format_count(count as i64)),
    };
    Ok(format!("{when}{so_far}{colon}{}{not_sent}", messages_text(bucket.count)))
}

/// The tooltip of a count strip bucket; the current bucket (partial) says `so far`.
pub fn message_bucket_tip(bucket: Bucket, unit: &str, partial: bool) -> Result<String, BadReply> {
    bucket_text(bucket, unit, partial, [": ", ", "])
}

/// The name row text of the count strip bucket at the cursor: `Oct 22 · 84 messages · 2 not sent`.
pub fn message_bucket_readout(bucket: Bucket, unit: &str, partial: bool) -> Result<String, BadReply> {
    bucket_text(bucket, unit, partial, [" · ", " · "])
}

/// The name of a bucket in the row to the older messages: `Oct 19` for a day; `17:00` for an hour, with its weekday (`Sun 17:00`) when the hour
/// is not on the day of now.
pub fn message_bucket_name(start_ms: f64, unit: &str, now_ms: f64) -> Result<String, BadReply> {
    if unit != "hour" {
        return format_day(start_ms);
    }
    let clock = format_clock(start_ms)?;
    Ok(if local_day(start_ms)? == local_day(now_ms)? { clock } else { format!("{} {clock}", weekday(start_ms)?) })
}

/// The end of the last reply bucket: an hour after its start, or the next local midnight; `None` with no buckets.
pub fn message_bucket_end(reply: &MessagesReply) -> Result<Option<f64>, BadReply> {
    let Some(&start) = reply.starts.last() else { return Ok(None) };
    Ok(Some(if reply.unit == "hour" { start + HOUR_MS } else { next_midnight_ms(&datetime_at(start)?)? }))
}

/// The last reply bucket holds `nowMs`: the current hour or day, which is not complete.
pub fn message_bucket_partial(reply: &MessagesReply) -> Result<bool, BadReply> {
    let (Some(start), Some(now)) = (reply.starts.last(), reply.now_ms) else { return Ok(false) };
    Ok(*start <= now && message_bucket_end(reply)?.is_some_and(|end| now < end))
}

/// The name of a time thread (the start and the end of a count strip bucket): `16:00` for an hour, `Sat, Oct 24` for a day (`Oct 24` without
/// weekday), then ` so far` while the bucket holds `now_ms`; `None` leaves that out.
pub fn message_time_name(
    (start_ms, end_ms): (f64, f64),
    now_ms: Option<f64>,
    with_weekday: bool,
) -> Result<String, BadReply> {
    let name = if end_ms - start_ms == HOUR_MS {
        format_clock(start_ms)?
    } else if with_weekday {
        format!("{}, {}", weekday(start_ms)?, format_day(start_ms)?)
    } else {
        format_day(start_ms)?
    };
    let is_current = now_ms.is_some_and(|now| start_ms <= now && now < end_ms);
    Ok(if is_current { name + " so far" } else { name })
}
