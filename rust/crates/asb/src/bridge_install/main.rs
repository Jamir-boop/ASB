//! The command line of `asb bridge`, and the order of an install and an uninstall: all checks come before the first change.

use std::io;

use asb_core::js::{self, Lossless, Units};
use asb_core::path;
use asb_core::platform::Runtime;
use asb_core::program;
use tokio::task::LocalSet;

use super::codex::{install_codex, uninstall_codex, warn_bun};
use super::opencode::{OpencodeUninstall, install_opencode, uninstall_opencode};
use super::pi::{PiExtension, install_pi, uninstall_pi};
use super::program_copy::{lock_copies, remove_unused_copies};
use super::{
    AgyStatus, BridgeOptions, ClaudeHomeStatus, CodexResult, CodexStatus, OpencodeInstall, PiInstall, SkillState,
    Status, absolute, agy, claude, codex_bun_on_path, detect_targets, link_claude_registry, mcode, opencode,
    opencode_paths, pi, status, text_of,
};

const USAGE: &str = "Use: asb bridge status [--json] [--claude-home <path> ...]
     asb bridge install (--all | --codex-home <path> ... | --claude | --opencode | --agy | --pi | --mcode) [--opencode-config <path>] [--force]
     asb bridge uninstall (--all | --codex-home <path> ... | --claude | --opencode | --agy | --pi | --mcode) [--opencode-config <path>] [--force]
     asb bridge link-claude <profile-home> <shared-home>";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Installed {
    pub codex: Vec<CodexResult>,
    pub claude: Option<String>,
    pub opencode: Option<OpencodeInstall>,
    pub agy: Option<String>,
    pub pi: Option<PiInstall>,
    pub mcode: Option<String>,
}

/// The folders that are gone, or that lost their Bridge files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Uninstalled {
    pub codex: Vec<CodexResult>,
    pub claude: Option<String>,
    pub opencode: Option<OpencodeUninstall>,
    pub agy: Option<String>,
    pub pi: Option<String>,
    pub mcode: Option<String>,
}

/// The next steps of what an install changed. The last line has the words of bridge/README.md.
pub fn next_steps(codex: bool, claude: bool, opencode: bool) -> String {
    let guide = match (codex, claude) {
        (true, true) => Some("Use $bridge in Codex and /bridge in Claude Code when you want the usage guide."),
        (true, false) => Some("Use $bridge in Codex when you want the usage guide."),
        (false, true) => Some("Use /bridge in Claude Code when you want the usage guide."),
        (false, false) => None,
    };
    let lines = [
        codex.then_some("Next: open Codex, go to Plugins > ASB Bridge, and trust both hooks. Then restart Codex."),
        opencode
            .then_some("OpenCode loads the plugin by itself. A session shows to other agents after it runs a turn."),
        guide,
        Some("After an ASB upgrade, run the install command again with the same targets."),
    ];
    lines.into_iter().flatten().collect::<Vec<_>>().join("\n")
}

/// Each home once, in the order of the command line.
fn codex_homes(options: &BridgeOptions) -> Vec<String> {
    let mut homes: Vec<String> = Vec::new();
    for home in &options.codex_homes {
        if !homes.contains(home) {
            homes.push(home.clone());
        }
    }
    homes
}

fn claude_home<'a>(options: &'a BridgeOptions) -> Option<&'a str> {
    options.claude_home.as_deref().filter(|home| !home.is_empty())
}

pub fn install(options: &BridgeOptions) -> io::Result<Installed> {
    let codex_homes = codex_homes(options);
    if !codex_homes.is_empty() {
        options.needed_program("codex")?;
    }
    let root = options.checked_root()?;
    let agy = options.agy.then(|| agy::check_agy(options, true)).transpose()?;
    let pi = options.pi.then(|| pi::check_pi(options, true)).transpose()?;
    let mcode = options.mcode.then(|| mcode::check_mcode(options, true)).transpose()?;
    // Check the Claude and OpenCode folders before Codex changes anything, so their refusal leaves no partial install.
    if let Some(home) = claude_home(options) {
        claude::check_claude(home, options.force)?;
    }
    let paths = options.opencode.then(|| opencode_paths(options)).transpose()?;
    if let Some(paths) = &paths {
        opencode::check_install(paths, options.force)?;
    }
    let codex = codex_homes.iter().map(|home| install_codex(home, options)).collect::<io::Result<_>>()?;
    let claude = claude_home(options).map(|home| claude::install_claude(home, options)).transpose()?;
    let opencode = paths.map(|paths| install_opencode(options, paths)).transpose()?;
    let has_copy = agy.is_some() || pi.is_some() || mcode.is_some();
    let lock = if has_copy { lock_copies(options, true) } else { None };
    let installed = Installed {
        codex,
        claude,
        opencode,
        agy: agy.map(|target| agy::install_agy(target, &root, options)).transpose()?,
        pi: pi.map(|target| install_pi(target, &root, options)).transpose()?,
        mcode: mcode.map(|target| mcode::install_mcode(target, &root, options)).transpose()?,
    };
    if let Some(lock) = &lock {
        remove_unused_copies(options, lock);
    }
    Ok(installed)
}

pub fn uninstall(options: &BridgeOptions) -> io::Result<Uninstalled> {
    let codex_homes = codex_homes(options);
    let codex = if codex_homes.is_empty() { String::new() } else { options.needed_program("codex")? };
    options.checked_root()?;
    let agy = options.agy.then(|| agy::check_agy(options, false)).transpose()?;
    let pi = options.pi.then(|| pi::check_pi(options, false)).transpose()?;
    let mcode = options.mcode.then(|| mcode::check_mcode(options, false)).transpose()?;
    // Check the Claude and OpenCode folders before Codex changes anything, so their refusal leaves no partial uninstall.
    if let Some(home) = claude_home(options) {
        claude::check_claude(home, options.force)?;
    }
    let paths = options.opencode.then(|| opencode_paths(options)).transpose()?;
    if let Some(paths) = &paths {
        opencode::check_uninstall(paths, options.force)?;
    }
    let uninstalled = Uninstalled {
        codex: codex_homes.iter().map(|home| uninstall_codex(home, &codex, options)).collect::<io::Result<_>>()?,
        claude: claude_home(options).map(|home| claude::uninstall_claude(home, options)).transpose()?,
        opencode: paths.map(|paths| uninstall_opencode(options, paths)).transpose()?,
        agy: agy.map(|target| agy::uninstall_agy(target, options)).transpose()?,
        pi: pi.map(uninstall_pi).transpose()?,
        mcode: mcode.map(|target| mcode::uninstall_mcode(target, options)).transpose()?,
    };
    if (uninstalled.agy.is_some() || uninstalled.pi.is_some() || uninstalled.mcode.is_some())
        && let Some(lock) = lock_copies(options, false)
    {
        remove_unused_copies(options, &lock);
    }
    Ok(uninstalled)
}

fn usage<T>() -> io::Result<T> {
    Err(io::Error::other(USAGE))
}

/// `asb bridge <args>`: the exit code. The caller shows an error as `ASB Bridge failed: <text>`, with exit code 1.
pub fn main(args: &[String], context: &BridgeOptions) -> io::Result<i32> {
    let (command, args) = args.split_first().map_or(("", args), |(command, rest)| (command.as_str(), rest));
    match command {
        "link-claude" => link_claude(args, context),
        "" | "status" => show_status(args, context),
        "install" | "uninstall" => change(command == "install", args, context),
        _ => usage(),
    }
}

fn link_claude(args: &[String], context: &BridgeOptions) -> io::Result<i32> {
    let [home, shared_home] = args else { return usage() };
    if args.iter().any(|arg| arg.starts_with("--")) {
        return usage();
    }
    let result = link_claude_registry(home, shared_home, context.platform)?;
    let state = match &result.backup {
        Some(backup) => format!("linked; original registry backup {backup}"),
        None => "already linked".into(),
    };
    (context.print)(&format!("Claude {}: registry {}; {state}", result.home, result.registry));
    Ok(0)
}

fn show_status(args: &[String], context: &BridgeOptions) -> io::Result<i32> {
    let mut is_json = false;
    let mut options = context.clone();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => is_json = true,
            "--claude-home" => match args.next().map(|home| absolute(home)) {
                Some(Ok(home)) => options.claude_homes.push(home),
                _ => return usage(),
            },
            _ => return usage(),
        }
    }
    let result = status(&options)?;
    if is_json {
        (context.print)(&js::stringify_lossless(&result.to_json()));
    } else {
        status_lines(&result).iter().for_each(|line| (context.print)(line));
    }
    for item in &result.codex {
        if item.bun_on_app_server_path == Some(false) {
            warn_bun(&item.home, context.print_error);
        }
    }
    Ok(0)
}

fn skill_text(skill: SkillState, is_current: Option<bool>, target: &str) -> String {
    let skill = skill.as_str();
    match is_current {
        Some(true) => format!("{skill} (current)"),
        Some(false) => format!("{skill} (out of date: run asb bridge install {target})"),
        None => skill.to_owned(),
    }
}

fn or_missing(text: Option<&str>) -> &str {
    text.filter(|text| !text.is_empty()).unwrap_or("missing")
}

fn version_state(matches: bool, expected: Option<&Lossless>) -> String {
    if matches { "current".to_owned() } else { format!("expected {}", text_of(expected)) }
}

fn codex_line(item: &CodexStatus) -> String {
    let plugin = match (item.is_installed, item.is_enabled) {
        (true, true) => "enabled",
        (true, false) => "disabled",
        _ => "missing",
    };
    format!(
        "Codex {}: marketplace {}; plugin {plugin}; version {} ({}); hooks start={} end={}; skill {}; state files {}; bun on app-server PATH={}",
        item.home,
        or_missing(item.marketplace_source.as_ref().map(Units::to_string_lossy).as_deref()),
        or_missing(item.version()),
        version_state(item.version_matches, item.expected_version.as_ref()),
        item.trusts_session_start,
        item.trusts_session_end,
        skill_text(item.skill, item.skill_current, &format!("--codex-home {}", item.home)),
        item.state_files,
        item.bun_on_app_server_path.map_or("null", |is_found| if is_found { "true" } else { "false" }),
    )
}

fn agy_lines(agy: &AgyStatus) -> Vec<String> {
    let is_outdated = agy.files == SkillState::Ok && !agy.version_matches;
    let state = if !agy.detected {
        "not found"
    } else if !agy.list_ok {
        "MCP list unavailable"
    } else if !agy.registered {
        "not registered; asb bridge install --agy"
    } else if agy.enabled {
        "registered"
    } else {
        "disabled"
    };
    let mut lines = vec![format!(
        "agy: {state}; hook {}; bundle {}{}; live receivers {}",
        agy.hook,
        if is_outdated { "old" } else { agy.files.as_str() },
        if agy.version_matches { " (current)" } else { "" },
        agy.live_receivers,
    )];
    if is_outdated {
        let version = match &agy.version {
            Lossless::Null => "unknown".to_owned(),
            version => text_of(Some(version)),
        };
        let package = text_of(Some(&agy.expected_version));
        lines.push(format!("agy: update needed (installed {version}, package {package})"));
    }
    lines
}

fn status_lines(result: &Status) -> Vec<String> {
    let mut lines = Vec::new();
    for item in &result.codex {
        lines.push(codex_line(item));
        if let Some(warning) = item.warning {
            lines.push(format!("Warning: {}: {warning}", item.home));
        }
    }
    let claude = &result.claude;
    let skill = skill_text(claude.skill, claude.skill_current, "--claude");
    lines.push(format!("Claude {}: skill {skill}; version {}", claude.home, or_missing(claude.version.as_deref())));
    let claude_line = |item: &ClaudeHomeStatus| {
        format!("Claude {}: skill {}", item.home, skill_text(item.skill, item.skill_current, "--claude"))
    };
    lines.extend(result.claude_homes.iter().map(claude_line));
    lines.push(claude.requirement.into());
    let opencode = &result.opencode;
    let is_known = |version: &Lossless| js::truthy(&version.to_value());
    lines.push(format!(
        "OpenCode {}: plugin {}; version {} ({}); skill {}; opencode {}; live receivers {}",
        opencode.config,
        opencode.plugin.as_str(),
        if is_known(&opencode.version) { text_of(Some(&opencode.version)) } else { "missing".into() },
        version_state(opencode.version_matches, opencode.expected_version.as_ref()),
        skill_text(opencode.skill, opencode.skill_current, "--opencode"),
        or_missing(opencode.opencode_version.as_deref()),
        opencode.live_receivers,
    ));
    lines.extend(opencode.warning.map(|warning| format!("Warning: {warning}")));
    lines.extend(agy_lines(&result.agy));
    let pi = &result.pi;
    let version = if is_known(&pi.version) { format!(" {}", text_of(Some(&pi.version))) } else { String::new() };
    lines.push(format!(
        "Pi {}: extension {}{version}; pi {}; bun {}; live receivers {}",
        pi.directory,
        pi.extension.as_str(),
        if pi.detected { "found" } else { "not found" },
        if pi.bun { "found" } else { "missing" },
        pi.live_receivers,
    ));
    if pi.extension == PiExtension::Old {
        lines.push("Pi: update needed; asb bridge install --pi".into());
    }
    let mcode = &result.mcode;
    lines.push(format!(
        "MiniMax Code: {}; hook {}; {}; live receivers {}",
        if mcode.detected { "mcode found" } else { "mcode not found" },
        mcode.hook,
        if mcode.registered { "registered" } else { "not registered; asb bridge install --mcode" },
        mcode.live_receivers,
    ));
    lines.push(format!(
        "Live receivers: {}; bun: {}; codex: {}",
        result.live_receivers,
        or_missing(result.bun_version.as_deref()),
        or_missing(result.codex_version.as_deref()),
    ));
    lines
}

fn change(is_install: bool, args: &[String], context: &BridgeOptions) -> io::Result<i32> {
    let mut options = context.clone();
    options.codex_homes = Vec::new();
    let (mut is_all, mut is_claude, mut is_opencode) = (false, false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--all" => is_all = true,
            "--claude" => is_claude = true,
            "--opencode" => is_opencode = true,
            "--agy" => options.agy = true,
            "--pi" => options.pi = true,
            "--mcode" => options.mcode = true,
            "--force" => options.force = true,
            "--opencode-config" | "--codex-home" => {
                let value = args.next().filter(|value| !value.is_empty() && !value.starts_with("--"));
                let Some(value) = value else { return usage() };
                let folder = absolute(value)?;
                if arg == "--codex-home" {
                    options.codex_homes.push(folder)
                } else {
                    options.opencode_config = Some(folder)
                }
            }
            _ => return usage(),
        }
    }
    let has_target =
        is_claude || is_opencode || options.agy || options.pi || options.mcode || !options.codex_homes.is_empty();
    if is_all && has_target {
        return usage();
    }
    if has_target {
        if is_claude {
            options.claude_home = Some(absolute(&options.default_claude_home()?)?);
        }
        options.opencode |= is_opencode;
    } else {
        let targets = detect_targets(context)?;
        if !is_all {
            let or_none = |text: Option<String>| text.filter(|text| !text.is_empty()).unwrap_or_else(|| "none".into());
            (context.print)(&format!(
                "Detected Codex homes: {}\nDetected Claude home: {}\nDetected OpenCode config: {}\n{USAGE}",
                or_none(Some(targets.codex_homes.join(", "))),
                or_none(targets.claude_home),
                or_none(targets.opencode_config),
            ));
            return Ok(0);
        }
        options.codex_homes = targets.codex_homes;
        options.claude_home = targets.claude_home;
        options.opencode = targets.opencode_config.is_some();
        options.opencode_config = targets.opencode_config.or(options.opencode_config);
    }
    if is_install {
        show_install(&install(&options)?, &options)
    } else {
        show_uninstall(&uninstall(&options)?, &options)
    }
}

/// The lines of the Codex homes; true when ASB refused one.
fn show_codex(results: &[CodexResult], options: &BridgeOptions) -> io::Result<bool> {
    let mut is_refused = false;
    for result in results {
        match result {
            CodexResult::Skipped { home, warning } => {
                (options.print_error)(&format!("Warning: {home}: {warning}"));
                is_refused = true;
            }
            CodexResult::Installed { home } => {
                (options.print)(&format!("Codex {home}: installed"));
                // The install is done, so a home that ASB cannot read gets no warning, and no error.
                if super::status::home_starts_bun(home).unwrap_or(false)
                    && codex_bun_on_path(home, options)? == Some(false)
                {
                    warn_bun(home, options.print_error);
                }
            }
            CodexResult::Removed { home, history_kept } => {
                (options.print)(&format!("Codex {home}: removed; message history stays at {history_kept}"));
            }
        }
    }
    Ok(is_refused)
}

fn show_install(result: &Installed, options: &BridgeOptions) -> io::Result<i32> {
    let print = options.print;
    let is_refused = show_codex(&result.codex, options)?;
    if let Some(home) = &result.claude {
        print(&format!("Claude {home}: installed"));
    }
    if let Some(opencode) = &result.opencode {
        print(&format!("OpenCode {}: installed {}", opencode.config, text_of(opencode.version.as_ref())));
    }
    if let Some(directory) = &result.agy {
        print(&format!("agy {directory}: installed; start a new agy session"));
    }
    if let Some(PiInstall { directory, is_changed, version }) = &result.pi {
        let state = if *is_changed { "installed" } else { "unchanged" };
        print(&format!("Pi {directory}: {state} {}; start new Pi sessions to use it", text_of(version.as_ref())));
    }
    if let Some(directory) = &result.mcode {
        print(&format!("MiniMax Code {directory}: installed; start a new mcode session"));
    }
    let has_codex = result.codex.iter().any(|result| matches!(result, CodexResult::Installed { .. }));
    print(&next_steps(has_codex, result.claude.is_some(), result.opencode.is_some()));
    Ok(is_refused.into())
}

fn show_uninstall(result: &Uninstalled, options: &BridgeOptions) -> io::Result<i32> {
    let print = options.print;
    let is_refused = show_codex(&result.codex, options)?;
    if let Some(home) = &result.claude {
        print(&format!("Claude {home}: removed"));
    }
    if let Some(OpencodeUninstall { config, history_kept }) = &result.opencode {
        print(&format!("OpenCode {config}: removed; message history stays at {history_kept}"));
    }
    for (name, directory) in [("agy", &result.agy), ("Pi", &result.pi), ("MiniMax Code", &result.mcode)] {
        if let Some(directory) = directory {
            print(&format!("{name} {directory}: removed; message history kept"));
        }
    }
    // OpenCode keeps the loaded plugin in memory, so it can register sessions again until it restarts.
    if result.opencode.is_some() {
        print("Restart OpenCode to unload the ASB Bridge plugin.");
    }
    Ok(is_refused.into())
}

/// Runs a Bridge process when these are the arguments of one, and then never returns. Codex starts its server and its hook with a word, and the engine
/// starts the message relay with two. agy, mcode, and Pi start the private copy with the path of their bundle, as they started Bun:
/// `asb <folder>/agy.js`.
pub fn run_bridge_process(args: &[String]) {
    let Some((first, rest)) = args.split_first() else { return };
    let name = if path::is_absolute(first) { path::basename(first) } else { first };
    let is_program = match name {
        "codex-mcp" | "codex-hook" => true,
        "bridge-process" => rest.first().is_some_and(|word| word == "relay"),
        "agy.js" | "mcode.js" | "host.js" => path::is_absolute(first),
        _ => false,
    };
    if !is_program {
        return;
    }
    program::start(Runtime::Bun);
    let runtime = asb_engine::runtime().unwrap_or_else(|error| {
        program::log_error(&error.to_string());
        program::exit(1)
    });
    let code = LocalSet::new().block_on(&runtime, async {
        match name {
            "agy.js" => asb_bridge::agy::run_agy_cli(first).await,
            "mcode.js" => asb_bridge::mcode::run_mcode_cli(first, rest).await,
            "host.js" => asb_bridge::pi_host::run_pi_cli(first).await,
            "bridge-process" => asb_bridge::relay::run_relay_cli().await,
            asb_bridge::codex_hook::CODEX_MCP_COMMAND => asb_bridge::codex_server::run_codex_mcp_cli().await,
            _ => asb_bridge::codex_hook::run_codex_hook_cli(rest).await,
        }
    });
    // As `process.exit` of the baseline: it waits for no reader, and the runtime is not dropped first, because that waits for a read of stdin.
    program::exit(code)
}
