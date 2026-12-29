//! `test/app-raise.test.mjs`: the two tests of kitty-window. The others go with app-raise.

use asb_core::kitty_window::{kitty_window_title, read_kitty_window_title};
use serde_json::{Value, json};

#[test]
fn the_kitty_title_read_takes_the_os_window_of_the_focused_id_and_falls_back_to_the_pid_only() {
    let reply = json!([
        { "id": 1, "wm_name": "kitty", "tabs": [{ "is_active": true, "title": "tab",
            "windows": [{ "id": 7, "is_active": true, "title": "OC | Session" }] }] },
        { "id": 2, "wm_name": "other", "tabs": [{ "windows": [{ "id": 8, "title": "OC | Other" }] }] },
    ]);
    let title = |reply: &Value, id: &str| kitty_window_title(reply, id);
    // The active window title; a tab title when the window has none; wm_name last.
    assert_eq!(title(&reply, "7").as_deref(), Some("OC | Session"));
    assert_eq!(title(&reply, "8").as_deref(), Some("OC | Other"));
    let no_title = json!([{ "wm_name": "wm name", "tabs": [{ "windows": [{ "id": 9, "title": "" }] }] }]);
    assert_eq!(title(&no_title, "9").as_deref(), Some("wm name"));
    // The focused id in no OS window: none.
    assert_eq!(title(&reply, "10"), None);
    // A too-long title is skipped for the next field, and no field gives none.
    let long = json!([{ "windows": [{ "id": 9, "title": "x".repeat(513) }] }]);
    assert_eq!(title(&json!([{ "wm_name": "short", "tabs": long }]), "9").as_deref(), Some("short"));
    assert_eq!(title(&json!([{ "tabs": long }]), "9"), None);
    for value in [json!(null), json!({}), json!([]), json!("x")] {
        assert_eq!(title(&value, "9"), None);
    }
}

#[test]
fn a_failed_or_bad_kitty_ls_read_gives_no_title() {
    let read = |answer: Result<&str, ()>| {
        read_kitty_window_title("unix:@kitty-1", "7", |args| {
            assert_eq!(args, ["@", "--to", "unix:@kitty-1", "ls"]);
            answer.map(str::to_owned)
        })
    };
    assert_eq!(read(Ok(r#"[{"tabs":[{"windows":[{"id":7,"title":"T"}]}]}]"#)).as_deref(), Some("T"));
    assert_eq!(read(Ok("not json")), None);
    assert_eq!(read(Err(())), None);
    assert_eq!(read(Ok("")), None);
}

/// No baseline test: a `null` that the baseline reaches makes it throw, so there is no title. One that it does not reach changes nothing.
#[test]
fn a_null_window_or_tab_before_the_active_one_gives_no_title() {
    let own = json!({ "id": 2, "title": "E", "is_active": true });
    let title = |tabs: Value| kitty_window_title(&json!([null, { "tabs": tabs }]), "2");
    assert_eq!(title(json!([{ "title": "L", "windows": [null, own], "is_active": true }])), None);
    assert_eq!(title(json!([{ "windows": [own, null], "is_active": true }])).as_deref(), Some("E"));
    assert_eq!(title(json!([{ "windows": [{ "id": 2, "title": "E" }, null], "is_active": true }])), None);
    assert_eq!(title(json!([null, { "windows": [own], "is_active": true }])), None);
    assert_eq!(title(json!([{ "windows": [own] }, null])), None);
    assert_eq!(title(json!([{ "windows": [own], "is_active": true }, null])).as_deref(), Some("E"));
}
