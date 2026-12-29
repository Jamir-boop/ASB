//! 300 random stories of installs, uninstalls, and changes by the user, and the small functions of the panel, against 1.26.0
//! (`fixtures/make-package-install.mjs`). The state has only the files that both versions have: 2.0.0 has programs in place of scripts.

use std::collections::HashMap;
use std::os::unix::fs::symlink;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use asb::panel::{format_string_list, gnome_shell_major, parse_string_list};
use asb_core::js;

use super::*;

const RECORD: &str = "data/asb/install.json";
const RELEASES: &str = "data/asb/releases";

/// The name of a file of a package that 1.26.0 does not have.
fn is_new(file: &str) -> bool {
    ["bin/", "programs/", "bridge/bin/"].iter().any(|folder| file.starts_with(folder))
}

struct Story {
    temporary: TempDir,
    root: String,
    /// The hash of a file with the name of the root, and its hash without that name.
    hashes: HashMap<String, String>,
}

impl Story {
    fn new() -> Self {
        let temporary = tempfile::Builder::new().prefix("asb-oracle-it's ").tempdir().unwrap();
        let story = Self { root: text(temporary.path()), temporary, hashes: HashMap::new() };
        fs::create_dir_all(story.at("home")).unwrap();
        fs::create_dir_all(story.at("outside/icons")).unwrap();
        story.write("outside/file", "Outside file.\n");
        for name in ["node", "programs/openssl", "programs/xdg-open"] {
            write_program(story.at(name), "#!/bin/sh\n");
        }
        story.source(&json!({ "version": "2.0.0", "changes": {} }));
        story
    }

    fn at(&self, name: &str) -> String {
        text(self.temporary.path().join(name))
    }

    fn write(&self, name: &str, text: &str) {
        write(self.at(name), text);
        chmod(self.at(name), 0o644);
    }

    fn source(&self, value: &Value) {
        let _ = fs::remove_dir_all(self.at("source"));
        for file in RUNTIME_FILES {
            self.write(&format!("source/{file}"), &format!("{file}\n"));
        }
        for (name, bytes) in PROGRAMS.iter() {
            write(self.at(&format!("source/programs/{name}")), bytes);
        }
        self.write("source/package.json", &json!({ "version": value["version"] }).to_string());
        for (file, text) in value["changes"].as_object().unwrap() {
            let file = format!("source/{file}");
            match text.as_str() {
                Some(text) => self.write(&file, text),
                None => fs::remove_file(self.at(&file)).unwrap(),
            }
        }
    }

    fn change(&self, step: &[Value]) {
        let path = |index: usize| step[index].as_str().map(|name| self.at(name)).unwrap();
        match step[0].as_str().unwrap() {
            "source" => self.source(&step[2]),
            "write" => self.write(step[1].as_str().unwrap(), step[2].as_str().unwrap()),
            "remove" if fs::symlink_metadata(path(1)).unwrap().is_dir() => fs::remove_dir_all(path(1)).unwrap(),
            "remove" => fs::remove_file(path(1)).unwrap(),
            "mkdir" => fs::create_dir_all(path(1)).unwrap(),
            "link" => {
                let _ = fs::remove_file(path(1)).or_else(|_| fs::remove_dir_all(path(1)));
                fs::create_dir_all(Path::new(&path(1)).parent().unwrap()).unwrap();
                symlink(path(2), path(1)).unwrap();
            }
            "chmod" => chmod(path(1), step[2].as_u64().unwrap() as u32),
            "record" => {
                let mut record: Value = serde_json::from_slice(&fs::read(self.at(RECORD)).unwrap()).unwrap();
                let (last, keys) = step[1].as_array().unwrap().split_last().unwrap();
                let target = keys.iter().fold(&mut record, |part, key| &mut part[key.as_str().unwrap()]);
                let last = last.as_str().unwrap();
                let target = target.as_object_mut().unwrap();
                match step.get(2) {
                    Some(value) => target.insert(last.to_owned(), value.clone()),
                    None => target.shift_remove(last),
                };
                fs::write(self.at(RECORD), compact(&record)).unwrap();
            }
            other => panic!("{other}"),
        }
    }

    fn neutral(&self, text: &str) -> String {
        let mut result = text.replace(&self.root, "{ROOT}").replace(&self.root.replace('\'', "'\\''"), "{QUOTED}");
        for (hash, name) in &self.hashes {
            result = result.replace(hash, name);
        }
        let parts = [(".previous-", 36), (".asb-", 36), (".install-", 6)];
        parts.into_iter().fold(result, |result, (name, length)| without_random_part(&result, name, length))
    }

    fn hash(&mut self, name: &str) -> String {
        let bytes = fs::read(self.at(name)).unwrap();
        let hash = sha256_hex(&bytes);
        let neutral = sha256_hex(self.neutral(&String::from_utf8_lossy(&bytes)).as_bytes());
        if neutral != hash {
            self.hashes.insert(hash, neutral.clone());
        }
        neutral
    }

    fn record(&self) -> String {
        let text = self.neutral(&fs::read_to_string(self.at(RECORD)).unwrap());
        let Ok(value) = js::parse_lossless(&text) else { return text };
        let is_pretty = text == js::stringify_pretty_lossless(&value) + "\n";
        let mut record = value.to_value();
        if let Some(releases) = record.get_mut("releases").and_then(Value::as_object_mut) {
            for hashes in releases.values_mut().filter_map(Value::as_object_mut) {
                hashes.retain(|file, _| !is_new(file));
            }
        }
        format!("{is_pretty} {}", compact(&record))
    }

    fn add_state(&mut self, name: &str, into: &mut Vec<String>) {
        let info = fs::symlink_metadata(self.at(name)).unwrap();
        if info.is_symlink() {
            let target = text(fs::read_link(self.at(name)).unwrap());
            return into.push(format!("{name} -> {}", self.neutral(&target)));
        }
        if !info.is_dir() {
            let line = format!("{name} {:o} {}", mode(self.at(name)) & 0o777, self.hash(name));
            return into.push(line);
        }
        into.push(format!("{name}/"));
        for child in names(self.at(name)) {
            let inner = format!("{name}/{child}");
            if inner == RECORD {
                continue;
            }
            if name == RELEASES && child.contains(".previous-") {
                into.push(format!("{name}/.previous"));
            } else if name == RELEASES && ["1.24.0", "1.25.1", "2.0.0"].contains(&&*child) {
                let mut files = Vec::new();
                self.add_state(&inner, &mut files);
                files.retain(|line| !line.strip_prefix(&format!("{inner}/")).is_some_and(is_new));
                into.push(format!("{inner} {}", sha256_hex(files.join("\n").as_bytes())));
            } else {
                self.add_state(&inner, into);
            }
        }
    }

    fn state(&mut self) -> String {
        let mut lines = Vec::new();
        for folder in ["data", "home", "outside"] {
            if is_there(self.at(folder)) {
                self.add_state(folder, &mut lines);
            }
        }
        if fs::symlink_metadata(self.at(RECORD)).is_ok_and(|info| info.is_file()) {
            lines.push(format!("{:o} {}", mode(self.at(RECORD)) & 0o777, self.record()));
        }
        lines.join("\n")
    }

    /// The result, the lines, and the warnings of an install or an uninstall.
    fn call(&self, kind: &str, runtime: &Value) -> Value {
        let env = [("PATH", "programs"), ("XDG_DATA_HOME", "data"), ("ASB_NODE", "node")];
        let env: Env = env.map(|(name, value)| (name.to_owned(), self.at(value))).into();
        let (lines, warnings) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let gnome_shell = runtime["gnomeShell"].as_u64().unwrap_or(0);
        let run = |_: &str, _: &[&str], _: &RunOptions| output(format!("GNOME Shell {gnome_shell}.1\n"));
        let board = if runtime["boardOk"] == false { "No board." } else { "" };
        let warn = |line: &str| {
            // The check of 1.26.0 is not in the stories.
            if !line.contains("No board.") {
                warnings.borrow_mut().push(line.to_owned());
            }
        };
        let (source, home) = (self.at("source"), self.at("home"));
        let (board, features) = (|| board.to_owned(), |_: &Env| Ok(()));
        let options = PackageOptions {
            run: &run,
            check_node: &|node, _| Some(node.to_owned()),
            log: &|line| lines.borrow_mut().push(line.to_owned()),
            warn: &warn,
            ..PackageOptions::new(&source, &env, Ok(&home), SYSTEM, &board, &features)
        };
        let result = if kind == "install" {
            package::install(&options).map(|installed| {
                let mut result = json!({
                    "version": installed.version, "directory": installed.directory, "launcher": installed.launcher,
                    "nodeExecutable": installed.node_executable, "panel": installed.panel.as_str()
                });
                if let Some(backup) = installed.retained_backup {
                    result["retainedBackup"] = json!(backup);
                }
                result
            })
        } else {
            package::uninstall(&options)
                .map(|result| json!({ "removed": result.removed, "kept": result.kept, "message": result.message }))
        };
        let mut answer = match result {
            Ok(result) => json!({ "result": result }),
            Err(error) => json!({ "error": error.to_string() }),
        };
        answer["lines"] = json!(lines.take());
        answer["warnings"] = json!(warnings.take());
        serde_json::from_str(&self.neutral(&answer.to_string())).unwrap()
    }
}

/// The names of the folders and files before a copy to `folder`, and its error in 1.26.0. The names are in the generator.
#[test]
fn a_folder_that_cannot_be_made_gives_the_error_of_the_baseline() {
    let is_root = rustix::process::geteuid().is_root();
    let rows = fixture()["tables"]["folders"].take();
    assert_eq!(rows.as_array().unwrap().len(), 16);
    for row in rows.as_array().unwrap() {
        let story = Story::new();
        story.write("file", "File.\n");
        fs::create_dir(story.at("folder")).unwrap();
        fs::create_dir(story.at("locked")).unwrap();
        for (name, target) in [("to-file", "file"), ("to-folder", "folder"), ("to-nothing", "nothing")] {
            symlink(story.at(target), story.at(name)).unwrap();
        }
        let folder = row[0].as_str().unwrap();
        if is_root && folder.starts_with("locked") {
            continue;
        }
        chmod(story.at("locked"), 0o555);
        let (source, env, warnings) = (story.at("source"), Env::new(), RefCell::new(Vec::new()));
        let options = PackageOptions {
            log: &|_| {},
            warn: &|line| warnings.borrow_mut().push(story.neutral(line)),
            ..PackageOptions::new(&source, &env, Err("No home."), SYSTEM, &String::new, &|_| Ok(()))
        };
        let code = package::main(&["stage", &story.at(folder)], &options);
        assert_eq!(json!([code, warnings.take()]), row[1], "{folder}");
        assert_eq!(is_there(story.at(&format!("{folder}/src/build.txt"))), code == 0, "{folder}");
        chmod(story.at("locked"), 0o755);
    }
}

/// The version of a damaged `package.json`, and what `check` and `install` of 1.26.0 say.
#[test]
fn a_version_of_another_type_gives_the_error_of_the_baseline() {
    let rows = fixture()["tables"]["versions"].take();
    assert_eq!(rows.as_array().unwrap().len(), 16);
    for row in rows.as_array().unwrap() {
        let story = Story::new();
        story.write("source/package.json", &format!("{{\"version\":{}}}", row[0].as_str().unwrap()));
        let answer = story.call("install", &json!({ "boardOk": true, "gnomeShell": 48 }));
        assert_eq!(answer["error"], row[1], "{}", row[0]);
        assert!(!is_there(story.at("data")) && !is_there(story.at("home/.local")));
    }
}

/// `JSON.stringify`: also the order of keys that are numbers.
fn compact(value: &Value) -> String {
    js::stringify_lossless(&js::parse_lossless(&value.to_string()).unwrap())
}

/// Cuts the letters after each `name`, and its `-`.
fn without_random_part(text: &str, name: &str, length: usize) -> String {
    let mut parts = text.split(name);
    let mut result = parts.next().unwrap().to_owned();
    for part in parts {
        let is_random = |char: char| char.is_ascii_alphanumeric() || char == '-';
        let random = part.find(|char| !is_random(char)).unwrap_or(part.len());
        if random == length {
            result += &format!("{}{}", &name[..name.len() - 1], &part[length..]);
        } else {
            result += &format!("{name}{part}");
        }
    }
    result
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/package-install.json")).unwrap()
}

/// Plays a story. The result is the number of its installs and uninstalls.
fn play(number: usize, steps: &[Value]) -> usize {
    let mut story = Story::new();
    let mut calls = 0;
    for (index, step) in steps.iter().map(|step| step.as_array().unwrap()).enumerate() {
        let kind = step[0].as_str().unwrap();
        if !matches!(kind, "install" | "uninstall") {
            story.change(step);
            continue;
        }
        let answer = story.call(kind, &step[1]);
        let state = story.state();
        calls += 1;
        let place = format!("story {number}, step {index}: {kind} {}", step[1]);
        assert_eq!(answer, step[2], "{place}\n{state}");
        assert_eq!(sha256_hex(state.as_bytes())[..16], step[3], "{place}\n{answer}\n{state}");
    }
    unlock(story.temporary.path());
    calls
}

#[test]
fn random_stories_give_the_answers_and_the_files_of_the_baseline() {
    let is_root = rustix::process::geteuid().is_root();
    let fixture = fixture();
    let stories: Vec<_> =
        fixture["stories"].as_array().unwrap().iter().map(|story| story.as_array().unwrap()).collect();
    assert_eq!(stories.len(), 300);
    let calls = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for part in 0..4 {
            let (stories, calls) = (&stories, &calls);
            scope.spawn(move || {
                for (number, steps) in stories.iter().enumerate().skip(part).step_by(4) {
                    // Root writes also to a folder with no write permission.
                    if !(is_root && steps.iter().any(|step| step[0] == "chmod")) {
                        calls.fetch_add(play(number, steps), Relaxed);
                    }
                }
            });
        }
    });
    assert!(is_root || calls.into_inner() > 1500);
}

/// A folder with no write permission cannot be deleted.
fn unlock(folder: &Path) {
    chmod(folder, 0o755);
    for path in names(folder).into_iter().map(|name| folder.join(name)) {
        if fs::symlink_metadata(&path).unwrap().is_dir() {
            unlock(&path);
        }
    }
}

#[test]
fn the_small_functions_give_the_answers_of_the_baseline() {
    let tables = fixture()["tables"].take();
    let each = |name: &str, function: &dyn Fn(&Value) -> Value| {
        let rows = tables[name].as_array().unwrap();
        assert!(rows.len() >= 200);
        for row in rows {
            assert_eq!(function(&row[0]), row[1], "{name} {}", row[0]);
        }
    };
    each("parseStringList", &|text| json!(parse_string_list(text.as_str().unwrap())));
    each("formatStringList", &|list| {
        json!(format_string_list(&serde_json::from_value::<Vec<String>>(list.clone()).unwrap()))
    });
    each("gnomeShellMajor", &|text| {
        let major = gnome_shell_major(&|_, _, _| output(text.as_str().unwrap()), &RunOptions::default());
        js::parse(&js::number_text(major)).unwrap()
    });
}
