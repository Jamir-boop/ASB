//! The ledger and the pure parts of the report against `fixtures/usage-service.json`, which `fixtures/make-usage-service.mjs` made with Node.js and the
//! baseline modules.

use std::fs;
use std::sync::{Arc, LazyLock};

use asb_core::js;
use asb_core::usage::Tokens;
use asb_core::usage::buckets::HourRecord;
use asb_core::usage::ledger::{
    ExportDocument, ExportMachine, Ledger, RecordKey, Records, decode_ledger, encode_ledger, merge_record,
    merge_records, rekey_records, valid_record,
};
use asb_core::usage::report::{
    Machine, Member, adopt_self, can_keep_member, first_tier_hour, import_machines, imported_only, keep_member,
    member_records, session_id_of,
};
use asb_core::usage::scan::FileApp;
use serde_json::{Value, json};

const NOW: f64 = 1_792_499_400_000.0;
const SELF: &str = "aaaaaaaaaaaaaaaa";

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/usage-service.json");
    let file = std::env::var("ASB_USAGE_SERVICE_VALUES").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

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

fn desk() -> Machine {
    Machine { machine_id: SELF.into(), name: "desk".into() }
}

/// The ledger as the service has it after its load.
fn loaded(value: &Value) -> Ledger {
    let mut ledger = ledger(value);
    adopt_self(&mut ledger, &desk());
    ledger
}

fn member(value: &Value) -> Member {
    let hour = |record: &Value| HourRecord {
        app: text(&record["app"]).into(),
        model: text(&record["model"]).into(),
        hour_ms: number(&record["hourMs"]),
        tokens: Tokens::from_array(
            ["uncached", "cacheRead", "cacheWrite", "output"].map(|name| number(&record["tokens"][name])),
        ),
    };
    let mut usage: Vec<_> = value["usage"].as_array().unwrap().iter().map(hour).collect();
    if let Some(fill) = value.get("fill").and_then(Value::as_u64) {
        let copies = usage[0].clone();
        usage.resize(usage.len() + fill as usize, copies);
    }
    Member {
        machine_id: text(&value["machineId"]).into(),
        name: text(&value["name"]).into(),
        is_online: value["state"] == "online",
        last_report_at_ms: number(&value["lastReportAtMs"]),
        usage: usage.into(),
        ..Member::default()
    }
}

fn members(value: &Value) -> Vec<Member> {
    value.as_array().unwrap().iter().map(member).collect()
}

/// The replies in the ledger, as the service does it. Returns whether anything changed.
fn keep(ledger: &mut Ledger, members: &[Member]) -> bool {
    let valid = members.iter().filter(|member| can_keep_member(member, SELF));
    valid.fold(false, |is_changed, member| keep_member(ledger, member, NOW) | is_changed)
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
fn the_current_id_and_name_of_this_machine() {
    each("adopt", |row| {
        let mut ledger = ledger(&row[0]);
        let before = ledger.clone();
        let machine = Machine { machine_id: text(&row[1]).into(), name: text(&row[2]).into() };
        assert_eq!(adopt_self(&mut ledger, &machine), ledger != before);
        encode_ledger(&ledger).into()
    });
}

#[test]
fn the_start_of_the_tier_tags() {
    each("tiers", |row| js::number(first_tier_hour(&ledger(&row[0]).records, NOW)));
}

#[test]
fn member_replies_in_the_ledger() {
    each("keep", |row| {
        let mut ledger = ledger(&row[0]);
        let is_changed = adopt_self(&mut ledger, &desk()) | keep(&mut ledger, &members(&row[1]));
        // The scan after the report adopts a member that now has the name of this machine. The service saves only a changed ledger.
        let is_changed = adopt_self(&mut ledger, &desk()) | is_changed;
        if is_changed { encode_ledger(&ledger).into() } else { row[0].clone() }
    });
}

#[test]
fn an_import_into_the_ledger() {
    each("imports", |row| {
        let mut ledger = loaded(&row[0]);
        import_machines(&mut ledger, ExportDocument::read(&row[1], NOW).unwrap(), SELF);
        adopt_self(&mut ledger, &desk());
        encode_ledger(&ledger).into()
    });
}

/// The members and the imported machines, as `UsageService::export_all` and the report list them.
#[test]
fn the_records_of_members_and_imported_machines() {
    each("others", |row| {
        let mut ledger = loaded(&row[0]);
        let members = members(&row[1]);
        keep(&mut ledger, &members);
        let imported = imported_only(&ledger, &members, SELF);
        let machine = |machine_id: &str, name: &str, records: &Records| {
            let valid = records.iter().filter(|(key, tokens)| valid_record(key, tokens, NOW));
            let records = valid.map(|(key, tokens)| (key.clone(), *tokens)).collect();
            ExportMachine { machine_id: machine_id.into(), name: name.into(), records }
        };
        let of_member =
            |member: &Member| machine(&member.machine_id, &member.name, &member_records(Some(&ledger), member));
        let mut machines: Vec<_> =
            members.iter().map(of_member).filter(|machine| !machine.records.is_empty()).collect();
        machines.extend(imported.iter().map(|copy| machine(&copy.machine_id, &copy.name, &copy.records)));
        let text = ExportDocument { exported_at_ms: NOW, machines }.to_text();
        assert_eq!(text, row[2].as_str().unwrap(), "{row:?}");
        let machine = |copy: &asb_core::usage::ledger::SavedMachine| json!({ "machineId": copy.machine_id, "name": copy.name, "self": false, "state": "offline", "lastReportAtMs": js::number(copy.exported_at_ms) });
        imported.iter().map(machine).collect()
    });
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
