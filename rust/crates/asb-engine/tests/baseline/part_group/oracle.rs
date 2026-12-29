//! The session list for the members, its check, the merge, and the activity reply against `fixtures/machine-group.json`, which
//! `fixtures/make-machine-group.mjs` made with the baseline.

use std::fmt::Write as _;

use asb_core::js::Units;
use asb_core::machine_group::{Own, object};
use sha2::{Digest as _, Sha256};

use super::*;

/// A file of the generator.
pub fn values(name: &str) -> Lossless {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    let folder = std::env::var("ASB_MACHINE_GROUP_DIR").unwrap_or_else(|_| default.into());
    js::parse_lossless(&fs::read_to_string(format!("{folder}/{name}")).unwrap()).unwrap()
}

pub fn list(value: &Lossless) -> &[Lossless] {
    let Lossless::Array(items) = value else { panic!("no list: {}", json_text(value)) };
    items
}

/// A text of the generator, which has no half emoji itself.
pub fn string(value: &Lossless) -> String {
    let Lossless::String(text) = value else { panic!("no text: {}", json_text(value)) };
    text.to_string_lossy()
}

pub fn field<'a>(value: &'a Lossless, name: &str) -> &'a Lossless {
    value.get(name).unwrap_or(&Lossless::Null)
}

pub fn number(value: &Lossless) -> f64 {
    let Lossless::Number(number) = value else { panic!("no number: {}", json_text(value)) };
    *number
}

pub fn is_true(value: &Lossless) -> bool {
    *value == Lossless::Bool(true)
}

/// The two texts from shortly before their first difference.
pub fn difference(got: &str, wanted: &str) -> Option<String> {
    let start = got.chars().zip(wanted.chars()).take_while(|(a, b)| a == b).count().saturating_sub(100);
    let part = |text: &str| text.chars().skip(start).take(500).collect::<String>();
    (got != wanted).then(|| format!("\n  got    {}\n  wanted {}", part(got), part(wanted)))
}

/// Compares each case of a table, and fails with the first different ones.
fn each(table: &str, check: impl Fn(&[Lossless]) -> Vec<(String, String)>) {
    let values = values("machine-group.json");
    let cases = list(field(&values, table));
    let failures: Vec<String> = cases
        .iter()
        .enumerate()
        .filter_map(|(index, case)| {
            let differs = |(got, wanted): (String, String)| difference(&got, &wanted);
            check(list(case)).into_iter().find_map(differs).map(|difference| format!("{index}: {difference}"))
        })
        .collect();
    let count = failures.len();
    assert!(failures.is_empty(), "{table}: {count} of {}\n{}", cases.len(), failures[..count.min(6)].join("\n"));
}

/// The board that the generator describes. A field with `@` stands for a Symbol.
pub fn board_of(value: &Lossless) -> Board {
    let row = |fields: &Lossless| {
        let Lossless::Object(fields) = fields else { panic!("no row") };
        let mut row = Row::default();
        for (name, value) in fields {
            match name.to_string_lossy().as_str() {
                "@question" => row.hidden.question_at_ms = number(value),
                "@action" => row.hidden.action_at_ms = number(value),
                "@nextStep" => row.hidden.next_step = Some(value.clone()),
                "@real" => row.hidden.real_question = true,
                "@requests" => {}
                name => row.set(name, value.to_value()),
            }
        }
        row
    };
    let message = |message: &Lossless| asb_engine::board::SessionMessage {
        from: string(field(message, "from")),
        to: string(field(message, "to")),
        at_ms: number(field(message, "atMs")),
    };
    let mut board = Board {
        generated_at_ms: NOW as f64,
        threads: list(field(value, "threads")).iter().map(row).collect(),
        refresh_interval_ms: 5000,
        messages: list(field(value, "messages")).iter().map(message).collect(),
        ..Board::default()
    };
    let keys = &mut board.hidden.message_keys;
    for pair in list(field(value, "keysByRow")) {
        let row_id = string(&list(pair)[0]);
        list(&list(pair)[1]).iter().for_each(|key| keys.keys_by_row.add(&row_id, &string(key)));
    }
    keys.ambiguous = list(field(value, "ambiguous")).iter().map(string).collect();
    keys.unresolved = list(field(value, "unresolved")).iter().map(message).collect();
    board
}

fn own_of(value: &Lossless) -> Own {
    Own { machine_id: string(field(value, "machineId")), name: string(field(value, "name")) }
}

#[test]
fn the_session_list_and_its_tag_are_the_ones_of_the_baseline() {
    each("exported", |case| {
        let export = LocalExport::of(&board_of(&case[0]), own_of(&case[1]), number(&case[2]));
        let flags = js::parse_lossless(&string(&case[3])).unwrap();
        let ExportBody { body, etag } = export.body(&flags, |_| String::new());
        vec![(body, string(&case[4])), (etag, string(&case[5]))]
    });
}

pub fn sha256(text: &str) -> String {
    let mut hash = String::new();
    for byte in Sha256::digest(text) {
        write!(hash, "{byte:02x}").unwrap();
    }
    hash
}

#[test]
fn a_long_session_list_is_cut_as_in_the_baseline() {
    each("big", |case| {
        let count = |index: usize| number(&case[index]) as usize;
        let (rows, size, working, incoming) = (count(0), count(1), count(2), count(3));
        let row = |index: usize| {
            let title = "t".repeat(if index.is_multiple_of(7) { size * 3 } else { size });
            json!({ "id": format!("codex:{index}"), "externalId": format!("00000000-0000-4000-8000-{index:012}"), "provider": "codex",
                "title": format!("{title}ü"), "updatedAtMs": NOW - ((index * 7919) % rows) as i64 * 1000,
                "state": if index == working { "working" } else { "idle" } })
        };
        let ids = (0..rows).map(|index| format!("codex:{index}"));
        let keys = ids.clone().step_by(3).map(|id| json!([id, [format!("key-{id}")]]));
        let unresolved = ids.take(incoming).enumerate();
        let unresolved =
            unresolved.map(|(index, id)| json!({ "from": "elsewhere", "to": id, "atMs": NOW - index as i64 }));
        let board = json!({ "threads": (0..rows).map(row).collect::<Value>(), "messages": [], "ambiguous": [],
            "keysByRow": keys.collect::<Value>(), "unresolved": unresolved.collect::<Value>() });
        let own = Own { machine_id: id("b"), name: string(&case[4]) };
        let export = LocalExport::of(&board_of(&board.into()), own, NOW as f64);
        let body = export.body(&json!({ "boardChat": true }).into(), |_| String::new());
        let got = json!([body.body.len(), sha256(&body.body), body.etag]);
        vec![(got.to_string(), json_text(&Lossless::Array(case[6..].to_vec())))]
    });
}

/// The JSON object of `validExport`.
fn sessions_json(sessions: &MemberSessions) -> Lossless {
    let on = |name, is_on: bool| is_on.then_some((name, Lossless::Bool(true)));
    let row = |row: &MemberRow| {
        let Lossless::Object(mut fields) = Value::Object(row.fields.clone()).into() else { panic!("no row") };
        let own = [
            ("canMessage", row.can_message.map(Lossless::Bool)),
            ("messageReason", row.message_reason.as_deref().map(|reason| Lossless::String(reason.into()))),
            ("chat", row.has_chat.then_some(Lossless::Bool(true))),
            ("phoneRequest", row.phone_request.clone()),
            ("phoneQuestion", row.phone_question.clone()),
        ];
        fields.extend(own.into_iter().filter_map(|(name, value)| Some((Units::from(name), value?))));
        Lossless::Object(fields)
    };
    let keys = sessions.keys.iter().map(|(id, keys)| (id.clone(), json!(keys)));
    let incoming = sessions.incoming.iter();
    let incoming =
        incoming.map(|message| json!({ "to": message.to, "from": message.from, "atMs": js::number(message.at_ms) }));
    object(
        [
            ("refreshIntervalMs", Lossless::Number(sessions.refresh_interval_ms.into())),
            ("rows", Lossless::Array(sessions.rows.iter().map(row).collect())),
            ("keys", Value::Object(keys.collect()).into()),
            ("incoming", incoming.collect::<Value>().into()),
        ]
        .into_iter()
        .chain(sessions.phone_answers.map(|flags| ("phoneAnswers", flags.to_json())))
        .chain(sessions.phone_messages.map(|flags| ("phoneMessages", flags.to_json())))
        .chain(on("phoneTools", sessions.phone_tools))
        .chain(on("phoneFiles", sessions.phone_files))
        .chain(on("boardChat", sessions.board_chat))
        .chain(on("chatOlder", sessions.chat_older)),
    )
}

/// The JSON text with U+FFFD for half an emoji outside of `rows`: the native keys never have one (D-37).
fn with_whole_keys(text: &str) -> String {
    let mut value = js::parse_lossless(text).unwrap();
    if let Lossless::Object(fields) = &mut value {
        for (name, value) in fields.iter_mut().filter(|(name, _)| **name != Units::from("rows")) {
            assert!(name.is_well_formed());
            *value = value.to_value().into();
        }
    }
    json_text(&value)
}

#[test]
fn a_session_list_of_a_member_is_checked_as_in_the_baseline() {
    each("valid", |case| {
        let sessions = MemberSessions::read(&js::parse_lossless(&string(&case[0])).unwrap(), &id("b"));
        let got = sessions.map_or(Lossless::Null, |sessions| sessions_json(&sessions));
        vec![(json_text(&got), with_whole_keys(&string(&case[1])))]
    });
}

/// The board JSON, the hidden part of the rows, the keys of the member rows, and the lookup.
fn merged(board: &Board) -> [String; 4] {
    let hidden = |row: &Row| {
        let hidden = &row.hidden;
        json!([
            js::number(hidden.question_at_ms),
            js::number(hidden.action_at_ms),
            hidden.offline_member,
            hidden.member_files,
            hidden.member_board_chat,
            hidden.member_phone_chat,
            hidden.member_phone_message,
            json_text(&Lossless::Array(hidden.member_requests.clone())),
        ])
    };
    let keys = board.hidden.member_message_keys.as_ref().unwrap();
    let lookup = board.row_key_lookup();
    [
        board.to_json(),
        js::stringify(&board.threads.iter().map(hidden).collect()),
        js::stringify(&keys.iter().map(|(row_id, keys)| json!([row_id, keys])).collect()),
        js::stringify(&lookup.iter().map(|(key, row_id)| json!([key, row_id])).collect()),
    ]
}

#[test]
fn the_rows_of_the_members_merge_as_in_the_baseline() {
    each("merge", |case| {
        let mut board = board_of(&case[0]);
        let peers = list(&case[1]);
        let texts: Vec<(String, String)> =
            peers.iter().map(|peer| (string(field(peer, "machineId")), string(field(peer, "name")))).collect();
        let sessions: Vec<Option<MemberSessions>> = peers
            .iter()
            .zip(&texts)
            .map(|(peer, (machine_id, _))| {
                let text = peer.get("sessions").filter(|sessions| **sessions != Lossless::Null)?;
                MemberSessions::read(&js::parse_lossless(&string(text)).unwrap(), machine_id)
            })
            .collect();
        let rows: Vec<PeerRows> = peers
            .iter()
            .zip(&texts)
            .zip(&sessions)
            .filter_map(|((peer, (machine_id, name)), sessions)| {
                Some(PeerRows {
                    machine_id,
                    name,
                    is_online: is_true(field(peer, "online")),
                    last_ok_at_ms: number(field(peer, "lastOkAtMs")),
                    sessions: sessions.as_ref()?,
                })
            })
            .collect();
        let mut results = Vec::new();
        for wanted in case[2..].iter().filter(|wanted| **wanted != Lossless::Null) {
            merge_peer_rows(&mut board, &rows, &id("a"), NOW as f64);
            results.extend(merged(&board).into_iter().zip(list(wanted).iter().map(string)));
        }
        results
    });
}

/// The JSON object of `validActivity`.
pub fn activity_json(reply: &ActivityReply) -> Value {
    let message = |record: &asb_core::activity::messages::ActivityRecord| {
        let mut message = json!({ "id": record.id, "from": record.from, "to": record.to, "atMs": js::number(record.at_ms),
            "status": record.status.name(), "reason": record.reason, "direction": record.direction.name() });
        let fields = message.as_object_mut().unwrap();
        fields.extend(record.body.hash.iter().map(|hash| ("hash".to_owned(), json!(hash))));
        fields.extend([("label".to_owned(), json!(record.label)), ("text".to_owned(), json!(record.body.text))]);
        message
    };
    let usage = |record: &asb_core::usage::buckets::HourRecord| json!({ "app": *record.app, "model": *record.model, "hourMs": js::number(record.hour_ms), "tokens": record.tokens.to_value() });
    let scan = reply.scan;
    let mut value = json!({
        "messages": reply.messages.iter().map(message).collect::<Value>(),
        "usage": reply.usage.iter().map(usage).collect::<Value>(),
        "scan": { "complete": scan.complete, "files": js::number(scan.files), "scannedFiles": js::number(scan.scanned_files) },
    });
    if let Some(sessions) = &reply.sessions {
        value["sessions"] = sessions.iter().map(|session| session.to_value()).collect();
    }
    value
}

#[test]
fn an_activity_reply_is_checked_as_in_the_baseline() {
    each("activity", |case| {
        let reply = ActivityReply::read(&js::parse_lossless(&string(&case[0])).unwrap());
        let got = reply.map_or(Value::Null, |reply| activity_json(&reply));
        // Text of a member is well formed here: half an emoji is U+FFFD.
        vec![(js::stringify(&got), js::stringify(&js::parse(&string(&case[1])).unwrap()))]
    });
    each("longActivity", |case| {
        let count = number(&case[0]) as i64;
        let message = |index: i64| json!({ "id": format!("m{index}"), "from": "a", "to": "b", "atMs": index, "status": "held", "reason": "", "direction": "in" });
        let tokens = json!({ "uncached": 1, "cacheRead": 1, "cacheWrite": 1, "output": 1 });
        let usage = |index: i64| json!({ "app": "claude", "model": "m", "hourMs": index, "tokens": tokens });
        let value = json!({ "messages": (0..count).map(message).collect::<Value>(), "usage": (0..count + 30_000).map(usage).collect::<Value>() });
        let reply = ActivityReply::read(&value.into()).unwrap();
        let (messages, usage) = (&reply.messages, &reply.usage);
        let got =
            json!([count, messages.len(), messages[0].id, usage.len(), js::number(usage[usage.len() - 1].hour_ms)]);
        vec![(got.to_string(), json_text(&Lossless::Array(case.to_vec())))]
    });
}
