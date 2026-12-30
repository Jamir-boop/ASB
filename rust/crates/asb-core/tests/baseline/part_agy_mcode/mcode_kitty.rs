//! `test/mcode-kitty.test.mjs`. Made-up sessions, processes, and screens only.

use std::collections::BTreeSet;
use std::sync::Mutex;

use asb_core::agy::request::{AnswerItem, Approval, Decision, KeyOutcome, Question};
use asb_core::js::Units;
use asb_core::mcode::kitty::{
    AskView, answer_mcode_in_kitty, approve_mcode_in_kitty, mcode_approval_view, mcode_ask_view,
};
use asb_core::process::RunError;
use serde_json::{Value, json};

use super::mcode_screens::*;
use super::place::{
    Calls, Place, actions, approval, display, keys, kitty_tools, live_record, other, question, selected,
};

const ID: &str = "mvs_cccccccccccccccccccccccccccccccc";

/// A made-up mcode TUI: it takes the keys of the Ask panel as mcode does.
struct FakeAsk {
    questions: Vec<Question>,
    state: Mutex<AskState>,
}

#[derive(Default)]
struct AskState {
    index: usize,
    marks: Vec<usize>,
    text: Option<String>,
}

impl FakeAsk {
    fn new(questions: &[Question]) -> Self {
        Self { questions: questions.to_vec(), state: Mutex::default() }
    }

    fn screen(&self) -> String {
        let state = self.state.lock().unwrap();
        if state.index == self.questions.len() {
            return shown(&frame("Ask", "…", &["Sending answers…"], ""));
        }
        let ask = Ask { marks: &state.marks, text: state.text.as_deref(), countdown: false };
        shown(&ask_panel(&self.questions, state.index, ask))
    }

    fn key(&self, args: &[&str], input: Option<&str>) {
        let mut state = self.state.lock().unwrap();
        let next = |state: &mut AskState| *state = AskState { index: state.index + 1, ..AskState::default() };
        let question = &self.questions[state.index];
        let value = *args.last().unwrap();
        if args[3] == "send-key" && value == "enter" {
            let ready = state.text.as_ref().map_or(!state.marks.is_empty(), |text| !text.trim().is_empty());
            if ready {
                next(&mut state);
            }
        } else if let Some(text) = &mut state.text {
            text.push_str(input.unwrap_or_default());
        } else if value == "o" {
            state.text = Some(String::new());
        } else {
            let digit: usize = value.parse().unwrap();
            if !question.multi_select {
                next(&mut state);
            } else if let Some(at) = state.marks.iter().position(|mark| *mark == digit) {
                state.marks.remove(at);
            } else {
                state.marks.push(digit);
            }
        }
    }
}

/// `ask_at_ms` is the time of the last `ask_user` call that the hook saved.
fn setup(ask_at_ms: Option<u64>, changes: Value) -> Place {
    let place = Place::new(&[(300, "kitty", 1), (400, "node", 300)]);
    place.put(ID, live_record(ID), changes);
    if let Some(at_ms) = ask_at_ms {
        place.write(&format!("{ID}.ask.json"), &json!({ "askAtMs": at_ms }).to_string());
    }
    place
}

struct Run {
    result: KeyOutcome,
    calls: Vec<Vec<String>>,
}

impl Run {
    fn keys(&self) -> Vec<String> {
        keys(&self.calls)
    }
}

/// Runs one answer against a made-up TUI and keeps every kitty call.
fn answer_with(
    place: &Place,
    questions: &[Question],
    items: &[AnswerItem],
    request_at_ms: Option<f64>,
    screen: impl Fn() -> Result<String, RunError> + Send + Sync,
    key: impl Fn(&[&str], Option<&str>) -> Result<(), RunError> + Send + Sync,
) -> Run {
    let calls = Calls::default();
    let tools = kitty_tools(&place.home(), &place.proc, &calls, screen, key);
    let result = answer_mcode_in_kitty(&place.records, ID, questions, items, request_at_ms, &tools);
    drop(tools);
    Run { result, calls: calls.take() }
}

fn answer(place: &Place, questions: &[Question], items: &[AnswerItem]) -> Run {
    answer_at(place, questions, items, Some(1000.0))
}

fn answer_at(place: &Place, questions: &[Question], items: &[AnswerItem], request_at_ms: Option<f64>) -> Run {
    let tui = FakeAsk::new(questions);
    let key = |args: &[&str], input: Option<&str>| {
        tui.key(args, input);
        Ok(())
    };
    answer_with(place, questions, items, request_at_ms, || Ok(tui.screen()), key)
}

/// An answer against a screen that never changes.
fn answer_panel(place: &Place, questions: &[Question], items: &[AnswerItem], screen: &str) -> Run {
    answer_with(place, questions, items, Some(1000.0), || Ok(screen.to_owned()), |_, _| Ok(()))
}

#[test]
fn a_single_choice_types_exactly_one_digit_after_a_screen_read_and_two_steps_are_each_checked_before_their_key() {
    let place = setup(Some(1), json!({}));
    let one = answer(&place, &[fruit()], &[selected(&["Plum"])]);
    assert_eq!(one.result, KeyOutcome::Done);
    assert_eq!(actions(&one.calls), ["get-text", "send-text", "get-text"]);
    assert_eq!(one.keys(), ["send-text -- 2"]);
    let two = answer(&place, &[fruit(), size()], &[selected(&["Kiwi"]), selected(&["Huge"])]);
    assert_eq!(two.result, KeyOutcome::Done);
    assert_eq!(actions(&two.calls), ["get-text", "send-text", "get-text", "send-text", "get-text"]);
    assert_eq!(two.keys(), ["send-text -- 1", "send-text -- 3"]);
    // Step 2 shows another question than expected: its key is never typed.
    let tui = FakeAsk::new(&[fruit(), size()]);
    let asked = [fruit(), question("Synthetic: which bowl?", &["Small", "Large", "Huge"], false)];
    let items = [selected(&["Kiwi"]), selected(&["Huge"])];
    let key = |args: &[&str], input: Option<&str>| {
        tui.key(args, input);
        Ok(())
    };
    let wrong = answer_with(&place, &asked, &items, Some(1000.0), || Ok(tui.screen()), key);
    assert_eq!(wrong.result, KeyOutcome::Unknown);
    assert_eq!(wrong.keys(), ["send-text -- 1"]);
}

#[test]
fn a_multiple_choice_toggles_checks_the_marks_on_screen_then_sends_enter() {
    let place = setup(Some(1), json!({}));
    let run = answer(&place, &[toppings()], &[selected(&["Lime", "Salt"])]);
    assert_eq!(run.result, KeyOutcome::Done);
    assert_eq!(run.keys(), ["send-text -- 1", "send-text -- 3", "send-key enter"]);
    let wanted = ["get-text", "send-text", "get-text", "send-text", "get-text", "send-key", "get-text"];
    assert_eq!(actions(&run.calls), wanted);
    // A toggle that does not show its mark stops before Enter; a key went out, so the outcome is unknown.
    let (tui, first) = (FakeAsk::new(&[toppings()]), Mutex::new(true));
    let key = |args: &[&str], input: Option<&str>| {
        if std::mem::take(&mut *first.lock().unwrap()) {
            tui.key(args, input);
        }
        Ok(())
    };
    let items = [selected(&["Salt", "Lime"])];
    let stopped = answer_with(&place, &[toppings()], &items, Some(1000.0), || Ok(tui.screen()), key);
    assert_eq!(stopped.result, KeyOutcome::Unknown);
    assert_eq!(stopped.keys(), ["send-text -- 1", "send-text -- 3"]);
}

/// An Other answer whose text the TUI shows as `field`.
fn answer_shown_as(place: &Place, text: &str, field: &str) -> Run {
    let tui = FakeAsk::new(&[fruit()]);
    let key = |args: &[&str], input: Option<&str>| {
        tui.key(args, input.map(|_| field));
        Ok(())
    };
    answer_with(place, &[fruit()], &[other(text)], Some(1000.0), || Ok(tui.screen()), key)
}

#[test]
fn other_types_o_the_text_on_stdin_checks_it_on_screen_then_enter_and_an_option_text_is_refused() {
    let place = setup(Some(1), json!({}));
    let text = "Synthetic dragon fruit, \\e[201~ cut";
    let run = answer(&place, &[fruit()], &[other(text)]);
    assert_eq!(run.result, KeyOutcome::Done);
    let paste = format!("send-text --bracketed-paste=enable --stdin <{text}>");
    assert_eq!(run.keys(), ["send-text -- o", &paste, "send-key enter"]);
    // The text never goes in argv.
    assert!(run.calls.iter().all(|args| !args.iter().any(|arg| arg.contains("dragon") && !arg.starts_with('<'))));
    for refused in ["2", "plum", " Kiwi ", "", &"x".repeat(501), "Line\nbreak"] {
        let run = answer(&place, &[fruit()], &[other(refused)]);
        assert_eq!((run.result, run.calls.len()), (KeyOutcome::Failed, 0), "{refused:?}");
    }
    // A text that does not show in the field is not sent.
    let unseen = answer_shown_as(&place, "Synthetic dragon fruit", "other words");
    assert_eq!(unseen.result, KeyOutcome::Unknown);
    assert!(!unseen.keys().contains(&"send-key enter".to_owned()));
}

#[test]
fn other_accepts_a_folded_paste_marker_only_when_its_count_and_tail_fit_the_text() {
    let place = setup(Some(1), json!({}));
    let text = "Synthetic dragon fruit with lime. ".repeat(6).trim().to_owned();
    let sent = answer_shown_as(&place, &text, &format!("[paste #1 {} chars]", text.len()));
    assert_eq!(sent.result, KeyOutcome::Done);
    assert_eq!(sent.keys().last().unwrap(), "send-key enter");
    for marker in [
        format!("[paste #1 {} chars]", text.len() - 40),
        "[paste #1 +13 lines]".to_owned(),
        format!("[paste #1 {} chars]other words", text.len() - 9),
    ] {
        let refused = answer_shown_as(&place, &text, &marker);
        assert_eq!(refused.result, KeyOutcome::Unknown, "{marker}");
        assert!(!refused.keys().contains(&"send-key enter".to_owned()), "{marker}");
    }
}

#[test]
fn another_prompt_a_gone_prompt_a_newer_request_or_a_goal_countdown_on_screen_types_nothing() {
    let place = setup(Some(1), json!({}));
    let twin = question("Synthetic: which fruit for lunch?", &["Kiwi", "Plum"], false);
    let extra = question("Synthetic: which fruit?", &["Kiwi", "Plum", "Fig"], false);
    let countdown = Ask { countdown: true, ..Ask::default() };
    for (name, screen, wanted) in [
        ("other question text", shown(&ask_panel(&[twin], 0, Ask::default())), KeyOutcome::Failed),
        ("no Ask panel", screen_of(None), KeyOutcome::Closed),
        ("a request with two steps", shown(&ask_panel(&[fruit(), size()], 0, Ask::default())), KeyOutcome::Failed),
        ("a countdown", shown(&ask_panel(&[fruit()], 0, countdown)), KeyOutcome::Failed),
        ("an extra option row", shown(&ask_panel(&[extra], 0, Ask::default())), KeyOutcome::Failed),
    ] {
        let run = answer_panel(&place, &[fruit()], &[selected(&["Plum"])], &screen);
        assert_eq!((run.result, run.keys().len()), (wanted, 0), "{name}");
    }
}

#[test]
fn once_a_key_went_out_a_mismatch_is_unknown_never_false() {
    let place = setup(Some(1), json!({}));
    // The field of Other does not open after `o`.
    let list = shown(&ask_panel(&[fruit()], 0, Ask::default()));
    let closed = answer_panel(&place, &[fruit()], &[other("Synthetic dragon fruit")], &list);
    assert_eq!((closed.result, closed.keys()), (KeyOutcome::Unknown, vec!["send-text -- o".to_owned()]));
    // A kitty call that fails after a key: unknown; before any key: failed.
    let screen = || Ok(shown(&ask_panel(&[toppings()], 0, Ask::default())));
    let (asked, items, at_ms) = ([toppings()], [selected(&["Salt"])], Some(1000.0));
    let failing = answer_with(&place, &asked, &items, at_ms, screen, |_, _| Err(RunError::default()));
    assert_eq!(failing.result, KeyOutcome::Unknown);
    let unread = answer_with(&place, &asked, &items, at_ms, || Err(RunError::default()), |_, _| Ok(()));
    assert_eq!(unread.result, KeyOutcome::Failed);
}

#[test]
fn a_question_answer_refuses_an_ask_user_call_newer_than_its_request_no_saved_call_or_no_request_time() {
    // Request A opened at 1000; the ask_user hook of request B saved its time at 2000, but its POST failed.
    let place = setup(Some(2000), json!({}));
    let ask = |place: &Place, at_ms| {
        let run = answer_at(place, &[fruit()], &[selected(&["Plum"])], at_ms);
        (run.result, run.calls.is_empty())
    };
    for at_ms in [Some(1000.0), None] {
        assert_eq!(ask(&place, at_ms), (KeyOutcome::Closed, true), "{at_ms:?}");
    }
    assert_eq!(ask(&place, Some(2000.0)), (KeyOutcome::Done, false));
    assert_eq!(ask(&setup(None, json!({})), Some(1000.0)), (KeyOutcome::Closed, true));
    // The ask_user tool ends the turn: the Stop record after the request does not refuse the answer.
    let stopped = setup(Some(900), json!({ "stateAtMs": 1500 }));
    assert_eq!(ask(&stopped, Some(1000.0)).0, KeyOutcome::Done);
}

#[test]
fn a_prompt_that_stays_after_the_key_is_an_unknown_outcome_with_no_second_key() {
    let place = setup(Some(1), json!({}));
    let list = shown(&ask_panel(&[fruit()], 0, Ask::default()));
    let run = answer_panel(&place, &[fruit()], &[selected(&["Kiwi"])], &list);
    assert_eq!((run.result, run.keys()), (KeyOutcome::Unknown, vec!["send-text -- 1".to_owned()]));
}

fn bash_approval() -> Approval {
    approval("Allow bash?", &[("Tool", "bash"), ("Command", "ls -la")])
}

/// Runs one approval against a list of screens: one for each screen read, and the last one repeats.
fn approve_at(place: &Place, card: &Approval, decision: Decision, screens: &[&str], at_ms: Option<f64>) -> Run {
    let calls = Calls::default();
    let next = Mutex::new(0);
    let screen = || {
        let mut next = next.lock().unwrap();
        *next += 1;
        Ok(screens[(*next - 1).min(screens.len() - 1)].to_owned())
    };
    let tools = kitty_tools(&place.home(), &place.proc, &calls, screen, |_, _| Ok(()));
    let result = approve_mcode_in_kitty(&place.records, ID, card, decision, at_ms, &tools);
    drop(tools);
    Run { result, calls: calls.take() }
}

fn approve(place: &Place, card: &Approval, decision: Decision, screens: &[&str]) -> (KeyOutcome, Vec<String>) {
    let run = approve_at(place, card, decision, screens, Some(1000.0));
    (run.result, run.keys())
}

fn keyed(result: KeyOutcome, keys: &[&str]) -> (KeyOutcome, Vec<String>) {
    (result, keys.iter().map(|key| (*key).to_owned()).collect())
}

fn asking() -> Place {
    setup(Some(1), json!({ "state": "question", "event": "PreToolUse" }))
}

#[test]
fn no_kitty_remote_control_a_dead_mcode_or_other_start_ticks_no_kitty_call_at_all() {
    for changes in [
        json!({ "kittyListenOn": null }),
        json!({ "agyStartTicks": "999" }),
        json!({ "agyPid": 401 }),
        json!({ "kittyPid": "301" }),
    ] {
        let place = setup(Some(1), changes.clone());
        let run = answer(&place, &[fruit()], &[selected(&["Plum"])]);
        assert_eq!((run.result, run.calls.len()), (KeyOutcome::Failed, 0), "{changes}");
        let run = approve_at(&place, &bash_approval(), Decision::Allow, &[""], Some(1000.0));
        assert_eq!((run.result, run.calls.len()), (KeyOutcome::Failed, 0), "{changes}");
    }
}

#[test]
fn an_approval_allows_with_1_allow_always_with_2_and_enter_or_denies_with_esc() {
    use KeyOutcome::{Done, Unknown};
    let place = asking();
    let run = |decision, screens: &[&str]| approve(&place, &bash_approval(), decision, screens);
    let (dialog, confirm) = (&*shown(&approval_panel("Bash", &ROWS)), &*shown(&save_rule_panel("Bash")));
    let (after, applying) = (&*screen_of(None), &*shown(&applying_panel()));
    let (one, two, enter, escape) = ("send-text -- 1", "send-text -- 2", "send-key enter", "send-key escape");
    // One-time / conversation allow: 1.
    assert_eq!(run(Decision::Allow, &[dialog, after]), keyed(Done, &[one]));
    assert_eq!(run(Decision::Allow, &[dialog, dialog]), keyed(Unknown, &[one]));
    // Always allow: mcode asks to confirm the rule: 2, then Enter.
    assert_eq!(run(Decision::AllowAlways, &[dialog, confirm, after]), keyed(Done, &[two, enter]));
    // mcode saved the rule at once (its inline scope showed): 2 only.
    assert_eq!(run(Decision::AllowAlways, &[dialog, after]), keyed(Done, &[two]));
    assert_eq!(run(Decision::AllowAlways, &[dialog, applying]), keyed(Done, &[two]));
    assert_eq!(run(Decision::Deny, &[dialog, after]), keyed(Done, &[escape]));
    // The confirm step stays after Enter, or the list stays after 2: unknown, no more keys.
    assert_eq!(run(Decision::AllowAlways, &[dialog, confirm, confirm]), keyed(Unknown, &[two, enter]));
    assert_eq!(run(Decision::AllowAlways, &[dialog, dialog]), keyed(Unknown, &[two]));
    // The confirm step of another tool after 2: unknown, no Enter.
    assert_eq!(run(Decision::AllowAlways, &[dialog, &shown(&save_rule_panel("Write"))]), keyed(Unknown, &[two]));
}

#[test]
fn an_mcode_list_without_the_always_allow_row_allows_with_1_refuses_allow_always_and_deny_still_works() {
    let place = asking();
    let (short, after) = (&*shown(&approval_panel("Bash", &NO_ALWAYS_ROWS)), &*screen_of(None));
    let run = |decision| approve(&place, &bash_approval(), decision, &[short, after]);
    assert_eq!(run(Decision::Allow), keyed(KeyOutcome::Done, &["send-text -- 1"]));
    assert_eq!(run(Decision::AllowAlways), keyed(KeyOutcome::Failed, &[]));
    assert_eq!(run(Decision::Deny), keyed(KeyOutcome::Done, &["send-key escape"]));
}

#[test]
fn the_approval_check_needs_that_tool_title_exactly_and_the_card_command_in_the_dialog_body() {
    let place = asking();
    let (allow, always, deny) =
        ("› 1 Allow for this conversation", "  2 Always allow matching actions", "  3 Deny and guide MCode");
    let swapped = ["› 1 Always allow matching actions", "  2 Allow for this conversation", deny];
    for (name, panel) in [
        ("no allowOnce row in its place", approval_panel("Bash", &swapped)),
        ("rows out of order", approval_panel("Bash", &[always, allow, deny])),
        ("another tool", approval_panel("Write", &ROWS)),
        ("a tool label that ends with the label", approval_panel("Mcp x Bash", &ROWS)),
        ("the same tool, another command", command_panel(&["$ rm -rf build"], &[])),
        ("the same tool, a longer command", command_panel(&["$ ls -lab"], &[])),
        ("no command on screen", command_panel(&[], &[])),
        ("the deny guidance step", deny_panel()),
        ("the save rule step", save_rule_panel("Bash")),
    ] {
        for decision in [Decision::Allow, Decision::AllowAlways, Decision::Deny] {
            let (result, keys) = approve(&place, &bash_approval(), decision, &[&shown(&panel)]);
            assert_eq!(keys.len(), 0, "{name} {decision:?}");
            assert_ne!(result, KeyOutcome::Done, "{name}");
        }
    }
    // A tool-only approval card (item == None) matches the frame by tool title and succeeds.
    let tool_only = approval("Allow bash?", &[("Tool", "bash")]);
    let (dialog, confirm, after) =
        (&*shown(&approval_panel("Bash", &ROWS)), &*shown(&save_rule_panel("Bash")), &*screen_of(None));
    assert_eq!(
        approve(&place, &tool_only, Decision::Allow, &[dialog, after]),
        keyed(KeyOutcome::Done, &["send-text -- 1"])
    );
    assert_eq!(
        approve(&place, &tool_only, Decision::AllowAlways, &[dialog, confirm, after]),
        keyed(KeyOutcome::Done, &["send-text -- 2", "send-key enter"])
    );
    assert_eq!(
        approve(&place, &tool_only, Decision::Deny, &[dialog, after]),
        keyed(KeyOutcome::Done, &["send-key escape"])
    );
    assert_eq!(approve(&place, &bash_approval(), Decision::Allow, &[after]), keyed(KeyOutcome::Closed, &[]));
}

#[test]
fn the_dialog_command_or_file_must_be_the_whole_card_text_or_a_cut_start_of_it_with_the_mcode_cut_mark() {
    let place = asking();
    for case in whole_cases() {
        let run = approve(&place, &case.card, Decision::Allow, &[&shown(&case.dialog), &screen_of(None)]);
        let wanted =
            if case.keyed { keyed(KeyOutcome::Done, &["send-text -- 1"]) } else { keyed(KeyOutcome::Failed, &[]) };
        assert_eq!(run, wanted, "{}", case.name);
        let run_always = approve(&place, &case.card, Decision::AllowAlways, &[&shown(&case.dialog), &screen_of(None)]);
        let wanted_always =
            if case.keyed { keyed(KeyOutcome::Done, &["send-text -- 2"]) } else { keyed(KeyOutcome::Failed, &[]) };
        assert_eq!(run_always, wanted_always, "allow_always {}", case.name);
    }
}

#[test]
fn a_record_that_left_permission_request_closes_the_approval_with_no_kitty_call() {
    let later = setup(Some(1), json!({ "state": "working", "event": "PostToolUse" }));
    let run = approve_at(&later, &bash_approval(), Decision::Allow, &[""], Some(1000.0));
    assert_eq!((run.result, run.calls.len()), (KeyOutcome::Closed, 0));
}

#[test]
fn second_approval_same_tool_wait_post_lost_the_allow_of_the_first_card_types_nothing() {
    // Request A opened at 1000. Hook B wrote its record at 2000, but its wait POST failed, so the dialog on screen is B's.
    let place = setup(Some(1), json!({ "state": "question", "event": "PreToolUse", "stateAtMs": 2000 }));
    let dialog = shown(&approval_panel("Bash", &ROWS));
    // Without a request time nothing is typed either.
    for (decision, at_ms) in [(Decision::Allow, Some(1000.0)), (Decision::Deny, None)] {
        let run = approve_at(&place, &bash_approval(), decision, &[&dialog], at_ms);
        assert_eq!((run.result, run.calls.len()), (KeyOutcome::Closed, 0));
    }
}

#[test]
fn the_screen_matchers_read_the_frames_of_the_panels() {
    let marked = Ask { marks: &[2], ..Ask::default() };
    let view = mcode_ask_view(&shown(&ask_panel(&[toppings()], 0, marked)), &[toppings()], 0);
    assert_eq!(view, Some(AskView::List(BTreeSet::from([2]))));
    assert_eq!(mcode_ask_view(&shown(&ask_panel(&[fruit()], 0, Ask::default())), &[fruit(), size()], 0), None);
    let ls = display("Command", "ls -la");
    let view = |label: &str, rows: &[&str], tool: &str| {
        mcode_approval_view(&shown(&approval_panel(label, rows)), &Units::from(tool), Some(&ls))
    };
    assert_eq!(view("Mcp made up tool", &ROWS, "mcp__made_up"), None);
    assert_eq!(view("Mcp made up tool", &ROWS, "mcp__made_up_tool"), Some(true));
    assert_eq!(view("Bash", &NO_ALWAYS_ROWS, "bash"), Some(false));
    assert_eq!(view("Mcp x Bash", &ROWS, "bash"), None);
}

/// Not in a baseline test: the limit of nine options, a next step whose text field is open, and the order of the checks (TRM-299, TRM-301,
/// TRM-302).
#[test]
fn ten_options_never_match_an_open_text_field_of_the_next_step_stops_and_a_dead_process_comes_before_the_state() {
    let labels: Vec<String> = (1..=10).map(|number| format!("Option {number}")).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    for (count, view) in [(9, Some(AskView::List(BTreeSet::new()))), (10, None)] {
        let asked = [question("Synthetic: which one?", &labels[..count], false)];
        let screen = shown(&ask_panel(&asked, 0, Ask::default()));
        assert_eq!(mcode_ask_view(&screen, &asked, 0), view, "{count}");
    }
    let place = setup(Some(1), json!({}));
    let (tui, asked) = (FakeAsk::new(&[fruit(), size()]), [fruit(), size()]);
    let key = |args: &[&str], input: Option<&str>| {
        tui.key(args, input);
        tui.state.lock().unwrap().text = Some(String::new());
        Ok(())
    };
    let items = [selected(&["Kiwi"]), selected(&["Huge"])];
    let run = answer_with(&place, &asked, &items, Some(1000.0), || Ok(tui.screen()), key);
    assert_eq!((run.result, run.keys()), (KeyOutcome::Unknown, vec!["send-text -- 1".to_owned()]));
    let dead = setup(Some(1), json!({ "state": "working", "agyStartTicks": "999" }));
    let run = approve_at(&dead, &bash_approval(), Decision::Allow, &[""], Some(1000.0));
    assert_eq!((run.result, run.calls.len()), (KeyOutcome::Failed, 0));
}
