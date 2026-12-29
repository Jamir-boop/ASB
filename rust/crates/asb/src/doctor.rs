//! `asb doctor` (port of `scripts/asb-doctor.mjs`): it checks the system and prints the install commands. It never runs them.
//!
//! The rows for Node.js, sqlite3, Python, PyGObject, and the Python QR module are gone, because 2.0.0 does not need them (decision R-10). The row for Bun
//! stays while an installed copy of ASB Bridge still starts Bun.

use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

use asb_core::agy::screen::agy_kitty_doctor;
use asb_core::concurrency::map_with_concurrency;
use asb_core::hook_install::agy::{DoctorRow, agy_hook_doctor};
use asb_core::hook_install::{
    HookResult, INSTALLED, INVALID_SETTINGS, NOT_FOUND, NOT_INSTALLED, OTHER_LAUNCHER, PermissionRequestHook,
    QUESTIONS_ONLY, claude, codex, home_form, phone_hook_launcher, read_hook_targets,
};
use asb_core::js::{self, Lossless};
use asb_core::linux_system::{
    ADW_FLOOR, BoardCheck, BoardProbe, BoardVersions, GTK_FLOOR, MSYS2_FOLDER, at_least, board_check, library_folders,
    package_program, shell_text, short_version,
};
use asb_core::machine_group::{object, text};
use asb_core::path::{posix, win32};
use asb_core::platform::{Env, Platform, env_text};
use asb_core::platform_paths::{bun_on_path, executable_file, find_bun, find_executable, runtime_dir};
use asb_core::process::{RunOptions, Runner, run_command};
use asb_core::program;
use asb_core::runtime_text::{read_text, uninterrupted};
use asb_core::sources::AppSource;
use asb_engine::instance::{RequestOptions, find_running_service};
use asb_engine::sounds::PLAYERS;
use tokio::task::LocalSet;

use crate::distros::{Family, Mode, Need, detect_family, install_command, parse_os_release};
use crate::engine_windows::RUN_KEY;
use crate::group::{self, items, shown};
use crate::service::{AUTOSTART_MARKER, UNIT_MARKER, autostart_path, unit_path};

const USAGE: &str = "Usage: asb doctor [--json]";
const ENGINE: &str = "Engine";
const WINDOW: &str = "Window";
const OPTIONS: &str = "Options";
const PHONE_ANSWERS: &str = "Phone answers";
const GROUPS: [&str; 4] = [ENGINE, WINDOW, OPTIONS, PHONE_ANSWERS];
const GENTOO_NOTE: &str = "Build media-video/pipewire with USE=extra (for pw-play).";
const RESTART_NOTE: &str = "Restart the computer to use the new packages.";
const FLAKE_LINE: &str = "Use the flake: nix profile install github:Jamir-boop/ASB";
// The Windows board runs on MSYS2 UCRT64. The folder of its libraries gives the MSYS2 folder, else it is the default one.
// MSYS2 does not support a folder with a space, so the pacman command has no quotes.
const MSYS2_ROOT: &str = "C:\\msys64";
const WINGET_MSYS2: [&str; 5] = ["winget", "install", "--id", "MSYS2.MSYS2", "-e"];
const MSYS2_PACKAGES: [&str; 2] = ["mingw-w64-ucrt-x86_64-gtk4", "mingw-w64-ucrt-x86_64-libadwaita"];
const PROGRAM_LIMIT: Duration = Duration::from_secs(5);

/// The needs in words, for systems without an install command.
fn label(need: Need) -> String {
    match need {
        Need::Openssl => "openssl".to_owned(),
        Need::Xdg => "xdg-utils".to_owned(),
        Need::Gtk => format!("GTK {}.{} or later", GTK_FLOOR[0], GTK_FLOOR[1]),
        Need::Adw => format!("Libadwaita {}.{} or later", ADW_FLOOR[0], ADW_FLOOR[1]),
        Need::Sound => PLAYERS.map(|(name, _)| name).join(" or "),
        Need::Xvfb | Need::Dbus | Need::Font => need.name().to_owned(),
    }
}

/// `text(command, needs)`: the command when the family has one, else the needs in words.
fn command_or_words(command: Option<&Vec<String>>, needs: &[Need]) -> String {
    command
        .map_or_else(|| needs.iter().map(|need| label(*need)).collect::<Vec<_>>().join(", "), |words| words.join(" "))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub id: &'static str,
    pub group: &'static str,
    /// `ok`, `missing`, `old`, `info`, or `warn`
    pub status: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct System {
    pub name: String,
    pub id: Option<String>,
    pub version_id: Option<String>,
    pub family: Option<&'static str>,
    pub mode: Mode,
}

/// The commands that doctor prints, each as its words.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Commands {
    pub required: Option<Vec<String>>,
    pub optional: Option<Vec<String>>,
    pub firewall: Vec<Vec<String>>,
    /// Only on Windows: the command that installs MSYS2 itself.
    pub msys2: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub system: System,
    pub checks: Vec<Check>,
    pub board: BoardCheck,
    pub commands: Commands,
    pub advice: Vec<String>,
}

/// What the checks ask. `with_system` gives the ones of this PC, and tests give their own.
pub struct DoctorOptions<'a> {
    pub env: &'a Env,
    pub home: &'a str,
    pub platform: Platform,
    pub run: Runner<'a>,
    /// A missing file has an empty text.
    pub read: &'a dyn Fn(&str) -> io::Result<String>,
    pub exists: &'a dyn Fn(&str) -> bool,
    /// The program of the board check.
    pub tray_program: &'a str,
    /// The reply of `/api/phone` of the running engine. `None` leaves out the firewall part and the phone switches (`asb setup` step 0).
    pub phone: Option<&'a dyn Fn() -> Option<Lossless>>,
    pub user_name: &'a dyn Fn() -> io::Result<String>,
    /// `os.version()` and `os.release()`, only for Windows.
    pub windows_version: &'a dyn Fn() -> (String, String),
    pub claude_hook: &'a dyn Fn() -> io::Result<Vec<HookResult>>,
    pub codex_hook: &'a dyn Fn() -> io::Result<Vec<HookResult>>,
    pub bridge: BridgeState<'a>,
}

/// What the Bridge command knows (`asb bridge`).
#[derive(Clone, Copy)]
pub struct BridgeState<'a> {
    /// Does an installed copy of ASB Bridge still start Bun?
    pub starts_bun: &'a dyn Fn() -> bool,
    /// The row for the Pi extension (`piDoctor`), when there is something to say.
    pub pi: &'a dyn Fn() -> io::Result<Option<DoctorRow>>,
}

impl DoctorOptions<'_> {
    /// The stdout of a program that ended well, in at most 5 s.
    fn output(&self, program: &str, args: &[&str]) -> Option<String> {
        output(self.run, self.env, program, args)
    }

    fn find(&self, name: &str) -> io::Result<Option<String>> {
        find_executable(name, self.platform, self.env)
    }
}

fn output(run: Runner<'_>, env: &Env, program: &str, args: &[&str]) -> Option<String> {
    let options = RunOptions { env: Some(env), timeout: Some(PROGRAM_LIMIT), ..RunOptions::default() };
    run(program, args, &options).ok().map(|output| output.stdout)
}

/// The text of a file; a missing one has none.
pub fn read_or_empty(file: &str) -> io::Result<String> {
    match read_text(file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        text => text,
    }
}

/// The root command for the printed commands: doas only when doas is found and sudo is not.
pub fn root_command(env: &Env, platform: Platform) -> io::Result<&'static str> {
    let has_only_doas =
        find_executable("doas", platform, env)?.is_some() && find_executable("sudo", platform, env)?.is_none();
    Ok(if has_only_doas { "doas" } else { "sudo" })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Firewall {
    Firewalld,
    Ufw,
    None,
}

/// The active firewall. A missing program or file means "not this firewall".
pub fn firewall_state(env: &Env, run: Runner<'_>, read: &dyn Fn(&str) -> io::Result<String>) -> Firewall {
    if output(run, env, "firewall-cmd", &["--state"]).is_some_and(|state| js::trim(&state) == "running") {
        return Firewall::Firewalld;
    }
    let conf = read("/etc/ufw/ufw.conf").unwrap_or_default();
    if conf.split('\n').any(|line| js::trim(line) == "ENABLED=yes") { Firewall::Ufw } else { Firewall::None }
}

/// The commands as words, and the lines for a person. ASB only prints them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FirewallLines {
    pub commands: Vec<Vec<String>>,
    pub lines: Vec<String>,
}

/// `value` has 1 to `limit` characters, each a letter, a digit, or one of `others`.
fn is_plain_name(value: &str, limit: usize, others: &str) -> bool {
    matches!(value.len(), 1..)
        && value.len() <= limit
        && value.chars().all(|char| char.is_ascii_alphanumeric() || others.contains(char))
}

/// The rules for the addresses of `/api/phone` (`{ address, interface }`) and its port. The lines go into a root shell, so only a plain name gets one.
pub fn linux_firewall_lines(
    state: Firewall,
    addresses: &[&Lossless],
    port: Option<&Lossless>,
    root: &str,
    env: &Env,
    run: Runner<'_>,
) -> FirewallLines {
    let name = match state {
        Firewall::Firewalld => "firewalld",
        Firewall::Ufw => "ufw",
        Firewall::None => return FirewallLines::default(),
    };
    let port = match port {
        Some(Lossless::Number(port)) if port.fract() == 0.0 && (1.0..=65535.0).contains(port) => Some(*port as u16),
        _ => None,
    };
    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut notes = Vec::new();
    for item in addresses {
        let address = shown(item.get("address"));
        let interface = match item.get("interface") {
            Some(Lossless::String(name)) => name.to_string_lossy(),
            _ => String::new(),
        };
        let is_usual = address.parse::<Ipv4Addr>().is_ok() && is_plain_name(&interface, 15, "._@-");
        // A failed zone query (no zone) gives the rule without --zone.
        let zone = match port {
            Some(_) if is_usual && state == Firewall::Firewalld => {
                output(run, env, "firewall-cmd", &[&format!("--get-zone-of-interface={interface}")])
            }
            _ => None,
        };
        let zone = js::trim(zone.as_deref().unwrap_or(""));
        let Some(port) = port.filter(|_| is_usual && (zone.is_empty() || is_plain_name(zone, 64, "_-"))) else {
            notes.push(format!(
                "ASB found an unusual interface or zone name, so it prints no firewall command for {address}."
            ));
            continue;
        };
        let mut words = vec![root.to_owned()];
        if state == Firewall::Ufw {
            let port = port.to_string();
            let rule = ["ufw", "allow", "in", "on", &interface, "to", &address, "port", &port, "proto", "tcp"];
            words.extend(rule.map(str::to_owned));
        } else {
            words.extend(["firewall-cmd", "--permanent"].map(str::to_owned));
            words.extend((!zone.is_empty()).then(|| format!("--zone={zone}")));
            words.push(format!(
                "--add-rich-rule=rule family=\"ipv4\" destination address=\"{address}\" port port=\"{port}\" protocol=\"tcp\" accept"
            ));
        }
        commands.push(words);
    }
    if state == Firewall::Firewalld && !commands.is_empty() {
        commands.push([root, "firewall-cmd", "--reload"].map(str::to_owned).into());
    }
    let mut lines = Vec::new();
    if !commands.is_empty() || !notes.is_empty() {
        lines.push(format!("Phone access and machine links through {name}:"));
        let line = |words: &Vec<String>| shell_text(&words.iter().map(String::as_str).collect::<Vec<_>>());
        lines.extend(commands.iter().map(|words| format!("  {}", line(words))));
        lines.extend(notes);
    }
    FirewallLines { commands, lines }
}

/// The rows and the advice while the checks run.
#[derive(Default)]
struct Findings {
    checks: Vec<Check>,
    advice: Vec<String>,
}

impl Findings {
    fn add(&mut self, id: &'static str, group: &'static str, status: &'static str, detail: impl Into<String>) {
        self.checks.push(Check { id, group, status, detail: detail.into() });
    }

    fn advise<T: Into<String>>(&mut self, lines: impl IntoIterator<Item = T>) {
        self.advice.extend(lines.into_iter().map(Into::into));
    }

    /// The hook of each profile (read only). Not installed is a warning only while phones may answer; the questions-only entry only while phones may
    /// approve.
    fn hook_checks(&mut self, options: &DoctorOptions<'_>, phone: Option<&Lossless>) {
        let is_on = |switch| phone.and_then(|phone| phone.get(switch)) == Some(&Lossless::Bool(true));
        let warn_if = |is_warning| if is_warning { "warn" } else { "info" };
        let targets = (options.claude_hook)().unwrap_or_default();
        for HookResult { dir, state } in &targets {
            let status = match *state {
                INSTALLED => "ok",
                QUESTIONS_ONLY => warn_if(is_on("approve")),
                NOT_FOUND => "info",
                OTHER_LAUNCHER | INVALID_SETTINGS => "warn",
                _ => warn_if(is_on("answer")),
            };
            let detail = format!("Claude Code hook ({}): {state}", home_form(dir, options.home));
            self.add("claude-hook", PHONE_ANSWERS, status, detail);
        }
        if targets.iter().any(|target| matches!(target.state, NOT_INSTALLED | OTHER_LAUNCHER)) {
            self.advise(["Install the Claude Code hook:", "  asb agent claude-hook install"]);
        } else if targets.iter().any(|target| target.state == QUESTIONS_ONLY) {
            self.advise(["Install the Claude Code hook for approvals:", "  asb agent claude-hook install"]);
        }
        let targets = (options.codex_hook)().unwrap_or_default();
        for HookResult { dir, state } in &targets {
            let status = match *state {
                INSTALLED => "ok",
                OTHER_LAUNCHER | INVALID_SETTINGS | QUESTIONS_ONLY => "warn",
                _ => "info",
            };
            let detail = format!("Codex hook ({}): {state}", home_form(dir, options.home));
            self.add("codex-hook", PHONE_ANSWERS, status, detail);
        }
        if targets.iter().any(|target| target.state == OTHER_LAUNCHER) {
            self.advise(["Install the Codex hook again:", "  asb agent codex-hook install"]);
        }
    }

    /// The Window rows, the same on Linux and Windows. It returns the missing needs, and whether GTK or Libadwaita is too old.
    fn window_checks(&mut self, versions: &BoardVersions) -> (Vec<Need>, bool) {
        let mut missing = Vec::new();
        let mut is_old = false;
        for (id, need, label, missing_label, version, floor) in [
            ("gtk", Need::Gtk, "GTK", "GTK 4", versions.gtk, GTK_FLOOR),
            ("adw", Need::Adw, "Libadwaita", "Libadwaita", versions.adw, ADW_FLOOR),
        ] {
            let Some(version) = version else {
                self.add(id, WINDOW, "missing", missing_label);
                missing.push(need);
                continue;
            };
            let text = format!("{label} {}", version.map(|part| part.to_string()).join("."));
            if at_least(version, floor) {
                self.add(id, WINDOW, "ok", text);
            } else {
                self.add(id, WINDOW, "old", format!("{text}, needs {}.{} or later", floor[0], floor[1]));
                is_old = true;
            }
        }
        if is_old {
            missing.clear();
        }
        (missing, is_old)
    }

    fn bun_check(&mut self, options: &DoctorOptions<'_>) -> io::Result<()> {
        if !(options.bridge.starts_bun)() {
            return Ok(());
        }
        // The engine's lookup. A Codex task runs bun from the PATH of Codex, so a Bun in the standard folder only is still ok but is named.
        let Some(bun) = find_bun(options.platform, options.env, executable_file)? else {
            self.add("bun", OPTIONS, "info", "Bun: not found. ASB Bridge needs it.");
            return Ok(());
        };
        let detail = if bun_on_path(options.platform, options.env)?.as_ref() == Some(&bun) {
            format!("Bun ({bun}), for ASB Bridge")
        } else {
            format!("Bun ({bun}), not on PATH. The message relay finds it. A Codex task needs it on PATH.")
        };
        self.add("bun", OPTIONS, "ok", detail);
        Ok(())
    }

    fn row(&mut self, row: DoctorRow) {
        self.add(row.id, OPTIONS, row.level, row.text);
    }
}

fn board_of(options: &DoctorOptions<'_>) -> io::Result<(BoardCheck, Vec<String>)> {
    let folders = library_folders(options.env, options.platform, MSYS2_FOLDER)?;
    let probe = BoardProbe { env: options.env, run: options.run, program: options.tray_program, folders: &folders };
    Ok((board_check(probe), folders))
}

/// Windows needs GTK and Libadwaita of MSYS2 for the window, and nothing for the engine.
fn collect_windows(options: &DoctorOptions<'_>) -> io::Result<Report> {
    let (name, version) = (options.windows_version)();
    let system = System {
        name: if name.is_empty() { "Windows".to_owned() } else { name },
        id: None,
        version_id: Some(version),
        family: Some("windows"),
        mode: Mode::Normal,
    };
    let mut findings = Findings::default();

    // Window
    let (board, folders) = board_of(options)?;
    let (_, is_old) = findings.window_checks(&board.versions);

    // Options. The board shows no QR code on Windows.
    findings.add("qrcode", OPTIONS, "info", "QR code: not available");
    findings.bun_check(options)?;
    let has_run_value = options.output("reg", &["query", RUN_KEY, "/v", "ASB"]).is_some();
    findings.add(
        "autostart",
        OPTIONS,
        if has_run_value { "ok" } else { "info" },
        format!("Autostart: {}", if has_run_value { "Windows Run value" } else { "not installed" }),
    );

    // Commands. ASB only prints them. Old libraries need -Syu, because pacman does not support a partial update.
    let mut commands = Commands::default();
    if !board.ok {
        // The Python of the user gives the MSYS2 folder only as python.exe.
        let chosen = env_text(options.env, "ASB_PYTHON");
        let root = if win32::is_absolute(chosen) {
            msys2_root(chosen, "\\ucrt64\\bin\\python.exe")
        } else {
            board.folder.iter().chain(&folders).find_map(|folder| msys2_root(folder, "\\ucrt64\\bin"))
        };
        let root = root.unwrap_or(MSYS2_ROOT);
        let pacman = format!("{root}\\usr\\bin\\pacman.exe");
        let mut required = vec![pacman.clone(), if is_old { "-Syu" } else { "-S" }.to_owned(), "--needed".to_owned()];
        required.extend(MSYS2_PACKAGES.map(str::to_owned));
        commands.msys2 = (!(options.exists)(&pacman)).then(|| WINGET_MSYS2.map(str::to_owned).into());
        findings.advise([if commands.msys2.is_some() {
            "Install MSYS2 and the board packages:"
        } else {
            "Install the board packages:"
        }]);
        findings.advise(commands.msys2.iter().chain([&required]).map(|words| format!("  {}", words.join(" "))));
        commands.required = Some(required);
    }
    let phone = options.phone.and_then(|phone| phone());
    findings.hook_checks(options, phone.as_ref());
    if let Some(row) = (options.bridge.pi)()? {
        findings.row(row);
    }
    Ok(Report { system, checks: findings.checks, board, commands, advice: findings.advice })
}

/// The MSYS2 folder of a path with this end.
fn msys2_root<'a>(path: &'a str, wanted_end: &str) -> Option<&'a str> {
    let (root, end) = path.split_at_checked(path.len().checked_sub(wanted_end.len())?)?;
    (!root.is_empty() && end.eq_ignore_ascii_case(wanted_end)).then_some(root)
}

/// Doctor only reads the two autostart files. A file counts when it has the ASB marker.
fn autostart_checks(options: &DoctorOptions<'_>, findings: &mut Findings) -> io::Result<()> {
    let DoctorOptions { env, home, platform, .. } = *options;
    let unit = (options.read)(&unit_path(env, home)).unwrap_or_default();
    let entry = (options.read)(&autostart_path(env, home)).unwrap_or_default();
    let has_line = |text: &str, wanted: &str| text.split('\n').any(|line| line == wanted);
    let has_unit = has_line(&unit, UNIT_MARKER);
    let (status, autostart) = if has_unit {
        ("ok", "systemd user service")
    } else if has_line(&entry, AUTOSTART_MARKER) {
        ("ok", "XDG autostart")
    } else {
        ("info", "not installed")
    };
    findings.add("autostart", OPTIONS, status, format!("Autostart: {autostart}"));
    if platform != Platform::Linux || !has_unit {
        return Ok(());
    }
    if has_line(&unit, "PartOf=graphical-session.target") {
        findings.add(
            "service-unit",
            OPTIONS,
            "info",
            "Autostart: the ASB user service stops when the desktop session ends. Run asb service install to update it.",
        );
    }
    let user = (options.user_name)()?;
    if !(options.exists)(&posix::join(&["/var/lib/systemd/linger", &user])) {
        findings.add(
            "linger",
            OPTIONS,
            "info",
            format!(
                "Linger: off. ASB stops when your last session ends. To keep it running for your other machines and phone, \
                 run: loginctl enable-linger {}. After a restart, ASB still starts only after a login.",
                shell_text(&[&user])
            ),
        );
    }
    Ok(())
}

/// The desktop file for the codex: and claude: links. A failed query or a missing xdg-mime means "no handler".
fn links_check(options: &DoctorOptions<'_>, findings: &mut Findings) {
    let (run, env) = (options.run, options.env);
    let apps = ["codex", "claude"];
    let handlers = map_with_concurrency(&apps, apps.len(), |app, _| {
        let answer = output(run, env, "xdg-mime", &["query", "default", &format!("x-scheme-handler/{app}")]);
        js::trim(answer.unwrap_or_default().split('\n').next().unwrap_or("")).to_owned()
    });
    let links = apps.iter().zip(&handlers).map(|(app, handler)| {
        if handler.is_empty() {
            format!("{app}: none: ASB cannot open {app} sessions until the app handles {app}: links")
        } else {
            format!("{app}: {handler}")
        }
    });
    let detail = format!("Links: {}", links.collect::<Vec<_>>().join(", "));
    let is_ok = handlers.iter().all(|handler| !handler.is_empty());
    findings.add("links", OPTIONS, if is_ok { "ok" } else { "info" }, detail);
}

pub fn collect(options: &DoctorOptions<'_>) -> io::Result<Report> {
    if options.platform.is_windows() {
        return collect_windows(options);
    }
    let DoctorOptions { env, home, platform, .. } = *options;
    let release = parse_os_release(&(options.read)("/etc/os-release")?);
    let (family, mode) = detect_family(&release, (options.exists)("/run/ostree-booted"));
    let some = |name: &str| Some(release.get(name)).filter(|value| !value.is_empty()).map(str::to_owned);
    let system = System {
        name: some("PRETTY_NAME").or_else(|| some("NAME")).unwrap_or_else(|| "Linux".to_owned()),
        id: some("ID"),
        version_id: some("VERSION_ID"),
        family: family.map(|family| family.name),
        mode,
    };
    let root = root_command(env, platform)?;
    let mut findings = Findings::default();
    let mut required = Vec::new();
    let mut optional = Vec::new();

    // Engine
    let (openssl, xdg_open) = (options.find("openssl")?, options.find("xdg-open")?);
    if let Some(openssl) = openssl {
        // `OpenSSL 3.5.1 1 Jul 2025`: the second word is the version. When it does not run, doctor shows the path.
        let answer = options.output(&openssl, &["version"]).unwrap_or_default();
        let version = js::trim(&answer).split(js::is_white_space).filter(|word| !word.is_empty()).nth(1);
        let detail = version.map_or_else(|| format!("openssl ({openssl})"), |version| format!("openssl {version}"));
        findings.add("openssl", ENGINE, "ok", detail);
    } else {
        findings.add("openssl", ENGINE, "missing", "openssl");
        required.push(Need::Openssl);
    }
    if let Some(xdg_open) = xdg_open {
        findings.add("xdg-open", ENGINE, "ok", format!("xdg-open ({xdg_open})"));
    } else {
        findings.add("xdg-open", ENGINE, "missing", "xdg-open");
        required.push(Need::Xdg);
    }

    // Window
    let (board, _) = board_of(options)?;
    let (missing, is_old) = findings.window_checks(&board.versions);
    required.extend(missing);

    // Options. The board makes the QR code itself.
    findings.add("qrcode", OPTIONS, "ok", "QR code");
    let mut player = None;
    for (name, _) in PLAYERS {
        if player.is_none() && options.find(name)?.is_some() {
            player = Some(name);
        }
    }
    if let Some(player) = player {
        findings.add("sounds", OPTIONS, "ok", format!("Sounds ({player})"));
    } else {
        findings.add("sounds", OPTIONS, "missing", format!("Sounds ({})", label(Need::Sound)));
        optional.push(Need::Sound);
    }
    let (status, tray) = match board.versions.tray_host {
        Some(true) => ("ok", "Tray host"),
        Some(false) => ("info", "Tray host: none found. On GNOME, add the AppIndicator extension."),
        None => ("info", "Tray host: not checked (needs a session bus)"),
    };
    findings.add("tray", OPTIONS, status, tray);
    findings.bun_check(options)?;
    autostart_checks(options, &mut findings)?;
    let is_fallback = !posix::is_absolute(env_text(env, "XDG_RUNTIME_DIR"));
    findings.add(
        "runtime",
        OPTIONS,
        if is_fallback { "info" } else { "ok" },
        format!(
            "Runtime folder: {}{}",
            runtime_dir(env, platform, home),
            if is_fallback { " (XDG_RUNTIME_DIR is not set)" } else { "" }
        ),
    );
    links_check(options, &mut findings);

    // Commands. ASB only prints them.
    let mut commands = Commands {
        required: install_command(family, &required, mode, root),
        optional: install_command(family, &optional, mode, root),
        ..Commands::default()
    };
    package_advice(&mut findings, &board.versions, family, mode, is_old, [&required, &optional], &commands);
    // The firewall lines for the selected addresses of the running engine. A failed request gives no lines.
    let phone = options.phone.and_then(|phone| phone());
    if let Some(phone) = phone.as_ref().filter(|phone| phone.get("enabled") == Some(&Lossless::Bool(true))) {
        let listed = items(phone.get("addresses"));
        let entry = |address| listed.iter().find(|item| item.get("address") == Some(address));
        let entries: Vec<&Lossless> = items(phone.get("bindAddresses")).iter().filter_map(entry).collect();
        if !entries.is_empty() {
            let state = firewall_state(env, options.run, options.read);
            let rules = linux_firewall_lines(state, &entries, phone.get("port"), root, env, options.run);
            commands.firewall = rules.commands;
            findings.advise(rules.lines);
        }
    }
    findings.hook_checks(options, phone.as_ref());
    if let Some(kitty) = agy_kitty_doctor(env, platform, home, options.read)? {
        findings.add("kitty-remote", OPTIONS, kitty.status, kitty.text);
        findings.advise(kitty.advice.iter().copied());
    }
    let (rows, advice) = agy_hook_doctor(env, platform)?;
    rows.into_iter().chain((options.bridge.pi)()?).for_each(|row| findings.row(row));
    findings.advise(advice);
    Ok(Report { system, checks: findings.checks, board, commands, advice: findings.advice })
}

fn package_advice(
    findings: &mut Findings,
    versions: &BoardVersions,
    family: Option<&Family>,
    mode: Mode,
    is_old: bool,
    [required, optional]: [&[Need]; 2],
    commands: &Commands,
) {
    if !required.is_empty() {
        let line = command_or_words(commands.required.as_ref(), required);
        findings.advise(["Install the missing packages:".to_owned(), format!("  {line}")]);
    }
    if is_old {
        let name = |version: Option<[u32; 3]>| version.map_or_else(|| "none".to_owned(), short_version);
        findings.advise([format!(
            "This system has GTK {} and Libadwaita {}. The ASB window needs GTK {}.{} and Libadwaita {}.{}, \
             so ASB runs without its window. The phone and your other machines still show this machine's sessions.",
            name(versions.gtk),
            name(versions.adw),
            GTK_FLOOR[0],
            GTK_FLOOR[1],
            ADW_FLOOR[0],
            ADW_FLOOR[1]
        )]);
    }
    if !optional.is_empty() {
        let line = command_or_words(commands.optional.as_ref(), optional);
        findings.advise(["Optional:".to_owned(), format!("  {line}")]);
    }
    let has_command = commands.required.is_some() || commands.optional.is_some();
    let name = family.map_or("", |family| family.name);
    if name == "gentoo" && has_command {
        findings.advise([GENTOO_NOTE]);
    }
    if mode == Mode::Transactional && has_command {
        findings.advise([RESTART_NOTE]);
    }
    if name == "nixos" && !(required.is_empty() && optional.is_empty()) {
        findings.advise([FLAKE_LINE]);
    }
}

/// The engine can run when every Engine check is ok.
pub fn engine_ready(checks: &[Check]) -> bool {
    checks.iter().filter(|check| check.group == ENGINE).all(|check| check.status == "ok")
}

/// The lines for a person.
pub fn format(report: &Report) -> Vec<String> {
    let System { name, family, mode, .. } = &report.system;
    let mode = if *mode == Mode::Normal { String::new() } else { format!(", {}", mode.as_str()) };
    let mut lines = vec![format!("ASB doctor: {name}, family {}{mode}", family.unwrap_or("unknown")), String::new()];
    for group in GROUPS {
        let mut rows = report.checks.iter().filter(|check| check.group == group).peekable();
        if rows.peek().is_some() {
            lines.push(group.to_owned());
            lines.extend(rows.map(|check| format!("  {:<9}{}", check.status, check.detail)));
        }
    }
    if !report.advice.is_empty() {
        lines.push(String::new());
        lines.extend(report.advice.iter().cloned());
    }
    lines
}

/// The object of `--json`. The advice is not in it.
fn json(report: &Report) -> Lossless {
    let or_null = |value: Option<&str>| value.map_or(Lossless::Null, text);
    let words = |words: &Vec<String>| Lossless::Array(words.iter().map(|word| text(word)).collect());
    let command = |command: &Option<Vec<String>>| command.as_ref().map_or(Lossless::Null, words);
    let System { name, id, version_id, family, mode } = &report.system;
    let check = |check: &Check| {
        object([
            ("id", text(check.id)),
            ("group", text(check.group)),
            ("status", text(check.status)),
            ("detail", text(&check.detail)),
        ])
    };
    let Commands { required, optional, firewall, msys2 } = &report.commands;
    let mut commands = vec![
        ("required", command(required)),
        ("optional", command(optional)),
        ("node", Lossless::Null),
        ("firewall", Lossless::Array(firewall.iter().map(words).collect())),
    ];
    if *family == Some("windows") {
        commands.push(("msys2", command(msys2)));
    }
    object([
        ("schema", Lossless::Number(1.0)),
        (
            "system",
            object([
                ("name", text(name)),
                ("id", or_null(id.as_deref())),
                ("versionId", or_null(version_id.as_deref())),
                ("family", or_null(*family)),
                ("mode", text(mode.as_str())),
            ]),
        ),
        ("checks", Lossless::Array(report.checks.iter().map(check).collect())),
        ("board", object([("ok", Lossless::Bool(report.board.ok)), ("reason", text(&report.board.reason))])),
        ("commands", object(commands)),
    ])
}

/// `main(argv, options)` of `scripts/asb-doctor.mjs`
pub fn main_with(
    args: &[&str],
    options: &DoctorOptions<'_>,
    log: &dyn Fn(&str),
    log_error: &dyn Fn(&str),
) -> io::Result<i32> {
    let is_json = match args {
        [] => false,
        ["--json"] => true,
        _ => {
            log_error(USAGE);
            return Ok(2);
        }
    };
    let report = collect(options)?;
    if is_json {
        log(&js::stringify_pretty_lossless(&json(&report)));
    } else {
        format(&report).iter().for_each(|line| log(line));
    }
    Ok(if engine_ready(&report.checks) { 0 } else { 1 })
}

/// The state of the hook in each saved profile of an app.
fn hook_status(
    env: &Env,
    platform: Platform,
    hook: &PermissionRequestHook,
    targets: fn(&[AppSource]) -> Vec<String>,
) -> io::Result<Vec<HookResult>> {
    let targets = read_hook_targets(env, platform, targets)?;
    Ok(hook.status(&targets, &phone_hook_launcher(env, platform)?, platform))
}

/// It starts a runtime of its own, so it must not run in async code.
fn running_phone(env: &Env, home: &str, platform: Platform) -> Option<Lossless> {
    let request = async {
        let runtime = find_running_service(env, platform, home).await?;
        let options = RequestOptions { timeout: Duration::from_secs(2), ..RequestOptions::default() };
        group::api(&runtime, "/api/phone", options).await.ok()
    };
    asb_engine::runtime().ok()?.block_on(LocalSet::new().run_until(request))
}

/// Calls `work` with the checks of this PC. `root` is the folder of the ASB package. In async code, set `phone` to `None` first.
pub fn with_system<T>(
    (env, home, platform): (&Env, &str, Platform),
    root: &str,
    bridge: BridgeState<'_>,
    work: impl FnOnce(DoctorOptions<'_>) -> T,
) -> T {
    work(DoctorOptions {
        env,
        home,
        platform,
        run: &run_command,
        read: &read_or_empty,
        exists: &|file| uninterrupted(|| std::fs::metadata(file)).is_ok(),
        tray_program: &package_program(root, "asb-tray", platform),
        phone: Some(&|| running_phone(env, home, platform)),
        user_name: &user_name,
        windows_version: &windows_version,
        claude_hook: &|| hook_status(env, platform, &claude::HOOK, claude::hook_targets),
        codex_hook: &|| hook_status(env, platform, &codex::HOOK, codex::hook_targets),
        bridge,
    })
}

/// The command of the `asb` program.
pub fn main(args: &[&str], system: (&Env, &str, Platform), root: &str, bridge: BridgeState<'_>) -> io::Result<i32> {
    with_system(system, root, bridge, |options| main_with(args, &options, &program::log, &program::log_error))
}

#[cfg(unix)]
use asb_core::platform::user_name;

/// Only Linux has the row that needs it.
#[cfg(not(unix))]
fn user_name() -> io::Result<String> {
    Ok(String::new())
}

#[cfg(not(windows))]
fn windows_version() -> (String, String) {
    Default::default()
}

/// `os.version()` and `os.release()`: the product name of the registry and the version of the system, as libuv reads them.
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_version() -> (String, String) {
    use std::ffi::c_void;

    #[repr(C)]
    struct VersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    // The enabled features of windows-sys do not have these two calls.
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut VersionInfo) -> i32;
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            key: *mut c_void,
            folder: *const u16,
            name: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }
    const HKEY_LOCAL_MACHINE: *mut c_void = 0x8000_0002_u32 as i32 as isize as *mut c_void;
    const RRF_RT_REG_SZ: u32 = 2;
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let text_of = |units: &[u16]| String::from_utf16_lossy(units.split(|unit| *unit == 0).next().unwrap_or_default());
    let mut info = VersionInfo {
        size: size_of::<VersionInfo>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    // The size field says how large the record is.
    unsafe { RtlGetVersion(&mut info) };
    let (folder, name) = (wide("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"), wide("ProductName"));
    let mut product = [0_u16; 256];
    let mut size = size_of_val(&product) as u32;
    // Both names end with a NUL, and Windows writes at most `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            folder.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            product.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let mut version = if status == 0 { text_of(&product) } else { String::new() };
    // The registry of Windows 11 says Windows 10.
    if info.major == 10 && info.build >= 22_000 && version.starts_with("Windows 10") {
        version.replace_range(..10, "Windows 11");
    }
    let service_pack = text_of(&info.service_pack);
    if !service_pack.is_empty() {
        version = if version.is_empty() { service_pack } else { format!("{version} {service_pack}") };
    }
    (version, format!("{}.{}.{}", info.major, info.minor, info.build))
}
