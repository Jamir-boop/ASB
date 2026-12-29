//! The reads of the Messages and Usage windows, and the export, the import, and the backups of the usage.

use std::io::Write as _;

use asb_core::activity::MessageStatus;
use asb_core::activity::messages::{THREAD_SIZE, ThreadFilter};
use asb_core::js::{self, utf16_len};
use asb_core::local_http::{BodyError, accepts_gzip, exact_keys};
use asb_core::usage::buckets::Period;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::Value;
use tokio::task::spawn_blocking;

use crate::http::{JsonError, RequestUrl};

use super::Inner;
use super::panel::hash_of;
use super::routes::{Answer, Exchange};

const FAILED: &str = "Cannot read the ASB activity.";
const NOT_AN_EXPORT: &str = "This file is not an ASB usage export.";

fn period_of(url: &RequestUrl, default: Period, allowed: &[Period]) -> Result<Period, Answer> {
    let period = url.get("period").map_or(Some(default), Period::from_name);
    period.filter(|period| allowed.contains(period)).ok_or_else(|| Answer::error(400, "Invalid period."))
}

/// `/^[1-9][0-9]{0,2}$/`, and at most 600.
fn limit_of(text: &str) -> Option<usize> {
    let is_number = text.len() <= 3 && !text.starts_with('0') && text.bytes().all(|byte| byte.is_ascii_digit());
    text.parse().ok().filter(|limit| is_number && *limit <= 600)
}

/// `/^(0|[1-9][0-9]{0,15})$/`
fn time_of(text: &str) -> Option<f64> {
    let is_number = (1..=16).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit());
    text.parse().ok().filter(|_| is_number && (text == "0" || !text.starts_with('0')))
}

/// The filter and the number of the messages of a thread.
fn thread_query(url: &RequestUrl) -> Result<(ThreadFilter, usize), Answer> {
    const BESIDE: [&str; 4] = ["period", "limit", "from", "to"];
    let invalid = || Answer::error(400, "Invalid query.");
    // The value of a name that is there one time.
    let single = |name: &str| {
        let mut values = url.get_all(name);
        values.next().map(str::to_owned).filter(|_| values.next().is_none())
    };
    // A seat ID: a dashboard row ID or unknown:<machine ID>, with no control character.
    let seat = |name: &str| {
        let is_seat =
            |seat: &String| (1..=512).contains(&utf16_len(seat)) && !seat.bytes().any(|byte| byte.is_ascii_control());
        single(name).filter(is_seat)
    };
    let mut names: Vec<&str> =
        url.query.iter().map(|(name, _)| name.as_str()).filter(|name| !BESIDE.contains(name)).collect();
    names.sort_unstable();
    names.dedup();
    let filter = match *names.as_slice() {
        // All messages of the period: all=1 is the only selector.
        ["all"] => single("all").filter(|value| value == "1").map(|_| ThreadFilter::All(None)),
        ["seat"] => seat("seat").map(ThreadFilter::Seat),
        ["a", "b"] => seat("a").zip(seat("b")).map(|(a, b)| ThreadFilter::Pair(a, b)),
        // The messages of one status group that the ledger legend opens.
        ["status"] => match single("status").as_deref() {
            Some("written") => Some(ThreadFilter::Status(MessageStatus::Written)),
            Some("held") => Some(ThreadFilter::Status(MessageStatus::Held)),
            Some("not-sent") => Some(ThreadFilter::Status(MessageStatus::NotSent)),
            Some("unknown") => Some(ThreadFilter::Status(MessageStatus::Unknown)),
            _ => None,
        },
        _ => None,
    };
    let filter = filter.ok_or_else(|| Answer::error(400, "Invalid session."))?;
    // An older page of the thread: the newest 1 to 600 messages.
    let limit = match url.get("limit") {
        None => THREAD_SIZE,
        Some(_) => single("limit").as_deref().and_then(limit_of).ok_or_else(invalid)?,
    };
    if url.get("from").is_none() && url.get("to").is_none() {
        return Ok((filter, limit));
    }
    // One hour or day of the count strip.
    let time = |name: &str| single(name).as_deref().and_then(time_of);
    let span = time("from").zip(time("to")).filter(|(from, to)| from < to && filter == ThreadFilter::All(None));
    Ok((ThreadFilter::All(Some(span.ok_or_else(invalid)?)), limit))
}

/// A report with a tag that its time does not change.
async fn tagged(exchange: &Exchange, report: Value) -> Answer {
    let text = js::stringify(&report);
    let mut content = report;
    if let Some(content) = content.as_object_mut() {
        content.shift_remove("nowMs");
    }
    let etag = format!("\"{}\"", hash_of(&js::stringify(&content)));
    if exchange.request.header("if-none-match").as_deref() == Some(&etag) {
        return Answer { status: 304, headers: vec![("etag", etag)], body: Vec::new() };
    }
    let mut answer = Answer::json_text(200, text);
    answer.headers.insert(0, ("etag", etag));
    if accepts_gzip(exchange.request.header("accept-encoding").as_deref()) {
        let text = std::mem::take(&mut answer.body);
        let work = spawn_blocking(move || {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&text).and_then(|()| encoder.finish())
        });
        let Ok(Ok(body)) = work.await else { return Answer::error(500, FAILED) };
        answer.body = body;
        answer.headers.extend([("content-encoding", "gzip".into()), ("vary", "Accept-Encoding".into())]);
    }
    answer
}

impl Inner {
    /// The bridge databases, the cached rows, and the member replies. It only reads.
    pub(super) async fn activity_messages(&self, exchange: &mut Exchange) -> Answer {
        let Some(messages) = &self.options.messages else { return Answer::no_route() };
        let period = match period_of(&exchange.url, Period::Days7, &Period::ALL[..3]) {
            Ok(period) => period,
            Err(refusal) => return refusal,
        };
        // The phone gateway asks with text=0: the reply then has no message text.
        let texts: Vec<&str> = exchange.url.get_all("text").collect();
        if !texts.is_empty() && texts != ["0"] {
            return Answer::error(400, "Invalid query.");
        }
        match messages.report(period, texts.is_empty()).await {
            Ok(report) => tagged(exchange, report).await,
            Err(_) => Answer::error(500, FAILED),
        }
    }

    pub(super) async fn activity_thread(&self, exchange: &mut Exchange) -> Answer {
        let Some(messages) = &self.options.messages else { return Answer::no_route() };
        let period = match period_of(&exchange.url, Period::Days7, &Period::ALL[..3]) {
            Ok(period) => period,
            Err(refusal) => return refusal,
        };
        let (filter, limit) = match thread_query(&exchange.url) {
            Ok(query) => query,
            Err(refusal) => return refusal,
        };
        match messages.thread(period, filter, limit).await {
            Ok(Some(thread)) => Answer::json(200, &thread),
            // A time thread outside the period has no reply.
            Ok(None) => Answer::error(400, "Invalid query."),
            Err(_) => Answer::error(500, FAILED),
        }
    }

    pub(super) async fn activity_usage(&self, exchange: &mut Exchange) -> Answer {
        let Some(usage) = &self.options.usage else { return Answer::no_route() };
        let period = match period_of(&exchange.url, Period::Days30, &Period::ALL) {
            Ok(period) => period,
            Err(refusal) => return refusal,
        };
        match usage.report(period).await {
            Ok(report) => tagged(exchange, report).await,
            Err(_) => Answer::error(500, FAILED),
        }
    }

    /// The usage ledger file of `asb usage export`.
    pub(super) async fn usage_export(&self, exchange: &mut Exchange) -> Answer {
        const FAILED: &str = "ASB cannot export the usage.";
        let Some(usage) = &self.options.usage else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token to export usage.");
        }
        match usage.export_all().await {
            // The records of some years are a long text.
            Ok(document) => match spawn_blocking(move || document.to_text()).await {
                Ok(text) => Answer::json_text(200, text),
                Err(_) => Answer::error(500, FAILED),
            },
            Err(error) if error.status_code == 409 => Answer::error(409, &error.message),
            Err(_) => Answer::error(500, FAILED),
        }
    }

    pub(super) async fn usage_import(&self, exchange: &mut Exchange) -> Answer {
        let Some(usage) = &self.options.usage else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token to import usage.");
        }
        let document = match exchange.request.body.json(self.options.max_usage_import_bytes).await {
            Ok(document) => document,
            Err(JsonError::Body(BodyError::TooLarge)) => {
                return Answer::error(413, "The file is too large for an ASB usage export.");
            }
            Err(_) => return Answer::error(400, NOT_AN_EXPORT),
        };
        match usage.import_all(document).await {
            Ok(reply) => Answer::json(200, &reply),
            Err(error) if error.status_code == 400 => Answer::error(400, NOT_AN_EXPORT),
            Err(error) if error.expose => Answer::error(500, &error.message),
            Err(_) => Answer::error(500, "ASB cannot import the usage."),
        }
    }

    pub(super) async fn usage_backup(&self, exchange: &mut Exchange) -> Answer {
        let Some(backup) = &self.options.usage_backup else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token to read usage backups.");
        }
        match backup.status().await {
            Ok(status) => Answer::json(200, &status),
            Err(_) => Answer::error(500, "ASB cannot read the usage backups."),
        }
    }

    pub(super) async fn usage_backup_settings(&self, exchange: &mut Exchange) -> Answer {
        let Some(backup) = &self.options.usage_backup else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token to change usage backups.");
        }
        let Ok(body) = exchange.request.body.json(8 * 1024).await else {
            return Answer::error(400, "Invalid backup settings.");
        };
        match backup.save_settings(body).await {
            Ok(status) => Answer::json(200, &status),
            Err(error) if error.status_code == 400 => Answer::error(400, &error.message),
            Err(_) => Answer::error(500, "ASB cannot save the backup settings."),
        }
    }

    pub(super) async fn usage_backup_now(&self, exchange: &mut Exchange) -> Answer {
        let Some(backup) = &self.options.usage_backup else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token to back up usage.");
        }
        let body = exchange.request.body.json(1024).await;
        if !body.is_ok_and(|body| exact_keys(&body, &[], &[])) {
            return Answer::error(400, "Invalid backup request.");
        }
        match backup.run_now().await {
            Ok(status) => Answer::json(200, &status),
            Err(error) if matches!(error.status_code, 409 | 500) => Answer::error(error.status_code, &error.message),
            Err(_) => Answer::error(500, "ASB cannot make the usage backup."),
        }
    }
}
