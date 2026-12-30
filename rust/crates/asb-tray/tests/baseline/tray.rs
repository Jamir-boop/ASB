//! The tray as a program on a private bus.

use serde_json::{Value, json};

use super::bus::*;

fn property(name: &str) -> Value {
    json!([
        "call",
        "/StatusNotifierItem",
        "org.freedesktop.DBus.Properties",
        "Get",
        format!("('org.kde.StatusNotifierItem','{name}')")
    ])
}

fn click(id: i32) -> Value {
    json!(["call", "/MenuBar", "com.canonical.dbusmenu", "Event", format!("({id}, 'clicked', <''>, uint32 0)")])
}

fn activate() -> Value {
    json!(["call", "/StatusNotifierItem", "org.kde.StatusNotifierItem", "Activate", "(0,0)"])
}

const START: Counts = [1, 0, 0, 0, 0];
const NONE: Counts = [0; 5];

#[test]
fn icon_theme_path_is_the_checkout_icons_folder() {
    let result = play(&json!({"steps":[[property("IconThemePath"),{}]]}), &[START, NONE]);
    assert_eq!(result[1]["reply"], "(<'<root>/assets/icons'>,)");
    assert!(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../assets/icons/local.asb.AgentSwitchBoard.svg")
            .is_file()
    );
}

#[test]
fn panel_status_changes_emit_once_and_update_the_item_property() {
    let status = property("Status");
    let results = play(
        &json!({"steps":[[status,{}],[["own","panel"],{}],[status,{}],[["release","panel"],{}],[status,{}]]}),
        &[START, NONE, [0, 1, 0, 0, 0], NONE, [1, 1, 0, 0, 0], NONE],
    );
    // A passive icon reads no tooltip. The change to active reads it one time.
    assert!(results[2..4].iter().all(|step| step.get("requests").is_none()));
    assert_eq!(results[4]["requests"].as_array().unwrap().len(), 1);
    assert_eq!(results[4]["requests"][0][0], "GET /api/phone HTTP/1.1");
    for (index, name) in [(1, "Active"), (3, "Passive"), (5, "Active")] {
        assert_eq!(results[index]["reply"], format!("(<'{name}'>,)"));
        if index > 1 {
            assert_eq!(
                results[index - 1]["signals"],
                json!([["/StatusNotifierItem", "org.kde.StatusNotifierItem", "NewStatus", format!("('{name}',)")]])
            );
        }
    }
}

#[test]
fn tray_reads_asb_board_once_and_activate_opens_nothing_without_the_board() {
    for value in ["0", "1", ""] {
        let request = if value == "0" { NONE } else { START };
        let replies = json!({"*":ok(r#"{"shown":true}"#)});
        let results = play(
            &json!({"env":{"ASB_BOARD":value},"steps":[[activate(),replies],[click(1),replies]]}),
            &[START, request, request],
        );
        for step in &results[1..3] {
            assert_eq!(step.get("requests").is_some(), value != "0");
            assert!(step.get("launches").is_none());
        }
    }
}

#[test]
fn activate_and_open_show_the_open_board_and_start_a_launcher_only_without_one() {
    for action in [activate(), click(1), click(4)] {
        let mut steps = vec![];
        let mut counts = vec![START];
        for body in [r#"{"shown":true}"#, r#"{"shown":false}"#, r#"{"shown":1}"#, "[]", ""] {
            let response = if body.is_empty() { String::new() } else { ok(body) };
            steps.push(json!([action,{"*":response}]));
            counts.push([1, 0, 0, usize::from(steps.len() != 1), 0]);
        }
        let results = play(&json!({"env":{"ASB_OPEN_WINDOW":"usage"},"steps":steps}), &counts);
        for (i, step) in results[1..6].iter().enumerate() {
            let messages = action == click(4);
            let kind = if messages { "messages" } else { "board" };
            assert_eq!(step["requests"][0][2], format!(r#"{{"window":"{kind}"}}"#));
            if i == 0 {
                assert!(step.get("launches").is_none());
            } else {
                // The launcher has no file of the tray.
                assert_eq!(step["launches"][0][2], "0 /dev/null\n1 /dev/null\n2 /dev/null");
                let env = step["launches"][0][1].as_str().unwrap();
                assert!(!env.contains("ASB_SOURCE_TOKEN") && !env.contains("usage"));
                assert_eq!(env.contains("ASB_OPEN_WINDOW=messages"), messages);
            }
        }
    }
}

#[test]
fn quit_stops_the_engine_and_says_when_it_does_not_answer() {
    let results = play(
        &json!({"steps":[[click(3),{"/api/engine/stop":"hang"}],[property("ToolTip"),{}],[click(3),{"/api/engine/stop":ok("{}")}]]}),
        &[START, [1, 0, 0, 0, 1], NONE, START],
    );
    let token = format!("x-asb-source-token: {}", "ab".repeat(32));
    for step in [&results[1], &results[3]] {
        let request = &step["requests"][0];
        assert_eq!((&request[0], &request[2]), (&json!("POST /api/engine/stop HTTP/1.1"), &json!("{}")));
        assert!(request[1].as_array().unwrap().contains(&json!(token)), "{request}");
    }
    let error = results[1]["errors"][0].as_str().unwrap();
    assert!(error.starts_with("ASB tray cannot stop ASB: "), "{error}");
    assert_eq!(results[2]["reply"], "(<('', @a(iiay) [], 'ASB', 'Running.')>,)");
    assert_eq!((&results[3]["code"], results[3].get("errors")), (&json!(0), None));
    assert_eq!(results[4], json!({ "stdout": "" }));
}

#[test]
fn the_tray_ends_with_its_engine() {
    for (parent, is_refused, waited, code) in [
        ("shell", false, false, json!("gone")),
        // Another process than the parent has no death signal, so the check of the engine ends the tray. So does a refused death signal.
        ("other", false, true, json!(0)),
        ("shell", true, true, json!("gone")),
    ] {
        let program = json!({ "parent": parent, "refused": is_refused, "steps": [[["engine"], {}]] });
        let results = play(&program, &[START, NONE]);
        assert_eq!(results[1], json!({ "waited": waited, "code": code }), "{parent} {is_refused}");
    }
    let results = play(&json!({ "parent": "gone", "exit": 0, "steps": [] }), &[NONE]);
    assert_eq!(results[0], json!({ "code": 0 }));
}

#[test]
fn a_new_watcher_gets_the_icon_again() {
    let registered = json!(["('org.kde.StatusNotifierItem-<pid>-1',)"]);
    let results = play(
        &json!({ "before": [["own", "watcher", "ok"]], "steps": [[["release", "watcher"], {}], [["own", "watcher", "error"], {}]] }),
        &[[1, 0, 1, 0, 0], NONE, [0, 0, 1, 0, 1]],
    );
    assert_eq!((&results[0]["registrations"], &results[2]["registrations"]), (&registered, &registered));
    let error = "ASB tray cannot register its icon: GDBus.Error:org.example.Error: No icon, please.";
    assert_eq!(results[2]["errors"], json!([error]));
}

#[test]
fn a_tray_that_cannot_start_says_why_and_ends() {
    let bad_address = json!({ "DBUS_SESSION_BUS_ADDRESS": "made up" });
    for (program, error) in [
        (json!({ "taken": true }), "ASB tray cannot own org.kde.StatusNotifierItem-<pid>-1."),
        (json!({ "policy": "<deny own_prefix=\"org.kde\"/>" }), "gi.repository.GLib.GError: "),
        (json!({ "env": bad_address }), "ASB tray cannot connect to the session bus: "),
    ] {
        let mut program = program;
        (program["exit"], program["steps"]) = (json!(1), json!([]));
        let results = play(&program, &[[0, 0, 0, 0, 1]]);
        assert_eq!(results[0]["code"], 1, "{program}");
        assert!(results[0]["errors"][0].as_str().unwrap().starts_with(error), "{}", results[0]);
    }
    // A stderr that takes no text changes no exit code.
    let results = play(&json!({ "env": bad_address, "full": true, "exit": 1, "steps": [] }), &[NONE]);
    assert_eq!(results[0], json!({ "code": 1 }));
}

/// The end of the bus comes at each logout. With the extension, 1.26.0 writes the error of its last signal.
#[test]
fn the_tray_ends_with_exit_code_0_when_the_bus_is_killed() {
    let closed = "gi.repository.GLib.GError: g-io-error-quark: The connection is closed (18)";
    let host_ends = ([1, 0, 1, 0, 0], NONE, json!({ "code": 0 }));
    let extension_ends = ([1, 1, 0, 0, 0], [0, 0, 0, 0, 1], json!({ "code": 0, "errors": [closed] }));
    for (owner, (start, end, expected)) in
        [(json!(["own", "watcher", "ok"]), host_ends), (json!(["own", "panel"]), extension_ends)]
    {
        let results = play(&json!({ "before": [owner], "steps": [[["bus"], {}]] }), &[start, end]);
        assert_eq!(results[1..], [expected, json!({ "stdout": "" })], "{owner}");
    }
}

/// D-98: in 1.26.0 the first two clicks get no reply, and its timer never reads the tooltip again.
#[cfg(target_os = "linux")]
#[test]
fn a_click_without_a_free_thread_gets_a_reply_and_the_tray_goes_on() {
    use std::os::unix::fs::MetadataExt;

    if std::fs::metadata("/proc/self").unwrap().uid() == 0 {
        return println!("skipped: the limit of threads does not count for root");
    }
    let shown = json!({"*":ok(r#"{"shown":true}"#)});
    let results = play(
        &json!({"steps":[[["threads","none"],{}],[activate(),{}],[click(3),{}],[["threads","free"],{}],[activate(),shown]]}),
        &[START, NONE, [0, 0, 0, 0, 1], [0, 0, 0, 0, 1], NONE, START],
    );
    for step in &results[2..4] {
        assert_eq!(step, &json!({"reply":"()","errors":["RuntimeError: can't start new thread"]}));
    }
    assert_eq!(results[5]["reply"], "()");
    assert_eq!(results[5]["requests"][0][0], "POST /api/engine/show-window HTTP/1.1");
}

/// 1.26.0 reads the environment in the charset of the locale and gives it on in UTF-8, so its launcher gets other bytes (`cafÃ©`).
#[test]
fn the_launcher_gets_the_same_environment_in_a_locale_that_is_not_utf8() {
    let env = json!({"LC_ALL":"es_MX","X_GOOD":"café"});
    let not_shown = json!({"*":ok("{}")});
    let results = play(&json!({"env":env,"steps":[[click(1),not_shown]]}), &[START, [1, 0, 0, 1, 0]]);
    let env = results[1]["launches"][0][1].as_str().unwrap();
    assert!(env.contains("LC_ALL=es_MX\n") && env.ends_with("X_GOOD=café"), "{env}");
}
