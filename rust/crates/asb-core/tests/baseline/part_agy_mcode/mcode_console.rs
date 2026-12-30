//! `test/mcode-console.test.mjs`: the expected rows and keys that the engine gives the console helper of MiniMax Code on Windows, and how it
//! reads the helper outcome. A fake helper runs here; the shipped helper runs only on a Windows desktop. "the shipped helper compiles only
//! ..." is a test of the package files.

use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::sync::Mutex;
use std::time::Duration;

use asb_core::agy::records::AgyRecord;
use asb_core::agy::request::{AnswerItem, Approval, Decision, DisplayItem, KeyOutcome, Question};
use asb_core::js::{Lossless, Units};
use asb_core::mcode::console::{
    HELPER_TIMEOUT, HelperOutcome, answer_mcode_in_console, approve_mcode_in_console, mcode_answer_input,
    mcode_approval_decision_input, mcode_approval_expect, mcode_ask_expect, mcode_console_text, mcode_message_input,
    mcode_prompt_expect, mcode_save_rule_expect, mcode_typed_expect, run_console_helper,
};
use asb_core::mcode::kitty::{AskView, mcode_approval_view, mcode_ask_view};
use fancy_regex::RegexBuilder;
use serde_json::{Value, json};

use super::mcode_screens::*;
use super::place::{Place, approval, display, live_record, other, question, record_of, selected};

const ID: &str = "mvs_cccccccccccccccccccccccccccccccc";

fn record_json(changes: Value) -> Value {
    let mut record = live_record(ID);
    let fields = record.as_object_mut().unwrap();
    for key in ["kittyWindowId", "kittyPid", "kittyListenOn"] {
        fields.remove(key);
    }
    fields.extend(
        json!({ "state": "idle", "stateAtMs": 5, "agyPid": 4100, "agyStartTicks": "134085888000000001" })
            .as_object()
            .unwrap()
            .clone(),
    );
    fields.extend(changes.as_object().unwrap().clone());
    fields.retain(|_, value| !value.is_null());
    record
}

fn record() -> AgyRecord {
    record_of(&record_json(json!({})))
}

/// The match rule of the helper (see its header): the visible rows without trailing spaces, the `lines` on consecutive rows (null: up to 12
/// other rows), region "bottom", no row that matches an `absent` pattern, and `cutOf`.
fn helper_match(expect: &Lossless, screen: &str) -> bool {
    let expect = expect.to_value();
    let text: String = screen.split('\n').map(|line| format!("{}\n", line.trim_end_matches(' '))).collect();
    let pattern = |text: String| RegexBuilder::new(&text).backtrack_limit(100_000_000).build().unwrap();
    let is_absent =
        |absent: &Value| pattern(format!("(?m)^(?:{})$", absent.as_str().unwrap())).is_match(&text).unwrap();
    if expect.get("absent").and_then(Value::as_array).is_some_and(|absent| absent.iter().any(is_absent)) {
        return false;
    }
    let lines = expect["lines"].as_array().unwrap();
    let line = |line: &Value| line.as_str().map_or(r"(?:[^\n]*\n){0,12}?".to_owned(), |line| format!("(?:{line})\\n"));
    let mut rows = format!("(?m)^{}", lines.iter().map(line).collect::<String>());
    if expect["region"] == "bottom" {
        rows.push_str(&format!(r"(?![\s\S]*^(?:{})$)", lines.last().unwrap().as_str().unwrap()));
    }
    let Some(found) = pattern(rows).captures(&text).unwrap() else { return false };
    // `cutOf`: the group `cut`, without white space and frame borders, must start the text, with at least `min` characters.
    let (Some(cut_of), Some(cut)) = (expect.get("cutOf"), found.name("cut")) else { return true };
    let shown: String = cut.as_str().chars().filter(|char| !char.is_whitespace() && *char != '│').collect();
    let text = cut_of["text"].as_str().unwrap();
    shown.len() as u64 >= cut_of["min"].as_u64().unwrap() && shown.len() < text.len() && text.starts_with(&shown)
}

fn ask_expect(questions: &[Question], index: usize, marks: &[usize]) -> Lossless {
    mcode_ask_expect(questions, index, &marks.iter().copied().collect())
}

fn command(text: &str) -> DisplayItem {
    display("Command", text)
}

fn approval_expect(tool: &str, item: &DisplayItem, always: bool) -> Lossless {
    mcode_approval_expect(&Units::from(tool), Some(item), always)
}

#[test]
fn the_ask_rows_match_exactly_where_the_kitty_rules_see_that_step_and_fail_closed_elsewhere() {
    let panel = |questions: &[Question], index, ask| Some(ask_panel(questions, index, ask));
    let plain = Ask::default();
    let tree = question("Synthetic: which tree?", &["Kiwi", "Plum"], false);
    let turned = question("Synthetic: which size?", &["Large", "Small", "Huge"], false);
    let cases = [
        (vec![fruit()], 0, panel(&[fruit()], 0, plain)),
        (vec![fruit(), size()], 0, panel(&[fruit(), size()], 0, plain)),
        (vec![fruit(), size()], 1, panel(&[fruit(), size()], 1, plain)),
        (vec![toppings()], 0, panel(&[toppings()], 0, plain)),
        // Another prompt with the same option keys, another step count, marks already set, a countdown, the text field, no panel.
        (vec![tree], 0, panel(&[fruit()], 0, plain)),
        (vec![fruit()], 0, panel(&[fruit(), size()], 0, plain)),
        (vec![toppings()], 0, panel(&[toppings()], 0, Ask { marks: &[2], ..plain })),
        (vec![fruit()], 0, panel(&[fruit()], 0, Ask { countdown: true, ..plain })),
        (vec![fruit()], 0, panel(&[fruit()], 0, Ask { text: Some("x"), ..plain })),
        (vec![fruit()], 0, None),
        (vec![turned], 0, panel(&[size()], 0, plain)),
    ];
    let mut matches = 0;
    for (at, (questions, index, panel)) in cases.iter().enumerate() {
        let screen = screen_of(panel.as_deref());
        let in_kitty = mcode_ask_view(&screen, questions, *index) == Some(AskView::List(BTreeSet::new()));
        assert_eq!(helper_match(&ask_expect(questions, *index, &[]), &screen), in_kitty, "case {at}");
        matches += usize::from(in_kitty);
    }
    assert_eq!(matches, 4);
    let marked = |marks| shown(&ask_panel(&[toppings()], 0, Ask { marks, ..plain }));
    assert!(helper_match(&ask_expect(&[toppings()], 0, &[1, 3]), &marked(&[1, 3])));
    assert!(!helper_match(&ask_expect(&[toppings()], 0, &[1, 3]), &marked(&[1])));
}

#[test]
fn a_narrow_window_that_wraps_an_option_label_or_a_panel_above_the_window_gives_no_match() {
    let screen = shown(&ask_panel(&[fruit()], 0, Ask::default()));
    let row = screen.split('\n').find(|line| line.contains("› 1  Kiwi")).unwrap();
    let wrapped = screen.replace(row, &format!("   │ {:<68} │\n   │ {:<68} │", "› 1  Ki", "wi      Green"));
    assert_ne!(wrapped, screen);
    assert!(!helper_match(&ask_expect(&[fruit()], 0, &[]), &wrapped));
    // The visible window starts below the panel title: the helper reads only those rows.
    let below = |screen: &str| screen.split('\n').skip(2).collect::<Vec<_>>().join("\n");
    assert!(!helper_match(&ask_expect(&[fruit()], 0, &[]), &below(&screen)));
    let dialog = shown(&approval_panel("Bash", &ROWS));
    assert!(!helper_match(&approval_expect("bash", &command("ls -la"), true), &below(&dialog)));
}

#[test]
fn the_approval_rows_match_where_the_kitty_rules_see_the_list_of_that_tool_and_that_command() {
    let (allow, always, deny) =
        ("› 1 Allow for this conversation", "  2 Always allow matching actions", "  3 Deny and guide MCode");
    let swapped = ["› 1 Always allow matching actions", "  2 Allow for this conversation", deny];
    let lists = [
        approval_panel("Bash", &ROWS),
        approval_panel("Bash", &["› 1 Allow conversation", "  2 Deny and guide MCode"]),
        approval_panel("Bash", &NO_ALWAYS_ROWS),
        approval_panel("Bash", &swapped),
        approval_panel("Bash", &[always, allow, deny]),
        approval_panel("Write", &ROWS),
        deny_panel(),
        approval_panel("Mcp made up tool", &ROWS),
        approval_panel("Mcp x Bash", &ROWS),
        command_panel(&["$ rm -rf build"], &[]),
        command_panel(&["$ ls -lab"], &[]),
        command_panel(&[], &[]),
        save_rule_panel("Bash"),
        command_panel(&LONG_ROWS, &[]),
        command_panel(&["$ npm run build -- --filter @synthetic/"], &CUT_AFTER),
        command_panel(&["$ npm run build -- --fil"], &CUT_AFTER),
        command_panel(&["$ npm run build -- --filter @synthetic/"], &[]),
    ];
    let screens: Vec<String> = lists.iter().map(|panel| shown(panel)).chain([screen_of(None)]).collect();
    let mut allows = 0;
    let commands =
        [("bash", "ls -la"), ("mcp__made_up_tool", "ls -la"), ("bash", LONG_COMMAND), ("bash", "rm -rf build")];
    for (tool, text) in commands {
        let item = command(text);
        for screen in &screens {
            let view = mcode_approval_view(screen, &Units::from(tool), Some(&item));
            assert_eq!(
                helper_match(&approval_expect(tool, &item, true), screen),
                view == Some(true),
                "{tool} {text}\n{screen}"
            );
            assert_eq!(
                helper_match(&approval_expect(tool, &item, false), screen),
                view.is_some(),
                "{tool} {text}\n{screen}"
            );
            allows += usize::from(view == Some(true));
        }
    }
    assert_eq!(allows, 5);
    // No Always allow row, or the row with another command: the allow expect does not match.
    let ls = approval_expect("bash", &command("ls -la"), true);
    assert!(!helper_match(&ls, &shown(&approval_panel("Bash", &NO_ALWAYS_ROWS))));
    assert!(!helper_match(&ls, &shown(&command_panel(&["$ rm -rf build"], &[]))));
    // The confirm step of that tool only.
    let save = mcode_save_rule_expect(&Units::from("bash"));
    assert!(helper_match(&save, &shown(&save_rule_panel("Bash"))));
    assert!(!helper_match(&save, &shown(&save_rule_panel("Write"))));
    assert!(!helper_match(&save, &shown(&approval_panel("Bash", &ROWS))));
    // The end of the run without the confirm step: no panel that takes a decision key.
    let input =
        mcode_approval_decision_input(&record(), &Units::from("bash"), Some(&command("ls -la")), Decision::AllowAlways)
            .to_value();
    let done = Lossless::from(input["keys"][1]["done"].clone());
    assert!(helper_match(&done, &screen_of(None)));
    assert!(helper_match(&done, &shown(&applying_panel())));
    for panel in [save_rule_panel("Bash"), approval_panel("Bash", &ROWS), ask_panel(&[fruit()], 0, Ask::default())] {
        assert!(!helper_match(&done, &shown(&panel)));
    }
}

#[test]
fn on_windows_the_dialog_command_or_file_must_be_the_whole_card_text_or_a_cut_start_of_it_with_the_mcode_cut_mark() {
    let cases = whole_cases();
    for (card_case, card) in cases.iter().map(|case| (case.name, &case.card)) {
        let (tool, item) = (&card.display[0].text, &card.display[1]);
        for case in &cases {
            let matched = helper_match(&mcode_approval_expect(tool, Some(item), true), &shown(&case.dialog));
            if card_case == case.name {
                assert_eq!(matched, case.keyed, "{card_case}");
            }
            // Each card against each dialog: the helper rows agree with the kitty rule.
            let in_kitty = mcode_approval_view(&shown(&case.dialog), tool, Some(item)) == Some(true);
            assert_eq!(matched, in_kitty, "{card_case} / {}", case.name);
        }
    }
}

#[test]
fn the_ask_expect_has_the_whole_question_text_not_its_first_40_characters() {
    let on = |side| {
        let text = format!("Synthetic: which fruit goes in the large bowl on the {side} table?");
        question(&text, &["Kiwi", "Plum"], false)
    };
    let expect = ask_expect(&[on("left")], 0, &[]);
    let screen = shown(&ask_panel(&[on("left")], 0, Ask::default()));
    assert!(helper_match(&expect, &screen));
    assert!(!helper_match(&expect, &shown(&ask_panel(&[on("right")], 0, Ask::default()))));
    // A question that wraps over two rows still matches.
    let short = screen.replace(" on the left table?", &" ".repeat(19));
    let row = short.split('\n').find(|line| line.contains("large bowl")).unwrap().to_owned();
    let wrapped = short.replace(&row, &format!("{row}\n   │ {:<68} │", "on the left table?"));
    assert!(helper_match(&expect, &wrapped));
}

#[test]
fn a_message_needs_the_empty_prompt_with_no_key_panel_on_screen_and_its_text_before_enter() {
    let expect = mcode_prompt_expect();
    assert!(helper_match(&expect, &screen_of(None)));
    for panel in [ask_panel(&[fruit()], 0, Ask::default()), approval_panel("Bash", &ROWS)] {
        assert!(!helper_match(&expect, &shown(&panel)));
    }
    let border = prompt()[0];
    let typed = |text: &str| format!("case output\n   Prompt · Enter send\n{border}\n ›  {text}\n{border}\n");
    assert!(!helper_match(&expect, &typed("hi")), "a draft in the prompt is not empty");
    assert!(!helper_match(&expect, "case output\nno prompt box here"), "no prompt is never OK");
    let draft_below = format!("{}\n{border}\n │ draft below │\n{border}", screen_of(None));
    assert!(!helper_match(&expect, &draft_below), "not the last prompt box");
    let shows = |text: &str, screen: &str| helper_match(&mcode_typed_expect(&Units::from(text)), screen);
    assert!(shows("hello world (1+1)?", &typed("hello world (1+1)?")));
    assert!(!shows("hello world (1+1)?", &typed("hello world (1+2)?")));
    let long = format!("{}end.", "word ".repeat(30));
    assert!(shows(&long, &format!("out\n{border}\n ›  {}\n    {}\n{border}", &long[..60], &long[60..])));
    let in_panel = shown(&ask_panel(&[fruit()], 0, Ask::default()));
    assert!(!shows(&long, &in_panel.replace("Ask Mcode to do anything", &long[long.len() - 30..])));
}

#[test]
fn message_text_one_line_no_emoji_tabs_as_spaces_and_the_input_has_the_pid_the_prompt_the_text_check_then_enter() {
    let typed = |text: &str| mcode_console_text(&Units::from(text)).map(|text| text.to_string_lossy());
    assert_eq!(typed("a\tb").as_deref(), Some("a    b"));
    for text in ["a\nb", "a\rb", "cake 🎂", "   "] {
        assert_eq!(typed(text), None, "{text:?}");
    }
    assert_eq!(typed("ñandú – 日本").as_deref(), Some("ñandú – 日本"));
    let hi = Units::from("hi");
    let wanted = json!({
        "pid": 4100, "startTicks": "134085888000000001", "expect": mcode_prompt_expect().to_value(),
        "keys": [{ "text": "hi" }, { "check": mcode_typed_expect(&hi).to_value() }, { "key": "enter" }],
    });
    assert_eq!(mcode_message_input(&record(), &hi).to_value(), wanted);
}

#[test]
fn answer_keys_one_digit_per_single_step_the_marks_then_a_check_then_enter_the_next_step_checked_first_no_other_text() {
    let input = |questions: &[Question], items: &[AnswerItem]| {
        mcode_answer_input(&record(), questions, items).map(|input| input.to_value())
    };
    let expect = |questions: &[Question], index, marks: &[usize]| ask_expect(questions, index, marks).to_value();
    assert_eq!(
        input(&[fruit()], &[selected(&["Plum"])]).unwrap(),
        json!({ "pid": 4100, "startTicks": "134085888000000001", "expect": expect(&[fruit()], 0, &[]), "keys": [{ "text": "2" }] })
    );
    let both = [fruit(), toppings()];
    assert_eq!(
        input(&both, &[selected(&["Kiwi"]), selected(&["Lime", "Salt"])]).unwrap()["keys"],
        json!([{ "text": "1" }, { "check": expect(&both, 1, &[]) }, { "text": "1" }, { "text": "3" },
            { "check": expect(&both, 1, &[1, 3]) }, { "key": "enter" }])
    );
    let refused = [
        vec![other("A made-up answer")],
        vec![selected(&[])],
        vec![selected(&["Mango"])],
        vec![selected(&["Kiwi", "Plum"])],
        vec![],
    ];
    for items in refused {
        assert_eq!(input(&[fruit()], &items), None, "{items:?}");
    }
}

/// `ask_at_ms` is the time of the last `ask_user` call that the hook saved.
fn records(ask_at_ms: Option<u64>, changes: Value) -> Place {
    let place = Place::new(&[]);
    place.write(&format!("{ID}.json"), &record_json(changes).to_string());
    if let Some(at_ms) = ask_at_ms {
        place.write(&format!("{ID}.ask.json"), &json!({ "askAtMs": at_ms }).to_string());
    }
    place
}

fn outcome(changes: Value) -> HelperOutcome {
    let flag = |key: &str| changes.get(key) == Some(&Value::Bool(true));
    let text = |key: &str| changes.get(key).and_then(Value::as_str).map(str::to_owned);
    HelperOutcome {
        ok: flag("ok"),
        reason: text("reason").unwrap_or_default(),
        typed: flag("typed"),
        complete: flag("complete"),
        after: text("after"),
    }
}

fn good() -> Value {
    json!({ "ok": true, "typed": true, "complete": true, "after": "gone" })
}

/// The inputs that a fake helper got.
#[derive(Default)]
struct Helper(Mutex<Vec<Lossless>>);

impl Helper {
    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn answer(&self, dir: &str, items: &[AnswerItem], at_ms: Option<f64>, result: Value) -> KeyOutcome {
        let run = |input: &Lossless| {
            self.0.lock().unwrap().push(input.clone());
            Ok(outcome(result))
        };
        answer_mcode_in_console(dir, ID, &[fruit()], items, at_ms, "/home/u", run).unwrap()
    }

    fn approve(&self, dir: &str, card: &Approval, decision: Decision, at_ms: Option<f64>, result: Value) -> KeyOutcome {
        let run = |input: &Lossless| {
            self.0.lock().unwrap().push(input.clone());
            Ok(outcome(result))
        };
        approve_mcode_in_console(dir, ID, card, decision, at_ms, "/home/u", run).unwrap()
    }
}

#[test]
fn a_question_answer_maps_the_helper_outcome_to_the_kitty_results_and_a_missing_target_types_nothing() {
    let place = records(Some(1), json!({}));
    let helper = Helper::default();
    let kiwi = [selected(&["Kiwi"])];
    let answer = |result| helper.answer(&place.records, &kiwi, Some(1000.0), result);
    assert_eq!(answer(good()), KeyOutcome::Done);
    assert_eq!(Some(helper.0.lock().unwrap()[0].clone()), mcode_answer_input(&record(), &[fruit()], &kiwi));
    // Still on screen after the key: unknown, never a second key. A partial run is unknown too.
    for result in [
        json!({ "typed": true, "complete": true, "after": "same" }),
        json!({ "typed": true, "complete": true, "after": "changed" }),
        json!({ "typed": true, "reason": "check" }),
        json!({ "typed": true, "complete": true, "after": "gone", "reason": "resized" }),
    ] {
        assert_eq!(answer(result.clone()), KeyOutcome::Unknown, "{result}");
    }
    // Nothing typed: no match, a wrong start time, an engine in another session (AttachConsole error 5), a resize before the keys.
    for reason in ["no-match", "blocked", "start-time", "attach", "resized", "read"] {
        assert_eq!(answer(json!({ "reason": reason })), KeyOutcome::Failed, "{reason}");
    }
    let runs = helper.count();
    let at_ms = Some(1000.0);
    assert_eq!(helper.answer(&place.records, &[other("A made-up answer")], at_ms, good()), KeyOutcome::Failed);
    assert_eq!(helper.answer(&format!("{}/none", place.records), &kiwi, at_ms, good()), KeyOutcome::Failed);
    let no_process = records(Some(1), json!({ "agyPid": null, "agyStartTicks": null }));
    assert_eq!(helper.answer(&no_process.records, &kiwi, at_ms, good()), KeyOutcome::Failed);
    assert_eq!(helper.count(), runs);
}

fn bash_approval() -> Approval {
    approval("Allow bash?", &[("Tool", "bash"), ("Command", "ls -la")])
}

#[test]
fn an_approval_allows_with_1_allow_always_with_2_and_enter_or_denies_with_esc_and_only_while_the_record_waits() {
    let place = records(Some(1), json!({ "state": "question", "event": "PreToolUse" }));
    let helper = Helper::default();
    let at_ms = Some(9_007_199_254_740_991.0);
    let approve = |decision, result| helper.approve(&place.records, &bash_approval(), decision, at_ms, result);
    assert_eq!(approve(Decision::Allow, good()), KeyOutcome::Done);
    assert_eq!(approve(Decision::AllowAlways, good()), KeyOutcome::Done);
    assert_eq!(approve(Decision::Deny, good()), KeyOutcome::Done);
    let inputs: Vec<Value> = helper.0.lock().unwrap().iter().map(Lossless::to_value).collect();
    let done = &inputs[1]["keys"][1]["done"];
    let save = mcode_save_rule_expect(&Units::from("bash")).to_value();
    assert_eq!(inputs[0]["keys"], json!([{ "text": "1" }]));
    assert_eq!(inputs[1]["keys"], json!([{ "text": "2" }, { "check": save, "done": done }, { "key": "enter" }]));
    assert_eq!(inputs[2]["keys"], json!([{ "key": "escape" }]));
    for (input, always) in inputs.iter().zip([false, true, false]) {
        assert_eq!(input["expect"], approval_expect("bash", &command("ls -la"), always).to_value());
    }
    // The confirm step did not show after 2 and the dialog did not leave: a key went out, so unknown.
    assert_eq!(approve(Decision::AllowAlways, json!({ "typed": true, "reason": "check" })), KeyOutcome::Unknown);
    let same = json!({ "typed": true, "complete": true, "after": "same" });
    assert_eq!(approve(Decision::Allow, same), KeyOutcome::Unknown);
    assert_eq!(approve(Decision::Allow, json!({ "reason": "no-match" })), KeyOutcome::Failed);
    let later = records(Some(1), json!({ "state": "working", "event": "PostToolUse" }));
    let closed = helper.approve(&later.records, &bash_approval(), Decision::Allow, at_ms, good());
    assert_eq!(closed, KeyOutcome::Closed);
    assert_eq!(helper.count(), 6);
    // A tool-only approval card (item == None) succeeds and omits the Command/File expect line.
    let tool_only = approval("Allow bash?", &[("Tool", "bash")]);
    for decision in [Decision::Allow, Decision::AllowAlways, Decision::Deny] {
        assert_eq!(helper.approve(&place.records, &tool_only, decision, at_ms, good()), KeyOutcome::Done);
    }
    assert_eq!(helper.count(), 9);
    let tool_only_inputs: Vec<Value> = helper.0.lock().unwrap()[6..9].iter().map(Lossless::to_value).collect();
    assert_eq!(tool_only_inputs[0]["keys"], json!([{ "text": "1" }]));
    assert_eq!(tool_only_inputs[1]["keys"][0], json!({ "text": "2" }));
    assert_eq!(tool_only_inputs[1]["keys"][2], json!({ "key": "enter" }));
    assert_eq!(tool_only_inputs[2]["keys"], json!([{ "key": "escape" }]));
    for (input, always) in tool_only_inputs.iter().zip([false, true, false]) {
        assert_eq!(input["expect"], mcode_approval_expect(&Units::from("bash"), None, always).to_value());
        assert!(!input["expect"].to_string().contains("(?!)"));
    }
}

#[test]
fn a_question_answer_refuses_an_ask_user_call_newer_than_its_request_no_saved_call_or_no_request_time() {
    // Request A opened at 1000; the ask_user hook of request B saved its time at 2000, but its POST failed.
    let place = records(Some(2000), json!({}));
    let helper = Helper::default();
    let answer = |place: &Place, at_ms| helper.answer(&place.records, &[selected(&["Kiwi"])], at_ms, good());
    for at_ms in [Some(1000.0), None] {
        assert_eq!(answer(&place, at_ms), KeyOutcome::Closed);
    }
    assert_eq!(answer(&records(None, json!({})), Some(1000.0)), KeyOutcome::Closed);
    assert_eq!(helper.count(), 0);
    assert_eq!(answer(&place, Some(2000.0)), KeyOutcome::Done);
    // The ask_user tool ends the turn: the Stop record after the request does not refuse the answer.
    let stopped = records(Some(900), json!({ "state": "done", "stateAtMs": 1500 }));
    assert_eq!(answer(&stopped, Some(1000.0)), KeyOutcome::Done);
}

#[test]
fn second_approval_same_tool_wait_post_lost_the_allow_of_the_first_card_runs_no_helper() {
    // Request A opened at 1000. Hook B wrote its record at 2000, but its wait POST failed, so the dialog on screen is B's.
    let place = records(Some(1), json!({ "state": "question", "event": "PreToolUse", "stateAtMs": 2000 }));
    let helper = Helper::default();
    let approve = |at_ms| helper.approve(&place.records, &bash_approval(), Decision::Allow, at_ms, good());
    assert_eq!(approve(Some(1000.0)), KeyOutcome::Closed);
    assert_eq!(approve(None), KeyOutcome::Closed);
    assert_eq!(approve(Some(2000.0)), KeyOutcome::Done);
    assert_eq!(helper.count(), 1);
}

#[test]
fn the_helper_run_uses_pwsh_when_found_else_windows_powershell_the_input_goes_only_on_stdin_a_bad_output_counts_as_typed()
 {
    let calls = Mutex::new(Vec::new());
    let input = mcode_message_input(&record(), &Units::from("secret words"));
    let run_with = |found: Option<&str>, result: io::Result<Option<&str>>| {
        let run = |program: &str, args: &[&str], text: &str, timeout: Duration| {
            assert_eq!(timeout, HELPER_TIMEOUT);
            assert!(!args.join(" ").contains("secret"));
            assert_eq!(asb_core::js::parse(text).unwrap(), input.to_value());
            calls.lock().unwrap().push((program.to_owned(), args.join(" ")));
            result.map(|stdout| stdout.map(str::to_owned))
        };
        let find = |name: &str| {
            assert_eq!(name, "pwsh");
            Ok(found.map(str::to_owned))
        };
        run_console_helper(&input, "C:\\asb\\scripts\\asb-console-input.ps1", find, run, HELPER_TIMEOUT).unwrap()
    };
    let output = "{\"ok\":true,\"reason\":\"\",\"typed\":true,\"complete\":true,\"after\":\"gone\"}\r\n";
    assert_eq!(run_with(Some("C:\\pwsh\\pwsh.exe"), Ok(Some(output))), outcome(good()));
    assert_eq!(run_with(None, Ok(Some(output))), outcome(good()));
    let args = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File C:\\asb\\scripts\\asb-console-input.ps1";
    let call = |program: &str| (program.to_owned(), args.to_owned());
    assert_eq!(*calls.lock().unwrap(), [call("C:\\pwsh\\pwsh.exe"), call("powershell.exe")]);
    let unsure = outcome(json!({ "reason": "helper", "typed": true }));
    let bad_after = output.replace("gone", "made-up");
    for stdout in ["", "not json", "{\"ok\":true}", &bad_after] {
        assert_eq!(run_with(None, Ok(Some(stdout))), unsure, "{stdout}");
    }
    // The time limit, and a program that did not start.
    assert_eq!(run_with(None, Ok(None)), unsure);
    assert!(!run_with(None, Err(ErrorKind::NotFound.into())).typed);
}

/// Not in a baseline test (TRM-142): a real program in place of PowerShell. The results are the ones of the baseline with the same scripts.
#[cfg(unix)]
#[test]
fn no_output_of_the_helper_program_ends_it_and_only_the_start_of_its_stdout_counts() {
    use asb_core::mcode::console::run_helper_program;
    let folder = tempfile::tempdir().unwrap();
    let ended = crate::support::at(&folder, "ended");
    let good_line = "echo '{\"ok\":true,\"reason\":\"\",\"typed\":true,\"complete\":true,\"after\":\"gone\"}'";
    let big_input = Lossless::String(Units::from("x".repeat(300_000).as_str()));
    let run = |script: &str, timeout| {
        let _ = std::fs::remove_file(&ended);
        // `sh -c <script> <folder>/ended <the arguments of PowerShell>`: the script has the first one as `$0`.
        let program = |_: &str, args: &[&str], input: &str, timeout| {
            run_helper_program("sh", &[&["-c", script, ended.as_str()][..], args].concat(), input, timeout)
        };
        let result = run_console_helper(&big_input, "x.ps1", |_| Ok(None), program, timeout).unwrap();
        (result, std::fs::exists(&ended).unwrap())
    };
    let zeros = |count: usize| format!("head -c {count} /dev/zero | tr '\\0' x");
    let unsure = outcome(json!({ "reason": "helper", "typed": true }));
    for (script, wanted) in [
        (format!("cat > /dev/null; echo x; {good_line}; > \"$0\"; exit 1"), outcome(good())),
        // Below 4096 characters, a later chunk counts. No chunk has more than 65,536 bytes, so after 70,000 the line is in a dropped one.
        (format!("{}; sleep 0.1; echo; {good_line}; > \"$0\"", zeros(4000)), outcome(good())),
        (format!("{}; echo; {good_line}; > \"$0\"", zeros(70_000)), unsure.clone()),
        (format!("{}; echo; {good_line}; > \"$0\"", zeros(2_000_000)), unsure.clone()),
        (format!("({}) >&2; {good_line}; > \"$0\"", zeros(2_000_000)), outcome(good())),
        ("> \"$0\"".to_owned(), unsure.clone()),
    ] {
        assert_eq!(run(&script, HELPER_TIMEOUT), (wanted, true), "{script}");
    }
    // The time limit does not wait for a helper that goes on.
    let start = std::time::Instant::now();
    assert_eq!(run(&format!("trap '' TERM; {good_line}; sleep 3"), Duration::from_millis(100)), (unsure, false));
    assert!(start.elapsed() < Duration::from_secs(2));
    let missing = run_helper_program("/nonexistent/pwsh", &[], "", HELPER_TIMEOUT);
    assert_eq!(missing.unwrap_err().kind(), ErrorKind::NotFound);
}

/// Not in a baseline test: the helper allows at most 12 rows between the command and the list, and kitty has no such limit (TRM-304).
#[test]
fn the_helper_rows_allow_at_most_12_rows_between_the_command_and_the_list() {
    for (rows, matched) in [(12, true), (13, false)] {
        // The empty row before the list counts.
        let more = vec!["  made-up note"; rows - 1];
        let screen = shown(&command_panel(&["$ ls -la"], &more));
        assert_eq!(helper_match(&approval_expect("bash", &command("ls -la"), true), &screen), matched, "{rows}");
        assert_eq!(mcode_approval_view(&screen, &Units::from("bash"), Some(&command("ls -la"))), Some(true));
    }
}
