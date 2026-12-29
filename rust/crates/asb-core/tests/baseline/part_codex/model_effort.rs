//! `test/model-effort.test.mjs`: the thread half of the Codex test. Part 2A has the row.

use asb_core::codex::rows::CodexReader;

use super::support::{THREADS_SCHEMA, codex_home, load, ms, options};

#[test]
fn a_codex_thread_takes_the_state_row_model_and_reasoning_effort() {
    let (folder, database) = codex_home(THREADS_SCHEMA);
    let sql = "insert into threads (id, source, model_provider, title, archived, model, reasoning_effort)
        values ('a', 'vscode', 'openai', 'Made-up Codex task', 0, 'gpt-5.5-codex', 'medium')";
    database.execute(sql, []).unwrap();
    let loaded = load(&CodexReader::default(), &options(&folder), ms("2026-10-07T12:00:00Z"));
    let thread = &loaded.threads[0];
    assert_eq!((&*thread.model, &*thread.reasoning_effort), ("gpt-5.5-codex", "medium"));
}
