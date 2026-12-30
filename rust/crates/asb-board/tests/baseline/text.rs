//! The texts and rules of the board, from the baseline tests of `test/asb_native_logic_test.py`.

#[cfg(unix)]
mod local_time;
mod net;
mod oracle;

use std::path::MAIN_SEPARATOR;
use std::sync::LazyLock;

use asb_board::logic::activity_text::{
    ACTIVITY_STATUSES, MESSAGE_PERIODS, USAGE_PERIODS, format_cost, format_count, format_share, format_tokens,
};
use asb_board::logic::chat_rules::{
    self, ChatEntry, activation_body, approval_labels, chat_body, chat_entries, chat_moved, chat_new_reply,
    chat_run_label, draft_notes, fit_chat_history, question_answers, selected_option_color,
};
use asb_board::logic::machine_text::{machine_asb_line, machine_can_update, machine_outdated};
use asb_board::logic::markdown::{
    self, Alignment, Block, ListItem, Style, code_fold_button_text, code_line_count, folded_code_text, md_blocks,
    md_inline, md_link_target,
};
use asb_board::logic::phone_text::{
    CLAUDE_HOOK_STATES, PHONE_KINDS, PhoneForm, claude_hook_text, codex_hook_text, connector_address,
    connector_subtitle, group_fingerprint, paired_phones, phone_files_text, phone_form_values, phone_status_text,
    qr_matrix,
};
use asb_board::logic::py;
use asb_board::logic::row::Row;
use asb_board::net::cli::{FEATURE_STATES, features_valid, launcher_address};
use regex::Regex;
use serde_json::{Value, json};

const NOW: f64 = 1_797_900_000_000.0;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-text.json");
    py::json_loads(&std::fs::read_to_string(file).unwrap()).unwrap()
});

/// Runs `check` for each row of a table, and fails with every row whose result differs.
fn check_rows(table: &str, rows: &[Value], check: impl Fn(&[Value]) -> Vec<(Value, Value)>) {
    assert!(!rows.is_empty(), "{table}");
    let cut = |value: &Value| py::first_chars(&value.to_string(), 1500).to_owned();
    let failures: Vec<String> = rows
        .iter()
        .flat_map(|row| {
            let results = check(row.as_array().unwrap());
            results.into_iter().filter(|(got, wanted)| got != wanted).map(move |(got, wanted)| (row, got, wanted))
        })
        .map(|(row, got, wanted)| format!("{}\n  got    {}\n  wanted {}", cut(row), cut(&got), cut(&wanted)))
        .collect();
    let first = failures[..failures.len().min(12)].join("\n");
    assert!(failures.is_empty(), "{table}: {} of {} differ\n{first}", failures.len(), rows.len());
}

fn row(value: Value) -> Row {
    let Value::Object(row) = value else { panic!("not an object") };
    row
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|item| item.as_str().unwrap().into()).collect()
}

fn bytes(value: &Value) -> Vec<u8> {
    let hex = value.as_str().unwrap();
    (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect()
}

#[test]
fn number_formats() {
    assert_eq!([format_count(1234), format_count(0)], ["1,234", "0"]);
    let costs = [Some(2148.62), Some(0.074), None].map(format_cost);
    assert_eq!(costs, ["$2,148.62", "$0.07", "Unpriced"]);
    for (value, expected) in [
        (0.0, "0"),
        (999.0, "999"),
        (1000.0, "1.0K"),
        (412_340.0, "412.3K"),
        (412_350.0, "412.4K"),
        (999_950.0, "1.0M"),
        (845_200_000.0, "845.2M"),
        (999_950_000.0, "1.00B"),
        (1_940_000_000.0, "1.94B"),
        (1_945_000_000.0, "1.95B"),
    ] {
        assert_eq!(format_tokens(value).unwrap(), expected);
    }
    assert_eq!([0.384, 0.0, 1.0].map(format_share), ["38.4%", "0.0%", "100.0%"]);
}

fn android_source(files: &[&str]) -> String {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../android/app/src/main/java/local/asb/companion/ui/");
    files.iter().map(|file| std::fs::read_to_string(format!("{folder}{file}")).unwrap()).collect()
}

#[test]
fn remote_chat_android_constants() {
    let android = android_source(&["ChatScreen.kt", "Composer.kt", "QuestionCard.kt", "ApprovalCard.kt"]);
    let constant = |name: &str| {
        let pattern = Regex::new(&format!(r"const val {name} = (.+)")).unwrap();
        let literal = pattern.captures(&android).unwrap()[1].trim_end().to_owned();
        match literal.strip_prefix('"') {
            Some(text) => text.strip_suffix('"').unwrap().to_owned(),
            None => literal.trim_end_matches('L').replace('_', ""),
        }
    };
    for (name, text) in [
        ("CHAT_NONE", chat_rules::CHAT_NONE),
        ("CHAT_FAILED", chat_rules::CHAT_FAILED),
        ("CHAT_REFRESH_FAILED", chat_rules::CHAT_REFRESH_FAILED),
        ("CHAT_EMPTY", chat_rules::CHAT_EMPTY),
        ("CHAT_OLDER", chat_rules::CHAT_OLDER),
        ("CHAT_TURN_CUT", chat_rules::CHAT_TURN_CUT),
        ("SEND_ONLY_NOTE", chat_rules::SEND_ONLY_NOTE),
        ("DRAFT_CUT_NOTICE", chat_rules::DRAFT_CUT_NOTICE),
        ("MESSAGE_SENT", chat_rules::MESSAGE_SENT),
        ("MESSAGE_SENT_WORKING", chat_rules::MESSAGE_SENT_WORKING),
        ("MESSAGE_SENT_AT_PROMPT", chat_rules::MESSAGE_SENT_AT_PROMPT),
        ("MESSAGE_FAILED", chat_rules::MESSAGE_FAILED),
        ("MESSAGE_REFUSED_NOT_LIVE", chat_rules::MESSAGE_REFUSED_NOT_LIVE),
        ("MESSAGE_SENDING", chat_rules::MESSAGE_SENDING),
        ("JUMP_TO_LATEST", chat_rules::JUMP_TO_LATEST),
        ("JUMP_TO_LATEST_NEW_REPLY", chat_rules::JUMP_TO_LATEST_NEW_REPLY),
    ] {
        assert_eq!(constant(name), text, "{name}");
    }
    for (name, number) in [
        ("CHAT_POLL_MS", chat_rules::CHAT_POLL_MS as usize),
        ("CHAT_POLL_FAST_MS", chat_rules::CHAT_POLL_FAST_MS as usize),
        ("CHAT_HISTORY_LIMIT", chat_rules::CHAT_HISTORY_LIMIT),
        ("MESSAGE_LIMIT", chat_rules::MESSAGE_LIMIT),
        ("AGY_MESSAGE_LIMIT", chat_rules::AGY_MESSAGE_LIMIT),
        ("DRAFT_LIMIT", chat_rules::DRAFT_LIMIT),
        ("OTHER_LIMIT", chat_rules::OTHER_LIMIT),
        ("NEXT_STEP_OTHER_LIMIT", chat_rules::NEXT_STEP_OTHER_LIMIT),
        ("NOTE_LIMIT", chat_rules::NOTE_LIMIT),
    ] {
        assert_eq!(constant(name), number.to_string(), "{name}");
    }
    let notes = |count, limit| draft_notes(count, limit);
    let pair = |counter: &str, warning: &str| (counter.to_owned(), warning.to_owned());
    assert_eq!(notes(3599, 4000), pair("", ""));
    assert_eq!(notes(3600, 4000), pair("3,600 / 4,000", ""));
    assert_eq!(notes(4000, 4000), pair("4,000 / 4,000 · Limit reached", ""));
    assert_eq!(notes(4001, 4000), pair("4,001 / 4,000", "Shorten to 4,000 characters to send."));
}

/// The engine sends or takes these words.
#[test]
fn the_board_knows_the_words_of_the_engine() {
    fn keys<const N: usize>(table: [(&str, &str); N]) -> [String; N] {
        table.map(|(key, _)| key.into())
    }
    assert_eq!(ACTIVITY_STATUSES, ["accepted", "written", "held", "not-sent", "unknown"]);
    assert_eq!(keys(MESSAGE_PERIODS), ["24h", "7d", "30d"]);
    assert_eq!(keys(USAGE_PERIODS), ["24h", "7d", "30d", "90d", "all"]);
    assert_eq!(keys(PHONE_KINDS), ["lan", "zerotier", "tailscale"]);
    assert_eq!(keys(FEATURE_STATES), ["on", "partial", "off", "unavailable"]);
    assert_eq!(chat_rules::HOOK_CLOSED_TEXTS, ["This question is closed.", "This request is closed."]);
    let states =
        ["installed", "installed (questions only)", "not installed", "other launcher", "invalid settings", "not found"];
    assert_eq!(CLAUDE_HOOK_STATES, states);
}

#[test]
fn chat_markdown_blocks() {
    let android = android_source(&["ChatMarkdown.kt"]);
    let number = |pattern: &str| Regex::new(pattern).unwrap().captures(&android).unwrap()[1].to_owned();
    let threshold = number(r"const val CODE_FOLD_THRESHOLD = (\d+)");
    let preview = number(r"const val CODE_FOLD_PREVIEW = (\d+)");
    let folds = [markdown::CODE_FOLD_THRESHOLD, markdown::CODE_FOLD_PREVIEW].map(|count| count.to_string());
    assert_eq!([threshold, preview], folds);
    let sizes = number(r"listOf\(([\d, ]+)\)\[level");
    let sizes: Vec<i32> = sizes.split(',').map(|size| size.trim().parse().unwrap()).collect();
    assert_eq!(sizes, markdown::MD_HEADING_PX);

    let paragraph = |text: &str| Block::Paragraph(text.into());
    let code = |info: &str, code: &str| Block::Code { info: info.into(), code: code.into() };
    let text = "## Plan ##\n#Not a heading\nFirst line\nsecond line\n\n```py\nx < 1\n```\n~~~\nopen fence";
    let wanted = [
        Block::Heading { level: 2, text: "Plan".into() },
        paragraph("#Not a heading\nFirst line\nsecond line"),
        code("py", "x < 1"),
        code("", "open fence"),
    ];
    assert_eq!(md_blocks(text, 0), wanted);
    let text = "- one\n  * [x] done\n      + [ ] deep\n        - deeper\n12) twelve\n-nope\n\n> quote\n>> inner\n***\n\
                | a | b | c |\n|:--|--:|:-:|\n| 1 | 2 \\| x |\n| only |\n- list";
    let item =
        |depth, marker: &str, task, text: &str| ListItem { depth, marker: marker.into(), task, text: text.into() };
    let cells = |cells: [&str; 3]| cells.map(str::to_owned).to_vec();
    let wanted = [
        Block::Items(vec![
            item(0, "-", None, "one"),
            item(1, "*", Some(true), "done"),
            item(3, "+", Some(false), "deep"),
            item(3, "-", None, "deeper"),
            item(0, "12)", None, "twelve"),
        ]),
        paragraph("-nope"),
        Block::Quote(vec![paragraph("quote"), Block::Quote(vec![paragraph("inner")])]),
        Block::Rule,
        Block::Table {
            headers: cells(["a", "b", "c"]),
            alignments: vec![Alignment::Start, Alignment::End, Alignment::Center],
            rows: vec![cells(["1", "2 | x", ""]), cells(["only", "", ""])],
        },
        Block::Items(vec![item(0, "-", None, "list")]),
    ];
    assert_eq!(md_blocks(text, 0), wanted);
    assert_eq!(md_blocks("| a | b |\n|---|\nrow", 0), [paragraph("| a | b |\n|---|\nrow")]);
    let mut nested = md_blocks(&(">".repeat(20) + " deep"), 0);
    for _ in 0..=markdown::MD_MAX_QUOTE_DEPTH {
        let Some(Block::Quote(inner)) = nested.pop() else { panic!("{nested:?}") };
        nested = inner;
    }
    assert_eq!(nested, [paragraph(&(">".repeat(11) + " deep"))]);
    assert_eq!(md_blocks("", 0), []);
}

/// The text, the styles, and the destination of a span.
type StyledText = (String, &'static [Style], Option<String>);

/// The text of a run and its spans.
fn kinds(text: &str) -> (String, Vec<StyledText>) {
    let inline = md_inline(text, 0);
    let spans = inline.spans.iter().map(|span| {
        let text = inline.text[span.start..span.end].to_owned();
        (text, span.styles, span.href.clone())
    });
    (inline.text.clone(), spans.collect())
}

#[test]
fn chat_markdown_inline() {
    const BOLD: &[Style] = &[Style::Bold];
    const ITALIC: &[Style] = &[Style::Italic];
    const CODE: &[Style] = &[Style::Code];
    const LINK: &[Style] = &[Style::Link];
    let check = |text: &str, plain: &str, spans: &[(&str, &'static [Style], Option<&str>)]| {
        let spans = spans.iter().map(|(text, styles, href)| ((*text).to_owned(), *styles, href.map(str::to_owned)));
        assert_eq!(kinds(text), (plain.to_owned(), spans.collect()));
    };
    check(
        "**bold** *it* _it_ ~~gone~~ ***both*** __strong__",
        "bold it it gone both strong",
        &[
            ("bold", BOLD, None),
            ("it", ITALIC, None),
            ("it", ITALIC, None),
            ("gone", &[Style::Strike], None),
            ("both", &[Style::Bold, Style::Italic], None),
            ("strong", BOLD, None),
        ],
    );
    check("snake_case_name a__b__c `` x", "snake_case_name a__b__c `` x", &[]);
    check("` a ` `**no**` \\*lit\\*", "a **no** *lit*", &[("a", CODE, None), ("**no**", CODE, None)]);
    check("**a *b* c**", "a b c", &[("b", ITALIC, None), ("a b c", BOLD, None)]);
    let site = "https://example.test";
    check(
        "[site](https://example.test/a b) ![logo](x.png) <https://example.test> <b>&<span>",
        "site [logo] https://example.test <b>&<span>",
        &[("site", LINK, Some("https://example.test/a")), (site, LINK, Some(site))],
    );
    let mail = "mailto:a@example.test";
    let links = &[("a", LINK, Some("javascript:x")), (mail, LINK, Some(mail))];
    check("[a](javascript:x) <mailto:a@example.test>", "a mailto:a@example.test", links);
    for href in [site, "HTTP://example.test"] {
        assert_eq!(md_link_target(Some(href)), Some(href));
    }
    for href in [Some("javascript:x"), Some(mail), Some("file:///etc"), Some(""), None] {
        assert_eq!(md_link_target(href), None);
    }
    for text in ["*".repeat(5000), "<".repeat(3000) + ">"] {
        assert_eq!(md_inline(&text, 0).text, text);
    }
    let lines = |count: usize| (0..count).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    let code = lines(30);
    assert_eq!([code_line_count(&code), code_line_count("")], [30, 0]);
    assert_eq!(folded_code_text(&code, false), lines(markdown::CODE_FOLD_PREVIEW));
    assert_eq!(folded_code_text(&code, true), code);
    let short = "a\n".repeat(markdown::CODE_FOLD_THRESHOLD - 1) + "a";
    assert_eq!(folded_code_text(&short, false), short);
    let buttons = [code_fold_button_text(30, false), code_fold_button_text(30, true)];
    assert_eq!(buttons, ["Show all 30 lines", "Show fewer lines"]);
}

#[test]
fn remote_chat_history_and_runs() {
    let turns: Vec<Value> =
        (0..=chat_rules::CHAT_HISTORY_LIMIT).map(|i| json!({ "role": "assistant", "text": i.to_string() })).collect();
    let tools = [
        json!({ "role": "tool", "state": "failed" }),
        json!({ "role": "tool", "state": "stopped" }),
        json!({ "role": "tool", "more": 3 }),
    ];
    assert_eq!(chat_run_label(&tools), "5 tool calls, 1 failed, 1 stopped");
    let mixed = [&turns[..1], &tools, &turns[1..2]].concat();
    let entries =
        [ChatEntry::Turn(turns[0].clone()), ChatEntry::Tools(tools.to_vec()), ChatEntry::Turn(turns[1].clone())];
    assert_eq!(chat_entries(&mixed), entries);
    assert_eq!(chat_moved(&turns[..30], &turns[2..32]), &turns[..2]);
    let (old, new) = turns.split_at(chat_rules::CHAT_HISTORY_LIMIT - 29);
    let fitted = fit_chat_history(old, new, Some("cursor"), false);
    assert_eq!(fitted, (&old[1..], None, true));
    let last = &turns[chat_rules::CHAT_HISTORY_LIMIT..];
    assert!(!chat_new_reply(&turns, &[last, &tools, &[json!({ "role": "peer", "fromPhone": true })]].concat()));
    assert!(chat_new_reply(&turns, &[last, &[json!({ "role": "peer" })]].concat()));
}

#[test]
fn remote_chat_body_cuts_only_the_owner_line() {
    let body = |text: &str, from_phone: Option<bool>| {
        let mut turn = row(json!({ "role": "peer", "text": text }));
        turn.extend(from_phone.map(|from_phone| ("fromPhone".to_owned(), from_phone.into())));
        chat_body(&turn).to_owned()
    };
    let labeled = "[Sent from the owner's phone (Pixel) through ASB.]\nHello";
    assert_eq!(body("One line", Some(true)), "One line");
    assert_eq!(body("First\nSecond", Some(true)), "First\nSecond");
    assert_eq!(body(labeled, Some(true)), "Hello");
    assert_eq!(body(labeled, None), labeled);
}

#[test]
fn question_answers_follow_the_android_rules() {
    let question = row(json!({ "requestId": "a".repeat(32), "questions": [
        { "question": "Q1", "multiSelect": true, "options": [{ "label": "A" }, { "label": "B" }] },
        { "question": "Q2", "options": [{ "label": "C" }] },
        { "question": "Q3", "allowOther": false, "options": [{ "label": "D" }] }
    ] }));
    let answer = |selected: Value, other: Value| {
        let selected: Vec<Vec<String>> = selected.as_array().unwrap().iter().map(strings).collect();
        question_answers(&question, &selected, &strings(&other)).map(Value::from)
    };
    let all = json!([{ "selected": ["A", "B"] }, { "selected": ["C"] }, { "selected": ["D"] }]);
    assert_eq!(answer(json!([["A", "B"], ["C"], ["D"]]), json!(["", "", ""])), Some(all));
    // Multi select: Other alone answers; single select: one of a choice or the text; no Other where it is off.
    let own = json!([{ "selected": [], "other": "xy" }, { "selected": [], "other": "own" }, { "selected": ["D"] }]);
    assert_eq!(answer(json!([[], [], ["D"]]), json!(["x\u{7}y", "own", "ignored"])), Some(own));
    assert_eq!(answer(json!([["A"], ["C"], ["D"]]), json!(["", "also", ""])), None);
    assert_eq!(answer(json!([["A"], [], ["D"]]), json!(["", "   ", ""])), None);
    assert_eq!(answer(json!([["A"], ["C"], []]), json!(["", "", "text"])), None);
    let approval = row(json!({ "kind": "tool", "allowLabel": "Always allow matching actions" }));
    assert_eq!(approval_labels(&approval), ("Deny", "Always allow matching actions"));
    // Black has the luminance 0, and a gray of this color the one of its channel.
    let color = selected_option_color("#000000", "#ffffff", 1.7);
    let channel = f64::from(u8::from_str_radix(&color[1..3], 16).unwrap()) / 255.0;
    let contrast = (((channel + 0.055) / 1.055).powf(2.4) + 0.05) / 0.05;
    assert!((1.7..1.8).contains(&contrast), "{color} {contrast}");
}

fn account(changes: Value) -> Row {
    let mut account =
        row(json!({ "label": "work", "app": "chatgpt", "appName": "ChatGPT", "title": "Work", "message": true,
        "deviceId": "2", "deviceMissing": false, "lastRequestAtMs": 0, "requestCount": 0, "lastClient": null,
        "clientMismatch": false }));
    account.extend(row(changes));
    account
}

#[test]
fn the_subtitle_says_the_last_request_the_wait_the_missing_device_and_the_client_mismatch() {
    let used = |changes: Value| {
        let mut account = account(json!({ "lastRequestAtMs": NOW - 120_000.0, "requestCount": 3 }));
        account.extend(row(changes));
        connector_subtitle(&account, NOW)
    };
    let mismatch =
        "Requests come from claude-ai, which is not ChatGPT. This account may use the URL of another account.";
    let missing = "Label work · Its device was removed. Remove this account or pair it again.";
    let known = "Label work · Last request 2m ago · 3 requests";
    assert_eq!(used(json!({})), known);
    assert_eq!(used(json!({ "lastClient": "claude-ai" })), format!("{known} · claude-ai"));
    let other = json!({ "lastClient": "claude-ai", "clientMismatch": true });
    assert_eq!(used(other), format!("{known} · claude-ai\n{mismatch}"));
    let removed = json!({ "lastClient": "claude-ai", "clientMismatch": true, "deviceMissing": true });
    assert_eq!(used(removed), format!("{missing}\n{mismatch}"));
    let waiting = "Label work · Waiting for the first request from Work";
    assert_eq!(connector_subtitle(&account(json!({})), NOW), waiting);
    assert_eq!(connector_subtitle(&account(json!({ "deviceMissing": true })), NOW), missing);
}

#[test]
fn the_public_address_shows_its_source_or_not_set() {
    let address =
        |url: Value, source: Value| connector_address(&row(json!({ "publicUrl": url, "publicUrlSource": source })));
    for source in ["detected", "saved"] {
        let shown = format!("https://pc.example.net ({source})");
        assert_eq!(address("https://pc.example.net".into(), source.into()), shown);
    }
    assert_eq!(address("https://pc.example.net".into(), Value::Null), "https://pc.example.net");
    assert_eq!(address(Value::Null, Value::Null), "Not set");
}

#[test]
fn the_phones_list_leaves_out_the_devices_of_accounts() {
    let devices = |names: &[String]| names.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>();
    let named = |count| format!("Claude connector ({})", "x".repeat(count));
    let phones = devices(&["Pixel".into(), "Claude connector (Work)".into(), named(33)]);
    let accounts = devices(&["Claude connector".into(), "Claude connector (work-1)".into(), named(32)]);
    let all = [phones.clone(), accounts].concat();
    assert_eq!(json!(paired_phones(&all)), Value::from(phones));
}

#[test]
fn only_a_list_of_features_with_all_fields_is_valid() {
    let feature = |changes: Value| {
        let mut feature =
            row(json!({ "id": "panel", "name": "Top-bar panel", "state": "off", "detail": "Not installed.",
            "page": null, "switch": true }));
        feature.extend(row(changes));
        Value::from(feature)
    };
    let valid = |reply: Value| features_valid(&reply);
    let phone = feature(json!({ "id": "phone", "state": "partial", "page": "phone", "switch": false }));
    assert!(valid(json!({ "features": [feature(json!({})), phone] })));
    assert!(valid(json!({ "features": [], "more": 1 })));
    let mut incomplete = row(feature(json!({})));
    incomplete.remove("page");
    for features in [
        json!(null),
        json!({}),
        json!([1]),
        json!([incomplete]),
        json!([feature(json!({ "state": "maybe" }))]),
        json!([feature(json!({ "state": ["on"] }))]),
        json!([feature(json!({ "switch": 1 }))]),
        json!([feature(json!({ "page": 3 }))]),
        json!([feature(json!({ "detail": null }))]),
        json!([feature(json!({})), feature(json!({ "name": 2 }))]),
        json!([feature(json!({})), feature(json!({}))]),
    ] {
        assert!(!valid(json!({ "features": features })), "{features}");
    }
    for reply in [json!(null), json!([]), json!({})] {
        assert!(!valid(reply));
    }
}

fn phone_status(changes: Value) -> Row {
    let mut status = row(json!({ "enabled": true, "bindAddresses": ["192.168.50.4"], "port": 4630,
        "addresses": [{ "address": "192.168.50.4", "interface": "enp0s1", "kind": "lan" }],
        "listening": [{ "kind": "lan", "address": "192.168.50.4" }], "running": true, "error": "", "warning": "",
        "fingerprint": "abcd".repeat(16), "devices": [], "pairing": { "expiresAtMs": 0 } }));
    status.extend(row(changes));
    status
}

#[test]
fn phone_helpers_cover_off_starting_running_error_and_fingerprint() {
    assert_eq!(group_fingerprint(&"abcd".repeat(16)), ["abcd"; 16].join(" "));
    assert_eq!(group_fingerprint(""), "");
    let text = |changes| phone_status_text(&phone_status(changes));
    assert_eq!(text(json!({})), "Running at https://192.168.50.4:4630 (Home network)");
    assert_eq!(text(json!({ "enabled": false, "running": false })), "Phone access is off.");
    assert!(text(json!({ "running": false })).contains("Apply the settings"));
    let error = "Choose a private address.";
    assert_eq!(text(json!({ "running": false, "error": error })), error);
    let missing = "The phone address 10.147.17.4 is not on this PC now. ASB listens on it when it appears.";
    let listening =
        json!([{ "kind": "lan", "address": "192.168.50.4" }, { "kind": "tailscale", "address": "100.101.102.103" }]);
    let running = "Running at https://192.168.50.4:4631 (Home network), https://100.101.102.103:4631 (Tailscale)";
    let status = json!({ "port": 4631, "error": missing, "listening": listening });
    assert_eq!(text(status), format!("{running}\n{missing}"));
}

/// The texts. The controls of the editor belong to its page.
#[test]
fn phone_files_text_and_editor_controls() {
    let text = |count: u64, bytes: u64| phone_files_text(&json!({ "count": count, "bytes": bytes }));
    assert_eq!(text(0, 0), "No files (0 B)");
    assert_eq!(text(1, 512), "1 file (512 B)");
    assert_eq!(text(2, 4096), "2 files (4 KB)");
    assert_eq!(text(3, 2 * 1024 * 1024 + 512 * 1024), "3 files (2.5 MB)");
    for bad in [
        json!(null),
        json!({}),
        json!({ "count": -1, "bytes": 0 }),
        json!({ "count": true, "bytes": 0 }),
        json!({ "count": 1, "bytes": "5" }),
    ] {
        assert_eq!(phone_files_text(&bad), "");
    }
}

/// The values of real codes are in the table `qr` of the oracle.
#[test]
fn qr_helper_builds_the_expected_matrix_or_returns_none_without_qrcode() {
    let matrix = qr_matrix("asb://pair?v=1");
    assert_eq!(matrix.is_none(), cfg!(windows));
    let Some(matrix) = matrix else { return };
    // Version 1 has 21 modules, and the border 4 at each side.
    assert_eq!((matrix.len(), matrix[0].len()), (29, 29));
    assert!(matrix[..4].iter().flatten().all(|dark| !dark));
    assert!(matrix[4][4..11].iter().all(|dark| *dark));
}

#[test]
fn phone_form_values_keep_unsaved_edits_and_else_follow_the_server() {
    let both = ["192.168.50.4", "10.147.17.4"];
    let form = |port, addresses: &[&str], switches: [bool; 4]| PhoneForm {
        enabled: true,
        port,
        addresses: addresses.iter().map(|address| (*address).to_owned()).collect(),
        send_text: switches[0],
        answer: switches[1],
        approve: switches[2],
        message: switches[3],
    };
    let (yes, no) = (true, false);
    let status = phone_status(json!({ "port": 4631, "bindAddresses": both }));
    let server = form(4631, &both, [no; 4]);
    let values = |loaded: &PhoneForm, form: &PhoneForm| phone_form_values(Some(loaded), Some(form), &status);
    let empty = PhoneForm { enabled: false, ..form(4630, &[], [no; 4]) };
    assert_eq!(phone_form_values(None, Some(&empty), &status), server);
    let loaded = form(4630, &both, [no; 4]);
    assert_eq!(values(&form(4630, &["10.147.17.4", "192.168.50.4"], [no; 4]), &loaded), server);
    let edited = form(4632, &["192.168.50.4"], [no; 4]);
    assert_eq!(values(&loaded, &edited), edited);
    // A status without sendText, message, answer, or approve loads off; a changed switch alone is an unsaved edit.
    for (before, after) in [
        ([no; 4], [yes, no, no, no]),
        ([yes, no, no, no], [yes, no, no, yes]),
        ([yes, no, no, no], [yes, yes, no, no]),
        ([yes, yes, no, no], [yes, yes, yes, no]),
    ] {
        let edited = form(4630, &both, after);
        assert_eq!(values(&form(4630, &both, before), &edited), edited);
    }
    let switches = |changes| {
        let values = phone_form_values(None, None, &phone_status(changes));
        [values.send_text, values.answer, values.approve, values.message]
    };
    assert_eq!(switches(json!({ "sendText": true })), [yes, no, no, no]);
    assert_eq!(switches(json!({ "sendText": true, "message": true })), [yes, no, no, yes]);
    assert_eq!(switches(json!({ "sendText": true, "answer": true })), [yes, yes, no, no]);
    assert_eq!(switches(json!({ "sendText": true, "answer": true, "approve": true })), [yes, yes, yes, no]);
}

#[test]
fn claude_hook_text_names_the_questions_only_entry() {
    let home = "/home/made-up";
    let below = |folder: &str| format!("{home}{MAIN_SEPARATOR}{folder}");
    let items = json!([{ "dir": below(".claude"), "state": "installed (questions only)" },
        { "dir": below("b"), "state": "installed" }]);
    assert!(CLAUDE_HOOK_STATES.contains(&"installed (questions only)"));
    let lines = "Claude Code hook (~/.claude): questions only (run asb agent claude-hook install for approvals)\n\
                 Claude Code hook (~/b): installed";
    assert_eq!(claude_hook_text(Some(&items), home).replace(MAIN_SEPARATOR, "/"), lines);
}

#[test]
fn codex_hook_text_names_each_home_and_omits_absent_items() {
    let home = "/home/made-up";
    let below = |folder: &str| format!("{home}{MAIN_SEPARATOR}{folder}");
    let items = json!([{ "dir": below("codex"), "state": "installed" }, { "dir": home, "state": "not installed" },
        { "dir": "/srv/codex", "state": "other launcher" }, { "dir": below("bad"), "state": [] },
        { "dir": "bad", "state": "made-up" }, null]);
    let lines = "Codex hook (~/codex): phone first (with Approve requests from phones on)\n\
                 Codex hook (~): not installed (run asb agent codex-hook install)\n\
                 Codex hook (/srv/codex): other launcher";
    assert_eq!(codex_hook_text(Some(&items), home).replace(MAIN_SEPARATOR, "/"), lines);
    assert_eq!([codex_hook_text(None, home), codex_hook_text(Some(&json!([])), home)], ["", ""]);
}

fn changed(base: &Value, changes: Value) -> Row {
    let mut result = row(base.clone());
    result.extend(row(changes));
    result
}

#[test]
fn machine_outdated_only_for_older_asb_or_bridge_update() {
    let build = "b".repeat(40);
    let own = json!({ "isSelf": true, "asbVersion": "1.15.0", "asbBuild": "a".repeat(40), "asbBuildAtMs": 2000 });
    let own_row = row(own.clone());
    let other = Value::from(changed(&own, json!({ "isSelf": false })));
    for (change, is_outdated) in [
        (json!({}), false),
        (json!({ "asbVersion": "1.14.0" }), true),
        (json!({ "asbBuild": build, "asbBuildAtMs": 1000 }), true),
        (json!({ "asbVersion": "1.16.0" }), false),
        (json!({ "asbBuild": "" }), false),
        (json!({ "asbBuild": build }), false),
        (json!({ "asbVersion": "" }), false),
    ] {
        assert_eq!(machine_outdated(&changed(&other, change), &own_row, &[], None), is_outdated);
    }
    for change in [json!({ "asbVersion": "1.16.0" }), json!({ "asbBuild": build, "asbBuildAtMs": 3000 })] {
        for is_online in [true, false] {
            let mut newer = changed(&other, change.clone());
            newer.insert("online".into(), is_online.into());
            assert_eq!(machine_outdated(&own_row, &own_row, &[newer.into()], None), is_online);
        }
    }
    for state in ["not-installed", "current", "update", "unknown"] {
        let bridge = row(json!({ "apps": [{ "state": state }] }));
        for machine in [&own, &other] {
            let machine = row(machine.clone());
            assert_eq!(machine_outdated(&machine, &own_row, &[], Some(&bridge)), state == "update");
        }
    }
}

#[test]
fn machine_asb_line_shows_versions_offline_and_the_update_state() {
    let own = json!({ "isSelf": true, "asbVersion": "1.26.0", "asbBuild": "a".repeat(40), "asbBuildAtMs": 2000 });
    let member = json!({ "isSelf": false, "online": true, "asbVersion": "1.26.0", "asbBuild": "dd6bd05".to_owned() + &"0".repeat(33),
        "asbBuildAtMs": 1000 });
    let running = json!({ "state": "running", "error": "" });
    let failed = json!({ "state": "failed", "error": "The update did not finish." });
    let own_row = row(own.clone());
    for (change, line) in [
        (json!({}), "ASB 1.26.0 · dd6bd05 · older build than this machine"),
        (json!({ "update": { "state": "idle", "error": "" } }), "ASB 1.26.0 · dd6bd05 · older build than this machine"),
        (json!({ "online": false }), "ASB 1.26.0 · dd6bd05 · older build than this machine · when last online"),
        (
            json!({ "online": false, "asbBuild": "", "asbVersion": "1.25.0" }),
            "ASB 1.25.0 · older than this machine · when last online",
        ),
        (json!({ "update": running }), "ASB 1.26.0 · dd6bd05 · older build than this machine · updating…"),
        (
            json!({ "online": false, "update": running }),
            "ASB 1.26.0 · dd6bd05 · older build than this machine · when last online · updating…",
        ),
        (
            json!({ "update": failed }),
            "ASB 1.26.0 · dd6bd05 · older build than this machine\nUpdate failed: The update did not finish.",
        ),
        (
            json!({ "online": false, "update": failed }),
            "ASB 1.26.0 · dd6bd05 · older build than this machine · when last online\nUpdate failed: The update did not finish.",
        ),
        (json!({ "asbVersion": "" }), "ASB: not known yet"),
        (json!({ "asbVersion": "", "online": false }), "ASB: not known while offline"),
        (json!({ "asbVersion": "", "online": false, "update": running }), "ASB: not known while offline · updating…"),
    ] {
        assert_eq!(machine_asb_line(&changed(&member, change), &own_row), line);
    }
    let own_line = |change| machine_asb_line(&changed(&own, change), &own_row);
    assert_eq!(own_line(json!({})), "ASB 1.26.0 · aaaaaaa");
    assert_eq!(own_line(json!({ "update": running })), "ASB 1.26.0 · aaaaaaa · updating…");
    let line = "ASB 1.26.0 · aaaaaaa\nUpdate failed: The update did not finish.";
    assert_eq!(own_line(json!({ "update": failed })), line);
}

#[test]
fn machine_update_button_needs_an_online_older_machine_that_can_update() {
    let running = json!({ "state": "running", "error": "" });
    let own = json!({ "isSelf": true, "online": true, "canUpdate": true, "update": { "state": "idle", "error": "" },
        "asbVersion": "1.26.0", "asbBuild": "a".repeat(40), "asbBuildAtMs": 2000 });
    let own_row = row(own.clone());
    let older = Value::from(changed(&own, json!({ "isSelf": false, "asbVersion": "1.25.0" })));
    for (change, is_shown) in [
        (json!({}), true),
        (json!({ "update": { "state": "failed", "error": "Text." } }), true),
        (json!({ "asbVersion": "1.26.0", "asbBuild": "b".repeat(40), "asbBuildAtMs": 1000 }), true),
        (json!({ "online": false }), false),
        (json!({ "canUpdate": false }), false),
        (json!({ "update": running }), false),
        (json!({ "asbVersion": "1.26.0" }), false),
        (json!({ "asbVersion": "1.27.0" }), false),
        (json!({ "asbVersion": "" }), false),
    ] {
        let member = changed(&older, change.clone());
        let members = [own.clone(), member.clone().into()];
        assert_eq!(machine_can_update(&member, &own_row, &members), is_shown, "{change}");
    }
    // This machine: another online machine must have a newer ASB.
    let newer = Value::from(changed(&older, json!({ "asbVersion": "1.27.0" })));
    let with = |changes| Value::from(changed(&newer, changes));
    for (change, other, is_shown) in [
        (json!({}), newer.clone(), true),
        (json!({}), with(json!({ "canUpdate": false })), true),
        (json!({}), with(json!({ "online": false })), false),
        (json!({}), older.clone(), false),
        (json!({ "canUpdate": false }), newer.clone(), false),
        (json!({ "update": running }), newer.clone(), false),
    ] {
        let machine = changed(&own, change);
        let members = [machine.clone().into(), other];
        assert_eq!(machine_can_update(&machine, &machine, &members), is_shown);
    }
    // An older engine sends none of the new keys.
    let mut old = row(older);
    old.remove("canUpdate");
    old.remove("update");
    assert!(!machine_can_update(&old, &own_row, &[own, old.clone().into()]));
}

#[test]
fn the_address_line_gives_the_engine_pid_and_the_node_path_only_when_they_are_valid() {
    let line = |changes: Value| {
        let base = json!({ "url": "http://127.0.0.1:4631/", "token": "ab" });
        launcher_address((Value::from(changed(&base, changes)).to_string() + "\n").as_bytes()).unwrap()
    };
    let address = line(json!({ "pid": 4242, "node": "/opt/asb" }));
    assert_eq!((&*address.base, &*address.token), ("http://127.0.0.1:4631", "ab"));
    assert_eq!((address.pid, address.program.as_deref()), (Some(4242), Some("/opt/asb")));
    // A line of an older launcher has neither: the board then reads later address lines as before.
    let address = line(json!({}));
    assert_eq!((address.pid, address.program), (None, None));
    for pid in [json!(0), json!(-3), json!(1.5), json!("4242"), json!(true), json!(null)] {
        let address = line(json!({ "pid": pid, "node": "/opt/asb" }));
        assert_eq!((address.pid, address.program.as_deref()), (None, Some("/opt/asb")), "{pid}");
    }
    for node in [json!(""), json!(7), json!(null), json!(["/opt/asb"])] {
        let address = line(json!({ "pid": 4242, "node": node }));
        assert_eq!((address.pid, address.program), (Some(4242), None), "{node}");
    }
}

/// The rules for the token. The kind of the display belongs to the window.
#[test]
fn activation_body_takes_a_wayland_token_only() {
    let token = "asb_1a2B-3c4D:5e6F";
    let body = |token, via| activation_body(token, via).map(|body| String::from_utf8(body).unwrap());
    assert_eq!(body(Some(token), None), Some(format!(r#"{{"activationToken": "{token}"}}"#)));
    let both = body(Some(token), Some("cli")).unwrap();
    assert_eq!(py::json_loads(&both), Ok(json!({ "activationToken": token, "via": "cli" })));
    for token in [None, Some(""), Some("has space"), Some(&*"x".repeat(257)), Some("bad\u{7}token")] {
        assert_eq!(body(token, None), None);
    }
}
