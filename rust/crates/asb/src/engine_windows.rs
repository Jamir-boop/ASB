//! `asb engine` on Windows: the HKCU Run value, the Start menu link, and the start through the tray program, which starts and watches the engine.

use std::io::{self, IsTerminal};
use std::time::Duration;

use asb_core::js;
use asb_core::linux_system::package_program;
use asb_core::path;
use asb_core::path::win32;
use asb_core::platform::{Env, Platform, env_text};
use asb_core::process::{RunError, RunOptions, Runner};
use asb_core::program;
use asb_core::safe_file::create_private_dir_sync;
use asb_engine::instance::ServiceRuntime;

use crate::engine::{Detached, EngineTools, engine_log_path, keep_previous_log, open_log, stop_running};
use crate::icon::ASB_APP_ID;
use crate::service::BoxFuture;

const USAGE: &str = "Usage: asb engine run|start|stop|status|install|uninstall";
pub const RUN_KEY: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// A cold start of the tray and the engine takes longer than an engine start alone.
pub const START_LIMIT: Duration = Duration::from_secs(20);

/// Writes or removes the Start menu link ASB.lnk (ASB_LINK_MODE). It touches only a link with the marker as its description, and prints
/// the path of any other ASB.lnk. It gives the link the board's AppUserModelID from ASB_LINK_APP_ID.
/// The program, the paths, and the ID come only from the environment, never from the script text.
pub const START_MENU_LINK_SCRIPT: &str = include_str!("start-menu-link.ps1");

fn tray_program(root: &str) -> String {
    package_program(root, "asb-tray", Platform::Windows)
}

/// The command of the Run value.
pub fn tray_command(root: &str) -> String {
    format!("\"{}\"", tray_program(root))
}

/// The tray starts the engine in a hidden console, which is a TTY, so the tray also sets ASB_ENGINE_LOG.
pub fn writes_engine_log(env: &Env, is_terminal: bool) -> bool {
    !is_terminal || env_text(env, "ASB_ENGINE_LOG") == "1"
}

/// The output of a Windows tray engine goes to its log, also the text of an error that ends the program.
pub fn log_to_file(log: &str) -> io::Result<()> {
    create_private_dir_sync(path::dirname(log))?;
    keep_previous_log(log);
    program::set_log_file(open_log(log, 0o666)?);
    Ok(())
}

/// What the Windows commands use besides `EngineTools`.
#[derive(Clone, Copy)]
pub struct WindowsTools<'a> {
    pub engine: EngineTools<'a>,
    pub run: Runner<'a>,
    /// The folder of the ASB package.
    pub root: &'a str,
}

/// Starts the tray now, which starts the engine, unless an engine already answers.
pub async fn start_windows_engine(tools: &WindowsTools<'_>) -> io::Result<ServiceRuntime> {
    let engine = &tools.engine;
    if let Some(running) = (engine.find)().await {
        return Ok(running);
    }
    let program = tray_program(tools.root);
    (engine.start_program)(Detached { program: &program, args: &[], env: engine.env, log: None })
        .map_err(|_| io::Error::other("ASB cannot start its tray."))?;
    let log = engine_log_path(engine.env, Platform::Windows, engine.home);
    let started = engine.wait_for_engine().await;
    started.ok_or_else(|| io::Error::other(format!("ASB cannot start its engine. See {log}.")))
}

/// A failure only logs: the Run value, the engine start, and the engine stop do not depend on the link.
fn start_menu_link(tools: &WindowsTools<'_>, is_removed: bool) {
    let mut env = tools.engine.env.clone();
    let icon = win32::join(&[tools.root, "assets", "icons", "asb.ico"]);
    for (name, value) in [
        ("ASB_LINK_MODE", if is_removed { "remove" } else { "write" }),
        ("ASB_LINK_TARGET", &tray_program(tools.root)),
        ("ASB_LINK_ARGS", "-Open"),
        ("ASB_LINK_ROOT", tools.root),
        ("ASB_LINK_ICON", &icon),
        ("ASB_LINK_APP_ID", ASB_APP_ID),
    ] {
        env.insert(name.into(), value.into());
    }
    let options = RunOptions {
        env: Some(&env),
        windows_hide: true,
        timeout: Some(Duration::from_secs(30)),
        ..RunOptions::default()
    };
    let log = tools.engine.log;
    match (tools.run)(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", START_MENU_LINK_SCRIPT],
        &options,
    ) {
        Ok(output) => match js::trim(&output.stdout) {
            "" if is_removed => {}
            "" => log("ASB is in the Start menu."),
            kept => log(&format!("ASB kept {kept}: it was not made by ASB.")),
        },
        Err(RunError { message, stderr, .. }) => {
            let line = js::trim(&stderr).split('\n').next().unwrap_or("");
            let line = line.strip_suffix('\r').unwrap_or(line);
            let action = if is_removed { "remove" } else { "write" };
            let reason = if line.is_empty() { &*message } else { line };
            log(&format!("ASB cannot {action} its Start menu link: {reason}"));
        }
    }
}

/// `asb engine` on Windows: `run` is `run_engine` with the options of the caller.
pub async fn main(args: &[&str], tools: &WindowsTools<'_>, run: BoxFuture<'_, io::Result<()>>) -> io::Result<i32> {
    let EngineTools { env, home, find, log, log_error, .. } = tools.engine;
    let &[command @ ("run" | "start" | "stop" | "status" | "install" | "uninstall")] = args else {
        log_error(USAGE);
        return Ok(2);
    };
    let reg = |args: &[&str]| {
        (tools.run)("reg", args, &RunOptions { windows_hide: true, ..RunOptions::default() })
            .map_err(|error| io::Error::other(error.message))
    };
    let running = |runtime: &ServiceRuntime| format!("ASB engine: running. PID {}, port {}", runtime.pid, runtime.port);
    match command {
        "run" => {
            // The messages of a tray engine go to the engine log, as a detached Linux engine does.
            if writes_engine_log(env, io::stdout().is_terminal()) {
                log_to_file(&engine_log_path(env, Platform::Windows, home))?;
            }
            run.await?;
            Ok(0)
        }
        "install" | "start" => {
            if command == "install" {
                reg(&["add", RUN_KEY, "/v", "ASB", "/t", "REG_SZ", "/d", &tray_command(tools.root), "/f"])?;
                log("ASB starts when you sign in to Windows.");
                start_menu_link(tools, false);
            }
            let runtime = start_windows_engine(tools).await?;
            log(&format!("{}.", running(&runtime)));
            Ok(0)
        }
        "uninstall" => {
            start_menu_link(tools, true);
            if reg(&["query", RUN_KEY, "/v", "ASB"]).is_ok() {
                reg(&["delete", RUN_KEY, "/v", "ASB", "/f"])?;
            }
            log("ASB no longer starts when you sign in to Windows.");
            stop_running(find().await, log, false).await
        }
        "stop" => stop_running(find().await, log, false).await,
        _ => match find().await {
            None => {
                log("ASB engine: not running.");
                Ok(1)
            }
            Some(runtime) => {
                log(&format!("{}, tray.", running(&runtime)));
                Ok(0)
            }
        },
    }
}
