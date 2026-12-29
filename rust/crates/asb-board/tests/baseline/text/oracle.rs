//! The texts and rules against `fixtures/board-text.json`, which `fixtures/make-board-text.py` made with the baseline board.

use asb_board::logic::activity_text::{self as activity, AxisLayout, Buckets};
use asb_board::logic::chat_rules::{self as chat, AnswerOutcome, ChatEntry};
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::markdown::{self, Alignment, Block, Style};
use asb_board::logic::row::{BadReply, Row};
use asb_board::logic::{machine_text as machine, phone_text as phone, py};
use asb_board::net::{cli, request};
use serde_json::{Value, json};

use super::{VALUES, check_rows, row, strings};

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn float(value: &Value) -> f64 {
    py::float_of(value).unwrap()
}

fn size(value: &Value) -> usize {
    value.as_u64().unwrap() as usize
}

fn yes(value: &Value) -> bool {
    value.as_bool().unwrap()
}

/// The result in the form of the generator.
fn result<T: Into<Value>>(result: Result<T, BadReply>) -> Value {
    result.map_or_else(|error| json!({ "raised": error.to_string() }), T::into)
}

fn form(value: &Value) -> Option<phone::PhoneForm> {
    let values = value.as_array()?;
    Some(phone::PhoneForm {
        enabled: yes(&values[0]),
        port: values[1].as_i64().unwrap(),
        addresses: strings(&values[2]),
        send_text: yes(&values[3]),
        answer: yes(&values[4]),
        approve: yes(&values[5]),
        message: yes(&values[6]),
    })
}

fn blocks(items: &[Block]) -> Value {
    let block = |item: &Block| match item {
        Block::Heading { level, text } => json!(["heading", level, text]),
        Block::Paragraph(text) => json!(["paragraph", text]),
        Block::Code { info, code } => json!(["code", info, code]),
        Block::Items(items) => {
            let items: Vec<Value> =
                items.iter().map(|item| json!([item.depth, item.marker, item.task, item.text])).collect();
            json!(["items", items])
        }
        Block::Quote(inner) => json!(["quote", blocks(inner)]),
        Block::Rule => json!(["rule"]),
        Block::Table { headers, alignments, rows } => {
            let alignment = |alignment: &Alignment| match alignment {
                Alignment::Start => "start",
                Alignment::Center => "center",
                Alignment::End => "end",
            };
            json!(["table", headers, alignments.iter().map(alignment).collect::<Vec<_>>(), rows])
        }
    };
    items.iter().map(block).collect()
}

fn inline(text: &str) -> Value {
    let inline = markdown::md_inline(text, 0);
    let style = |style: &Style| match style {
        Style::Bold => "bold",
        Style::Italic => "italic",
        Style::Strike => "strike",
        Style::Code => "code",
        Style::Link => "link",
    };
    let spans: Vec<Value> = inline
        .spans
        .iter()
        .map(|span| json!([span.start, span.end, span.styles.iter().map(style).collect::<Vec<_>>(), span.href]))
        .collect();
    json!([inline.text, spans])
}

fn outcome(outcome: AnswerOutcome) -> Value {
    match outcome {
        AnswerOutcome::Sent => json!(["sent", ""]),
        AnswerOutcome::Closed => json!(["closed", ""]),
        AnswerOutcome::Replaced => json!(["replaced", ""]),
        AnswerOutcome::Off => json!(["off", ""]),
        AnswerOutcome::Refused => json!(["refused", ""]),
        AnswerOutcome::Text(text) => json!(["text", text]),
        AnswerOutcome::Error(text) => json!(["error", text]),
    }
}

fn phone_result(name: &str, args: &[Value]) -> Option<Value> {
    let object = |index: usize| row(args[index].clone());
    Some(match name {
        "group_fingerprint" => phone::group_fingerprint(text(&args[0])).into(),
        "connector_address" => phone::connector_address(&object(0)).into(),
        "connector_subtitle" => phone::connector_subtitle(&object(0), float(&args[1])).into(),
        "paired_phones" => json!(phone::paired_phones(list(&args[0]))),
        "phone_files_size" => phone::phone_files_size(float(&args[0])).into(),
        "phone_files_text" => phone::phone_files_text(&args[0]).into(),
        "phone_status_text" => phone::phone_status_text(&object(0)).into(),
        "claude_hook_text" => phone::claude_hook_text(Some(&args[0]), text(&args[1])).into(),
        "codex_hook_text" => phone::codex_hook_text(Some(&args[0]), text(&args[1])).into(),
        "phone_address_rows" => phone::phone_address_rows(list(&args[0]), &strings(&args[1]))
            .into_iter()
            .map(|row| json!({ "address": row.address, "title": row.title, "subtitle": row.subtitle }))
            .collect(),
        "phone_address_note" => phone::phone_address_note(list(&args[0])).into(),
        "phone_form_values" => {
            let values = phone::phone_form_values(form(&args[0]).as_ref(), form(&args[1]).as_ref(), &object(2));
            json!([
                values.enabled,
                values.port,
                values.addresses,
                values.send_text,
                values.answer,
                values.approve,
                values.message
            ])
        }
        "features_valid" => cli::features_valid(&args[0]).into(),
        _ => return None,
    })
}

fn machine_result(name: &str, args: &[Value]) -> Option<Value> {
    let object = |index: usize| row(args[index].clone());
    Some(match name {
        "machine_status_text" => machine::machine_status_text(&object(0), float(&args[1])).into(),
        "machine_member_subtitle" => machine::machine_member_subtitle(&object(0), float(&args[1])).into(),
        "machine_addresses_text" => machine::machine_addresses_text(&object(0)).into(),
        "machine_asb_relation" => machine::machine_asb_relation(&object(0), &object(1)).into(),
        "machine_updating" => machine::machine_updating(&object(0)).into(),
        "machine_asb_line" => machine::machine_asb_line(&object(0), &object(1)).into(),
        "machine_outdated" => {
            machine::machine_outdated(&object(0), &object(1), list(&args[2]), args[3].as_object()).into()
        }
        "machine_can_update" => machine::machine_can_update(&object(0), &object(1), list(&args[2])).into(),
        "machine_phones_text" => machine::machine_phones_text(list(&args[0])).into(),
        "machines_view" => {
            let view = machine::machines_view(&object(0));
            json!({ "off": view.off, "grouped": view.grouped, "others": view.others, "add": view.add, "join": view.join,
                "join_visible": view.join_visible, "leave_visible": view.leave_visible })
        }
        "machine_names_text" => machine::machine_names_text(&strings(&args[0])).into(),
        "machine_confirm_body" => machine::machine_confirm_body(&strings(&args[0]), text(&args[1])).into(),
        "join_link_summary" => machine::join_link_summary(text(&args[0]))
            .map(|link| json!({ "name": link.name, "fingerprint": link.fingerprint }))
            .into(),
        "machine_invite_text" => result(machine::machine_invite_text(float(&args[0]))),
        _ => return None,
    })
}

fn buckets(value: &Value) -> Buckets {
    Buckets::of_reply(&row(value.clone()))
}

fn activity_result(name: &str, args: &[Value]) -> Option<Value> {
    Some(match name {
        "format_count" => activity::format_count(args[0].clone()).into(),
        "format_cost" => activity::format_cost(py::float_of(&args[0])).into(),
        "format_tokens" => result(activity::format_tokens(float(&args[0]))),
        "format_share" => activity::format_share(float(&args[0])).into(),
        "machine_state_text" => activity::machine_state_text(args[0]["state"].as_str().unwrap_or("")).into(),
        "machine_last_report" => result(activity::machine_last_report(&row(args[0].clone()))),
        "format_clock" => result(activity::format_clock(float(&args[0]))),
        "format_day" => result(activity::format_day(float(&args[0]))),
        "day_line" => result(activity::day_line(float(&args[0]), float(&args[1]))),
        "message_time" => result(activity::message_time(float(&args[0]), float(&args[1]), text(&args[2]))),
        "usage_partial_first" => result(activity::usage_partial_first(&buckets(&args[0]))),
        "usage_first_label" => result(activity::usage_first_label(&buckets(&args[0]))),
        "usage_bucket_progress" => result(activity::usage_bucket_progress(&buckets(&args[0]), py::float_of(&args[1]))),
        "bucket_label" => result(activity::bucket_label(&buckets(&args[0]), size(&args[1]))),
        "usage_axis_labels" => {
            let centers: Vec<f64> = list(&args[1]).iter().map(float).collect();
            let layout = AxisLayout {
                centers: &centers,
                chart_width: float(&args[2]),
                step: size(&args[3]),
                ends: yes(&args[5]),
                end_gap: float(&args[6]),
            };
            let mut measure = |text: &str| float(&args[4]) * py::char_len(text) as f64;
            let labels = activity::usage_axis_labels(&buckets(&args[0]), &layout, &mut measure);
            let label = |label: activity::AxisLabel| json!([label.index, label.text, label.left]);
            result(labels.map(|labels| labels.into_iter().map(label).collect::<Value>()))
        }
        "activity_palette" => {
            let color = |key: &str| text(&args[0][key]).to_owned();
            let palette = activity::activity_palette(&ThemeColors {
                background: color("background"),
                text: color("text"),
                accent: color("accent"),
                muted: color("muted"),
                divider: color("divider"),
            });
            json!({ "win": palette.win, "rule": palette.rule, "track": palette.track, "divider": palette.divider,
                "popup": palette.popup, "float": palette.float, "text": palette.text, "dim": palette.dim,
                "accent": palette.accent, "light": palette.light, "warn": palette.warn, "bad": palette.bad })
        }
        _ => return None,
    })
}

fn chat_result(name: &str, args: &[Value]) -> Option<Value> {
    let object = |index: usize| -> Row { row(args[index].clone()) };
    Some(match name {
        "clean_other" => chat::clean_other(text(&args[0])).into(),
        "question_answers" => {
            let selected: Vec<Vec<String>> = list(&args[1]).iter().map(strings).collect();
            chat::question_answers(&object(0), &selected, &strings(&args[2])).into()
        }
        "answer_outcome" => outcome(chat::answer_outcome(args[0].as_str(), yes(&args[1]))),
        "approval_labels" => json!(chat::approval_labels(&object(0))),
        "selected_option_color" => chat::selected_option_color(text(&args[0]), text(&args[1]), float(&args[2])).into(),
        "draft_notes" => json!(chat::draft_notes(size(&args[0]), size(&args[1]))),
        "chat_moved" => json!(chat::chat_moved(list(&args[0]), list(&args[1]))),
        "chat_new_reply" => chat::chat_new_reply(list(&args[0]), list(&args[1])).into(),
        "chat_entries" => chat::chat_entries(list(&args[0]))
            .into_iter()
            .map(|entry| match entry {
                ChatEntry::Turn(turn) => turn,
                ChatEntry::Tools(run) => run.into(),
            })
            .collect(),
        "chat_run_label" => chat::chat_run_label(list(&args[0])).into(),
        "chat_mine" => chat::chat_mine(&object(0)).into(),
        "chat_body" => chat::chat_body(&object(0)).into(),
        "fit_chat_history" => fitted(args),
        "activation_body" => chat::activation_body(args[0].as_str(), args[1].as_str())
            .map(|body| String::from_utf8(body).unwrap())
            .into(),
        "md_inline" => inline(text(&args[0])),
        "md_blocks" => blocks(&markdown::md_blocks(text(&args[0]), 0)),
        "md_link_target" => markdown::md_link_target(args[0].as_str()).into(),
        "code_line_count" => markdown::code_line_count(text(&args[0])).into(),
        "folded_code_text" => markdown::folded_code_text(text(&args[0]), yes(&args[1])).into(),
        "code_fold_button_text" => markdown::code_fold_button_text(size(&args[0]), yes(&args[1])).into(),
        _ => return None,
    })
}

/// The arguments are the turns before and in the poll, whether each has a tool call after it, the cursor, and `more`.
fn fitted(args: &[Value]) -> Value {
    let turns = |count: &Value, role: &str| -> Vec<Value> {
        let turn = |index: usize| {
            let tool = yes(&args[2]).then(|| json!({ "role": "tool", "text": index.to_string() }));
            [json!({ "role": role, "text": index.to_string() })].into_iter().chain(tool)
        };
        (0..size(count)).flat_map(turn).collect()
    };
    let (prefix, latest) = (turns(&args[0], "assistant"), turns(&args[1], "user"));
    let (kept, cursor, more) = chat::fit_chat_history(&prefix, &latest, args[3].as_str(), yes(&args[4]));
    assert!(prefix.ends_with(kept));
    json!([kept.len(), cursor, more])
}

fn check_calls(tables: &Value) {
    // The functions with an error.
    const FAILING: [&str; 12] = [
        "machine_invite_text",
        "format_tokens",
        "machine_last_report",
        "format_clock",
        "format_day",
        "day_line",
        "message_time",
        "usage_partial_first",
        "usage_first_label",
        "usage_bucket_progress",
        "bucket_label",
        "usage_axis_labels",
    ];
    for (name, rows) in tables.as_object().unwrap() {
        // These folders have the separator of Linux.
        if cfg!(windows) && name.ends_with("_hook_text") {
            continue;
        }
        check_rows(name, list(rows), |row| {
            let (wanted, args) = row.split_last().unwrap();
            let results = [phone_result, machine_result, activity_result, chat_result];
            let result = results.iter().find_map(|result| result(name, args)).unwrap();
            // The baseline fails for a value of a wrong type. Here such a value reads as a missing one (T-06).
            let is_wrong_type = wanted.get("raised").is_some() && !FAILING.contains(&name.as_str());
            vec![(if is_wrong_type { wanted.clone() } else { result }, wanted.clone())]
        });
    }
}

#[test]
fn the_texts_and_rules_give_the_values_of_the_baseline() {
    check_calls(&VALUES["calls"]);
}

#[test]
fn the_fixed_texts_and_tables_are_those_of_the_baseline() {
    // Each name is a constant of its module.
    macro_rules! constants {
        ($($module:ident: $($name:ident)*;)*) => { [$($((stringify!($name), json!($module::$name)),)*)*] };
    }
    let constants = constants! {
        phone: PHONE_OVERLAY_NOTE PHONE_FILES_SUBTITLE CLAUDE_HOOK_STATES PHONE_KINDS;
        machine: MACHINE_INTRO MACHINE_ALONE MACHINE_OFF MACHINE_GROUP_LOST;
        activity: USAGE_OTHER_MAKER ACTIVITY_APPS USAGE_APPS ACTIVITY_MONTHS ACTIVITY_WEEKDAYS ACTIVITY_STATUSES MACHINE_HUES ACTIVITY_APP_LABELS ACTIVITY_APP_ICONS ACTIVITY_APP_COLORS ACTIVITY_STATUS_LABELS ACTIVITY_STATUS_COLORS ACTIVITY_STATUS_ICONS MESSAGE_PERIODS USAGE_PERIODS;
        chat: SEND_NOT_READY QUESTION_CLOSED NEXT_STEP_HELP NEXT_STEP_UNAVAILABLE REPLACED_REQUEST ANSWER_NOT_TAKEN ANSWERED_ON_PC OTHER_LIMIT NEXT_STEP_OTHER_LIMIT NOTE_LIMIT HOOK_CLOSED_TEXTS ANSWER_LOCKED CHAT_APPS;
        request: ACTIVITY_NO_ENGINE ACTIVITY_ENGINE_COMMAND;
        cli: FEATURE_STATES;
    };
    let wanted = VALUES["constants"].as_object().unwrap();
    assert_eq!(constants.len(), wanted.len());
    for (name, value) in constants {
        assert_eq!(value, wanted[name], "{name}");
    }
}

/// The texts of local times in zones with a clock change of an hour, of half an hour, at midnight, and with none.
#[cfg(unix)]
#[test]
fn the_times_of_each_zone_give_the_values_of_the_baseline() {
    for (zone, calls) in VALUES["zones"].as_object().unwrap() {
        super::local_time::in_zone(zone, "oracle::the_times_of_each_zone_give_the_values_of_the_baseline", || {
            check_calls(calls)
        });
    }
}

/// The words of the system and the home folder in locales with another encoding than UTF-8. A locale that this system does not have is left out.
#[cfg(unix)]
#[test]
fn the_texts_in_each_locale_are_those_of_the_baseline() {
    use std::os::unix::ffi::OsStrExt;
    let rows = list(&VALUES["locales"]);
    assert!(rows.len() >= 20);
    for row in rows {
        let [name, home, folders, activity, command, claude, codex] = row.as_array().unwrap().as_slice() else {
            panic!("{row}")
        };
        let home = super::bytes(home);
        let variables =
            [("LC_ALL", text(name).as_ref()), ("LANGUAGE", "".as_ref()), ("HOME", std::ffi::OsStr::from_bytes(&home))];
        super::local_time::in_process(&variables, "oracle::the_texts_in_each_locale_are_those_of_the_baseline", || {
            // The name ends with 0, and this process has no other test.
            #[allow(unsafe_code)]
            if unsafe { libc::setlocale(libc::LC_ALL, c"".as_ptr()) }.is_null() {
                eprintln!("no locale {name}");
                return;
            }
            let route = "/api/activity/messages";
            let error = request::request_json("http://127.0.0.1:1", route, request::Method::GET, None, None);
            assert_eq!(error.unwrap_err().text, text(activity), "{name}");
            let error = cli::connector_command(&["/made-up/asb".into()], &["list"]);
            assert_eq!(error.unwrap_err(), text(command), "{name}");
            let items: Value =
                strings(folders).iter().map(|folder| json!({ "dir": folder, "state": "installed" })).collect();
            let home = phone::home_folder();
            assert_eq!(phone::claude_hook_text(Some(&items), &home), text(claude), "{name}");
            assert_eq!(phone::codex_hook_text(Some(&items), &home), text(codex), "{name}");
        });
    }
}

#[cfg(not(windows))]
#[test]
fn the_qr_codes_are_those_of_the_python_module() {
    let rows = list(&VALUES["qr"]);
    assert!(rows.len() >= 50);
    check_rows("qr", rows, |row| {
        let result = phone::qr_matrix(text(&row[0])).map(|matrix| {
            assert!(matrix.iter().all(|line| line.len() == matrix.len()));
            let bits: Vec<bool> = matrix.concat();
            let first = bits.len() % 4;
            let digit = |bits: &[bool]| bits.iter().fold(0, |digit, dark| digit * 2 + u32::from(*dark));
            let digits = [&bits[..first]].into_iter().chain(bits[first..].chunks(4)).map(digit);
            let digits: String = digits.map(|digit| char::from_digit(digit, 16).unwrap()).collect();
            json!([matrix.len(), digits.trim_start_matches('0')])
        });
        vec![(result.into(), row[1].clone())]
    });
}

/// Which characters are in a word, start a list number, or are in the scheme of an autolink.
#[test]
fn the_character_classes_of_the_markdown_are_those_of_python() {
    let table = &VALUES["characters"];
    let set = |name: &str| {
        let mut set = vec![false; 0x11_0000];
        for run in list(&table[name]) {
            set[size(&run[0])..=size(&run[1])].fill(true);
        }
        set
    };
    let [word, decimal, scheme_start, scheme] = ["word", "decimal", "schemeStart", "scheme"].map(set);
    let has_link = |text: String| !markdown::md_inline(&text, 0).spans.is_empty();
    let mut failures = Vec::new();
    for char in '\0'..=char::MAX {
        let code = char as usize;
        let is_marker = matches!(char, '\\' | '`' | '*' | '_' | '~' | '[' | '<' | '!');
        let is_word = markdown::md_inline(&format!("{char}_x_"), 0).spans.is_empty();
        let is_list = matches!(markdown::md_blocks(&format!("{char}. x"), 0).as_slice(), [Block::Items(_)]);
        if !is_marker && is_word != word[code]
            || is_list != decimal[code]
            || !is_marker && char != '>' && has_link(format!("<{char}:x>")) != scheme_start[code]
            || !is_marker && char != '>' && has_link(format!("<a{char}:x>")) != scheme[code]
        {
            failures.push(format!("{code:x}"));
        }
    }
    assert!(failures.is_empty(), "{} characters differ: {}", failures.len(), failures.join(" "));
}

#[test]
fn the_lines_of_the_launcher_and_the_follow_helper_give_the_values_of_the_baseline() {
    let pair = |result: Result<Value, String>| match result {
        Ok(value) => json!([value, null]),
        Err(error) => json!([null, error]),
    };
    check_rows("launcher_address", list(&VALUES["launcher_address"]), |row| {
        let result = cli::launcher_address(text(&row[0]).as_bytes());
        let result = result.map(|address| json!([address.base, address.token, address.pid, address.program]));
        vec![(pair(result), json!([row[1], row[2]]))]
    });
    check_rows("follow_reply", list(&VALUES["follow_reply"]), |row| {
        let result = cli::follow_reply(&super::bytes(&row[0])).map(|reply| match reply {
            cli::FollowReply::Alive => json!(["alive", null, null, null]),
            cli::FollowReply::Quit => json!(["quit", null, null, null]),
            cli::FollowReply::Moved { base, token, pid } => json!(["moved", base, token, pid]),
        });
        vec![(pair(result), json!([row[1], row[2]]))]
    });
}
