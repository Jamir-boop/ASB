//! `<file>.<pid>.tmp`: remove that name first, then create it with `wx`. A file left behind goes, and a link at this name is
//! deleted, not followed. This is not `write_atomic`, whose name is random.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::runtime_text::{self, SystemCall as _};
use crate::safe_file::{TemporaryFile, set_mode};

fn pid_temporary(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    PathBuf::from(name)
}

/// `rm` of the temporary name, then `writeFile` with flag `wx`, then `rename`. `chmod_after` is the `chmod(file, 0o600)` after the
/// rename (the config, the usage, and the events file). The inbox does not chmod again: the mode is the one of the new file.
///
/// An error of the final remove takes the place of the first error, as the `finally` of the baseline does.
pub fn write_exclusive(file: &Path, bytes: &[u8], chmod_after: bool) -> io::Result<()> {
    let temporary = pid_temporary(file);
    let written = runtime_text::remove_file(&temporary).and_then(|()| {
        let new = TemporaryFile::create(&temporary, 0o600, |handle| handle.write_all(bytes))?;
        new.rename_to(file)?;
        if chmod_after {
            set_mode(file, 0o600)?;
        }
        Ok(())
    });
    runtime_text::remove_file(&temporary).and(written)
}

/// `mkdir(folder, { recursive: true, mode: 0o700 })` and then `chmod(folder, 0o700)`.
pub(crate) fn make_private(folder: &Path) -> io::Result<()> {
    crate::safe_file::create_private_dir(folder)?;
    set_mode(folder, 0o700)
}

pub(crate) fn metadata(file: &Path) -> io::Result<fs::Metadata> {
    crate::runtime_text::uninterrupted(|| fs::metadata(file)).with_path("stat", file)
}
