//! `test/asb-runtime.test.mjs`: the tests of the opener. In later parts: the opens of rows ("ASB keeps all validated ...", "ASB rejects
//! changed IDs ...", and the source launcher of "the Wayland token ...", 2D), the Claude opener of "the Wayland token ..." (1A), and "ASB
//! read APIs reject cross-site requests ..." (2E).

use std::borrow::Cow;

use asb_core::opener::{opener_env, scoped_command};
use asb_core::platform::Platform::{Linux, MacOs, Windows};

use crate::support::env;

#[test]
fn openers_under_systemd_run_in_their_own_user_scope() {
    let link = "claude://code/x";
    let call = |command: &str, invocation: &[(&str, &str)], platform| {
        let call = scoped_command(command, &[link], &env(invocation), platform);
        [vec![call.command], call.args].concat()
    };
    let unit = [("INVOCATION_ID", "abc")];
    let wrapped = ["systemd-run", "--user", "--scope", "--collect", "--quiet", "--", "xdg-open", link];
    assert_eq!(call("xdg-open", &unit, Linux), wrapped);
    assert_eq!(call("xdg-open", &[], Linux), ["xdg-open", link]);
    assert_eq!(call("open", &unit, MacOs), ["open", link]);
}

#[test]
fn opener_env_copies_the_environment_only_on_linux_with_a_token() {
    let values = [("PATH", "/bin"), ("INVOCATION_ID", "unit")];
    let engine = env(&values);
    for (token, platform) in [("", Linux), ("tok", MacOs), ("tok", Windows)] {
        assert!(matches!(opener_env(token, &engine, platform), Cow::Borrowed(same) if std::ptr::eq(same, &engine)));
    }
    let wanted = [&values[..], &[("XDG_ACTIVATION_TOKEN", "tok"), ("DESKTOP_STARTUP_ID", "tok")]].concat();
    assert_eq!(*opener_env("tok", &engine, Linux), env(&wanted));
    assert_eq!(engine, env(&values));
}

/// Fake openers: shell scripts in a temporary folder. The environment has no `INVOCATION_ID`, so no real scope starts.
#[cfg(target_os = "linux")]
mod with_a_fake_opener {
    use std::fs;
    use std::time::Duration;

    use asb_core::opener::{OpenerOptions, open_thread_in_codex, run_opener};
    use asb_core::process::{RunOptions, pid_alive, run_command};
    use tempfile::TempDir;

    use super::*;
    use crate::support::at;

    /// The script runs with its folder as `$1`.
    fn opener(body: &str) -> TempDir {
        let folder = TempDir::new().unwrap();
        fs::write(at(&folder, "opener"), body).unwrap();
        folder
    }

    fn run(folder: &TempDir, options: &OpenerOptions, extra: &[(&str, &str)]) -> Result<(), String> {
        let env = env(&[&[("PATH", "/usr/bin:/bin")], extra].concat());
        let args = [&at(folder, "opener"), folder.path().to_str().unwrap()].map(|arg| arg.to_owned());
        run_opener("/bin/sh", &[&args[0], &args[1]], options, &env).map_err(|error| error.to_string())
    }

    fn long_limit() -> OpenerOptions<'static> {
        OpenerOptions { timeout: Some(Duration::from_secs(20)), activation_token: "" }
    }

    #[test]
    fn the_wayland_token_reaches_the_opener_as_both_variables_in_a_copy_of_the_engine_environment() {
        let folder = opener("printf '%s|%s' \"$XDG_ACTIVATION_TOKEN\" \"$DESKTOP_STARTUP_ID\" > \"$1/env.txt\"");
        let link = "codex://threads/11111111-2222-3333-4444-555555555555";
        let open = |token| {
            let old = [("XDG_ACTIVATION_TOKEN", "engine"), ("DESKTOP_STARTUP_ID", "engine-id")];
            let run = |_: &str, _: &[&str], options: &OpenerOptions| {
                run(&folder, options, &old).unwrap();
                Ok(())
            };
            let opened = open_thread_in_codex(link, Linux, &run, token);
            assert_eq!(opened, Ok("codex-deeplink"));
            fs::read_to_string(at(&folder, "env.txt")).unwrap()
        };
        assert_eq!(open("asb_token-1:2"), "asb_token-1:2|asb_token-1:2");
        // No token: the environment of the engine.
        assert_eq!(open(""), "engine|engine-id");
    }

    #[test]
    fn an_opener_that_starts_a_long_running_app_finishes_when_the_opener_exits() {
        // The app inherits the opener's stdio, as xdg-open passes it to Claude Desktop or ChatGPT.
        let folder = opener("sleep 30 &\necho \"$!\" > \"$1/app.pid\"\necho output\nexit 0");
        run(&folder, &long_limit(), &[]).unwrap();
        // Only the app that this fake opener started.
        let pid = fs::read_to_string(at(&folder, "app.pid")).unwrap();
        assert!(pid_alive(pid.trim().parse().unwrap()), "The open waited for the app.");
        run_command("/bin/sh", &["-c", &format!("kill {pid}")], &RunOptions::default()).unwrap();
    }

    /// No baseline test: an opener that keeps a blocked SIGTERM of the engine would run after its time limit, and so would the app that it starts.
    #[test]
    fn an_opener_does_not_get_the_blocked_and_ignored_signals_of_asb() {
        let name = "asb_runtime::with_a_fake_opener::an_opener_does_not_get_the_blocked_and_ignored_signals_of_asb";
        if crate::support::in_own_process(name, &[]).is_none() {
            return;
        }
        crate::support::ignore_signal(1);
        crate::support::block_signal(15);
        let folder = tempfile::tempdir().unwrap();
        let status = at(&folder, "status");
        let own = env(&[("PATH", "/usr/bin:/bin")]);
        // Not a shell script, because dash unblocks the signals of its programs.
        run_opener("cp", &["/proc/self/status", &status], &long_limit(), &own).unwrap();
        let status = fs::read_to_string(status).unwrap();
        let signals: Vec<_> =
            status.lines().filter(|line| line.starts_with("SigBlk") || line.starts_with("SigIgn")).collect();
        assert_eq!(signals, ["SigBlk:\t0000000000000000", "SigIgn:\t0000000000000000"]);
        let short = OpenerOptions { timeout: Some(Duration::from_millis(50)), activation_token: "" };
        assert_eq!(run_opener("sleep", &["10"], &short, &own).unwrap_err().to_string(), "sleep failed (SIGTERM).");
    }

    #[test]
    fn a_failed_opener_rejects_with_its_exit_code() {
        assert_eq!(run(&opener("exit 4"), &long_limit(), &[]).unwrap_err(), "/bin/sh failed (exit code 4).");
        // Two more ends than the baseline test has: a time limit, and a program that is not there.
        let short = OpenerOptions { timeout: Some(Duration::from_millis(50)), activation_token: "" };
        assert_eq!(run(&opener("exec sleep 30"), &short, &[]).unwrap_err(), "/bin/sh failed (SIGTERM).");
        let missing = run_opener("/made-up/opener", &[], &long_limit(), &env(&[])).unwrap_err();
        assert_eq!(missing.to_string(), "spawn /made-up/opener ENOENT");
    }
}
