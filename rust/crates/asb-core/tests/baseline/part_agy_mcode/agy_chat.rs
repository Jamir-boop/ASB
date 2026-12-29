//! `test/agy-chat.test.mjs`: the path rule of f) and the transcript path of the row of i). Reading the chat, and the row of the board and of a
//! member, are in later parts.

use asb_core::agy::records::{agy_chat_transcript_path, agy_record};
use asb_core::agy::rows::{AgyRowState, agy_thread};
use asb_core::path;
use serde_json::json;

use super::place::Place;
use crate::support::at;

const ID: &str = "11111111-2222-4333-8444-555555555555";
const OTHER_ID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

fn logs(home: &str, id: &str) -> String {
    path::join(&[home, ".gemini", "antigravity-cli", "brain", id, ".system_generated", "logs"])
}

#[test]
fn f_path_rule_gives_transcript_jsonl_for_a_transcript_full_path_and_refuses_other_ids_paths_outside_brain_and_relative_paths()
 {
    let home = if cfg!(windows) { "C:\\Users\\made-up" } else { "/home/made-up" };
    let logs = logs(home, ID);
    let (file, full) = (path::join(&[&logs, "transcript.jsonl"]), path::join(&[&logs, "transcript_full.jsonl"]));
    let rule = |file: &str, id| agy_chat_transcript_path(file, id, home);
    assert_eq!((rule(&file, Some(ID)), rule(&full, Some(ID))), (file.clone(), file.clone()));
    // Without an ID, the one in the path counts.
    assert_eq!(rule(&full, None), file);
    assert_eq!(rule(&file, Some(OTHER_ID)), "");
    let relative = file.strip_prefix(&format!("{home}{}", path::SEP)).unwrap();
    for refused in [&path::join(&[home, "transcript.jsonl"]), &path::join(&[&logs, "other.jsonl"]), relative, ""] {
        assert_eq!((rule(refused, Some(ID)), rule(refused, None)), (String::new(), String::new()), "{refused}");
    }
}

#[test]
fn i_a_local_agy_row_keeps_its_transcript_path_a_subagent_too_and_a_row_without_one_has_none() {
    let place = Place::new(&[]);
    let home = place.home();
    let thread = |id: &str, fields: serde_json::Value| {
        let mut record = json!({
            "conversationId": id, "workspace": at(&place.home, "proj"), "state": "done", "stateAtMs": 2000, "createdAtMs": 1000,
        });
        record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        let record = agy_record(&record, id, &home).unwrap();
        agy_thread(&record, &AgyRowState { now_ms: 2000.0, home: home.clone(), ..AgyRowState::default() })
    };
    for (id, mut fields) in [(ID, json!({})), (OTHER_ID, json!({ "parentConversationId": ID, "agentName": "Helper" }))]
    {
        let file = path::join(&[&logs(&home, id), "transcript.jsonl"]);
        fields["transcriptMtimePath"] = file.as_str().into();
        assert_eq!(thread(id, fields).agy_transcript_path, Some(file));
    }
    assert_eq!(thread(OTHER_ID, json!({})).agy_transcript_path, None);
}
