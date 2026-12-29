//! `test/question-text.test.mjs`: the reader. The dashboard, export, and answer route tests go with those modules (2A, 2E, and the group).

use std::sync::Arc;

use asb_core::claude::desktop::ClaudeReader;
use asb_core::claude::positions::{ClaudeLifecyclePositions, ClaudeTailPositions};
use asb_core::claude::signals::Signals;
use asb_core::positions_api::PositionSection;
use serde_json::{Value, json};

use super::fixture::*;

const QUESTION: &str = "Synthetic question: pick the blue or the green widget?";

fn ask(offset: i64, input: Value) -> Value {
    call(offset, "ask-1", "AskUserQuestion", input)
}

fn question_of(signals: &Signals) -> Option<&str> {
    signals.pending_tools.iter().find(|tool| tool.tool == "AskUserQuestion")?.question.as_deref()
}

#[test]
fn a_pending_ask_user_question_keeps_its_first_question_text_only_while_the_switch_is_on() {
    let input = json!({ "questions": [
        { "question": format!("  {QUESTION}  "), "options": [{ "label": "Synthetic option" }] }, { "question": "Second" },
    ] });
    let pending = ask(0, input);
    assert_eq!(question_of(&parse(&pending, false)), None);
    let on = parse(&pending, true);
    assert_eq!(question_of(&on), Some(QUESTION));
    // Nothing else from the tool input is kept.
    let text = format!("{on:?}");
    assert!(!text.contains("Synthetic option") && !text.contains("Second"));
    let question = |input| question_of(&parse(&ask(0, input), true)).map(str::to_owned);
    assert_eq!(question(json!({ "question": "Synthetic flat question?" })).unwrap(), "Synthetic flat question?");
    assert_eq!(question(json!({ "questions": [{ "question": "   " }] })), None);
    assert_eq!(question(json!({})), None);
    // 400 characters: cut at a word, at most 300 with `...`.
    let words = "word ".repeat(80);
    let long = words.trim();
    let cut = question(json!({ "questions": [{ "question": long }] })).unwrap();
    assert!(cut.len() <= 300 && cut.ends_with("word...") && long.starts_with(&cut[..cut.len() - 3]), "{cut}");
    let one_word = question(json!({ "questions": [{ "question": "x".repeat(400) }] })).unwrap();
    assert_eq!(one_word, format!("{}...", "x".repeat(297)));
    // An answered question and a wrap-up question keep no text.
    let asked = ask(0, json!({ "questions": [{ "question": QUESTION }] }));
    assert_eq!(question_of(&parse(&json!([asked, answer(1000, "ask-1")]), true)), None);
    let wrap_up = parse(&json!([prompt(0), wrap_up(1000, "wrap", json!({ "ask": QUESTION }))]), true);
    assert_eq!(wrap_up.pending_tools.iter().map(|tool| tool.tool.as_str()).collect::<Vec<_>>(), ["AskUserQuestion"]);
    assert_eq!(question_of(&wrap_up), None);
    assert!(!format!("{wrap_up:?}").contains("Synthetic question"));
}

#[test]
fn a_saved_reader_record_never_holds_question_text_and_with_the_switch_off_no_text_is_kept() {
    let filler: Value = (0..20).map(|index| padding(-50_000 + index, 1024)).collect();
    let records = json!([prompt(-60_000), filler, ask(-30_000, json!({ "questions": [{ "question": QUESTION }] }))]);
    let fixture = Fixture::with_transcript(&records, 4096);
    let sections: [Box<dyn PositionSection>; 2] = [
        Box::new(ClaudeLifecyclePositions(fixture.reader.clone())),
        Box::new(ClaudeTailPositions(fixture.reader.clone())),
    ];
    for section in &sections {
        section.use_positions(Some(Arc::new(Saved::default())));
    }
    for is_on in [true, false] {
        fixture.reader.use_question_text(is_on);
        let threads = fixture.load_all(NOW).threads;
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].pending_tools[0].question.as_deref(), is_on.then_some(QUESTION));
        for section in &sections {
            let records = section.records();
            assert_eq!(records.len(), 1, "{}", section.name());
            assert!(!format!("{records:?}").contains("Synthetic question"), "{}", section.name());
        }
    }
}

/// No baseline test: the switch is of one reader, so a new reader starts with it off.
#[test]
fn the_switch_tells_if_it_changed() {
    let reader = ClaudeReader::default();
    assert!(!reader.use_question_text(false));
    assert!(reader.use_question_text(true));
    assert!(!reader.use_question_text(true));
}
