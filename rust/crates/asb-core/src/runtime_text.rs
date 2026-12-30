//! File calls and the texts of their errors: what failed, which file, and the error of the system.

use std::borrow::Cow;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

use crate::js;

/// An error of a system call: `open /x/a.json: Permission denied (os error 13)`. Inside an `io::Error` it keeps the number of the system.
#[derive(Debug)]
struct SystemError {
    text: String,
    errno: Option<i32>,
}

impl fmt::Display for SystemError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl std::error::Error for SystemError {}

/// The number of the system, also of an error of `SystemCall`.
pub fn os_number(error: &io::Error) -> Option<i32> {
    let inner = error.get_ref().and_then(|inner| inner.downcast_ref::<SystemError>());
    error.raw_os_error().or_else(|| inner?.errno)
}

/// Puts the call and the file in the text of an error. An error that already has its own text stays as it is.
pub trait SystemCall<T> {
    /// A call on an open file, which has no path in its text: `read`, `write`, `fsync`.
    fn with_call(self, call: &'static str) -> io::Result<T>;
    /// `fs::remove_dir(folder).with_path("rmdir", folder)`
    fn with_path(self, call: &'static str, path: impl AsRef<Path>) -> io::Result<T>;
    /// `fs::rename(from, to).with_paths("rename", from, to)`
    fn with_paths(self, call: &'static str, path: impl AsRef<Path>, second_path: impl AsRef<Path>) -> io::Result<T>;
}

impl<T, E: Into<io::Error>> SystemCall<T> for Result<T, E> {
    fn with_call(self, call: &'static str) -> io::Result<T> {
        self.map_err(|error| describe(error.into(), call.to_owned()))
    }

    fn with_path(self, call: &'static str, path: impl AsRef<Path>) -> io::Result<T> {
        self.map_err(|error| describe(error.into(), format!("{call} {}", path.as_ref().display())))
    }

    fn with_paths(self, call: &'static str, path: impl AsRef<Path>, second_path: impl AsRef<Path>) -> io::Result<T> {
        let (path, second_path) = (path.as_ref(), second_path.as_ref());
        self.map_err(|error| describe(error.into(), format!("{call} {} -> {}", path.display(), second_path.display())))
    }
}

fn describe(error: io::Error, call: String) -> io::Error {
    if error.get_ref().is_some() {
        return error;
    }
    io::Error::new(error.kind(), SystemError { text: format!("{call}: {error}"), errno: error.raw_os_error() })
}

/// The longest text, in UTF-16 units.
pub(crate) const MAX_TEXT_LENGTH: usize = 0x1fff_ffe8;
/// The largest file, and the largest one whose size is not known: a device, or a file of the system.
const MAX_FILE_BYTES: u64 = 2 << 30;
const MAX_UNKNOWN_BYTES: u64 = 512 << 20;

/// Makes a call again after EINTR, which a network or user-space file system can give. libuv does this for each call but a read and a close, and
/// std only for some.
pub fn uninterrupted<T>(mut call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match call() {
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// At most `length` bytes from `start`; fewer when the file ends before. It asks for the whole range at once, as Node.js does: `read_to_end` grows its
/// reads from 8 KiB, and then Linux reads far past the range from the disk.
pub fn read_range(mut file: &File, start: u64, length: u64) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; length as usize];
    let mut count = 0;
    file.seek(SeekFrom::Start(start))?;
    while count < bytes.len() {
        match uninterrupted(|| file.read(&mut bytes[count..]))? {
            0 => break,
            more => count += more,
        }
    }
    bytes.truncate(count);
    Ok(bytes)
}

/// The options of `open(file, 'r')`. On Windows, `File::open` cannot open a folder. Node.js can, and its read then fails with `EISDIR`.
pub(crate) fn read_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS);
    }
    options
}

/// The text of a file, with replacement characters for bytes that are no UTF-8.
pub fn read_text(file: impl AsRef<Path>) -> io::Result<String> {
    read_file(file).map(text_of)
}

/// `read_text` of a new open file.
pub fn read_text_of(file: File) -> io::Result<String> {
    read_bytes(file).with_call("read").map(text_of)
}

pub fn read_file(file: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    read_bytes(read_options().open(&file).with_path("open", &file)?).with_path("read", &file)
}

/// A file with no end (`/dev/zero`) is an error and does not take the memory.
fn read_bytes(file: File) -> io::Result<Vec<u8>> {
    let size = uninterrupted(|| file.metadata())?.len();
    let limit = if size == 0 { MAX_UNKNOWN_BYTES } else { MAX_FILE_BYTES };
    let mut bytes = Vec::new();
    if size <= limit {
        file.take(limit + 1).read_to_end(&mut bytes)?;
    }
    if size.max(bytes.len() as u64) > limit {
        return Err(io::Error::new(ErrorKind::FileTooLarge, "The file is too large."));
    }
    Ok(bytes)
}

fn text_of(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

/// `buffer.toString()`, which makes no text above the limit. It counts UTF-16 units, but bytes when the bytes are no UTF-8.
pub(crate) fn buffer_text(bytes: &[u8]) -> io::Result<Cow<'_, str>> {
    if bytes.len() <= MAX_TEXT_LENGTH {
        return Ok(String::from_utf8_lossy(bytes));
    }
    let text = std::str::from_utf8(bytes).ok().filter(|text| js::utf16_len(text) <= MAX_TEXT_LENGTH);
    text.map(Cow::Borrowed).ok_or_else(too_long)
}

pub(crate) fn too_long() -> io::Error {
    io::Error::other("Invalid string length")
}

/// Deletes a file. A file that is gone is no error, and a folder is one.
pub fn remove_file(file: impl AsRef<Path>) -> io::Result<()> {
    match remove_known_file(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// `remove_file`, but a file that is gone is an error.
pub fn remove_known_file(file: impl AsRef<Path>) -> io::Result<()> {
    uninterrupted(|| fs::remove_file(&file)).with_path("unlink", &file)
}

/// There is no file at this path. This is also a path through a file, a link that ends in itself, and on Windows a name that is not valid and a drive
/// with no disk.
pub fn is_missing_path(error: &io::Error) -> bool {
    use io::ErrorKind;
    #[cfg(unix)]
    let has_number = os_number(error) == Some(rustix::io::Errno::LOOP.raw_os_error());
    #[cfg(not(unix))]
    let has_number =
        error.kind() == ErrorKind::InvalidFilename || matches!(os_number(error), Some(21 | 123 | 161 | 1921));
    has_number || matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// The text of a `node:sqlite` error: `sqlite3_errmsg` with none of the additions of rusqlite.
pub fn sqlite_message(error: &rusqlite::Error) -> String {
    use rusqlite::Error;
    match error {
        // rusqlite adds the path of a database that it cannot open.
        Error::SqliteFailure(_, Some(text)) if text.starts_with("unable to open database file") => {
            "unable to open database file".to_owned()
        }
        Error::SqlInputError { msg, .. } => msg.clone(),
        Error::IntegralValueOutOfRange(_, value) => {
            format!("Value is too large to be represented as a JavaScript number: {value}")
        }
        error => error.to_string(),
    }
}
