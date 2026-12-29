//! OpenCode and Pi: `asb_core::opencode` and `asb_core::pi`.

use std::fs::{self, File, FileTimes};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use asb_core::reader::Loaded;
use asb_core::thread::Thread;

mod model_effort;
mod opencode_data;
#[cfg(unix)]
mod opencode_kitty;
mod oracle;
mod pi_data;

/// Sets both times of a file.
fn set_file_time(file: impl AsRef<Path>, at_ms: f64) {
    let time = UNIX_EPOCH + Duration::from_secs_f64(at_ms / 1000.0);
    let file = File::options().write(true).open(file).unwrap();
    file.set_times(FileTimes::new().set_accessed(time).set_modified(time)).unwrap();
}

/// Writes a file and the folders above it.
fn write_file(file: impl AsRef<Path>, data: impl AsRef<[u8]>) {
    fs::create_dir_all(file.as_ref().parent().unwrap()).unwrap();
    fs::write(file, data).unwrap();
}

/// The thread with this session ID.
fn thread<'a>(loaded: &'a Loaded, external_id: &str) -> &'a Thread {
    loaded.threads.iter().find(|thread| thread.external_id == external_id).unwrap_or_else(|| panic!("{external_id}"))
}
