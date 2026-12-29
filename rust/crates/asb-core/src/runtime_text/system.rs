use std::borrow::Cow;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

use super::bun;
use crate::js;
use crate::platform::{Runtime, runtime};
use crate::process::error_code;
use crate::text::Utf8Decoder;

/// An error of a system call, with the text of Node.js: `ENOENT: no such file or directory, open '/x'`. Inside an `io::Error` it keeps this
/// text, its `kind`, and its `error_code`. A Bridge process has the text of Bun: an empty path does not show, and a long text is cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemError {
    /// `error.code`
    pub code: String,
    /// The number of the system.
    pub errno: Option<i32>,
    /// The name of libuv for the call: `open`, `scandir`, `lstat`, `copyfile`.
    pub call: &'static str,
    pub path: Option<String>,
    pub second_path: Option<String>,
    pub(super) kind: ErrorKind,
}

impl fmt::Display for SystemError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.call == "uv_cwd" {
            let text = text_of(&self.code);
            return write!(
                formatter,
                "{}: process.cwd failed with error {text}, the current working directory was likely removed without changing the working directory, uv_cwd",
                self.code
            );
        }
        let in_bun = runtime() == Runtime::Bun;
        let mut text = format!("{}, {}", code_and_text(&self.code), self.call);
        for (mark, path) in [(" ", &self.path), (" -> ", &self.second_path)] {
            let Some(path) = path.as_ref().filter(|path| !in_bun || !path.is_empty()) else { break };
            text += &format!("{mark}'{path}'");
        }
        // The end can be a part of a character.
        let end = if in_bun { text.len().min(bun::BUFFER) } else { text.len() };
        formatter.write_str(&String::from_utf8_lossy(&text.as_bytes()[..end]))
    }
}

impl std::error::Error for SystemError {}

impl From<SystemError> for io::Error {
    fn from(error: SystemError) -> Self {
        Self::new(error.kind, error)
    }
}

/// An error whose text is not from libuv.
#[derive(Debug)]
pub(crate) struct CodedError {
    /// `error.code`
    pub(crate) code: &'static str,
    text: String,
}

impl CodedError {
    pub(crate) fn new(code: &'static str, text: String) -> Self {
        Self { code, text }
    }
}

impl fmt::Display for CodedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl std::error::Error for CodedError {}

/// Gives the error of a file call the text of Node.js. An error that already has its own text (a `SystemError` of a function below, a text
/// of ASB) stays as it is.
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
        self.map_err(|error| describe(error.into(), call, None, None))
    }

    fn with_path(self, call: &'static str, path: impl AsRef<Path>) -> io::Result<T> {
        self.map_err(|error| describe(error.into(), call, Some(path.as_ref()), None))
    }

    fn with_paths(self, call: &'static str, path: impl AsRef<Path>, second_path: impl AsRef<Path>) -> io::Result<T> {
        self.map_err(|error| describe(error.into(), call, Some(path.as_ref()), Some(second_path.as_ref())))
    }
}

#[cold]
pub(crate) fn describe(
    error: io::Error,
    call: &'static str,
    path: Option<&Path>,
    second_path: Option<&Path>,
) -> io::Error {
    if error.get_ref().is_some() {
        return error;
    }
    if let Some(text) = refused_path(call, path, second_path) {
        return io::Error::new(ErrorKind::InvalidInput, CodedError::new("ERR_INVALID_ARG_VALUE", text));
    }
    // Bun has only this text for a path with no room in its buffer.
    let long = [path, second_path].into_iter().flatten().find(|path| bun::has_no_room(path));
    let (error, call, path, second_path) = match long.filter(|_| runtime() == Runtime::Bun) {
        Some(path) => (ErrorKind::InvalidFilename.into(), "open", Some(path), None),
        None => (error, call, path, second_path),
    };
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let error = SystemError {
        code: error_code(&error),
        errno: error.raw_os_error(),
        call,
        path: path.map(text),
        second_path: second_path.map(text),
        kind: error.kind(),
    };
    error.into()
}

/// The text for a path with a NUL, which the runtimes refuse before the call.
fn refused_path(call: &str, path: Option<&Path>, second_path: Option<&Path>) -> Option<String> {
    let names = match call {
        "rename" => ["oldPath", "newPath"],
        "link" => ["existingPath", "newPath"],
        "symlink" => ["target", "path"],
        "copyfile" => ["src", "dest"],
        "readlink" => ["oldPath"; 2],
        _ => ["path"; 2],
    };
    let (name, path) = names
        .into_iter()
        .zip([path, second_path])
        .find_map(|(name, path)| Some((name, path?.to_string_lossy())).filter(|(_, path)| path.contains('\0')))?;
    const NEEDS: &str = "must be a string, Uint8Array, or URL without null bytes";
    if runtime() == Runtime::Bun {
        return Some(format!("The argument 'path' {NEEDS}. Received {}", bun::quote(&path)));
    }
    Some(refused_value(name, NEEDS, &path))
}

/// The message of `ERR_INVALID_ARG_VALUE`. Only Node.js cuts a long value.
pub(crate) fn refused_value(name: &str, needs: &str, value: &str) -> String {
    let kind = if name.contains('.') { "property" } else { "argument" };
    let mut shown = js::inspect_text(value);
    if runtime() == Runtime::Node && js::utf16_len(&shown) > 128 {
        shown = format!("{}...", js::utf16_slice(&shown, 0, Some(128)));
    }
    format!("The {kind} '{name}' {needs}. Received {shown}")
}

/// The longest text of Node.js, in UTF-16 units (`buffer.constants.MAX_STRING_LENGTH`).
pub(crate) const MAX_TEXT_LENGTH: usize = 0x1fff_ffe8;
/// The largest file that `readFile` reads.
const MAX_FILE_BYTES: u64 = 0x7fff_ffff;
/// The buffer of a read, and the one for a file whose size is not known: a device, or a file of the system.
const READ_BYTES: u64 = 512 * 1024;
const UNKNOWN_SIZE_BYTES: u64 = 64 * 1024;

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

/// `readFile(file, 'utf8')` of `node:fs/promises`, with its limits: a regular file of 2 GiB or more fails before the read (`ERR_FS_FILE_TOO_LARGE`), and
/// a text of more than 0x1fffffe8 UTF-16 units fails with `Invalid string length`. So a file with no end (`/dev/zero`) is an error and does not take
/// the memory. A folder opens and does not read, so its error has no path. `readFileSync` has another text for a file above the limits
/// (`Cannot create a string longer than 0x1fffffe8 characters`), which the baseline shows nowhere.
pub fn read_text(file: impl AsRef<Path>) -> io::Result<String> {
    read_text_of(read_options().open(&file).with_path("open", file)?)
}

/// `handle.readFile('utf8')` of a new file, with the limits of `read_text`.
pub fn read_text_of(file: File) -> io::Result<String> {
    let mut decoder = Utf8Decoder::default();
    let (mut text, mut length) = (String::new(), 0);
    let mut add = |piece: &str| {
        length += js::utf16_len(piece);
        text.push_str(piece);
        if length > MAX_TEXT_LENGTH { Err(too_long()) } else { Ok(()) }
    };
    read_pieces(file, true, |bytes, _| add(&decoder.push(bytes)))?;
    add(&decoder.finish())?;
    Ok(text)
}

/// `readFile(file)`: `read_text` for bytes. Node.js has no limit for a file whose size it does not know, and `/dev/zero` ends its process. Here such a
/// file has the limit of a text, 512 MiB.
pub fn read_file(file: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    read_pieces(read_options().open(&file).with_path("open", file)?, false, |piece, is_size_known| {
        bytes.extend_from_slice(piece);
        if !is_size_known && bytes.len() > MAX_TEXT_LENGTH { Err(too_long()) } else { Ok(()) }
    })?;
    Ok(bytes)
}

/// The reads of `readFile`. `add` gets the bytes of each one, and if the size of the file is known.
///
/// A read that gives fewer bytes than its buffer has is the end of a file with a known size, so a disk error behind it does not show. A text that
/// grows after a full buffer has its new end too. Only the bytes of a file above 512 KiB have one buffer for all: they end at the size, and not at a
/// short read.
fn read_pieces(mut file: File, is_text: bool, mut add: impl FnMut(&[u8], bool) -> io::Result<()>) -> io::Result<()> {
    let info = uninterrupted(|| file.metadata()).with_call("fstat")?;
    // A size of 0 is not known.
    let size = if info.is_file() { info.len() } else { 0 };
    if size > MAX_FILE_BYTES {
        let text = format!("File size ({size}) is greater than 2 GiB");
        return Err(io::Error::new(ErrorKind::FileTooLarge, CodedError::new("ERR_FS_FILE_TOO_LARGE", text)));
    }
    let is_size_known = size > 0;
    let has_one_buffer = !is_text && size > READ_BYTES;
    let mut buffer = vec![0; if is_size_known { size.min(READ_BYTES) } else { UNKNOWN_SIZE_BYTES } as usize];
    let mut total = 0;
    loop {
        let wanted = if has_one_buffer { buffer.len().min((size - total) as usize) } else { buffer.len() };
        // An interrupted read is an error.
        let count = file.read(&mut buffer[..wanted]).with_call("read")?;
        total += count as u64;
        add(&buffer[..count], is_size_known)?;
        if count == 0 || total == size || (count < wanted && is_size_known && !has_one_buffer) {
            return Ok(());
        }
    }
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

/// The check of `rm` and `rmSync` before they delete: `false` when there is no file.
fn is_removable(file: &Path) -> io::Result<bool> {
    match uninterrupted(|| fs::symlink_metadata(file)) {
        Err(error) if error_code(&error) == "ENOENT" => Ok(false),
        Ok(info) if info.is_dir() => Err(path_is_directory(file)),
        info => info.with_path("lstat", file).map(|_| true),
    }
}

/// `rm(file, { force: true })` of `node:fs/promises`
pub fn remove_file(file: impl AsRef<Path>) -> io::Result<()> {
    let file = file.as_ref();
    if !is_removable(file)? {
        return Ok(());
    }
    let Err(error) = uninterrupted(|| fs::remove_file(file)) else { return Ok(()) };
    match error_code(&error).as_str() {
        "ENOENT" => return Ok(()),
        // Node.js then takes the file for a folder.
        "EPERM" | "EISDIR" if cfg!(unix) => {}
        _ => return Err(error).with_path("unlink", file),
    }
    let Err(folder_error) = uninterrupted(|| fs::remove_dir(file)) else { return Ok(()) };
    match error_code(&folder_error).as_str() {
        "ENOENT" => Ok(()),
        "ENOTDIR" => Err(error).with_path("unlink", file),
        "ENOTEMPTY" | "EEXIST" | "EPERM" => Err(io::Error::from(ErrorKind::NotADirectory)).with_path("scandir", file),
        _ => Err(folder_error).with_path("rmdir", file),
    }
}

/// `rm(file)` of `node:fs/promises` without `force`: a file that is gone is an error.
pub fn remove_known_file(file: impl AsRef<Path>) -> io::Result<()> {
    let file = file.as_ref();
    uninterrupted(|| fs::symlink_metadata(file)).with_path("lstat", file)?;
    remove_file(file)
}

/// `rmSync(file, { force: true })`, whose texts are not those of `rm`. It deletes with the C++ library, which does not call again after EINTR.
pub fn remove_file_sync(file: impl AsRef<Path>) -> io::Result<()> {
    let file = file.as_ref();
    if !is_removable(file)? {
        return Ok(());
    }
    let name = file.display();
    let error = match fs::remove_file(file) {
        Err(error) if error.kind() != ErrorKind::NotFound => error,
        _ => return Ok(()),
    };
    let (code, text) = match error_code(&error).as_str() {
        "EPERM" => ("EPERM", format!("EPERM, Operation not permitted: {name} '{name}'")),
        "EACCES" => ("EACCES", format!("EACCES, Permission denied: {name} '{name}'")),
        _ => {
            let text = error.to_string();
            ("", format!(", Unknown error: {} '{name}'", text.split(" (os error").next().unwrap_or_default()))
        }
    };
    Err(io::Error::new(error.kind(), CodedError { code, text }))
}

/// The error of `rmSync` without `recursive`, in Node.js and in Bun.
pub(super) fn path_is_directory(file: &Path) -> io::Error {
    let text = format!("Path is a directory: rm returned EISDIR (is a directory) {}", file.display());
    io::Error::new(ErrorKind::IsADirectory, CodedError { code: "ERR_FS_EISDIR", text })
}

/// `ENOENT: no such file or directory`. A code that libuv does not name is its own text.
pub(super) fn code_and_text(code: &str) -> String {
    format!("{code}: {}", text_of(code))
}

pub(crate) fn text_of(code: &str) -> &str {
    let text = TEXTS.iter().find(|(name, _)| *name == code).map(|(_, text)| *text);
    if runtime() == Runtime::Bun {
        // Bun knows only the name of ENOEXEC.
        return text.filter(|_| code != "ENOEXEC").unwrap_or("unknown error");
    }
    text.unwrap_or(code)
}

/// `uv_strerror` for each name of `uv_err_name`. The texts are always English.
const TEXTS: &[(&str, &str)] = &[
    ("E2BIG", "argument list too long"),
    ("EACCES", "permission denied"),
    ("EADDRINUSE", "address already in use"),
    ("EADDRNOTAVAIL", "address not available"),
    ("EAFNOSUPPORT", "address family not supported"),
    ("EAGAIN", "resource temporarily unavailable"),
    ("EALREADY", "connection already in progress"),
    ("EBADF", "bad file descriptor"),
    ("EBUSY", "resource busy or locked"),
    ("ECANCELED", "operation canceled"),
    ("ECHARSET", "invalid Unicode character"),
    ("ECONNABORTED", "software caused connection abort"),
    ("ECONNREFUSED", "connection refused"),
    ("ECONNRESET", "connection reset by peer"),
    ("EDESTADDRREQ", "destination address required"),
    ("EEXIST", "file already exists"),
    ("EFAULT", "bad address in system call argument"),
    ("EFBIG", "file too large"),
    ("EFTYPE", "inappropriate file type or format"),
    ("EHOSTDOWN", "host is down"),
    ("EHOSTUNREACH", "host is unreachable"),
    ("EILSEQ", "illegal byte sequence"),
    ("EINTR", "interrupted system call"),
    ("EINVAL", "invalid argument"),
    ("EIO", "i/o error"),
    ("EISCONN", "socket is already connected"),
    ("EISDIR", "illegal operation on a directory"),
    ("ELOOP", "too many symbolic links encountered"),
    ("EMFILE", "too many open files"),
    ("EMLINK", "too many links"),
    ("EMSGSIZE", "message too long"),
    ("ENAMETOOLONG", "name too long"),
    ("ENETDOWN", "network is down"),
    ("ENETUNREACH", "network is unreachable"),
    ("ENFILE", "file table overflow"),
    ("ENOBUFS", "no buffer space available"),
    ("ENODATA", "no data available"),
    ("ENODEV", "no such device"),
    ("ENOENT", "no such file or directory"),
    ("ENOEXEC", "exec format error"),
    ("ENOMEM", "not enough memory"),
    ("ENONET", "machine is not on the network"),
    ("ENOPROTOOPT", "protocol not available"),
    ("ENOSPC", "no space left on device"),
    ("ENOSYS", "function not implemented"),
    ("ENOTCONN", "socket is not connected"),
    ("ENOTDIR", "not a directory"),
    ("ENOTEMPTY", "directory not empty"),
    ("ENOTSOCK", "socket operation on non-socket"),
    ("ENOTSUP", "operation not supported on socket"),
    ("ENOTTY", "inappropriate ioctl for device"),
    ("ENXIO", "no such device or address"),
    ("EOF", "end of file"),
    ("EOVERFLOW", "value too large for defined data type"),
    ("EPERM", "operation not permitted"),
    ("EPIPE", "broken pipe"),
    ("EPROTO", "protocol error"),
    ("EPROTONOSUPPORT", "protocol not supported"),
    ("EPROTOTYPE", "protocol wrong type for socket"),
    ("ERANGE", "result too large"),
    ("EREMOTEIO", "remote I/O error"),
    ("EROFS", "read-only file system"),
    ("ESHUTDOWN", "cannot send after transport endpoint shutdown"),
    ("ESOCKTNOSUPPORT", "socket type not supported"),
    ("ESPIPE", "invalid seek"),
    ("ESRCH", "no such process"),
    ("ETIMEDOUT", "connection timed out"),
    ("ETXTBSY", "text file is busy"),
    ("EUNATCH", "protocol driver not attached"),
    ("EXDEV", "cross-device link not permitted"),
    ("UNKNOWN", "unknown error"),
];
