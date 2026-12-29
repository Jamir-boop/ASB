//! The texts of the public address in Preferences > AI accounts, and the file chooser of Preferences > Profiles, against the baseline, from `tests/fixtures/make-board-preferences.py`.

use asb_board::logic::row::Row;
use asb_board::prefs::connector::{tunnel_origin, tunnel_plan, tunnel_state};
#[cfg(unix)]
use asb_board::prefs::sources::{entry_text, start_folder};
use serde_json::{Value, json};

fn object(value: &Value) -> Row {
    value.as_object().cloned().unwrap()
}

#[test]
fn tunnel_state_and_step() {
    let mut status = object(&json!({ "platform": "linux", "funnel": "off" }));
    let port = json!(4678);
    assert_eq!(tunnel_state(&status, &port).unwrap(), "Public address: off");
    status.extend(object(&json!({ "funnel": "on", "publicUrl": "https://pc.example.net:8443" })));
    assert_eq!(tunnel_state(&status, &port).unwrap(), "Public address: on (https://pc.example.net:8443)");
    status["publicUrl"] = "https://pc.example.net/mcp/private".into();
    assert!(tunnel_state(&status, &port).is_err());
    let text = "Public address setup works on Linux only. Set up a tunnel to 4678 yourself.";
    assert_eq!(tunnel_state(&object(&json!({ "platform": "unsupported" })), &port).unwrap(), text);
    let commands = json!([["pkexec", "apt-get", "update"], ["pkexec", "apt-get", "install", "tailscale"]]);
    let plan = json!({ "next": "install", "text": "Install Tailscale.", "commands": commands });
    let lines = "pkexec apt-get update\npkexec apt-get install tailscale";
    assert_eq!(tunnel_plan(&object(&plan)).unwrap(), ("Install Tailscale.".into(), lines.into()));
}

#[test]
fn the_texts_of_the_public_address_match_the_baseline() {
    let data: Value = serde_json::from_str(include_str!("../fixtures/board-preferences.json")).unwrap();
    let cases = |name: &str| data[name].as_array().unwrap().iter();
    for case in cases("origins") {
        let reply = object(&json!({ "publicUrl": case[0] }));
        assert_eq!(tunnel_origin(&reply).ok(), case[1].as_str(), "{case}");
    }
    for case in cases("states") {
        assert_eq!(tunnel_state(&object(&case[0]), &case[1]).ok().as_deref(), case[2].as_str(), "{case}");
    }
    for case in cases("plans") {
        // A text that is no text fails in GTK, one line later.
        let expected = case[1][0].as_str().zip(case[1][1].as_str());
        let plan = tunnel_plan(&object(&case[0])).ok();
        assert_eq!(plan.as_ref().map(|(text, commands)| (text.as_str(), commands.as_str())), expected, "{case}");
    }
}

/// The fixture has one character for each byte.
#[cfg(unix)]
fn path_of(text: &Value) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;

    let bytes = text.as_str()?.chars().map(|char| u8::try_from(char).unwrap());
    Some(std::ffi::OsString::from_vec(bytes.collect()))
}

#[cfg(unix)]
#[test]
fn the_start_folder_of_the_file_chooser_matches_the_baseline() {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().to_str().unwrap();
    let place = |name: &str| folder.path().join(path_of(&name.into()).unwrap());
    for name in ["h/d", "h\u{e9}/d", "closed", "closed\u{e9}"] {
        fs::create_dir_all(place(name)).unwrap();
    }
    for name in ["h/f", "h\u{e9}/f"] {
        fs::write(place(name), "").unwrap();
    }
    symlink("loop", place("loop")).unwrap();
    symlink("h/d", place("link")).unwrap();
    let set_mode = |mode| {
        for name in ["closed", "closed\u{e9}"] {
            fs::set_permissions(place(name), PermissionsExt::from_mode(mode)).unwrap();
        }
    };
    set_mode(0);
    // The user `root` can read each folder.
    let is_root = fs::metadata(place("closed/x")).unwrap_err().kind() != std::io::ErrorKind::PermissionDenied;
    let data: Value = serde_json::from_str(include_str!("../fixtures/board-preferences.json")).unwrap();
    let mut different = Vec::new();
    for case in data["folders"].as_array().unwrap() {
        if is_root && case.to_string().contains("closed") {
            continue;
        }
        let with_root = |value: &Value| value.as_str().map(|text| text.replace("<root>", root).into());
        let home = with_root(&case[0]).as_ref().and_then(path_of);
        let text = case[1].as_str().unwrap().replace("<root>", root);
        let found = start_folder(&text, case[2].as_bool().unwrap(), home);
        let found = found.map(|folder| folder.map(std::path::PathBuf::into_os_string));
        let expected = match case[4].as_str() {
            Some(error) => Err(error.replace("<root>", root)),
            None => Ok(with_root(&case[3]).as_ref().and_then(path_of)),
        };
        if found != expected {
            different.push(format!("{case}: {found:?}"));
        }
    }
    set_mode(0o700);
    assert!(different.is_empty(), "{different:#?}");
}

#[cfg(unix)]
#[test]
fn the_text_of_a_chosen_path_matches_the_baseline() {
    let data: Value = serde_json::from_str(include_str!("../fixtures/board-preferences.json")).unwrap();
    for case in data["chosen"].as_array().unwrap() {
        let path = path_of(&case[0]).unwrap();
        let expected = case[1].as_str().ok_or_else(|| case[2].as_str().unwrap().to_owned());
        assert_eq!(entry_text(path.as_ref()), expected, "{case}");
    }
}
