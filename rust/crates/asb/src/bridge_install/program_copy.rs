//! The private copy of `asb` that agy, mcode, and Pi start. An update or an uninstall of the ASB package takes its programs away, but these apps keep
//! the path in their own files, so the copy is outside the package, and outside the folders that a reinstall of one app writes again.
//!
//! `~/.local/share/asb-bridge/bin/<version>-<first 12 of the SHA-256>/asb`: one copy for all apps. `entries.json` next to it names the files that start
//! a copy, because an app can have several profiles, and the environment names only one of them. It also has the copy that `agy mcp add` got.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use asb_bridge::version::VERSION;
use asb_core::folder::{is_file, read_dir_entries, read_dir_sorted};
use asb_core::js;
use asb_core::machine_update::sha256_hex;
use asb_core::path;
use asb_core::platform::{Env, Platform, env_text};
use asb_core::process::error_code;
use asb_core::program;
use asb_core::runtime_text::{read_file, remove_file, uninterrupted};
use asb_core::safe_file::{contents, create_dir, create_private_dir, mode, owned, set_mode, write_atomic};
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::{Value, json};

use super::{BridgeOptions, agy, info, mcode, pi};

const ENTRIES: &str = "entries.json";
const PROGRAM: &str = if cfg!(windows) { "asb.exe" } else { "asb" };
/// The static program of a Linux package. It also starts after a change of the system libraries, so the copy is made of it when it is there.
const STATIC_PROGRAM: &str = "bin/asb-musl";

/// The program in memory, with the place of its copy.
pub(super) struct ProgramCopy {
    bytes: Vec<u8>,
    folder: String,
    file: String,
}

/// What `entries.json` has.
#[derive(Default, PartialEq)]
struct Entries {
    files: IndexSet<String>,
    /// The bundle of agy with the name of its copy. Only agy knows the file that it writes the entry in, so this copy stays as long as the bundle.
    given: IndexMap<String, String>,
}

pub(super) fn local_app_data(env: &Env, home: &str) -> String {
    match env_text(env, "LOCALAPPDATA") {
        folder if path::is_absolute(folder) => folder.to_owned(),
        _ => path::join(&[home, "AppData", "Local"]),
    }
}

/// The folder of all copies, next to the folders of agy and mcode: `bridge/dist/{agy,mcode}.js` look for it there. As these folders it does not follow
/// `XDG_DATA_HOME`, because a session can have another value than the command that installs.
fn copies_folder(options: &BridgeOptions) -> io::Result<String> {
    let is_windows = options.platform.is_windows();
    let variable = env_text(options.env, if is_windows { "USERPROFILE" } else { "HOME" });
    let own_home = || if path::is_absolute(variable) { Ok(variable.to_owned()) } else { options.os_home() };
    let home = super::absolute(&options.given_home().map_or_else(own_home, Ok)?)?;
    if is_windows {
        return Ok(path::join(&[&local_app_data(options.env, &home), "asb", "asb-bridge", "bin"]));
    }
    Ok(path::join(&[&home, ".local/share/asb-bridge/bin"]))
}

impl ProgramCopy {
    /// Reads the program and checks the folders, and changes nothing.
    pub(super) fn read(options: &BridgeOptions) -> io::Result<Self> {
        let source = match options.program {
            Some(program) => program.to_owned(),
            None => {
                let program = path::join(&[&options.root()?, STATIC_PROGRAM]);
                if is_file(&program) { program } else { program::own_program()?.to_string_lossy().into_owned() }
            }
        };
        let bytes = read_file(&source)?;
        let copies = copies_folder(options)?;
        check_folders(&copies)?;
        let folder = path::join(&[&copies, &format!("{}-{}", *VERSION, &sha256_hex(&bytes)[..12])]);
        let file = path::join(&[&folder, PROGRAM]);
        Ok(Self { bytes, folder, file })
    }

    pub(super) fn file(&self) -> &str {
        &self.file
    }

    /// Puts the copy in its place, before `config_file` starts it. The list of these files comes first: a copy without one never goes.
    /// `bundle`: the app writes the entry itself, with this argument.
    pub(super) fn write_for(&self, config_file: &str, bundle: Option<&str>) -> io::Result<()> {
        let copies = path::dirname(&self.folder);
        create_dir(path::dirname(copies), 0o777)?;
        make_own_folder(copies)?;
        // A damaged list stays as it is, because only it knows the profiles that the environment does not name. No copy goes any more then.
        let old = if has_copy(copies)? { None } else { Some(Entries::default()) };
        if let Some(mut entries) = read_entries(copies).or(old) {
            let name = path::basename(&self.folder);
            let is_new_file = entries.files.insert(config_file.to_owned());
            let is_new_copy = bundle.is_some_and(|bundle| {
                entries.given.insert(bundle.to_owned(), name.to_owned()).is_none_or(|old| old != name)
            });
            if is_new_file || is_new_copy {
                write_entries(copies, &entries)?;
            }
        }
        make_own_folder(&self.folder)?;
        let is_good = contents(&self.file).is_ok_and(|bytes| bytes.as_ref() == Some(&self.bytes));
        if !is_good {
            write_atomic(&self.file, &self.bytes, 0o700)?;
        }
        set_mode(&self.file, 0o700)
    }
}

fn linked_folder(folder: &str) -> io::Error {
    io::Error::other(format!("ASB will not write through a linked or non-directory path: {folder}"))
}

fn make_own_folder(folder: &str) -> io::Result<()> {
    if info(folder)?.is_none() {
        create_private_dir(folder)?;
    }
    match info(folder)? {
        Some(info) if info.is_dir() && owned(&info, Platform::CURRENT) => {
            if cfg!(unix) && mode(&info) & 0o777 != 0o700 { set_mode(folder, 0o700) } else { Ok(()) }
        }
        _ => Err(linked_folder(folder)),
    }
}

/// The folders of ASB are no links. The data folder can be one: the user selects it.
fn check_folders(copies: &str) -> io::Result<()> {
    for folder in [path::dirname(copies), copies] {
        if info(folder)?.is_some_and(|info| !info.is_dir()) {
            return Err(linked_folder(folder));
        }
    }
    Ok(())
}

/// The folders with the name of a copy. All else in the folder is not of ASB.
fn copy_names(copies: &str) -> io::Result<Vec<String>> {
    static COPY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+[0-9A-Za-z.+-]*-[0-9a-f]{12}$").unwrap());
    let entries = read_dir_entries(copies)?.into_iter();
    Ok(entries.filter(|entry| entry.file_type.is_dir() && COPY.is_match(&entry.name)).map(|entry| entry.name).collect())
}

/// A folder with the name of a copy can have only files of the user.
fn has_copy(copies: &str) -> io::Result<bool> {
    for name in copy_names(copies)? {
        if info(&path::join(&[copies, &name, PROGRAM]))?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `None` for a missing or damaged list.
fn read_entries(copies: &str) -> Option<Entries> {
    let bytes = contents(&path::join(&[copies, ENTRIES])).ok()??;
    let value = js::parse(std::str::from_utf8(&bytes).ok()?).ok()?;
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let given = value.get("given")?.as_object()?.iter();
    Some(Entries {
        files: value.get("files")?.as_array()?.iter().map(text).collect::<Option<_>>()?,
        given: given.map(|(bundle, name)| Some((bundle.clone(), text(name)?))).collect::<Option<_>>()?,
    })
}

fn write_entries(copies: &str, entries: &Entries) -> io::Result<()> {
    let files: Vec<_> = entries.files.iter().collect();
    let given: serde_json::Map<_, _> =
        entries.given.iter().map(|(bundle, name)| (bundle.clone(), json!(name))).collect();
    let text = format!("{}\n", js::stringify_pretty(&json!({ "schema": 1, "files": files, "given": given })));
    write_atomic(path::join(&[copies, ENTRIES]), text.as_bytes(), 0o600)
}

/// Only one command at a time installs or deletes a copy: an app names its copy some time after `write_for`, and `agy mcp add` can need seconds.
/// The lock ends with the file. `None`: a missing folder, a file system without locks, or a command that keeps the lock too long. An install works
/// without it, and no copy goes.
// shortcut: NFS has no lock for a folder, so there no copy goes. Use a file for the lock when a user has this.
pub(super) fn lock_copies(options: &BridgeOptions, is_install: bool) -> Option<File> {
    const LONGEST_WAIT: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 15_000 });
    let copies = copies_folder(options).ok()?;
    check_folders(&copies).ok()?;
    let folder = path::dirname(&copies);
    if is_install {
        create_dir(folder, 0o777).ok()?;
    }
    let deadline = Instant::now() + LONGEST_WAIT;
    loop {
        match try_lock(folder) {
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            lock => return lock.ok(),
        }
    }
}

/// `WouldBlock` when another command has it. The folder itself has the lock, so that no file of it stays.
#[cfg(unix)]
fn try_lock(folder: &str) -> io::Result<File> {
    let folder = uninterrupted(|| File::open(folder))?;
    uninterrupted(|| folder.try_lock().map_err(io::Error::from))?;
    Ok(folder)
}

/// Windows has no lock for a folder: a file there that only one process can open, and that goes when this process closes it or ends.
#[cfg(windows)]
fn try_lock(folder: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
    let mut options = File::options();
    options.write(true).create(true).truncate(false).share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    options.open(path::join(&[folder, "bin.lock"])).map_err(|error| {
        match error.raw_os_error().map(i32::cast_unsigned) {
            // The second one is a file that goes at this moment.
            Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED) => ErrorKind::WouldBlock.into(),
            _ => error,
        }
    })
}

/// After an install or an uninstall: deletes each copy that no app uses and no process runs, and all of them when no app uses one. An error leaves a file and stops nothing: the change of the app is done.
pub(super) fn remove_unused_copies(options: &BridgeOptions, _lock: &File) {
    let _ = remove_unused(options);
}

fn remove_unused(options: &BridgeOptions) -> io::Result<()> {
    let copies = &copies_folder(options)?;
    let Some(entries) = read_entries(copies) else { return Ok(()) };
    let names = copy_names(copies)?;
    let (mut kept, mut used) = (Entries::default(), IndexSet::new());
    for (bundle, name) in &entries.given {
        if read_app_file(bundle)?.is_some() {
            kept.given.insert(bundle.clone(), name.clone());
            used.insert(name);
        }
    }
    let own_files = [agy::config_file(options)?, mcode::config_file(options)?, pi::config_file(options)?];
    for file in entries.files.iter().cloned().chain(own_files) {
        let Some(bytes) = read_app_file(&file)? else { continue };
        // The name of a copy has no character that JSON writes in another way.
        let text = String::from_utf8_lossy(&bytes);
        let named: Vec<_> = names.iter().filter(|name| text.contains(name.as_str())).collect();
        if !named.is_empty() {
            kept.files.insert(file);
        }
        used.extend(named);
    }
    if kept != entries {
        write_entries(copies, &kept)?;
    }
    // A receiver ends about one second after its app folder is gone, so the last uninstall does not look for it.
    let is_last = kept == Entries::default();
    let running = if is_last { Vec::new() } else { running_programs(options.proc_root) };
    // `/proc` has the path without links.
    let real = uninterrupted(|| std::fs::canonicalize(copies))?;
    for name in names.iter().filter(|name| !used.contains(name)) {
        if !running.iter().any(|program| program.starts_with(real.join(name))) {
            // Windows does not delete a program that runs, so there an error is the sign of a used copy.
            let _ = remove_copy(&path::join(&[copies, name]), is_last);
        }
    }
    if is_last && !has_copy(copies)? {
        remove_file(path::join(&[copies, ENTRIES]))?;
        // A file of the user keeps the folder.
        uninterrupted(|| std::fs::remove_dir(copies))?;
    }
    Ok(())
}

/// `None` for a missing file. An error stops the look for old copies: a file that ASB cannot read can name each of them.
fn read_app_file(file: &str) -> io::Result<Option<Vec<u8>>> {
    match uninterrupted(|| std::fs::metadata(file)) {
        Ok(info) if info.is_file() => read_file(file).map(Some),
        // The read of a pipe has no end.
        Ok(_) => Err(io::Error::other(format!("ASB will not use a non-file path: {file}"))),
        Err(error) if matches!(error_code(&error).as_str(), "ENOENT" | "ENOTDIR") => Ok(None),
        Err(error) => Err(error),
    }
}

/// The program files of the running processes, as Linux shows them. Other systems have no `/proc`.
fn running_programs(proc_root: &str) -> Vec<PathBuf> {
    let processes = read_dir_sorted(proc_root).unwrap_or_default();
    let program = |pid: String| uninterrupted(|| std::fs::read_link(path::join(&[proc_root, &pid, "exe"]))).ok();
    processes.into_iter().filter(|name| name.bytes().all(|byte| byte.is_ascii_digit())).filter_map(program).collect()
}

/// `waits`: Windows keeps the program of a receiver until it ends, about one second after its app folder is gone.
fn remove_copy(folder: &str, waits: bool) -> io::Result<()> {
    let mut result = remove_copy_files(folder);
    if cfg!(windows) && waits {
        for _ in 0..12 {
            if !result.as_ref().is_err_and(|error| error.kind() != ErrorKind::DirectoryNotEmpty) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            result = remove_copy_files(folder);
        }
    }
    result
}

/// The program and what a stopped `write_atomic` left of it. A file of the user keeps the folder.
fn remove_copy_files(folder: &str) -> io::Result<()> {
    static TEMPORARY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^{}\.[0-9a-f]{{12}}\.tmp$", regex::escape(PROGRAM))).unwrap());
    for name in read_dir_sorted(folder)? {
        if name == PROGRAM || TEMPORARY.is_match(&name) {
            remove_file(path::join(&[folder, &name]))?;
        }
    }
    uninterrupted(|| std::fs::remove_dir(folder))
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
    use std::path::Path;

    use tempfile::TempDir;

    use super::*;

    struct Home {
        _folder: TempDir,
        env: Env,
    }

    impl Home {
        fn new() -> Self {
            let folder = tempfile::tempdir().unwrap();
            let env = Env::from_iter([("HOME".to_owned(), folder.path().to_str().unwrap().to_owned())]);
            fs::create_dir(folder.path().join("proc")).unwrap();
            Self { _folder: folder, env }
        }

        fn at(&self, file: &str) -> String {
            path::join(&[&self.env["HOME"], file])
        }

        /// A copy of a program with this text, and the options of a command that uses it.
        fn with<T>(&self, program: &str, work: impl FnOnce(&BridgeOptions) -> T) -> T {
            let (file, proc_root) = (self.at("program"), self.at("proc"));
            fs::write(&file, program).unwrap();
            work(&BridgeOptions { program: Some(&file), proc_root: &proc_root, ..BridgeOptions::new(&self.env) })
        }

        /// What an install does: the copy, the entry of the app, and the look for old copies.
        fn install(&self, program: &str, config: &str) -> String {
            self.with(program, |options| {
                let copy = ProgramCopy::read(options).unwrap();
                let lock = lock_copies(options, true).unwrap();
                copy.write_for(&self.at(config), None).unwrap();
                fs::write(self.at(config), json!({ "command": copy.file() }).to_string()).unwrap();
                remove_unused_copies(options, &lock);
                copy.file().to_owned()
            })
        }

        fn clean(&self) {
            self.with("", |options| {
                if let Some(lock) = lock_copies(options, false) {
                    remove_unused_copies(options, &lock);
                }
            });
        }

        fn copies(&self) -> Vec<String> {
            let mut names = read_dir_sorted(self.at(".local/share/asb-bridge/bin")).unwrap_or_default();
            names.retain(|name| name != ENTRIES);
            names
        }
    }

    fn mode_of(file: &str) -> u32 {
        fs::metadata(file).unwrap().mode() & 0o777
    }

    #[test]
    fn the_copy_is_private_and_is_written_once_for_the_same_program() {
        let home = Home::new();
        let file = home.install("one", "mcp.json");
        let name = format!("{}-{}", *VERSION, &sha256_hex(b"one")[..12]);
        assert_eq!(file, home.at(&format!(".local/share/asb-bridge/bin/{name}/asb")));
        assert_eq!(fs::read(&file).unwrap(), b"one");
        let folder = path::dirname(&file);
        for private in [&*file, folder, path::dirname(folder)] {
            assert_eq!(mode_of(private), 0o700, "{private}");
        }
        assert_eq!(mode_of(&home.at(".local/share/asb-bridge/bin/entries.json")), 0o600);

        let first = fs::metadata(&file).unwrap().ino();
        // Another app shares it.
        assert_eq!(home.install("one", "pi.json"), file);
        assert_eq!(fs::metadata(&file).unwrap().ino(), first);
        assert_eq!(home.copies(), [&*name]);

        // A damaged copy and too open modes are put right.
        fs::write(&file, "changed").unwrap();
        for open in [&*file, folder, path::dirname(folder)] {
            fs::set_permissions(open, Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(home.install("one", "mcp.json"), file);
        assert_eq!(fs::read(&file).unwrap(), b"one");
        for private in [&*file, folder, path::dirname(folder)] {
            assert_eq!(mode_of(private), 0o700, "{private}");
        }
    }

    #[test]
    fn an_old_copy_stays_while_an_entry_or_a_process_uses_it() {
        let home = Home::new();
        let old = home.install("old", "mcp.json");
        home.install("old", "pi.json");
        // The other app still starts the old one. It can be of a profile that the environment does not name.
        let new = home.install("new", "mcp.json");
        assert_eq!(home.copies().len(), 2);

        // A process of the old copy runs, and its entry is gone. The system shows a deleted file this way.
        fs::create_dir(home.at("proc/7")).unwrap();
        symlink(&old, home.at("proc/7/exe")).unwrap();
        home.install("new", "pi.json");
        assert_eq!(home.copies().len(), 2);
        fs::remove_file(home.at("proc/7/exe")).unwrap();
        symlink(format!("{new} (deleted)"), home.at("proc/7/exe")).unwrap();
        home.clean();
        assert!(!Path::new(&old).exists() && Path::new(&new).exists());
        assert_eq!(home.copies().len(), 1);
    }

    #[test]
    fn a_running_program_is_found_when_the_data_folder_is_a_link() {
        let home = Home::new();
        fs::create_dir_all(home.at("disk/share")).unwrap();
        fs::create_dir(home.at(".local")).unwrap();
        symlink(home.at("disk/share"), home.at(".local/share")).unwrap();
        let old = home.install("old", "mcp.json");
        fs::create_dir(home.at("proc/7")).unwrap();
        // The system shows the real path.
        symlink(fs::canonicalize(&old).unwrap(), home.at("proc/7/exe")).unwrap();
        let new = home.install("new", "mcp.json");
        assert!(Path::new(&old).exists() && Path::new(&new).exists());
        fs::remove_file(home.at("proc/7/exe")).unwrap();
        home.clean();
        assert!(!Path::new(&old).exists() && Path::new(&new).exists());
    }

    #[test]
    fn a_command_waits_for_the_lock_only_for_some_time() {
        let home = Home::new();
        let copy = home.install("one", "mcp.json");
        fs::remove_file(home.at("mcp.json")).unwrap();
        home.with("two", |options| {
            let other = lock_copies(options, true).unwrap();
            assert!(lock_copies(options, false).is_none());
            // Without the lock an install works, and no copy goes.
            home.clean();
            ProgramCopy::read(options).unwrap().write_for("/x", None).unwrap();
            assert_eq!(home.copies().len(), 2);
            drop(other);
        });
        home.clean();
        assert!(!Path::new(&copy).exists() && home.copies().is_empty());
    }

    #[test]
    fn only_a_folder_with_the_name_of_a_copy_goes() {
        let home = Home::new();
        let bin = home.at(".local/share/asb-bridge/bin");
        for file in [
            "my-tool",
            "tools-0123456789ab",
            "tools/x",
            "1.0.0-0123456789AB/x",
            "backup-202612281230/asb",
            "1.0.0-old/asb",
        ] {
            let file = format!("{bin}/{file}");
            fs::create_dir_all(path::dirname(&file)).unwrap();
            fs::write(file, "mine").unwrap();
        }
        let before = home.copies();
        home.clean();
        assert_eq!(home.copies(), before);
        home.install("one", "mcp.json");
        assert_eq!(home.copies().len(), before.len() + 1);
        fs::remove_file(home.at("mcp.json")).unwrap();
        home.clean();
        assert_eq!(read_dir_sorted(&bin).unwrap(), before);
    }

    #[test]
    fn a_file_of_the_user_in_the_folder_of_a_copy_stays() {
        let home = Home::new();
        let bin = home.at(".local/share/asb-bridge/bin");
        let own = format!("{bin}/0.0.1-0123456789ab/notes.txt");
        fs::create_dir_all(path::dirname(&own)).unwrap();
        fs::write(&own, "mine").unwrap();
        for _ in 0..2 {
            let old = home.install("old", "mcp.json");
            let notes = format!("{}/notes.txt", path::dirname(&old));
            fs::write(&notes, "mine").unwrap();
            // A stopped command left this one.
            fs::write(format!("{old}.0123456789ab.tmp"), "ol").unwrap();
            let new = home.install("new", "mcp.json");
            assert!(!Path::new(&old).exists() && Path::new(&new).exists());
            assert_eq!(read_dir_sorted(path::dirname(&notes)).unwrap(), ["notes.txt"]);
            fs::remove_file(home.at("mcp.json")).unwrap();
            home.clean();
            let names = [path::basename(path::dirname(&own)), path::basename(path::dirname(&old))];
            assert_eq!(read_dir_sorted(&bin).unwrap(), names);
            assert!([&own, &notes].iter().all(|file| fs::read(file).unwrap() == b"mine"));
        }
    }

    #[test]
    fn no_copy_goes_with_a_damaged_list() {
        for damage in [
            "",
            "{\"schema\":1,\"fil",
            "\0\0\0\0",
            "{}",
            "null",
            "[]",
            r#"{"files":"x"}"#,
            r#"{"files":[5]}"#,
            r#"{"files":[]}"#,
            r#"{"files":[],"given":{"/agy.js":5}}"#,
        ] {
            let home = Home::new();
            let old = home.install("old", "mcp.json");
            home.install("old", "pi.json");
            let list = home.at(".local/share/asb-bridge/bin/entries.json");
            fs::write(&list, damage).unwrap();
            // The other app is not in the environment of this one.
            let new = home.install("new", "pi.json");
            home.clean();
            assert!(Path::new(&old).exists() && Path::new(&new).exists(), "{damage}");
            assert_eq!(fs::read_to_string(&list).unwrap(), damage);
        }
        // With no copy there is nothing to lose: a new list.
        let home = Home::new();
        let bin = home.at(".local/share/asb-bridge/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(format!("{bin}/entries.json"), "{").unwrap();
        home.install("one", "mcp.json");
        fs::remove_file(home.at("mcp.json")).unwrap();
        home.clean();
        assert!(!Path::new(&bin).exists());
    }

    #[test]
    fn the_folder_goes_with_the_last_entry_and_other_folders_of_asb_stay() {
        let home = Home::new();
        let copy = home.install("one", "mcp.json");
        home.install("one", "pi.json");
        fs::create_dir(home.at(".local/share/asb-bridge/agy")).unwrap();
        fs::remove_file(home.at("pi.json")).unwrap();
        home.clean();
        assert!(Path::new(&copy).exists());
        let entries = fs::read_to_string(home.at(".local/share/asb-bridge/bin/entries.json")).unwrap();
        assert!(entries.contains("/mcp.json") && !entries.contains("/pi.json"), "{entries}");

        // A file that ASB cannot read can name each copy.
        fs::remove_file(home.at("mcp.json")).unwrap();
        fs::create_dir(home.at("mcp.json")).unwrap();
        home.clean();
        assert!(Path::new(&copy).exists());

        // The user, or an uninstall, took the entry away.
        fs::remove_dir(home.at("mcp.json")).unwrap();
        fs::write(home.at("mcp.json"), r#"{"command":"bun"}"#).unwrap();
        home.clean();
        assert_eq!(read_dir_sorted(home.at(".local/share/asb-bridge")).unwrap(), ["agy"]);
        home.clean();
    }

    #[test]
    fn a_linked_folder_and_a_missing_program_are_refused() {
        let home = Home::new();
        fs::create_dir_all(home.at(".local/share/asb-bridge")).unwrap();
        fs::create_dir(home.at("elsewhere")).unwrap();
        let folder = home.at(".local/share/asb-bridge/bin");
        symlink(home.at("elsewhere"), &folder).unwrap();
        let refused = |folder: &str| {
            home.with("one", |options| {
                assert!(lock_copies(options, true).is_none());
                let error = ProgramCopy::read(options).err().unwrap().to_string();
                assert_eq!(error, format!("ASB will not write through a linked or non-directory path: {folder}"));
            });
        };
        refused(&folder);
        assert!(read_dir_sorted(home.at("elsewhere")).unwrap().is_empty());
        fs::remove_dir_all(home.at(".local/share/asb-bridge")).unwrap();
        symlink(home.at("elsewhere"), home.at(".local/share/asb-bridge")).unwrap();
        refused(&home.at(".local/share/asb-bridge"));
        assert!(read_dir_sorted(home.at("elsewhere")).unwrap().is_empty());

        let missing = home.at("missing");
        let options = BridgeOptions { program: Some(&missing), ..BridgeOptions::new(&home.env) };
        let error = ProgramCopy::read(&options).err().unwrap().to_string();
        assert_eq!(error, format!("ENOENT: no such file or directory, open '{missing}'"));
    }

    #[test]
    fn the_static_program_of_the_package_comes_first() {
        let home = Home::new();
        fs::create_dir(home.at("bin")).unwrap();
        fs::write(home.at("bin/asb-musl"), "static").unwrap();
        let options = BridgeOptions { source_root: Some(&home.env["HOME"]), ..BridgeOptions::new(&home.env) };
        assert_eq!(ProgramCopy::read(&options).unwrap().bytes, b"static");
    }

    #[test]
    fn the_folder_is_next_to_the_ones_of_agy_and_mcode() {
        let home = Home::new();
        let folder = |platform, name: &str, value: &str| {
            let mut env = home.env.clone();
            env.insert("USERPROFILE".into(), env["HOME"].clone());
            env.insert(name.into(), value.into());
            copies_folder(&BridgeOptions { platform, ..BridgeOptions::new(&env) }).unwrap()
        };
        assert_eq!(folder(Platform::Linux, "XDG_DATA_HOME", "/data"), home.at(".local/share/asb-bridge/bin"));
        assert_eq!(folder(Platform::Windows, "LOCALAPPDATA", "/local"), "/local/asb/asb-bridge/bin");
        assert_eq!(folder(Platform::Windows, "LOCALAPPDATA", ""), home.at("AppData/Local/asb/asb-bridge/bin"));
    }
}
