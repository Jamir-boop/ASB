//! The totals per app and model in hourly and daily buckets, and per session (port of `src/usage-aggregation.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), apps/server/src/usage/usageAggregation.ts, commit 3cb16cf. MIT License,
//! Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.
//! ASB keeps the totals per app and model in hourly and daily buckets, with one count per dedupe key over the whole scan.
//! Its buckets are local hours and local calendar days (the activity contract), and its input is token parts per quarter hour.
//! The sums run in the order of the parts, because the last digit of a double is visible in the reply.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;

use indexmap::IndexMap;
use jiff::tz::TimeZone;
use serde_json::{Value, json};

use super::pricing::{Cost, RateTable, price_tokens, round, round_usd};
use super::types::compare_numbers;
use super::{Part, Tokens};
use crate::js::{self, LocalFields};

const HOUR_MS: f64 = 60.0 * 60.0 * 1000.0;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The periods of the activity reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Period {
    Hours24,
    Days7,
    Days30,
    Days90,
    All,
    /// API-only, after the window periods to keep the Messages periods unchanged.
    Days91,
}

impl Period {
    pub const ALL: [Self; 6] = [Self::Hours24, Self::Days7, Self::Days30, Self::Days90, Self::All, Self::Days91];

    pub fn name(self) -> &'static str {
        match self {
            Self::Hours24 => "24h",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
            Self::Days90 => "90d",
            Self::All => "all",
            Self::Days91 => "91d",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|period| period.name() == name)
    }

    /// The number of local days; `None` for the 24 hours and for All time.
    pub fn days(self) -> Option<i64> {
        match self {
            Self::Hours24 | Self::All => None,
            Self::Days7 => Some(7),
            Self::Days30 => Some(30),
            Self::Days90 => Some(90),
            Self::Days91 => Some(91),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BucketUnit {
    Hour,
    Day,
    Week,
    Month,
}

impl BucketUnit {
    pub fn name(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
        }
    }
}

/// Bucket starts, oldest first, and the end of the last bucket.
#[derive(Clone, Debug, PartialEq)]
pub struct PeriodBuckets {
    pub unit: BucketUnit,
    pub starts_ms: Vec<f64>,
    pub end_ms: f64,
}

impl PeriodBuckets {
    /// `count` buckets; `start_of(count)` is the end of the last one.
    fn new(unit: BucketUnit, count: i64, start_of: impl Fn(i64) -> i64) -> Self {
        Self {
            unit,
            starts_ms: (0..count).map(|index| start_of(index) as f64).collect(),
            end_ms: start_of(count) as f64,
        }
    }
}

/// The buckets of a period in a time zone (`None`: the one of the system). Day starts use local date arithmetic, so they are DST safe.
/// All time picks its unit from the span of local calendar days from the first record to today, both counted: days up to 120, Monday weeks up
/// to 731, months after that.
pub fn period_buckets(period: Period, now_ms: i64, first_ms: Option<i64>, zone: Option<&TimeZone>) -> PeriodBuckets {
    let fields = |time_ms: i64| {
        let fields = match zone {
            Some(zone) => js::local_fields_in(zone, time_ms),
            None => js::local_fields(time_ms),
        };
        fields.expect("a time from the first usage to now")
    };
    let midnight = |year: i64, month: i64, day: i64| match zone {
        Some(zone) => js::local_ms_in(zone, year, month, day, 0, 0, 0, 0),
        None => js::local_ms(year, month, day, 0, 0, 0, 0),
    };
    // Day numbers from the calendar fields: a DST day of 23 or 25 hours still counts as one.
    let days_between = |from: LocalFields, to: LocalFields| {
        let day = |date: LocalFields| js::utc_ms(date.year, date.month, date.day, 0, 0, 0, 0);
        (day(to) - day(from)) / DAY_MS
    };
    let now = fields(now_ms);
    if period == Period::Hours24 {
        let last = now_ms - ((now.minutes * 60 + now.seconds) * 1000 + now.ms);
        return PeriodBuckets::new(BucketUnit::Hour, 24, |index| last - (23 - index) * (HOUR_MS as i64));
    }
    if let Some(days) = period.days() {
        return PeriodBuckets::new(BucketUnit::Day, days, |index| {
            midnight(now.year, now.month, now.day + index - days + 1)
        });
    }
    let first = fields(first_ms.filter(|first_ms| *first_ms <= now_ms).unwrap_or(now_ms));
    let first_day = fields(midnight(first.year, first.month, first.day));
    let span = days_between(first_day, now) + 1;
    if span <= 120 {
        let day = |offset: i64| midnight(first_day.year, first_day.month, first_day.day + offset);
        return PeriodBuckets::new(BucketUnit::Day, span, day);
    }
    if span <= 731 {
        let monday = |date: LocalFields| fields(midnight(date.year, date.month, date.day - (date.weekday + 6) % 7));
        let start = monday(first_day);
        let weeks = round(days_between(start, monday(now)) as f64 / 7.0) as i64 + 1;
        let week = |offset: i64| midnight(start.year, start.month, start.day + 7 * offset);
        return PeriodBuckets::new(BucketUnit::Week, weeks, week);
    }
    let months = (now.year - first.year) * 12 + now.month - first.month + 1;
    PeriodBuckets::new(BucketUnit::Month, months, |index| midnight(first.year, first.month + index, 1))
}

/// The index of the bucket that holds `time_ms`; `None` outside [`starts_ms[0]`, `end_ms`).
pub fn bucket_index(starts_ms: &[f64], end_ms: f64, time_ms: f64) -> Option<usize> {
    if time_ms >= end_ms {
        return None;
    }
    starts_ms.partition_point(|start_ms| *start_ms <= time_ms).checked_sub(1)
}

struct Sum<'a> {
    app: &'a Arc<str>,
    model: &'a Arc<str>,
    slot: f64,
    tokens: Tokens,
}

/// The parts with one copy of each key, across the whole scan: Claude copies records into resumed and forked transcripts. The first part of a
/// key wins, so the caller gives the parts in a stable order.
fn unique_parts(parts: &[Part]) -> impl Iterator<Item = &Part> {
    let mut seen = HashSet::new();
    parts.iter().filter(move |part| part.key.as_deref().is_none_or(|key| seen.insert(key)))
}

fn sum_parts(parts: &[Part], slot_of: impl Fn(f64) -> Option<f64>) -> Vec<Sum<'_>> {
    let mut sums = IndexMap::new();
    for part in unique_parts(parts) {
        let Some(slot) = slot_of(part.at_ms) else { continue };
        let (app, model) = (&part.app, &part.model);
        let new_sum = || Sum { app, model, slot, tokens: Tokens::default() };
        sums.entry((app, model, slot.to_bits())).or_insert_with(new_sum).tokens.add(part.tokens);
    }
    let mut sums: Vec<Sum> = sums.into_values().filter(|sum| sum.tokens.sum() > 0.0).collect();
    sums.sort_by(|a, b| {
        compare_numbers(a.slot, b.slot)
            .then_with(|| js::locale_compare(a.app, b.app))
            .then_with(|| js::locale_compare(a.model, b.model))
    });
    sums
}

/// The tokens of an app and a model in one bucket, with the cost of the price table (`None` when Unpriced).
#[derive(Clone, Debug, PartialEq)]
pub struct BucketRecord {
    pub app: Arc<str>,
    pub model: Arc<str>,
    pub bucket: usize,
    pub tokens: Tokens,
    pub cost: Option<Cost>,
}

/// Records per (app, model, local bucket).
pub fn aggregate_buckets(parts: &[Part], starts_ms: &[f64], end_ms: f64, rates: &RateTable) -> Vec<BucketRecord> {
    sum_parts(parts, |at_ms| bucket_index(starts_ms, end_ms, at_ms).map(|index| index as f64))
        .into_iter()
        .map(|Sum { app, model, slot, tokens }| BucketRecord {
            app: app.clone(),
            model: model.clone(),
            bucket: slot as usize,
            tokens,
            cost: price_tokens(rates, model, tokens),
        })
        .collect()
}

/// Hour parts (member, imported, and ledger-only records) that cross a bucket edge, in a time zone with a 30- or 45-minute offset, go to the
/// two buckets by the minutes in each: integer tokens that sum to the whole. Other parts stay as they are.
pub fn split_hours(parts: Vec<Part>, starts_ms: &[f64], end_ms: f64) -> Vec<Part> {
    let mut edges = starts_ms.to_vec();
    edges.extend(Some(end_ms).filter(|end_ms| end_ms.is_finite()));
    let mut result = Vec::with_capacity(parts.len());
    for part in parts {
        let next_edge = edges.get(edges.partition_point(|edge_ms| *edge_ms <= part.at_ms)).copied();
        let Some(edge_ms) = next_edge.filter(|edge_ms| *edge_ms < part.at_ms + HOUR_MS) else {
            result.push(part);
            continue;
        };
        let first =
            Tokens::from_array(part.tokens.to_array().map(|count| round(count * (edge_ms - part.at_ms) / HOUR_MS)));
        let rest = part.tokens.zip(first, |whole, first| whole - first);
        result.push(Part { tokens: first, ..part.clone() });
        result.push(Part { at_ms: edge_ms, tokens: rest, ..part });
    }
    result
}

/// The tokens of an app and a model in one UTC hour.
#[derive(Clone, Debug, PartialEq)]
pub struct HourRecord {
    pub app: Arc<str>,
    pub model: Arc<str>,
    pub hour_ms: f64,
    pub tokens: Tokens,
}

/// Records per (app, model, UTC hour start) with tokens only, for the hours in [`since_ms`, `until_ms`).
pub fn aggregate_hourly(parts: &[Part], since_ms: f64, until_ms: f64) -> Vec<HourRecord> {
    let hour_of = |at_ms: f64| (at_ms >= since_ms && at_ms < until_ms).then(|| (at_ms / HOUR_MS).floor() * HOUR_MS);
    sum_parts(parts, hour_of)
        .into_iter()
        .map(|Sum { app, model, slot, tokens }| HourRecord {
            app: app.clone(),
            model: model.clone(),
            hour_ms: slot,
            tokens,
        })
        .collect()
}

/// The tokens of a session per model, with the model names of the records (tier tags kept).
#[derive(Clone, Debug, PartialEq)]
pub struct SessionUsage {
    pub app: Arc<str>,
    pub id: Arc<str>,
    /// Empty from `session_sums`: the caller has the titles.
    pub title: String,
    pub models: Vec<(Arc<str>, Tokens)>,
}

impl SessionUsage {
    fn tokens(&self) -> f64 {
        self.models.iter().fold(0.0, |sum, (_, tokens)| sum + tokens.sum())
    }

    /// A session of the member reply.
    pub fn to_value(&self) -> Value {
        let model = |(model, tokens): &(Arc<str>, Tokens)| json!({ "model": **model, "tokens": tokens.to_value() });
        json!({
            "id": *self.id,
            "app": *self.app,
            "title": self.title,
            "models": self.models.iter().map(model).collect::<Vec<_>>(),
        })
    }
}

/// The tokens of each session and model in [`since_ms`, `until_ms`), with the dedupe of the records, so the session sums and the second value
/// (the parts with no session) add up to the records of the same parts.
pub fn session_sums(parts: &[Part], since_ms: f64, until_ms: f64) -> (Vec<SessionUsage>, Tokens) {
    let mut sessions = IndexMap::new();
    let mut none = Tokens::default();
    for part in unique_parts(parts) {
        if part.at_ms < since_ms || part.at_ms >= until_ms {
            continue;
        }
        match part.session.as_ref().filter(|session| !session.is_empty()) {
            Some(session) => {
                let models: &mut IndexMap<&Arc<str>, Tokens> = sessions.entry((&part.app, session)).or_default();
                models.entry(&part.model).or_default().add(part.tokens);
            }
            None => none.add(part.tokens),
        }
    }
    let mut list = Vec::with_capacity(sessions.len());
    for ((app, id), models) in sessions {
        let with_tokens = models.into_iter().filter(|(_, tokens)| tokens.sum() > 0.0);
        let models: Vec<_> = with_tokens.map(|(model, tokens)| (model.clone(), tokens)).collect();
        if !models.is_empty() {
            list.push(SessionUsage { app: app.clone(), id: id.clone(), title: String::new(), models });
        }
    }
    (list, none)
}

/// The tokens and the cost of a session over its models.
#[derive(Clone, Debug, PartialEq)]
pub struct PricedSession {
    pub app: Arc<str>,
    pub id: Arc<str>,
    pub title: String,
    pub tokens: Tokens,
    /// The priced part.
    pub cost: f64,
    /// The session has tokens of a model that has no price.
    pub unpriced: bool,
}

/// One pricing for the local and the member sessions, with the function of the records.
pub fn price_sessions(sessions: Vec<SessionUsage>, rates: &RateTable) -> Vec<PricedSession> {
    let price = |SessionUsage { app, id, title, models }: SessionUsage| {
        let mut tokens = Tokens::default();
        let (mut cost, mut unpriced) = (0.0, false);
        for (model, sum) in &models {
            tokens.add(*sum);
            match price_tokens(rates, model, *sum) {
                Some(price) => cost += price.total,
                None => unpriced |= sum.sum() > 0.0,
            }
        }
        PricedSession { app, id, title, tokens, cost: round_usd(cost), unpriced }
    };
    sessions.into_iter().map(price).collect()
}

fn compare_texts(a: [&str; 3], b: [&str; 3]) -> Ordering {
    a.iter().zip(b).map(|(a, b)| js::utf16_compare(a, b)).find(|order| order.is_ne()).unwrap_or(Ordering::Equal)
}

/// The union of the `count` priced sessions with the most cost and the `count` with the most tokens; ties go to the title, then the ID.
pub fn top_sessions(sessions: &[PricedSession], count: usize) -> Vec<&PricedSession> {
    let more_cost = |a: &PricedSession, b: &PricedSession| compare_numbers(b.cost, a.cost);
    let more_tokens = |a: &PricedSession, b: &PricedSession| compare_numbers(b.tokens.sum(), a.tokens.sum());
    let tie =
        |a: &PricedSession, b: &PricedSession| compare_texts([&a.title, &a.id, &a.app], [&b.title, &b.id, &b.app]);
    let mut by_cost: Vec<usize> = (0..sessions.len()).collect();
    let mut by_tokens = by_cost.clone();
    by_cost.sort_by(|a, b| {
        let (a, b) = (&sessions[*a], &sessions[*b]);
        more_cost(a, b).then_with(|| more_tokens(a, b)).then_with(|| tie(a, b))
    });
    by_tokens.sort_by(|a, b| {
        let (a, b) = (&sessions[*a], &sessions[*b]);
        more_tokens(a, b).then_with(|| more_cost(a, b)).then_with(|| tie(a, b))
    });
    let mut seen = HashSet::new();
    let top = by_cost.into_iter().take(count).chain(by_tokens.into_iter().take(count));
    top.filter(|index| seen.insert(*index)).map(|index| &sessions[index]).collect()
}

pub const MAX_MEMBER_SESSIONS: usize = 2000;
pub const MAX_SESSION_MODELS: usize = 16;

/// The member reply: the `MAX_MEMBER_SESSIONS` sessions (with models, no cost) with the most tokens; ties go to the title, then the ID.
pub fn member_sessions(mut sessions: Vec<SessionUsage>) -> Vec<SessionUsage> {
    sessions.sort_by(|a, b| {
        compare_numbers(b.tokens(), a.tokens())
            .then_with(|| compare_texts([&a.title, &a.id, &a.app], [&b.title, &b.id, &b.app]))
    });
    sessions.truncate(MAX_MEMBER_SESSIONS);
    sessions
}

/// The sessions of a member reply (contract 4): only plain strings, 1 to `MAX_SESSION_MODELS` models with finite counts of 0 or more, at most
/// `MAX_MEMBER_SESSIONS`, and only the contract fields. The asking side prices them.
pub fn valid_sessions(sessions: &Value) -> Vec<SessionUsage> {
    let sessions = sessions.as_array().map(Vec::as_slice).unwrap_or_default();
    sessions.iter().filter_map(valid_session).take(MAX_MEMBER_SESSIONS).collect()
}

fn valid_session(item: &Value) -> Option<SessionUsage> {
    let text = |item: &Value, name: &str| -> Option<Arc<str>> {
        item.get(name)?.as_str().filter(|text| js::utf16_len(text) <= 300).map(Arc::from)
    };
    let model = |item: &Value| {
        let count = |name: &str| item.get("tokens")?.get(name)?.as_f64().filter(|count| *count >= 0.0);
        let tokens = Tokens {
            uncached: count("uncached")?,
            cache_read: count("cacheRead")?,
            cache_write: count("cacheWrite")?,
            output: count("output")?,
        };
        Some((text(item, "model").filter(|model| !model.is_empty())?, tokens))
    };
    let models = item.get("models")?.as_array().filter(|models| (1..=MAX_SESSION_MODELS).contains(&models.len()))?;
    Some(SessionUsage {
        app: text(item, "app")?,
        id: text(item, "id").filter(|id| !id.is_empty())?,
        title: text(item, "title")?.to_string(),
        models: models.iter().map(model).collect::<Option<_>>()?,
    })
}
