//! `test/asb-doctor.test.mjs`, and the part of `test/asb-docs.test.mjs` about the commands of each family.
//!
//! The rows for Node.js, sqlite3, Python, and PyGObject are gone (decision R-10). So these tests have no port: `Node.js 18 prints only the route`, the
//! Node.js part of `AlmaLinux 9 without Node.js`, and `Windows needs built-in SQLite for the engine`.

use std::fs;
use std::time::{Duration, Instant};

use asb::distros::{FAMILIES, Mode, Need, install_command};
use asb::doctor::{
    Check, Firewall, FirewallLines, collect, engine_ready, firewall_state, format, linux_firewall_lines, with_system,
};
use asb_core::folder::read_dir_recursive;
use asb_core::hook_install::HookResult;
use asb_core::hook_install::agy::{DoctorRow, agy_hook_entry, agy_title_entry};
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOptions, RunOutput};
use serde_json::{Value, json};

use super::engine::{Engine, token};
use super::fake::{Fake, HOME, OS_RELEASE, TRAY, probe, write_program};
use super::lossless;

const DEBIAN: &str =
    "PRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\nNAME=\"Debian GNU/Linux\"\nVERSION_ID=\"13\"\nID=debian\n";
const FEDORA: &str =
    "NAME=\"Fedora Linux\"\nVERSION_ID=44\nID=fedora\nPRETTY_NAME=\"Fedora Linux 44 (Workstation Edition)\"\n";
const ARCH: &str = "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\nBUILD_ID=rolling\n";
const NIXOS: &str = "NAME=NixOS\nID=nixos\nVERSION_ID=\"26.05\"\nPRETTY_NAME=\"NixOS 26.05 (Yarara)\"\n";
const PROGRAMS: [&str; 5] = ["openssl", "xdg-open", "pw-play", "bun", "sudo"];
const UNIT: &str = "/home/test/.config/systemd/user/asb.service";
const ENTRY: &str = "/home/test/.config/autostart/asb-engine.desktop";
const LINGER: &str = "/var/lib/systemd/linger/test-user";
const LINKS: &str = "Links: codex: chatgpt.desktop, claude: com.anthropic.Claude.desktop";
const XDG_MIME: [&str; 2] =
    ["xdg-mime query default x-scheme-handler/claude", "xdg-mime query default x-scheme-handler/codex"];

/// A Linux with everything, and with these programs on PATH.
fn linux_with(release: &str, programs: &[&str]) -> Fake {
    let mut fake = Fake::empty(Platform::Linux);
    fake.install("bin", programs);
    let bin = fake.bin();
    for (name, value) in [
        ("PATH", bin.as_str()),
        ("HOME", HOME),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent"),
        ("XDG_CONFIG_HOME", "/home/test/.config"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
    ] {
        fake.set_env(name, value);
    }
    fake.files.insert(OS_RELEASE.to_owned(), release.to_owned());
    fake.answer(&format!("{TRAY} --probe"), &probe(Some([4, 18, 6]), Some([1, 7, 6]), Some(true)));
    fake.answer(&format!("{bin}/openssl version"), "OpenSSL 3.5.1 1 Jul 2025\n");
    fake.answer(XDG_MIME[0], "com.anthropic.Claude.desktop\n");
    fake.answer(XDG_MIME[1], "chatgpt.desktop\n");
    fake
}

fn linux(release: &str) -> Fake {
    linux_with(release, &PROGRAMS)
}

fn set_board(fake: &mut Fake, gtk: Option<[u32; 3]>, adw: Option<[u32; 3]>, tray_host: Option<bool>) {
    fake.answer(&format!("{TRAY} --probe"), &probe(gtk, adw, tray_host));
}

/// The calls of doctor with the two questions to xdg-mime, which run at the same time, in one order.
fn sorted_calls(fake: &Fake) -> Vec<String> {
    let mut calls = fake.calls();
    if let Some(first) = calls.iter().position(|line| line.starts_with("xdg-mime")) {
        calls[first..first + 2].sort();
    }
    calls
}

fn check<'a>(checks: &'a [Check], id: &str) -> Option<&'a Check> {
    checks.iter().find(|check| check.id == id)
}

/// `[status, detail]` of each row of the hooks.
fn hook_rows(fake: &Fake) -> Vec<(&'static str, String)> {
    let rows = fake.collect().checks.into_iter().filter(|check| check.group == "Phone answers");
    rows.map(|check| (check.status, check.detail)).collect()
}

fn hook(dir: &str, state: &'static str) -> HookResult {
    HookResult { dir: format!("{HOME}/{dir}"), state }
}

fn tail(lines: &[String], count: usize) -> &[String] {
    &lines[lines.len() - count..]
}

/// The lines from this one on.
fn from<'a>(lines: &'a [String], first: &str) -> &'a [String] {
    &lines[lines.iter().position(|line| line == first).unwrap()..]
}

#[test]
fn debian_13_with_all_checks_ok_prints_the_checks_and_no_commands() {
    let fake = linux(DEBIAN);
    let (code, lines) = fake.main(&[]);
    assert_eq!(code, 0);
    let bin = fake.bin();
    let expected = [
        "ASB doctor: Debian GNU/Linux 13 (trixie), family debian",
        "",
        "Engine",
        "  ok       openssl 3.5.1",
        &format!("  ok       xdg-open ({bin}/xdg-open)"),
        "Window",
        "  ok       GTK 4.18.6",
        "  ok       Libadwaita 1.7.6",
        "Options",
        "  ok       QR code",
        "  ok       Sounds (pw-play)",
        "  ok       Tray host",
        &format!("  ok       Bun ({bin}/bun), for ASB Bridge"),
        "  info     Autostart: not installed",
        "  ok       Runtime folder: /run/user/1000/asb",
        &format!("  ok       {LINKS}"),
    ];
    assert_eq!(lines, expected);
}

#[test]
fn a_bun_only_in_the_standard_folder_is_ok_and_is_said_to_be_off_path_and_a_bun_on_path_keeps_its_line() {
    let without = PROGRAMS.map(|name| if name == "bun" { "sudo" } else { name });
    let mut off = linux_with(DEBIAN, &without);
    off.install("home/.bun/bin", &["bun"]);
    let home = off.path("home");
    off.set_env("HOME", &home);
    let detail =
        format!("Bun ({home}/.bun/bin/bun), not on PATH. The message relay finds it. A Codex task needs it on PATH.");
    assert!(off.lines().contains(&format!("  ok       {detail}")));
    let expected = Check { id: "bun", group: "Options", status: "ok", detail };
    assert_eq!(check(&off.collect().checks, "bun"), Some(&expected));
    // The same HOME with a Bun on PATH.
    off.install("bin", &["bun"]);
    assert!(off.lines().contains(&format!("  ok       Bun ({}/bun), for ASB Bridge", off.bin())));
    let mut none = linux_with(DEBIAN, &without);
    assert!(none.lines().contains(&"  info     Bun: not found. ASB Bridge needs it.".to_owned()));
    // Nothing needs Bun when ASB Bridge is its own program.
    none.starts_bun = false;
    assert_eq!(check(&none.collect().checks, "bun"), None);
}

#[test]
fn a_system_with_old_libraries_runs_without_the_window_and_gets_no_board_packages() {
    let mut fake = linux("PRETTY_NAME=\"Ubuntu 22.04.5 LTS\"\nID=ubuntu\nID_LIKE=debian\n");
    set_board(&mut fake, Some([4, 6, 9]), Some([1, 1, 7]), Some(false));
    let (code, lines) = fake.main(&[]);
    assert_eq!(code, 0);
    assert_eq!(
        lines[5..8],
        ["Window", "  old      GTK 4.6.9, needs 4.14 or later", "  old      Libadwaita 1.1.7, needs 1.5 or later",]
    );
    assert_eq!(lines[11], "  info     Tray host: none found. On GNOME, add the AppIndicator extension.");
    assert_eq!(
        lines[16..],
        [
            "",
            "This system has GTK 4.6 and Libadwaita 1.1. The ASB window needs GTK 4.14 and Libadwaita 1.5, so ASB runs without its window. \
         The phone and your other machines still show this machine's sessions.",
        ]
    );
    let report = fake.collect();
    assert_eq!((report.board.ok, report.commands.required), (false, None));
    assert_eq!(report.board.reason, "GTK 4.6 is older than 4.14. Libadwaita 1.1 is older than 1.5.");
    // One old library and one that is missing: the packages would not help.
    set_board(&mut fake, None, Some([1, 4, 9]), None);
    let lines = fake.lines();
    assert_eq!(lines[6..8], ["  missing  GTK 4", "  old      Libadwaita 1.4.9, needs 1.5 or later"]);
    assert_eq!(lines[11], "  info     Tray host: not checked (needs a session bus)");
    assert!(lines.last().unwrap().starts_with("This system has GTK none and Libadwaita 1.4. "));
}

#[test]
fn alma_linux_without_openssl_prints_the_command_and_exits_with_1_and_the_json_has_every_field() {
    let mut fake = linux_with(
        "NAME=\"AlmaLinux\"\nVERSION_ID=\"9.8\"\nID=\"almalinux\"\nID_LIKE=\"rhel centos fedora\"\nPRETTY_NAME=\"AlmaLinux 9.8 (Olive Jaguar)\"\n",
        &["xdg-open", "pw-play", "sudo"],
    );
    set_board(&mut fake, Some([4, 14, 0]), Some([1, 5, 0]), Some(true));
    let (code, lines) = fake.main(&[]);
    assert_eq!(code, 1);
    let xdg_open = format!("  ok       xdg-open ({}/xdg-open)", fake.bin());
    assert_eq!(lines[2..5], ["Engine", "  missing  openssl", &xdg_open]);
    assert_eq!(
        from(&lines, "Install the missing packages:"),
        ["Install the missing packages:", "  sudo dnf install openssl"]
    );
    // openssl is missing, so only the board check and the two questions to xdg-mime ran.
    assert_eq!(sorted_calls(&fake), [&format!("{TRAY} --probe"), XDG_MIME[0], XDG_MIME[1]]);
    let (code, lines) = fake.main(&["--json"]);
    assert_eq!(code, 1);
    let data: Value = serde_json::from_str(&lines.join("\n")).unwrap();
    let keys = |value: &Value| value.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&data), ["schema", "system", "checks", "board", "commands"]);
    assert_eq!(data["schema"], 1);
    assert_eq!(
        data["system"],
        json!({ "name": "AlmaLinux 9.8 (Olive Jaguar)", "id": "almalinux", "versionId": "9.8", "family": "fedora", "mode": "normal" })
    );
    assert_eq!(
        data["commands"],
        json!({ "required": ["sudo", "dnf", "install", "openssl"], "optional": null, "node": null, "firewall": [] })
    );
    assert_eq!(
        data["checks"][0],
        json!({ "id": "openssl", "group": "Engine", "status": "missing", "detail": "openssl" })
    );
    assert_eq!(data["board"], json!({ "ok": true, "reason": "" }));
}

#[test]
fn nixos_prints_the_needs_in_words_and_the_flake_line() {
    let mut fake = linux_with(NIXOS, &["openssl", "xdg-open"]);
    set_board(&mut fake, None, None, None);
    let (code, lines) = fake.main(&[]);
    assert_eq!(code, 0);
    assert_eq!(lines[0], "ASB doctor: NixOS 26.05 (Yarara), family nixos");
    let expected = [
        "Install the missing packages:",
        "  GTK 4.14 or later, Libadwaita 1.5 or later",
        "Optional:",
        "  pw-play or paplay or aplay",
        "Use the flake: nix profile install github:Jamir-boop/ASB",
    ];
    assert_eq!(from(&lines, "Install the missing packages:"), expected);
    assert!(!linux(NIXOS).lines().iter().any(|line| line.contains("flake")));
}

#[test]
fn the_root_command_is_doas_only_when_doas_is_found_and_sudo_is_not() {
    for (root, expected) in [(&["doas"][..], "doas"), (&["doas", "sudo"], "sudo"), (&[], "sudo")] {
        let fake = linux_with(ARCH, &[&["openssl", "xdg-open"], root].concat());
        let expected = format!("  {expected} pacman -S --needed pipewire-audio");
        assert_eq!(tail(&fake.lines(), 2), ["Optional:", &expected]);
    }
}

#[test]
fn image_based_systems_and_gentoo_print_their_notes_after_the_commands() {
    let programs = ["openssl", "xdg-open", "sudo"];
    let release = "ID=fedora\nVARIANT_ID=silverblue\nPRETTY_NAME=\"Fedora Linux 44.20261020.0 (Silverblue)\"\n";
    let mut atomic = linux_with(release, &programs);
    atomic.files.insert("/run/ostree-booted".to_owned(), String::new());
    let lines = atomic.lines();
    assert_eq!(lines[0], "ASB doctor: Fedora Linux 44.20261020.0 (Silverblue), family fedora, transactional");
    assert_eq!(
        tail(&lines, 3),
        ["Optional:", "  sudo rpm-ostree install pipewire-utils", "Restart the computer to use the new packages."]
    );
    let gentoo = linux_with("NAME=Gentoo\nID=gentoo\nPRETTY_NAME=\"Gentoo Linux\"\n", &programs);
    assert_eq!(
        tail(&gentoo.lines(), 2),
        [
            "  sudo emerge --ask --noreplace media-video/pipewire",
            "Build media-video/pipewire with USE=extra (for pw-play)."
        ]
    );
}

#[test]
fn autostart_counts_only_a_file_with_the_asb_marker_and_the_runtime_folder_shows_the_fallback() {
    // The last two lines before Links.
    let rows = |files: &[(&str, &str)], env: &[(&str, &str)]| {
        let mut fake = linux(DEBIAN);
        fake.files.extend(files.iter().map(|(name, text)| ((*name).to_owned(), (*text).to_owned())));
        env.iter().for_each(|(name, value)| fake.set_env(name, value));
        let lines = fake.lines();
        tail(&lines, 3)[..2].to_vec()
    };
    let marked = [(UNIT, "# Generated by ASB: asb.service\n[Unit]\n"), (LINGER, "")];
    assert_eq!(
        rows(&marked, &[]),
        ["  ok       Autostart: systemd user service", "  ok       Runtime folder: /run/user/1000/asb"]
    );
    let entry = [(ENTRY, "[Desktop Entry]\n# Generated by ASB: engine autostart\n")];
    assert_eq!(rows(&entry, &[])[0], "  ok       Autostart: XDG autostart");
    let other = [(UNIT, "[Service]\nExecStart=/bin/true\n"), (ENTRY, "[Desktop Entry]\nExec=/bin/true\n")];
    assert_eq!(rows(&other, &[])[0], "  info     Autostart: not installed");
    for folder in ["", "relative"] {
        let env = [("XDG_RUNTIME_DIR", folder), ("XDG_STATE_HOME", "/home/test/.local/state")];
        let expected = "  info     Runtime folder: /home/test/.local/state/asb/run (XDG_RUNTIME_DIR is not set)";
        assert_eq!(rows(&[], &env)[1], expected);
    }
    let mut fake = linux(DEBIAN);
    fake.set_env("XDG_STATE_HOME", "/home/test/.local/state");
    fake.env.shift_remove("XDG_RUNTIME_DIR");
    let expected = "  info     Runtime folder: /home/test/.local/state/asb/run (XDG_RUNTIME_DIR is not set)";
    assert!(fake.lines().contains(&expected.to_owned()), "{:?}", fake.lines());
    // The other XDG_CONFIG_HOME gives the other files.
    let mut fake = linux(DEBIAN);
    fake.set_env("XDG_CONFIG_HOME", "/config");
    fake.collect();
    let reads = fake.reads.borrow();
    assert_eq!(tail(&reads, 2), ["/config/systemd/user/asb.service", "/config/autostart/asb-engine.desktop"]);
}

#[test]
fn linux_doctor_reports_an_old_service_unit_and_missing_linger_only_for_marked_systemd_autostart() {
    let unit = "# Generated by ASB: asb.service\n[Unit]\n";
    let old_unit = format!("{unit}PartOf=graphical-session.target\n");
    let old =
        "Autostart: the ASB user service stops when the desktop session ends. Run asb service install to update it.";
    let off = "Linger: off. ASB stops when your last session ends. To keep it running for your other machines and phone, \
               run: loginctl enable-linger test-user. After a restart, ASB still starts only after a login.";
    let entry = "# Generated by ASB: engine autostart\n";
    for (files, rows, autostart) in [
        (vec![(UNIT, old_unit.as_str())], vec![old, off], "systemd user service"),
        (vec![(UNIT, &old_unit), (LINGER, "")], vec![old], "systemd user service"),
        (vec![(UNIT, unit)], vec![off], "systemd user service"),
        (vec![(UNIT, unit), (LINGER, "")], vec![], "systemd user service"),
        (vec![(UNIT, "[Unit]\nPartOf=graphical-session.target\n"), (ENTRY, entry)], vec![], "XDG autostart"),
    ] {
        let mut fake = linux(DEBIAN);
        fake.files.extend(files.into_iter().map(|(name, text)| (name.to_owned(), text.to_owned())));
        let checks = fake.collect().checks;
        let found = checks.iter().filter(|check| matches!(check.id, "service-unit" | "linger"));
        let found: Vec<&Check> = found.collect();
        assert_eq!(found.iter().map(|check| check.detail.as_str()).collect::<Vec<_>>(), rows);
        assert!(found.iter().all(|check| (check.group, check.status) == ("Options", "info")));
        assert_eq!(check(&checks, "autostart").unwrap().detail, format!("Autostart: {autostart}"));
        assert_eq!(fake.reads.borrow().iter().any(|file| file == LINGER), autostart == "systemd user service");
        let openssl = format!("{}/openssl version", fake.bin());
        assert_eq!(sorted_calls(&fake), [&openssl, &format!("{TRAY} --probe"), XDG_MIME[0], XDG_MIME[1]]);
    }
}

#[test]
fn links_shows_the_desktop_file_of_the_codex_and_claude_handlers_in_the_text_and_in_the_json() {
    let mut fake = linux(DEBIAN);
    let (code, lines) = fake.main(&[]);
    assert_eq!((code, lines.last().unwrap()), (0, &format!("  ok       {LINKS}")));
    let data = fake.json();
    let ids: Vec<&Value> = data["checks"].as_array().unwrap().iter().map(|check| &check["id"]).collect();
    assert_eq!(ids[ids.len() - 2..], ["runtime", "links"]);
    let last = data["checks"].as_array().unwrap().last().unwrap();
    assert_eq!(*last, json!({ "id": "links", "group": "Options", "status": "ok", "detail": LINKS }));
    // Only the first line of the answer counts, trimmed.
    fake.answer(XDG_MIME[1], " chatgpt.desktop \nother.desktop");
    assert_eq!(fake.lines().last().unwrap(), &format!("  ok       {LINKS}"));
}

#[test]
fn links_gives_the_info_line_for_an_app_with_empty_output_and_keeps_the_handler_of_the_other_app() {
    let codex = "codex: none: ASB cannot open codex sessions until the app handles codex: links";
    let claude = "claude: none: ASB cannot open claude sessions until the app handles claude: links";
    for (line, expected) in [
        (XDG_MIME[1], format!("  info     Links: {codex}, claude: com.anthropic.Claude.desktop")),
        (XDG_MIME[0], format!("  info     Links: codex: chatgpt.desktop, {claude}")),
    ] {
        let mut fake = linux(DEBIAN);
        fake.answer(line, "");
        let (code, lines) = fake.main(&[]);
        assert_eq!((code, lines.last().unwrap()), (0, &expected));
        assert_eq!(fake.json()["checks"].as_array().unwrap().last().unwrap()["status"], "info");
    }
    // xdg-mime is missing, and xdg-mime fails.
    for reply in [None, Some(None)] {
        let mut fake = linux(DEBIAN);
        for line in XDG_MIME {
            fake.programs.remove(line);
            fake.programs.extend(reply.clone().map(|reply| (line.to_owned(), reply)));
        }
        let (code, lines) = fake.main(&[]);
        assert_eq!((code, lines.last().unwrap()), (0, &format!("  info     Links: {codex}, {claude}")));
        // It asks each time only these two read-only questions.
        assert_eq!(sorted_calls(&fake)[2..], XDG_MIME);
        assert_eq!(fake.json()["checks"].as_array().unwrap().last().unwrap()["status"], "info");
    }
}

#[test]
fn doctor_exit_codes_usage_and_the_read_only_programs() {
    let mut bare = linux(FEDORA);
    set_board(&mut bare, None, None, None);
    let mut image = linux(FEDORA);
    image.files.insert("/run/ostree-booted".to_owned(), String::new());
    for (fake, expected) in [(linux(DEBIAN), 0), (bare, 0), (linux_with(DEBIAN, &["xdg-open"]), 1), (image, 0)] {
        assert_eq!(fake.main(&[]).0, expected);
        let openssl = format!("{}/openssl version", fake.bin());
        let allowed = [&openssl, &format!("{TRAY} --probe"), XDG_MIME[0], XDG_MIME[1]];
        assert!(fake.calls().iter().all(|line| allowed.contains(&line.as_str())), "{:?}", fake.calls());
    }
    let fake = linux(DEBIAN);
    for args in [&["--yaml"][..], &["--json", "--json"]] {
        assert_eq!(fake.main(args), (2, vec!["error: Usage: asb doctor [--json]".to_owned()]));
    }
    assert_eq!(fake.calls(), Vec::<String>::new());
    let row = |group, status| Check { id: "made-up", group, status, detail: String::new() };
    assert!(!engine_ready(&[row("Engine", "old"), row("Window", "ok")]));
    assert!(engine_ready(&[row("Engine", "ok"), row("Window", "missing")]));
}

const UFW: &str = "/etc/ufw/ufw.conf";
const RULE: &str = "port port=\"4630\" protocol=\"tcp\" accept";

/// The reply of an engine with one selected address on wlp2s0.
fn phone() -> Value {
    json!({ "enabled": true, "bindAddresses": ["192.168.1.20"], "port": 4630, "addresses": [
        { "address": "192.168.1.20", "interface": "wlp2s0", "kind": "lan" },
        { "address": "10.147.0.1", "interface": "ztabc", "kind": "zerotier" }] })
}

/// `phone()` with other values.
fn phone_with(values: Value) -> Value {
    let mut reply = phone();
    let own = reply.as_object_mut().unwrap();
    values.as_object().unwrap().iter().for_each(|(name, value)| drop(own.insert(name.clone(), value.clone())));
    reply
}

fn note(address: &str) -> String {
    format!("ASB found an unusual interface or zone name, so it prints no firewall command for {address}.")
}

#[test]
fn firewalld_with_a_zone_prints_the_rule_after_the_optional_block_and_runs_only_the_read_only_queries() {
    let mut fake = linux_with(FEDORA, &["openssl", "xdg-open", "sudo"]);
    set_board(&mut fake, None, None, None);
    fake.phone = Some(phone());
    fake.answer("firewall-cmd --state", "running\n");
    fake.answer("firewall-cmd --get-zone-of-interface=wlp2s0", "public\n");
    let (code, lines) = fake.main(&[]);
    assert_eq!(code, 0);
    let expected = [
        "Install the missing packages:",
        "  sudo dnf install gtk4 libglvnd-gles libadwaita",
        "Optional:",
        "  sudo dnf install pipewire-utils",
        "Phone access and machine links through firewalld:",
        &format!(
            "  sudo firewall-cmd --permanent --zone=public --add-rich-rule='rule family=\"ipv4\" destination address=\"192.168.1.20\" {RULE}'"
        ),
        "  sudo firewall-cmd --reload",
    ];
    assert_eq!(from(&lines, "Install the missing packages:"), expected);
    // Every program that doctor ran: only the read-only queries.
    let calls = sorted_calls(&fake);
    let expected = ["firewall-cmd --state", "firewall-cmd --get-zone-of-interface=wlp2s0"];
    assert_eq!((calls.len(), &calls[4..]), (6, &expected.map(str::to_owned)[..]));
    assert_eq!(fake.phone_requests.get(), 1);
    let rule = format!("--add-rich-rule=rule family=\"ipv4\" destination address=\"192.168.1.20\" {RULE}");
    assert_eq!(
        fake.json()["commands"]["firewall"],
        json!([["sudo", "firewall-cmd", "--permanent", "--zone=public", rule], ["sudo", "firewall-cmd", "--reload"]])
    );
}

#[test]
fn firewalld_without_a_zone_ufw_ufw_turned_off_and_no_firewall() {
    let system = |ufw: Option<&str>, state: Option<Option<&str>>| {
        let mut fake = linux(DEBIAN);
        fake.phone = Some(phone_with(json!({ "bindAddresses": ["192.168.1.20", "10.147.0.1"] })));
        fake.files.extend(ufw.map(|text| (UFW.to_owned(), text.to_owned())));
        fake.programs.extend(state.map(|state| ("firewall-cmd --state".to_owned(), state.map(str::to_owned))));
        fake
    };
    let rule = |address: &str| {
        format!(
            "  sudo firewall-cmd --permanent --add-rich-rule='rule family=\"ipv4\" destination address=\"{address}\" {RULE}'"
        )
    };
    let lines = system(None, Some(Some("running\n"))).lines();
    let title = "Phone access and machine links through firewalld:";
    assert_eq!(lines[16..], ["", title, &rule("192.168.1.20"), &rule("10.147.0.1"), "  sudo firewall-cmd --reload"]);
    let ufw = system(Some("# comment\nENABLED=yes\nLOGLEVEL=low\n"), Some(None));
    let report = ufw.collect();
    let expected = [
        "",
        "Phone access and machine links through ufw:",
        "  sudo ufw allow in on wlp2s0 to 192.168.1.20 port 4630 proto tcp",
        "  sudo ufw allow in on ztabc to 10.147.0.1 port 4630 proto tcp",
    ];
    assert_eq!(format(&report)[16..], expected);
    assert_eq!(report.commands.firewall[0].join(" "), expected[2].trim());
    assert!(ufw.reads.borrow().iter().any(|file| file == UFW));
    for ufw in [Some("ENABLED=no\n"), None] {
        let report = system(ufw, None).collect();
        assert_eq!((format(&report).len(), report.commands.firewall.len()), (16, 0));
    }
}

#[test]
fn the_firewall_lines_use_doas_and_an_unusual_name_or_port_gives_the_note_and_no_command() {
    let mut fake = linux_with(DEBIAN, &["openssl", "xdg-open", "pw-play", "bun", "doas"]);
    fake.phone = Some(phone());
    fake.files.insert(UFW.to_owned(), "ENABLED=yes\n".to_owned());
    assert_eq!(fake.lines().last().unwrap(), "  doas ufw allow in on wlp2s0 to 192.168.1.20 port 4630 proto tcp");
    fake.phone = Some(phone_with(json!({ "port": 70000 })));
    let title = "Phone access and machine links through ufw:";
    assert_eq!(tail(&fake.lines(), 2), [title, &note("192.168.1.20")]);

    let mut fake = linux(DEBIAN);
    fake.phone = Some(phone_with(json!({ "bindAddresses": ["192.168.1.20", "10.147.0.1"], "addresses": [
        { "address": "192.168.1.20", "interface": "wlan0;reboot", "kind": "lan" },
        { "address": "10.147.0.1", "interface": "ztabc", "kind": "zerotier" }] })));
    fake.answer("firewall-cmd --state", "running\n");
    fake.answer("firewall-cmd --get-zone-of-interface=ztabc", "trusted zone\n");
    let report = fake.collect();
    let title = "Phone access and machine links through firewalld:";
    assert_eq!(tail(&format(&report), 3), [title, &note("192.168.1.20"), &note("10.147.0.1")]);
    assert_eq!(report.commands.firewall, Vec::<Vec<String>>::new());
    // The unusual interface name goes to no program.
    assert_eq!(fake.calls()[4..], ["firewall-cmd --state", "firewall-cmd --get-zone-of-interface=ztabc"]);
}

#[test]
fn doctor_prints_no_firewall_lines_when_the_engine_is_off_access_is_off_or_the_request_fails() {
    let system = |phone| {
        let mut fake = linux(DEBIAN);
        fake.phone = phone;
        fake.answer("firewall-cmd --state", "running\n");
        fake
    };
    for phone in [
        None,
        Some(phone_with(json!({ "enabled": false }))),
        Some(phone_with(json!({ "bindAddresses": ["192.168.1.99"] }))),
        Some(json!({ "enabled": true })),
    ] {
        let fake = system(phone);
        let (code, lines) = fake.main(&[]);
        assert_eq!((code, lines.len(), fake.calls().len()), (0, 16, 4));
        assert_eq!(fake.phone_requests.get(), 1);
    }
    // Setup step 0 leaves out the firewall part.
    let mut fake = system(Some(phone()));
    fake.has_phone_part = false;
    assert_eq!(fake.collect().commands.firewall, Vec::<Vec<String>>::new());
    assert_eq!(fake.phone_requests.get(), 0);
}

/// The request of `asb doctor` itself (`scripts/asb-doctor.mjs`): the engine of the runtime record, `/api/phone`, and at most 2 s.
#[test]
fn doctor_asks_the_running_engine_itself_and_takes_only_a_good_reply_in_2_s() {
    let service = json!({ "service": true, "pid": std::process::id() });
    let asked = |status: u16| {
        let phone = ("GET /api/phone".to_owned(), (status, phone()));
        let engine = Engine::new([("GET /api/service".to_owned(), (200, service.clone())), phone].into());
        let mut fake = linux(DEBIAN);
        fake.has_own_phone_request = true;
        fake.set_env("XDG_RUNTIME_DIR", &engine.env["XDG_RUNTIME_DIR"]);
        fake.answer("firewall-cmd --state", "running\n");
        (engine, fake)
    };
    for (status, has_firewall) in [(200, true), (500, false), (404, false), (0, false)] {
        let (engine, fake) = asked(status);
        let start = Instant::now();
        let (code, lines) = fake.main(&[]);
        assert_eq!(code, 0, "{status}");
        assert!(status != 0 || start.elapsed() >= Duration::from_secs(2), "{:?}", start.elapsed());
        let title = "Phone access and machine links through firewalld:".to_owned();
        assert_eq!(lines.contains(&title), has_firewall, "{status} {lines:?}");
        let requests = ["GET /api/service", "GET /api/phone"].map(|route| [json!(route), json!(token()), Value::Null]);
        assert_eq!(engine.take_records(), requests, "{status}");
    }
    // The record is there, and no engine answers.
    let (engine, fake) = asked(200);
    engine.reply("GET /api/service", 403, json!({}));
    assert_eq!(fake.lines().len(), 16);
    assert_eq!(engine.take_records().len(), 1);
    // No record.
    std::fs::remove_file(engine.home.path().join("runtime/asb/service.json")).unwrap();
    assert_eq!(fake.lines().len(), 16);
    assert!(engine.take_records().is_empty());
}

/// On Linux a Windows path is one name in the current folder, so the test runs once more in a folder of its own.
#[test]
fn windows_doctor_finds_the_running_engine_in_the_local_app_data() {
    const NAME: &str = "doctor::windows_doctor_finds_the_running_engine_in_the_local_app_data";
    if std::env::var_os("ASB_TEST_OWN_FOLDER").is_none() {
        let folder = tempfile::tempdir().unwrap();
        let mut again = std::process::Command::new(std::env::current_exe().unwrap());
        again.args(["--exact", NAME, "--nocapture"]).env("ASB_TEST_OWN_FOLDER", "1").current_dir(folder.path());
        assert!(asb_core::process::start(&mut again).unwrap().wait().unwrap().success());
        return;
    }
    let service = json!({ "service": true, "pid": std::process::id() });
    let replies = [("GET /api/service", service), ("GET /api/phone", json!({ "answer": true, "approve": true }))];
    let engine = Engine::new(replies.map(|(route, body)| (route.to_owned(), (200, body))).into());
    let mut fake = windows(MSYS2, &[]);
    fake.has_own_phone_request = true;
    fake.set_env("LOCALAPPDATA", "D:\\Local");
    fs::create_dir("D:\\Local\\asb\\run").unwrap();
    fs::copy(engine.home.path().join("runtime/asb/service.json"), "D:\\Local\\asb\\run\\service.json").unwrap();
    fake.claude = Some(vec![hook("claude", "installed (questions only)")]);
    fake.codex = Some(vec![hook("codex", "installed")]);
    let states: Vec<_> = hook_rows(&fake).into_iter().map(|(status, _)| status).collect();
    let requests: Vec<_> = engine.take_records().into_iter().map(|[route, ..]| route).collect();
    assert_eq!((states, requests), (vec!["warn", "ok"], vec![json!("GET /api/service"), json!("GET /api/phone")]));
}

#[test]
fn the_firewall_functions_without_the_engine() {
    let env = Env::default();
    let missing = |_: &str, _: &[&str], _: &RunOptions| Err(RunError::default());
    let running =
        |_: &str, _: &[&str], _: &RunOptions| Ok(RunOutput { stdout: "running\n".to_owned(), ..RunOutput::default() });
    let refused = |_: &str| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    let enabled = |_: &str| Ok("ENABLED=yes\n".to_owned());
    assert_eq!(firewall_state(&env, &missing, &refused), Firewall::None);
    assert_eq!(firewall_state(&env, &running, &enabled), Firewall::Firewalld);
    let address = lossless(json!({ "address": "192.168.1.20", "interface": "wlp2s0" }));
    let never = |_: &str, _: &[&str], _: &RunOptions| panic!("not called");
    let port = lossless(json!(4630));
    let lines = linux_firewall_lines(Firewall::None, &[&address], Some(&port), "sudo", &env, &never);
    assert_eq!(lines, FirewallLines::default());
}

const MSYS2: &str = "C:\\msys64";
const BOARD_PACKAGES: &str = "mingw-w64-ucrt-x86_64-gtk4 mingw-w64-ucrt-x86_64-libadwaita";
const RUN_QUERY: &str = "reg query HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run /v ASB";

/// A Windows with the board libraries, an MSYS2 in its default folder, and the Run value.
fn windows(root: &str, programs: &[&str]) -> Fake {
    let mut fake = Fake::empty(Platform::Windows);
    fake.install("bin", programs);
    let bin = fake.bin();
    fake.set_env("PATH", &bin);
    fake.set_env("ASB_PYTHON", &format!("{root}\\ucrt64\\bin\\python.exe"));
    fake.files.insert(format!("{root}\\usr\\bin\\pacman.exe"), String::new());
    fake.answer(RUN_QUERY, "    ASB    REG_SZ    powershell.exe\n");
    set_board(&mut fake, Some([4, 18, 6]), Some([1, 7, 6]), None);
    fake
}

fn pacman(root: &str, action: &str) -> String {
    format!("  {root}\\usr\\bin\\pacman.exe {action} --needed {BOARD_PACKAGES}")
}

#[test]
fn windows_with_the_board_ready_prints_the_windows_checks_and_no_commands() {
    let fake = windows(MSYS2, &["bun.exe"]);
    let (code, lines) = fake.main(&[]);
    assert_eq!(code, 0);
    let expected = [
        "ASB doctor: Windows 11 Pro, family windows",
        "",
        "Window",
        "  ok       GTK 4.18.6",
        "  ok       Libadwaita 1.7.6",
        "Options",
        "  info     QR code: not available",
        &format!("  ok       Bun ({}/bun.exe), for ASB Bridge", fake.bin()),
        "  ok       Autostart: Windows Run value",
    ];
    assert_eq!(lines, expected);
    let data = fake.json();
    assert_eq!(
        data["system"],
        json!({ "name": "Windows 11 Pro", "id": null, "versionId": "10.0.26200", "family": "windows", "mode": "normal" })
    );
    assert_eq!(data["board"], json!({ "ok": true, "reason": "" }));
    assert_eq!(
        data["commands"],
        json!({ "required": null, "optional": null, "node": null, "firewall": [], "msys2": null })
    );
    assert_eq!(fake.collect().advice, Vec::<String>::new());
    // Windows reads no os-release.
    assert_eq!(*fake.reads.borrow(), Vec::<String>::new());
}

#[test]
fn windows_doctor_reads_the_answer_and_approve_switches_from_the_running_engine() {
    let mut fake = windows(MSYS2, &[]);
    fake.phone = Some(json!({ "answer": true, "approve": true }));
    fake.claude = Some(vec![hook("claude", "installed (questions only)")]);
    fake.codex = Some(vec![hook("codex", "installed")]);
    let states = |fake: &Fake| hook_rows(fake).into_iter().map(|(status, _)| status).collect::<Vec<_>>();
    assert_eq!(states(&fake), ["warn", "ok"]);
    fake.has_phone_part = false;
    assert_eq!(states(&fake), ["info", "ok"]);
    assert_eq!(fake.phone_requests.get(), 1);
}

#[test]
fn windows_without_msys2_prints_the_winget_line_then_the_pacman_line_and_still_exits_with_0() {
    let mut fake = windows(MSYS2, &["bun.exe"]);
    fake.env.swap_remove("ASB_PYTHON");
    fake.files.clear();
    fake.programs.clear();
    let (code, lines) = fake.main(&[]);
    assert_eq!(code, 0);
    let expected = [
        "Window",
        "  missing  GTK 4",
        "  missing  Libadwaita",
        "Options",
        "  info     QR code: not available",
        &format!("  ok       Bun ({}/bun.exe), for ASB Bridge", fake.bin()),
        "  info     Autostart: not installed",
        "",
        "Install MSYS2 and the board packages:",
        "  winget install --id MSYS2.MSYS2 -e",
        &pacman(MSYS2, "-S"),
    ];
    assert_eq!(lines[2..], expected);
    // ASB prints the commands and never runs them.
    assert_eq!(fake.calls(), [&format!("{TRAY} --probe"), RUN_QUERY]);
    assert_eq!(*fake.reads.borrow(), ["C:\\msys64\\usr\\bin\\pacman.exe"]);
    let report = fake.collect();
    assert_eq!(report.board.reason, "GTK 4 is not installed. Libadwaita is not installed.");
    assert_eq!(report.commands.msys2.unwrap().join(" "), "winget install --id MSYS2.MSYS2 -e");
    // Old libraries need an update of the whole MSYS2.
    set_board(&mut fake, Some([4, 13, 9]), Some([1, 7, 6]), None);
    let expected =
        ["Install MSYS2 and the board packages:", "  winget install --id MSYS2.MSYS2 -e", &pacman(MSYS2, "-Syu")];
    assert_eq!(tail(&fake.lines(), 3), expected);
}

#[test]
fn windows_with_msys2_but_without_the_board_packages_prints_only_the_pacman_line() {
    // Also for an MSYS2 in another folder, so that ASB asks for no second one.
    for root in [MSYS2, "C:\\tools\\msys64"] {
        let mut fake = windows(root, &["bun.exe"]);
        for (gtk, adw) in [(None, None), (None, Some([1, 7, 6])), (Some([4, 18, 6]), None)] {
            set_board(&mut fake, gtk, adw, None);
            let report = fake.collect();
            assert_eq!(tail(&format(&report), 3), ["", "Install the board packages:", &pacman(root, "-S")]);
            assert_eq!(report.commands.msys2, None);
        }
    }
    // Another folder than the one of MSYS2 has no pacman, and another file than python.exe does not name it.
    let other_files = ["D:\\msys64\\ucrt64\\bin\\python3.exe", "D:\\msys64\\ucrt64\\bin/python.exe"];
    for python in ["C:\\Python\\python.exe", "\\ucrt64\\bin\\python.exe"].into_iter().chain(other_files) {
        let mut fake = windows(MSYS2, &[]);
        set_board(&mut fake, None, None, None);
        fake.set_env("ASB_PYTHON", python);
        assert_eq!(fake.lines().last().unwrap(), &pacman(MSYS2, "-S"));
    }
}

#[test]
fn windows_with_gtk_or_libadwaita_too_old_prints_the_pacman_update_line() {
    for (gtk, adw) in [([4, 10, 5], [1, 7, 6]), ([4, 18, 6], [1, 3, 6]), ([4, 10, 5], [1, 3, 6])] {
        let mut fake = windows(MSYS2, &[]);
        set_board(&mut fake, Some(gtk), Some(adw), None);
        let lines = fake.lines();
        assert_eq!(tail(&lines, 2), ["Install the board packages:", &pacman(MSYS2, "-Syu")]);
        assert_eq!(lines.contains(&"  old      GTK 4.10.5, needs 4.14 or later".to_owned()), gtk[1] == 10);
        assert_eq!(lines.contains(&"  old      Libadwaita 1.3.6, needs 1.5 or later".to_owned()), adw[1] == 3);
    }
}

// The engine cannot start the npm shim bun.cmd, so it does not count.
#[test]
fn windows_with_only_bun_cmd_on_path_says_that_bun_is_not_found() {
    let fake = windows(MSYS2, &["bun.cmd"]);
    let detail = "Bun: not found. ASB Bridge needs it.".to_owned();
    let expected = Check { id: "bun", group: "Options", status: "info", detail };
    assert_eq!(check(&fake.collect().checks, "bun"), Some(&expected));
}

#[test]
fn the_hook_states_map_to_ok_info_and_warn_and_not_installed_is_a_warning_only_with_the_answer_switch_on() {
    let states = ["installed", "not installed", "other launcher", "invalid settings", "not found"];
    let advice = ["Install the Claude Code hook:", "  asb agent claude-hook install"];
    for (answer, not_installed) in [(false, "info"), (true, "warn")] {
        let mut fake = linux(DEBIAN);
        fake.phone = Some(json!({ "enabled": false, "answer": answer }));
        fake.claude = Some(states.iter().map(|state| hook(&format!("profile-{state}"), state)).collect());
        let expected = ["ok", not_installed, "warn", "warn", "info"];
        let detail = |state| format!("Claude Code hook (~/profile-{state}): {state}");
        assert_eq!(hook_rows(&fake), std::array::from_fn::<_, 5, _>(|index| (expected[index], detail(states[index]))));
        let report = fake.collect();
        let lines = format(&report);
        let rows = [
            "Phone answers".to_owned(),
            format!("  ok       {}", detail(states[0])),
            format!("  {not_installed:<9}{}", detail(states[1])),
        ];
        assert_eq!(from(&lines, "Phone answers")[..3], rows);
        assert_eq!(tail(&lines, 2), advice);
        assert!(engine_ready(&report.checks));
    }
    let mut quiet = linux(DEBIAN);
    quiet.claude = Some(vec![hook("p", "installed")]);
    assert_eq!(quiet.collect().advice, Vec::<String>::new());
    // A reader with an error gives no row.
    (quiet.claude, quiet.codex) = (None, None);
    assert_eq!(hook_rows(&quiet), []);
}

#[test]
fn the_questions_only_hook_is_a_warning_only_with_the_approve_switch_on_and_its_advice_asks_for_approvals() {
    let questions = || hook("q", "installed (questions only)");
    for (phone, status) in [
        (Some(json!({ "answer": true, "approve": false })), "info"),
        (Some(json!({ "answer": true, "approve": true })), "warn"),
        // Without an engine, the switch counts as off.
        (None, "info"),
    ] {
        let mut fake = linux(DEBIAN);
        fake.phone = phone;
        fake.claude = Some(vec![questions(), hook("i", "installed")]);
        let expected = [
            (status, "Claude Code hook (~/q): installed (questions only)".to_owned()),
            ("ok", "Claude Code hook (~/i): installed".to_owned()),
        ];
        assert_eq!(hook_rows(&fake), expected);
        let expected = ["Install the Claude Code hook for approvals:", "  asb agent claude-hook install"];
        assert_eq!(fake.collect().advice, expected);
        // With a profile that has no hook, the plain advice only, once.
        fake.claude = Some(vec![questions(), hook("n", "not installed")]);
        assert_eq!(fake.collect().advice, ["Install the Claude Code hook:", expected[1]]);
    }
}

/// The saved app sources: a Codex and a Claude Desktop profile.
fn write_sources(fake: &Fake, codex: &str, claude_projects: &str) {
    let source = |provider: &str, folder: &str, projects: Option<&str>| {
        let mut source = json!({ "id": provider, "provider": provider, "label": provider, "dataDir": folder, "launcher": "", "enabled": true });
        source.as_object_mut().unwrap().extend(projects.map(|projects| ("projectsDir".to_owned(), json!(projects))));
        source
    };
    let sources =
        [source("codex", codex, None), source("claude-desktop-code", &fake.path("claude-app"), Some(claude_projects))];
    fs::create_dir_all(fake.path("config/asb")).unwrap();
    let text = json!({ "version": 1, "sources": sources }).to_string();
    fs::write(fake.path("config/asb/sources.json"), text).unwrap();
}

/// Each file below a folder with its time, size, and mode.
fn snapshot(folder: &str) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    let row = |name: String| {
        let info = fs::metadata(format!("{folder}/{name}")).unwrap();
        format!("{name} {} {} {} {}", info.mtime(), info.mtime_nsec(), info.len(), info.mode())
    };
    read_dir_recursive(folder).unwrap().into_iter().map(row).collect()
}

/// A Debian with the real hook readers, in the temporary folder.
fn with_own_readers() -> Fake {
    let mut fake = linux(DEBIAN);
    fake.has_own_hook_readers = true;
    let (home, config) = (fake.path(""), fake.path("config"));
    fake.set_env("HOME", home.trim_end_matches('/'));
    fake.set_env("XDG_CONFIG_HOME", &config);
    fake
}

#[test]
fn doctor_reads_the_hook_state_of_the_asb_claude_profiles_and_writes_nothing() {
    let fake = with_own_readers();
    fs::create_dir_all(fake.path("claude-profile")).unwrap();
    fs::write(fake.path("claude-profile/settings.json"), r#"{"env":{"MADE_UP":"made-up-secret"}}"#).unwrap();
    write_sources(&fake, &fake.path(".codex"), &fake.path("claude-profile/projects"));
    let before = snapshot(&fake.path(""));
    let report = fake.collect();
    let rows: Vec<_> = hook_rows(&fake).into_iter().filter(|(_, detail)| detail.starts_with("Claude")).collect();
    assert_eq!(rows, [("info", "Claude Code hook (~/claude-profile): not installed".to_owned())]);
    assert!(!format!("{report:?}").contains("made-up-secret"));
    assert_eq!(snapshot(&fake.path("")), before);
}

#[test]
fn doctor_shows_codex_hook_states_and_advises_reinstall_only_for_another_launcher() {
    let launcher = "/opt/asb-test/bin/asb";
    let mut fake = with_own_readers();
    fake.set_env("ASB_INSTALLED_LAUNCHER", launcher);
    fake.phone = Some(json!({ "answer": true, "approve": true }));
    let folder = fake.path("codex-test");
    fs::create_dir_all(&folder).unwrap();
    write_sources(&fake, &folder, &fake.path("claude/projects"));
    for (command, state, status) in
        [("", "not installed", "info"), (launcher, "installed", "ok"), ("/other/asb", "other launcher", "warn")]
    {
        if !command.is_empty() {
            let hook = json!({ "type": "command", "command": format!("{command} agent codex-wait"), "timeout": 45 });
            let groups = json!([{ "matcher": "^Bash$", "hooks": [hook] }]);
            let text = json!({ "hooks": { "PermissionRequest": groups }, "other": "made-up-secret" }).to_string();
            fs::write(fake.path("codex-test/hooks.json"), text).unwrap();
        }
        let report = fake.collect();
        let row = check(&report.checks, "codex-hook").unwrap();
        assert_eq!((row.status, row.detail.as_str()), (status, format!("Codex hook (~/codex-test): {state}").as_str()));
        let expected: &[&str] = if state == "other launcher" {
            &["Install the Codex hook again:", "  asb agent codex-hook install"]
        } else {
            &[]
        };
        let is_codex = |line: &&String| line.contains("Codex hook") || line.contains("codex-hook");
        assert_eq!(report.advice.iter().filter(is_codex).collect::<Vec<_>>(), expected);
        assert!(!format!("{report:?}").contains("made-up-secret"));
    }
}

#[test]
fn kitty_remote_control_is_reachable_with_kitty_on_path_and_the_two_keys_else_not_set_up_with_the_advice() {
    let conf = format!("{HOME}/.config/kitty/kitty.conf");
    let ready = "font_family made-up-font-marker\nallow_remote_control socket-only\n# made-up comment marker\n\
                 listen_on unix:${XDG_RUNTIME_DIR}/kitty-{kitty_pid}\n";
    let advice = [
        "In kitty.conf:",
        "  allow_remote_control socket-only",
        "  listen_on unix:${XDG_RUNTIME_DIR}/kitty-{kitty_pid}",
    ];
    let mut fake = linux(DEBIAN);
    fake.files.insert(conf.clone(), ready.to_owned());
    // No kitty on PATH: no line and no advice, and kitty.conf is not read.
    let report = fake.collect();
    assert_eq!((check(&report.checks, "kitty-remote"), report.advice.len()), (None, 0));
    assert!(!fake.reads.borrow().contains(&conf));
    fake.install("bin", &["kitty"]);
    for (text, is_ok) in [
        (ready.to_owned(), true),
        (ready.replace("socket-only", "yes"), true),
        (ready.replace("socket-only", "socket"), true),
        (ready.replace("unix:${XDG_RUNTIME_DIR}/", "unix:@"), true),
        (ready.replace("socket-only", "no"), false),
        (ready.replace("unix:", "tcp:"), false),
        ("allow_remote_control socket-only\n".to_owned(), false),
        (String::new(), false),
        (format!("{ready}allow_remote_control no\n"), false),
    ] {
        fake.files.insert(conf.clone(), text.clone());
        let lines = fake.lines();
        let (status, state) = if is_ok { ("ok", "reachable") } else { ("info", "not set up") };
        assert!(lines.contains(&format!("  {status:<9}kitty remote control: {state}")), "{text}");
        assert_eq!(advice.iter().all(|line| lines.iter().any(|own| own == line)), !is_ok, "{text}");
        assert!(fake.reads.borrow().contains(&conf));
        assert!(!lines.join("\n").contains("marker"));
    }
}

#[test]
fn agy_lines_say_if_agy_is_found_and_the_states_of_the_hook_and_the_title_and_show_no_other_line_of_the_file() {
    let launcher = "/opt/asb-test/bin/asb";
    let platform = Platform::Linux;
    let mut fake = with_own_readers();
    fake.has_own_hook_readers = false;
    fake.set_env("ASB_INSTALLED_LAUNCHER", launcher);
    let folders = [".gemini/config", ".gemini/antigravity-cli"];
    let own = json!({ "asb": agy_hook_entry(launcher, platform).to_value() }).to_string();
    let changed = json!({ "asb": agy_hook_entry("/other/asb", platform).to_value() }).to_string();
    let title = json!({ "title": agy_title_entry(launcher, platform).to_value() }).to_string();
    let other = json!({ "title": { "type": "command", "command": "echo hi", "enabled": true } }).to_string();
    let rows = |fake: &Fake, hooks: &str, settings: &str| {
        for (folder, name, text) in [(folders[0], "hooks.json", hooks), (folders[1], "settings.json", settings)] {
            fs::create_dir_all(fake.path(folder)).unwrap();
            let _ = fs::remove_file(fake.path(&format!("{folder}/{name}")));
            if !text.is_empty() {
                let text = text.replacen('{', "{\"made\":\"up-marker\",", 1).replace(",}", "}");
                fs::write(fake.path(&format!("{folder}/{name}")), text).unwrap();
            }
        }
        let lines = fake.lines();
        assert!(!lines.join("\n").contains("marker"));
        lines.into_iter().filter(|line| line.contains("agy")).collect::<Vec<_>>()
    };
    // Without agy, only an own key gives the lines.
    assert_eq!(rows(&fake, "", ""), Vec::<String>::new());
    assert_eq!(rows(&fake, "{}", ""), Vec::<String>::new());
    let (missing, no_title) = ("  info     agy: not found", "  info     agy title: not installed");
    assert_eq!(rows(&fake, &own, ""), [missing, "  ok       agy hook: installed", no_title]);
    assert_eq!(rows(&fake, &changed, ""), [missing, "  warn     agy hook: changed", no_title]);
    fake.install("bin", &["agy"]);
    let (found, installed) = ("  ok       agy: found", "  ok       agy hook: installed");
    let bare = [
        found,
        "  info     agy hook: not installed",
        no_title,
        "Install the agy hook:",
        "  asb agent agy-hook install",
    ];
    assert_eq!(rows(&fake, "", ""), bare);
    assert_eq!(rows(&fake, "{}", ""), bare);
    assert_eq!(rows(&fake, &own, ""), [found, installed, no_title]);
    assert_eq!(rows(&fake, &own, &title), [found, installed, "  ok       agy title: installed"]);
    assert_eq!(rows(&fake, &own, &other), [found, installed, "  info     agy title: other"]);
    assert_eq!(rows(&fake, &own, "not json"), [found, installed, "  warn     agy title: invalid settings"]);
    assert_eq!(rows(&fake, &changed, ""), [found, "  warn     agy hook: changed", no_title]);
    // They are in the Options group, before the row of Pi.
    fake.pi = Some(DoctorRow { id: "pi", level: "ok", text: "Pi: made-up".to_owned() });
    let checks = fake.collect().checks;
    let last: Vec<_> = checks[checks.len() - 4..].iter().map(|check| (check.id, check.group)).collect();
    assert_eq!(last, ["agy", "agy-hook", "agy-title", "pi"].map(|id| (id, "Options")));
}

/// The part of `the install guide matches installCommand and the commands that asb doctor prints` about doctor; the guide is in `docs.rs`.
#[test]
fn a_bare_system_of_each_family_gets_the_commands_of_the_package_table() {
    let required = [Need::Openssl, Need::Xdg, Need::Gtk, Need::Adw];
    for family in &FAMILIES {
        let mut fake = linux_with(&format!("ID={}\n", family.ids[0]), &[]);
        fake.programs.clear();
        let commands = fake.collect().commands;
        let command = |needs: &[Need]| install_command(Some(family), needs, Mode::Normal, "sudo");
        assert_eq!((commands.required, commands.optional), (command(&required), command(&[Need::Sound])));
        assert_eq!(command(&required).is_some(), family.name != "nixos");
    }
}

/// The checks of the real system, in a home and with a PATH that have nothing: no program runs, and no engine is there.
#[test]
fn the_checks_of_this_system_run_and_a_missing_tray_program_is_no_error() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().to_str().unwrap();
    let mut env = Env::default();
    for name in ["HOME", "PATH", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR", "XDG_STATE_HOME"] {
        env.insert(name.to_owned(), folder.to_owned());
    }
    let bridge = asb::doctor::BridgeState { starts_bun: &|| false, pi: &|| Ok(None) };
    let report = with_system((&env, folder, Platform::CURRENT), folder, bridge, |options| collect(&options).unwrap());
    assert_eq!(report.board.reason, "GTK 4 is not installed. Libadwaita is not installed.");
    assert_eq!(check(&report.checks, "openssl").unwrap().status, "missing");
    write_program(temp.path().join("openssl"));
    let report = with_system((&env, folder, Platform::CURRENT), folder, bridge, |options| collect(&options).unwrap());
    // It ends with an error, so doctor shows its path.
    assert_eq!(check(&report.checks, "openssl").unwrap().detail, format!("openssl ({folder}/openssl)"));
}
