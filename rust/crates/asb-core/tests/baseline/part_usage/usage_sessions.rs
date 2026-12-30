//! `test/usage-sessions.test.mjs`: the session sums, their prices, and the member sessions of contract 4, without the parts of the service.

use asb_core::js;
use asb_core::usage::buckets::*;
use asb_core::usage::pricing::{RateTable, parse_rate_table, price_tokens};
use asb_core::usage::{Part, Tokens};
use serde_json::{Value, json};

use super::tokens;

fn only(uncached: usize) -> Tokens {
    tokens(uncached as i64, 0, 0, 0)
}

fn session(app: &str, id: &str, title: &str, models: &[(&str, Tokens)]) -> SessionUsage {
    SessionUsage {
        app: app.into(),
        id: id.into(),
        title: title.into(),
        models: models.iter().map(|(model, tokens)| ((*model).into(), *tokens)).collect(),
    }
}

#[test]
fn session_sums_uses_the_dedupe_of_the_records_and_the_period_bounds_and_the_sessions_plus_none_give_the_total() {
    let part = |app: &str, model: &str, at_ms: i64, output: i64, key: Option<&str>, session: &str| Part {
        app: app.into(),
        model: model.into(),
        at_ms: at_ms as f64,
        tokens: tokens(1, 2, 3, output),
        key: key.map(Into::into),
        session: Some(session.into()),
    };
    let parts = [
        part("claude", "m", 10, 4, Some("k"), "a"),
        // A resumed copy of key k: the first part wins.
        part("claude", "m", 10, 9, Some("k"), "b"),
        part("claude", "m", 20, 5, None, "b"),
        part("codex", "x", 20, 6, None, ""),
        // On the end bound: outside.
        part("claude", "m", 30, 7, None, "a"),
        // Before the start bound: outside.
        part("claude", "m", 9, 8, None, "a"),
    ];
    let (sessions, none) = session_sums(&parts, 10.0, 30.0);
    assert_eq!(
        sessions,
        [
            session("claude", "a", "", &[("m", tokens(1, 2, 3, 4))]),
            session("claude", "b", "", &[("m", tokens(1, 2, 3, 5))])
        ]
    );
    assert_eq!(none, tokens(1, 2, 3, 6));
}

#[test]
fn price_sessions_prices_each_model_with_the_function_of_the_records() {
    let rates = parse_rate_table(&json!({ "m": { "input_cost_per_token": 1, "output_cost_per_token": 2 } }));
    let known = ("m", tokens(1, 2, 3, 4));
    let cost = price_tokens(&rates, "m", known.1).unwrap().total;
    let priced = price_sessions(
        vec![session("claude", "a", "t", &[known, ("x", tokens(1, 2, 3, 1))]), session("claude", "b", "t", &[known])],
        &rates,
    );
    let wanted = |id: &str, tokens: Tokens, unpriced: bool| PricedSession {
        app: "claude".into(),
        id: id.into(),
        title: "t".into(),
        tokens,
        cost,
        unpriced,
    };
    // A model with no price gives `unpriced` and only the priced part.
    assert_eq!(priced, [wanted("a", tokens(2, 4, 6, 5), true), wanted("b", known.1, false)]);
}

#[test]
fn the_top_sessions_are_the_50_with_the_most_cost_and_the_50_with_the_most_tokens() {
    let priced = |id: String, title: String, tokens: Tokens, cost: f64| PricedSession {
        app: "codex".into(),
        id: id.into(),
        title,
        tokens,
        cost,
        unpriced: false,
    };
    let ids = |list: &[PricedSession], count: usize| {
        top_sessions(list, count).iter().map(|session| session.id.to_string()).collect::<Vec<_>>()
    };
    let name = |n: usize| format!("s{n:03}");
    // With no prices every cost is 0, so the cost order is the token order: one list of 50.
    let sessions: Vec<_> = (0..120)
        .map(|n| session("codex", &name(n), &format!("task {n}"), &[("free-test", only(10_000 - n))]))
        .collect();
    let unpriced = price_sessions(sessions, &RateTable::default());
    assert!(unpriced.iter().all(|session| session.unpriced && session.cost == 0.0));
    assert_eq!(ids(&unpriced, 50), (0..50).map(name).collect::<Vec<_>>());
    // With a cost order that differs from the token order, the union has 50 + 50 rows.
    let list: Vec<_> = (0..120).map(|n| priced(name(n), format!("task {n}"), only(10_000 - n), n as f64)).collect();
    let wanted: Vec<_> = (70..120).rev().chain(0..50).map(name).collect();
    assert_eq!(ids(&list, 50), wanted);
    // Ties go to the title, then the ID.
    let tied = [("b", "x"), ("a", "x"), ("c", "w")].map(|(id, title)| priced(id.into(), title.into(), only(1), 0.0));
    assert_eq!(ids(&tied, 2), ["c", "a"]);
}

/// Numbers near the largest double give NaN sums. A sort of Rust must not panic then.
#[test]
fn the_top_sessions_of_huge_counts_do_not_panic() {
    let costs = [f64::NAN, f64::INFINITY, 0.0, 1.0, f64::NAN, -0.0, 2.0, f64::INFINITY];
    let list: Vec<_> = (0..200)
        .map(|n| PricedSession {
            app: "codex".into(),
            id: n.to_string().into(),
            title: String::new(),
            tokens: Tokens { output: costs[n * 3 % 8], ..Tokens::default() },
            cost: costs[n * 5 % 8],
            unpriced: false,
        })
        .collect();
    assert!(top_sessions(&list, 20).len() >= 20);
}

#[test]
fn the_member_reply_keeps_the_2000_sessions_with_the_most_tokens_and_ties_go_to_the_title_then_the_id() {
    let list: Vec<_> = (0..2100)
        .map(|n| {
            let title = if n < 10 { "same".to_owned() } else { format!("t{n}") };
            session("codex", &format!("s{n:04}"), &title, &[("m", only(if n < 10 { 5 } else { n }))])
        })
        .collect();
    let first: Vec<_> = list[..3].iter().rev().cloned().collect();
    let kept = member_sessions(list);
    assert_eq!(kept.len(), MAX_MEMBER_SESSIONS);
    assert_eq!(&*kept[0].id, "s2099");
    // The 100 with the fewest tokens go: the 10 ties (5 tokens) and n = 10 to 99.
    assert_eq!([&*kept[1998].id, &*kept[1999].id], ["s0101", "s0100"]);
    let ids: Vec<_> = member_sessions(first).iter().map(|session| session.id.to_string()).collect();
    assert_eq!(ids, ["s0000", "s0001", "s0002"]);
}

#[test]
fn member_sessions_have_valid_entries_only() {
    let model = json!({ "model": "claude-test-5", "tokens": { "uncached": 1, "cacheRead": 2, "cacheWrite": 3, "output": 4 }, "extra": "dropped" });
    let good = json!({ "id": "docs", "app": "claude", "title": "docs", "models": [model], "cost": 1.5, "unpriced": true, "extra": "dropped" });
    let long = |length: usize| Value::from("x".repeat(length));
    let with = |name: &str, value: Value| {
        let mut item = good.clone();
        item[name] = value;
        item
    };
    let with_model = |name: &str, value: Value| {
        let mut item = good.clone();
        item["models"][0][name] = value;
        item
    };
    let with_output = |value: Value| {
        let mut item = good.clone();
        item["models"][0]["tokens"]["output"] = value;
        item
    };
    let mut no_models = good.clone();
    no_models.as_object_mut().unwrap().remove("models");
    let entries = [
        good.clone(),
        with("id", "".into()),
        with("id", 7.into()),
        with("title", long(301)),
        with("title", long(300)),
        with("app", Value::Null),
        with("app", long(301)),
        with("models", json!([])),
        no_models,
        with("models", vec![model.clone(); 17].into()),
        with("models", vec![model.clone(); 16].into()),
        with_model("model", "".into()),
        with_model("model", long(301)),
        with_model("model", 5.into()),
        with_model("model", long(300)),
        with_output((-1).into()),
        with_output(js::number(f64::INFINITY)),
        with_output("4".into()),
        with_output(js::number(f64::NAN)),
        with_model("tokens", Value::Null),
        Value::Null,
        "docs".into(),
    ];
    let clean = |title: &str, model: &str, count: usize| {
        session("claude", "docs", title, &vec![(model, tokens(1, 2, 3, 4)); count])
    };
    let long = "x".repeat(300);
    assert_eq!(
        valid_sessions(&entries.to_vec().into()),
        [
            clean("docs", "claude-test-5", 1),
            clean(&long, "claude-test-5", 1),
            clean("docs", "claude-test-5", 16),
            clean("docs", &long, 1),
        ]
    );
    assert_eq!(valid_sessions(&vec![good; MAX_MEMBER_SESSIONS + 500].into()).len(), MAX_MEMBER_SESSIONS);
    assert_eq!(valid_sessions(&"x".into()), []);
}
