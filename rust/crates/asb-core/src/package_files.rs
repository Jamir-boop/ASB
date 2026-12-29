//! The files of an installed ASB (`scripts/asb-package.mjs`).

/// Every file of a package but its programs, in the order of JavaScript `sort()`. Keep this list explicit: a source checkout can contain private local
/// files. It has the Windows files too, because a machine of a group sends these files to a member with the other system.
///
/// The scripts are the ones that files of 1.26.0 on a disk still start, and the ones that an engine of 1.x asks for (C-05 of the allowed differences).
/// The programs are not in this list, because a package can lack the archives of the other systems: `machine_update::PROGRAM_HASHES` and
/// `program_archive`, and in an installed ASB also `installed_programs`.
pub const RUNTIME_FILES: [&str; 79] = [
    ".agents/plugins/marketplace.json",
    "LICENSE",
    "README.md",
    "THIRD_PARTY_NOTICES.md",
    "assets/icons/ASB-disc-provenance.md",
    "assets/icons/README.md",
    "assets/icons/asb-agent-symbolic.svg",
    "assets/icons/asb-antigravity-symbolic.svg",
    "assets/icons/asb-chat-symbolic.svg",
    "assets/icons/asb-claude-symbolic.svg",
    "assets/icons/asb-command-symbolic.svg",
    "assets/icons/asb-discard-symbolic.svg",
    "assets/icons/asb-drawer-filled-symbolic.svg",
    "assets/icons/asb-drawer-symbolic.svg",
    "assets/icons/asb-filter-symbolic.svg",
    "assets/icons/asb-globe-symbolic.svg",
    "assets/icons/asb-inbox-symbolic.svg",
    "assets/icons/asb-keep-symbolic.svg",
    "assets/icons/asb-link-symbolic.svg",
    "assets/icons/asb-machine-symbolic.svg",
    "assets/icons/asb-mcode-symbolic.svg",
    "assets/icons/asb-messages-symbolic.svg",
    "assets/icons/asb-muted-symbolic.svg",
    "assets/icons/asb-name-symbolic.svg",
    "assets/icons/asb-openai-symbolic.svg",
    "assets/icons/asb-opencode-symbolic.svg",
    "assets/icons/asb-pi-symbolic.svg",
    "assets/icons/asb-pin-outline-symbolic.svg",
    "assets/icons/asb-pin-symbolic.svg",
    "assets/icons/asb-terminal-symbolic.svg",
    "assets/icons/asb-tray-32.png",
    "assets/icons/asb-unpin-symbolic.svg",
    "assets/icons/asb-usage-symbolic.svg",
    "assets/icons/asb.ico",
    "assets/icons/local.asb.AgentSwitchBoard.svg",
    "assets/pets/README.md",
    "assets/pets/pets.json",
    "assets/sounds/opencode-LICENSE.txt",
    "assets/sounds/opencode_nope_03.wav",
    "assets/sounds/opencode_staplebops_01.wav",
    "assets/sounds/opencode_staplebops_02.wav",
    "assets/sounds/opencode_staplebops_04.wav",
    "bridge/.codex-plugin/plugin.json",
    "bridge/.mcp.json",
    "bridge/LICENSE",
    "bridge/README.md",
    "bridge/agent-skills/claude/bridge/SKILL.md",
    "bridge/agent-skills/codex/bridge/SKILL.md",
    "bridge/agent-skills/codex/bridge/agents/openai.yaml",
    "bridge/agent-skills/opencode/bridge/SKILL.md",
    "bridge/dist/agy.js",
    "bridge/dist/mcode.js",
    "bridge/dist/opencode.js",
    "bridge/dist/pi-host.js",
    "bridge/dist/pi.js",
    "bridge/hooks/hooks.json",
    "bridge/package.json",
    "gnome-shell/extension.js",
    "gnome-shell/icons/asb-antigravity-symbolic.svg",
    "gnome-shell/icons/asb-chat-symbolic.svg",
    "gnome-shell/icons/asb-claude-symbolic.svg",
    "gnome-shell/icons/asb-mcode-symbolic.svg",
    "gnome-shell/icons/asb-openai-symbolic.svg",
    "gnome-shell/icons/asb-opencode-symbolic.svg",
    "gnome-shell/icons/asb-pi-symbolic.svg",
    "gnome-shell/metadata.json",
    "gnome-shell/model.js",
    "gnome-shell/stylesheet.css",
    "install.sh",
    "package.json",
    "scripts/asb",
    "scripts/asb-console-input.ps1",
    "scripts/asb-desktop.mjs",
    "scripts/asb-package.mjs",
    "scripts/asb-tray.ps1",
    "scripts/asb-update.mjs",
    "scripts/asb.mjs",
    "src/build.txt",
    "uninstall.sh",
];

/// The files of the GNOME Shell extension, from its folder.
pub fn panel_files() -> impl Iterator<Item = &'static str> {
    RUNTIME_FILES.iter().filter_map(|file| file.strip_prefix("gnome-shell/"))
}

/// The programs in the archive of a system, with these plain names. A package has them in its folder `bin`.
pub fn program_names(system: &str) -> &'static [&'static str] {
    if system.starts_with("win32-") {
        &["asb.exe", "asb-board.exe", "asb-tray.exe"]
    } else if system.ends_with("-musl") {
        &["asb", "asb-board", "asb-tray"]
    } else {
        // The static program is for a system where the other one does not start, for example NixOS.
        &["asb", "asb-board", "asb-musl", "asb-tray"]
    }
}

/// The `asb` program that runs where this one runs. A system that cannot start the first program of its archive, for example NixOS, runs the static one.
pub fn own_program_name(system: &str, is_static: bool) -> &'static str {
    if is_static && !system.ends_with("-musl") { "asb-musl" } else { program_names(system)[0] }
}

/// `bin/<first name>` one more time: the Codex plugin can start only a program in its own folder.
pub fn bridge_program(system: &str) -> &'static str {
    if system.starts_with("win32-") { "bridge/bin/asb.exe" } else { "bridge/bin/asb" }
}

/// The unpacked programs of an installed ASB. No package between two machines has them.
pub fn installed_programs(system: &str) -> impl Iterator<Item = String> {
    let bin = program_names(system).iter().map(|name| format!("bin/{name}"));
    bin.chain([bridge_program(system).to_owned()])
}

/// The file gets mode 0755.
pub fn executable(file: &str) -> bool {
    file.ends_with(".sh")
        || matches!(file, "scripts/asb" | "scripts/asb.mjs")
        || file.starts_with("bin/")
        || file.starts_with("bridge/bin/")
}

/// A relative path whose parts have only `A-Z a-z 0-9 . _ -`, with no `.` or `..` part.
pub fn safe_relative_file(name: &str) -> bool {
    name.split('/').all(|part| {
        !matches!(part, "" | "." | "..")
            && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    })
}
