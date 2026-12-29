//! `test/session-messages.test.mjs`: the Claude reader. The message pairs of the board are in 2A.

use asb_core::claude::desktop::DEFAULT_MAX_JSONL_BYTES;
use asb_core::thread::Thread;
use serde_json::{Value, json};

use super::fixture::*;

fn uuid(number: u32) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

fn local(number: u32) -> String {
    format!("local_{}", uuid(number))
}

fn tag(attributes: &str) -> String {
    format!("<cross-session-message {attributes}>SECRET-BODY</cross-session-message>")
}

fn meta(offset: i64, content: &str) -> Value {
    event("user", offset, json!({ "isMeta": true, "message": { "role": "user", "content": content } }))
}

fn meta_tag(offset: i64, attributes: &str) -> Value {
    meta(offset, &format!("A message from another session arrived.\n{}", tag(attributes)))
}

fn from_session(offset: i64, id: &str) -> Value {
    meta_tag(offset, &format!("from-session=\"{id}\""))
}

fn queued(offset: i64, prompt: Value) -> Value {
    event("attachment", offset, json!({ "attachment": { "type": "queued_command", "prompt": prompt } }))
}

fn messages(thread: &Thread) -> Vec<(&str, f64)> {
    thread.incoming_messages.iter().map(|message| (message.from.as_str(), message.at_ms)).collect()
}

#[test]
fn claude_reads_both_delivery_forms_of_a_session_message_and_keeps_only_the_sender_and_the_time() {
    let other = tag(&format!("from-session=\"{}\"", local(5)));
    let socket = "uds:/run/user/1000/cc-socks";
    let notice =
        format!("<task-notification>\n<task-id>t1</task-id>\n<summary>{other}</summary>\n</task-notification>");
    let by_id = |from_mode: &str| {
        format!("{from_mode} from-session=\"{}\" from=\"{socket}/2.sock\" hop-chain=\"a,b\"", uuid(3))
    };
    let named = format!(
        "from=\"{socket}/1.sock\" from-session=\"{}\" from-name=\"SECRET-NAME\" from-mode=\"prompting\"",
        local(2)
    );
    let records = json!([
        meta_tag(-60_000, &named),
        queued(-50_000, tag(&by_id("from-mode=\"prompting\"")).into()),
        meta_tag(-40_000, "from=\"bridge:session_Abc123\" from-name=\"remote\""),
        queued(-35_000, tag(&format!("from=\"{}\"", local(4))).into()),
        meta_tag(-30_000, "from=\"bridge:cse_X9\" from-session=\"not-an-id\""),
        // None of these is a delivery record of a message.
        meta(-29_000, &notice),
        meta(-28_000, &format!("{}\n{other}", "x".repeat(250))),
        meta(-27_000, &format!("Quoted: <quote>{other}</quote>")),
        event("user", -26_000, json!({ "message": { "role": "user", "content": other } })),
        queued(-25_000, json!([{ "type": "text", "text": other }])),
        meta_tag(-24_000, &format!("from=\"{socket}/3.sock\" from-name=\"peer\"")),
        meta_tag(-23_000, "from=\"local_123\" from-session=\"session_abc\""),
        meta_tag(-22_000, "from=\"bridge:session_bad-token\""),
        queued(-21_000, format!("Note {other}").into()),
    ]);
    let fixture = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES);
    let session = json!({ "cliSessionId": "cli_root", "priorCliSessionIds": [uuid(7), 42, "", "bad id!"] });
    fixture.session("root", session);
    let thread = fixture.load();
    let wanted = [
        (local(2), ms(-60_000)),
        (uuid(3), ms(-50_000)),
        ("bridge:session_Abc123".to_owned(), ms(-40_000)),
        (local(4), ms(-35_000)),
        ("bridge:cse_X9".to_owned(), ms(-30_000)),
    ];
    assert_eq!(messages(&thread), wanted.each_ref().map(|(from, at_ms)| (from.as_str(), *at_ms)));
    assert_eq!(thread.prior_cli_session_ids, [uuid(7)]);
    let text = format!("{thread:?}");
    for secret in ["SECRET-BODY", "SECRET-NAME", "uds:", "cc-socks"] {
        assert!(!text.contains(secret), "{secret}");
    }
}

#[test]
fn claude_keeps_the_last_20_incoming_messages_in_file_order() {
    let records = (0..25).map(|index| from_session(-100_000 + i64::from(index) * 1000, &local(100 + index))).collect();
    let thread = Fixture::with_transcript(&records, DEFAULT_MAX_JSONL_BYTES).load();
    let messages = messages(&thread);
    assert_eq!(messages.len(), 20);
    assert_eq!(messages[0], (local(105).as_str(), ms(-95_000)));
    assert_eq!(messages[19], (local(124).as_str(), ms(-76_000)));
}

#[test]
fn appended_claude_messages_match_a_full_read_and_a_large_file_keeps_messages_before_the_tail() {
    let mut records = vec![prompt(-100_000)];
    let [incremental, full] = [(); 2].map(|()| Fixture::with_transcript(&json!(records), DEFAULT_MAX_JSONL_BYTES));
    incremental.load();
    let steps = [
        from_session(-90_000, &local(2)),
        json!([end(-89_000), queued(-88_000, tag(&format!("from-session=\"{}\"", uuid(3))).into())]),
        // An older timestamp than the last lifecycle event still counts in file order.
        json!([meta_tag(-95_000, "from=\"bridge:session_Abc\""), prompt(-80_000)]),
        (0..22).map(|index| from_session(-70_000 + i64::from(index), &local(200 + index))).collect(),
    ];
    for (index, appended) in steps.iter().enumerate() {
        records.push(appended.clone());
        incremental.append_records(ROOT, appended);
        incremental.invalidate(ROOT, false);
        full.replace(ROOT, jsonl(&json!(records)));
        let actual = incremental.load();
        assert_eq!(actual, full.load(), "step {index}");
        assert!(!actual.incoming_messages.is_empty(), "step {index}");
    }

    let filler: Value = (0..40).map(|index| padding(-50_000 + index, 256)).collect();
    let records = json!([prompt(-100_000), from_session(-90_000, &local(2)), filler]);
    let large = Fixture::with_transcript(&records, 1024).load();
    assert_eq!(messages(&large), [(local(2).as_str(), ms(-90_000))]);
}
