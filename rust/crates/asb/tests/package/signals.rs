//! SIGINT and SIGTERM at each step of an install. `program.rs` sends real signals.

use std::cell::Cell;

use super::*;

/// An install that gets the signal at its check number `step`.
fn install_until(home: &Home, step: usize, signal: i32) -> io::Result<Installed> {
    let steps = Cell::new(0);
    let stop = || {
        steps.set(steps.get() + 1);
        (steps.get() >= step).then_some(signal)
    };
    home.with(|options| package::install(&PackageOptions { stop_signal: Some(&stop), ..options }))
}

fn change_source(home: &mut Home) {
    write(home.path("source/README.md"), "New.\n");
    write(home.path("source/gnome-shell/model.js"), "New.\n");
    write(home.path(&format!("source/assets/icons/{APP_ID}.svg")), "<svg/>\n");
    home.env["ASB_NODE"] = home.path("programs/openssl");
}

/// "SIGINT cleans this install lock and staging ..." and the same for SIGTERM, at each step.
#[test]
fn a_signal_at_each_step_cleans_the_lock_and_the_staging_and_preserves_a_previous_install() {
    for (had_install, signal, name) in [(false, 2, "SIGINT"), (true, 15, "SIGTERM")] {
        let mut home = Home { gnome_shell: "GNOME Shell 48.7\n", ..Home::with_board() };
        if had_install {
            home.install();
        }
        change_source(&mut home);
        write(home.data("asb/releases/.install-other/owner"), "Other staging.\n");
        let state = |home: &Home| (tree(home.path("data")), tree(home.path("home")));
        let before = state(&home);
        let mut step = 1;
        let installed = loop {
            assert!(step < 1000);
            match install_until(&home, step, signal) {
                Ok(installed) => break installed,
                Err(error) => assert_eq!(error.to_string(), format!("ASB install cancelled by {name}."), "{step}"),
            }
            assert_eq!(state(&home), before, "{step}");
            // An empty folder would be in no tree.
            assert!(!is_there(home.data("asb/.install-lock")), "{step}");
            let releases = names(home.data("asb/releases"));
            assert_eq!(releases, [".install-other", VERSION][..if had_install { 2 } else { 1 }], "{step}");
            step += 1;
        };
        // Three checks for each file, and the ones around the renames, the launcher, the extension, the icon, and the record.
        assert!(step > 3 * RUNTIME_FILES.len(), "{step}");
        assert_eq!(installed.retained_backup, None);
        assert_ne!(state(&home), before);
    }
}

#[test]
fn a_cancelled_install_command_ends_with_the_code_of_its_signal() {
    for (signal, name, code) in [(2, "SIGINT", 130), (15, "SIGTERM", 143)] {
        let home = Home::new();
        let stop = || Some(signal);
        assert_eq!(
            home.with(|options| package::main(&["install"], &PackageOptions { stop_signal: Some(&stop), ..options })),
            code
        );
        let error = format!("ASB install failed: ASB install cancelled by {name}.");
        assert_eq!(home.warnings.take().last(), Some(&error));
        assert!(home.lines.take().is_empty() && home.feature_env.take().is_none());
    }
}

/// The signal counts more than the error of the step, but not more than an error of the way back.
#[test]
fn a_signal_during_a_failed_step_is_the_error_of_the_install() {
    let home = Home::new();
    fs::remove_file(home.path("source/uninstall.sh")).unwrap();
    let steps = Cell::new(0);
    let count = || {
        steps.set(steps.get() + 1);
        None
    };
    let error = home.with(|options| package::install(&PackageOptions { stop_signal: Some(&count), ..options }));
    assert_eq!(error.unwrap_err().to_string(), "Missing runtime file: uninstall.sh");
    // Only the check after the way back sees this signal.
    let error = install_until(&home, steps.get(), 15).unwrap_err();
    assert_eq!(error.to_string(), "ASB install cancelled by SIGTERM.");
    assert_eq!(tree(home.path("data")), BTreeMap::new());
}

#[test]
fn a_file_that_another_program_changed_during_the_install_stays() {
    let home = Home::new();
    let stop = || {
        if is_there(home.launcher()) {
            write(home.launcher(), "Other program.\n");
            return Some(2);
        }
        None
    };
    home.with(|options| package::install(&PackageOptions { stop_signal: Some(&stop), ..options }).unwrap_err());
    assert_eq!(fs::read_to_string(home.launcher()).unwrap(), "Other program.\n");
    assert_eq!(tree(home.path("data")), BTreeMap::new());
}
