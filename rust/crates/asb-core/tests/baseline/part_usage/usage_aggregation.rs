//! `test/usage-aggregation.test.mjs`: local buckets per the activity contract, in time zones with DST.

use std::sync::LazyLock;

use asb_core::js;
use asb_core::usage::Part;
use asb_core::usage::buckets::*;
use asb_core::usage::pricing::{Cost, RateTable, parse_rate_table};
use jiff::tz::TimeZone;
use serde_json::json;

use super::{ms, tokens};

const HOUR: f64 = 3_600_000.0;
static NEW_YORK: LazyLock<TimeZone> = LazyLock::new(|| TimeZone::get("America/New_York").unwrap());

/// `new Date(year, month, day, hours, minutes).getTime()` in New York; `month` is 0 to 11.
fn local(year: i64, month: i64, day: i64, hours: i64, minutes: i64) -> f64 {
    js::local_ms_in(&NEW_YORK, year, month, day, hours, minutes, 0, 0) as f64
}

fn day(year: i64, month: i64, day: i64) -> f64 {
    local(year, month, day, 0, 0)
}

fn buckets(period: Period, now_ms: f64, first_ms: Option<f64>) -> PeriodBuckets {
    period_buckets(period, now_ms as i64, first_ms.map(|first_ms| first_ms as i64), Some(&NEW_YORK))
}

fn part(at_ms: f64) -> Part {
    Part {
        app: "claude".into(),
        model: "claude-test-5".into(),
        at_ms,
        tokens: tokens(10, 100, 0, 5),
        key: None,
        session: None,
    }
}

#[test]
fn day_buckets_are_local_midnights_across_the_dst_end_today_last() {
    let now = local(2026, 10, 3, 12, 0);
    let PeriodBuckets { unit, starts_ms, end_ms } = buckets(Period::Days7, now, None);
    assert_eq!(unit, BucketUnit::Day);
    let wanted: Vec<f64> = [28, 29, 30, 31]
        .map(|date| day(2026, 9, date))
        .into_iter()
        .chain([1, 2, 3].map(|date| day(2026, 10, date)))
        .collect();
    assert_eq!(starts_ms, wanted);
    // 1 November 2026 has 25 hours in New York.
    assert_eq!(starts_ms[5] - starts_ms[4], 25.0 * HOUR);
    assert_eq!(end_ms, day(2026, 10, 4));
    assert_eq!(buckets(Period::Days30, now, None).starts_ms.len(), 30);
    assert_eq!(buckets(Period::Days90, now, None).starts_ms.len(), 90);
    // 23:30 on 1 November is in its day; 00:10 on 2 November is in the next one.
    assert_eq!(bucket_index(&starts_ms, end_ms, local(2026, 10, 1, 23, 30)), Some(4));
    assert_eq!(bucket_index(&starts_ms, end_ms, local(2026, 10, 2, 0, 10)), Some(5));
    assert_eq!(bucket_index(&starts_ms, end_ms, starts_ms[0]), Some(0));
    assert_eq!(bucket_index(&starts_ms, end_ms, starts_ms[0] - 1.0), None);
    assert_eq!(bucket_index(&starts_ms, end_ms, end_ms), None);
}

#[test]
fn the_api_only_91d_period_ends_today_at_local_midnights_across_dst() {
    let PeriodBuckets { unit, starts_ms, end_ms } = buckets(Period::Days91, local(2026, 10, 3, 12, 0), None);
    assert_eq!(unit, BucketUnit::Day);
    assert_eq!(starts_ms, (0..91).map(|index| day(2026, 10, 3 - 90 + index)).collect::<Vec<_>>());
    assert_eq!(end_ms, day(2026, 10, 4));
    assert!(starts_ms.windows(2).any(|pair| pair[1] - pair[0] == 25.0 * HOUR));
    assert_eq!(Period::ALL.map(Period::name), ["24h", "7d", "30d", "90d", "all", "91d"]);
}

#[test]
fn hourly_buckets_end_at_the_local_hour_of_now_across_the_repeated_hour() {
    let PeriodBuckets { unit, starts_ms, end_ms } = buckets(Period::Hours24, local(2026, 10, 1, 12, 40), None);
    assert_eq!(unit, BucketUnit::Hour);
    assert_eq!(starts_ms.len(), 24);
    assert_eq!(starts_ms[23], local(2026, 10, 1, 12, 0));
    assert_eq!(end_ms, starts_ms[23] + HOUR);
    assert!(starts_ms.windows(2).all(|pair| pair[1] - pair[0] == HOUR));
    // The local hour 01:00 shows twice (EDT, then EST).
    let is_one = |start: &&f64| js::local_fields_in(&NEW_YORK, **start as i64).unwrap().hours == 1;
    assert_eq!(starts_ms.iter().filter(is_one).count(), 2);
}

#[test]
fn totals_per_app_model_and_local_bucket_with_cost_and_unpriced() {
    let PeriodBuckets { starts_ms, end_ms, .. } = buckets(Period::Days7, local(2026, 10, 3, 12, 0), None);
    let rates = parse_rate_table(&json!({ "claude-test-5":
        { "input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6, "cache_read_input_token_cost": 1e-7 } }));
    let parts = [
        part(local(2026, 10, 1, 23, 30)),
        part(local(2026, 10, 1, 1, 15)),
        part(local(2026, 10, 2, 0, 10)),
        Part { app: "codex".into(), model: "unknown-test".into(), ..part(local(2026, 10, 2, 0, 20)) },
        part(day(2026, 9, 1)),
        // A copied Claude message counts once.
        Part { key: Some("k1".into()), ..part(local(2026, 10, 3, 9, 0)) },
        Part { key: Some("k1".into()), ..part(local(2026, 10, 3, 10, 0)) },
    ];
    let records = aggregate_buckets(&parts, &starts_ms, end_ms, &rates);
    let rows: Vec<_> =
        records.iter().map(|record| (&*record.app, &*record.model, record.bucket, record.tokens.output)).collect();
    assert_eq!(
        rows,
        [
            ("claude", "claude-test-5", 4, 10.0),
            ("claude", "claude-test-5", 5, 5.0),
            ("codex", "unknown-test", 5, 5.0),
            ("claude", "claude-test-5", 6, 5.0),
        ]
    );
    let cost = Cost {
        uncached: 0.00002,
        cache_read: 0.00002,
        cache_write: 0.0,
        output: 0.00002,
        total: 0.00006,
        savings: 0.00018,
    };
    assert_eq!(records[0].cost, Some(cost));
    assert_eq!(records[2].cost, None);
}

#[test]
fn hourly_parts_use_utc_hour_starts_in_the_window() {
    let at = ms("2026-11-01T05:40:00Z");
    let parts = [part(at), part(at + 600_000.0), part(at + HOUR), part(at - 10.0 * HOUR)];
    let hourly = aggregate_hourly(&parts, at - HOUR, at + 2.0 * HOUR);
    let rows: Vec<_> = hourly.iter().map(|record| (record.hour_ms, record.tokens.output)).collect();
    assert_eq!(rows, [(ms("2026-11-01T05:00:00Z"), 10.0), (ms("2026-11-01T06:00:00Z"), 5.0)]);
}

#[test]
fn all_time_months_are_local_month_starts_across_dst_and_the_new_year_after_731_days() {
    let first = local(2024, 9, 20, 12, 0);
    let PeriodBuckets { unit, starts_ms, end_ms } = buckets(Period::All, local(2027, 1, 10, 12, 0), Some(first));
    assert_eq!(unit, BucketUnit::Month);
    assert_eq!(starts_ms.len(), 29);
    assert_eq!(
        starts_ms[24..],
        [day(2026, 9, 1), day(2026, 10, 1), day(2026, 11, 1), day(2027, 0, 1), day(2027, 1, 1)]
    );
    assert_eq!(end_ms, day(2027, 2, 1));
    assert_eq!(starts_ms[26] - starts_ms[25], 30.0 * 24.0 * HOUR + HOUR);
}

#[test]
fn all_time_takes_its_unit_from_the_span_of_local_days_day_up_to_120_week_up_to_731_then_month() {
    let now = local(2026, 9, 20, 12, 0);
    let days_back = |days: i64, hours: i64| local(2026, 9, 20 - days, hours, 0);
    // 120 days counted, both ends included: daily buckets from the first day to today.
    let days = buckets(Period::All, now, Some(days_back(119, 23)));
    assert_eq!((days.unit, days.starts_ms.len()), (BucketUnit::Day, 120));
    assert_eq!((days.starts_ms[0], days.starts_ms[119]), (day(2026, 9, 20 - 119), day(2026, 9, 20)));
    assert_eq!(days.end_ms, day(2026, 9, 21));
    // 121 days: Monday weeks from the Monday on or before the first day to the week of today.
    let first = days_back(120, 9);
    let weeks = buckets(Period::All, now, Some(first));
    assert_eq!(weeks.unit, BucketUnit::Week);
    for start in &weeks.starts_ms {
        let fields = js::local_fields_in(&NEW_YORK, *start as i64).unwrap();
        assert_eq!((fields.weekday, fields.hours), (1, 0));
    }
    assert!(weeks.starts_ms[0] <= first && first < weeks.starts_ms[1]);
    assert_eq!(weeks.starts_ms.last(), Some(&day(2026, 9, 19)));
    assert_eq!(weeks.end_ms, day(2026, 9, 26));
    // 731 and 732 days.
    assert_eq!(buckets(Period::All, now, Some(days_back(730, 9))).unit, BucketUnit::Week);
    assert_eq!(buckets(Period::All, now, Some(days_back(731, 9))).unit, BucketUnit::Month);
    // No data, or a first time after now: one day, today.
    let today = PeriodBuckets { unit: BucketUnit::Day, starts_ms: vec![day(2026, 9, 20)], end_ms: day(2026, 9, 21) };
    assert_eq!(buckets(Period::All, now, None), today);
    assert_eq!(buckets(Period::All, now, Some(now + 1.0)), today);
}

#[test]
fn all_time_weeks_start_on_local_mondays_across_a_dst_change_in_europe_berlin() {
    let berlin = TimeZone::get("Europe/Berlin").unwrap();
    let (now, first) = (ms("2026-10-20T10:00:00Z") as i64, ms("2026-03-25T10:00:00Z") as i64);
    let PeriodBuckets { unit, starts_ms, end_ms } = period_buckets(Period::All, now, Some(first), Some(&berlin));
    assert_eq!(unit, BucketUnit::Week);
    // The week of 2026-03-29 has 167 hours; the next Monday is still 00:00 local time.
    assert_eq!(starts_ms[..2], [ms("2026-03-22T23:00:00Z"), ms("2026-03-29T22:00:00Z")]);
    assert_eq!(starts_ms[1] - starts_ms[0], 167.0 * HOUR);
    for start in &starts_ms {
        let fields = js::local_fields_in(&berlin, *start as i64).unwrap();
        assert_eq!((fields.weekday, fields.hours), (1, 0));
    }
    assert_eq!(end_ms, ms("2026-10-25T23:00:00Z"));
}

#[test]
fn the_repeated_hour_stays_current() {
    for (zone, times, expected) in [
        ("America/New_York", &["2026-11-01T06:03:00Z", "2026-11-01T06:59:00Z"][..], "2026-11-01T06:00:00Z"),
        ("Europe/Berlin", &["2026-10-25T01:30:00Z"], "2026-10-25T01:00:00Z"),
    ] {
        let zone = TimeZone::get(zone).unwrap();
        for time in times {
            let buckets = period_buckets(Period::Hours24, ms(time) as i64, None, Some(&zone));
            assert_eq!(buckets.starts_ms.last(), Some(&ms(expected)));
            assert!(ms(time) < buckets.end_ms);
        }
    }
}

/// The report of the engine uses the zone of the process (`TZ`).
#[cfg(unix)]
#[test]
fn with_no_zone_the_buckets_are_in_the_zone_of_the_process() {
    let test = "part_usage::usage_aggregation::with_no_zone_the_buckets_are_in_the_zone_of_the_process";
    if crate::support::in_own_process(test, &[("TZ", "America/New_York")]).is_some() {
        let (now, first) = (local(2026, 10, 3, 12, 0), local(2026, 1, 1, 0, 0));
        for period in Period::ALL {
            let wanted = buckets(period, now, Some(first));
            assert_eq!(period_buckets(period, now as i64, Some(first as i64), None), wanted);
        }
    }
}

#[test]
fn an_hour_part_that_crosses_a_bucket_edge_is_split_by_its_minutes_into_integer_tokens_that_sum_to_the_whole() {
    let at = ms("2026-11-03T18:00:00Z");
    let minutes = |count: f64| count * 60_000.0;
    // Edges at :45 (a +5:45 zone): 45 minutes before the edge and 15 after.
    let starts = [at - minutes(15.0) - 24.0 * HOUR, at + minutes(45.0)];
    let end = at + minutes(45.0) + 24.0 * HOUR;
    let whole = Part { tokens: tokens(7, 101, 0, 1), ..part(at) };
    assert_eq!(
        split_hours(vec![whole.clone()], &starts, end),
        [
            Part { tokens: tokens(5, 76, 0, 1), ..whole.clone() },
            Part { at_ms: at + minutes(45.0), tokens: tokens(2, 25, 0, 0), ..whole.clone() },
        ]
    );
    // Hours on whole-hour edges stay as they are; an hour that starts before the first bucket gives its later minutes to it.
    let later = Part { at_ms: at + 2.0 * HOUR, ..whole.clone() };
    assert_eq!(split_hours(vec![later.clone()], &[at, at + 24.0 * HOUR], at + 48.0 * HOUR), [later]);
    let (starts, end) = ([at + minutes(30.0)], at + 24.0 * HOUR);
    let early = split_hours(vec![whole.clone()], &starts, end);
    let records = aggregate_buckets(&early, &starts, end, &RateTable::default());
    assert_eq!(records.iter().map(|record| record.tokens).collect::<Vec<_>>(), [tokens(3, 50, 0, 0)]);
    // With no finite end, the last bucket keeps the whole hour.
    assert_eq!(split_hours(vec![whole.clone()], &[at - HOUR], f64::INFINITY), [whole]);
}
