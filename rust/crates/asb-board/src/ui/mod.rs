//! The widgets of the board that its windows share.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub mod callback;
pub mod columns;
mod ffi;
pub mod helpers;
pub mod host;
pub mod icons;
pub mod labels;
pub mod markdown_view;
pub mod marker;
pub mod pets;
pub mod popover;
pub mod requests;
pub mod snapshot;
pub mod strip;
pub mod subclass;
pub mod thread;
pub mod titles;

#[cfg(unix)]
pub use ffi::on_unix_signal;
#[cfg(windows)]
pub use ffi::start_on_windows;
pub use ffi::{BaseSize, EmissionHook, PopoverChange, base_size, data, on_any_popover, set_base_size, set_data};

static PROGRAM_FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Before the first widget: takes the folder of ASB, which has the `assets` folder. The error says why ASB cannot work with this GTK.
pub fn start(program_folder: &Path) -> Result<(), String> {
    PROGRAM_FOLDER.get_or_init(|| program_folder.into());
    subclass::check_parents()
}

/// A file of the ASB folder, for example `assets/icons/asb.ico`.
pub fn program_file(path: &str) -> PathBuf {
    PROGRAM_FOLDER.get().map_or_else(|| path.into(), |folder| folder.join(path))
}
