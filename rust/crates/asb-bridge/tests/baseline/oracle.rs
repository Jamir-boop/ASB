//! Transport cases store JavaScript values as JSON text, with `null` for `undefined`.

use std::sync::LazyLock;

use asb_bridge::outbound::{Binding, binding_schema, exact_receipt_schema};
use asb_bridge::peer::{self, Frame, Sender};
use asb_bridge::zod::Schema;
use asb_bridge::{approval, delivery, platform, tools};
use asb_core::js::{self, Lossless, Units};
use asb_core::platform::Platform;
use serde_json::Value;

static VALUES: LazyLock<Value> =
    LazyLock::new(|| js::parse(include_str!("../fixtures/bridge-transport.json")).unwrap());

/// Fails with the rows whose result differs from the last `wanted` values.
fn each(table: &str, wanted: usize, check: impl Fn(&[Value]) -> Vec<Value>) {
    let rows = VALUES[table].as_array().unwrap();
    assert!(!rows.is_empty(), "{table}");
    let results = rows.iter().map(|row| {
        let (input, wanted) = row.as_array().unwrap().split_at(row.as_array().unwrap().len() - wanted);
        (input, check(input), wanted)
    });
    let failures: Vec<String> = results
        .filter(|(_, got, wanted)| got != wanted)
        .map(|(input, got, wanted)| {
            format!("{input:?}\n  got    {}\n  wanted {}", Value::from(got), Value::from(wanted.to_vec()))
        })
        .collect();
    let shown = failures[..failures.len().min(8)].join("\n");
    assert!(failures.is_empty(), "{table}: {} of {} differ\n{shown}", failures.len(), rows.len());
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// The JavaScript value of a JSON text; `None` is `undefined`.
fn value(text: &Value) -> Option<Lossless> {
    text.as_str().map(|text| js::parse_lossless(text).unwrap())
}

fn units(text: &Value) -> Option<Units> {
    value(text).map(|value| match value {
        Lossless::String(units) => units,
        value => panic!("{value:?}"),
    })
}

fn json_text(value: Option<Lossless>) -> Value {
    value.map(|value| js::stringify_lossless(&value)).into()
}

/// The JSON text for a reader, where a lone surrogate is U+FFFD.
fn read_text(value: Option<&Value>) -> Value {
    value.map(js::stringify).into()
}

fn lossy(text: &Value) -> Value {
    read_text(value(text).map(|value| value.to_value()).as_ref())
}

fn schema_table(table: &str, schema: &Schema) {
    each(table, 1, |row| vec![json_text(schema.fit(&value(&row[0]).unwrap()))]);
}

#[test]
fn oracle_frames() {
    each("frames", 1, |row| {
        let frame = Frame::parse(&value(&row[0]).unwrap()).unwrap();
        vec![json_text(frame.map(|frame| frame.value().clone()))]
    });
}

#[test]
fn oracle_bindings_and_receipts() {
    schema_table("bindings", &binding_schema());
    schema_table("receipts", &exact_receipt_schema());
    // A binding has its texts for a reader; the two sides compare the same form.
    for row in VALUES["bindings"].as_array().unwrap() {
        let binding = Binding::parse(&value(&row[0]).unwrap());
        assert_eq!(json_text(binding.map(|binding| binding.to_json())), lossy(&row[1]));
    }
}

#[test]
fn oracle_names_and_addresses() {
    // The folders come from Linux, where `\` separates nothing.
    #[cfg(unix)]
    each("names", 1, |row| vec![peer::bridge_name_base(str(&row[0]), row[1].as_str(), str(&row[2])).into()]);
    each("addresses", 1, |row| vec![peer::peer_address(str(&row[0])).into()]);
    each("paths", 2, |row| match peer::socket_path(str(&row[0])) {
        Ok(path) => vec![js::stringify(&path.into()).into(), Value::Null],
        Err(error) => vec![Value::Null, error.to_string().into()],
    });
    each("keyNames", 1, |row| vec![platform::key_name(7, str(&row[0])).into()]);
    each("pipes", 3, |row| {
        let path = str(&row[0]);
        let peer = platform::check_peer_socket(path, Platform::Windows).err().map(|error| error.to_string());
        match platform::outbox_path(path, Platform::Windows) {
            Ok(path) => vec![js::stringify(&path.into()).into(), Value::Null, peer.into()],
            Err(error) => vec![Value::Null, error.to_string().into(), peer.into()],
        }
    });
}

#[test]
fn oracle_user_frames_and_envelopes() {
    each("users", 1, |row| {
        let sender = Sender {
            address: str(&row[1]),
            name: str(&row[2]),
            session_id: str(&row[3]),
            mode: str(&row[6]),
            token: row[7].as_str(),
        };
        let previous: Vec<String> = row[8].as_array().unwrap().iter().map(|token| str(token).to_owned()).collect();
        let frame = peer::user_frame(str(&row[0]), &sender, str(&row[4]), &units(&row[5]).unwrap(), &previous);
        vec![json_text(Some(frame))]
    });
    each("envelopes", 2, |row| {
        let text = units(&row[0]).unwrap().to_string_lossy();
        vec![peer::sender_mode(&text).into(), peer::hop_chain(&text).into()]
    });
}

#[test]
fn oracle_headers() {
    each("headers", 1, |row| {
        vec![delivery::peer_header(str(&row[0]), units(&row[1]).as_ref(), row[2].as_str()).into()]
    });
    each("headerInputs", 1, |row| vec![delivery::header_input_id(&units(&row[0]).unwrap().to_string_lossy()).into()]);
}

#[test]
fn oracle_tools_and_texts() {
    each("briefs", 1, |row| vec![json_text(value(&row[0]).map(tools::brief))]);
    each("shown", 1, |row| {
        let (text, max) = (units(&row[0]).unwrap(), row[1].as_u64().unwrap() as usize);
        vec![json_text(Some(approval::shown(&text, max).into()))]
    });
    each("lowerCase", 1, |row| vec![json_text(units(&row[0]).map(|text| text.to_lower_case().into()))]);
    each("labels", 1, |row| vec![tools::agent_label(row[0].as_str()).into()]);
}
