//! The functions with no input or output against `fixtures/bridge-transport.json`, which `fixtures/make-bridge-transport.mjs` made with Bun and the
//! baseline modules. The file has each JavaScript value as a JSON text, and `null` for `undefined`.

use std::sync::LazyLock;

use asb_bridge::codex_ipc::inputs::{Input, LatestInput, desktop_inputs};
use asb_bridge::outbound::{Binding, binding_schema, exact_receipt_schema};
use asb_bridge::peer::{self, Frame, Peer, Sender};
use asb_bridge::zod::{self, Field, Schema};
use asb_bridge::{approval, delivery, engine_client, guard, platform, tools, version};
use asb_core::js::{self, Lossless, Units};
use asb_core::platform::Platform;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::support::{temporary, text};

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bridge-transport.json");
    let file = std::env::var("ASB_BRIDGE_TRANSPORT").unwrap_or_else(|_| default.into());
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
});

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
fn oracle_registry_rows() {
    let rows = VALUES["rows"].as_array().unwrap();
    for row in rows {
        let peer = Peer::from_row(&value(&row[0]).unwrap());
        let Some(mut wanted) = value(&row[1]).map(|value| value.to_value()) else {
            assert_eq!(peer, None, "{row}");
            continue;
        };
        if wanted["pid"].as_f64().unwrap() > f64::from(i32::MAX) {
            assert_eq!(peer, None, "{row}");
            continue;
        }
        let peer = peer.unwrap_or_else(|| panic!("{row}"));
        let text = |units: &Units| Value::from(units.to_string_lossy());
        let mut got = json!({ "pid": peer.pid, "sessionId": peer.session_id, "messagingSocketPath": peer.messaging_socket_path,
            "name": text(&peer.name), "cwd": text(&peer.cwd), "status": text(&peer.status), "peerFeatures": peer.peer_features });
        let mut add = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                got[key] = value;
            }
        };
        add("procStart", peer.proc_start.map(Value::from));
        add("entrypoint", peer.entrypoint.map(Value::from));
        add("startedAt", peer.started_at.map(js::number));
        add("bridgeSessionId", peer.bridge_session_id.map(Value::from));
        add("opencodeSessionId", peer.opencode_session_id.map(Value::from));
        add("agyConversationId", peer.agy_conversation_id.map(Value::from));
        add("hostSessionId", peer.host_session_id.map(Value::from));
        assert_eq!(wanted.as_object_mut().unwrap().remove("peerProtocol"), Some(json!(1)));
        assert_eq!(got, wanted, "{row}");
    }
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
fn oracle_engine_values() {
    schema_table("runtimes", &engine_client::RUNTIME);
    schema_table("remotePeers", &engine_client::REMOTE_PEER);
    each("listItems", 1, |row| {
        let schema = if row[0] == true { &engine_client::REMOTE_ITEM } else { &engine_client::LOCAL_ITEM };
        vec![json_text(schema.fit(&value(&row[1]).unwrap()))]
    });
}

#[test]
fn oracle_zod_messages() {
    let text = || Field::Needed(zod::text());
    let check = Schema::Object(vec![("sessionId", Field::Needed(zod::uuid())), ("procStart", text())]);
    let refreshed = Schema::Object(vec![("refreshed", Field::Needed(zod::literal(true)))]);
    let key = Schema::Object(vec![
        ("peerToken", Field::Needed(zod::matching("^[a-f0-9]{32}$"))),
        ("procStart", Field::Optional(zod::text())),
        ("procStartFt", Field::Optional(zod::text())),
    ]);
    let (uuid, binding, receipt) = (zod::uuid(), binding_schema(), exact_receipt_schema());
    let frame = Schema::List(peer::frame_schema().into(), None, None);
    let Schema::List(frame, ..) = frame else { unreachable!() };
    let check = |row: &[Value]| {
        let schema = match str(&row[0]) {
            "check" => &check,
            "refreshed" => &refreshed,
            "key" => &key,
            "list" => &*tools::LIST_SESSIONS_INPUT,
            "send" => &*tools::SEND_MESSAGE_INPUT,
            "uuid" => &uuid,
            "frame" => &*frame,
            "binding" => &binding,
            "receipt" => &receipt,
            name => panic!("{name}"),
        };
        vec![schema.parse(Some(&value(&row[1]).unwrap())).err().map(|error| error.to_string()).into()]
    };
    each("messages", 1, check);
    each("lengths", 1, check);
    // `safeParse` throws only for the `length` of an object.
    for row in VALUES["lengths"].as_array().unwrap().iter().filter(|row| row[0] == "frame") {
        let frame = Frame::parse(&value(&row[1]).unwrap()).map_err(|error| error.to_string());
        let wanted = match &row[2] {
            Value::Null => Ok(true),
            text if text == "No default value" => Err(str(text).to_owned()),
            _ => Ok(false),
        };
        assert_eq!(frame.map(|frame| frame.is_some()), wanted, "{row}");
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
    let mut ranges: Vec<[u32; 2]> = Vec::new();
    for char in '\0'..=char::MAX {
        if delivery::named_peer(Some(&(&*format!("x{char}")).into())).is_some() {
            match ranges.last_mut().filter(|range| range[1] + 1 == u32::from(char)) {
                Some(range) => range[1] += 1,
                None => ranges.push([char.into(); 2]),
            }
        }
    }
    assert_eq!(json!(ranges), VALUES["nameRanges"]);
}

#[test]
fn oracle_desktop_inputs() {
    let input = |input: &Input| json!({ "id": input.id, "clientId": input.client_id });
    each("inputs", 2, |row| {
        let result = desktop_inputs(value(&row[0]).as_ref(), value(&row[1]).as_ref());
        let latest = match &result.latest {
            LatestInput::Unknown => None,
            LatestInput::None => Some(Value::Null),
            LatestInput::Input(latest) => Some(input(latest)),
        };
        vec![read_text(latest.as_ref()), read_text(Some(&result.consumed.iter().map(input).collect()))]
    });
}

#[test]
fn oracle_tools_and_texts() {
    each("briefs", 1, |row| vec![json_text(value(&row[0]).map(tools::brief))]);
    each("shown", 2, |row| {
        let (text, max) = (units(&row[0]).unwrap(), row[1].as_u64().unwrap() as usize);
        vec![json_text(Some(approval::shown(&text, max).into())), approval::whole(&text.into(), max).into()]
    });
    each("lowerCase", 1, |row| vec![json_text(units(&row[0]).map(|text| text.to_lower_case().into()))]);
    each("labels", 1, |row| vec![tools::agent_label(row[0].as_str()).into()]);
    each("descriptions", 1, |row| vec![json!(tools::plugin_tool_descriptions(str(&row[0])))]);
    // Each app compares only the version: the one of 1.x would keep its old files (D-105).
    assert_ne!(VALUES["version"], *version::VERSION);
}

#[test]
fn oracle_limits() {
    for steps in VALUES["budgets"].as_array().unwrap() {
        let mut budget = guard::BurstBudget::default();
        for (index, step) in steps.as_array().unwrap().iter().enumerate() {
            let (now, key) = (step[0].as_i64().unwrap(), str(&step[2]));
            let result = match str(&step[1]) {
                "reserve" => json!(budget.reserve(key, now).to_string()),
                "credit" => {
                    budget.credit(key, now);
                    Value::Null
                }
                _ => {
                    budget.debit(key, now);
                    Value::Null
                }
            };
            assert_eq!(result, step[3], "{index}: {step}");
        }
    }
    for run in VALUES["admissions"].as_array().unwrap() {
        let database = Connection::open_in_memory().unwrap();
        guard::create_peer_guard(&database).unwrap();
        for step in run[0].as_array().unwrap() {
            let text = |value| units(value).unwrap().to_string_lossy();
            let chain: Vec<String> = step[3].as_array().unwrap().iter().map(|token| str(token).to_owned()).collect();
            let now = step[0].as_i64().unwrap();
            let reason = guard::admit(&database, &text(&step[1]), &text(&step[2]), &chain, step[4].as_str(), now);
            assert_eq!(read_text(reason.unwrap().map(Value::from).as_ref()), step[5], "{step}");
        }
        const ROWS: &str = "SELECT sender,tokens,typeof(tokens) AS kind,updated_at,body,body_at,typeof(body_at) AS at FROM peer_guard ORDER BY rowid";
        let rows = asb_core::sqlite::read_rows(&database, ROWS, []).unwrap();
        let rows: Vec<Value> = rows.into_iter().map(|row| read_text(Some(&Value::Object(row.0)))).collect();
        // SQLite of Bun stores a lone surrogate as three bytes, which it reads as three U+FFFD.
        let wanted = run[1]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| lossy(row).as_str().unwrap().replace("\u{fffd}\u{fffd}\u{fffd}", "\u{fffd}"));
        let wanted: Vec<Value> = wanted.map(Value::from).collect();
        assert_eq!(rows, wanted);
    }
}

/// The results of two equal messages with 1 ms between them, as `twoMessages` of the generator.
fn two_messages(database: &Connection) -> Value {
    guard::create_peer_guard(database).unwrap();
    let results = [0, 1].map(|ms| match guard::admit(database, "p", "one", &[], None, 1_766_400_000_000 + ms) {
        Ok(reason) => json!([Value::from(reason).to_string(), null]),
        Err(error) => json!([null, error.to_string()]),
    });
    json!(results)
}

fn guard_rows(database: &Connection) -> rusqlite::Result<Value> {
    let rows = asb_core::sqlite::read_rows(database, str(&VALUES["guardRowsQuery"]), [])?;
    Ok(rows.into_iter().map(|row| js::stringify(&Value::Object(row.0))).collect())
}

#[test]
fn oracle_a_guard_row_with_odd_cells() {
    each("oddRows", 3, |row| {
        let database = Connection::open_in_memory().unwrap();
        database.execute(&format!("CREATE TABLE peer_guard ({})", str(&row[0])), []).unwrap();
        database.execute(str(&row[1]), []).unwrap();
        let Value::Array(mut results) = two_messages(&database) else { unreachable!() };
        results.push(guard_rows(&database).unwrap());
        results
    });
}

#[test]
fn oracle_a_damaged_guard_file() {
    let damaged = &VALUES["damaged"];
    let hex = str(&damaged["file"]);
    let mut good: Vec<u8> =
        (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect();
    good.resize(damaged["size"].as_u64().unwrap() as usize, 0);
    let root = temporary("asb-guard-");
    let file = root.path().join("guard.sqlite");
    for run in damaged["runs"].as_array().unwrap() {
        let mut bad = good.clone();
        bad[run[0].as_u64().unwrap() as usize] ^= 1 << run[1].as_u64().unwrap();
        std::fs::write(&file, bad).unwrap();
        let database = Connection::open(&file).unwrap();
        let results = two_messages(&database);
        let rows = match guard_rows(&database) {
            Ok(rows) => json!([js::stringify(&rows), null]),
            Err(error) => json!([null, error.to_string()]),
        };
        assert_eq!(json!([results, rows]), json!([run[2], run[3]]), "byte {}, bit {}", run[0], run[1]);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn oracle_the_length_of_a_server_path() {
    use asb_core::runtime_text::bun;
    each("listens", 1, |row| {
        let root = temporary("asb-");
        let root = text(root.path());
        let [size, name] = [0, 1].map(|index| row[index].as_u64().unwrap() as usize);
        let base = if size > 400 { format!("{root}{}", format!("/{}", "d".repeat(200)).repeat(4)) } else { root };
        let directory = format!("{base}/{}", "e".repeat(size - base.len() - 1));
        let path = format!("{directory}/{}", "n".repeat(name));
        if row[2] != "no folder" {
            std::fs::create_dir_all(&directory).unwrap();
        }
        if row[2] == "file" {
            std::fs::write(&path, "x").unwrap();
        }
        let error = bun::listen(&path).err().map(|error| bun::listen_message(&error, &path).replace(&path, "<path>"));
        if error.is_none() {
            bun::connect(&path).unwrap_err();
        }
        vec![error.into()]
    });
}
