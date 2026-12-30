//! The card logic, ported from test/asb_native_logic_test.py: `MessageChecks`, `PetChecks` (its `parse_pets` part), `FirstCardTimingChecks`,
//! and the parts of `BridgeHelperChecks`, `DataChecks`, `NativeLogicChecks`, `NativeIOAuditChecks`, `UsageBackupChecks`, and
//! `BoardWindowsLogicChecks` that call these functions with no window. The parts of a test that need a window are in the tests of that window,
//! and `find_malloc_trim` is `asb_core::memory_trim`.

mod oracle;

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use asb_board::logic::cards::address::local_base_url;
use asb_board::logic::cards::bridge::*;
use asb_board::logic::cards::copy::*;
use asb_board::logic::cards::ellipsis::{CARD_TITLE_CHARS, card_title, ellipsis_cut};
use asb_board::logic::cards::motion::number_key_rows;
use asb_board::logic::cards::source_form::{SourceForm, source_edit_values, source_form_body, user_home};
use asb_board::logic::cards::start::*;
use asb_board::logic::cards::times::*;
use asb_board::logic::cards::*;
use asb_board::logic::colors::*;
use asb_board::logic::filters::*;
use asb_board::logic::layout_file::*;
use asb_board::logic::light::{MESSAGE_MAX_AGE_MS, MessageKey, new_messages};
use asb_board::logic::pets::{PET_FILE, load_pets};
use asb_board::logic::py;
use asb_board::logic::row::{Row, RowRead};
use asb_board::logic::tooltip::*;
use asb_board::logic::zoom::*;
use asb_core::linux_system::with_library_folder;
use asb_core::platform::Platform;
use serde_json::{Value, json};

/// The folder of the package
const PACKAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

/// 21 September 2026, 14:13:20 UTC
const NOW: f64 = 1_790_000_000_000.0;
/// The same time as an integer, as the engine sends it
const MS: i64 = NOW as i64;

/// For a test that needs its own time zone, locale, or environment, which a process has only once: `None` is the start of the test, and it runs
/// the test again in a new process with these variables. There, the result is `Some`.
#[cfg(unix)]
fn in_own_process(test: &str, variables: &[(&str, &str)]) -> Option<()> {
    const MARK: &str = "ASB_TEST_OWN_PROCESS";
    if std::env::var_os(MARK).is_some() {
        return Some(());
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .envs(variables.iter().copied())
        .env(MARK, "1")
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success() && text.contains("1 passed"), "{variables:?}\n{text}");
    None
}

/// Only for a test in its own process. `false` is a locale that the system does not have.
#[cfg(unix)]
fn set_locale(name: &str) -> bool {
    let name = std::ffi::CString::new(name).unwrap();
    // The name ends with a NUL, and this process has no other test.
    #[allow(unsafe_code)]
    unsafe {
        !libc::setlocale(libc::LC_ALL, name.as_ptr()).is_null()
    }
}

macro_rules! row {
    ($($json:tt)*) => {
        match json!({ $($json)* }) {
            Value::Object(row) => row,
            _ => unreachable!(),
        }
    };
}

/// The row with changed keys
fn with(row: &Row, changes: Row) -> Row {
    row.clone().into_iter().chain(changes).collect()
}

fn threads(rows: &[Row]) -> Row {
    row! { "threads": rows }
}

fn ids<T: Borrow<Row>>(rows: &[T]) -> Vec<&str> {
    rows.iter().map(|row| row.borrow().text("id")).collect()
}

/// The IDs of the shown rows in the order of the board, with a space between two of them
fn shown(dashboard: &Row, filter: BoardFilter) -> String {
    ids(&filtered_rows(dashboard, &filter)).join(" ")
}

/// The IDs of the shown rows in the order of their names
fn sorted(dashboard: &Row, filter: BoardFilter) -> String {
    let rows = filtered_rows(dashboard, &filter);
    let mut ids = ids(&rows);
    ids.sort_unstable();
    ids.join(" ")
}

fn all() -> BoardFilter {
    BoardFilter::default()
}

fn search(query: &str) -> BoardFilter {
    BoardFilter { query: query.into(), ..all() }
}

fn in_states<const N: usize>(states: [&'static str; N]) -> BoardFilter {
    BoardFilter { states: states.into(), ..all() }
}

fn of_app(app: &str, filter: BoardFilter) -> BoardFilter {
    BoardFilter { apps: [app.to_owned()].into(), ..filter }
}

fn pending(filter: BoardFilter) -> BoardFilter {
    BoardFilter { pending_only: true, ..filter }
}

fn archived(filter: BoardFilter) -> BoardFilter {
    BoardFilter { archived: true, ..filter }
}

fn tooltip(row: &Row) -> TooltipModel {
    tooltip_model(row, NOW, "/home/test", "", false, true)
}

fn action_titles(row: &Row, now: f64) -> Vec<&'static str> {
    row_menu_actions(row, now).iter().map(|action| action.title).collect()
}

fn custom() -> ThemeColors {
    let [background, text, accent, muted, divider] =
        ["#171c22", "#f0f2f5", "#f3c66b", "#b8c0cc", "#586372"].map(str::to_owned);
    ThemeColors { background, text, accent, muted, divider }
}

/// The made-up dashboard of asb_native_test.py
fn fixture() -> [Row; 5] {
    [
        row! {
            "id": "first", "provider": "codex", "providerLabel": "Codex", "title": "Verify native session switching",
            "cwd": "/example/ASB", "projectName": "ASB", "state": "working", "canOpen": true, "pinned": false,
            "updatedAtMs": MS, "reason": "The local log has an open task.", "nativeUnread": true, "nativeAttention": true,
            "readStatus": "unread",
        },
        row! {
            "id": "second", "provider": "codex", "providerLabel": "Codex", "title": "Check keyboard focus after refresh",
            "cwd": "/example/ASB", "projectName": "ASB", "state": "idle", "canOpen": true, "updatedAtMs": MS - 60_000,
            "pending": true, "unread": true, "pendingSource": "observed-completion",
        },
        row! {
            "id": "unknown", "provider": "codex", "providerLabel": "Codex", "title": "A session without a desktop link",
            "cwd": "/example/Tools", "projectName": "Tools", "state": "unknown", "canOpen": false,
            "updatedAtMs": MS - 300_000,
        },
        row! {
            "id": "claude:local_mock", "provider": "claude-desktop-code", "providerLabel": "Claude Desktop Code",
            "title": "Choose the folder for the next check", "cwd": "/example/Notes", "projectName": "Notes",
            "state": "waiting", "canOpen": true, "updatedAtMs": MS - 120_000, "pending": true,
            "pendingSource": "user-action", "actionRequired": true, "actionAttention": true,
        },
        row! {
            "id": "archive", "provider": "codex", "providerLabel": "Codex", "title": "Completed setup",
            "cwd": "/example/ASB", "projectName": "ASB", "state": "idle", "canOpen": true, "archived": true,
            "updatedAtMs": MS - 3_600_000,
        },
    ]
}

#[test]
fn new_messages_first_seen_age_visibility_pairs_and_cap() {
    let now = 1_000_000;
    let visible = |id: &str| matches!(id, "a" | "b" | "c");
    let message = |from: &str, to: &str, at: i64| json!({ "from": from, "to": to, "atMs": at });
    let key = |from: &str, to: &str, at: i64| MessageKey::new(from, to, at as f64);
    let none = HashSet::new();
    let select = |messages: Value, seen: Option<&HashSet<MessageKey>>| {
        new_messages(Some(&messages), seen, visible, now as f64, 6)
    };
    let (play, seen) = select(json!([message("a", "b", now - 1000)]), None);
    assert_eq!((play, &seen), (vec![], &HashSet::from([key("a", "b", now - 1000)])));
    let (play, seen) = select(json!([message("a", "b", now - 1000), message("b", "a", now - 500)]), Some(&seen));
    assert_eq!(play, [key("b", "a", now - 500)]);
    assert_eq!(seen, HashSet::from([key("a", "b", now - 1000), key("b", "a", now - 500)]));
    let (play, seen) = select(json!([message("b", "a", now - 500)]), Some(&seen));
    assert_eq!((play, seen), (vec![], HashSet::from([key("b", "a", now - 500)])));
    let oldest = now - MESSAGE_MAX_AGE_MS as i64;
    let (play, _) = select(json!([message("a", "c", oldest), message("a", "b", oldest - 1)]), Some(&none));
    assert_eq!(play, [key("a", "c", oldest)]);
    let at = now - 1000;
    let hidden = json!([message("a", "hidden", at), message("hidden", "a", at), message("a", "a", at)]);
    let (play, seen) = select(hidden, Some(&none));
    assert_eq!((play.len(), seen.len()), (0, 3));
    let pairs = json!([message("a", "b", now - 3), message("a", "b", now - 2), message("b", "a", now - 1)]);
    assert_eq!(select(pairs, Some(&none)).0, [key("a", "b", now - 3), key("b", "a", now - 1)]);
    let many: Value = (0..8).map(|index| message(&index.to_string(), &(index + 1).to_string(), at)).collect();
    for room in [6, 2] {
        let (play, seen) = new_messages(Some(&many), Some(&none), |_| true, now as f64, room);
        assert_eq!((play.len(), seen.len()), (room, 8));
    }
    let bad = json!([null, { "from": "a" }, { "from": "a", "to": "b", "atMs": "1" }]);
    assert_eq!(select(bad, Some(&none)), (vec![], none.clone()));
    assert_eq!(new_messages(None, Some(&none), visible, now as f64, 6), (vec![], none));
}

#[test]
fn broken_pets_files_are_refused() {
    let data = std::fs::read_to_string(Path::new(PACKAGE).join(PET_FILE)).unwrap();
    let variant = |change: fn(&mut Value)| {
        let mut value = py::json_loads(&data).unwrap();
        change(&mut value);
        py::json_dumps(&value)
    };
    fn grid(value: &mut Value) -> &mut Value {
        &mut value["pets"]["pigeon"]["frames"]["walk1"]["grid"]
    }
    let cases = [
        "{\"version\": 1,".into(),
        variant(|value| value["version"] = json!(2)),
        variant(|value| {
            value["pets"]["cat"]["frames"].as_object_mut().unwrap().remove("air2");
        }),
        variant(|value| {
            let row = &mut grid(value)[3];
            *row = json!(row.as_str().unwrap()[1..]);
        }),
        variant(|value| {
            let row = &mut grid(value)[0];
            *row = json!(format!("Z{}", &row.as_str().unwrap()[1..]));
        }),
    ];
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("pets.json");
    for text in cases {
        std::fs::write(&path, text).unwrap();
        let error = load_pets(&path).unwrap_err();
        assert!(matches!(&error, LayoutError::Invalid(_)), "{error:?}");
        assert!(error.to_string().starts_with("The pets file is not valid: "), "{error}");
    }
    // The baseline does not catch the error of an integer that no float can hold.
    let mut value: Value = serde_json::from_str(&data).unwrap();
    let width = value["pets"]["cat"]["width"].as_f64();
    value["pets"]["cat"]["width"] = json!(width);
    let text = value.to_string().replace("\"anchor\":[", &format!("\"anchor\":[1{}", "0".repeat(400)));
    std::fs::write(&path, text).unwrap();
    let line = "OverflowError: int too large to convert to float";
    assert_eq!(load_pets(&path), Err(LayoutError::Uncaught(line.into())));
    // A bad file is read again, and a good one only once.
    std::fs::write(&path, data).unwrap();
    let pets = load_pets(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(load_pets(&path).unwrap(), pets);
}

#[test]
fn first_cards_time() {
    // `/proc/self/stat`: the fields after the command name; the process start is field 22 (index 19 there).
    let stat = format!("1 (python) S {}12345 0 0", "0 ".repeat(18));
    let clocks = StartClocks {
        stat: Some(&stat),
        ticks_per_second: 100,
        boot_ns: Some(20_000_000_000_000),
        board_ns: 1_500_000_000,
    };
    assert_eq!(first_cards_ms(clocks), 20_000_000 - 123_450);
    // A bad read, or a system with no such file, uses the time since the board started to load.
    assert_eq!(first_cards_ms(StartClocks { stat: Some("broken"), ..clocks }), 1500);
    assert_eq!(first_cards_ms(StartClocks { stat: None, boot_ns: None, ..clocks }), 1500);
    let mut line = Vec::new();
    print_first_cards_time(std::time::Instant::now(), &mut line);
    let line = String::from_utf8(line).unwrap();
    let ms = line.strip_prefix("ASB board: first cards ").and_then(|line| line.strip_suffix(" ms after start\n"));
    assert!(ms.is_some_and(|ms| ms.parse::<u64>().is_ok()), "{line:?}");
}

#[test]
fn a_second_board_window_adds_no_first_cards_callback() {
    let mut added = Vec::new();
    assert!(add_first_cards_watch(|| added.push("first")));
    assert!(!add_first_cards_watch(|| added.push("second")));
    assert_eq!(added, ["first"]);
}

#[test]
fn bridge_state_lines_details_actions_cover_every_state_and_unknown_values() {
    const UNKNOWN: &str = "ASB cannot find the Claude folder of this profile.";
    let states = [
        ("ready", None),
        ("update", Some("Update, then restart Codex.")),
        ("hooks", Some("In Codex, open Plugins > ASB Bridge, trust both hooks, and restart Codex.")),
        ("off", Some("In Codex, open Plugins > ASB Bridge and turn it on.")),
        ("missing", Some("Install it to let your agents send messages to each other. The board works without it.")),
        ("conflict", Some("Run asb bridge status in a terminal to see what is in the way.")),
        ("old-app", Some("ASB Bridge needs OpenCode 2.1.2 or later. Update OpenCode.")),
        ("unknown", Some(UNKNOWN)),
        ("future-state", Some(UNKNOWN)),
    ];
    assert_eq!(states.len(), BRIDGE_STATES.len() + 1);
    for (state, detail) in states {
        for version in [json!(null), json!(""), json!("0.8.0"), json!(123)] {
            for live in [json!(null), json!(0), json!(2), json!(-1), json!(true), json!("2")] {
                let app = row! { "state": state, "provider": "codex", "version": version, "live": live };
                let mut text = bridge_state(state).text.to_owned();
                if matches!(state, "ready" | "update") && version == "0.8.0" {
                    text += " · 0.8.0";
                }
                if live == 2 {
                    text += " · 2 live";
                }
                assert_eq!(bridge_state_line(&app), text, "{app:?}");
                assert_eq!(bridge_detail(&app), detail, "{app:?}");
                let action = match state {
                    "missing" => Some("Install"),
                    "update" => Some("Update"),
                    _ => None,
                };
                assert_eq!(bridge_action(&with(&app, row! { "canInstall": true })), action, "{app:?}");
                assert_eq!(bridge_action(&with(&app, row! { "canInstall": false })), None, "{app:?}");
            }
        }
    }
    for (provider, state, detail) in [
        ("claude-desktop-code", "update", "Update. New Claude sessions use it."),
        ("opencode", "update", "Update, then restart OpenCode."),
        ("antigravity", "update", "Update. New agy sessions use it."),
        ("antigravity", "hooks", "Run asb agent agy-hook install."),
        ("antigravity", "off", "Turn on asb-bridge in agy."),
    ] {
        assert_eq!(bridge_detail(&row! { "state": state, "provider": provider }), Some(detail));
    }
}

#[test]
fn bridge_validation_rejects_bad_shapes_and_self_uses_first_match() {
    let app = row! { "sourceId": "a", "label": "Codex", "state": "ready" };
    let machine = row! { "name": "atlas", "isSelf": true, "state": "ok", "apps": [app] };
    let reply = |machine: Row| json!({ "api": 1, "machines": [machine] });
    assert!(bridge_valid(&reply(machine.clone())));
    for value in [
        json!(null),
        json!([]),
        json!({}),
        json!({ "api": 1 }),
        json!({ "api": true, "machines": [] }),
        json!({ "api": 2, "machines": [] }),
        json!({ "api": 1, "machines": {} }),
        json!({ "api": 1, "machines": [null] }),
    ] {
        assert!(!bridge_valid(&value), "{value}");
    }
    for change in [
        row! { "name": null },
        row! { "name": 1 },
        row! { "isSelf": 1 },
        row! { "state": null },
        row! { "apps": null },
        row! { "apps": [null] },
    ] {
        assert!(!bridge_valid(&reply(with(&machine, change.clone()))), "{change:?}");
    }
    for field in ["sourceId", "label", "state"] {
        for value in [json!(null), json!(1), json!(false), json!([])] {
            let app = with(&app, row! { field: value });
            assert!(!bridge_valid(&reply(with(&machine, row! { "apps": [app] }))), "{app:?}");
        }
    }
    let other = with(&machine, row! { "isSelf": false });
    let later = with(&machine, row! { "apps": [with(&app, row! { "sourceId": "later" })] });
    let machines = json!({ "api": 1, "machines": [other, machine, later] });
    assert_eq!(bridge_self_apps(&machines), HashMap::from([("a", &app)]));
    assert!(bridge_self_apps(&json!({ "api": 1, "machines": [] })).is_empty());
}

#[test]
fn working_duration_uses_known_current_start_only() {
    let row = row! { "state": "working", "workingSinceMs": MS - 133_000 };
    assert_eq!(working_duration(&row, NOW), "2m");
    assert_eq!(working_duration(&row, NOW + 47_000.0), "3m");
    let marked = row! { "pending": true, "questionPending": true, "questionAttention": true, "manualUnread": true };
    assert_eq!(working_duration(&with(&row, marked), NOW), "2m");
    for (seconds, text) in
        [(0, "<1m"), (59, "<1m"), (60, "1m"), (119, "1m"), (3599, "59m"), (3600, "1h00m"), (3723, "1h02m")]
    {
        let row = with(&row, row! { "workingSinceMs": MS - seconds * 1000 });
        assert_eq!(working_duration(&row, NOW), text);
    }
    let nan = py::json_loads("NaN").unwrap();
    for start in [json!(null), json!(0), json!(-1), json!(true), json!("unknown"), json!(MS + 1), nan] {
        assert_eq!(working_duration(&with(&row, row! { "workingSinceMs": start }), NOW), "", "{start}");
    }
    for state in ["waiting", "idle", "unknown"] {
        assert_eq!(working_duration(&with(&row, row! { "state": state }), NOW), "");
    }
}

#[test]
fn no_time_shows_seconds_and_the_clock_wakes_at_the_next_minute() {
    let working = |since: i64| row! { "state": "working", "workingSinceMs": since };
    let row = working(MS - 252_000);
    assert_eq!(spoken_duration(252, false), "4 minutes");
    assert_eq!(spoken_duration(59, false), "less than a minute");
    assert_eq!(working_duration(&row, NOW), "4m");
    assert_eq!(tooltip(&row).state_text, "Working · 4m");
    let archived = with(&working(MS - 1000), row! { "archived": true });
    let cases: [(&[Row], f64); 9] = [
        (std::slice::from_ref(&row), 48.0),
        (&[working(MS - 30_000)], 30.0),
        (&[row! { "state": "idle", "limitResetsAtMs": MS + 1_800_500 }], 0.5),
        (&[row.clone(), working(MS - 470_000)], 10.0),
        (&[archived], 60.0),
        (&[working(0)], 60.0),
        (&[row! { "state": "idle" }], 60.0),
        (&[], 60.0),
        // A Working time near its first minute wakes at the minute.
        (&[working(MS - 59_500)], 0.5),
    ];
    for (rows, wait) in cases {
        assert_eq!(clock_wait(rows, NOW), wait, "{rows:?}");
    }
}

#[test]
fn card_state_words() {
    for (row, word) in [
        (row! { "state": "idle", "lastOutcome": "failed" }, "Failed"),
        (row! { "state": "idle", "lastOutcome": "stopped" }, "Stopped"),
        (row! { "state": "idle", "lastOutcome": "limit" }, "Stopped"),
        (row! { "state": "idle" }, "Idle"),
        (row! { "state": "working", "lastOutcome": "failed" }, "Working"),
        (row! { "state": "waiting" }, "Waiting"),
        (row! { "state": "foo" }, "Unknown"),
        (row! {}, "Unknown"),
    ] {
        assert_eq!(state_word(&row), word, "{row:?}");
    }
}

#[test]
fn usage_limit_stop_square_shows_after_the_reset() {
    // The mark reads the clock of the system.
    let now = now_ms() as i64;
    let mark = |row: &Row| attention_indicator(row, false);
    let limit = row! { "state": "idle", "lastOutcome": "limit" };
    let stopped = row! { "state": "idle", "lastOutcome": "stopped" };
    assert_eq!(mark(&stopped), Some(RowMark::Stop));
    for reset in [now - 1000, 0] {
        assert_eq!(mark(&with(&limit, row! { "limitResetsAtMs": reset })), Some(RowMark::Stop));
    }
    assert_eq!(mark(&limit), Some(RowMark::Stop));
    assert_eq!(mark(&with(&limit, row! { "limitResetsAtMs": now + 3_600_000 })), None);
    for reset in [0, now + 3_600_000] {
        assert_eq!(mark(&with(&limit, row! { "alert": true, "limitResetsAtMs": reset })), Some(RowMark::Alert));
    }
    assert_eq!(tooltip(&limit).note, "The usage limit stopped this task.");
    assert_eq!(tooltip(&stopped).note, "You stopped this task.");
    assert!(tooltip(&row! { "state": "idle", "lastOutcome": "failed" }).state_text.starts_with("Failed · "));
    assert!(tooltip(&limit).state_text.starts_with("Stopped · "));
}

#[test]
fn times_have_two_digits_in_the_second_unit() {
    for (seconds, round_up, text) in [
        (65, false, "1m"),
        (720, false, "12m"),
        (2820, false, "47m"),
        (3900, false, "1h05m"),
        (5, false, "<1m"),
        (65, true, "2m"),
        (0, true, "0m"),
        (-5, false, "<1m"),
    ] {
        assert_eq!(duration_text(seconds, round_up), text);
    }
    for (seconds, text) in [(16_320, "4h32m"), (3 * 86_400 + 4 * 3600, "3d04h"), (300, "5m")] {
        assert_eq!(limit_text(seconds), text);
    }
    for (minutes, text) in
        [(65, "1h"), (60, "1h"), (59, "59m"), (52, "52m"), (23 * 60 + 50, "23h"), (24 * 60, "1d"), (30 * 60, "1d")]
    {
        assert_eq!(mute_left_text(NOW + f64::from(minutes * 60_000), NOW, false), text);
    }
    assert_eq!(spoken_duration(65, false), "1 minute");
    assert_eq!(spoken_limit(3 * 86_400 + 4 * 3600), "3 days 4 hours");
}

#[test]
fn mute_left_text_rounds_up_to_minutes() {
    for (left, text) in [
        (1, "1m"),
        (30 * 60_000, "30m"),
        (61 * 60_000, "1h"),
        (8 * 3_600_000, "8h"),
        (432 * 60_000, "7h"),
        (24 * 3_600_000, "1d"),
        (30 * 3_600_000, "1d"),
    ] {
        assert_eq!(mute_left_text(NOW + f64::from(left), NOW, false), text);
    }
}

#[test]
fn mute_active_checks_the_end_and_rejects_non_integer_ends() {
    assert!(!mute_active(&row! {}, NOW));
    assert!(mute_active(&row! { "muted": true }, NOW));
    for (until, is_active) in [
        (json!(0), true),
        (json!(MS + 1), true),
        (json!(MS), false),
        (json!(MS - 1), false),
        (json!("123"), true),
        (json!(NOW + 1.0), true),
        (json!(-1), true),
        (json!(true), true),
    ] {
        assert_eq!(mute_active(&row! { "muted": true, "mutedUntilMs": until }, NOW), is_active, "{until}");
    }
    assert!(!mute_active(&row! { "muted": false, "mutedUntilMs": MS + 1 }, NOW));
}

#[test]
fn the_time_of_a_mute_steps_through_its_choices_and_stops_at_the_ends() {
    let step = |name, step| mute_step(&MUTE_CHOICES, name, step);
    assert_eq!([step("30m", 1), step("30m", -1), step("8h", 9), step("always", -1)], ["1h", "30m", "always", "1d"]);
    let row = row! { "muted": true };
    assert_eq!((mute_flag_text(&row, NOW).as_str(), mute_button_tip(&row, "1h", NOW).as_str()), ("Muted", "Unmute"));
    let ended = row! { "muted": true, "mutedUntilMs": MS };
    assert_eq!(mute_flag_text(&ended, NOW), "");
    assert_eq!(mute_button_tip(&ended, "1h", NOW), "Mute for 1 hour");
}

#[test]
fn a_card_offers_the_drawer_and_rests_by_its_attention() {
    let question = row! { "state": "waiting", "questionAttention": true };
    let read_wait = row! { "state": "waiting", "actionRequired": true };
    let unread = row! { "state": "idle", "unread": true };
    let idle = row! { "state": "idle" };
    // The drawer takes a card that waits or that has a result, one time.
    assert!(drawer_offer(&question) && drawer_offer(&unread) && !drawer_offer(&idle));
    assert!(!drawer_offer(&with(&unread, row! { "drawer": true })));
    assert_eq!(question_wait_note(&question), "The session still waits for your answer.");
    let asks = with(&read_wait, row! { "actionAttention": true });
    assert_eq!(question_wait_note(&asks), "The session still waits for your permission.");
    assert_eq!((question_wait_note(&read_wait), question_wait_note(&unread)), ("", ""));
    assert!(quiet_card(&idle) && quiet_card(&read_wait) && !quiet_card(&unread) && !quiet_card(&question));
    assert!(!quiet_card(&row! { "state": "working" }));
    let remote = |state: &str| row! { "state": state, "remote": true };
    assert_eq!([remote("working"), remote("idle")].map(|row| view_only_tone(&row)), [Some("quiet"), Some("rest")]);
    assert_eq!((view_only_tone(&idle), view_only_tone(&with(&remote("idle"), unread.clone()))), (None, None));
    // The dot of a profile shows only when the app has more than one.
    let profile = row! { "sourceColor": "#d97757", "sourceCount": 2 };
    assert_eq!(source_marker_color(&profile).as_deref(), Some("#d97757"));
    for change in [row! { "sourceCount": 1 }, row! { "sourceShowMarker": false }, row! { "sourceColor": "red" }] {
        assert_eq!(source_marker_color(&with(&profile, change.clone())), None, "{change:?}");
    }
}

#[test]
fn ended_timed_mute_restores_mute_and_discard_actions() {
    for (state, discard) in [("working", "Mark read when done"), ("idle", "Mark next result read")] {
        let row = row! { "state": state, "muted": true, "mutedUntilMs": MS };
        assert_eq!(action_titles(&row, NOW), ["Unread", "Mute", "Pin", discard]);
        assert_eq!(action_titles(&row, NOW - 1.0), ["Unread", "Unmute", "Pin"]);
    }
}

/// The locale without AM and PM is in the oracle test.
#[cfg(unix)]
#[test]
fn usage_limit_days_away_show_days_hours_and_the_weekday() {
    let test = "cards::usage_limit_days_away_show_days_hours_and_the_weekday";
    let Some(()) = in_own_process(test, &[("TZ", "UTC")]) else { return };
    // Rounded up; from 24 hours on, days and hours. The Working timer keeps its format.
    for (seconds, text, spoken) in [
        (86_400, "1d00h", "1 day"),
        (86_399, "23h59m", "23 hours 59 minutes"),
        (273_600, "3d04h", "3 days 4 hours"),
        (90_000, "1d01h", "1 day 1 hour"),
        (604_800, "7d00h", "7 days"),
        (176_399, "2d00h", "2 days"),
    ] {
        assert_eq!((limit_text(seconds).as_str(), spoken_limit(seconds).as_str()), (text, spoken));
    }
    let working = row! { "state": "working", "workingSinceMs": MS - 273_600_000 };
    assert_eq!(working_duration(&working, NOW), "76h00m");
    let limited = |left: i64| {
        row! {
            "id": "a", "provider": "codex", "providerLabel": "Codex", "title": "Chat", "state": "idle", "canOpen": true,
            "updatedAtMs": MS - 600_000, "limitResetsAtMs": MS + left,
        }
    };
    assert_eq!(clock_wait([&limited(273_600_000)], NOW), 60.0);
    // NOW is Monday 21 September 2026, 14:13:20 UTC.
    for (left, text) in [
        (9 * 3_600_000, "It resets at 11:13 PM."),
        (10 * 3_600_000, "It resets Tuesday at 12:13 AM."),
        (273_600_000, "It resets Thursday at 6:13 PM."),
        // Today's weekday a week away needs the date.
        (604_500_000, "It resets Monday 28 September at 2:08 PM."),
    ] {
        assert_eq!(tooltip(&limited(left)).limit, format!("Codex is out of usage. {text}"));
    }
}

#[test]
fn background_counts_and_sentence() {
    let commands = |count: i64, words: &str| BackgroundCount { kind: "command", count, words: words.into() };
    let agents = |count: i64, words: &str| BackgroundCount { kind: "agent", count, words: words.into() };
    let both = "1 command, 2 agents in the background.";
    for (row, items, sentence) in [
        (row! {}, vec![], ""),
        (row! { "backgroundCommands": 0, "backgroundAgents": 0 }, vec![], ""),
        (row! { "backgroundCommands": 1 }, vec![commands(1, "1 command")], "1 command in the background."),
        (row! { "backgroundCommands": 3 }, vec![commands(3, "3 commands")], "3 commands in the background."),
        (row! { "backgroundAgents": 1 }, vec![agents(1, "1 agent")], "1 agent in the background."),
        (
            row! { "backgroundAgents": 2, "backgroundCommands": 1 },
            vec![commands(1, "1 command"), agents(2, "2 agents")],
            both,
        ),
        // A value that is not a positive whole number shows nothing.
        (row! { "backgroundCommands": "2", "backgroundAgents": true }, vec![], ""),
        (row! { "backgroundCommands": -1, "backgroundAgents": 1.5 }, vec![], ""),
    ] {
        assert_eq!((background_counts(&row), background_sentence(&row).as_str()), (items, sentence));
    }
    let row = row! { "title": "T", "state": "idle", "backgroundAgents": 2, "backgroundCommands": 1 };
    let model = tooltip(&row);
    assert_eq!(model.background, both);
    let lines: Vec<String> = tooltip_description(&model).lines().map(str::to_owned).collect();
    assert_eq!(lines[2..4], ["Idle · No date", both]);
}

#[test]
fn bad_card_values_do_not_stop_the_render() {
    // A member row with no provider.
    let member = row! { "id": "m:a:1", "remote": true, "state": "idle" };
    assert_eq!(row_where(&member), Some(("asb-machine-symbolic", "another machine".into())));
    assert_eq!(tooltip(&member).app, "Unknown app");
    // A reset time past the largest JavaScript date.
    assert_eq!(tooltip(&row! { "state": "idle", "limitResetsAtMs": 1e20 }).limit, "");
}

#[test]
fn filters_state_order_pending_and_archive() {
    let rows = fixture();
    let board = threads(&rows);
    assert_eq!(shown(&board, all()), "claude:local_mock second first unknown");
    assert_eq!(filtered_rows(&board, &archived(all())).len(), 5);
    for (query, expected) in [
        ("SWITCHING", "first"),
        ("/example/Notes", "claude:local_mock"),
        ("Claude Desktop", "claude:local_mock"),
        ("missing", ""),
    ] {
        assert_eq!(shown(&board, search(query)), expected);
    }
    assert_eq!(shown(&board, of_app("codex", in_states(["unknown"]))), "unknown");
    assert_eq!(shown(&board, pending(all())), "claude:local_mock second");
    assert_eq!(row_meta(&with(&rows[0], row! { "pinned": true }), NOW), "Working · Just now · Pinned");
    assert_eq!(row_meta(&rows[4], NOW), "Idle · 1h ago · Archived");
}

#[test]
fn column_capacity_and_unique_coverage() {
    let rows: Vec<Row> = (0..106).map(|index| row! { "id": index }).collect();
    let pack = |width: i32, height: i32, column: i32, card: i32| {
        let packed = pack_columns(&rows, width.into(), height.into(), column, card);
        assert_eq!(packed.parts.concat(), rows);
        packed
    };
    for (width, columns) in [(360, 1), (680, 2), (1040, 4)] {
        let packed = pack(width, 660, DEFAULT_COLUMN_WIDTH, ROW_HEIGHT);
        assert_eq!((packed.columns, packed.capacity), (columns, 29));
        assert!(pack(width, 800, DEFAULT_COLUMN_WIDTH, ROW_HEIGHT).capacity > 29);
    }
    for (column, columns) in [(160, 6), (240, 4), (600, 1)] {
        assert_eq!(pack(1080, 245, column, ROW_HEIGHT).columns, columns);
    }
    assert_eq!(pack(360, 700, 160, ROW_HEIGHT).columns, 2);
    for card in [ROW_HEIGHT, COMFORTABLE_ROW_HEIGHT] {
        assert_eq!(pack(1040, 660, DEFAULT_COLUMN_WIDTH, card).capacity, (656 / card) as usize);
    }
}

/// A layout file in its own folder
struct LayoutFile {
    _folder: tempfile::TempDir,
    path: PathBuf,
}

impl LayoutFile {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        Self { path: folder.path().join("layout.json"), _folder: folder }
    }

    /// Writes a file with version 1, the default width, and these keys.
    fn put(&self, options: Row) {
        let layout = with(&row! { "version": 1, "columnWidth": 240 }, options);
        std::fs::write(&self.path, py::json_dumps(&layout.into())).unwrap();
    }

    /// Changes options as the board does: the others keep the saved value. No width is the default width.
    fn save(&self, width: Option<i32>, change: impl FnOnce(&mut BoardLayout)) -> Result<(), LayoutError> {
        let mut layout = read_layout(&self.path)?;
        change(&mut layout);
        match width {
            Some(width) => write_layout(&self.path, &BoardLayout { column_width: width, ..layout }),
            None => reset_layout_width(&self.path, &layout),
        }
    }

    /// The save is refused with this text, and the file stays.
    fn refuse(&self, width: Option<i32>, change: impl FnOnce(&mut BoardLayout), reason: &str) {
        let before = std::fs::read(&self.path).unwrap();
        assert_eq!(self.save(width, change), Err(LayoutError::Invalid(reason.into())));
        assert_eq!(std::fs::read(&self.path).unwrap(), before);
    }

    fn read(&self) -> BoardLayout {
        read_layout(&self.path).unwrap()
    }

    fn error(&self) -> String {
        read_layout(&self.path).unwrap_err().to_string()
    }

    fn content(&self) -> Value {
        py::json_loads(&std::fs::read_to_string(&self.path).unwrap()).unwrap()
    }

    fn exists(&self) -> bool {
        self.path.exists()
    }
}

const WIDTH_ERROR: &str = "Column width must be a whole number from 160 to 600 pixels.";

#[test]
fn layout_width_validation_persistence_and_reset() {
    let file = LayoutFile::new();
    assert_eq!(file.read(), BoardLayout::default());
    file.save(Some(160), |_| ()).unwrap();
    assert_eq!(file.read().column_width, 160);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file.path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    for width in [159, 601] {
        file.refuse(Some(width), |_| (), WIDTH_ERROR);
    }
    file.save(None, |_| ()).unwrap();
    assert!(!file.exists());
    assert_eq!(file.read(), BoardLayout::default());
}

#[test]
fn layout_folded_machines_round_trip_and_invalid_values() {
    let file = LayoutFile::new();
    let texts = |machines: &[&str]| machines.iter().map(|machine| (*machine).to_owned()).collect::<Vec<_>>();
    file.save(None, |layout| layout.folded_machines = texts(&["laptop", "", "laptop"])).unwrap();
    assert_eq!(file.content()["foldedMachines"], json!(["", "laptop"]));
    assert_eq!(file.read().folded_machines, ["", "laptop"]);
    // Other saves keep the folded machines.
    file.save(Some(180), |_| ()).unwrap();
    assert_eq!(file.read().folded_machines, ["", "laptop"]);
    // Nothing folded and all else default: the file goes.
    file.save(None, |layout| layout.folded_machines.clear()).unwrap();
    assert!(!file.exists());
    let numbers = |count: usize| (0..count).map(|index| index.to_string()).collect::<Vec<_>>();
    let long = "x".repeat(65);
    for value in
        [json!("laptop"), json!([1]), json!([long]), json!(numbers(65)), json!({ "laptop": true }), json!(null)]
    {
        file.put(row! { "foldedMachines": value });
        assert_eq!(file.read().folded_machines, [""; 0]);
    }
    let most = [vec!["x".repeat(64)], numbers(63)].concat();
    file.put(row! { "foldedMachines": most });
    assert_eq!(file.read().folded_machines.len(), 64);
    for machines in [vec![long], numbers(65)] {
        file.refuse(Some(240), |layout| layout.folded_machines = machines, "Cannot save the folded machines.");
    }
}

#[test]
fn view_setting_legacy_width_save_and_reset() {
    let file = LayoutFile::new();
    file.put(row! { "columnWidth": 180 });
    assert_eq!(file.read(), BoardLayout { column_width: 180, ..BoardLayout::default() });
    file.save(Some(180), |layout| layout.view = BoardView::Comfortable).unwrap();
    let comfortable = BoardLayout { view: BoardView::Comfortable, ..BoardLayout::default() };
    assert_eq!(file.read(), BoardLayout { column_width: 180, ..comfortable.clone() });
    file.save(Some(320), |_| ()).unwrap();
    assert_eq!(file.read(), BoardLayout { column_width: 320, ..comfortable.clone() });
    file.save(None, |_| ()).unwrap();
    assert_eq!(file.read(), comfortable);
    assert!(file.exists());
    file.save(Some(240), |layout| layout.view = BoardView::Compact).unwrap();
    file.save(None, |_| ()).unwrap();
    assert!(!file.exists());
}

#[test]
fn layout_accepts_legacy_show_app_pills_and_never_writes_it() {
    let file = LayoutFile::new();
    // ASB does not use the old value, so any value loads.
    for value in [json!(0), json!(1), json!("true"), json!(null), json!([]), json!({}), json!(true)] {
        file.put(row! { "showAppPills": value });
        assert_eq!(file.read(), BoardLayout::default());
    }
    for (width, view) in
        [(Some(180), BoardView::Compact), (Some(320), BoardView::Comfortable), (None, BoardView::Comfortable)]
    {
        file.save(width, |layout| layout.view = view).unwrap();
        assert_eq!(file.read(), BoardLayout { column_width: width.unwrap_or(240), view, ..BoardLayout::default() });
        assert_eq!(file.content().get("showAppPills"), None);
    }
}

#[test]
fn card_limit_layout_validation_and_setting_preservation() {
    const ERROR: &str = "Cards on the board must be 50, 100, 200, 500, or All.";
    let file = LayoutFile::new();
    file.put(row! {});
    assert_eq!(file.read().card_limit, 100);
    for limit in [50, 100, 200, 500, 0] {
        file.save(Some(240), |layout| layout.card_limit = limit).unwrap();
        assert_eq!(file.read().card_limit, limit);
        assert_eq!(file.content().get("cardLimit").is_some(), limit != 100);
    }
    for limit in [1, 101] {
        file.refuse(Some(240), |layout| layout.card_limit = limit, ERROR);
    }
    for limit in
        [json!(1), json!("100"), json!(true), json!(false), json!(101), json!(-1), json!(null), json!([]), json!(100.0)]
    {
        file.put(row! { "cardLimit": limit });
        assert_eq!(file.error(), ERROR, "{limit}");
    }
    file.put(row! { "cardLimit": 200 });
    file.save(Some(320), |_| ()).unwrap();
    file.save(Some(320), |layout| layout.view = BoardView::Comfortable).unwrap();
    let saved = BoardLayout { view: BoardView::Comfortable, card_limit: 200, ..BoardLayout::default() };
    assert_eq!(file.read(), BoardLayout { column_width: 320, ..saved.clone() });
    file.save(None, |_| ()).unwrap();
    assert_eq!(file.read(), saved);
    // The delete branch keeps a file that holds a limit other than the default.
    file.put(row! { "cardLimit": 0 });
    file.save(None, |_| ()).unwrap();
    assert_eq!(file.read().card_limit, 0);
    file.save(None, |layout| layout.card_limit = 100).unwrap();
    assert!(!file.exists());
}

#[test]
fn old_copy_kinds_read_as_absolute() {
    let file = LayoutFile::new();
    for kind in ["relative", "session-id"] {
        file.put(row! { "copyKind": kind });
        assert_eq!(file.read().copy_kind, "absolute");
        file.save(Some(240), |_| ()).unwrap();
        assert_eq!(file.content()["copyKind"], "absolute");
    }
}

#[test]
fn copy_kind_layout_validation_and_setting_preservation() {
    const ERROR: &str = "Copy kind must be Absolute or Name.";
    let file = LayoutFile::new();
    assert_eq!(file.read().copy_kind, "absolute");
    file.put(row! {});
    assert_eq!(file.read().copy_kind, "absolute");
    for kind in ["absolute", "name"] {
        file.save(Some(240), |layout| layout.copy_kind = kind).unwrap();
        assert_eq!(file.read().copy_kind, kind);
        assert_eq!(file.content()["copyKind"], kind);
    }
    for kind in ["session", "Relative", "ABSOLUTE"] {
        file.refuse(Some(240), |layout| layout.copy_kind = kind, ERROR);
    }
    for kind in [
        json!("session"),
        json!("Relative"),
        json!("ABSOLUTE"),
        json!(1),
        json!(true),
        json!(null),
        json!([]),
        json!({}),
    ] {
        file.put(row! { "copyKind": kind });
        assert_eq!(file.error(), ERROR, "{kind}");
    }
    file.put(row! { "copyKind": "absolute" });
    file.save(Some(320), |_| ()).unwrap();
    file.save(Some(320), |layout| layout.view = BoardView::Comfortable).unwrap();
    file.save(Some(320), |layout| layout.card_limit = 200).unwrap();
    let saved =
        BoardLayout { column_width: 320, view: BoardView::Comfortable, card_limit: 200, ..BoardLayout::default() };
    assert_eq!(file.read(), saved);
    // A default layout is deleted; the Name kind keeps the file.
    file.save(None, |layout| layout.copy_kind = "name").unwrap();
    assert_eq!(file.content()["copyKind"], "name");
    file.save(None, |_| ()).unwrap();
    assert_eq!(file.read().copy_kind, "name");
    file.put(row! {});
    file.save(None, |layout| layout.copy_kind = "absolute").unwrap();
    assert!(!file.exists());
}

#[test]
fn pet_layout_validation_and_setting_preservation() {
    const ERROR: &str = "Pets must be Off, Crab, Pigeon, or Cat.";
    let file = LayoutFile::new();
    assert_eq!(file.read().pet, "off");
    file.put(row! { "columnWidth": 320, "view": "comfortable", "cardLimit": 200, "copyKind": "absolute" });
    file.save(Some(240), |layout| layout.pet = "crab").unwrap();
    assert_eq!(
        file.content(),
        json!({
            "version": 1, "columnWidth": 240, "view": "comfortable", "cardLimit": 200, "copyKind": "absolute", "pet": "crab"
        })
    );
    let saved = BoardLayout { view: BoardView::Comfortable, card_limit: 200, pet: "crab", ..BoardLayout::default() };
    assert_eq!(file.read(), saved);
    // The other saves keep the pet.
    file.save(Some(320), |_| ()).unwrap();
    file.save(None, |_| ()).unwrap();
    assert_eq!(file.read().pet, "crab");
    for pet in ["dog", "Crab", ""] {
        file.refuse(None, |layout| layout.pet = pet, ERROR);
    }
    file.put(row! { "pet": "dog" });
    assert_eq!(file.error(), ERROR);
    // Off is the default and is not written; a default layout is deleted.
    file.put(row! { "pet": "cat" });
    file.save(Some(240), |layout| layout.pet = "off").unwrap();
    assert_eq!(file.content().get("pet"), None);
    file.save(None, |layout| layout.pet = "off").unwrap();
    assert!(!file.exists());
}

#[test]
fn background_counts_layout_is_off_unless_saved_as_true() {
    let file = LayoutFile::new();
    // Absent: off.
    assert!(!file.read().background_counts);
    file.put(row! { "pet": "cat" });
    assert!(!file.read().background_counts);
    // On is saved as true and kept by the other saves.
    file.save(Some(240), |layout| layout.background_counts = true).unwrap();
    let saved =
        json!({ "version": 1, "columnWidth": 240, "copyKind": "absolute", "pet": "cat", "backgroundCounts": true });
    assert_eq!(file.content(), saved);
    assert!(file.read().background_counts);
    file.save(Some(300), |layout| layout.pet = "crab").unwrap();
    assert!(file.read().background_counts);
    // An invalid saved value reads as off.
    for value in [json!(1), json!("true"), json!(null), json!([]), json!({})] {
        file.put(row! { "backgroundCounts": value });
        assert!(!file.read().background_counts);
    }
    // Off is the default and is not written; a default layout is deleted.
    file.save(Some(240), |layout| layout.background_counts = true).unwrap();
    file.save(Some(240), |layout| layout.background_counts = false).unwrap();
    assert_eq!(file.content().get("backgroundCounts"), None);
    file.save(None, |layout| layout.background_counts = false).unwrap();
    assert!(!file.exists());
}

#[test]
fn sounds_layout_is_on_unless_saved_off() {
    let file = LayoutFile::new();
    // Absent, an old layout, and an invalid value: on (an update keeps the sounds).
    assert!(file.read().sounds);
    file.put(row! { "pet": "cat" });
    assert!(file.read().sounds);
    // Off is saved as false and kept by the other saves.
    file.save(Some(240), |layout| layout.sounds = false).unwrap();
    let saved = json!({ "version": 1, "columnWidth": 240, "copyKind": "absolute", "pet": "cat", "sounds": false });
    assert_eq!(file.content(), saved);
    file.save(Some(300), |layout| (layout.pet, layout.background_counts) = ("crab", true)).unwrap();
    assert!(!file.read().sounds);
    for value in [json!(0), json!("false"), json!(null), json!([])] {
        file.put(row! { "sounds": value });
        assert!(file.read().sounds);
    }
    // On is the default and is not written; a default layout is deleted.
    file.save(Some(240), |layout| layout.sounds = false).unwrap();
    file.save(Some(240), |layout| layout.sounds = true).unwrap();
    assert_eq!(file.content().get("sounds"), None);
    file.save(None, |layout| layout.sounds = true).unwrap();
    assert!(!file.exists());
}

#[test]
fn drawer_choices_layout_and_request_body() {
    const ERROR: &str = "Drawer time must be 1 hour, 8 hours, 1 day, or Always.";
    assert_eq!(DRAWER_CHOICES.map(|choice| choice.name), ["1h", "8h", "1d", "always"]);
    assert_eq!(DRAWER_CHOICES.map(|choice| choice.word), ["1 hour", "8 hours", "1 day", "Always"]);
    let file = LayoutFile::new();
    let bodies = [3_600_000, 28_800_000, 86_400_000].map(|duration| json!({ "durationMs": duration }));
    for (choice, body) in DRAWER_CHOICES.iter().zip(bodies.into_iter().chain([json!({})])) {
        file.save(Some(240), |layout| layout.drawer_for = choice.name).unwrap();
        file.save(Some(320), |layout| layout.mute_for = "30m").unwrap();
        assert_eq!(file.read().drawer_for, choice.name);
        assert_eq!(mute_body(&DRAWER_CHOICES, file.read().drawer_for), body);
    }
    assert_eq!(file.content().get("drawerFor"), None);
    file.refuse(Some(240), |layout| layout.drawer_for = "30m", ERROR);
    file.put(row! { "drawerFor": "30m" });
    assert_eq!(file.error(), ERROR);
}

#[cfg(unix)]
#[test]
fn drawer_caption_and_time_left() {
    let Some(()) = in_own_process("cards::drawer_caption_and_time_left", &[("TZ", "UTC")]) else { return };
    // Wednesday 16 December 2026, 14:40
    let now = 1_797_432_000_000_i64;
    let in_drawer = |until: i64| row! { "drawer": true, "drawerUntilMs": until };
    assert_eq!(drawer_caption_text(&in_drawer(0), now as f64), "Until you take it out");
    for (hours, caption) in [(1, "Back at 3:40 PM"), (24, "Back Thursday 2:40 PM")] {
        assert_eq!(drawer_caption_text(&in_drawer(now + hours * 3_600_000), now as f64), caption);
    }
    let row = in_drawer(now + 24 * 3_600_000);
    assert_eq!(clock_wait([&row], (now + 15_000) as f64), 45.0);
    assert_eq!(clock_wait([&row], (now + 24 * 3_600_000) as f64), 60.0);
    for (minutes, text) in [(42, "42m"), (432, "7h12m"), (480, "8h"), (1440, "1d")] {
        assert_eq!(mute_left_text((now + minutes * 60_000 - 1) as f64, now as f64, true), text);
    }
}

#[test]
fn mute_for_layout_validation_and_setting_preservation() {
    const ERROR: &str = "Mute for must be 30 min, 1 hour, 8 hours, 1 day, or Always.";
    let file = LayoutFile::new();
    assert_eq!(file.read().mute_for, "30m");
    for choice in ["1h", "8h", "1d", "always"] {
        file.save(Some(240), |layout| layout.mute_for = choice).unwrap();
        let saved = json!({ "version": 1, "columnWidth": 240, "copyKind": "absolute", "muteFor": choice });
        assert_eq!(file.content(), saved);
        assert_eq!(file.read().mute_for, choice);
    }
    // 30 min is the default: it is not written, and a default layout is deleted.
    file.save(Some(240), |layout| layout.mute_for = "30m").unwrap();
    assert_eq!(file.content().get("muteFor"), None);
    file.save(None, |layout| layout.mute_for = "30m").unwrap();
    assert!(!file.exists());
    file.save(Some(240), |layout| layout.mute_for = "8h").unwrap();
    for choice in ["30 min", "2h", "Always", ""] {
        file.refuse(None, |layout| layout.mute_for = choice, ERROR);
    }
    // The other saves keep the choice.
    let change = |layout: &mut BoardLayout| {
        (layout.view, layout.card_limit, layout.pet) = (BoardView::Comfortable, 200, "cat");
    };
    file.save(Some(320), change).unwrap();
    file.save(None, |_| ()).unwrap();
    file.save(Some(240), |layout| layout.copy_kind = "name").unwrap();
    assert_eq!(file.read().mute_for, "8h");
    file.put(row! { "muteFor": "2h" });
    assert_eq!(file.error(), ERROR);
}

#[test]
fn card_copy_name_is_whole_collapsed_and_independent_of_references() {
    let title = format!("Review {}", "the long session title ".repeat(12));
    for extra in [row! {}, row! { "remote": true }, row! { "surface": "cli" }] {
        let copy = |title: &str| card_copy(&with(&row! { "title": title }, extra.clone()), "name");
        for text in ["Plan the garden", &title, "  Plan\t the\n garden  "] {
            assert_eq!(copy(text), Ok(text.split_whitespace().collect::<Vec<_>>().join(" ")));
        }
        for text in ["", " \n\t", "Untitled session", "Untitled remote session"] {
            assert_eq!(copy(text), Err("This session has no name.".into()));
        }
    }
    assert_eq!(COPY_KINDS.map(|kind| kind.name), ["absolute", "name"]);
    for kind in COPY_KINDS {
        assert_eq!(validate_copy_kind(&kind.name.into()), Ok(kind.name));
    }
}

const FULL_REFERENCE: &str =
    "asb:1/0123456789abcdef/codex/ffffffffffffffffffffffffffffffff/codex:123e4567-e89b-12d3-a456-426614174000";
const NO_REFERENCE: &str = "ASB cannot make a full reference for this session.";

#[test]
fn card_copy_kind_rule_for_local_remote_and_missing_values() {
    let compact = "asb:0123/abcdefgh";
    let id = "123e4567-e89b-12d3-a456-426614174000";
    let row = row! { "title": "Chat", "externalId": id, "reference": FULL_REFERENCE, "compactReference": compact };
    let mut without_id = row.clone();
    without_id.remove("externalId");
    for (row, reference) in [
        (row.clone(), Ok(compact)),
        (with(&row, row! { "remote": true }), Ok(compact)),
        (with(&row, row! { "compactReference": null }), Ok(FULL_REFERENCE)),
        (with(&row, row! { "reference": null, "compactReference": null }), Err(NO_REFERENCE)),
        (without_id, Ok(compact)),
    ] {
        assert_eq!(card_copy(&row, "absolute"), reference.map(str::to_owned).map_err(str::to_owned));
        assert_eq!(card_copy(&row, "name"), Ok("Chat".into()));
    }
}

#[test]
fn limit_rows_keeps_the_first_rows_and_one_more_row() {
    let updated = |index: i32| if index == 7 { 5000 } else { 1000 - index };
    let row = |index| row! { "id": format!("r{index}"), "updatedAtMs": updated(index), "canOpen": true };
    let rows: Vec<Row> = (0..10).map(row).collect();
    let limited = |limit, show_all| limit_rows(rows.iter().collect(), limit, show_all);
    for (limit, show_all) in [(10, false), (12, false), (0, false), (3, true)] {
        assert_eq!(ids(&limited(limit, show_all)), ids(&rows));
    }
    let limited = limited(4, false);
    assert_eq!(ids(&limited), ["r0", "r1", "r2", "r3", MORE_ID]);
    let more = row! {
        "id": "asb:more", "provider": "", "providerLabel": "", "title": "More sessions", "state": "idle",
        "canOpen": false, "updatedAtMs": 5000, "asbMore": 6, "asbLimit": 4, "asbFirst": "r4",
    };
    assert_eq!(*limited[4], more);
    assert_eq!(limit_rows(rows.iter().collect(), 9, false)[9]["asbMore"], 1);
    assert_eq!((DEFAULT_CARD_LIMIT, CARD_LIMITS.map(|(limit, _)| limit)), (100, [50, 100, 200, 500, 0]));
    let bounds = limited.iter().enumerate();
    let bounds = bounds.map(|(index, row)| (row.text("id").to_owned(), (0.0, 22.0 * index as f64, 240.0, 22.0)));
    assert_eq!(
        number_key_rows(limited.iter().map(|row| &**row), &bounds.collect(), (600.0, 600.0)),
        ["r0", "r1", "r2", "r3"]
    );
}

#[test]
fn filtered_rows_keeps_the_first_row_of_each_id() {
    let board = threads(&[
        row! { "id": "a", "title": "first copy", "state": "idle", "updatedAtMs": 10 },
        row! { "id": "b", "title": "other", "state": "idle", "updatedAtMs": 20 },
        row! { "id": "a", "title": "second copy", "state": "idle", "pending": true, "updatedAtMs": 30 },
        row! { "id": "c", "title": "archived copy", "state": "idle", "archived": true, "updatedAtMs": 40 },
        row! { "id": "c", "title": "shown copy", "state": "idle", "updatedAtMs": 5 },
    ]);
    let titles = |limit, filter| {
        let rows = limit_rows(filtered_rows(&board, &filter), limit, false);
        rows.iter().map(|row| row.text("title").to_owned()).collect::<Vec<_>>().join(", ")
    };
    let shown = |filter| titles(0, filter);
    assert_eq!(shown(all()), "other, first copy, shown copy");
    // The first row that the filters keep wins, also with the archive filter and a search.
    assert_eq!(shown(archived(all())), "archived copy, other, first copy");
    assert_eq!(shown(search("copy")), "first copy, shown copy");
    assert_eq!(titles(2, all()), "other, first copy, More sessions");
}

const MINUTE: i64 = 60_000;

#[test]
fn filtered_rows_sorts_a_muted_row_with_idle_rows_at_its_mute_time() {
    let board = |muted_at: i64| {
        threads(&[
            row! { "id": "i", "state": "idle", "updatedAtMs": MS - 5 * MINUTE },
            row! {
                "id": "m", "state": "waiting", "pending": false, "muted": true, "updatedAtMs": MS - 60 * MINUTE,
                "mutedAtMs": muted_at,
            },
            row! { "id": "w", "state": "working", "updatedAtMs": MS },
            row! { "id": "p", "state": "idle", "pending": true, "updatedAtMs": MS - 10 * MINUTE },
        ])
    };
    assert_eq!(shown(&board(MS), all()), "p w m i");
    assert_eq!(shown(&board(0), all()), "p w i m");
}

#[test]
fn filtered_rows_sorts_pending_rows_by_mark_then_newest_first() {
    let pending = |id: &str, age: i64, fields: Row| {
        with(&row! { "id": id, "state": "idle", "pending": true, "updatedAtMs": MS - age * MINUTE }, fields)
    };
    let asks = || row! { "state": "waiting", "actionRequired": true };
    let mut rows = vec![
        row! { "id": "pin", "state": "idle", "pinned": true, "pinIndex": 0, "updatedAtMs": MS - 90 * MINUTE },
        pending(
            "working-question",
            0,
            row! { "state": "working", "questionAttention": true, "workingSinceMs": MS - 30 * MINUTE },
        ),
        pending("question-1", 1, row! { "questionAttention": true }),
        pending("permission-2", 2, with(&asks(), row! { "actionAttention": true })),
        pending("permission-20", 20, asks()),
        pending("alert-25", 25, row! { "unread": true, "alert": true }),
    ];
    rows.extend((3..11).map(|age| pending(&format!("dot-{age}"), age, row! { "unread": true })));
    rows.push(pending("working-plain", 0, row! { "state": "working", "workingSinceMs": MS - 5 * MINUTE }));
    let expected = ids(&rows).join(" ");
    // Some other orders of the same rows
    for step in [1, 2, 4, 7, 8, 11, 13] {
        let order: Vec<Row> = (0..rows.len()).map(|index| rows[index * step % rows.len()].clone()).collect();
        let reversed: Vec<Row> = order.iter().rev().cloned().collect();
        assert_eq!(shown(&threads(&order), all()), expected);
        assert_eq!(shown(&threads(&reversed), all()), expected);
    }
}

#[test]
fn filtered_rows_sorts_a_muted_row_with_a_new_question_with_the_pending_rows() {
    let question = row! {
        "id": "q", "state": "waiting", "pending": true, "questionAttention": true, "muted": true,
        "mutedAtMs": MS - 30 * MINUTE, "updatedAtMs": MS - 5 * MINUTE,
    };
    let board = threads(&[
        row! { "id": "p", "state": "idle", "pending": true, "updatedAtMs": MS - 10 * MINUTE },
        question.clone(),
        row! { "id": "w", "state": "working", "updatedAtMs": MS },
        row! { "id": "i", "state": "idle", "updatedAtMs": MS - MINUTE },
    ]);
    assert_eq!(shown(&board, all()), "q p w i");
    assert_eq!(attention_indicator(&question, false), Some(RowMark::Question));
}

#[test]
fn filter_profiles_builds_machine_app_profile_model() {
    let studio = "bbbbbbbbbbbbbbbb";
    let dashboard = row! {
        "providers": [
            { "id": "codex-1", "label": "Work", "provider": "codex", "color": "#112233", "status": "ok" },
            { "id": "claude-1", "label": "Main", "provider": "claude-desktop-code", "color": "#445566", "status": "ok" },
            { "id": "asb-sources", "label": "Sources", "status": "warning" },
        ],
        "threads": [
            { "id": "local", "provider": "codex", "sourceId": "codex-1", "machineId": "aaaaaaaaaaaaaaaa", "state": "idle" },
            {
                "id": "r1", "provider": "codex", "sourceId": "codex-r", "remote": true, "machineId": studio,
                "machineName": "studio", "sourceLabel": "Studio Codex", "sourceColor": "#778899", "sourceNumber": 1,
                "state": "idle",
            },
            {
                "id": "r2", "provider": "claude-desktop-code", "sourceId": "claude-r", "remote": true, "machineId": studio,
                "machineName": "studio", "sourceLabel": "Studio Claude", "sourceNumber": 2, "state": "idle",
            },
        ],
    };
    let app = |provider: &str, key: &str, label: &str, color: &str| AppProfiles {
        provider: provider.into(),
        profiles: vec![Profile { key: key.into(), label: label.into(), color: color.into() }],
    };
    assert_eq!(
        filter_profiles(&dashboard),
        [
            MachineProfiles {
                machine: "".into(),
                machine_name: "This machine".into(),
                apps: vec![
                    app("codex", "|codex-1", "Work", "#112233"),
                    app("claude-desktop-code", "|claude-1", "Main", "#445566"),
                ],
            },
            MachineProfiles {
                machine: studio.into(),
                machine_name: "studio".into(),
                apps: vec![
                    app("codex", "bbbbbbbbbbbbbbbb|codex-r", "Studio Codex", "#778899"),
                    app("claude-desktop-code", "bbbbbbbbbbbbbbbb|claude-r", "Studio Claude", ""),
                ],
            },
        ]
    );
    for (row, key) in [
        (row! { "remote": true, "machineId": studio, "sourceId": "codex-r" }, "bbbbbbbbbbbbbbbb|codex-r"),
        (row! { "remote": false, "machineId": "aaaaaaaaaaaaaaaa", "sourceId": "codex-1" }, "|codex-1"),
        (row! { "provider": "opencode" }, "|opencode"),
    ] {
        assert_eq!(row_profile_key(&row), key);
    }
    // A single-profile app is one row; a multi-profile app is a header plus indented rows.
    let multi = row! {
        "providers": [
            { "id": "a", "label": "A", "provider": "codex", "color": "#111111", "status": "ok" },
            { "id": "b", "label": "B", "provider": "codex", "color": "#222222", "status": "ok" },
            { "id": "c", "label": "C", "provider": "opencode", "color": "", "status": "ok" },
        ],
        "threads": [],
    };
    let apps = &filter_profiles(&multi)[0].apps;
    let counts: Vec<_> = apps.iter().map(|app| (app.provider.as_str(), app.profiles.len())).collect();
    assert_eq!(counts, [("codex", 2), ("opencode", 1)]);
}

#[test]
fn filtered_rows_uses_profile_groups_and_empty_states_as_all() {
    let board = threads(&[
        row! { "id": "w", "provider": "codex", "sourceId": "c1", "state": "working", "pending": true },
        row! { "id": "i", "provider": "codex", "sourceId": "c1", "state": "idle" },
        row! { "id": "u", "provider": "claude-desktop-code", "sourceId": "k1", "state": "working", "unread": true },
        row! {
            "id": "r", "provider": "codex", "sourceId": "c2", "remote": true, "machineId": "m1", "state": "idle",
        },
    ]);
    let profiles = |keys: &[&str], filter: BoardFilter| BoardFilter {
        profiles: keys.iter().map(|key| (*key).to_owned()).collect(),
        ..filter
    };
    assert_eq!(sorted(&board, all()), "i r u w");
    assert_eq!(sorted(&board, profiles(&["|c1"], all())), "i w");
    assert_eq!(sorted(&board, profiles(&["|c1", "|k1"], all())), "i u w");
    assert_eq!(sorted(&board, profiles(&["m1|c2"], all())), "r");
    assert_eq!(sorted(&board, profiles(&["|c1"], in_states(["idle"]))), "i");
    assert_eq!(sorted(&board, pending(all())), "w");
    assert_eq!(sorted(&board, pending(in_states(["working"]))), "u w");
}

#[test]
fn filtered_rows_sorts_a_read_waiting_row_with_the_idle_rows() {
    let board = threads(&[
        row! { "id": "done", "state": "idle", "pending": true, "updatedAtMs": 500 },
        row! { "id": "asks", "state": "waiting", "pending": true, "questionAttention": true, "updatedAtMs": 400 },
        row! { "id": "approve", "state": "waiting", "pending": true, "actionRequired": true, "updatedAtMs": 300 },
        row! { "id": "work", "state": "working", "workingSinceMs": 100, "updatedAtMs": 900 },
        row! { "id": "read", "state": "waiting", "pending": false, "updatedAtMs": 800 },
        row! { "id": "old", "state": "idle", "pending": false, "updatedAtMs": 200 },
    ]);
    assert_eq!(shown(&board, all()), "asks approve done work read old");
}

#[test]
fn combined_states_and_asb_pin_order() {
    let mut rows = fixture();
    let board = threads(&rows);
    assert_eq!(shown(&board, in_states(["working", "idle"])), "second first");
    assert_eq!(shown(&board, all()), "claude:local_mock second first unknown");
    assert_eq!(shown(&board, pending(in_states(["working", "idle"]))), "second");
    rows[0] = with(&rows[0], row! { "pinned": true, "pinIndex": 1 });
    rows[2] = with(&rows[2], row! { "pinned": true, "pinIndex": 0 });
    let board = threads(&rows);
    assert_eq!(shown(&board, all()), "unknown first claude:local_mock second");
    let codex = BoardFilter { query: "cx:".into(), ..in_states(["working", "idle"]) };
    assert_eq!(shown(&board, codex), "first second");
}

#[test]
fn theme_validation_atomic_save_and_reset() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("asb").join("theme.json");
    assert_eq!(read_theme(&path), Ok(None));
    write_theme(&path, Some(&custom())).unwrap();
    assert_eq!(read_theme(&path), Ok(Some(custom())));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));
    }
    let before = std::fs::read(&path).unwrap();
    let grey = || "#888888".to_owned();
    let low_highlight_contrast = ThemeColors { text: grey(), accent: grey(), muted: grey(), ..custom() };
    assert!(contrast("#888888", "#171c22") >= 4.5);
    assert_eq!(highlight_color(&low_highlight_contrast), "#282c31");
    for (theme, reason) in [
        (ThemeColors { text: "#222222".into(), ..custom() }, "Text needs at least 4.5:1 contrast with the background."),
        (ThemeColors { background: "#ffffff".into(), ..custom() }, "Choose a dark background."),
        (ThemeColors { accent: "red".into(), ..custom() }, "Colors must use #RRGGBB values."),
        (
            ThemeColors { muted: "#222222".into(), ..custom() },
            "Muted needs at least 4.5:1 contrast with the background.",
        ),
        (ThemeColors { divider: "#12345".into(), ..custom() }, "Colors must use #RRGGBB values."),
        (low_highlight_contrast, "Text needs at least 4.5:1 contrast with the highlight."),
    ] {
        assert_eq!(write_theme(&path, Some(&theme)), Err(LayoutError::Invalid(reason.into())));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    for color in [custom().text, custom().accent, custom().muted] {
        assert!(contrast(&color, &highlight_color(&custom())) >= 4.5);
    }
    assert_eq!(asb_core::folder::read_dir_sorted(path.parent().unwrap()).unwrap(), ["theme.json"]);
    write_theme(&path, None).unwrap();
    assert_eq!(read_theme(&path), Ok(None));
    write_theme(&path, None).unwrap();
}

#[test]
fn a_write_failure_leaves_no_temporary_file() {
    let folder = tempfile::tempdir().unwrap();
    // A file cannot take the place of a folder.
    let path = folder.path().join("theme.json");
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(write_theme(&path, Some(&custom())), Err(LayoutError::System(_))));
    assert!(matches!(write_theme(&path, None), Err(LayoutError::System(_))));
    assert_eq!(asb_core::folder::read_dir_sorted(folder.path()).unwrap(), ["theme.json"]);
}

#[test]
fn palette_payload_for_gnome_and_custom_colors() {
    let native = ThemeColors { background: "#242424".into(), accent: "#78aeed".into(), ..custom() };
    let payload = |mode: &str, colors: &ThemeColors, success: &str, warning: &str| {
        let mut colors = colors.to_map();
        colors.extend(row! { "success": success, "warning": warning });
        json!({ "mode": mode, "colors": colors })
    };
    let gnome = |success, warning| palette_payload(&Palette::Gnome { colors: &native, success, warning });
    assert_eq!(gnome(Some("#8ff0a4"), Some("#f8e45c")), payload("gnome", &native, "#8ff0a4", "#f8e45c"));
    assert_eq!(gnome(None, None), payload("gnome", &native, "#78aeed", "#78aeed"));
    assert_eq!(palette_payload(&Palette::Custom(&custom())), payload("custom", &custom(), "#f3c66b", "#f3c66b"));
}

#[test]
fn local_url() {
    assert_eq!(local_base_url("http://127.0.0.1:4629/"), Ok("http://127.0.0.1:4629".into()));
    for value in
        ["https://example.com", "http://localhost:4629", "http://127.0.0.1:4629/api", "http://u:p@127.0.0.1:4629"]
    {
        assert_eq!(local_base_url(value), Err("Use the local ASB address: http://127.0.0.1:<port>.".into()));
    }
}

fn form_body(form: SourceForm) -> Result<Value, String> {
    source_form_body(&form, Platform::Linux, |name| name.is_empty().then(|| "/home/me".into()))
}

fn claude_form() -> SourceForm<'static> {
    SourceForm {
        provider: "claude-desktop-code",
        name: "Claude",
        data_dir: "/profile",
        enabled: true,
        ..SourceForm::default()
    }
}

fn codex_form() -> SourceForm<'static> {
    SourceForm { provider: "codex", name: "Codex", ..claude_form() }
}

#[test]
fn source_form_sends_only_editable_fields_and_valid_local_paths() {
    let personal = SourceForm {
        name: " Personal ",
        data_dir: "~/.codex-personal",
        launcher: "~/.local/bin/chatgpt-personal",
        identity: "codex-personal",
        projects_dir: "/ignored",
        ..codex_form()
    };
    let source = json!({ "source": {
        "id": "codex-personal", "provider": "codex", "label": "Personal", "dataDir": "/home/me/.codex-personal",
        "launcher": "/home/me/.local/bin/chatgpt-personal", "enabled": true,
    } });
    assert_eq!(form_body(personal), Ok(source));
    let body = json!({ "source": {
        "provider": "claude-desktop-code", "label": "Claude", "dataDir": "/profile", "launcher": "", "enabled": false,
        "projectsDir": "/transcripts",
    } });
    assert_eq!(form_body(SourceForm { enabled: false, projects_dir: "/transcripts", ..claude_form() }), Ok(body));
    assert_eq!(form_body(claude_form()).unwrap()["source"].get("projectsDir"), None);
    let plain = row! { "provider": "codex", "label": "Codex", "dataDir": "/profile", "launcher": "", "enabled": true };
    assert_eq!(form_body(codex_form()), Ok(json!({ "source": plain })));
    let color = form_body(SourceForm { color: Some("#B28F80"), ..codex_form() }).unwrap();
    assert_eq!(color["source"]["color"], "#b28f80");
    for show_marker in [true, false] {
        let form = SourceForm { color: Some("#404040"), show_marker: Some(show_marker), ..codex_form() };
        let source = with(&plain, row! { "color": "#404040", "showMarker": show_marker });
        assert_eq!(form_body(form), Ok(json!({ "source": source })));
    }
    for color in ["", "#fff", "#8296b4; background:red", "#12345g"] {
        assert_eq!(
            form_body(SourceForm { color: Some(color), ..codex_form() }),
            Err("Profile color must use a #RRGGBB value.".into())
        );
    }
    let long = "x".repeat(81);
    for form in [
        SourceForm { provider: "other", ..claude_form() },
        SourceForm { name: "", ..claude_form() },
        SourceForm { name: &long, ..claude_form() },
        SourceForm { name: "Name\n", ..claude_form() },
        SourceForm { data_dir: "relative", ..claude_form() },
        SourceForm { data_dir: "", ..claude_form() },
        SourceForm { launcher: "chatgpt", ..claude_form() },
        SourceForm { launcher: "/bin/chatgpt\0", ..claude_form() },
        SourceForm { identity: "id/name", ..claude_form() },
        SourceForm { projects_dir: "relative", ..claude_form() },
    ] {
        assert!(form_body(form).is_err(), "{form:?}");
    }
}

#[test]
fn home_folders_of_users() {
    assert_eq!(user_home(""), asb_core::platform::home_dir().ok());
    #[cfg(unix)]
    assert_eq!(user_home("root").as_deref(), Some("/root"));
    assert_eq!(user_home("nobody-has-this-name"), None);
}

#[test]
fn source_form_paths_on_windows() {
    let body = |data_dir: &str| {
        let home = |name: &str| name.is_empty().then(|| "C:\\Users\\me".into());
        let body = source_form_body(&SourceForm { data_dir, ..codex_form() }, Platform::Windows, home);
        body.map(|body| body["source"]["dataDir"].as_str().unwrap().to_owned()).ok()
    };
    assert_eq!(body("~\\.codex").as_deref(), Some("C:\\Users\\me\\.codex"));
    assert_eq!(body("~/.codex").as_deref(), Some("C:\\Users\\me/.codex"));
    assert_eq!(body("D:\\codex").as_deref(), Some("D:\\codex"));
    assert_eq!(body("\\\\server\\share\\codex").as_deref(), Some("\\\\server\\share\\codex"));
    for path in ["/codex", "\\codex", "D:codex", "codex"] {
        assert_eq!(body(path), None, "{path}");
    }
}

#[test]
fn source_form_sends_remote_claude_only_for_claude_and_only_known_values() {
    let sent = |form: SourceForm| form_body(form).map(|body| body["source"].get("remoteClaude").cloned());
    for value in ["auto", "bridge", "native"] {
        assert_eq!(sent(SourceForm { remote_claude: Some(value), ..claude_form() }), Ok(Some(value.into())));
    }
    assert_eq!(sent(claude_form()), Ok(None));
    assert_eq!(sent(SourceForm { remote_claude: Some("native"), ..codex_form() }), Ok(None));
    for value in ["Auto", "", "remote"] {
        let error = "Remote Claude sessions must be Automatic, Through ASB, or Claude Remote Control only.";
        assert_eq!(sent(SourceForm { remote_claude: Some(value), ..claude_form() }), Err(error.into()));
    }
    let values = |source: Row| source_edit_values(&source);
    assert_eq!(values(row! { "id": "claude" })[10], "auto");
    assert_eq!(values(row! { "id": "claude", "remoteClaude": "native" })[10], "native");
    assert_ne!(values(row! { "id": "claude" }), values(row! { "id": "claude", "remoteClaude": "bridge" }));
}

/// The body checks of the OpenCode, Antigravity CLI, Pi, and MiniMax Code tests
#[test]
fn only_the_default_source_of_the_other_apps_is_accepted() {
    for (app, label, data_dir) in [
        ("opencode", "OpenCode", "/data/opencode"),
        ("antigravity", "Antigravity CLI", "/state/asb/agy"),
        ("pi", "Pi", "/state/asb/pi"),
        ("mcode", "MiniMax Code", "/state/asb/minimax"),
    ] {
        let form = SourceForm { provider: app, name: label, data_dir, identity: app, ..SourceForm::default() };
        for enabled in [true, false] {
            let source = json!({
                "id": app, "provider": app, "label": label, "dataDir": data_dir, "launcher": "", "enabled": enabled
            });
            assert_eq!(form_body(SourceForm { enabled, ..form }), Ok(json!({ "source": source })));
        }
        for identity in ["", "codex", &format!("{app}-2")] {
            let error = Err("Choose an app and its Enabled setting.".into());
            assert_eq!(form_body(SourceForm { identity, ..form }), error);
        }
    }
    let form = SourceForm {
        provider: "opencode",
        name: " Work ",
        data_dir: "/data/opencode",
        identity: "opencode",
        projects_dir: "/ignored",
        color: Some("#899e91"),
        show_marker: Some(true),
        ..SourceForm::default()
    };
    let source = json!({
        "id": "opencode", "provider": "opencode", "label": "Work", "dataDir": "/data/opencode", "launcher": "",
        "enabled": false, "color": "#899e91", "showMarker": true,
    });
    assert_eq!(form_body(form), Ok(json!({ "source": source })));
    assert_eq!(SOURCE_PROVIDERS, ["codex", "claude-desktop-code"]);
}

#[test]
fn pi_and_mcode_name_icon_order_and_query() {
    assert_eq!((app_name("pi"), app_name("mcode")), (Some("Pi"), Some("MiniMax Code")));
    assert_eq!((provider_icon("pi"), provider_icon("mcode")), ("asb-pi-symbolic", "asb-mcode-symbolic"));
    assert_eq!(APP_ORDER, ["codex", "claude-desktop-code", "opencode", "pi", "mcode"]);
    for (prefix, app) in [("pi:", "pi"), (" PI : ", "pi"), ("mcode:", "mcode"), (" MCODE : ", "mcode")] {
        assert_eq!(provider_query(&format!("{prefix}FIND")), ("find".into(), Some(app)));
    }
    assert_eq!(
        no_open_title(&row! { "provider": "pi", "surface": "cli" }),
        "ASB cannot open this Pi session. Open Pi in a terminal."
    );
    assert_eq!(
        no_open_title(&row! { "provider": "mcode", "surface": "cli" }),
        "ASB cannot open this MiniMax Code session. Open MiniMax Code in a terminal."
    );
}

/// D-33: the baseline takes such a text as `pi:`, and then no draw of the board works.
#[test]
fn a_prefix_with_a_turkish_i_is_plain_text() {
    for name in ["pı", "Pı", "pİ", "Pİ"] {
        let row = |id: &str, provider: &str, title: String| row! { "id": id, "provider": provider, "title": title, "state": "idle" };
        for text in [format!("{name}:x"), format!("{name} : x")] {
            let rows = [
                row("codex", "codex", format!("About {text}")),
                row("pi", "pi", format!("About {text}")),
                row("other", "pi", "x".into()),
            ];
            for query in [text.clone(), format!(" \t{text}\n")] {
                assert_eq!(provider_query(&query), (py::casefold(&text), None), "{query:?}");
                assert_eq!(sorted(&threads(&rows), search(&query)), "codex pi", "{query:?}");
                // The app filter stays.
                assert_eq!(sorted(&threads(&rows), of_app("codex", search(&query))), "codex", "{query:?}");
            }
        }
    }
}

#[test]
fn a_filter_dot_drops_a_peer_color_that_is_not_a_color() {
    // A group member can send this sourceColor; filter_profiles copies it into the filter model.
    let color = "#000; } window { background: url(\"https://example.invalid/x.png\"); } .x {";
    let model = filter_profiles(&threads(&[row! {
        "id": "m:m1:a", "remote": true, "machineId": "m1", "provider": "codex", "sourceId": "codex", "state": "idle",
        "sourceColor": color,
    }]));
    let shown = &model[1].apps[0].profiles[0].color;
    assert_eq!(shown, color);
    assert_eq!(hex_color(&shown.as_str().into()), None);
}

#[test]
fn source_name_search_keeps_app_prefix_archive_and_pending_filters() {
    let personal = "ChatGPT Personal";
    let board = threads(&[
        row! { "id": "main", "provider": "codex", "sourceLabel": "Codex", "state": "idle" },
        row! { "id": "personal", "provider": "codex", "sourceLabel": personal, "state": "working" },
        row! {
            "id": "claude", "provider": "claude-desktop-code", "sourceLabel": "Claude Personal", "state": "idle",
            "pending": true,
        },
        row! {
            "id": "archived", "provider": "codex", "sourceLabel": personal, "state": "working", "archived": true,
        },
    ]);
    assert_eq!(sorted(&board, search("PERSONAL")), "claude personal");
    assert_eq!(shown(&board, of_app("codex", search("Personal"))), "personal");
    assert_eq!(shown(&board, of_app("claude-desktop-code", search("cx:Personal"))), "personal");
    assert_eq!(shown(&board, of_app("codex", search("cl:Personal"))), "claude");
    assert_eq!(shown(&board, pending(search("Personal"))), "claude");
    let working = BoardFilter { query: "Personal".into(), ..in_states(["working"]) };
    assert_eq!(shown(&board, pending(working)), "claude personal");
    assert_eq!(sorted(&board, of_app("codex", archived(search("Personal")))), "archived personal");
}

#[test]
fn a_discard_waits_half_a_second_after_a_read() {
    for action in ["discard-result", "keep-result"] {
        assert!(ignore_discard_after_read(action, Some(10.0), 10.1));
        assert!(!ignore_discard_after_read(action, Some(10.0), 10.5));
        assert!(!ignore_discard_after_read(action, None, 10.0));
    }
    assert!(!ignore_discard_after_read("mark-unread", Some(10.0), 10.1));
}

#[test]
fn ellipsis_cut_ends_right_after_the_last_visible_character() {
    // Cascadia Code NF at 13 px has a 7.64 px advance; Pango's own cut at the Compact capture widths left a space before the ….
    let measure = |text: &str| py::char_len(text) as f64 * 7.64;
    for (title, width, shown) in [
        ("Which tax region should invoices use?", 138.0, "Which tax region…"),
        ("Regenerate the API client", 99.0, "Regenerate…"),
        ("Migrate the old settings file", 137.0, "Migrate the old…"),
        ("Write the release notes for 2.4", 158.0, "Write the release n…"),
        ("Short", 100.0, "Short"),
        // Exactly fits.
        ("Short", 5.0 * 7.64, "Short"),
        ("Too long", 3.0, "…"),
        ("   spaced", 2.0 * 7.64, "…"),
        // A cut never falls before a combining mark or inside a joined emoji.
        ("cafe\u{301} bar", 5.0 * 7.64, "caf…"),
        ("ab\u{1F469}\u{200d}\u{1F4BB}cd", 5.0 * 7.64, "ab…"),
    ] {
        assert_eq!(ellipsis_cut(title, width, measure), shown);
    }
}

#[test]
fn card_title_folds_space_and_cuts_long_titles() {
    let a = |count: usize| "a".repeat(count);
    let b = "b".repeat(10);
    let limit = CARD_TITLE_CHARS;
    for (title, shown) in [
        ("Fix the board".into(), "Fix the board".into()),
        ("  Fix\n the\t board  ".into(), "Fix the board".into()),
        ("".into(), "Untitled session".into()),
        (" \n ".into(), "Untitled session".into()),
        (a(limit), a(limit)),
        (a(limit + 1), a(limit - 1) + "…"),
        (a(5000), a(limit - 1) + "…"),
        // No space before the ….
        (format!("{} {b}", a(limit - 2)), a(limit - 2) + "…"),
        // The emoji stays whole.
        (format!("{}😀{b}", a(limit - 2)), a(limit - 2) + "😀…"),
    ] {
        assert_eq!(card_title(&title), shown);
    }
}

#[test]
fn unknown_cards_say_why_and_a_process_end_has_its_own_alert_words() {
    let model = |row: &Row| tooltip_model(row, 100_000.0, "/home/test", "", false, true);
    let base = row! {
        "id": "a", "state": "unknown", "title": "Chat", "providerLabel": "Claude Desktop Code", "canOpen": true,
    };
    let process_end = "The Claude Code process ended during a task.";
    for reason in [
        process_end,
        "The last task has no recent signal.",
        "A linked child has no current task signal.",
        "No current task signal is available.",
    ] {
        let value = model(&with(&base, row! { "reason": reason }));
        assert_eq!((value.indicator, value.note.as_str()), (None, reason));
        assert!(value.state_text.starts_with("Unknown · "));
        assert_eq!(tooltip_description(&value).matches(reason).count(), 1);
    }
    let ended = with(&base, row! { "reason": process_end, "processEnded": true });
    let unread = with(
        &ended,
        row! {
            "unread": true, "pending": true, "alert": true, "failedAttention": true, "pendingSource": "observed-failure",
        },
    );
    let words = "The Claude Code process ended during a task. Not read yet.";
    let value = model(&unread);
    assert_eq!((value.indicator, value.note.as_str()), (Some(RowMark::Alert), words));
    assert!(value.state_text.starts_with("Unknown · "));
    assert!(tooltip_description(&value).contains(words));
    assert!(!tooltip_description(&value).contains("Failed"));
    assert_eq!(attention_indicator(&unread, false), Some(RowMark::Alert));
    // In the drawer the stored mark is a dot with the same words.
    let drawer = with(&unread, row! { "unread": false, "alert": false, "drawer": true });
    assert_eq!(tooltip_model(&drawer, 100_000.0, "/home/test", "", true, true).note, words);
    assert_eq!(model(&ended).note, process_end);
    let failed = row! { "reason": "x", "unread": true, "alert": true, "lastOutcome": "failed" };
    assert_eq!(model(&with(&base, failed)).note, "Failed. Not read yet.");
}

/// The filter part; the switches of the window are in a later part.
#[test]
fn pending_adds_to_working_and_not_to_other_states() {
    let board = threads(&[
        row! { "id": "codex-working", "provider": "codex", "state": "working", "pending": true },
        row! { "id": "claude-working", "provider": "claude-desktop-code", "state": "working", "pending": true },
        row! { "id": "codex-active", "provider": "codex", "state": "working" },
        row! { "id": "codex-idle", "provider": "codex", "state": "idle", "pending": true },
        row! { "id": "archived", "provider": "codex", "state": "working", "pending": true, "archived": true },
    ]);
    let every = "claude-working codex-active codex-idle codex-working";
    assert_eq!(sorted(&board, all()), every);
    assert_eq!(sorted(&board, pending(all())), "claude-working codex-idle codex-working");
    assert_eq!(sorted(&board, pending(in_states(["working"]))), every);
    assert_eq!(sorted(&board, in_states(["working"])), "claude-working codex-active codex-working");
    assert_eq!(sorted(&board, in_states(["working", "idle"])), every);
}

#[test]
fn working_pending_union_keeps_unread_and_other_filters() {
    let rows = [
        row! { "id": "working-read", "state": "working", "title": "Find work" },
        row! { "id": "working-unread", "state": "working", "unread": true, "pending": true },
        row! { "id": "idle-unread", "state": "idle", "unread": true, "title": "Find idle" },
        row! { "id": "waiting-attention", "state": "waiting", "questionAttention": true },
        row! { "id": "unknown-unread", "state": "unknown", "unread": true },
        row! { "id": "idle-read", "state": "idle" },
        row! { "id": "native-only", "state": "unknown", "nativeUnread": true },
        row! { "id": "archived-unread", "state": "idle", "unread": true, "archived": true },
        row! {
            "id": "claude-unread", "provider": "claude-desktop-code", "state": "idle", "unread": true,
            "title": "Find Claude",
        },
    ]
    .map(|row| with(&row! { "provider": "codex" }, row));
    let working = || pending(in_states(["working"]));
    assert_eq!(sorted(&threads(&[rows[0].clone(), rows[2].clone()]), working()), "idle-unread working-read");
    let board = threads(&rows);
    let codex = "idle-unread unknown-unread waiting-attention working-read working-unread";
    assert_eq!(sorted(&board, working()), format!("claude-unread {codex}"));
    assert_eq!(sorted(&board, in_states(["working"])), "working-read working-unread");
    assert_eq!(shown(&board, pending(all())), "working-unread");
    assert_eq!(shown(&board, pending(in_states(["working", "idle"]))), "working-unread");
    assert_eq!(sorted(&board, of_app("codex", working())), codex);
    let find = |query: &str| of_app("codex", BoardFilter { query: query.into(), ..working() });
    assert_eq!(sorted(&board, find("find")), "idle-unread working-read");
    assert_eq!(shown(&board, find("cl:find")), "claude-unread");
    assert_eq!(sorted(&board, archived(working())), format!("archived-unread claude-unread {codex}"));
}

#[test]
fn board_zoom_levels_css_and_layout() {
    assert_eq!([-3, -1, 0, 1, 2, 9].map(|steps| zoom_step(100, steps)), [80, 90, 100, 110, 125, 200]);
    assert_eq!(zoom_step(80, -1), 80);
    // An unknown level counts from 100.
    assert_eq!(zoom_step(123, 1), 110);
    assert_eq!(zoom_wheel_step(0.0, -1.0, false), (1, 0.0));
    assert_eq!(zoom_wheel_step(0.0, 0.5, false), (0, 0.5));
    assert_eq!(zoom_wheel_step(0.5, 0.5, false), (-1, 0.0));
    assert_eq!(zoom_wheel_step(0.0, 39.0, true), (0, 39.0));
    assert_eq!(zoom_wheel_step(39.0, 1.0, true), (-1, 0.0));
    let css = "\
.asb-column-flow .asb-session { min-height: 22px; font-size: 13px; padding: 2px; }
.asb-column-flow.asb-comfortable .asb-session { min-height: 68px; }
.asb-column-flow.asb-preferences .asb-x { font-size: 13px; }
.asb-tooltip { font-size: 12px; }
";
    assert_eq!(zoom_css(css, 100), css);
    assert_eq!(
        zoom_css(css, 150),
        "\
.asb-column-flow:not(.asb-preferences) .asb-session { min-height: 33px; font-size: 20px; padding: 2px; }
.asb-column-flow.asb-preferences .asb-session { min-height: 22px; font-size: 13px; padding: 2px; }
.asb-column-flow:not(.asb-preferences).asb-comfortable .asb-session { min-height: 102px; }
.asb-column-flow.asb-preferences.asb-comfortable .asb-session { min-height: 68px; }
.asb-column-flow.asb-preferences .asb-x:not(.asb-zoom-none) { font-size: 13px; }
.asb-tooltip:not(.asb-zoom-none) { font-size: 18px; }
"
    );
    for value in [100, 80, 200] {
        assert_eq!(validate_zoom(&value.into()), Ok(value));
    }
    for value in [json!(0), json!(95), json!(100.0), json!(true), json!("100"), json!(null)] {
        assert!(validate_zoom(&value).is_err(), "{value}");
    }
    let file = LayoutFile::new();
    file.save(Some(240), |layout| layout.zoom = 125).unwrap();
    assert_eq!((file.content()["zoom"].as_i64(), file.read().zoom), (Some(125), 125));
    // A save that names no zoom keeps the saved one.
    file.save(Some(300), |_| ()).unwrap();
    assert_eq!(file.read().zoom, 125);
    file.save(None, |layout| layout.zoom = 100).unwrap();
    assert!(!file.exists());
    file.put(row! { "zoom": 95 });
    assert_eq!(file.error(), "The board zoom must be 80, 90, 100, 110, 125, 150, 175, or 200 percent.");

    let path = "/\u{2060}example/\u{200b}a-\u{2060}b/\u{200b}c_\u{2060}d.\u{2060}e";
    assert_eq!(tooltip_path_text("/example/a-b/c_d.e"), path);
    let long = "a".repeat(200);
    assert_eq!(tooltip_path_text(&format!("/{long}")), format!("/\u{2060}{long}"));
    let note = "Asks a question. Open the chat to\u{a0}answer.";
    assert_eq!(tooltip_note_text("Asks a question. Open the chat to answer."), note);
    // Accessible description keeps plain text without joiners or no-break spaces.
    let row = row! {
        "id": "x", "provider": "codex", "providerLabel": "Codex", "title": "T", "cwd": "/example/a-b/c_d.e",
        "state": "waiting", "questionPending": true, "questionAttention": true, "pending": true, "canOpen": true,
        "updatedAtMs": MS - 60_000,
    };
    let model = tooltip_model(&row, NOW, "/home/example", "Could not open window.", false, false);
    assert!(!tooltip_description(&model).contains(['\u{2060}', '\u{200b}', '\u{a0}']));
}

/// The color part; the CSS of the tooltip is in a later part.
#[test]
fn tooltip_colors_keep_their_contrast() {
    let border = edge_color("#383838", "#ffffff", 0.15, &["#242424", &mix_color("#242424", "#ffffff", 0.07)]);
    assert!(contrast(&border, "#242424") >= 3.0 && contrast(&border, &mix_color("#242424", "#ffffff", 0.07)) >= 3.0);
    let [background, text, accent, muted, divider] =
        ["#10141c", "#e8eaee", "#7cc4ff", "#9aa4b2", "#232a36"].map(str::to_owned);
    let blue = ThemeColors { background, text, accent, muted, divider };
    let surface = mix_color(&blue.background, &blue.text, 0.06);
    let hover = highlight_color(&blue);
    let border = edge_color(&surface, &blue.text, 0.15, &[&blue.background, &hover]);
    assert!(contrast(&border, &blue.background) >= 3.0 && contrast(&border, &hover) >= 3.0);
    assert!(contrast(&contrast_floor(&blue.muted, &blue.text, &surface, 4.5), &surface) >= 4.5);
    // The separator is mixed toward muted text to at least 1.6:1 on the tooltip surface.
    assert!(contrast(&contrast_floor(&blue.divider, &blue.muted, &surface, 1.6), &surface) >= 1.6);
}

/// The body part of the row actions
#[test]
fn a_pin_moves_to_its_visible_neighbor() {
    let pin = |id: &str| row! { "id": id, "pinned": true };
    let rows = [pin("first"), pin("known/session"), pin("last"), row! { "id": "plain" }];
    let body = |target: &str, placement: &str| Some(json!({ "targetId": target, "placement": placement }));
    assert_eq!(pin_move_body(&rows, "known/session", true), body("first", "before"));
    assert_eq!(pin_move_body(&rows, "known/session", false), body("last", "after"));
    assert_eq!(pin_moves(&rows, "first"), Some((false, true)));
    assert_eq!(pin_moves(&rows, "known/session"), Some((true, true)));
    assert_eq!(pin_moves(&rows, "last"), Some((true, false)));
    let rows = [pin("known/session"), row! { "id": "plain" }];
    for id in ["known/session", "plain", "gone"] {
        assert_eq!((pin_move_body(&rows, id, true), pin_move_body(&rows, id, false)), (None, None));
        assert_eq!(pin_moves(&rows, id), None);
    }
}

#[test]
fn absolute_reference_fallback_and_reasons() {
    let off = |code: &str, extra: Row| absolute_reference(&with(&row! { "referenceUnavailable": code }, extra));
    let desk = || row! { "remote": true, "machineName": "Desk" };
    for (code, extra, reason) in [
        ("unknown-source", row! {}, "ASB does not know the profile of this session."),
        ("unknown-source", desk(), "Desk did not send the profile of this session."),
        ("no-machine-identity", row! {}, "This computer has no ASB machine ID. Run asb doctor."),
        ("ambiguous-source", row! {}, "More than one profile reads this session. ASB cannot pick one."),
        ("invalid-app-id", row! {}, "This session has an ID in a form that ASB does not know."),
        ("unsupported-type", row! {}, "This version of ASB does not know this app. Update ASB on this machine."),
        ("new-code", row! {}, NO_REFERENCE),
    ] {
        assert_eq!(off(code, extra), Err(reason.into()));
    }
    assert_eq!(absolute_reference(&row! { "referenceUnavailable": ["list"] }), Err(NO_REFERENCE.into()));
    let old = "The ASB engine is older. Quit ASB and start it again.";
    assert_eq!(absolute_reference(&row! {}), Err(old.into()));
    let long = "a".repeat(385);
    let lone = py::json_loads("\"\\ud800\"").unwrap();
    for bad in [
        json!("asb:0123/a b"),
        json!("asb:0123/a\nb"),
        json!(""),
        json!(long),
        json!("asb:0123/é"),
        lone,
        json!(null),
        json!(7),
    ] {
        assert_eq!(absolute_reference(&row! { "reference": bad }), Err(NO_REFERENCE.into()), "{bad}");
        let row = row! { "compactReference": bad, "reference": FULL_REFERENCE };
        assert_eq!(absolute_reference(&row), Ok(FULL_REFERENCE.into()), "{bad}");
        assert_eq!(absolute_reference(&row! { "compactReference": bad }), Err(NO_REFERENCE.into()), "{bad}");
        let reason = Err("ASB does not know the profile of this session.".into());
        assert_eq!(off("unknown-source", row! { "compactReference": bad }), reason);
    }
}

#[test]
fn config_dir_uses_home_or_xdg_on_linux_and_appdata_on_windows() {
    let roaming = "C:\\Users\\me\\AppData\\Roaming";
    let folder = |platform, home: &str, variables: &[(&str, &str)]| {
        let env = |name: &str| variables.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).into());
        config_dir(env, platform, home.as_ref())
    };
    for (variables, expected) in [
        (&[][..], "/home/me/.config/asb"),
        (&[("XDG_CONFIG_HOME", "")], "/home/me/.config/asb"),
        (&[("XDG_CONFIG_HOME", "/xdg")], "/xdg/asb"),
        (&[("XDG_CONFIG_HOME", "relative")], "relative/asb"),
        (&[("APPDATA", roaming)], "/home/me/.config/asb"),
    ] {
        assert_eq!(folder(Platform::Linux, "/home/me", variables), Path::new(expected));
    }
    let app_data = "C:\\Users\\me\\AppData\\Roaming\\asb";
    for variables in [
        &[][..],
        &[("APPDATA", roaming)],
        &[("APPDATA", "Roaming")],
        &[("APPDATA", roaming), ("XDG_CONFIG_HOME", "/xdg")],
    ] {
        assert_eq!(folder(Platform::Windows, "C:\\Users\\me", variables), Path::new(app_data));
    }
    assert_eq!((THEME_FILE, LAYOUT_FILE), ("theme.json", "layout.json"));
}

/// The baseline board uses the folder with the real bytes, not the one with U+FFFD that the engine has.
#[cfg(target_os = "linux")]
#[test]
fn the_files_are_in_a_config_folder_that_is_not_utf_8() {
    use std::os::unix::ffi::OsStrExt;

    let folder = tempfile::tempdir().unwrap();
    let xdg = folder.path().join(std::ffi::OsStr::from_bytes(b"x\xff"));
    let config =
        config_dir(|name| (name == "XDG_CONFIG_HOME").then(|| xdg.clone().into()), Platform::Linux, folder.path());
    let layout = BoardLayout { column_width: 300, ..BoardLayout::default() };
    write_layout(&config.join(LAYOUT_FILE), &layout).unwrap();
    assert_eq!(asb_core::folder::read_dir_sorted(folder.path()).unwrap().len(), 1);
    assert!(xdg.join("asb").join(LAYOUT_FILE).is_file());
    assert_eq!(read_layout(&config.join(LAYOUT_FILE)).unwrap().column_width, 300);
}

/// Also the cases of the usage backup test
#[test]
fn tooltip_path_shortens_a_windows_or_a_linux_home() {
    let windows = [
        ("C:\\Users\\me", "C:\\Users\\me", "~"),
        ("C:\\Users\\me", "C:\\Users\\me\\src\\ASB", "~\\src\\ASB"),
        ("C:\\Users\\me", "C:\\Users\\meow", "C:\\Users\\meow"),
        ("C:\\Users\\me", "C:\\Users\\meow\\src", "C:\\Users\\meow\\src"),
        ("C:\\Users\\me", "D:\\Users\\me\\src", "D:\\Users\\me\\src"),
        ("C:\\Users\\u", "C:\\Users\\u\\Backups", "~\\Backups"),
    ];
    let linux = [
        ("/home/me", "/home/me", "~"),
        ("/home/me", "/home/me/src/ASB", "~/src/ASB"),
        ("/home/me", "/home/meow/src", "/home/meow/src"),
        ("/home/me", "/home/me\\src", "/home/me\\src"),
        ("/home/u", "/home/u/.config/asb", "~/.config/asb"),
        ("/home/u", "/srv/backups", "/srv/backups"),
    ];
    for (home, path, expected) in windows.into_iter().chain(linux) {
        let model = tooltip_model(&row! { "cwd": path }, 0.0, home, "", false, true);
        assert_eq!((model.path.as_str(), model.full_path.as_str()), (expected, path));
    }
}

#[test]
fn window_sizes_read_and_write_next_to_the_layout() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(WINDOW_SIZES_FILE);
    let size = |width, height, is_maximized| WindowSize { width, height, is_maximized };
    let read = || read_window_sizes(&path);
    assert_eq!(read(), []);
    write_window_size(&path, "messages", size(1000, 700, false)).unwrap();
    let text = r#"{"version": 1, "messages": {"width": 1000, "height": 700, "maximized": false}}"#;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    write_window_size(&path, "usage", size(360, 16384, true)).unwrap();
    let both = [("messages", size(1000, 700, false)), ("usage", size(360, 16384, true))];
    assert_eq!(read(), both);
    // Values out of range or of an unknown kind change nothing.
    for (kind, size) in
        [("messages", size(359, 700, false)), ("messages", size(1000, 16385, false)), ("board", size(1000, 700, false))]
    {
        write_window_size(&path, kind, size).unwrap();
        assert_eq!(read(), both);
    }
    // A broken or invalid file gives no sizes and raises nothing; the next write makes a valid file.
    for text in [
        "{",
        "[]",
        r#"{"version": 2, "messages": {"width": 1000, "height": 700, "maximized": false}}"#,
        r#"{"version": 1, "messages": {"width": "1000", "height": 700, "maximized": false}}"#,
        r#"{"version": 1, "messages": {"width": 1000, "height": 700}}"#,
    ] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(read(), [], "{text}");
    }
    let text = r#"{"version": 1, "messages": [], "usage": {"width": 948, "height": 760, "maximized": false}}"#;
    std::fs::write(&path, text).unwrap();
    assert_eq!(read(), [("usage", size(948, 760, false))]);
    std::fs::write(&path, "{").unwrap();
    write_window_size(&path, "messages", size(968, 760, true)).unwrap();
    assert_eq!(read(), [("messages", size(968, 760, true))]);
}

/// D-38: the baseline does not catch the `RecursionError` of these files, and the port handles each one as a file that is not valid.
/// No baseline test: Python names the path only in the error of the open. The memory of a process opens and has nothing at its start.
#[cfg(target_os = "linux")]
#[test]
fn a_read_that_fails_after_the_open_has_an_error_without_the_path() {
    let texts = |path: &str| {
        let path = Path::new(path);
        let errors = [read_theme(path).err(), read_layout(path).err(), load_pets(path).err()];
        errors.map(|error| error.unwrap().to_string())
    };
    assert_eq!(texts("/proc/self/mem"), ["[Errno 5] Input/output error"; 3]);
    assert_eq!(texts("/proc/self"), ["[Errno 21] Is a directory: '/proc/self'"; 3]);
}

#[test]
fn files_that_are_nested_too_deep_are_not_valid() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("file.json");
    for (start, end, name) in [("[", "]", "array"), ("{\"a\":", "}", "object")] {
        let write = || std::fs::write(&path, format!("{}1{}", start.repeat(9999), end.repeat(9999))).unwrap();
        write();
        let text = format!("maximum recursion depth exceeded while decoding a JSON {name} from a unicode string");
        assert_eq!(read_theme(&path), Err(LayoutError::Invalid(text.clone())));
        assert_eq!(read_layout(&path), Err(LayoutError::Invalid(text.clone())));
        assert_eq!(load_pets(&path), Err(LayoutError::Invalid(format!("The pets file is not valid: {text}"))));
        assert_eq!(read_window_sizes(&path), []);
        let size = WindowSize { width: 1000, height: 700, is_maximized: false };
        write_window_size(&path, "usage", size).unwrap();
        assert_eq!(read_window_sizes(&path), [("usage", size)]);
    }
}

#[test]
fn the_board_plays_windows_sounds() {
    let mut errors = Vec::new();
    let mut played = Vec::new();
    let mut play = |file: &str, platform, result: Result<(), String>| {
        let play = |path: &Path, flags: u32| {
            played.push((path.to_owned(), flags));
            result
        };
        play_board_sound(file, Path::new("package"), platform, play, &mut errors);
    };
    play("opencode_staplebops_02.wav", Platform::Windows, Ok(()));
    play("opencode_nope_03.wav", Platform::Windows, Err("no device".into()));
    play("opencode_nope_03.wav", Platform::Windows, Err("no device".into()));
    play("opencode_nope_03.wav", Platform::Linux, Ok(()));
    assert_eq!(String::from_utf8(errors).unwrap(), "ASB cannot play a sound: no device\n");
    let file = |name: &str| (["package", "assets", "sounds", name].iter().collect::<PathBuf>(), 0x20003);
    let nope = file("opencode_nope_03.wav");
    assert_eq!(played, [file("opencode_staplebops_02.wav"), nope.clone(), nope]);
}

/// No baseline test: 1.26.0 did not change PATH for the board.
#[test]
fn the_programs_of_the_windows_board_get_the_path_without_the_library_folder() {
    const FOLDER: &str = "C:\\msys64\\ucrt64\\bin";
    for (path, chosen) in [("C:\\Windows;D:\\x", FOLDER), ("C:\\Windows", "c:/msys64/ucrt64/BIN"), (FOLDER, FOLDER)] {
        let env = [("Path".to_owned(), path.to_owned())].into_iter().collect();
        let changed = with_library_folder(&env, Some(chosen));
        assert_eq!(path_without_library_folder(&changed["Path"], FOLDER), Some(path), "{path} {chosen}");
    }
    assert_eq!(path_without_library_folder(FOLDER, FOLDER), Some(""));
    for path in ["", "C:\\Windows;C:\\msys64\\ucrt64\\bin", "C:\\msys64\\ucrt64\\bin2;x", ";x"] {
        assert_eq!(path_without_library_folder(path, FOLDER), None, "{path}");
        assert_eq!(path_without_library_folder(path, ""), None, "{path}");
    }
}

#[test]
fn board_sound_files_match_the_engine_sounds() {
    let text = std::fs::read_to_string(Path::new(PACKAGE).join("rust/crates/asb-engine/src/sounds.rs")).unwrap();
    let mut names: Vec<&str> = text.split('"').filter(|part| part.ends_with(".wav")).collect();
    let mut files = BOARD_SOUND_FILES;
    names.sort_unstable();
    files.sort_unstable();
    assert_eq!(names, files);
}

#[test]
fn cli_open_resume_label_caption_and_number_key() {
    let row = row! { "id": "cli", "surface": "cli", "provider": "codex", "canOpen": false, "state": "idle" };
    assert!(is_view_only(&row));
    let row = with(&row, row! { "canResume": true });
    assert!(!is_view_only(&row));
    assert_eq!(RESUME_LABEL, "Resume in kitty");
    assert_eq!(tooltip(&row).flags, "CLI session. Resumes in a new kitty window.");
    let bounds = HashMap::from([("cli".to_owned(), (0.0, 0.0, 10.0, 10.0))]);
    assert_eq!(number_key_rows([&row], &bounds, (20.0, 20.0)), ["cli"]);
}

#[test]
fn opencode_open_target_badge_and_tooltip() {
    let row = row! { "provider": "opencode", "state": "idle", "opensInRune": true, "canOpen": true };
    let active = with(&row, row! { "inRune": true });
    assert_eq!(row_where(&active), Some(("asb-opencode-symbolic", "Rune".into())));
    assert_eq!(tooltip(&active).flags, "Open in Rune now.");
    assert_eq!(tooltip(&row).flags, "Opens in the OpenCode app.");
    let choice = with(&row, row! { "openChoice": true });
    assert_eq!(tooltip(&choice).flags, "Opens in the OpenCode app. Can open on the CLI.");
}
