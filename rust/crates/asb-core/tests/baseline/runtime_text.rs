//! No baseline test. The error texts of Node.js and Bun against `fixtures/runtime-text.json`.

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
    use asb_core::process::error_code;
    use asb_core::runtime_text::{self as runtime, bun};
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
            "removeSync" => runtime::remove_file_sync(file),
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
    fn a_disk_that_fails_at_the_close_or_at_the_delete_gives_the_error_of_node() {
        let name = "runtime_text::system::a_disk_that_fails_at_the_close_or_at_the_delete_gives_the_error_of_node";
        if with_library(name, str(&rows("diskLibrary")[0][0])).is_none() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let without_hex = |text: &str| match text.split_once("settings.json.") {
            Some((start, end)) if end.ends_with(".tmp") || end.ends_with(".tmp'") => {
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
            let error = write_or_remove(operation, &file).err();
            let error = error.map(|error| [error_code(&error), without_hex(&error.to_string().replace(&place, "<f>"))]);
            let names = folder::read_dir_sorted(&place).unwrap();
            let files: Vec<_> = names
                .iter()
                .map(|name| [without_hex(name), fs::read_to_string(format!("{place}/{name}")).unwrap()])
                .collect();
            (row.clone(), json!([error, files]), json!([row[3], row[4]]))
        });
        compare("diskFaults", results);
    }

    /// FUSE and NFS can answer EINTR. libuv then calls again, and so does the port in each write and delete.
    #[test]
    fn a_write_or_a_delete_that_the_disk_interrupts_goes_on_as_in_node() {
        if with_interrupts("runtime_text::system::a_write_or_a_delete_that_the_disk_interrupts_goes_on_as_in_node")
            .is_none()
        {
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
            let error = write_or_remove(operation, &file).err();
            let error = error.map(|error| [error_code(&error), error.to_string().replace(&place, "<f>")]);
            let names = folder::read_dir_sorted(&place).unwrap();
            let files = names.iter().map(|name| json!([name, fs::read_to_string(format!("{place}/{name}")).unwrap()]));
            (row.clone(), json!([error, files.collect::<Vec<_>>()]), json!([row[3], row[4]]))
        });
        compare("interrupts", results);
    }

    /// Files that grow during the read, and disks that give a part of a file, an error in the middle, or EINTR.
    #[test]
    fn a_read_ends_where_the_read_of_node_ends() {
        if with_interrupts("runtime_text::system::a_read_ends_where_the_read_of_node_ends").is_none() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let summary = |text: String| {
            let length = js::utf16_len(&text);
            json!(format!("{length} {}", js::utf16_slice(&text, length.saturating_sub(3) as isize, None)))
        };
        let results = rows("reads").iter().map(|row| {
            let [operation, state] = [&row[0], &row[1]].map(str);
            let size = row[2].as_u64().unwrap() as usize;
            let place = crate::support::at(&folder, &format!("{operation}-{size}/state-{state}"));
            fs::create_dir_all(&place).unwrap();
            let file = format!("{place}/file");
            fs::write(&file, &"xé".repeat(size / 3 + 1).as_bytes()[..size]).unwrap();
            let text = match operation {
                "text" => runtime::read_text(&file),
                "handle" => runtime::read_text_of(fs::File::open(&file).unwrap()),
                _ => runtime::read_file(&file).map(|bytes| bytes.into_iter().map(char::from).collect()),
            };
            fs::remove_file(&file).unwrap();
            let got = text.map_or_else(|error| json!([error_code(&error), error.to_string()]), summary);
            (row.clone(), got, row[3].clone())
        });
        compare("reads", results);
    }

    /// The reads that have the limits and the errors of `readFile`: one that the disk interrupts gives nothing.
    #[test]
    fn a_private_json_file_with_an_interrupted_read_has_no_value() {
        if with_interrupts("runtime_text::system::a_private_json_file_with_an_interrupted_read_has_no_value").is_none()
        {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let file = crate::support::at(&folder, "state-eintr-read/a.json");
        safe_file::write_private_json(&file, &json!({ "a": 1 }), Platform::Linux).unwrap();
        assert_eq!(safe_file::read_private_json(&file, Platform::Linux), None);
        assert_eq!(safe_file::read_private_json(&file, Platform::Linux), Some(json!({ "a": 1 })));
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
            let _ = sender.send((open.len(), error, bun::connect(&place).unwrap_err()));
        });
        let (count, in_node, in_bun) = receiver.recv_timeout(Duration::from_secs(20)).expect("the connect waits");
        assert_eq!((count, error_code(&in_node).as_str()), (2, "EAGAIN"));
        assert_eq!(runtime::connect_message(&in_node, &path), format!("connect EAGAIN {path}"));
        assert_eq!(bun::connect_message(&in_bun, &path), format!("connect ECONNREFUSED {path}"));
    }

    /// Condition C-16. The results are the ones of `readFile` of `node:fs/promises`; for the bytes of `/dev/zero`, Node.js has none.
    #[test]
    fn a_file_above_the_limits_of_node_is_an_error_and_takes_no_memory() {
        let name = "runtime_text::system::a_file_above_the_limits_of_node_is_an_error_and_takes_no_memory";
        if crate::support::in_own_process(name, &[]).is_none() {
            return;
        }
        crate::support::limit_memory(3 << 30);
        const TOO_LONG: &str = "Invalid string length";
        let file = tempfile::NamedTempFile::new().unwrap();
        let too_large = "File size (2147483648) is greater than 2 GiB";
        for (size, text) in [(0, None), (0x1fff_ffe8, None), (0x1fff_ffe9, Some(TOO_LONG)), (1 << 31, Some(too_large))]
        {
            file.as_file().set_len(size).unwrap();
            let result = runtime::read_text(file.path());
            assert_eq!(result.as_ref().err().map(ToString::to_string).as_deref(), text, "{size}");
            assert!(result.is_err() || result.is_ok_and(|text| text.len() as u64 == size));
        }
        let error = runtime::read_file(file.path()).unwrap_err();
        assert_eq!((error.to_string().as_str(), error_code(&error).as_str()), (too_large, "ERR_FS_FILE_TOO_LARGE"));
        for error in [runtime::read_text("/dev/zero").unwrap_err(), runtime::read_file("/dev/zero").unwrap_err()] {
            assert_eq!((error.to_string().as_str(), error_code(&error).as_str()), (TOO_LONG, ""));
        }
        // A file of the system has the size 0. The rest has the texts of the table `files`.
        assert!(runtime::read_text("/proc/self/status").unwrap().starts_with("Name:"));
        assert_eq!(
            runtime::read_file("/proc/self/comm").unwrap(),
            runtime::read_text("/proc/self/comm").unwrap().into_bytes()
        );
        for path in ["/made-up/none", "/dev"] {
            let [text, bytes] = [runtime::read_text(path).err(), runtime::read_file(path).err()];
            assert_eq!(text.unwrap().to_string(), bytes.unwrap().to_string());
        }
        file.as_file().set_len(0).unwrap();
        fs::write(file.path(), [b"a".repeat(512 * 1024 - 1), "é".into(), b"\xff\xc3".into()].concat()).unwrap();
        assert!(runtime::read_text(file.path()).unwrap().ends_with("aé\u{fffd}\u{fffd}"));
    }
}
