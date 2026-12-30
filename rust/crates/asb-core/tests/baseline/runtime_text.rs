//! File calls on a disk that fails or interrupts, with the tables of `fixtures/runtime-text.json`.

use std::io::Write as _;
use std::sync::LazyLock;

use asb_core::js;
use asb_core::runtime_text as runtime;
use serde_json::Value;

static TABLES: LazyLock<Value> = LazyLock::new(|| js::parse(include_str!("../fixtures/runtime-text.json")).unwrap());

fn rows(table: &str) -> &'static [Value] {
    let rows = TABLES[table].as_array().unwrap();
    assert!(!rows.is_empty(), "{table}");
    rows
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// More reads make Linux read far past the range from the disk.
#[test]
fn a_range_of_a_file_comes_with_one_read() {
    let mut file = tempfile::tempfile().unwrap();
    let data: Vec<u8> = (0..300_000_u32).map(|number| number as u8).collect();
    file.write_all(&data).unwrap();
    // The reads of this thread. A look at them has its own reads.
    let reads = || {
        let text = std::fs::read_to_string("/proc/thread-self/io").unwrap();
        text.lines().find_map(|line| line.strip_prefix("syscr: ")).unwrap().parse::<u64>().unwrap()
    };
    let (first, second) = (reads(), reads());
    let range = runtime::read_range(&file, 1000, 200_000).unwrap();
    assert_eq!(reads() - second, second - first + 1);
    assert!(range == data[1000..201_000]);
    assert!(runtime::read_range(&file, 299_990, 50).unwrap() == data[299_990..]);
    assert!(runtime::read_range(&file, 300_000, 50).unwrap().is_empty());
}

/// `in_own_process` with a library that takes the place of some calls of the system. A Rust build always has `cc`.
fn with_library(test: &str, source: &str) -> Option<()> {
    let folder = tempfile::tempdir().unwrap();
    let [source_file, library] = ["library.c", "library.so"].map(|name| crate::support::at(&folder, name));
    if std::env::var_os("LD_PRELOAD").is_none() {
        std::fs::write(&source_file, source).unwrap();
        let options = asb_core::process::RunOptions::default();
        asb_core::process::run_command("cc", &["-shared", "-fPIC", "-o", &library, &source_file], &options).unwrap();
    }
    crate::support::in_own_process(test, &[("LD_PRELOAD", &library)])
}

/// `with_library` for a disk that interrupts the first call of a kind, or that changes a file during its read: the words in the name of a folder
/// `state-...` say which one.
pub fn with_interrupts(test: &str) -> Option<()> {
    with_library(test, str(&rows("interruptLibrary")[0][0]))
}

/// `with_library` for a disk that interrupts the first delete and the first rename of each path.
pub fn with_each_change_interrupted(test: &str) -> Option<()> {
    const LIBRARY: &str = r#"#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>
static int is_first(const char *call, const char *path) {
  static char seen[1 << 20];
  char entry[5000];
  snprintf(entry, sizeof entry, "%s %s\n", call, path);
  if (strstr(seen, entry)) return 0;
  strcat(seen, entry);
  errno = EINTR;
  return 1;
}
int unlink(const char *path) { return is_first("unlink", path) ? -1 : syscall(SYS_unlinkat, AT_FDCWD, path, 0); }
int rename(const char *from, const char *to) {
  return is_first("rename", from) ? -1 : syscall(SYS_renameat2, AT_FDCWD, from, AT_FDCWD, to, 0);
}
"#;
    with_library(test, LIBRARY)
}

/// Fails with every row whose text differs.
fn compare(table: &str, results: impl IntoIterator<Item = (Value, Value, Value)>) {
    let results: Vec<_> = results.into_iter().collect();
    let failures: Vec<String> = results
        .iter()
        .filter(|(_, got, wanted)| got != wanted)
        .map(|(row, got, wanted)| format!("{row}\n  got    {got}\n  wanted {wanted}"))
        .collect();
    let shown = failures[..failures.len().min(20)].join("\n");
    assert!(failures.is_empty(), "{table}: {} of {} differ\n{shown}", failures.len(), results.len());
}

mod system {
    use std::fs;
    use std::io;
    use std::time::Duration;

    use asb_core::js;
    use asb_core::platform::Platform;
    use asb_core::runtime_text::{self as runtime, SystemCall as _};
    use asb_core::unix_socket;
    use asb_core::{folder, safe_file};
    use serde_json::json;

    use super::{compare, rows, str, with_interrupts, with_library};

    /// The operations of `diskFaults` and `interrupts`
    fn write_or_remove(operation: &str, file: &str) -> io::Result<()> {
        let value = json!({ "n": 1 });
        match operation {
            "atomic" => safe_file::write_atomic(file, js::stringify(&value).as_bytes(), 0o600),
            "private" => safe_file::write_private_json(file, &value, Platform::Linux),
            "remove" => runtime::remove_file(file),
            "target" => {
                let before = fs::symlink_metadata(file).ok();
                let result = safe_file::write_target(file, before.as_ref(), &value.into(), |_| Ok(()));
                result.map_err(|error| match error {
                    safe_file::WriteTargetError::Io(error) => error,
                    error => panic!("{error}"),
                })
            }
            other => panic!("{other}"),
        }
    }

    /// NFS, SMB, and FUSE can report a full disk only at the close of a file, and they can refuse only its delete. The old file then stays.
    #[test]
    fn a_disk_that_fails_at_the_close_or_at_the_delete_gives_an_error() {
        let name = "runtime_text::system::a_disk_that_fails_at_the_close_or_at_the_delete_gives_an_error";
        if with_library(name, str(&rows("diskLibrary")[0][0])).is_none() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let without_hex = |text: &str| match text.split_once("settings.json.") {
            Some((start, end)) if end.ends_with(".tmp") => {
                format!("{start}settings.json.<hex>{}", &end[12..])
            }
            _ => text.to_owned(),
        };
        let results = rows("diskFaults").iter().map(|row| {
            let [operation, state] = [&row[0], &row[2]].map(str);
            let place = crate::support::at(&folder, &format!("{operation}-{}-{state}", row[1]));
            let file = format!("{place}/settings.json");
            safe_file::create_private_dir(&place).unwrap();
            let is_old = row[1] == true;
            if is_old {
                fs::write(&file, "{}").unwrap();
            }
            let error = write_or_remove(operation, &file).is_err();
            let names = folder::read_dir_sorted(&place).unwrap();
            let files: Vec<_> = names
                .iter()
                .map(|name| [without_hex(name), fs::read_to_string(format!("{place}/{name}")).unwrap()])
                .collect();
            (row.clone(), json!([error, files]), json!([row[3], row[4]]))
        });
        compare("diskFaults", results);
    }

    /// FUSE and NFS can answer EINTR. Each write and delete then calls again.
    #[test]
    fn a_write_or_a_delete_that_the_disk_interrupts_goes_on() {
        if with_interrupts("runtime_text::system::a_write_or_a_delete_that_the_disk_interrupts_goes_on").is_none() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let results = rows("interrupts").iter().map(|row| {
            let [operation, call] = [&row[0], &row[2]].map(str);
            let place = crate::support::at(&folder, &format!("{operation}-{}/state-eintr-{call}", row[1]));
            let file = format!("{place}/settings.json");
            safe_file::create_private_dir(&place).unwrap();
            if row[1] == true {
                fs::write(&file, "{}").unwrap();
            }
            let error = write_or_remove(operation, &file).is_err();
            let names = folder::read_dir_sorted(&place).unwrap();
            let files = names.iter().map(|name| json!([name, fs::read_to_string(format!("{place}/{name}")).unwrap()]));
            (row.clone(), json!([error, files.collect::<Vec<_>>()]), json!([row[3], row[4]]))
        });
        compare("interrupts", results);
    }

    /// `connect` of std waits here with no limit.
    #[test]
    fn a_socket_with_a_full_queue_is_an_error_at_once() {
        use rustix::net::{AddressFamily, SocketAddrUnix, SocketType, bind, listen, socket};
        let folder = crate::support::short_folder();
        let path = folder.path().join("socket").to_str().unwrap().to_owned();
        let server = socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
        bind(&server, &SocketAddrUnix::new(&path).unwrap()).unwrap();
        listen(&server, 1).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let place = path.clone();
        std::thread::spawn(move || {
            let mut open = Vec::new();
            let error = loop {
                match unix_socket::connect(&place) {
                    Ok(stream) => open.push(stream),
                    Err(error) => break error,
                }
            };
            let _ = sender.send((open.len(), error));
        });
        let (count, error) = receiver.recv_timeout(Duration::from_secs(20)).expect("the connect waits");
        assert_eq!((count, error.kind()), (2, io::ErrorKind::WouldBlock));
    }

    #[test]
    fn a_file_above_the_limits_is_an_error_and_takes_no_memory() {
        let name = "runtime_text::system::a_file_above_the_limits_is_an_error_and_takes_no_memory";
        if crate::support::in_own_process(name, &[]).is_none() {
            return;
        }
        crate::support::limit_memory(3 << 30);
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len((2 << 30) + 1).unwrap();
        // The size of a device is 0.
        for path in [file.path(), "/dev/zero".as_ref()] {
            assert_eq!(runtime::read_text(path).unwrap_err().kind(), io::ErrorKind::FileTooLarge);
            assert_eq!(runtime::read_file(path).unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        }
        // A file of the system also has the size 0.
        assert!(runtime::read_text("/proc/self/status").unwrap().starts_with("Name:"));
        for path in ["/made-up/none", "/dev"] {
            let error = runtime::read_text(path).unwrap_err().to_string();
            assert!(error.contains(path), "{error}");
        }
        fs::write(file.path(), [b"a".repeat(512 * 1024 - 1), "é".into(), b"\xff\xc3".into()].concat()).unwrap();
        assert!(runtime::read_text(file.path()).unwrap().ends_with("aé\u{fffd}\u{fffd}"));
    }

    #[test]
    fn an_error_names_the_call_and_the_file_and_keeps_its_kind_and_number() {
        let raw = || Err::<(), _>(io::Error::from_raw_os_error(13));
        for (error, text) in [
            (raw().with_call("write"), "write: "),
            (raw().with_path("open", "/x/a"), "open /x/a: "),
            (raw().with_paths("rename", "/x/a", "/x/b").with_path("open", "/x/c"), "rename /x/a -> /x/b: "),
        ] {
            let error = error.unwrap_err();
            assert!(error.to_string().starts_with(text), "{error}");
            assert_eq!((error.kind(), runtime::os_number(&error)), (io::ErrorKind::PermissionDenied, Some(13)));
        }
    }

    #[test]
    fn a_path_is_missing_also_behind_a_file_and_in_a_link_loop() {
        let folder = tempfile::tempdir().unwrap();
        let [file, link] = ["file", "link"].map(|name| crate::support::at(&folder, name));
        fs::write(&file, "").unwrap();
        std::os::unix::fs::symlink(&link, &link).unwrap();
        for path in [format!("{file}/x"), link, format!("{file}-none")] {
            assert!(runtime::is_missing_path(&runtime::read_text(&path).unwrap_err()), "{path}");
        }
        assert!(!runtime::is_missing_path(&runtime::read_text(folder.path()).unwrap_err()));
    }

    #[test]
    fn a_delete_takes_a_missing_file_and_no_folder() {
        let folder = tempfile::tempdir().unwrap();
        let [file, empty] = ["file", "empty"].map(|name| crate::support::at(&folder, name));
        fs::write(&file, "").unwrap();
        fs::create_dir(&empty).unwrap();
        runtime::remove_known_file(&file).unwrap();
        runtime::remove_file(&file).unwrap();
        assert_eq!(runtime::remove_known_file(&file).unwrap_err().kind(), io::ErrorKind::NotFound);
        runtime::remove_file(&empty).unwrap_err();
        assert!(fs::exists(&empty).unwrap());
    }
}
