//! Runs that need more than this PC always has. Start them with `--ignored`.

use asb::package::{PanelResult, check_node, check_runtime};

use super::*;

/// The real installer of 1.26.0 (`ASB_BASELINE`) with Node.js, on the folders of a made-up home.
fn baseline(home: &Home, command: &str) -> Value {
    let root = std::env::var("ASB_BASELINE").expect("ASB_BASELINE is the folder of 1.26.0.");
    let script = "const [root, command, dataDir, binDir] = process.argv.slice(1);
        const installer = await import(`${root}/scripts/asb-package.mjs`);
        const check = async () => ({ nodeExecutable: process.execPath, pythonExecutable: '/usr/bin/python3', boardOk: true, gnomeShell: 48 });
        const { log } = console;
        console.log = () => {};
        log(JSON.stringify(await installer[command]({ sourceRoot: root, dataDir, binDir, check })));";
    // The features of 1.26.0 find no agent program on this PATH.
    let node = Command::new("sh").args(["-c", "command -v node"]).output().unwrap().stdout;
    let mut node = Command::new(String::from_utf8(node).unwrap().trim());
    node.args(["--input-type=module", "-e", script, &root, command, &home.path("data"), &home.path("home/.local/bin")]);
    node.env_clear().env("PATH", home.path("programs")).env("HOME", home.path("home"));
    node.env("XDG_CONFIG_HOME", home.path("config")).env("XDG_STATE_HOME", home.path("state"));
    let output = node.output().unwrap();
    assert!(output.status.success(), "{command}: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

/// C-05 point 4 of the allowed differences: each version accepts the install and the record of the other.
#[test]
#[ignore = "needs Node.js and the folder of 1.26.0 in ASB_BASELINE"]
fn the_way_to_2_0_and_back_works_with_the_real_installer_of_1_26() {
    let home = Home { gnome_shell: "GNOME Shell 48.7\n", ..Home::with_board() };
    write_real_source(Path::new(&home.source));
    write(home.path("source/package.json"), "{\"version\":\"2.0.0\"}");
    let releases = || home.record()["releases"].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let is_empty = || tree(home.path("data")).is_empty() && !is_there(home.launcher());

    assert_eq!(baseline(&home, "install")["panel"], "added");
    assert_ne!(home.install().panel, PanelResult::Added);
    assert_eq!((releases(), home.record()["version"].clone()), (vec!["1.26.0".into(), "2.0.0".into()], json!("2.0.0")));
    let back = baseline(&home, "install");
    assert_eq!((&back["version"], &back["retainedBackup"]), (&json!("1.26.0"), &Value::Null));
    assert!(fs::read_to_string(home.launcher()).unwrap().contains("/releases/1.26.0/scripts/asb'"));
    assert_eq!(home.install().retained_backup, None);
    assert!(fs::read_to_string(home.launcher()).unwrap().contains("/releases/2.0.0/scripts/asb'"));
    assert_eq!(tree(home.release()).into_keys().collect::<Vec<_>>(), release_files(SYSTEM));
    assert_eq!(baseline(&home, "uninstall")["kept"], json!([]));
    assert!(is_empty());

    home.install();
    baseline(&home, "install");
    assert_eq!(home.uninstall().kept, <[String; 0]>::default());
    assert!(is_empty());
}

/// The real `scripts/asb` of 1.26.0 and the port choose the same Node.js, or none.
#[test]
#[ignore = "needs Node.js and the folder of 1.26.0 in ASB_BASELINE"]
fn the_installer_chooses_the_node_of_the_launcher_of_1_26() {
    let home = Home::new();
    let node = Command::new("node").args(["-p", "process.execPath"]).output().unwrap().stdout;
    let node = String::from_utf8(node).unwrap().trim().to_owned();
    // The launcher starts this script with the Node.js that it chose.
    write(home.path("launcher/scripts/asb.mjs"), "console.log(process.env.ASB_NODE); console.log(process.execPath);");
    let launcher = format!("{}/scripts/asb", std::env::var("ASB_BASELINE").unwrap());
    fs::copy(launcher, home.path("launcher/scripts/asb")).unwrap();

    let old = "--import 'data:text/javascript,Object.defineProperty(process,\"versions\",{value:{node:\"19.9.0\"}})'";
    for (name, option) in [("good", ""), ("old", old), ("without-sqlite", "--no-experimental-sqlite")] {
        write_program(home.path(name), &format!("#!/bin/sh\nexec '{node}' {option} \"$@\"\n"));
    }
    write_program(home.path("broken"), "No program.\n");
    write(home.path("not-executable"), "#!/bin/sh\n");
    let depth = std::env::current_dir().unwrap().components().count() - 1;
    let relative = "../".repeat(depth) + home.path("good").strip_prefix('/').unwrap();
    let own = ["good", "old", "without-sqlite", "broken", "not-executable", "source"].map(|name| home.path(name));
    let places = [home.path("programs/node"), home.path("home/.local/bin/node")];
    let put = |file: &str, from: &str| {
        let _ = fs::remove_file(file);
        if !from.is_empty() {
            fs::create_dir_all(Path::new(file).parent().unwrap()).unwrap();
            fs::copy(home.path(from), file).unwrap();
        }
    };
    let path = home.path("programs");
    let mut cases = Vec::new();
    // The path of the shell stays as it is: a folder with `..`, more than one slash, or no start.
    let relative_folder = "../".repeat(depth) + &path[1..];
    for search in [format!("{path}/../programs"), format!("{path}//"), format!("/{path}/."), relative_folder] {
        cases.push((search, String::new(), "good", "", true));
    }
    for candidate in own.into_iter().chain([relative, String::new()]) {
        for on_path in ["good", "old", ""] {
            for of_user in ["good", "without-sqlite", ""] {
                for has_sqlite in [false, true] {
                    cases.push((path.clone(), candidate.clone(), on_path, of_user, has_sqlite));
                }
            }
        }
    }
    let mut chosen = std::collections::BTreeSet::new();
    let mut env = home.env.clone();
    for (path, candidate, on_path, of_user, has_sqlite) in cases {
        put(&places[0], on_path);
        put(&places[1], of_user);
        let _ = fs::remove_file(home.path("programs/sqlite3"));
        if has_sqlite {
            write_program(home.path("programs/sqlite3"), "#!/bin/sh\n");
        }
        let mut launcher = Command::new(home.path("launcher/scripts/asb"));
        launcher.args(["--package", "install"]).env_clear().env("HOME", home.path("home"));
        let output = launcher.env("PATH", &path).env("ASB_NODE", &candidate).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let wanted = output.status.success().then(|| {
            let (node, program) = stdout.trim_end().split_once('\n').unwrap();
            (if node.starts_with('/') { node } else { program }.to_owned(), program.to_owned())
        });
        env.insert("ASB_NODE".into(), candidate.clone());
        // The PATH that the launcher sets.
        env.insert("PATH".into(), format!("{path}:/usr/local/bin:/usr/bin:/bin"));
        let check = home
            .with(|options| check_runtime(&PackageOptions { env: &env, check_node: &check_node, ..options }).unwrap());
        let found = check.node_executable.zip(check.node_program);
        assert_eq!(found, wanted, "{path} {candidate} {on_path} {of_user} {has_sqlite}");
        chosen.insert(found.map(|(node, _)| node));
    }
    assert!(chosen.len() >= 5, "{chosen:?}");
}

/// Plays installs on a file system with less and less space.
#[test]
#[ignore = "needs unshare with user namespaces"]
fn a_full_disk_leaves_the_previous_install() {
    const FOLDER: &str = "ASB_TEST_SMALL_DISK";
    let Ok(folder) = std::env::var(FOLDER) else {
        let folder = tempfile::tempdir().unwrap();
        let test = "live::a_full_disk_leaves_the_previous_install";
        let mut unshare = Command::new("unshare");
        unshare.args(["--user", "--map-root-user", "--mount", "sh", "-c"]);
        unshare.arg(format!(
            "mount -t tmpfs -o size=8m none \"${FOLDER}\" && exec \"$0\" {test} --exact --ignored --nocapture"
        ));
        unshare.arg(std::env::current_exe().unwrap()).env(FOLDER, folder.path());
        let output = unshare.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        return assert!(output.status.success() && stdout.contains("1 passed"), "{output:?}");
    };
    for had_install in [false, true] {
        let mut home = Home { gnome_shell: "GNOME Shell 48.7\n", ..Home::with_board() };
        home.env["XDG_DATA_HOME"] = format!("{folder}/data");
        let data = || tree(format!("{folder}/data"));
        if had_install {
            home.install();
        }
        write(home.path("source/README.md"), "New.\n");
        write(home.path("source/gnome-shell/model.js"), "New.\n");
        home.env["ASB_NODE"] = home.path("programs/openssl");
        let before = data();
        let launcher = fs::read(home.launcher()).ok();
        let filler = format!("{folder}/filler");
        // The file that takes the whole disk gets smaller by one block each time.
        let block = vec![1_u8; 4096];
        let mut size = 0;
        let mut file = fs::File::create(&filler).unwrap();
        while io::Write::write_all(&mut file, &block).is_ok() {
            size += block.len() as u64;
        }
        let mut failures = 0;
        while let Err(error) = home.try_install() {
            assert!(error.to_string().starts_with("ENOSPC: no space left on device, "), "{error}");
            assert_eq!(data(), before, "{failures}");
            assert_eq!(fs::read(home.launcher()).ok(), launcher, "{failures}");
            assert!(!is_there(format!("{folder}/data/asb/.install-lock")));
            failures += 1;
            size -= block.len() as u64;
            file.set_len(size).unwrap();
        }
        assert!(failures > 80, "{failures}");
        assert_eq!(home.uninstall().kept, <[String; 0]>::default());
        fs::remove_file(filler).unwrap();
        fs::remove_dir_all(format!("{folder}/data")).unwrap();
    }
}
