//! `readdir` of Node.js, in place of `std::fs::read_dir`, which gives the names in the order of the disk. On Linux and macOS Node.js
//! sorts the names by byte, also in `/proc`; on Windows it keeps the order of the system. None of these functions gives `.` or `..`.

use std::ffi::OsString;
use std::fs::{self, FileType};
use std::io;
use std::path::Path;

use crate::path;
use crate::runtime_text::{SystemCall as _, uninterrupted};

/// An entry with the type of the entry itself: a symbolic link is not followed.
#[derive(Clone, Debug)]
pub struct FolderEntry {
    pub name: String,
    pub file_type: FileType,
}

/// `stat(path).isDirectory()`, false for an error.
pub fn is_folder(path: &str) -> bool {
    uninterrupted(|| fs::metadata(path)).is_ok_and(|info| info.is_dir())
}

/// `stat(path).isFile()`, false for an error.
pub fn is_file(path: &str) -> bool {
    uninterrupted(|| fs::metadata(path)).is_ok_and(|info| info.is_file())
}

/// `readdir(folder, { withFileTypes: true })`
pub fn read_dir_entries(folder: impl AsRef<Path>) -> io::Result<Vec<FolderEntry>> {
    let folder = folder.as_ref();
    let entries = sorted(folder)?.into_iter();
    entries
        .map(|entry| Ok(FolderEntry { name: text(entry.file_name()), file_type: entry.file_type()? }))
        .collect::<io::Result<_>>()
        .with_path("scandir", folder)
}

/// `readdir(folder)`. A name that is not UTF-8 has replacement characters, as in Node.js.
pub fn read_dir_sorted(folder: impl AsRef<Path>) -> io::Result<Vec<String>> {
    Ok(sorted(folder.as_ref())?.into_iter().map(|entry| text(entry.file_name())).collect())
}

/// `fs.promises.readdir(folder, { recursive: true })`: paths from `folder`, in the order of Node.js. All entries of a folder come
/// together, and the last folder that was found is next. It follows a link to a folder.
pub fn read_dir_recursive(folder: &str) -> io::Result<Vec<String>> {
    let mut result = Vec::new();
    let mut waiting = vec![(String::new(), read_dir_sorted(folder)?)];
    while let Some((parent, names)) = waiting.pop() {
        for name in names {
            let name = path::join(&[&parent, &name]);
            let full_path = path::join(&[folder, &name]);
            if uninterrupted(|| fs::metadata(&full_path)).is_ok_and(|info| info.is_dir()) {
                waiting.push((name.clone(), read_dir_sorted(&full_path)?));
            }
            result.push(name);
        }
    }
    Ok(result)
}

#[allow(clippy::disallowed_methods)]
fn sorted(folder: &Path) -> io::Result<Vec<fs::DirEntry>> {
    let entries = uninterrupted(|| fs::read_dir(folder)).and_then(Iterator::collect::<io::Result<Vec<_>>>);
    let mut entries = entries.with_path("scandir", folder)?;
    if cfg!(unix) {
        // On Unix the order of an `OsString` is the order of its bytes.
        entries.sort_by_cached_key(fs::DirEntry::file_name);
    }
    Ok(entries)
}

fn text(name: OsString) -> String {
    name.into_string().unwrap_or_else(|name| name.to_string_lossy().into_owned())
}
