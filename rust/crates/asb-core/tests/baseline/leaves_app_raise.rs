//! `test/app-raise.test.mjs`: the tests of `app_raise`. `app_raise.rs` has those of kitty-window. The opens of rows ("the open of ...", and
//! the open parts of "the link type of the OpenCode app ..." and "a two-claim link type and a missing desktop file ...") are for 2D.
#![cfg(unix)]

use std::fs;

use asb_core::app_raise::{AppQuery, exec_program, find_desktop_app_id};
use asb_core::platform::Platform::{Linux, MacOs, Windows};
use tempfile::TempDir;

use crate::support::{at, env};

fn desktop(root: &str, name: &str, body: &str) {
    let folder = at(root, "applications");
    fs::create_dir_all(&folder).unwrap();
    fs::write(at(folder, name), format!("[Desktop Entry]\nType=Application\n{body}\n")).unwrap();
}

fn launcher(launcher: &str) -> AppQuery<'_> {
    AppQuery { launcher, ..AppQuery::default() }
}

fn provider(provider: &str) -> AppQuery<'_> {
    AppQuery { provider, ..AppQuery::default() }
}

fn link_type(link_type: &str) -> AppQuery<'_> {
    AppQuery { link_type, ..AppQuery::default() }
}

/// The app of a query with made-up folders only.
fn find(query: AppQuery, folders: &[(&str, &str)]) -> Option<String> {
    find_desktop_app_id(&query, &env(folders), "/made-up", Linux)
}

#[test]
fn the_exec_first_word_follows_the_desktop_entry_spec_quoting() {
    for (exec, wanted) in [
        ("/usr/bin/claude %u", "/usr/bin/claude"),
        ("  /usr/bin/claude", "/usr/bin/claude"),
        ("\"/opt/My App/claude\" %u", "/opt/My App/claude"),
        ("\"/opt/My App/claude\"", "/opt/My App/claude"),
        ("\"a\\\"b\" %u", "a\"b"),
        ("\"a\\\\b\" %u", "a\\b"),
        ("", ""),
        (" ", ""),
        ("\"unterminated", ""),
        ("   ", ""),
    ] {
        assert_eq!(exec_program(exec), wanted, "{exec:?}");
    }
}

#[test]
fn a_launcher_source_names_the_one_desktop_file_with_that_exec_first_word() {
    let temp = TempDir::new().unwrap();
    let (home, system) = (at(&temp, "home"), at(&temp, "system"));
    desktop(&home, "org.anthropic.claude.desktop", "Name=Claude\nExec=/usr/bin/claude %u\n");
    desktop(&home, "org.openai.codex.desktop", "Name=Codex\nExec=\"/usr/bin/codex\" %u\n");
    desktop(&system, "org.example.other.desktop", "Name=Other\nExec=/usr/bin/other %U\n");
    let find = |program| find(launcher(program), &[("XDG_DATA_HOME", &home), ("XDG_DATA_DIRS", &system)]);
    assert_eq!(find("/usr/bin/claude").as_deref(), Some("org.anthropic.claude.desktop"));
    assert_eq!(find("/usr/bin/codex").as_deref(), Some("org.openai.codex.desktop"));
    assert_eq!(find("/usr/bin/no-such"), None);
    // Two files with the same first word: the wrong app is worse than none.
    desktop(&system, "org.example.claude-too.desktop", "Name=Claude too\nExec=/usr/bin/claude --flag %u\n");
    assert_eq!(find("/usr/bin/claude"), None);
}

#[test]
fn a_builtin_source_names_the_one_file_that_registers_its_link_type() {
    let temp = TempDir::new().unwrap();
    let home = at(&temp, "home");
    let claude = "MimeType=x-scheme-handler/claude;\n";
    desktop(&home, "org.anthropic.claude.desktop", &format!("Name=Claude\nExec=/opt/claude %u\n{claude}"));
    let codex = "Name=Codex\nExec=/opt/codex %u\nMimeType=text/plain;x-scheme-handler/CODEX;\n";
    desktop(&home, "org.openai.codex.desktop", codex);
    let find = |name| find(provider(name), &[("XDG_DATA_HOME", &home), ("XDG_DATA_DIRS", "/made-up/dirs")]);
    assert_eq!(find("claude-desktop-code").as_deref(), Some("org.anthropic.claude.desktop"));
    // The MimeType value is matched in any case and on any list position.
    assert_eq!(find("codex").as_deref(), Some("org.openai.codex.desktop"));
    assert_eq!(find("other"), None);
    // Two apps claim the link type and no default handler names one.
    desktop(&home, "org.example.second-claude.desktop", &format!("Name=Second\nExec=/opt/second %u\n{claude}"));
    assert_eq!(find("claude-desktop-code"), None);
    // A hidden file and a bad ID give no app.
    let remove = |name: &str| fs::remove_file(at(&home, &format!("applications/{name}"))).unwrap();
    remove("org.example.second-claude.desktop");
    desktop(&home, "hidden-claude.desktop", &format!("Hidden=true\n{claude}"));
    assert_eq!(find("claude-desktop-code").as_deref(), Some("org.anthropic.claude.desktop"));
    remove("org.anthropic.claude.desktop");
    desktop(&home, "bad name.desktop", claude);
    assert_eq!(find("claude-desktop-code"), None);
}

#[test]
fn the_desktop_list_has_one_folder_rule_with_opencode_rune_and_no_platform_other_than_linux_reads_it() {
    let temp = TempDir::new().unwrap();
    let home = at(&temp, "home");
    desktop(&home, "org.anthropic.claude.desktop", "MimeType=x-scheme-handler/claude;\nExec=/usr/bin/claude\n");
    let claude = provider("claude-desktop-code");
    // A relative XDG_DATA_HOME is ignored, as the spec says.
    assert_eq!(find(claude, &[("XDG_DATA_HOME", "relative"), ("XDG_DATA_DIRS", "/made-up/dirs")]), None);
    for platform in [MacOs, Windows] {
        for query in [claude, launcher("/usr/bin/claude")] {
            assert_eq!(find_desktop_app_id(&query, &env(&[("XDG_DATA_HOME", &home)]), "/made-up", platform), None);
        }
    }
}

#[test]
fn the_link_type_of_the_opencode_app_names_the_one_file_that_registers_it() {
    let temp = TempDir::new().unwrap();
    let (home, config) = (at(&temp, "home"), at(&temp, "config"));
    let app =
        "Exec=/made-up/opencode-dev %u\nStartupWMClass=ai.opencode.desktop.dev\nMimeType=x-scheme-handler/opencode;\n";
    desktop(&home, "opencode-dev.desktop", app);
    let rune = "Exec=/made-up/opencode-rune %u\nMimeType=x-scheme-handler/opencode-rune;\n";
    desktop(&home, "opencode-rune.desktop", rune);
    let folders = [
        ("XDG_DATA_HOME", &*home),
        ("XDG_DATA_DIRS", "/made-up/dirs"),
        ("XDG_CONFIG_HOME", &config),
        ("XDG_CONFIG_DIRS", &config),
    ];
    let find = |mime| find(link_type(mime), &folders);
    assert_eq!(find("x-scheme-handler/opencode").as_deref(), Some("opencode-dev.desktop"));
    // A Rune scheme is another link type: it names the Rune file, not the file of the app.
    assert_eq!(find("x-scheme-handler/opencode-rune").as_deref(), Some("opencode-rune.desktop"));
    assert_eq!(find("x-scheme-handler/opencode-rune-dev"), None);
    // A second file that claims `opencode://`, with no default handler.
    desktop(&home, "org.example.claims.desktop", "Exec=/made-up/claims %u\nMimeType=x-scheme-handler/opencode;\n");
    assert_eq!(find("x-scheme-handler/opencode"), None);
}

/// No baseline test: `readFile` gives an error for a read that the disk interrupts, and the next list decides.
#[cfg(target_os = "linux")]
#[test]
fn a_default_list_with_an_interrupted_read_is_skipped() {
    if crate::runtime_text::with_interrupts("leaves_app_raise::a_default_list_with_an_interrupted_read_is_skipped")
        .is_none()
    {
        return;
    }
    let temp = TempDir::new().unwrap();
    let [home, config] = ["home", "state-eintr-read"].map(|name| at(&temp, name));
    for name in ["a.desktop", "b.desktop"] {
        desktop(&home, name, "MimeType=x-scheme-handler/codex;\n");
    }
    fs::create_dir(&config).unwrap();
    for (file, value) in [(at(&home, "applications/mimeapps.list"), "a"), (at(&config, "mimeapps.list"), "b")] {
        fs::write(file, format!("[Default Applications]\nx-scheme-handler/codex={value}.desktop\n")).unwrap();
    }
    let folders = [
        ("XDG_DATA_HOME", &*home),
        ("XDG_DATA_DIRS", "/made-up/none"),
        ("XDG_CONFIG_HOME", &config),
        ("XDG_CONFIG_DIRS", "/made-up/none"),
    ];
    assert_eq!(find(provider("codex"), &folders).as_deref(), Some("a.desktop"));
    assert_eq!(find(provider("codex"), &folders).as_deref(), Some("b.desktop"));
}

#[test]
fn a_two_claim_link_type_takes_the_user_default_from_the_mimeapps_list_files() {
    let temp = TempDir::new().unwrap();
    let folder = |name: &str| {
        fs::create_dir(at(&temp, name)).unwrap();
        at(&temp, name)
    };
    let [home, config, config_dirs, system] = ["home", "config", "config-dirs", "system"].map(folder);
    for (root, name) in [(&home, "a.desktop"), (&home, "b.desktop"), (&system, "c.desktop")] {
        desktop(root, name, "MimeType=x-scheme-handler/codex;\n");
    }
    let read_with = |query, config_dirs: &str, desktops: &str| {
        let folders = [
            ("XDG_DATA_HOME", &*home),
            ("XDG_DATA_DIRS", &system),
            ("XDG_CONFIG_HOME", &config),
            ("XDG_CONFIG_DIRS", config_dirs),
            ("XDG_CURRENT_DESKTOP", desktops),
        ];
        find(query, &folders)
    };
    let read = |desktops| read_with(provider("codex"), &config_dirs, desktops);
    let write = |root: &str, name: &str, value: &str| {
        fs::write(at(root, name), format!("[Default Applications]\nx-scheme-handler/codex={value}\n")).unwrap();
    };
    write(&config, "mimeapps.list", "b.desktop;");
    assert_eq!(read("").as_deref(), Some("b.desktop"));
    // A `gnome-mimeapps.list` wins over `mimeapps.list` with XDG_CURRENT_DESKTOP=GNOME.
    write(&config, "gnome-mimeapps.list", "a.desktop;");
    for (desktops, wanted) in
        [("GNOME", "a.desktop"), ("KDE:GNOME", "a.desktop"), ("KDE", "b.desktop"), ("", "b.desktop")]
    {
        assert_eq!(read(desktops).as_deref(), Some(wanted), "{desktops}");
    }
    // A key of another section does not count, and the next config folder decides.
    let associations = "[Added Associations]\nx-scheme-handler/codex=b.desktop;\n";
    fs::write(at(&config, "mimeapps.list"), associations).unwrap();
    write(&config_dirs, "mimeapps.list", "a.desktop;");
    assert_eq!(read("").as_deref(), Some("a.desktop"));
    // A data application folder is read too, and the config folder wins over it.
    let read = || read_with(provider("codex"), "/made-up/none", "");
    write(&home, "applications/mimeapps.list", "a.desktop;");
    write(&config, "mimeapps.list", "b.desktop;");
    assert_eq!(read().as_deref(), Some("b.desktop"));
    fs::remove_file(at(&config, "mimeapps.list")).unwrap();
    assert_eq!(read().as_deref(), Some("a.desktop"));
    // Only the installed claim of a list counts.
    write(&config, "mimeapps.list", "gone.desktop;b.desktop;");
    assert_eq!(read().as_deref(), Some("b.desktop"));
    // No default, and a default that is not one of the claims.
    fs::remove_file(at(&config, "mimeapps.list")).unwrap();
    fs::remove_file(at(&home, "applications/mimeapps.list")).unwrap();
    assert_eq!(read(), None);
    write(&config, "mimeapps.list", "other.desktop;");
    assert_eq!(read(), None);
    // A default handler does not answer a match of two launchers.
    desktop(&home, "l1.desktop", "Exec=/usr/bin/tool %u\nMimeType=x-scheme-handler/codex;\n");
    desktop(&home, "l2.desktop", "Exec=/usr/bin/tool --flag\nMimeType=x-scheme-handler/codex;\n");
    write(&config, "mimeapps.list", "l1.desktop;");
    assert_eq!(read_with(launcher("/usr/bin/tool"), &config_dirs, ""), None);
}

#[test]
fn a_two_claim_link_type_and_a_missing_desktop_file_carry_no_raise() {
    let temp = TempDir::new().unwrap();
    let home = at(&temp, "home");
    desktop(&home, "a.desktop", "MimeType=x-scheme-handler/codex;\n");
    desktop(&home, "b.desktop", "MimeType=x-scheme-handler/codex;\n");
    let none = "/made-up/none";
    let folders =
        [("XDG_DATA_HOME", &*home), ("XDG_DATA_DIRS", none), ("XDG_CONFIG_HOME", none), ("XDG_CONFIG_DIRS", none)];
    assert_eq!(find(provider("codex"), &folders), None);
    fs::remove_dir_all(at(&home, "applications")).unwrap();
    assert_eq!(find(provider("codex"), &folders), None);
}

#[test]
fn a_default_list_with_no_installed_claim_falls_through_to_the_next_mimeapps_list_file() {
    let temp = TempDir::new().unwrap();
    let home = at(&temp, "home");
    desktop(&home, "a.desktop", "MimeType=x-scheme-handler/codex;\n");
    desktop(&home, "b.desktop", "MimeType=x-scheme-handler/codex;\n");
    let list = |name: &str, value: &str| {
        let folder = at(&temp, name);
        fs::create_dir(&folder).unwrap();
        let text = format!("[Default Applications]\nx-scheme-handler/codex={value}\n");
        fs::write(at(&folder, "mimeapps.list"), text).unwrap();
        folder
    };
    let (config, config_dirs) = (list("config", "gone.desktop;"), list("config-dirs", "b.desktop;"));
    let folders = [
        ("XDG_DATA_HOME", &*home),
        ("XDG_DATA_DIRS", "/made-up/none"),
        ("XDG_CONFIG_HOME", &config),
        ("XDG_CONFIG_DIRS", &config_dirs),
    ];
    assert_eq!(find(provider("codex"), &folders).as_deref(), Some("b.desktop"));
}
