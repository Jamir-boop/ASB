//! The settings and the menu.

use asb_tray::{menu::*, settings::*, tray::tooltip_text};
use serde_json::json;
use std::path::Path;

#[test]
fn engine_settings_need_every_valid_value() {
    for row in super::TABLE["settings"].as_array().unwrap() {
        let env = row[0].as_object().unwrap().iter().map(|(k, v)| (k.into(), v.as_str().unwrap().into())).collect();
        let got = Settings::of_env(&env).map(|s| json!([s.engine_pid, s.url, s.token, s.launcher]));
        assert_eq!(json!(got), row[1]);
    }
}

#[test]
fn tooltip_text_shows_phone_access_only_when_it_runs() {
    assert_eq!(tooltip_text(&json!({"running":true})), "Running. Phone access on.");
    for phone in json!([{"running":false},{"running":"yes"},{},null,[]]).as_array().unwrap() {
        assert_eq!(tooltip_text(phone), "Running.");
    }
}

#[test]
fn menu_layout_has_open_messages_usage_a_separator_and_quit() {
    assert_eq!(
        menu_items(true),
        &[
            (0, "children-display", "submenu"),
            (1, "label", "Open ASB"),
            (4, "label", "Messages"),
            (5, "label", "Usage"),
            (2, "type", "separator"),
            (3, "label", "Quit ASB")
        ]
    );
}

#[test]
fn layout_value_builds_dbusmenu_variants() {
    let v = layout_reply(menu_items(true));
    assert_eq!(v.type_().as_str(), "(u(ia{sv}av))");
    assert_eq!(v.child_value(1).child_value(2).child_value(0).type_().as_str(), "v");
}

#[test]
fn launch_argv_uses_a_scope_only_under_systemd() {
    let path = Path::new("/opt/asb/bin/asb");
    assert_eq!(launch_argv(path, &vec![]), [path]);
    assert_eq!(
        launch_argv(path, &vec![("INVOCATION_ID".into(), "abc".into())]),
        ["systemd-run", "--user", "--scope", "--collect", "--quiet", "--", "/opt/asb/bin/asb"].map(Path::new)
    );
}

#[test]
fn launch_env_removes_the_engine_keys() {
    let env: Env =
        ["HOME", "ASB_NODE", "ASB_SOURCE_TOKEN", "ASB_ENGINE_PID", "ASB_ENGINE_URL", "ASB_LAUNCHER", "ASB_OPEN_WINDOW"]
            .into_iter()
            .map(|k| (k.into(), "x".into()))
            .collect();
    assert_eq!(launch_env(&env, None), env[..2]);
    assert_eq!(env.len(), 7);
}

#[test]
fn menu_action_maps_only_clicks_on_open_messages_usage_and_quit() {
    for (id, action) in
        [(1, Action::Show("board")), (4, Action::Show("messages")), (5, Action::Show("usage")), (3, Action::Quit)]
    {
        assert_eq!(menu_action(id, "clicked", true), Some(action));
        for event in ["opened", "hovered"] {
            assert_eq!(menu_action(id, event, true), None);
        }
    }
    for id in [0, 2] {
        assert_eq!(menu_action(id, "clicked", true), None);
    }
}

#[test]
fn without_the_board_the_menu_has_only_quit() {
    assert_eq!(menu_items(false), &[(0, "children-display", "submenu"), (3, "label", "Quit ASB")]);
    for id in [1, 4, 5] {
        assert_eq!(menu_action(id, "clicked", false), None);
    }
    assert_eq!(menu_action(3, "clicked", false), Some(Action::Quit));
}
