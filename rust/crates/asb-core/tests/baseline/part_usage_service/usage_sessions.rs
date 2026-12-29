//! `test/usage-sessions.test.mjs`, the test of `sessionIdOf`.

use asb_core::path::join;
use asb_core::usage::report::session_id_of;
use asb_core::usage::scan::FileApp::{self, Claude, Codex, Grok, Pi};

#[test]
fn session_id_of_reads_the_session_id_of_each_transcript_path() {
    let uuid = |number: u32| format!("00000000-0000-4000-8000-{number:012}");
    let id =
        |parts: &[&str], app: FileApp| session_id_of(&join(&[&["/asb-session-ids"], parts].concat()), app).to_owned();
    let rollout = |number: u32| format!("rollout-2026-10-20T10-00-00-{}.jsonl", uuid(number));
    assert_eq!(id(&["sessions", "2026", "10", &rollout(1)], Codex), uuid(1));
    assert_eq!(id(&["archived_sessions", &format!("{}.zst", rollout(2))], Codex), uuid(2));
    assert_eq!(id(&["sessions", "rollout-old.jsonl"], Codex), "");
    assert_eq!(id(&["projects", "p", &format!("{}.jsonl", uuid(3))], Claude), uuid(3));
    assert_eq!(id(&["projects", "p", &uuid(3), "subagents", "agent-a1.jsonl"], Claude), uuid(3));
    assert_eq!(id(&[".grok", "sessions", "g-7", "updates.jsonl"], Grok), "g-7");
    let pi = format!("2026-10-20T10-00-00-000Z_{}.jsonl", uuid(4));
    assert_eq!(id(&[".pi", "agent", "sessions", "w", &pi], Pi), uuid(4));
    assert_eq!(id(&[".pi", "agent", "sessions", "w", "plain.jsonl"], Pi), "plain");
}
