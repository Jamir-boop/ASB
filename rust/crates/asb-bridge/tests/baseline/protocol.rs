//! The tests of `bridge/test/protocol.test.ts` and `desktop.test.ts` that need no Bridge.

use asb_bridge::codex_ipc::inputs::{Input, Inputs, LatestInput, desktop_inputs};
use asb_bridge::peer::{Frame, FrameKind, MAX_LINE_LENGTH, serialize_frame};
use asb_core::js::{Lossless, Units};
use serde_json::{Value, json};

/// The limits that are too long for the comparison file. The schemas count code points, and the line counts UTF-16 units.
#[test]
fn size_validation_counts_code_points_in_a_text_and_utf16_units_in_a_line() {
    let kind = |content: String| {
        let frame = json!({ "msgV": 1, "type": "user", "msg_id": "7568b073-35bf-47a4-95d8-15ad095c4b31", "from": "",
            "message": { "role": "user", "content": content } });
        Frame::parse(&frame.into()).unwrap().map(|frame| frame.kind)
    };
    assert_eq!(kind("x".repeat(MAX_LINE_LENGTH)), Some(FrameKind::User));
    assert_eq!(kind("😀".repeat(MAX_LINE_LENGTH)), Some(FrameKind::User));
    assert_eq!(kind("x".repeat(MAX_LINE_LENGTH + 1)), None);
    let line = |text: String| {
        serialize_frame(&Units::from(&*text).into()).map(|line| line.len()).map_err(|error| error.to_string())
    };
    assert_eq!(line("x".repeat(MAX_LINE_LENGTH - 2)), Ok(MAX_LINE_LENGTH));
    let wanted = "Message too large: serialized length 1048578 exceeds 1048576 characters; nothing sent";
    assert_eq!(line("😀".repeat(MAX_LINE_LENGTH / 2)), Err(wanted.into()));
}

fn item(kind: &str, id: &str, client: &str) -> Value {
    json!({ "type": kind, "id": id, "clientId": client })
}

fn read(turns: Value, history: Value) -> Inputs {
    desktop_inputs(Some(&turns.into()), Some(&history.into()))
}

fn input(id: &str, client: &str) -> Input {
    Input { id: id.into(), client_id: Some(client.into()) }
}

/// The cases of `desktopInputs` in `desktop.test.ts`, with made-up IDs.
#[test]
fn canonical_history_follows_island_order_and_an_overlap_is_not_known() {
    let turn = |id: &str, items: Value| json!({ "turnId": id, "items": items });
    let island = |entries: Value| json!({ "entries": entries, "olderBoundary": { "status": "exhausted" }, "newerBoundary": { "status": "exhausted" } });
    let history = json!({ "kind": "canonical", "history": {
        "entitiesByKey": { "second": turn("t2", json!([item("userMessage", "b", "2")])), "first": turn("t1", json!([item("userMessage", "a", "1")])) },
        "islands": [island(json!([{ "value": "first" }, { "value": "second" }]))] } });
    let found = read(json!([]), history.clone());
    assert_eq!(found.latest, LatestInput::Input(input("b", "2")));
    assert_eq!(found.consumed, [input("a", "1"), input("b", "2")]);
    let tail = json!([turn("t3", json!([item("userMessage", "c", "3")]))]);
    assert_eq!(read(tail, history.clone()).latest, LatestInput::Input(input("c", "3")));
    assert_eq!(read(json!([turn("t2", json!([]))]), history.clone()), Inputs::default());
    let mut incomplete = history.clone();
    incomplete["history"]["islands"][0]["newerBoundary"]["status"] = "loading".into();
    assert_eq!(read(json!([]), incomplete).latest, LatestInput::Unknown);
    let mut empty = history;
    empty["history"]["islands"] = json!([]);
    assert_eq!(read(json!([]), empty).latest, LatestInput::Unknown);
    assert_eq!(read(json!([]), json!({ "kind": "legacy" })).latest, LatestInput::None);
    assert_eq!(desktop_inputs(None, Some(&json!({ "kind": "legacy" }).into())), Inputs::default());
    assert_eq!(desktop_inputs(Some(&Lossless::Null), None), Inputs::default());
}
