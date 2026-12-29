//! The one `asb` command (port of `scripts/asb.mjs`).

use std::io;
use std::process::ExitCode;
use std::rc::Rc;

use asb::bridge_install::{self, BridgeOptions};
use asb::doctor::{self, BridgeState, DoctorOptions};
use asb::engine::{self, EngineRun, EngineTools};
use asb::engine_windows::{self, WindowsTools};
use asb::features::{self, FeatureContext, Panel};
use asb::group::LONGEST_TEXT;
use asb::package::{self, PackageOptions};
use asb::service::{self, BoxFuture, ServiceOptions};
use asb::setup::{self, SetupOptions};
use asb::usage::{self, UsageOptions};
use asb::{agent, desktop, follow, group, hook, panel, updater};
use asb_core::linux_system::{BoardProbe, board_check, package_program};
use asb_core::machine_update::UPDATER_COMMAND;
use asb_core::memory_trim::forget_process_malloc_env;
use asb_core::platform::{Env, Platform, Runtime, current_env, env_text, home_dir};
use asb_core::process::run_command;
use asb_core::program;
use asb_core::runtime_text::SystemCall as _;
use asb_engine::connector::cli::{self as connector, MainIo};
use asb_engine::group::version::system_name;
use asb_engine::instance::find_running_service;
use tokio::task::{LocalSet, spawn_blocking};

const WINDOWS_USAGE: &str =
    "Usage: asb [engine|agent|bridge|group|network|phone|usage|connector|features|setup|doctor] ...";
const LINUX_USAGE: &str = "Usage: asb [engine|agent|bridge|group|network|phone|usage|connector|features|setup|service|doctor] ... With no command, asb opens the board.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    bridge_install::run_bridge_process(&args);
    program::start(Runtime::Node);
    if let ["engine" | "service", "run"] = words[..] {
        // Before another thread starts: no program of the engine gets the ASB glibc settings of its start.
        forget_process_malloc_env();
    }
    let code = dispatch(&args, &words, Platform::CURRENT);
    program::finish();
    ExitCode::from(code as u8)
}

/// Each command keeps the error text of its own script file of 1.26.0.
fn dispatch(args: &[String], words: &[&str], platform: Platform) -> i32 {
    let env = current_env();
    let (command, rest) = words.split_first().map_or(("", words), |(command, rest)| (*command, rest));
    match command {
        "engine" => caught("ASB engine: ", || run_engine_command(rest, &env, platform)),
        "agent" => agent::main(&args[1..]),
        bridge_install::MIGRATE_COMMAND => {
            caught("ASB Bridge migration failed: ", || bridge_install::migrate(rest, &BridgeOptions::new(&env)))
        }
        "bridge" => caught("ASB Bridge failed: ", || {
            // 1.26.0 asks for it before each command, when `src/codex-data.mjs` loads.
            home_dir()?;
            bridge_install::main(&args[1..], &BridgeOptions::new(&env))
        }),
        "group" | "network" | "phone" => {
            let home = home_or_end();
            caught("", || group::main(words, &env, &home, platform))
        }
        "features" | features::SHIM_COMMAND => {
            let home = home_or_end();
            if command == features::SHIM_COMMAND && env_text(&env, "npm_lifecycle_event") == "postinstall" {
                return features::run_postinstall(&env, &features::update_default_features, &program::log_error);
            }
            caught("", || run_features(rest, (&env, &home, platform)))
        }
        "setup" => {
            let home = home_or_end();
            caught("", || run_setup(rest, (&env, &home, platform)))
        }
        "connector" => run_connector(&args[1..], &env, platform),
        "usage" => caught("ASB usage: ", || run_usage(rest, &env, platform)),
        "linux-distros" => caught("", || asb::distros::main(rest, &program::log, &program::log_error)),
        "doctor" => caught("ASB doctor: ", || {
            let (home, root) = (home_dir()?, package_root()?);
            with_bridge_state(&env, |bridge| doctor::main(rest, (&env, &home, platform), &root, bridge))
        }),
        // The board starts this after its engine went away.
        "--follow" => caught("", || {
            let (home, root) = (home_dir()?, package_root()?);
            block_on("", async { Ok(follow::main(&env, &home, platform, &root).await) })
        }),
        "service" if !platform.is_windows() => caught("ASB service: ", || {
            let home = home_dir()?;
            block_on("ASB service: ", service::main(rest, &ServiceOptions::new(&env, &home, platform)))
        }),
        "--package" if !platform.is_windows() => caught("ASB package failed: ", || run_package(rest, &env)),
        // The word of the shim `scripts/asb-package.mjs`, which has its own refusal on Windows.
        "asb-package" => caught("ASB package failed: ", || run_package(rest, &env)),
        UPDATER_COMMAND => {
            let home = home_or_end();
            caught("Error: ", || updater::main(rest, (&env, &home, platform), &system_name()))
        }
        // Only no command opens the board, on Linux and on Windows. An unknown command must not start an engine.
        _ if !words.is_empty() => {
            program::log_error(if platform.is_windows() { WINDOWS_USAGE } else { LINUX_USAGE });
            2
        }
        _ if platform != Platform::Linux && !platform.is_windows() => {
            program::log_error("The ASB desktop launcher requires Linux or Windows.");
            1
        }
        _ => caught("ASB cannot start: ", || {
            let (home, root, program) = (home_dir()?, package_root()?, own_program()?);
            block_on("ASB cannot start: ", desktop::main(&env, &home, platform, &root, &program))
        }),
    }
}

fn caught(prefix: &str, run: impl FnOnce() -> io::Result<i32>) -> i32 {
    run().unwrap_or_else(|error| failed(prefix, &error))
}

fn failed(prefix: &str, error: &io::Error) -> i32 {
    program::log_error(&format!("{prefix}{error}"));
    1
}

/// The scripts of these commands read the home folder before their first line, so its error has no prefix.
fn home_or_end() -> String {
    home_dir().unwrap_or_else(|error| {
        program::uncaught(program::Origin::Exception, "SystemError [ERR_SYSTEM_ERROR]", &error.to_string())
    })
}

/// On this thread, which lives as long as the program: Linux ends the tray with the thread that started it.
/// The program takes its signals also while a slow reader of stdout or stderr keeps it.
fn block_on(prefix: &str, command: impl Future<Output = io::Result<i32>>) -> io::Result<i32> {
    let run = async {
        let code = command.await.unwrap_or_else(|error| failed(prefix, &error));
        spawn_blocking(program::finish).await?;
        Ok(code)
    };
    asb_engine::runtime()?.block_on(LocalSet::new().run_until(run))
}

fn own_program() -> io::Result<String> {
    Ok(program::own_program()?.to_string_lossy().into_owned())
}

fn package_root() -> io::Result<String> {
    Ok(program::package_root()?.to_string_lossy().into_owned())
}

fn run_engine_command(words: &[&str], env: &Env, platform: Platform) -> io::Result<i32> {
    let home = home_dir()?;
    if platform != Platform::Linux && !platform.is_windows() {
        return Err(io::Error::other("The ASB engine requires Linux or Windows."));
    }
    let (root, program) = (package_root()?, own_program()?);
    block_on("ASB engine: ", engine_command(words, (env, &home, platform), (&root, &program)))
}

async fn engine_command(
    words: &[&str],
    (env, home, platform): (&Env, &str, Platform),
    (root, program): (&str, &str),
) -> io::Result<i32> {
    let find = || -> BoxFuture<'_, _> { Box::pin(find_running_service(env, platform, home)) };
    let tools = EngineTools::new(env, home, program, &find);
    let run = Box::pin(engine::run_engine(EngineRun::new(env, home, platform, root)));
    if !platform.is_windows() {
        return engine::main(words, &tools, run).await;
    }
    let engine = EngineTools { start_limit: engine_windows::START_LIMIT, ..tools };
    engine_windows::main(words, &WindowsTools { engine, run: &run_command, root }, run).await
}

/// What `asb doctor` shows of ASB Bridge.
fn with_bridge_state<T>(env: &Env, work: impl FnOnce(BridgeState<'_>) -> T) -> T {
    let options = BridgeOptions::new(env);
    // An error keeps the row, as in 1.26.0, which always has it.
    let starts_bun = || bridge_install::installed_copy_starts_bun(&options).unwrap_or(true);
    work(BridgeState { starts_bun: &starts_bun, pi: &|| bridge_install::pi_doctor(&options) })
}

const PANEL: Panel<'static> = Panel {
    uuid: panel::PANEL_UUID,
    gnome_shell_major: &|run| panel::gnome_shell_major(run, &panel::exec_file_options()),
    enabled_extensions: &|run| panel::enabled_extensions(run).ok().flatten(),
    enable: &|run| panel::enable_panel(run),
    disable: &|run| panel::disable_panel(run),
};

fn run_features(words: &[&str], system: (&Env, &str, Platform)) -> io::Result<i32> {
    let (root, program) = (package_root()?, own_program()?);
    features::with_system(system, (&root, &program), PANEL, |context| {
        block_on("", async { Ok(features::main(words, &context).await) })
    })
}

fn run_setup(words: &[&str], system: (&Env, &str, Platform)) -> io::Result<i32> {
    let (env, home, platform) = system;
    let (root, program) = (package_root()?, own_program()?);
    let doctor = || {
        with_bridge_state(env, |bridge| {
            doctor::with_system(system, &root, bridge, |options| {
                doctor::collect(&DoctorOptions { phone: None, ..options })
            })
        })
    };
    let install_service = || -> BoxFuture<'_, _> {
        Box::pin(async move { service::main(&["install"], &ServiceOptions::new(env, home, platform)).await })
    };
    let install_engine = || -> BoxFuture<'_, _> { Box::pin(engine_command(&["install"], system, (&root, &program))) };
    features::with_system(system, (&root, &program), PANEL, |context| {
        let options = SetupOptions {
            features: FeatureContext {
                print: &|line| program::write_stdout(&format!("{line}\n")),
                print_error: &|line| program::write_stderr(&format!("{line}\n")),
                ..context
            },
            write: &program::write_stdout,
            doctor: &doctor,
            install_service: &install_service,
            install_engine: &install_engine,
            start_limit: setup::START_LIMIT,
        };
        block_on("", async { Ok(setup::main(words, &options, &mut group::WaitingStdin).await) })
    })
}

fn run_package(words: &[&str], env: &Env) -> io::Result<i32> {
    let (root, home) = (package_root()?, home_dir().map_err(|error| error.to_string()));
    let system = system_name();
    let tray = package_program(&root, "asb-tray", Platform::CURRENT);
    let board = || board_check(BoardProbe { env, run: &run_command, program: &tray, folders: &[] }).reason;
    let home = home.as_deref().map_err(String::as_str);
    Ok(package::main(
        words,
        &PackageOptions::new(&root, env, home, &system, &board, &features::update_default_features),
    ))
}

fn run_connector(args: &[String], env: &Env, platform: Platform) -> i32 {
    let home = home_or_end();
    let read_stdin = || {
        let bytes = hook::read_all_input(LONGEST_TEXT).with_call("read")?;
        bytes.ok_or_else(|| io::Error::other("Invalid string length"))
    };
    let mut print = |line: String| program::write_stdout(&format!("{line}\n"));
    let mut io = MainIo {
        env,
        platform,
        home: &home,
        print: &mut print,
        print_error: Rc::new(|line| program::write_stderr(&format!("{line}\n"))),
        exec: None,
        os_release: None,
        user: None,
        stdin: &read_stdin,
        local_check_ms: connector::LOCAL_CHECK_MS,
        stop: None,
    };
    // It has its own `LocalSet`. The end of the runtime closes what `run` left open.
    caught("", || Ok(asb_engine::runtime()?.block_on(connector::main(args, &mut io))))
}

fn run_usage(words: &[&str], env: &Env, platform: Platform) -> io::Result<i32> {
    let home = home_dir().map_err(|error| error.to_string());
    let mut options = UsageOptions::new(env, "", platform);
    options.home = home.as_deref().map_err(String::as_str);
    block_on("", async { Ok(usage::main(words, &options).await) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The program of the next test: `asb` on another system.
    #[cfg(unix)]
    #[test]
    fn program_on_another_system() {
        let env = current_env();
        let Some(words) = env.get("ASB_TEST_WORDS") else { return };
        program::start(Runtime::Node);
        let args: Vec<String> = words.split_whitespace().map(str::to_owned).collect();
        let words: Vec<&str> = args.iter().map(String::as_str).collect();
        let platform = if env.contains_key("ASB_TEST_WINDOWS") { Platform::Windows } else { Platform::MacOs };
        let code = dispatch(&args, &words, platform);
        program::exit(code);
    }

    /// `asb-windows.test.mjs:272`, `asb-desktop.test.mjs:184` and `:229`: Windows starts the engine through its tray, also for the board. The
    /// tray of this package is not there, so nothing starts.
    #[cfg(unix)]
    #[test]
    fn on_windows_no_command_opens_the_board_and_usage_reaches_its_command() {
        let end = |words: &str, system: Option<(&str, &str)>| {
            // The folder of the program: a Windows path is a name in it.
            let home = tempfile::tempdir().unwrap();
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", "tests::program_on_another_system", "--nocapture", "--test-threads=1"]);
            command.env_clear().env("HOME", home.path()).env("PATH", home.path()).current_dir(home.path());
            let output = command.env("ASB_TEST_WORDS", words).envs(system).output().unwrap();
            (output.status.code(), String::from_utf8(output.stderr).unwrap())
        };
        let windows = Some(("ASB_TEST_WINDOWS", "1"));
        assert_eq!(end("", windows), (Some(1), "ASB cannot start its tray.\n".to_owned()));
        let (code, usage) = end("usage --bogus", windows);
        assert!(code == Some(2) && usage.starts_with("Usage: asb usage"), "{code:?} {usage}");
        let none = "The ASB desktop launcher requires Linux or Windows.\n";
        assert_eq!(end("", None), (Some(1), none.to_owned()));
    }

    /// The rest of `asb-windows.test.mjs:272`, `:363`, and `asb-desktop.test.mjs:229` is above and in `tests/process`.
    #[test]
    fn windows_has_no_service_and_no_package_command_and_another_system_has_no_board() {
        let run = |words: &[&str], platform| {
            let args: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
            dispatch(&args, words, platform)
        };
        for words in [&["service"][..], &["service", "install"], &["--package"], &["bogus"], &["--help"]] {
            assert_eq!(run(words, Platform::Windows), 2, "{words:?}");
        }
        // `scripts/asb-package.mjs` works there, up to the refusal of the installer (`package::main`).
        assert_eq!(run(&["asb-package", "bogus"], Platform::Windows), 1);
        assert_eq!(run(&[], Platform::MacOs), 1);
        for usage in [WINDOWS_USAGE, LINUX_USAGE] {
            assert!(usage.contains("|phone|usage|"));
        }
        assert!(WINDOWS_USAGE.contains("|setup|doctor]"));
        assert!(!WINDOWS_USAGE.contains("service"));
    }
}
