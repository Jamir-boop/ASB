//! Reads of files that other programs write, and private files of ASB that appear in one step.
//! A `Platform` argument selects the Windows rules: no owner, no POSIX mode, and `lstat` in place of `O_NOFOLLOW`.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::data_cache::mtime_ms;
use crate::js::{self, Lossless};
use crate::platform::Platform;
use crate::process::{error_code, random_hex, random_uuid};
use crate::runtime_text::{self, SystemCall as _, uninterrupted};

const MAX_RECORD: u64 = 16 * 1024;

/// `info.mode & 0o7777`; on Windows there is no mode, and this is 0o666, as Node.js gives it.
#[cfg(unix)]
pub fn mode(info: &Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    info.mode() & 0o7777
}

#[cfg(not(unix))]
pub fn mode(_info: &Metadata) -> u32 {
    0o666
}

/// The file belongs to this user; always true with the Windows rules.
#[cfg(unix)]
pub fn owned(info: &Metadata, platform: Platform) -> bool {
    use std::os::unix::fs::MetadataExt;
    platform.is_windows() || info.uid() == rustix::process::getuid().as_raw()
}

#[cfg(not(unix))]
pub fn owned(_info: &Metadata, _platform: Platform) -> bool {
    true
}

/// `chmod(file, mode)`; on Windows it does nothing.
#[cfg(unix)]
pub fn set_mode(file: impl AsRef<Path>, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&file, fs::Permissions::from_mode(mode)).with_path("chmod", file)
}

#[cfg(not(unix))]
pub fn set_mode(_file: impl AsRef<Path>, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// `writeFile(file, bytes, { mode })`: a file that is there keeps its mode.
pub fn write_file(file: &str, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut options = File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    #[cfg(not(unix))]
    let _ = mode;
    let mut handle = uninterrupted(|| options.open(file)).with_path("open", file)?;
    let written = handle.write_all(bytes).with_call("write");
    let closed = close_file(handle);
    written.and(closed)
}

/// Writes a new private file or a new file of a package. It is an error when the file is there, and a write that fails leaves the file.
pub fn write_new_file(file: impl AsRef<Path>, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut handle = create_new(file.as_ref(), mode).with_path("open", file)?;
    let written = handle.write_all(bytes).with_call("write");
    written.and(close_file(handle))
}

/// `handle.close()`, which gives the error of the system: some network folders report a full disk only here. The file is closed in each case, so
/// there is no second try.
pub fn close_file(file: File) -> io::Result<()> {
    close(file).with_call("close")
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn close(file: File) -> io::Result<()> {
    use std::os::fd::IntoRawFd;
    // std closes a file with no result. The number is open, and nothing else owns it.
    if unsafe { libc::close(file.into_raw_fd()) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // As in libuv: the file is closed.
    if matches!(error.raw_os_error(), Some(libc::EINTR | libc::EINPROGRESS)) {
        return Ok(());
    }
    Err(error)
}

#[cfg(not(unix))]
fn close(file: File) -> io::Result<()> {
    drop(file);
    Ok(())
}

/// `utimes(file, date, date)` with the time in Unix milliseconds, also before 1970. It follows a link.
pub fn set_file_time(file: impl AsRef<Path>, at_ms: i64) -> io::Result<()> {
    let (seconds, nanoseconds) = time_spec(at_ms as f64 / 1000.0);
    #[cfg(unix)]
    let result = {
        use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};
        let time = Timespec { tv_sec: seconds, tv_nsec: nanoseconds as _ };
        utimensat(CWD, file.as_ref(), &Timestamps { last_access: time, last_modification: time }, AtFlags::empty())
    };
    #[cfg(windows)]
    let result = {
        use std::time::{Duration, UNIX_EPOCH};
        let whole = Duration::from_secs(seconds.unsigned_abs());
        let start = if seconds < 0 { UNIX_EPOCH - whole } else { UNIX_EPOCH + whole };
        let time = start + Duration::from_nanos(nanoseconds.unsigned_abs());
        let times = fs::FileTimes::new().set_accessed(time).set_modified(time);
        // As libuv: also for a folder and for a read-only file.
        let options = {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};
            let mut options = OpenOptions::new();
            options.access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
            options
        };
        options.open(&file).and_then(|file| file.set_times(times))
    };
    result.with_path("utime", file)
}

/// `uv__fs_to_timespec` of libuv: Node.js gives a file time as a double in seconds, so the last digits are not zero.
fn time_spec(time: f64) -> (i64, i64) {
    let seconds = time as i64;
    let nanoseconds = ((time - seconds as f64) * 1e9) as i64;
    if nanoseconds < 0 { (seconds - 1, nanoseconds + 1_000_000_000) } else { (seconds, nanoseconds) }
}

/// Opens a file for reading: not through a link in the last part, and with no wait for a pipe. The Windows rules have no such open: check
/// `symlink_metadata` first, as `open_record` does.
pub fn open_no_follow(file: impl AsRef<Path>, platform: Platform) -> io::Result<File> {
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut options = runtime_text::read_options();
    #[cfg(unix)]
    if !platform.is_windows() {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(flags.bits().cast_signed());
    }
    #[cfg(not(unix))]
    let _ = platform;
    options.open(&file).with_path("open", file)
}

/// A regular file of this user with at most `max` bytes, not through a link: the open file and its size. `link_info` is the `lstat` that the
/// caller already has, for the Windows rules. A caller with a rule for the mode checks the metadata of the open file.
pub fn open_record(
    file: impl AsRef<Path>,
    platform: Platform,
    max: u64,
    link_info: Option<&Metadata>,
) -> Option<(File, u64)> {
    let file = file.as_ref();
    if platform.is_windows() {
        let own_info;
        let info = match link_info {
            Some(info) => info,
            None => {
                own_info = uninterrupted(|| fs::symlink_metadata(file)).ok()?;
                &own_info
            }
        };
        if !info.is_file() || info.len() > max {
            return None;
        }
    }
    let handle = open_no_follow(file, platform).ok()?;
    let info = uninterrupted(|| handle.metadata()).ok()?;
    (info.is_file() && owned(&info, platform) && info.len() <= max).then_some((handle, info.len()))
}

/// The JSON text of a record; `null` is no record.
fn parse_record(bytes: &[u8]) -> Option<Value> {
    js::parse(&String::from_utf8_lossy(bytes)).ok().filter(|value| !value.is_null())
}

/// A live record of ASB (`readRecord` of `src/antigravity-data.mjs`): a JSON file of this user with at most 16 KiB, else `None`.
pub fn read_record(file: impl AsRef<Path>, platform: Platform) -> Option<Value> {
    let (mut handle, _) = open_record(file, platform, MAX_RECORD, None)?;
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes).ok()?;
    parse_record(&bytes)
}

/// A regular file of this user with mode 0600 in a 0700 folder; `None` when it is not private.
pub fn open_private_file(file: impl AsRef<Path>, platform: Platform) -> io::Result<Option<File>> {
    let file = file.as_ref();
    let private =
        |info: &Metadata, wanted: u32| owned(info, platform) && (platform.is_windows() || mode(info) & 0o777 == wanted);
    let folder = uninterrupted(|| fs::symlink_metadata(parent(file))).with_path("lstat", parent(file))?;
    if !folder.is_dir() || !private(&folder, 0o700) {
        return Ok(None);
    }
    if platform.is_windows() && uninterrupted(|| fs::symlink_metadata(file)).with_path("lstat", file)?.is_symlink() {
        return Ok(None);
    }
    let handle = open_no_follow(file, platform)?;
    let info = uninterrupted(|| handle.metadata()).with_call("fstat")?;
    Ok((info.is_file() && private(&info, 0o600)).then_some(handle))
}

/// The value of a private JSON file; `None` for a missing, damaged, or not private file.
pub fn read_private_json(file: impl AsRef<Path>, platform: Platform) -> Option<Value> {
    let text = runtime_text::read_text_of(open_private_file(file, platform).ok()??).ok()?;
    js::parse(&text).ok().filter(|value| !value.is_null())
}

fn parent(file: &Path) -> &Path {
    match file.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
        Some(parent) => parent,
        None => file,
    }
}

/// `mkdir(folder, { recursive: true, mode })` of `node:fs/promises`. The mode of Node.js is `0o777`.
pub fn create_dir(folder: impl AsRef<Path>, mode: u32) -> io::Result<()> {
    make_dir(folder.as_ref(), mode, MakeDir::Promise)
}

/// `mkdir(folder, { recursive: true, mode: 0o700 })` of `node:fs/promises`
pub fn create_private_dir(folder: impl AsRef<Path>) -> io::Result<()> {
    create_dir(folder, 0o700)
}

/// `mkdirSync(folder, { recursive: true, mode: 0o700 })` of Node.js, whose errors have the path of the whole folder. `runtime_text::bun` has the
/// one of the Bridge.
pub fn create_private_dir_sync(folder: impl AsRef<Path>) -> io::Result<()> {
    make_dir(folder.as_ref(), 0o700, MakeDir::Sync)
}

/// The three calls make the same folders, but their errors differ.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MakeDir {
    Promise,
    Sync,
    Bun,
}

pub(crate) fn make_dir(whole: &Path, mode: u32, form: MakeDir) -> io::Result<()> {
    #[cfg(not(unix))]
    let _ = mode;
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        let mut builder = builder;
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, mode);
        builder
    };
    // The folders that need their parent first. No recursion: a path has room for 2,000 folders, which is too much for the stack of a thread.
    let mut waiting = Vec::new();
    let mut folder = whole;
    let mut result = uninterrupted(|| builder.create(folder));
    while let (Err(error), Some(parent)) = (&result, cut_last_name(folder))
        && error.kind() == ErrorKind::NotFound
    {
        waiting.push(folder);
        folder = parent;
        result = uninterrupted(|| builder.create(folder));
    }
    check_made_dir(result, folder, whole, !waiting.is_empty(), false, form)?;
    while let Some(folder) = waiting.pop() {
        check_made_dir(uninterrupted(|| builder.create(folder)), folder, whole, !waiting.is_empty(), true, form)?;
    }
    Ok(())
}

/// The result of one `mkdir`. `is_parent`: `folder` is a parent of the whole folder. `made_parent`: the parent of `folder` is new.
fn check_made_dir(
    result: io::Result<()>,
    folder: &Path,
    whole: &Path,
    is_parent: bool,
    made_parent: bool,
    form: MakeDir,
) -> io::Result<()> {
    let Err(error) = result else { return Ok(()) };
    let error = match error_code(&error).as_str() {
        "EACCES" | "ENOENT" | "ENOSPC" | "ENOTDIR" | "EPERM" => error,
        // Bun looks only at a folder that its first call finds.
        "EEXIST" if form == MakeDir::Bun && (is_parent || made_parent) => return Ok(()),
        code => match uninterrupted(|| fs::metadata(folder)) {
            Ok(info) if info.is_dir() => return Ok(()),
            // A parent that is no folder: a link to a file, and for `mkdir` also a link to a folder that is not there.
            info if form != MakeDir::Bun
                && is_parent
                && code == "EEXIST"
                && (info.is_ok() || form == MakeDir::Promise) =>
            {
                ErrorKind::NotADirectory.into()
            }
            Err(info_error) if form != MakeDir::Bun => info_error,
            _ => error,
        },
    };
    let names_whole = form == MakeDir::Sync || (form == MakeDir::Bun && made_parent);
    Err(error).with_path("mkdir", if names_whole { whole } else { folder })
}

/// The path before the last separator, as text: `Path::parent` also drops a separator at the end, which the runtimes keep in their errors.
fn cut_last_name(folder: &Path) -> Option<&Path> {
    let Some(text) = folder.to_str() else { return folder.parent() };
    text.rfind(std::path::is_separator).filter(|end| *end > 0).map(|end| Path::new(&text[..end]))
}

/// Creates a file that must not exist (flag `wx`).
fn create_new(file: &Path, mode: u32) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    options.open(file)
}

fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(file);
    name.push(suffix);
    name.into()
}

/// The first step of a write that must appear in one step: a new file next to its target. `write_atomic` is enough without a step in between;
/// this is for a caller that checks or moves the old file first, or that links the new one (`fs::hard_link(temporary.path(), file)`), so that a
/// failed write leaves the old file. At the end of the scope the temporary file is deleted.
pub struct TemporaryFile {
    path: PathBuf,
}

impl TemporaryFile {
    /// `writeFile(path, ..., { flag: 'wx', mode })`: creates `path`, which must not exist, and writes it. The file is closed after this, which Windows
    /// needs for the rename. An error of the write comes before one of the close.
    pub fn create(
        path: impl Into<PathBuf>,
        mode: u32,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<Self> {
        let (temporary, written, closed) = Self::write_new(path.into(), mode, write)?;
        written.and(closed).map(|()| temporary)
    }

    /// `create` for a baseline that opens the file and closes it in a `finally`: there, an error of the close takes the place of the first one.
    pub fn create_with_handle(
        path: impl Into<PathBuf>,
        mode: u32,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<Self> {
        let (temporary, written, closed) = Self::write_new(path.into(), mode, write)?;
        closed.and(written).map(|()| temporary)
    }

    /// The new file, and the results of its write and its close.
    fn write_new(
        path: PathBuf,
        mode: u32,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<(Self, io::Result<()>, io::Result<()>)> {
        let mut handle = create_new(&path, mode).with_path("open", &path)?;
        let temporary = Self { path };
        let written = write(&mut handle).with_call("write");
        Ok((temporary, written, close_file(handle)))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Puts the new file in the place of `target`.
    pub fn rename_to(self, target: impl AsRef<Path>) -> io::Result<()> {
        uninterrupted(|| fs::rename(&self.path, &target)).with_paths("rename", &self.path, target)
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        // After the rename there is no such file.
        let _ = uninterrupted(|| fs::remove_file(&self.path));
    }
}

/// Writes a file in one step: a new temporary file with `mode` next to it, then a rename. The folder must exist. There is no sync to
/// disk; `write_private_file` has one.
pub fn write_atomic(file: impl AsRef<Path>, bytes: &[u8], mode: u32) -> io::Result<()> {
    replace_file(file.as_ref(), |temporary| TemporaryFile::create(temporary, mode, |handle| handle.write_all(bytes)))
}

fn replace_file(file: &Path, create: impl FnOnce(&Path) -> io::Result<TemporaryFile>) -> io::Result<()> {
    let temporary = with_suffix(file, &format!(".{}.tmp", random_hex(6)));
    let result = create(&temporary).and_then(|new| new.rename_to(file));
    // The `finally` of the baseline: an error of this step, for example for a name that is too long, takes the place of the first one.
    runtime_text::remove_file(&temporary)?;
    result
}

/// Mode 0600 in a 0700 folder, written in one step. `write` gives the data; it runs only when the folder checks passed.
pub fn write_private_file(
    file: impl AsRef<Path>,
    platform: Platform,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let file = file.as_ref();
    let directory = parent(file);
    create_private_dir(directory)?;
    let folder = uninterrupted(|| fs::symlink_metadata(directory)).with_path("lstat", directory)?;
    if !folder.is_dir() || !owned(&folder, platform) {
        return Err(io::Error::other("The usage cache folder is not a folder of this user."));
    }
    if !platform.is_windows() && mode(&folder) & 0o777 != 0o700 {
        set_mode(directory, 0o700)?;
    }
    let write = |handle: &mut File| {
        write(handle)?;
        // The sync before the rename: after a power cut the new name must not hold zeros.
        handle.sync_all().with_call("fsync")
    };
    replace_file(file, |temporary| TemporaryFile::create_with_handle(temporary, 0o600, write))
}

/// `JSON.stringify(value)` as a private file.
pub fn write_private_json(file: impl AsRef<Path>, value: &Value, platform: Platform) -> io::Result<()> {
    write_private_file(file, platform, |handle| handle.write_all(js::stringify(value).as_bytes()))
}

#[derive(Debug)]
pub enum WriteTargetError {
    /// Another program changed the file after the read (`settings_changed`).
    Changed,
    Io(io::Error),
}

impl fmt::Display for WriteTargetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Changed => formatter.write_str("Settings changed during the install. Run it again."),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for WriteTargetError {}

impl From<io::Error> for WriteTargetError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Writes the settings file of an app (`writeTarget` of `src/claude-hook.mjs`). `file` is the REAL file and `before` its metadata at the
/// read, or `None` when there was no file. The first write keeps the old file as `<file>.asb-backup`. A new file gets mode 0600 and is
/// linked in place, so a file made at the same time stays. `value` is lossless, so that the other settings in the file keep their bytes.
/// `before_rename` gets the temporary file; it is for tests.
pub fn write_target(
    file: impl AsRef<Path>,
    before: Option<&Metadata>,
    value: &Lossless,
    before_rename: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), WriteTargetError> {
    let file = file.as_ref();
    let backup = with_suffix(file, ".asb-backup");
    let mut made_backup = false;
    if before.is_some() {
        match copy_new(file, &backup).with_paths("copyfile", file, &backup) {
            Ok(()) => made_backup = true,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let result = replace_target(file, before, value, before_rename);
    if result.is_err() && made_backup {
        let _ = uninterrupted(|| fs::remove_file(&backup));
    }
    result
}

fn replace_target(
    file: &Path,
    before: Option<&Metadata>,
    value: &Lossless,
    before_rename: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), WriteTargetError> {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let path = parent(file).join(format!(".{name}.{}.tmp", random_uuid()));
    let new_mode = before.map_or(0o600, mode);
    let text = format!("{}\n", js::stringify_pretty_lossless(value));
    let temporary = TemporaryFile::create(path, new_mode, |handle| handle.write_all(text.as_bytes()))?;
    // The umask can take bits away at open; the file is never more open than the target before this.
    set_mode(temporary.path(), new_mode)?;
    before_rename(temporary.path())?;
    let Some(before) = before else {
        let linked = uninterrupted(|| fs::hard_link(temporary.path(), file)).with_paths("link", temporary.path(), file);
        return linked.map_err(|error| match error.kind() {
            ErrorKind::AlreadyExists => WriteTargetError::Changed,
            _ => error.into(),
        });
    };
    let now = uninterrupted(|| fs::metadata(file)).with_path("stat", file)?;
    if mtime_ms(&now) != mtime_ms(before) || now.len() != before.len() {
        return Err(WriteTargetError::Changed);
    }
    Ok(temporary.rename_to(file)?)
}

/// `copyFile(from, to, COPYFILE_EXCL)`: the copy has the owner, the group, and the mode of the source. The call of its error is `copyfile`.
pub fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let source = File::open(from)?;
    let info = uninterrupted(|| source.metadata())?;
    let mut copy = create_new(to, mode(&info))?;
    // As in libuv: a group that this user cannot give is no error, and it comes before the mode, which can lose a bit in another group.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = std::os::unix::fs::fchown(&copy, Some(info.uid()), Some(info.gid()));
    }
    // The mode comes before the bytes, as in libuv: the write then takes the set-user-ID and set-group-ID bits away. Not `set_mode`, which names
    // its own call in an error.
    // libuv copies the size of the start: a device has the size 0 and can have no end.
    let copied =
        copy.set_permissions(info.permissions()).and_then(|()| io::copy(&mut (&source).take(info.len()), &mut copy));
    // libuv closes both files in each case, and gives the first error.
    let closed = [close(source), close(copy)];
    let result = closed.into_iter().fold(copied.map(drop), io::Result::and);
    if result.is_err() {
        let _ = uninterrupted(|| fs::remove_file(to));
    }
    result
}

/// `rm(path, { recursive: true, force: true })` of `node:fs/promises`, with its calls and its errors. Tries `rmdir`
/// first on folders; only after `ENOTEMPTY`, `EEXIST`, or (on Unix) `EPERM` does it `scandir`, remove each child, and
/// `rmdir` again. Never follows a symbolic link. After an error it still deletes what is in the other folders, and the
/// first error is the result.
pub fn remove_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    match uninterrupted(|| fs::symlink_metadata(path)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        info => info.with_path("lstat", path)?,
    };
    let mut result = Ok(());
    let mut keep_first = |error: io::Error| {
        if result.is_ok() && error.kind() != ErrorKind::NotFound {
            result = Err(error);
        }
    };
    let mut waiting = VecDeque::from([path.to_path_buf()]);
    // Each folder with content, after its parent.
    let mut folders = Vec::new();
    while let Some(entry) = waiting.pop_front() {
        match remove_entry(&entry) {
            Ok(None) => {}
            Ok(Some(children)) => {
                waiting.extend(children);
                folders.push(entry);
            }
            Err(error) => keep_first(error),
        }
    }
    // A folder that keeps something stays: its error comes after the one of its content.
    for folder in folders.iter().rev() {
        uninterrupted(|| fs::remove_dir(folder)).with_path("rmdir", folder).unwrap_or_else(&mut keep_first);
    }
    result
}

/// Deletes a file or an empty folder. The result is the content of a folder that is not empty.
fn remove_entry(path: &Path) -> io::Result<Option<Vec<PathBuf>>> {
    let mut unlinked = Ok(());
    if !uninterrupted(|| fs::symlink_metadata(path)).is_ok_and(|info| info.is_dir()) {
        unlinked = uninterrupted(|| fs::remove_file(path)).with_path("unlink", path);
        // With these errors Node.js takes the file for a folder.
        if !unlinked.as_ref().is_err_and(|error| matches!(&*error_code(error), "EISDIR" | "EPERM")) {
            return unlinked.map(|()| None);
        }
    }
    let Err(error) = uninterrupted(|| fs::remove_dir(path)) else { return Ok(None) };
    match &*error_code(&error) {
        "ENOTEMPTY" | "EEXIST" => {}
        "EPERM" if cfg!(unix) => {}
        "ENOTDIR" => return unlinked.map(|()| None),
        _ => return Err(error).with_path("rmdir", path),
    }
    // `folder` gives the names as text, and an entry whose name is not UTF-8 would stay. The order is the one of `folder`.
    #[allow(clippy::disallowed_methods)]
    let children = uninterrupted(|| {
        fs::read_dir(path).and_then(|entries| entries.map(|entry| Ok(entry?.path())).collect::<io::Result<Vec<_>>>())
    });
    let mut children = children.with_path("scandir", path)?;
    if cfg!(unix) {
        children.sort_unstable();
    }
    Ok(Some(children))
}

/// The bytes of an install file (`contents` of `scripts/asb-package.mjs`), or `None` when it is missing. A link, a folder, and a pipe are refused.
pub fn contents(file: &str) -> io::Result<Option<Vec<u8>>> {
    let bytes = (|| {
        if !uninterrupted(|| fs::symlink_metadata(file)).with_path("lstat", file)?.is_file() {
            return Err(io::Error::other(format!("ASB will not use a linked or non-file path: {file}")));
        }
        runtime_text::read_file(file)
    })();
    match bytes {
        Err(error) if error_code(&error) == "ENOENT" => Ok(None),
        bytes => bytes.map(Some),
    }
}

/// Refuses a link or another non-folder above `file` (`safeParents` of `scripts/asb-package.mjs`). A missing folder is fine.
pub fn safe_parents(file: &str) -> io::Result<()> {
    let mut folder = crate::path::dirname(file);
    while folder != crate::path::dirname(folder) {
        match uninterrupted(|| fs::symlink_metadata(folder)).with_path("lstat", folder) {
            Ok(info) if !info.is_dir() => {
                return Err(io::Error::other(format!(
                    "ASB will not write through a linked or non-directory path: {folder}"
                )));
            }
            Err(error) if error_code(&error) != "ENOENT" => return Err(error),
            _ => folder = crate::path::dirname(folder),
        }
    }
    Ok(())
}

/// Atomically creates or replaces `file` only if its bytes still equal `previous` (`replace` of `scripts/asb-package.mjs`).
/// A new file (`previous == None`) is hard-linked in place so a concurrent file is never overwritten.
pub fn replace(file: &str, bytes: &[u8], previous: Option<&[u8]>, mode: u32) -> io::Result<()> {
    let same = |value: Option<Vec<u8>>| value.as_deref() == previous;
    let changed = || io::Error::other(format!("ASB did not change a file that changed during this command: {file}"));
    if !same(contents(file)?) {
        return Err(changed());
    }
    let temp = format!("{file}.asb-{}", random_uuid());
    let result = (|| {
        let temporary = TemporaryFile::create(&temp, mode, |handle| handle.write_all(bytes))?;
        set_mode(temporary.path(), mode)?;
        if previous.is_none() {
            return uninterrupted(|| fs::hard_link(temporary.path(), file)).with_paths("link", temporary.path(), file);
        }
        if !same(contents(file)?) {
            return Err(changed());
        }
        temporary.rename_to(file)
    })();
    runtime_text::remove_file(&temp)?;
    result
}

#[cfg(test)]
mod package_helpers_tests {
    use super::*;

    #[test]
    fn contents_safe_parents_and_replace_match_baseline_rules() {
        let folder = tempfile::tempdir().unwrap();
        let at = |part: &str| crate::path::join(&[folder.path().to_str().unwrap(), part]);
        let text = |result: io::Result<()>| result.unwrap_err().to_string();
        let target = at("sub/unit.service");
        assert_eq!(contents(&target).unwrap(), None);
        safe_parents(&target).unwrap();

        fs::create_dir(at("sub")).unwrap();
        replace(&target, b"first", None, 0o644).unwrap();
        // A file that came in between stays.
        let changed = format!("ASB did not change a file that changed during this command: {target}");
        assert_eq!(text(replace(&target, b"second", None, 0o644)), changed);
        assert_eq!(contents(&target).unwrap().unwrap(), b"first");
        #[cfg(unix)]
        assert_eq!(mode(&fs::metadata(&target).unwrap()) & 0o777, 0o644);

        replace(&target, b"second", Some(b"first"), 0o600).unwrap();
        assert_eq!(text(replace(&target, b"third", Some(b"first"), 0o644)), changed);
        assert_eq!(contents(&target).unwrap().unwrap(), b"second");
        #[cfg(unix)]
        assert_eq!(mode(&fs::metadata(&target).unwrap()) & 0o777, 0o600);
        assert_eq!(crate::folder::read_dir_sorted(at("sub")).unwrap().len(), 1, "no temporary file stays");

        let refused = |file: &str| format!("ASB will not use a linked or non-file path: {file}");
        assert_eq!(text(contents(&at("sub")).map(drop)), refused(&at("sub")));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, at("link")).unwrap();
            std::os::unix::fs::symlink(at("sub"), at("linked")).unwrap();
            let pipe = (rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600));
            rustix::fs::mknodat(rustix::fs::CWD, at("pipe"), pipe.0, pipe.1, 0).unwrap();
            for file in [at("link"), at("pipe")] {
                assert_eq!(text(contents(&file).map(drop)), refused(&file));
            }
            let through = format!("ASB will not write through a linked or non-directory path: {}", at("linked"));
            assert_eq!(text(safe_parents(&at("linked/missing/file"))), through);
        }
    }
}
