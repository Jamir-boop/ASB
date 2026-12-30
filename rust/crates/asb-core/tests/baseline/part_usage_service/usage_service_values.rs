//! The ledger and the pure parts of the report against `fixtures/usage-service.json`.

use std::sync::{Arc, LazyLock};

use asb_core::js;
use asb_core::usage::Tokens;
use asb_core::usage::ledger::{
    ExportDocument, Ledger, RecordKey, Records, decode_ledger, encode_ledger, merge_record, merge_records,
    rekey_records, valid_record,
};
use asb_core::usage::report::{first_tier_hour, session_id_of};
use asb_core::usage::scan::FileApp;
use serde_json::{Value, json};

const NOW: f64 = 1_792_499_400_000.0;

static VALUES: LazyLock<Value> =
    LazyLock::new(|| js::parse(include_str!("../../fixtures/usage-service.json")).unwrap());

/// Runs `check` for each row of a table, and fails with every row whose result differs from the last value of the row.
fn each(table: &str, check: impl Fn(&[Value]) -> Value) {
    let rows = VALUES[table].as_array().unwrap();
    assert!(!rows.is_empty(), "{table}");
    let mut failures = Vec::new();
    for row in rows {
        let (wanted, input) = row.as_array().unwrap().split_last().unwrap();
        // A JSON text in the expected result can have the escape of a lone surrogate, which is U+FFFD in Rust.
        let (got, wanted) = (js::stringify(&check(input)), js::stringify(wanted).replace(r"\\ud83d", "\u{fffd}"));
        if got != wanted {
            let mut input = js::stringify(&json!(input));
            input.truncate(input.floor_char_boundary(3000));
            failures.push(format!("{input}\n  got    {got}\n  wanted {wanted}"));
        }
    }
    let shown = failures[..failures.len().min(10)].join("\n");
    assert!(failures.is_empty(), "{table}: {} of {} differ\n{shown}", failures.len(), rows.len());
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap()
}

fn record(tuple: &Value) -> (RecordKey, Tokens) {
    let tokens = Tokens::from_array([3, 4, 5, 6].map(|at| number(&tuple[at])));
    (RecordKey::new(number(&tuple[0]), text(&tuple[1]).into(), text(&tuple[2]).into()), tokens)
}

fn list(tuples: &Value) -> Vec<(RecordKey, Tokens)> {
    tuples.as_array().unwrap().iter().map(record).collect()
}

fn tuples(records: &Records) -> Value {
    let tuple = |(key, tokens): (&RecordKey, &Tokens)| {
        let counts = tokens.to_array().map(js::number);
        let mut tuple = vec![js::number(key.hour_ms()), json!(*key.app), json!(*key.model)];
        tuple.extend(counts);
        Value::from(tuple)
    };
    records.iter().map(tuple).collect()
}

fn ledger(value: &Value) -> Ledger {
    decode_ledger(&js::parse(text(value)).unwrap()).unwrap().unwrap()
}

#[test]
fn the_re_key_and_the_merge_of_records() {
    each("rekey", |row| {
        let mut old = Records::new();
        for (key, tokens) in list(&row[0]) {
            merge_record(&mut old, &key, &tokens);
        }
        let mut records = Arc::new(old);
        let fresh = list(&row[1]);
        let fresh = || fresh.iter().map(|(key, tokens)| (key, tokens));
        let changed = rekey_records(&mut records, fresh());
        assert_eq!((json!(changed), tuples(&records)), (row[2].clone(), row[3].clone()), "{row:?}");
        assert_eq!(json!(merge_records(Arc::make_mut(&mut records), fresh())), row[4]);
        tuples(&records)
    });
}

#[test]
fn ledger_files() {
    each("ledgers", |row| {
        let value = js::parse(text(&row[0])).ok();
        value
            .and_then(|value| decode_ledger(&value).unwrap())
            .map_or(Value::Null, |ledger| encode_ledger(&ledger).into())
    });
}

#[test]
fn export_files() {
    each("exports", |row| {
        let document = ExportDocument::read(&js::parse(text(&row[0])).unwrap(), number(&row[1]));
        document.map_or(Value::Null, |document| ExportDocument { exported_at_ms: 1.0, ..document }.to_text().into())
    });
}

#[test]
fn records_at_the_limits() {
    each("valid", |row| {
        let (key, tokens) = record(&row[0]);
        valid_record(&key, &tokens, number(&row[1])).into()
    });
}

#[test]
fn the_start_of_the_tier_tags() {
    each("tiers", |row| js::number(first_tier_hour(&ledger(&row[0]).records, NOW)));
}

#[test]
fn session_ids() {
    each("sessionIds", |row| {
        let app = FileApp::ALL.into_iter().find(|app| app.name() == row[1]).unwrap();
        session_id_of(text(&row[0]), app).into()
    });
}

/// Not in the table: ASB 1.26 keeps such an ID as a list or a number, and the port saves its text.
#[test]
fn a_machine_id_that_is_a_list_or_a_number_has_the_text_of_java_script() {
    let load = |ids: &str| {
        let machine = |id: &str| format!(r#"{{"machineId":{id},"name":"one","exportedAtMs":0,"records":[]}}"#);
        let machines: Vec<_> = ids.split(' ').map(machine).collect();
        let own = r#"{"machineId":"","name":"","records":[]}"#;
        let text = format!(r#"{{"version":1,"self":{own},"machines":[{}]}}"#, machines.join(","));
        decode_ledger(&js::parse(&text).unwrap())
            .map(|ledger| ledger.map(|ledger| ledger.machines.into_keys().collect::<Vec<_>>()))
    };
    let valid = |ids: &str| load(ids).unwrap().unwrap();
    assert_eq!(valid(r#""1234567890123456" 1234567890123456 [["1234567890123456"]]"#), ["1234567890123456"]);
    assert_eq!(valid("1e15 9007199254740993"), ["1000000000000000", "9007199254740992"]);
    for id in ["9999999999999999", r#"["1234567890123456",null]"#, "{}", r#"{"valueOf":1}"#, "true", "null"] {
        assert_eq!(load(id).unwrap(), None, "{id}");
    }
    assert!(load(r#"{"toString":1}"#).is_err());
}
