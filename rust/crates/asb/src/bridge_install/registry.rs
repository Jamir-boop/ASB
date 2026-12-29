//! `asb bridge link-claude`: the profiles of Claude Code share one folder of live sessions, so that a session of one profile finds those of the others.
//! It moves files of the user, so each step is checked, and a failure puts all back.

use std::io;

use asb_core::platform::Platform;

/// The registry of a Claude home. `backup` is the original folder; `None` when it was already linked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkResult {
    pub home: String,
    pub registry: String,
    pub backup: Option<String>,
}

pub fn link_claude_registry(home: &str, shared_home: &str, platform: Platform) -> io::Result<LinkResult> {
    #[cfg(unix)]
    if !platform.is_windows() {
        return unix::link(home, shared_home, &unix::SystemCalls);
    }
    let _ = (home, shared_home, platform);
    Err(io::Error::other("Linking Claude session folders is not supported on Windows."))
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, File, FileType, Metadata, OpenOptions};
    use std::io::{self, Read as _, Write as _};
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::sync::LazyLock;

    use asb_core::data_cache::{StatSignature, stat_signature};
    use asb_core::folder::read_dir_sorted;
    use asb_core::js;
    use asb_core::path;
    use asb_core::platform::Platform;
    use asb_core::process::error_code;
    use asb_core::runtime_text::{SystemCall as _, uninterrupted};
    use asb_core::safe_file::{close_file, contents, open_no_follow, safe_parents};
    use indexmap::IndexMap;
    use regex::Regex;

    use super::super::skill::rename;
    use super::super::{absolute, info};
    use super::LinkResult;

    const MAX_KEY: f64 = 4096.0;
    const MAX_ROW: f64 = 256.0 * 1024.0;

    /// What the checks compare.
    #[derive(Clone, Copy, Debug)]
    pub(super) struct Entry {
        pub(super) signature: StatSignature,
        pub(super) file_type: FileType,
        pub(super) uid: u32,
        pub(super) mode: u32,
        pub(super) links: u64,
    }

    impl From<&Metadata> for Entry {
        fn from(info: &Metadata) -> Self {
            Self {
                signature: stat_signature(info),
                file_type: info.file_type(),
                uid: info.uid(),
                mode: info.mode(),
                links: info.nlink(),
            }
        }
    }

    impl Entry {
        fn is_same_file(&self, other: &Self) -> bool {
            self.signature.dev == other.signature.dev && self.signature.ino == other.signature.ino
        }

        fn is_own(&self) -> bool {
            self.uid == rustix::process::getuid().as_raw()
        }

        fn has_same_times(&self, other: &Self) -> bool {
            self.signature.mtime_ms == other.signature.mtime_ms && self.signature.ctime_ms == other.signature.ctime_ms
        }
    }

    fn is_same_file(left: Option<Entry>, right: Option<Entry>) -> bool {
        matches!((left, right), (Some(left), Some(right)) if left.is_same_file(&right))
    }

    struct RegistryFile {
        bytes: Vec<u8>,
        entry: Entry,
    }

    type Registry = IndexMap<String, RegistryFile>;

    /// The file calls of the link, so that a test can let each of them fail, or change a file behind its back.
    pub(super) trait FileCalls {
        fn entry(&self, file: &str) -> io::Result<Option<Entry>> {
            Ok(info(file)?.as_ref().map(Entry::from))
        }

        fn names(&self, directory: &str) -> io::Result<Vec<String>> {
            read_dir_sorted(directory)
        }

        fn open(&self, file: &str) -> io::Result<File> {
            open_no_follow(file, Platform::CURRENT)
        }

        fn create(&self, file: &str) -> io::Result<File> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true).mode(0o600).custom_flags(libc_no_follow());
            uninterrupted(|| options.open(file)).with_path("open", file)
        }

        fn write(&self, handle: &mut File, bytes: &[u8]) -> io::Result<()> {
            handle.write_all(bytes).with_call("write")
        }

        fn make_holder(&self, prefix: &str) -> io::Result<String> {
            crate::package::make_temporary_folder(prefix)
        }

        fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            rename(from, to)
        }

        fn symlink(&self, target: &str, link: &str) -> io::Result<()> {
            uninterrupted(|| std::os::unix::fs::symlink(target, link)).with_paths("symlink", target, link)
        }

        fn read_link(&self, link: &str) -> io::Result<String> {
            let target = uninterrupted(|| fs::read_link(link)).with_path("readlink", link)?;
            Ok(target.to_string_lossy().into_owned())
        }

        fn unlink(&self, file: &str) -> io::Result<()> {
            uninterrupted(|| fs::remove_file(file)).with_path("unlink", file)
        }

        fn remove_folder(&self, folder: &str) -> io::Result<()> {
            uninterrupted(|| fs::remove_dir(folder)).with_path("rmdir", folder)
        }
    }

    pub(super) struct SystemCalls;

    impl FileCalls for SystemCalls {}

    fn libc_no_follow() -> i32 {
        rustix::fs::OFlags::NOFOLLOW.bits().cast_signed()
    }

    fn refuse<T>(text: String) -> io::Result<T> {
        Err(io::Error::other(text))
    }

    fn check_directory(files: &dyn FileCalls, directory: &str, is_private: bool) -> io::Result<Entry> {
        let has_mode = |entry: &Entry| if is_private { entry.mode & 0o777 == 0o700 } else { entry.mode & 0o002 == 0 };
        match files.entry(directory)? {
            Some(entry) if entry.file_type.is_dir() && entry.is_own() && has_mode(&entry) => Ok(entry),
            _ => {
                let private = if is_private { "private (0700), " } else { "" };
                refuse(format!(
                    "Registry directory must be {private}owned by the current user, and not linked: {directory}"
                ))
            }
        }
    }

    fn check_parents(files: &dyn FileCalls, file: &str) -> io::Result<()> {
        safe_parents(file)?;
        let first = path::dirname(file);
        let mut directory = first;
        while directory != path::dirname(directory) {
            if let Some(entry) = files.entry(directory)? {
                let is_sticky_root = entry.uid == 0 && entry.mode & 0o1000 != 0;
                let others = if directory == first { 0o002 } else { 0o022 };
                if !(entry.uid == 0 || entry.is_own()) || (entry.mode & others != 0 && !is_sticky_root) {
                    return refuse(format!("Unsafe registry parent: {directory}"));
                }
            }
            directory = path::dirname(directory);
        }
        Ok(())
    }

    fn read_registry(files: &dyn FileCalls, directory: &str) -> io::Result<Registry> {
        static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[1-9][0-9]*\.[a-f0-9]{64}\.key$").unwrap());
        static ROW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[1-9][0-9]*\.json$").unwrap());
        check_directory(files, directory, true)?;
        let mut names = files.names(directory)?;
        names.sort_by(|a, b| js::utf16_compare(a, b));
        let mut registry = Registry::new();
        for name in names {
            let is_key = KEY.is_match(&name);
            let file = path::join(&[directory, &name]);
            if !is_key && !ROW.is_match(&name) {
                return refuse(format!("Unsupported registry entry: {file}"));
            }
            let mut handle = files.open(&file)?;
            let result = read_registry_file(files, &mut handle, &file, &name, is_key, directory);
            // The `finally` of the baseline: an error of the close takes the place of the first one.
            close_file(handle)?;
            registry.insert(name, result?);
        }
        Ok(registry)
    }

    fn read_registry_file(
        files: &dyn FileCalls,
        handle: &mut File,
        file: &str,
        name: &str,
        is_key: bool,
        directory: &str,
    ) -> io::Result<RegistryFile> {
        static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[a-f0-9]{32}$").unwrap());
        let stat =
            |handle: &File| uninterrupted(|| handle.metadata()).with_call("fstat").map(|info| Entry::from(&info));
        let entry = stat(handle)?;
        let (others, max) = if is_key { (0o077, MAX_KEY) } else { (0o002, MAX_ROW) };
        if !entry.file_type.is_file()
            || !entry.is_own()
            || entry.links != 1
            || entry.mode & others != 0
            || entry.signature.size > max
        {
            return refuse(format!("Unsafe registry file: {file}"));
        }
        let mut bytes = Vec::new();
        handle.read_to_end(&mut bytes).with_call("read")?;
        let after = stat(handle)?;
        if !is_same_file(Some(entry), files.entry(file)?)
            || entry.signature.size != after.signature.size
            || !entry.has_same_times(&after)
        {
            return refuse(format!("Registry changed during setup: {directory}"));
        }
        let Ok(row) = js::parse(&String::from_utf8_lossy(&bytes)) else {
            return refuse(format!("Invalid registry JSON: {file}"));
        };
        let is_good = if is_key {
            TOKEN.is_match(&js::try_string_of(&row["peerToken"]).map_err(io::Error::other)?)
        } else {
            const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
            let pid = row["pid"].as_f64().filter(|pid| pid.fract() == 0.0 && pid.abs() <= MAX_SAFE_INTEGER);
            pid.is_some_and(|pid| name == format!("{}.json", js::number_text(pid)))
        };
        if !is_good {
            return refuse(format!("Invalid registry entry: {file}"));
        }
        Ok(RegistryFile { bytes, entry })
    }

    fn is_same_registry(left: &Registry, right: &Registry) -> bool {
        let is_same = |(name, file): (&String, &RegistryFile)| {
            right.get(name).is_some_and(|other| {
                file.entry.is_same_file(&other.entry)
                    && file.entry.has_same_times(&other.entry)
                    && file.bytes == other.bytes
            })
        };
        left.len() == right.len() && left.iter().all(is_same)
    }

    /// The two registries, checked, before the first change.
    struct Link<'a> {
        files: &'a dyn FileCalls,
        home: &'a str,
        source: &'a str,
        target: &'a str,
        /// `None` for a folder that another program made between two looks: then it is a changed one.
        source_directory: Option<Entry>,
        target_directory: Entry,
        original: Registry,
    }

    /// What the link did until a failure.
    #[derive(Default)]
    struct Done {
        copied: IndexMap<String, Entry>,
        holder: Option<String>,
        backup: String,
        is_moved: bool,
        link: Option<Entry>,
    }

    pub(super) fn link(home: &str, shared_home: &str, files: &dyn FileCalls) -> io::Result<LinkResult> {
        let (home, shared_home) = (absolute(home)?, absolute(shared_home)?);
        let (source, target) = (path::join(&[&home, "sessions"]), path::join(&[&shared_home, "sessions"]));
        let is_inside =
            |inner: &str, outer: &str| inner.strip_prefix(outer).is_some_and(|rest| rest.starts_with(path::SEP));
        if source == target || is_inside(&source, &target) || is_inside(&target, &source) {
            return refuse("Registry paths must be separate and must not contain each other.".into());
        }
        for file in [&source, &target] {
            check_parents(files, file)?;
        }
        for directory in [&home, &shared_home] {
            check_directory(files, directory, false)?;
        }
        let target_directory = check_directory(files, &target, true)?;
        let source_directory = files.entry(&source)?;
        if let Some(link) = source_directory.filter(|entry| entry.file_type.is_symlink()) {
            if !link.is_own() || path::resolve(&home, &[&files.read_link(&source)?]) != target {
                return refuse(format!("Registry link has another target: {source}"));
            }
            read_registry(files, &target)?;
            return Ok(LinkResult { home, registry: target, backup: None });
        }
        check_directory(files, &source, true)?;
        let original = read_registry(files, &source)?;
        let destination = read_registry(files, &target)?;
        for (name, file) in &original {
            if destination.get(name).is_some_and(|other| other.bytes != file.bytes) {
                return refuse(format!("Conflicting registry file: {name}"));
            }
        }
        let link =
            Link { files, home: &home, source: &source, target: &target, source_directory, target_directory, original };
        let mut done = Done::default();
        if let Err(error) = link.make(&destination, &mut done) {
            let retained: String = link.undo(done)?.iter().map(|text| format!(" {text}")).collect();
            return refuse(format!("{error}{retained}"));
        }
        Ok(LinkResult { backup: Some(done.backup), home, registry: target })
    }

    impl Link<'_> {
        fn make(&self, destination: &Registry, done: &mut Done) -> io::Result<()> {
            let Self { files, home, source, target, source_directory, target_directory, original } = self;
            let target_is_same =
                || Ok::<_, io::Error>(target_directory.is_same_file(&check_directory(*files, target, true)?));
            for (name, file) in original.iter().filter(|(name, _)| !destination.contains_key(*name)) {
                let mut handle = files.create(&path::join(&[target, name]))?;
                let written = (|| {
                    let info = uninterrupted(|| handle.metadata()).with_call("fstat")?;
                    done.copied.insert(name.clone(), Entry::from(&info));
                    files.write(&mut handle, &file.bytes)
                })();
                close_file(handle)?;
                written?;
            }
            if !is_same_registry(original, &read_registry(*files, source)?) {
                return refuse(format!("Registry changed during setup: {source}"));
            }
            if !is_same_file(*source_directory, files.entry(source)?) || !target_is_same()? {
                return refuse("Registry directory changed during setup.".into());
            }
            let holder = files.make_holder(&path::join(&[home, ".asb-bridge-sessions-"]))?;
            done.backup = path::join(&[&holder, "sessions"]);
            done.holder = Some(holder);
            let backup = &done.backup;
            files.rename(source, backup)?;
            done.is_moved = true;
            let backup_is_same = || Ok::<_, io::Error>(is_same_registry(original, &read_registry(*files, backup)?));
            let backup_changed = || refuse(format!("Registry changed during setup: {backup}"));
            if !is_same_file(*source_directory, files.entry(backup)?) || !backup_is_same()? {
                return backup_changed();
            }
            let merged = read_registry(*files, target)?;
            if original.iter().any(|(name, file)| merged.get(name).is_none_or(|other| other.bytes != file.bytes)) {
                return refuse(format!("Shared registry changed during setup: {target}"));
            }
            files.symlink(target, source)?;
            done.link = files.entry(source)?;
            if !backup_is_same()? {
                return backup_changed();
            }
            if !done.link.is_some_and(|link| link.file_type.is_symlink())
                || !is_same_file(done.link, files.entry(source)?)
                || files.read_link(source)? != **target
                || !target_is_same()?
            {
                return refuse("Registry link changed during setup.".into());
            }
            Ok(())
        }

        /// Puts all back. The result names what stays, because another program changed it.
        fn undo(&self, mut done: Done) -> io::Result<Vec<String>> {
            let Self { files, target, target_directory, .. } = self;
            let mut retained = Vec::new();
            if done.is_moved {
                match self.move_back(&done) {
                    Ok(()) => done.is_moved = false,
                    Err(_) => retained.push(format!("Original registry backup kept at {}.", done.backup)),
                }
            }
            // The baseline does not catch an error of this look at the target, and gives it in place of the first one.
            if !done.is_moved && is_same_file(Some(*target_directory), files.entry(target)?) {
                for (name, entry) in &done.copied {
                    let file = path::join(&[target, name]);
                    match self.remove_copy(&file, *entry, &self.original[name].bytes) {
                        Err(error) if error_code(&error) != "ENOENT" => {
                            retained.push(format!("Shared registry file kept at {file}."));
                        }
                        _ => {}
                    }
                }
            }
            if let Some(holder) = done.holder.filter(|_| !done.is_moved)
                && files.remove_folder(&holder).is_err()
            {
                retained.push(format!("Backup folder kept at {holder}."));
            }
            Ok(retained)
        }

        fn move_back(&self, done: &Done) -> io::Result<()> {
            let Self { files, source, target, .. } = self;
            let is_link = |entry: Option<Entry>| entry.is_some_and(|entry| entry.file_type.is_symlink());
            if done.link.is_some()
                && is_same_file(done.link, files.entry(source)?)
                && is_link(files.entry(source)?)
                && files.read_link(source)? == **target
            {
                files.unlink(source)?;
            }
            if files.entry(source)?.is_some() {
                return refuse("The source path was created by another process.".into());
            }
            if !is_same_file(self.source_directory, files.entry(&done.backup)?) {
                return refuse("The backup directory changed.".into());
            }
            files.rename(&done.backup, source)
        }

        fn remove_copy(&self, file: &str, entry: Entry, bytes: &[u8]) -> io::Result<()> {
            let is_same = || Ok::<_, io::Error>(is_same_file(Some(entry), self.files.entry(file)?));
            if !is_same()? || contents(file)?.as_deref() != Some(bytes) || !is_same()? {
                return refuse("Copied file changed.".into());
            }
            self.files.unlink(file)
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::Cell;
    use std::fs::{self, File, Permissions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
    use std::path::Path;

    use asb_core::folder::read_dir_sorted;
    use asb_core::platform::Platform;
    use serde_json::{Value, json};

    use super::super::bridge_fixture::{FIXTURE, Hashes, Place, changes};
    use super::link_claude_registry;
    use super::unix::{Entry, FileCalls, SystemCalls, link};

    /// Does something just before the file call with this number: the fault `fail` is the call itself, the others are another program.
    struct Faulty<'a> {
        folder: &'a str,
        at: &'a Value,
        calls: Cell<usize>,
    }

    impl Faulty<'_> {
        fn count(&self) -> io::Result<()> {
            self.calls.set(self.calls.get() + 1);
            let at = |part: &str| format!("{}/{part}", self.folder);
            let make_private = |folder: String| fs::DirBuilder::new().mode(0o700).create(folder);
            let shared_row = at("shared/sessions/101.json");
            const CHANGED: &str = "{\"pid\":101,\"changed\":true}\n";
            match self.at[self.calls.get().to_string()].as_str() {
                Some("fail") => return Err(io::Error::other("Synthetic failure")),
                Some("sourceRow") => {
                    let holders = read_dir_sorted(at("claude")).unwrap().into_iter();
                    let holders = holders.filter(|name| name.starts_with(".asb-bridge-sessions-"));
                    let folders = holders.map(|name| format!("{name}/sessions")).chain(["sessions".into()]);
                    for file in folders.map(|folder| at(&format!("claude/{folder}/101.json"))) {
                        if Path::new(&file).exists() {
                            fs::write(file, CHANGED).unwrap();
                        }
                    }
                }
                Some("sharedCopy") if Path::new(&shared_row).exists() => fs::write(shared_row, CHANGED).unwrap(),
                Some("sharedNew") if !Path::new(&shared_row).exists() => {
                    let mut options = fs::OpenOptions::new();
                    let mut file = options.write(true).create_new(true).mode(0o600).open(shared_row).unwrap();
                    io::Write::write_all(&mut file, b"{\"pid\":101,\"other\":true}\n").unwrap();
                }
                Some("sourceFolder") => drop(make_private(at("claude/sessions"))),
                Some("sourceLink") if Path::new(&at("claude/sessions")).is_symlink() => {
                    // Not removed: ext4 gives the inode number of a removed link to the next folder.
                    fs::rename(at("claude/sessions"), format!("{}.link", self.folder)).unwrap();
                    make_private(at("claude/sessions")).unwrap();
                }
                Some("sharedMode") => {
                    fs::set_permissions(at("shared/sessions"), Permissions::from_mode(0o750)).unwrap();
                }
                Some("otherShared") if !Path::new(&at("moved")).exists() => {
                    fs::rename(at("shared/sessions"), at("moved")).unwrap();
                    make_private(at("shared/sessions")).unwrap();
                }
                _ => {}
            }
            Ok(())
        }
    }

    impl FileCalls for Faulty<'_> {
        fn entry(&self, file: &str) -> io::Result<Option<Entry>> {
            self.count().and_then(|()| SystemCalls.entry(file))
        }

        fn names(&self, directory: &str) -> io::Result<Vec<String>> {
            self.count().and_then(|()| SystemCalls.names(directory))
        }

        fn open(&self, file: &str) -> io::Result<File> {
            self.count().and_then(|()| SystemCalls.open(file))
        }

        fn create(&self, file: &str) -> io::Result<File> {
            self.count().and_then(|()| SystemCalls.create(file))
        }

        fn write(&self, handle: &mut File, bytes: &[u8]) -> io::Result<()> {
            self.count().and_then(|()| SystemCalls.write(handle, bytes))
        }

        fn make_holder(&self, prefix: &str) -> io::Result<String> {
            self.count().and_then(|()| SystemCalls.make_holder(prefix))
        }

        fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            self.count().and_then(|()| SystemCalls.rename(from, to))
        }

        fn symlink(&self, target: &str, link: &str) -> io::Result<()> {
            self.count().and_then(|()| SystemCalls.symlink(target, link))
        }

        fn read_link(&self, link: &str) -> io::Result<String> {
            self.count().and_then(|()| SystemCalls.read_link(link))
        }

        fn unlink(&self, file: &str) -> io::Result<()> {
            self.count().and_then(|()| SystemCalls.unlink(file))
        }

        fn remove_folder(&self, folder: &str) -> io::Result<()> {
            self.count().and_then(|()| SystemCalls.remove_folder(folder))
        }
    }

    /// Each fault of each step, compared with 1.26.0: the text, the number of file calls, and all files after it.
    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "ASB checks each parent folder, and the fixture counts the calls for a folder in /tmp"
    )]
    fn a_link_and_its_way_back_do_what_1_26_0_did() {
        rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
        let temporary = tempfile::tempdir().unwrap();
        let private = json!({ "<D>": "private", "<D>/claude": "private", "<D>/shared": "private", "<D>/shared/sessions": "private" });
        for (index, case) in FIXTURE["links"].as_array().unwrap().iter().enumerate() {
            let folder = temporary.path().join(index.to_string()).to_str().unwrap().to_owned();
            let place = Place { folder: folder.clone(), root: "/package".into(), copies: String::new() };
            place.write_state(&private);
            let files = case.get("files").unwrap_or(&FIXTURE["linkState"]);
            if files.get("<D>/claude/sessions").is_none() {
                place.write_state(&json!({ "<D>/claude/sessions": "private" }));
            }
            place.write_state(files);
            for mode in case["modes"].as_array().into_iter().flatten() {
                let bits = Permissions::from_mode(mode[1].as_u64().unwrap() as u32);
                fs::set_permissions(place.fill(mode[0].as_str().unwrap()), bits).unwrap();
            }
            let mut hashes = Hashes::new();
            let before = place.snapshot(&mut hashes);
            let usual = json!(["<D>/claude", "<D>/shared"]);
            let args = case.get("args").unwrap_or(&usual);
            let [home, shared_home] = [0, 1].map(|index| place.fill(args[index].as_str().unwrap()));
            let calls = Faulty { folder: &folder, at: &case["at"], calls: Cell::new(0) };
            let result = link(&home, &shared_home, &calls);
            let error = result.as_ref().err().map(|error| place.placeholders(&error.to_string()));
            let result = result.ok().map(|result| {
                let is_linked = result.backup.is_some();
                let shown = |text: String| place.placeholders(&text);
                let backup = result.backup.map(shown);
                json!({ "home": shown(result.home), "registry": shown(result.registry), "backup": backup, "linked": is_linked })
            });
            let tree = changes(&before, &place.snapshot(&mut hashes));
            let found = json!({ "calls": calls.calls.get(), "error": error, "result": result, "tree": tree });
            let wanted = json!({ "calls": case["calls"], "error": case["error"], "result": case["result"], "tree": case["tree"] });
            assert_eq!(found, wanted, "link {index}: {} {}", case["at"], case["files"]);
            fs::remove_dir_all(folder).unwrap();
        }
    }

    #[test]
    fn claude_registry_linking_refuses_a_foreign_owner() {
        struct OtherOwner(String);
        impl FileCalls for OtherOwner {
            fn entry(&self, file: &str) -> io::Result<Option<Entry>> {
                let add = u32::from(file == self.0);
                Ok(SystemCalls.entry(file)?.map(|entry| Entry { uid: entry.uid + add, ..entry }))
            }
        }
        let temporary = tempfile::tempdir().unwrap();
        let place =
            Place { folder: temporary.path().to_str().unwrap().into(), root: "/package".into(), copies: String::new() };
        place.write_state(&json!({ "<D>/claude/sessions": "private", "<D>/shared/sessions": "private" }));
        for folder in ["<D>/claude", "<D>/shared"] {
            fs::set_permissions(place.fill(folder), Permissions::from_mode(0o700)).unwrap();
        }
        let before = place.snapshot(&mut Hashes::new());
        let calls = OtherOwner(place.fill("<D>/shared/sessions"));
        let error = link(&place.fill("<D>/claude"), &place.fill("<D>/shared"), &calls).unwrap_err().to_string();
        assert!(error.contains("owned by the current user"), "{error}");
        assert_eq!(before, place.snapshot(&mut Hashes::new()));
    }

    #[test]
    fn linking_claude_session_folders_is_refused_on_windows() {
        let error = link_claude_registry(r"C:\a", r"C:\b", Platform::Windows).unwrap_err().to_string();
        assert_eq!(error, "Linking Claude session folders is not supported on Windows.");
    }
}
