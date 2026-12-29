//! `asb bridge` compared with 1.26.0. `make-bridge-install.mjs` made each case, its result, and the decided differences; `ASB_BRIDGE_INSTALL=<file>`
//! plays another file.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use asb::bridge_install::{BridgeOptions, main, migrate, parse_debug_paths};
use asb_core::folder::read_dir_sorted;
use asb_core::platform::{Env, Platform};
use serde_json::{Value, json};

mod bridge_fixture;

use bridge_fixture::{FIXTURE, Hashes, Place, changes, text_of, with_hashes};

/// Each copy that an app file names is there; after an install or an uninstall of such an app, no other one is.
fn check_copies(place: &Place, is_change: bool) {
    let mut used = Vec::new();
    let mut waiting = vec![place.folder.clone()];
    while let Some(folder) = waiting.pop() {
        for name in read_dir_sorted(&folder).unwrap() {
            let file = format!("{folder}/{name}");
            let info = fs::symlink_metadata(&file).unwrap();
            if info.is_dir() && file != place.copies {
                waiting.push(file);
            } else if info.is_file() && matches!(&*name, "mcp_config.json" | "mcp.json" | "asb-bridge.json") {
                let text = String::from_utf8_lossy(&fs::read(&file).unwrap()).into_owned();
                let start = format!("{}/", place.copies);
                used.extend(text.split(&start).skip(1).map(|rest| rest.split_once('/').unwrap().0.to_owned()));
            }
        }
    }
    used.sort();
    used.dedup();
    for name in &used {
        let file = format!("{}/{name}/asb", place.copies);
        assert_eq!(fs::read(&file).unwrap(), b"program\n");
        for private in [&*file, Path::new(&file).parent().unwrap().to_str().unwrap(), &place.copies] {
            assert_eq!(fs::metadata(private).unwrap().mode() & 0o777, 0o700, "{private}");
        }
    }
    if is_change {
        let mut there = read_dir_sorted(&place.copies).unwrap_or_default();
        assert_eq!(there.iter().any(|name| name == "entries.json"), !used.is_empty());
        there.retain(|name| name != "entries.json");
        assert_eq!(there, used);
    }
}

type Command = fn(&[String], &BridgeOptions) -> std::io::Result<i32>;

fn play(case: &Value, folder: &str, root: &str, (command, failed): (Command, &str)) -> Result<(), String> {
    let env = case["env"].as_object().unwrap();
    // Without it an uninstall of mcode deletes the real mailbox of this user in /run/user.
    assert_eq!(env["XDG_RUNTIME_DIR"], "<D>/run");
    let text = |name: &str| env.get(name).and_then(Value::as_str).unwrap_or_default();
    let platform = match case["platform"].as_str().unwrap() {
        "win32" => Platform::Windows,
        "darwin" => Platform::MacOs,
        _ => Platform::Linux,
    };
    let place = |copies: &str| Place { folder: folder.into(), root: root.into(), copies: copies.into() };
    let copies = match platform {
        Platform::Windows if text("LOCALAPPDATA").starts_with('<') => "<D>/local/asb/asb-bridge/bin",
        Platform::Windows => "<D>/home/AppData/Local/asb/asb-bridge/bin",
        _ => "<D>/home/.local/share/asb-bridge/bin",
    };
    let place = place(&place("").fill(copies));
    fs::create_dir(folder).unwrap();
    place.write_state(&case["files"]);
    let env: Env = env.iter().map(|(name, value)| (name.clone(), place.fill(value.as_str().unwrap()))).collect();
    let program = format!("{root}/bin/asb");
    let proc_root = format!("{folder}/proc");
    let (out, err) = (RefCell::new(String::new()), RefCell::new(String::new()));
    let line = |text: &str, to: &RefCell<String>| *to.borrow_mut() += &format!("{text}\n");
    let (print, print_error) = (|text: &str| line(text, &out), |text: &str| line(text, &err));
    let options = BridgeOptions {
        platform,
        os_home: Some(&env["HOME"]),
        source_root: Some(root),
        program: Some(&program),
        proc_root: &proc_root,
        print: &print,
        print_error: &print_error,
        ..BridgeOptions::new(&env)
    };
    let mut hashes = Hashes::new();
    let mut before = place.snapshot(&mut hashes);
    for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        let args: Vec<String> =
            step["args"].as_array().unwrap().iter().map(|arg| place.fill(arg.as_str().unwrap())).collect();
        let code = command(&args, &options).unwrap_or_else(|error| {
            print_error(&format!("{failed}: {error}"));
            1
        });
        let after = place.snapshot(&mut hashes);
        let calls = fs::read_to_string(format!("{folder}/calls")).unwrap_or_default();
        let _ = fs::remove_file(format!("{folder}/calls"));
        let shown = |text: &str| with_hashes(&place.placeholders(text), &hashes);
        let calls = shown(&calls);
        // The parent folders of the private copies are new in 2.0.0.
        let is_other = |key: &String| !format!("{copies}/").starts_with(&format!("{key}/"));
        let tree: BTreeMap<_, _> = changes(&before, &after).into_iter().filter(|(key, _)| is_other(key)).collect();
        let wanted = step["tree"].as_object().unwrap().iter().map(|(key, value)| (key.clone(), value.clone()));
        let wanted: BTreeMap<_, _> = wanted.filter(|(key, _)| is_other(key)).collect();
        let found = json!({
            "code": code, "out": shown(&out.take()), "err": shown(&err.take()), "calls": calls.lines().collect::<Vec<_>>(), "tree": tree,
        });
        let wanted_calls = step["calls"].as_array().unwrap().iter();
        let wanted_calls: Vec<_> =
            wanted_calls.map(|call| format!("{} env={}", call[0].as_str().unwrap(), text_of(&call[1]))).collect();
        let wanted = json!({
            "code": step["code"], "out": step["out"], "err": step["err"], "calls": wanted_calls, "tree": wanted,
        });
        for key in ["code", "out", "err", "calls", "tree"] {
            if found[key] != wanted[key] {
                return Err(format!(
                    "step {index} {:?} {key}\n  found  {}\n  wanted {}\n  state {}",
                    step["args"], found[key], wanted[key], case["files"]
                ));
            }
        }
        let is_app = |arg: &String| matches!(&**arg, "--agy" | "--pi" | "--mcode");
        let is_change = matches!(args.first().map(String::as_str), Some("install" | "uninstall"));
        check_copies(&place, is_change && code == 0 && args.iter().any(is_app));
        before = after;
    }
    fs::remove_dir_all(folder).unwrap();
    Ok(())
}

/// Writes the made-up package without one of its files.
fn write_package(root: &str, missing: Option<&str>) {
    let mut files = FIXTURE["root"].as_object().unwrap().clone();
    files.insert("bin/asb".into(), "program\n".into());
    let files = files.into_iter().filter(|(name, _)| Some(&**name) != missing);
    let files: Value = files.map(|(name, text)| (format!("<R>/{name}"), text)).collect();
    Place { folder: String::new(), root: root.into(), copies: String::new() }.write_state(&files);
}

/// Plays all cases in four threads. `play` gets a case and a path for its folder.
fn play_all(cases: &Value, play: impl Fn(&Value, &str) -> Result<(), String> + Sync) {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
    let temporary = tempfile::tempdir().unwrap();
    let cases = cases.as_array().unwrap();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut faults = Vec::new();
        while let Some((index, case)) = {
            let index = next.fetch_add(1, Ordering::Relaxed);
            cases.get(index).map(|case| (index, case))
        } {
            let folder = temporary.path().join(format!("case-{index}"));
            if let Err(fault) = play(case, folder.to_str().unwrap()) {
                faults.push(format!("case {index} ({}): {fault}", case["env"]));
            }
        }
        faults
    };
    let faults: Vec<String> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4).map(|_| scope.spawn(work)).collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect()
    });
    assert!(faults.is_empty(), "{} of {}\n{}", faults.len(), cases.len(), faults[..faults.len().min(6)].join("\n\n"));
}

#[test]
fn commands_do_what_1_26_0_did() {
    let package = tempfile::tempdir().unwrap();
    let root = package.path().join("package").to_str().unwrap().to_owned();
    write_package(&root, None);
    play_all(&FIXTURE["cases"], |case, folder| play(case, folder, &root, (main, "ASB Bridge failed")));
}

#[test]
fn the_move_from_the_old_plugin_does_what_1_26_0_did() {
    let command: Command = |args, options| migrate(&args.iter().map(String::as_str).collect::<Vec<_>>(), options);
    play_all(&FIXTURE["migrations"], |case, folder| {
        let root = folder.replace("/case-", "/package-");
        write_package(&root, case["missing"].as_str());
        play(case, folder, &root, (command, "ASB Bridge migration failed"))
    });
}

#[test]
fn debug_paths_are_read_as_1_26_0_read_them() {
    for case in FIXTURE["debugPaths"].as_array().unwrap() {
        let text = case[0].as_str().unwrap();
        assert_eq!(json!(parse_debug_paths(text).into_iter().collect::<Vec<_>>()), case[1], "{text:?}");
    }
}
