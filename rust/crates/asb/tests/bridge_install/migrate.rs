//! `test/asb-bridge-migrate.test.mjs`: the move from the old plugin `claude-uds-bridge`. 2.0.0 needs no Bun for it.

use asb::bridge_install::migrate;

use super::*;

const OLD_CONFIG: &str = "# Synthetic config\n[marketplaces.leonkohli]\nsource = \"/synthetic/old\"\n[plugins.\"claude-uds-bridge@leonkohli\"]\nenabled = true\n[hooks.state.\"claude-uds-bridge@leonkohli:hooks/hooks.json:session_start:0:0\"]\ntrusted = true\n";
const HISTORY: &str = "Synthetic message history\n";
const REMOVE_PLUGIN: &str = "plugin remove claude-uds-bridge@leonkohli";
const REMOVE_MARKETPLACE: &str = "plugin marketplace remove leonkohli";
const REFUSED_PLUGIN_ADD: &str = "codex plugin add asb-bridge@asb failed";

/// A user with the old plugin in `.codex`. The stand-in for Codex removes its sections, and fails one time at `plugin add` when the file `fail-add` is there,
/// or puts a file in the way of the Claude skill when the file `block-claude` is there.
fn old_user() -> Fixture {
    let fixture = Fixture::new();
    write(format!("{}/config.toml", fixture.codex), OLD_CONFIG);
    write(old_state(&fixture.codex) + "/task.sqlite", HISTORY);
    write(fixture.at("ps.txt"), "  PID COMMAND\n  101 /usr/bin/sleep 1\n");
    let ps = format!("#!/bin/sh\n[ \"$*\" = \"-eo pid,args\" ] || exit 3\ncat '{}'\n", fixture.at("ps.txt"));
    write_with_mode(format!("{}/ps", fixture.bin), ps, 0o755);
    let (fail, block) = (fixture.at("fail-add"), fixture.at("block-claude"));
    fixture.program(
        "codex",
        &format!(
            r#"config="$CODEX_HOME/config.toml"
case "$*" in
'{REMOVE_PLUGIN}') sed -i '/^\[plugins\."claude-uds-bridge@leonkohli"\]/,/^enabled/d' "$config" ;;
'{REMOVE_MARKETPLACE}') sed -i '/^\[marketplaces\.leonkohli\]/,/^source/d' "$config" ;;
'plugin add asb-bridge@asb')
  if [ -f '{fail}' ]; then rm '{fail}'; exit 5; fi
  if [ -f '{block}' ]; then rm '{block}'; echo 'Synthetic conflict' > "$CLAUDE_CONFIG_DIR/skills"; fi ;;
esac
"#
        ),
    );
    fixture
}

fn old_state(home: &str) -> String {
    format!("{home}/plugin-state/claude-uds-bridge")
}

fn new_state(home: &str) -> String {
    format!("{home}/plugin-state/asb-bridge")
}

fn is_there(file: &str) -> bool {
    fs::symlink_metadata(file).is_ok()
}

fn inode(file: &str) -> u64 {
    fs::symlink_metadata(file).unwrap().ino()
}

impl Fixture {
    fn migrate(&self, args: &[&str]) -> Output {
        self.output("ASB Bridge migration failed", |options| migrate(args, options))
    }

    /// Runs the command, which must change nothing and call no Codex.
    #[track_caller]
    fn migrate_unchanged(&self, args: &[&str]) -> Output {
        let before = snapshot(&self.home);
        let output = self.migrate(args);
        assert_eq!(self.calls(), [""; 0]);
        assert_eq!(snapshot(&self.home), before);
        output
    }

    fn removal_calls(&self, home: &str) -> [String; 2] {
        [REMOVE_PLUGIN, REMOVE_MARKETPLACE].map(|args| format!("codex|{home}|{args}"))
    }

    fn all_calls(&self, homes: &[&str]) -> Vec<String> {
        homes.iter().flat_map(|home| [self.removal_calls(home), self.install_calls(home)]).flatten().collect()
    }

    #[track_caller]
    fn has_skill(&self, home: &str) {
        assert_eq!(skill_state(&format!("{home}/skills/bridge")).unwrap(), SkillState::Ok, "{home}");
    }
}

#[test]
fn migration_dry_run_selects_only_old_plugin_homes_and_changes_nothing() {
    let user = old_user();
    let (codex, personal) = (&*user.codex, &*user.personal);
    for args in [&[][..], &["--codex-home", codex, "--codex-home", personal, "--codex-home", codex]] {
        let out = user.migrate_unchanged(args).passed().out;
        assert_eq!(out.matches(&format!("Codex {codex}:")).count(), 1);
        assert!(!out.contains(personal) && !out.contains(".codex-other"));
        // In this order.
        let actions = [
            "Keep ",
            REMOVE_PLUGIN,
            REMOVE_MARKETPLACE,
            "Install ASB Bridge",
            "install the /bridge skill once",
            "Rename ",
            "Dry run only",
        ];
        let places: Vec<_> = actions.iter().map(|action| out.find(action).expect(action)).collect();
        assert!(places.is_sorted(), "{out}");
    }
}

#[test]
fn migration_selects_an_old_plugin_old_marketplace_or_old_state_independently() {
    for signal in ["plugin", "marketplace", "state"] {
        let user = old_user();
        let home = if signal == "state" { user.at("home/.codex-other") } else { user.codex.clone() };
        fs::remove_dir_all(old_state(&user.codex)).unwrap();
        let config = match signal {
            "plugin" => "[plugins.\"claude-uds-bridge@leonkohli\"]\nenabled = true\n",
            "marketplace" => "[marketplaces.leonkohli]\nsource = \"/synthetic/old\"\n",
            _ => "# Synthetic current home\n",
        };
        write(format!("{}/config.toml", user.codex), config);
        if signal == "state" {
            fs::create_dir_all(old_state(&home)).unwrap();
        }
        let dry = user.migrate_unchanged(&[]).passed().out;
        assert!(dry.contains(&format!("Codex {home}:")));
        assert_eq!(dry.contains(&format!("codex {REMOVE_PLUGIN}")), signal == "plugin");
        assert_eq!(dry.contains(&format!("codex {REMOVE_MARKETPLACE}")), signal == "marketplace");
        user.migrate(&["--apply"]).passed();
        let [plugin, marketplace] = user.removal_calls(&home);
        let removal = match signal {
            "plugin" => vec![plugin],
            "marketplace" => vec![marketplace],
            _ => vec![],
        };
        assert_eq!(user.calls(), [removal, user.install_calls(&home).to_vec()].concat());
        user.has_skill(&home);
        assert!(read_dir_sorted(new_state(&home)).unwrap().is_empty());
        // The command made the missing old folder; ASB Bridge refuses a state folder that other users can read.
        if signal != "state" {
            assert_eq!(mode_of(new_state(&home)), 0o700);
        }
        assert_eq!(user.migrate_unchanged(&["--apply"]).passed().out, "Nothing to migrate.\n");
    }
}

#[test]
fn migration_refuses_all_running_codex_process_forms_and_prints_their_lines() {
    let user = old_user();
    for line in [
        "  201 /usr/lib/chatgpt/ChatGPT --no-sandbox",
        "  202 /opt/codex/bin/codex app-server --stdio",
        "  203 codex exec hello",
        "  204 /usr/bin/node /opt/codex/bin/codex.js resume",
        "  205 bun /synthetic/claude-uds-bridge/dist/hook.js --receive task",
    ] {
        write(user.at("ps.txt"), format!("  PID COMMAND\n{line}\n"));
        for args in [&[][..], &["--apply"]] {
            user.migrate_unchanged(args).refused("Codex processes are running").refused(line);
        }
    }
    write(
        user.at("ps.txt"),
        "  206 node /synthetic/migrate-from-claude-uds-bridge.mjs --codex-home /synthetic/.codex\n  207 bun /synthetic/asb-bridge/dist/hook.js --receive task\n  208 /usr/bin/echo codex app-server\n",
    );
    user.migrate_unchanged(&[]).passed();
}

#[test]
fn migration_apply_uses_normal_installers_and_renames_history_without_writing_hook_trust() {
    let user = old_user();
    let history = old_state(&user.codex) + "/task.sqlite";
    let previous = inode(&history);
    write(format!("{}/config.toml", user.personal), OLD_CONFIG);
    let out = user.migrate(&["--apply"]).passed().out;
    assert_eq!(user.calls(), user.all_calls(&[&user.codex, &user.personal]));
    let moved = new_state(&user.codex) + "/task.sqlite";
    assert_eq!((&*read(&moved), inode(&moved), is_there(&history)), (HISTORY, previous, false));
    for home in [&user.codex, &user.personal, &user.claude] {
        user.has_skill(home);
    }
    for home in [&user.codex, &user.personal] {
        let config = read(format!("{home}/config.toml"));
        assert!(!config.contains("[plugins.\"claude-uds-bridge@leonkohli\"]"));
        assert!(config.contains("[hooks.state.\"claude-uds-bridge@leonkohli:"));
        assert!(!config.contains("[hooks.state.\"asb-bridge@asb:"));
    }
    let next = "Next: open Codex, go to Plugins > ASB Bridge, and trust both hooks. Then restart Codex.\n";
    assert!(out.contains(next) && out.ends_with(" again with the same targets.\n"), "{out}");
}

#[test]
fn migration_retries_a_failed_plugin_add_with_and_without_old_history() {
    for has_old in [true, false] {
        let user = old_user();
        let (old, new) = (old_state(&user.codex), new_state(&user.codex));
        let history = inode(&format!("{old}/task.sqlite"));
        if !has_old {
            fs::remove_dir_all(&old).unwrap();
        }
        write(user.at("fail-add"), "");
        user.migrate(&["--apply"]).refused(REFUSED_PLUGIN_ADD);
        assert!(is_there(&old) && !is_there(&new));
        let config = read(format!("{}/config.toml", user.codex));
        assert!(!config.contains("[marketplaces.leonkohli]"));
        assert!(!config.contains("[plugins.\"claude-uds-bridge@leonkohli\"]"));
        if has_old {
            assert_eq!(read(format!("{old}/task.sqlite")), HISTORY);
        } else {
            assert!(read_dir_sorted(&old).unwrap().is_empty());
        }
        user.calls();
        let dry = user.migrate_unchanged(&[]).passed().out;
        assert!(dry.contains(&format!("Codex {}:", user.codex)));
        assert!(!dry.contains("codex plugin remove ") && !dry.contains(REMOVE_MARKETPLACE));
        user.migrate(&["--apply"]).passed();
        assert_eq!(user.calls(), user.install_calls(&user.codex));
        user.has_skill(&user.codex);
        user.has_skill(&user.claude);
        assert!(!is_there(&old));
        if has_old {
            let moved = format!("{new}/task.sqlite");
            assert_eq!((&*read(&moved), inode(&moved)), (HISTORY, history));
        } else {
            assert!(read_dir_sorted(&new).unwrap().is_empty());
        }
    }
}

#[test]
fn migration_keeps_every_home_for_retry_when_claude_skill_setup_fails() {
    let user = old_user();
    write(format!("{}/config.toml", user.personal), OLD_CONFIG);
    write(user.at("block-claude"), "");
    user.migrate(&["--apply"]).refused("ENOTDIR");
    for home in [&user.codex, &user.personal] {
        assert!(is_there(&old_state(home)) && !is_there(&new_state(home)));
        user.has_skill(home);
    }
    fs::remove_file(format!("{}/skills", user.claude)).unwrap();
    user.calls();
    user.migrate(&["--apply"]).passed();
    assert_eq!(user.calls(), [user.install_calls(&user.codex), user.install_calls(&user.personal)].concat());
    assert_eq!(read(new_state(&user.codex) + "/task.sqlite"), HISTORY);
    assert!(read_dir_sorted(new_state(&user.personal)).unwrap().is_empty());
    user.has_skill(&user.claude);
}

#[test]
fn migration_second_run_is_a_no_op_including_explicit_homes_and_missing_dependencies() {
    let user = old_user();
    user.migrate(&["--apply"]).passed();
    user.calls();
    for name in ["codex", "bun"] {
        fs::remove_file(format!("{}/{name}", user.bin)).unwrap();
    }
    write(user.at("ps.txt"), "  301 codex app-server\n");
    for args in [&[][..], &["--apply"], &["--apply", "--codex-home", &user.codex]] {
        assert_eq!(user.migrate_unchanged(args).passed().out, "Nothing to migrate.\n");
    }
}

#[test]
fn migration_refuses_a_non_empty_target_in_any_home_before_it_changes_the_first_home() {
    let user = old_user();
    write(format!("{}/config.toml", user.personal), OLD_CONFIG);
    write(new_state(&user.personal) + "/keep.sqlite", "Synthetic new history\n");
    for args in [&[][..], &["--apply"]] {
        let output = user.migrate_unchanged(args).refused("Target state folder is not empty").refused(&user.personal);
        for home in [&user.codex, &user.personal] {
            assert!(output.out.contains(&format!("Codex {home}")));
        }
    }
}

/// 2.0.0 names a missing Codex here, because it needs no Bun.
#[test]
fn migration_prints_actions_and_all_refusal_categories_together() {
    let mut user = old_user();
    write(user.at("ps.txt"), "  401 codex app-server\n");
    // No other folder, because this PC can have a Codex.
    let ps = format!("#!/bin/sh\n/bin/cat '{}'\n", user.at("ps.txt"));
    write_with_mode(format!("{}/ps", user.bin), ps, 0o755);
    user.env["PATH"] = user.bin.clone();
    for name in ["codex", "bun"] {
        fs::remove_file(format!("{}/{name}", user.bin)).unwrap();
    }
    write(new_state(&user.codex) + "/keep.sqlite", "Synthetic target\n");
    let output = user.migrate_unchanged(&[]);
    assert!(output.out.contains("Rename "));
    output
        .refused("Codex processes are running")
        .refused("needs codex on PATH")
        .refused("Target state folder is not empty");
}

#[test]
fn migration_handles_empty_old_and_new_state_folders_and_absent_old_state() {
    for has_old in [true, false] {
        let user = old_user();
        let (old, new) = (old_state(&user.codex), new_state(&user.codex));
        fs::remove_dir_all(&old).unwrap();
        if has_old {
            fs::create_dir(&old).unwrap();
        }
        fs::create_dir(&new).unwrap();
        user.migrate(&["--apply"]).passed();
        assert!(read_dir_sorted(&new).unwrap().is_empty() && !is_there(&old));
    }
}

#[test]
fn migration_refuses_linked_state_paths_and_files_without_changing_outside_data() {
    let task = "plugin-state/claude-uds-bridge/task.sqlite";
    let linked = ["plugin-state", "plugin-state/claude-uds-bridge", "plugin-state/asb-bridge", task];
    for (name, is_hard) in linked.map(|name| (name, false)).into_iter().chain([(task, true)]) {
        let user = old_user();
        let outside = user.at("outside");
        write(format!("{outside}/keep.sqlite"), "Synthetic outside history\n");
        let destination = format!("{}/{name}", user.codex);
        if Path::new(&destination).is_dir() {
            fs::remove_dir_all(&destination).unwrap();
        } else if is_there(&destination) {
            fs::remove_file(&destination).unwrap();
        }
        let target = if name == task { format!("{outside}/keep.sqlite") } else { outside.clone() };
        if is_hard { fs::hard_link(target, destination) } else { symlink(target, destination) }.unwrap();
        let before = snapshot(&outside);
        for args in [&[][..], &["--apply"]] {
            let error = user.migrate_unchanged(args).refused("Migration will not use a linked or non-").err;
            assert!(error.contains("non-directory") || error.contains("non-file"), "{error}");
            assert_eq!(snapshot(&outside), before);
        }
    }
}

#[test]
fn migration_refuses_foreign_modified_or_linked_skills_in_every_target_before_plugin_changes() {
    for (provider, state) in [("codex", "foreign"), ("claude", "foreign"), ("claude", "modified"), ("claude", "linked")]
    {
        let user = old_user();
        let home = if provider == "codex" { &user.personal } else { &user.claude };
        if provider == "codex" {
            write(format!("{home}/config.toml"), OLD_CONFIG);
        }
        let skill = format!("{home}/skills/bridge");
        write(format!("{skill}/SKILL.md"), "Synthetic foreign skill\n");
        let refusal = match state {
            "foreign" => "foreign bridge skill",
            "modified" => {
                let files = json!({ "SKILL.md": sha256_hex(b"Synthetic original skill\n") });
                let record = json!({ "owner": "asb-bridge", "files": files });
                write(format!("{skill}/.asb-bridge.json"), record.to_string());
                "modified bridge skill"
            }
            _ => {
                fs::remove_dir_all(&skill).unwrap();
                symlink(&user.personal, &skill).unwrap();
                "linked or non-directory"
            }
        };
        user.migrate_unchanged(&["--apply"]).refused(refusal);
    }
}

#[test]
fn migration_refuses_unsupported_flags_and_paths_before_any_change() {
    let user = old_user();
    let line_end = format!("{}\n", user.codex);
    for args in
        [&["--force"][..], &["--codex-home"], &["--codex-home", "relative"], &["--codex-home", &line_end], &["--all"]]
    {
        user.migrate_unchanged(args).refused("ASB Bridge migration failed: ");
    }
}
