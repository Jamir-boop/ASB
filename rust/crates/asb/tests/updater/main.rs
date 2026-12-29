//! `asb asb-update`: the tests of 1.26.0 for the updater (`test/machine-update.test.mjs`, from line 422), its stories against 1.26.0, and the scripts that start
//! the programs of a package. The tests of the engine half are in `asb-engine/tests/baseline/part_relay/update.rs`.

#![cfg(target_os = "linux")]

mod oracle;
mod programs;
mod steps;
mod world;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// The root of the repository.
const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const OLD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEW: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn write(file: impl AsRef<Path>, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(file.as_ref().parent().unwrap()).unwrap();
    fs::write(file, bytes).unwrap();
}

fn write_program(file: impl AsRef<Path>, text: impl AsRef<[u8]>) {
    write(&file, text);
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}

fn text(path: impl AsRef<Path>) -> String {
    path.as_ref().to_str().unwrap().to_owned()
}
