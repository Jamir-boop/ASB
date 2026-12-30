//! The launcher `~/.local/bin/asb` and the lock (`test/asb-package-launcher.test.mjs`).

use super::*;

#[test]
fn the_installed_command_starts_the_shipped_launcher_with_its_arguments_and_the_path_of_the_caller() {
    let home = Home::new();
    let shipped = "#!/bin/sh\nprintf '%s\\n' \"$ASB_INSTALLED_LAUNCHER\" \"$PATH\" \"$@\"\n";
    write(home.path("source/scripts/asb"), shipped);
    let result = home.install();
    assert_eq!(mode(format!("{}/scripts/asb", result.directory)), 0o755);
    let mut command = Command::new(&result.launcher);
    command.args(["--package", "it's one"]).env_clear().env("PATH", "/first:/usr/bin").current_dir("/");
    let output = command.output().unwrap();
    let wanted = format!("{}\n/first:/usr/bin\n--package\nit's one\n", result.launcher);
    assert_eq!(String::from_utf8(output.stdout).unwrap(), wanted);
}

#[test]
fn an_existing_install_lock_names_the_recovery_folder_and_keeps_another_install_staging() {
    let home = Home::new();
    let lock = home.data("asb/.install-lock");
    write(format!("{lock}/owner"), "Other install.\n");
    write(home.data("asb/releases/.install-other/owner"), "Other staging.\n");
    let before = tree(home.path("data"));
    let error = format!("ASB install is locked. If no install is active, remove this folder and retry: {lock}");
    assert_eq!(home.install_error(), error);
    assert_eq!(tree(home.path("data")), before);
    assert!(!is_there(home.launcher()));
}
