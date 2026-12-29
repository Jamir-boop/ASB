//! The token usage of this machine and its group for the Usage board (the pure part of `src/activity-usage.mjs`; activity contract 2.3 and 4).
//! `asb_engine::usage::service` has the state: the scans, the ledger file, and the prices.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use indexmap::IndexMap;
pub use jiff::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::buckets::{
    BucketRecord, HourRecord, Period, SessionUsage, aggregate_buckets, aggregate_hourly, member_sessions,
    period_buckets, price_sessions, session_sums, split_hours, top_sessions,
};
use super::ledger::{DAY_MS, FIRST_USAGE_MS, HOUR_MS, Ledger, RecordKey, Records, larger, merge_record, rekey_records};
use super::pricing::{Cost, RateTable, model_maker, round_usd, tier_tag};
use super::scan::{QUARTER_HOUR_MS, ScanCache};
use super::{Part, Tokens, UsageRecord};
use crate::js;

mod machines;
mod transcripts;

pub use machines::*;
pub use transcripts::*;

/// The sessions of each machine in the report: the 50 with the most cost and the 50 with the most tokens.
pub const TOP_SESSIONS: usize = 50;
pub const UNLISTED_SESSION: &str = "Unlisted session";

/// The board title of a local session (app, session ID), or an empty text.
pub type TitleOf<'a> = &'a dyn Fn(&str, &str) -> String;

/// The token sums per (app, model, quarter hour, session). Repeated dedupe keys count once: the files go in a stable order (by file key), so the
/// first copy of a Claude message always gives its app, model, quarter hour, and session, and each count is the largest of all copies (a copy can
/// end while the reply still streams). Every bucket edge is on a quarter hour, so the reports give the same records as with the single parts.
/// `sessions` has the session ID of each file key; `databases` has the records of the apps with databases.
pub fn all_parts<'a>(
    cache: &'a ScanCache,
    sessions: &'a HashMap<String, Arc<str>>,
    databases: impl IntoIterator<Item = &'a UsageRecord>,
) -> Vec<Part> {
    struct Row<'a> {
        app: &'a str,
        model: &'a str,
        quarter: f64,
        tokens: Tokens,
        session: &'a str,
    }
    let mut parts: IndexMap<(&str, &str, u64, &str), Part> = IndexMap::new();
    let mut add = |Row { app, model, quarter, tokens, session }: Row<'a>| {
        // -0 and 0 are the same quarter hour.
        let quarter = quarter + 0.0;
        let new_part = || Part {
            app: app.into(),
            model: model.into(),
            at_ms: quarter * QUARTER_HOUR_MS,
            tokens: Tokens::default(),
            key: None,
            session: (!session.is_empty()).then(|| session.into()),
        };
        parts.entry((app, model, quarter.to_bits(), session)).or_insert_with(new_part).tokens.add(tokens);
    };
    let mut keyed: IndexMap<&str, Row> = IndexMap::new();
    let mut files: Vec<_> = cache.iter().collect();
    files.sort_unstable_by_key(|(key, _)| *key);
    for (key, entry) in files {
        let session = sessions.get(key).map_or("", |session| session);
        for record in &entry.records {
            let row = Row {
                app: entry.app.name(),
                model: &record.model,
                quarter: record.quarter,
                tokens: record.tokens,
                session,
            };
            let Some(key) = &record.key else {
                add(row);
                continue;
            };
            keyed.entry(key).and_modify(|kept| kept.tokens = kept.tokens.zip(row.tokens, larger)).or_insert(row);
        }
    }
    keyed.into_values().for_each(&mut add);
    for record in databases {
        add(Row {
            app: record.app,
            model: &record.model,
            quarter: (record.timestamp_ms / QUARTER_HOUR_MS).floor(),
            tokens: record.tokens,
            session: record.session.as_deref().unwrap_or_default(),
        });
    }
    parts.into_values().collect()
}

/// The hourly records of the parts, for all hours.
pub fn live_records(parts: &[Part]) -> Records {
    aggregate_hourly(parts, 0.0, f64::INFINITY).into_iter().map(Into::into).collect()
}

/// The hourly parts that only the ledger still has, and per key the larger of the live and ledger records.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LedgerViews {
    pub extras: Vec<Part>,
    pub hourly: Vec<HourRecord>,
}

pub fn ledger_views(live: &Records, own: &Arc<Records>) -> LedgerViews {
    let mut merged = live.clone();
    // The rule of the scan merge on a copy: a scan that is not complete yet or a ledger that is older than the scan does not count a renamed
    // model two times.
    let mut own = Arc::clone(own);
    rekey_records(&mut own, live.iter());
    let mut extras = Vec::new();
    for (key, tokens) in own.iter() {
        let live = live.get(key).copied().unwrap_or_default();
        let tokens_left = tokens.zip(live, |ledger, live| larger(0.0, ledger - live));
        if tokens_left.any() {
            extras.push(hour_part(key, tokens_left));
        }
        merge_record(&mut merged, key, tokens);
    }
    let mut hourly: Vec<_> = merged
        .into_iter()
        .filter(|(_, tokens)| tokens.any())
        .map(|(key, tokens)| HourRecord { hour_ms: key.hour_ms(), app: key.app, model: key.model, tokens })
        .collect();
    hourly.sort_by(|a, b| {
        a.hour_ms
            .total_cmp(&b.hour_ms)
            .then_with(|| js::locale_compare(&a.app, &b.app))
            .then_with(|| js::locale_compare(&a.model, &b.model))
    });
    LedgerViews { extras, hourly }
}

fn hour_part(key: &RecordKey, tokens: Tokens) -> Part {
    Part { app: key.app.clone(), model: key.model.clone(), at_ms: key.hour_ms(), tokens, key: None, session: None }
}

/// The state of the usage at the time of a report.
pub struct ReportInput<'a> {
    pub period: Period,
    pub now_ms: i64,
    /// `None`: the time zone of the system.
    pub time_zone: Option<&'a TimeZone>,
    pub machine: &'a Machine,
    pub parts: &'a [Part],
    /// The parts with a session ID of the last completed scan, else all parts.
    pub session_parts: &'a [Part],
    /// The parts that only the ledger has.
    pub extras: &'a [Part],
    pub ledger: Option<&'a Ledger>,
    /// Already sorted by name.
    pub members: &'a [Member],
    /// The `member_records` of each member.
    pub member_records: &'a [Arc<Records>],
    pub title_of: TitleOf<'a>,
    pub rates: &'a RateTable,
    pub prices: Value,
    pub scan: ScanState,
}

/// A bucket record of a machine.
struct ReportRecord<'a> {
    machine_id: &'a str,
    record: BucketRecord,
}

/// The first record hour: the saved ledger keeps only hour starts, so live transcripts and the ledger give the same buckets.
fn first_hour(input: &ReportInput) -> Option<f64> {
    let own = input.parts.iter().chain(input.extras).map(|part| (part.at_ms, part.tokens));
    let member_records = input.members.iter().flat_map(|member| member.usage.iter());
    let member_hours =
        member_records.filter(|record| is_valid_member_record(record)).map(|record| (record.hour_ms, record.tokens));
    let copies = input.ledger.iter().flat_map(|ledger| ledger.machines.values());
    let copy_hours = copies.flat_map(|copy| copy.records.iter()).map(|(key, tokens)| (key.hour_ms(), *tokens));
    let times = own.chain(member_hours).chain(copy_hours);
    let used = times.filter(|(at_ms, tokens)| *at_ms >= FIRST_USAGE_MS && tokens.any()).map(|(at_ms, _)| at_ms);
    used.reduce(f64::min).map(|at_ms| (at_ms / HOUR_MS).floor() * HOUR_MS)
}

/// One record per machine, app, model without its tier tag, and bucket, in first-seen order: the sums of the tokens and costs, and a null cost
/// when a part has no price.
fn fold_tiers<'a>(records: Vec<ReportRecord<'a>>) -> impl Iterator<Item = Value> + use<'a> {
    type Key<'a> = (&'a str, Arc<str>, Arc<str>, usize);
    let mut folded: IndexMap<Key, (Tokens, Option<Cost>)> = IndexMap::new();
    for ReportRecord { machine_id, record: BucketRecord { app, model, bucket, tokens, cost } } in records {
        let model = match tier_tag(&model) {
            Some(tag) => model[..model.len() - tag.len()].into(),
            None => model,
        };
        folded
            .entry((machine_id, app, model, bucket))
            .and_modify(|(kept_tokens, kept_cost)| {
                kept_tokens.add(tokens);
                *kept_cost = kept_cost.zip(cost).map(|(kept, cost)| Cost {
                    uncached: round_usd(kept.uncached + cost.uncached),
                    cache_read: round_usd(kept.cache_read + cost.cache_read),
                    cache_write: round_usd(kept.cache_write + cost.cache_write),
                    output: round_usd(kept.output + cost.output),
                    total: round_usd(kept.total + cost.total),
                    savings: round_usd(kept.savings + cost.savings),
                });
            })
            .or_insert((tokens, cost));
    }
    folded.into_iter().map(|((machine_id, app, model, bucket), (tokens, cost))| {
        json!({
            "machineId": machine_id,
            "app": *app,
            "model": *model,
            "maker": model_maker(&model),
            "bucket": bucket,
            "tokens": tokens.to_value(),
            "cost": cost.map(Cost::to_value),
        })
    })
}

/// The sessions with a title: the one of the board, else `UNLISTED_SESSION`. No transcript text becomes a title.
fn with_titles(mut sessions: Vec<SessionUsage>, title_of: impl Fn(&SessionUsage) -> String) -> Vec<SessionUsage> {
    for session in &mut sessions {
        let title = title_of(session);
        session.title = if title.is_empty() { UNLISTED_SESSION.to_owned() } else { title };
    }
    sessions
}

fn local_sessions(parts: &[Part], since_ms: f64, until_ms: f64, title_of: TitleOf) -> Vec<SessionUsage> {
    with_titles(session_sums(parts, since_ms, until_ms).0, |session| title_of(&session.app, &session.id))
}

/// The sessions part of the report: the top sessions of each machine (`TOP_SESSIONS` by cost and by tokens), the count of sessions of each
/// machine, and per machine the usage of its records that no session sum holds (none).
fn session_report(input: &ReportInput, records: &[ReportRecord], starts_ms: &[f64], end_ms: f64) -> Value {
    let mut totals: IndexMap<&str, (Tokens, f64)> = IndexMap::new();
    for ReportRecord { machine_id, record } in records {
        let (tokens, cost) = totals.entry(machine_id).or_default();
        tokens.add(record.tokens);
        // A NaN cost (endless tokens with a price of 0) counts as 0.
        *cost += record.cost.map(|cost| cost.total).filter(|total| !total.is_nan()).unwrap_or(0.0);
    }
    // One pricing for all sessions: the table and function of the records. Member sessions come with their models and no cost.
    let local = local_sessions(input.session_parts, starts_ms[0], end_ms, input.title_of);
    let mut lists = vec![(&input.machine.machine_id, local)];
    // A 91d member reply is an all-time reply, so its session sums do not fit the 91 days: 91d lists only local sessions.
    if input.period != Period::Days91 {
        lists.extend(input.members.iter().map(|member| {
            (&member.machine_id, with_titles(member.sessions.to_vec(), |session| session.title.clone()))
        }));
    }
    let mut rows = Vec::new();
    let mut counts: IndexMap<&str, usize> = IndexMap::new();
    for (machine_id, sessions) in lists {
        let sessions = price_sessions(sessions, input.rates);
        if !sessions.is_empty() {
            *counts.entry(machine_id).or_default() += sessions.len();
        }
        for session in top_sessions(&sessions, TOP_SESSIONS) {
            let mut row = json!({
                "machineId": machine_id,
                "id": *session.id,
                "app": *session.app,
                "title": session.title,
                "tokens": session.tokens.to_value(),
                "cost": js::number(session.cost),
            });
            if session.unpriced {
                row["unpriced"] = true.into();
            }
            rows.push(row);
        }
        if let Some((tokens, cost)) = totals.get_mut(machine_id.as_str()) {
            for session in &sessions {
                *tokens = tokens.zip(session.tokens, |total, count| total - count);
                *cost -= session.cost;
            }
        }
    }
    // A member's sessions cover its own hours, which can start before the first bucket: the rest is never below 0. The tokens decide: the cost
    // rest also holds the rounding of each record and session.
    let mut none = Map::new();
    for (machine_id, (tokens, cost)) in totals {
        if tokens.any() {
            let tokens = tokens.zip(Tokens::default(), larger);
            let rest = json!({ "tokens": tokens.to_value(), "cost": js::number(larger(0.0, round_usd(cost))) });
            none.insert(machine_id.to_owned(), rest);
        }
    }
    let counts: Map<_, _> =
        counts.into_iter().map(|(machine_id, count)| (machine_id.to_owned(), count.into())).collect();
    json!({ "rows": rows, "counts": counts, "none": none })
}

/// The members whose reply can lack hours of the extra first day of 91d, which 90d replies do not cover: a cut or missing reply.
fn first_day_incomplete<'a>(input: &'a ReportInput, first_start_ms: f64) -> BTreeSet<&'a str> {
    let covers_first_day = |member: &Member| {
        let is_cut = member.usage.len() >= MAX_HOURLY_RECORDS;
        let oldest_ms = || member.usage.iter().map(|record| record.hour_ms).fold(f64::INFINITY, f64::min);
        member.is_online && (!is_cut || oldest_ms() <= first_start_ms)
    };
    let others = input.members.iter().filter(|member| member.machine_id != input.machine.machine_id);
    others.filter(|member| !covers_first_day(member)).map(|member| member.machine_id.as_str()).collect()
}

/// Contract 2.3: this machine, then the group members, each with its last hourly usage reply, then the imported machines. A record of another
/// machine goes into the local bucket whose start is the last one at or before its hour; earlier ones are dropped.
pub fn usage_report(input: &ReportInput) -> Value {
    let ReportInput { period, now_ms, machine, members, rates, .. } = *input;
    let first_ms = if period == Period::All { first_hour(input) } else { None };
    let buckets = period_buckets(period, now_ms, first_ms.map(|at_ms| at_ms as i64), input.time_zone);
    let (starts_ms, end_ms) = (buckets.starts_ms.as_slice(), buckets.end_ms);
    let mut records = Vec::new();
    let mut add_parts = |machine_id, parts: &[Part], end_ms| {
        let list = aggregate_buckets(parts, starts_ms, end_ms, rates).into_iter();
        records.extend(list.map(|record| ReportRecord { machine_id, record }));
    };
    let mut parts = input.parts.to_vec();
    parts.extend(split_hours(input.extras.to_vec(), starts_ms, end_ms));
    add_parts(machine.machine_id.as_str(), &parts, end_ms);
    let imported = input.ledger.map(|ledger| imported_only(ledger, members, &machine.machine_id)).unwrap_or_default();
    let others = members.iter().map(|member| &member.machine_id).zip(input.member_records);
    for (machine_id, records) in others.chain(imported.iter().map(|copy| (&copy.machine_id, &copy.records))) {
        let parts = records.iter().map(|(key, tokens)| hour_part(key, *tokens)).collect();
        add_parts(machine_id, &split_hours(parts, starts_ms, f64::INFINITY), f64::INFINITY);
    }
    let mut scan = input.scan;
    for other in members.iter().filter_map(|member| member.scan) {
        scan.complete &= other.complete;
        scan.files += other.files;
        scan.scanned_files += other.scanned_files;
    }
    let machine_row = |machine_id: &str, name: &str, is_self: bool, state: &str, last_report_at_ms: f64| {
        json!({
            "machineId": machine_id,
            "name": name,
            "self": is_self,
            "state": state,
            "lastReportAtMs": js::number(last_report_at_ms),
        })
    };
    let mut machines = vec![machine_row(&machine.machine_id, &machine.name, true, "local", 0.0)];
    machines.extend(members.iter().map(|member| {
        let state = if member.is_online { "online" } else { "offline" };
        machine_row(&member.machine_id, &member.name, false, state, member.last_report_at_ms)
    }));
    machines.extend(
        imported.iter().map(|copy| machine_row(&copy.machine_id, &copy.name, false, "offline", copy.exported_at_ms)),
    );
    let starts: Vec<_> = starts_ms.iter().map(|at_ms| js::number(*at_ms)).collect();
    let mut bucket_value = json!({ "unit": buckets.unit.name(), "startsMs": starts });
    if period == Period::All {
        bucket_value["firstMs"] = first_ms.map_or(Value::Null, js::number);
    }
    let sessions = session_report(input, &records, starts_ms, end_ms);
    let mut report = json!({
        "period": period.name(),
        "nowMs": now_ms,
        "buckets": bucket_value,
        "machines": machines,
        "records": fold_tiers(records).collect::<Vec<_>>(),
        "sessions": sessions,
        "prices": input.prices,
        "scan": scan.to_value(),
    });
    if period == Period::Days91 {
        report["firstDayIncomplete"] = json!(first_day_incomplete(input, starts_ms[0]));
    }
    report
}

impl ScanState {
    pub fn to_value(self) -> Value {
        json!({
            "complete": self.complete,
            "files": js::number(self.files),
            "scannedFiles": js::number(self.scanned_files),
        })
    }
}

/// The usage part of contract 4: UTC hours, tokens only. It starts early enough to fill the first local bucket of any time zone. The sessions
/// cover the same hours, each with its board title and its tokens per model (no cost): the asking side prices the models of each session with the
/// table of its records. `hourly` is the list of `ledger_views` when the engine has a ledger.
pub fn local_hourly(
    period: Period,
    now_ms: f64,
    parts: &[Part],
    session_parts: &[Part],
    hourly: Option<&[HourRecord]>,
    title_of: TitleOf,
    scan: ScanState,
) -> Value {
    let days = period.days().unwrap_or(1) as f64;
    let since_ms = match period {
        Period::All => 0.0,
        _ => ((now_ms - days * DAY_MS - HOUR_MS) / HOUR_MS).floor() * HOUR_MS,
    };
    let until_ms = now_ms + HOUR_MS;
    let newest = |count: usize| count.saturating_sub(MAX_HOURLY_RECORDS);
    let usage: Vec<_> = match hourly {
        Some(hourly) => {
            let list: Vec<_> =
                hourly.iter().filter(|record| record.hour_ms >= since_ms && record.hour_ms < until_ms).collect();
            let value = |record: &&HourRecord| {
                json!({
                    "hourMs": js::number(record.hour_ms),
                    "app": *record.app,
                    "model": *record.model,
                    "tokens": record.tokens.to_value(),
                })
            };
            list[newest(list.len())..].iter().map(value).collect()
        }
        None => {
            let list = aggregate_hourly(parts, since_ms, until_ms);
            let value = |record: &HourRecord| {
                json!({
                    "app": *record.app,
                    "model": *record.model,
                    "hourMs": js::number(record.hour_ms),
                    "tokens": record.tokens.to_value(),
                })
            };
            list[newest(list.len())..].iter().map(value).collect()
        }
    };
    let sessions = member_sessions(local_sessions(session_parts, since_ms, until_ms, title_of));
    let sessions: Vec<_> = sessions.iter().map(SessionUsage::to_value).collect();
    json!({ "usage": usage, "sessions": sessions, "scan": scan.to_value() })
}
