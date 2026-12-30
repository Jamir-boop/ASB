use std::collections::BTreeSet;

use asb_board::logic::py;
use asb_board::logic::usage::number::{self, Number};
use asb_board::logic::usage::{
    Metric, USAGE_PARTS, USAGE_SESSION_ROWS, UsageReply, UsageView, usage_app_value, usage_axis, usage_cost_basis,
    usage_machine_value, usage_ring_note, usage_round_arcs, usage_sessions, usage_toggle, usage_unpriced_note,
    usage_view,
};
use serde_json::{Value, json};

use super::{row, sample};

const ALL: [&str; 3] = ["desk", "laptop", "studio"];
const METRICS: [Metric; 2] = [Metric::Cost, Metric::Tokens];

fn reply(period: &str) -> Value {
    sample("usage-sample.json")[period].clone()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).into()).collect()
}

fn view(reply: &Value, on: &[&str], metric: Metric) -> UsageView {
    usage_view(&UsageReply::read(row(reply)), &set(on), metric)
}

fn near(a: f64, b: f64, delta: f64) {
    assert!((a - b).abs() <= delta, "{a} is not {b}");
}

/// `format_cost` of the part P02
fn dollars(cost: f64) -> String {
    format!("${}", py::group_thousands(&format!("{cost:.2}")))
}

fn assert_consistent(view: &UsageView) {
    let total = view.total.float();
    let is_cost = view.metric == Metric::Cost;
    near(total, if is_cost { view.cost } else { view.tokens }.float(), 0.01);
    near(view.machines.iter().map(|machine| machine.value.float()).sum(), total, 0.01);
    near(view.apps.iter().map(|app| app.value.float()).sum(), total, 0.01);
    near(view.models.iter().filter_map(|model| model.value).map(Number::float).sum(), total, 0.01);
    let sum = |values: &mut dyn Iterator<Item = f64>| values.sum::<f64>();
    let app_tokens = sum(&mut view.apps.iter().map(|app| app.amount.tokens.float()));
    assert_eq!(sum(&mut view.makers.iter().map(|maker| maker.tokens.float())), app_tokens);
    let app_cost = sum(&mut view.apps.iter().map(|app| app.amount.cost.float()));
    near(sum(&mut view.makers.iter().map(|maker| maker.cost.float())), app_cost, 1e-9);
    near(sum(&mut view.makers.iter().filter_map(|maker| maker.value).map(Number::float)), total, 1e-9);
    assert_eq!(number::sum(view.parts), view.tokens);
    near(sum(&mut view.bars.iter().flat_map(|bar| bar.apps.values().map(|value| value.float()))), total, 0.01);
    near(sum(&mut view.bars.iter().flat_map(|bar| bar.machines.values().map(|value| value.float()))), total, 0.01);
    for machine in &view.machines {
        let apps = ["codex", "claude", "opencode", "antigravity", "grok", "pi", "mcode", ""];
        near(sum(&mut apps.iter().map(|app| machine.app(app).value(view.metric).float())), machine.value.float(), 0.01);
    }
    if is_cost {
        near(number::sum(view.cost_parts).float(), total, 0.01);
    }
}

fn record_tokens(record: &Value) -> f64 {
    row(&record["tokens"]).values().map(|count| count.as_f64().unwrap()).sum()
}

#[test]
fn every_period_and_metric_is_consistent() {
    for (period, buckets) in [("24h", 24), ("7d", 7), ("30d", 30), ("90d", 90), ("all", 4)] {
        let reply = reply(period);
        for metric in METRICS {
            let view = view(&reply, &ALL, metric);
            assert_eq!(view.bars.len(), buckets, "{period}");
            assert_consistent(&view);
            assert_eq!(
                view.tokens.float(),
                reply["records"].as_array().unwrap().iter().map(record_tokens).sum::<f64>()
            );
        }
    }
}

#[test]
fn the_totals_cost_basis() {
    let mut view = view(&reply("30d"), &ALL, Metric::Tokens);
    // In either metric: the cost of the Totals has the same basis.
    assert_eq!(usage_cost_basis(&view), "if paid at API prices · without 1 unpriced model");
    view.unpriced_models = vec!["model-a".into(), "model-b".into()];
    assert_eq!(usage_cost_basis(&view), "if paid at API prices · without 2 unpriced models");
    view.unpriced_tokens = Number::ZERO;
    assert_eq!(usage_cost_basis(&view), "if paid at API prices");
}

#[test]
fn makers_have_priced_cost_or_tokens_and_shares() {
    let reply = reply("30d");
    let makers = view(&reply, &ALL, Metric::Cost).makers;
    let ids: Vec<&str> = makers.iter().map(|maker| maker.id.as_str()).collect();
    assert_eq!(ids, ["Anthropic", "OpenAI", "Xiaomi MiMo"]);
    assert_eq!((makers[2].value, makers[2].share, makers[2].is_priced), (None, None, false));
    assert!(makers[2].tokens > Number::ZERO);
    let makers = view(&reply, &ALL, Metric::Tokens).makers;
    let mimo = makers.iter().find(|maker| maker.id == "Xiaomi MiMo").unwrap();
    assert_eq!(mimo.value, Some(mimo.tokens));
    assert!(mimo.share.unwrap() > 0.0);
    near(makers.iter().filter_map(|maker| maker.share).sum(), 1.0, 1e-9);
}

#[test]
fn maker_order_missing_values_and_machine_filter() {
    let mut reply = reply("30d");
    let template = reply["records"][0].clone();
    let record = |maker: Value, output: u32, is_priced: bool| {
        let mut record = row(&template).clone();
        record.insert("maker".into(), maker);
        record.insert("tokens".into(), json!({ "cacheRead": 0, "cacheWrite": 0, "uncached": 0, "output": output }));
        if !is_priced {
            record.insert("cost".into(), Value::Null);
        }
        Value::Object(record)
    };
    let ids = |reply: &Value, on: &[&str]| {
        view(reply, on, Metric::Cost).makers.into_iter().map(|maker| maker.id).collect::<Vec<_>>()
    };
    let others = [record(json!("Google"), 10, true), record(json!("xAI"), 20, false)];
    reply["records"] = json!([record(json!("Other"), 100, false), others[0], others[1]]);
    assert_eq!(ids(&reply, &ALL), ["Google", "xAI", "Other"]);
    for missing in [None, Some(json!("")), Some(json!(123))] {
        let mut first = record(missing.clone().unwrap_or_default(), 100, false);
        if missing.is_none() {
            first.as_object_mut().unwrap().remove("maker");
        }
        reply["records"][0] = first;
        let other = view(&reply, &ALL, Metric::Cost).makers.pop().unwrap();
        assert_eq!((other.id.as_str(), other.tokens), ("Other", Number::Int(100)), "{missing:?}");
    }
    let mut off = record(json!("Off"), 5, true);
    off["machineId"] = json!("studio");
    reply["records"].as_array_mut().unwrap().push(off);
    assert!(!ids(&reply, &["desk", "laptop"]).contains(&"Off".into()));
    // Equal cost: the label order wins over the tokens.
    reply["records"] = json!([record(json!("Zhipu"), 500, true), record(json!("Alibaba"), 10, true)]);
    assert_eq!(ids(&reply, &ALL), ["Alibaba", "Zhipu"]);
}

#[test]
fn a_machine_that_is_off_leaves_every_number() {
    let reply = reply("30d");
    let on = ["desk", "laptop"];
    for metric in METRICS {
        let view = view(&reply, &on, metric);
        assert_consistent(&view);
        let records = reply["records"].as_array().unwrap().iter();
        let kept: Vec<&Value> = records.filter(|record| record["machineId"] != "studio").collect();
        assert_eq!(view.tokens.float(), kept.iter().map(|record| record_tokens(record)).sum::<f64>());
        near(view.cost.float(), kept.iter().filter_map(|record| record["cost"]["total"].as_f64()).sum(), 0.01);
        assert_eq!(view.machines.iter().map(|machine| machine.id.as_str()).collect::<Vec<_>>(), on);
        assert!(!view.bars.iter().any(|bar| bar.machines.contains_key("studio")));
        assert!(!view.models.iter().any(|model| model.machines.contains(&"studio".into())));
        assert!(!usage_round_arcs(&view).iter().any(|arc| arc.machine == "studio"));
        assert!(view.total < self::view(&reply, &ALL, metric).total);
    }
    assert_eq!(dollars(view(&reply, &on, Metric::Cost).cost.float()), "$2,096.01");
}

#[test]
fn the_last_machine_stays_on() {
    assert_eq!(usage_toggle(&set(&["desk", "laptop"]), "desk"), set(&["laptop"]));
    assert_eq!(usage_toggle(&set(&["laptop"]), "laptop"), set(&["laptop"]));
    assert_eq!(usage_toggle(&set(&["laptop"]), "desk"), set(&["desk", "laptop"]));
    assert_eq!(usage_toggle(&set(&[]), "desk"), set(&["desk"]));
}

#[test]
fn the_opus_cost_follows_the_rate_formula() {
    let reply = reply("30d");
    let records = reply["records"].as_array().unwrap().iter().filter(|record| record["model"] == "claude-opus-5-5");
    let price = |record: &Value| {
        let parts = USAGE_PARTS.map(|part| record["tokens"][part].as_f64().unwrap());
        parts.into_iter().zip([0.5, 6.25, 5.0, 25.0]).map(|(count, rate)| count * rate).sum::<f64>()
    };
    let expected = records.map(price).sum::<f64>() / 1e6;
    let view = view(&reply, &ALL, Metric::Cost);
    let cost = view.models.iter().find(|model| model.model == "claude-opus-5-5").unwrap().cost.unwrap().float();
    near(cost, expected, 0.01);
    assert_eq!(dollars(cost), "$923.90");
}

#[test]
fn the_unpriced_note() {
    let mut reply = reply("30d");
    let note = |reply: &Value, on: &[&str], metric| usage_unpriced_note(&view(reply, on, metric));
    assert_eq!(note(&reply, &ALL, Metric::Cost), "1 unpriced model: 144.2M tokens not in the cost.");
    assert_eq!(note(&reply, &ALL, Metric::Tokens), "");
    assert_eq!(note(&reply, &["laptop"], Metric::Cost), "");
    let mut order: Vec<String> = Vec::new();
    for record in reply["records"].as_array_mut().unwrap() {
        if record["model"] == "gpt-6.1-mini" {
            record["cost"] = Value::Null;
        }
        let model = record["model"].as_str().unwrap().to_owned();
        if record["cost"].is_null() && !order.contains(&model) {
            order.push(model);
        }
    }
    let view = view(&reply, &ALL, Metric::Cost);
    // The names keep the order of their first record.
    assert_eq!(view.unpriced_models, order);
    assert_eq!(order.len(), 2);
    assert_eq!(usage_unpriced_note(&view), "2 unpriced models: 349.3M tokens not in the cost.");
    assert_consistent(&view);
}

#[test]
fn a_row_with_no_price_or_no_report_says_so() {
    let machine = |id: &str, state: &str| json!({ "machineId": id, "name": id, "state": state, "lastReportAtMs": 1 });
    let record = |id: &str, app: &str, cost: Value| {
        let tokens = json!({ "uncached": 1_000_000, "cacheRead": 0, "cacheWrite": 0, "output": 0 });
        json!({ "machineId": id, "app": app, "model": app, "maker": "Made-up", "bucket": 0, "tokens": tokens, "cost": cost })
    };
    let cost = json!({ "uncached": 2, "cacheRead": 0, "cacheWrite": 0, "output": 0, "total": 2, "savings": 0 });
    let reply = json!({
        "machines": [machine("desk", "online"), machine("studio", "offline")],
        "buckets": { "unit": "day", "startsMs": [1000] },
        "records": [record("desk", "codex", cost), record("desk", "pi", Value::Null)],
        "sessions": [],
    });
    let view = view(&reply, &["desk", "studio"], Metric::Cost);
    let machine = |id: &str| usage_machine_value(view.machines.iter().find(|row| row.id == id).unwrap(), &view);
    assert_eq!(machine("desk"), (None, Some("Without 1.0M unpriced tokens".into())));
    assert_eq!(machine("studio"), (Some("No data"), Some("No report from studio in this period".into())));
    let app = |id: &str| usage_app_value(&view.apps.iter().find(|row| row.id == id).unwrap().amount, Metric::Cost);
    assert_eq!(app("codex"), (None, None));
    assert_eq!(app("pi"), (Some("Unpriced"), Some("1.0M tokens with no price".into())));
    let note = usage_ring_note(&view, true, 1, 2).replace('\u{a0}', " ");
    assert_eq!(note, "still reading · 1 of 2 machines · without 1 unpriced model");
}

type Section = Option<asb_board::logic::usage::SessionsSection>;

fn sessions(reply: &Value, on: &[&str], metric: Metric) -> Section {
    usage_sessions(&UsageReply::read(row(reply)), &view(reply, on, metric), metric, USAGE_SESSION_ROWS)
}

/// The sum of the shown rows and the rest
fn sum(rows: impl Iterator<Item = Number>, rest: Number) -> f64 {
    number::sum(rows.chain([rest])).float()
}

fn titles(section: &Section) -> Vec<&str> {
    section.as_ref().unwrap().0.iter().map(|row| row.title.as_str()).collect()
}

#[test]
fn sessions_rank_the_top_8_and_the_rows_add_up_to_the_total() {
    for period in ["7d", "30d", "90d", "all"] {
        let reply = reply(period);
        for metric in METRICS {
            let view = view(&reply, &ALL, metric);
            let (rows, other) = sessions(&reply, &ALL, metric).unwrap();
            let other = other.unwrap();
            assert_eq!(rows.len(), USAGE_SESSION_ROWS, "{period}");
            assert!(rows.is_sorted_by(|a, b| a.value >= b.value));
            // 18 sessions on three machines: 10 more, and Desk has usage with no session.
            assert_eq!(other.label, "Other sessions (10)");
            assert_eq!(other.tip, "10 more sessions, and usage that ASB cannot tie to a session");
            near(sum(rows.iter().map(|row| row.value), other.value), view.total.float(), 1e-6);
            near(rows.iter().map(|row| row.share).sum::<f64>() + other.share, 1.0, 1e-9);
            near(sum(rows.iter().map(|row| row.cost), other.cost), view.cost.float(), 1e-6);
            assert_eq!(sum(rows.iter().map(|row| row.tokens), other.tokens), view.tokens.float());
        }
    }
    let reply = reply("all");
    let (cost, tokens) = (sessions(&reply, &ALL, Metric::Cost), sessions(&reply, &ALL, Metric::Tokens));
    let expected = ["docs", "ui-polish", "changelog", "parser-review", "release-plan", "icons", "migrations", "ci-fix"];
    assert_eq!(titles(&cost), expected);
    assert_ne!(titles(&tokens), titles(&cost));
    let rows = cost.unwrap().0;
    assert_eq!(rows.iter().map(|row| row.app).collect::<BTreeSet<_>>(), BTreeSet::from(["codex", "claude"]));
    assert_eq!(rows.iter().map(|row| row.machine).collect::<BTreeSet<_>>(), BTreeSet::from([0, 1]));
}

#[test]
fn sessions_follow_the_machine_filter() {
    let reply = reply("all");
    // Laptop only: its 6 sessions hold all its usage, so there is no Other row.
    let (rows, other) = sessions(&reply, &["laptop"], Metric::Cost).unwrap();
    assert_eq!(rows.len(), 6);
    assert_eq!(other, None);
    let total = view(&reply, &["laptop"], Metric::Cost).total.float();
    near(sum(rows.iter().map(|row| row.value), Number::ZERO), total, 1e-6);
    // Desk only: 8 sessions, 0 more, and its usage with no session.
    let (rows, other) = sessions(&reply, &["desk"], Metric::Tokens).unwrap();
    let other = other.unwrap();
    let texts = ("Usage with no session", "Usage that ASB cannot tie to a session");
    assert_eq!((rows.len(), other.label.as_str(), other.tip.as_str()), (8, texts.0, texts.1));
    let total = view(&reply, &["desk"], Metric::Tokens).total;
    assert_eq!(sum(rows.iter().map(|row| row.value), other.value), total.float());
    // Only the OpenCode session of Desk (its model has no price) is unpriced.
    let unpriced: Vec<_> =
        rows.iter().filter(|row| row.is_unpriced).map(|row| (row.title.as_str(), row.cost)).collect();
    assert_eq!(unpriced, [("bridge-tests", Number::ZERO)]);
    assert!(rows.iter().all(|row| row.is_unpriced || row.cost > Number::ZERO));
    // Studio and Laptop: 10 sessions, 8 shown, 2 more, all usage tied.
    let other = sessions(&reply, &["studio", "laptop"], Metric::Cost).unwrap().1.unwrap();
    assert_eq!((other.label.as_str(), other.tip.as_str()), ("Other sessions (2)", "2 more sessions"));
}

#[test]
fn sessions_hide_with_no_session_and_ties_go_to_the_title_then_the_id() {
    // In 24 hours, Studio has no usage and no session.
    assert_eq!(sessions(&reply("24h"), &["studio"], Metric::Cost), None);
    let mut reply = reply("30d");
    reply.as_object_mut().unwrap().remove("sessions");
    assert_eq!(sessions(&reply, &ALL, Metric::Cost), None);
    reply["sessions"] = json!({ "rows": [], "counts": {}, "none": {} });
    assert_eq!(sessions(&reply, &ALL, Metric::Cost), None);
    let tokens = json!({ "uncached": 1, "cacheRead": 0, "cacheWrite": 0, "output": 0 });
    let session = |(id, title)| json!({ "machineId": "desk", "id": id, "app": "pi", "title": title, "tokens": tokens, "cost": 1 });
    let rows = [("b", "x"), ("a", "x"), ("c", "w")].map(session);
    reply["sessions"] = json!({ "rows": rows, "counts": { "desk": 3 }, "none": {} });
    let (rows, other) = sessions(&reply, &ALL, Metric::Cost).unwrap();
    assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["c", "a", "b"]);
    assert_eq!(other, None);
}

#[test]
fn a_bad_row_does_not_empty_the_usage_window() {
    let record = |bucket: Value, tokens: Value| {
        json!({ "machineId": "desk", "app": "codex", "model": "m", "bucket": bucket, "tokens": tokens,
            "cost": { "total": 2 } })
    };
    let tokens = json!({ "uncached": 5, "output": null });
    let reply = json!({
        "machines": [{ "name": "No ID" }, { "machineId": "desk", "name": "Desk" }],
        "buckets": { "unit": "day", "startsMs": [1000] },
        "records": [null, record(json!("x"), tokens.clone()), record(json!(9), tokens.clone()),
            record(json!(-1), tokens.clone()), record(json!(0), Value::Null), record(json!(0), tokens)],
        "sessions": { "rows": [{ "title": "No ID" }], "counts": { "desk": null }, "none": null },
    });
    let view = view(&reply, &["desk"], Metric::Tokens);
    assert_eq!((view.machines.len(), view.bars.len()), (1, 1));
    assert_eq!(view.bars[0].apps["codex"], Number::Int(5));
    assert_eq!(sessions(&reply, &["desk"], Metric::Tokens), None);
}

#[test]
fn an_endless_total_has_the_axis_of_0() {
    for value in [f64::INFINITY, f64::NAN] {
        assert_eq!(usage_axis(value, Metric::Tokens), usage_axis(0.0, Metric::Tokens));
    }
}
