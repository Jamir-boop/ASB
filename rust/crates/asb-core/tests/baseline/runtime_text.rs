//! No baseline test. The error texts of Node.js and Bun against `fixtures/runtime-text.json`, which `fixtures/make-runtime-text.mjs` made
//! with real faults.

use std::io;
#[cfg(target_os = "linux")]
use std::io::Write as _;
use std::sync::LazyLock;

use asb_core::process::error_code;
use asb_core::runtime_text::{self as runtime, FixedError, SystemCall, SystemError, bun};
use asb_core::{js, sqlite};
use serde_json::Value;

static TABLES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/runtime-text.json");
    let file = std::env::var("ASB_RUNTIME_TEXT").unwrap_or_else(|_| default.into());
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
});

fn rows(table: &str) -> &'static [Value] {
    let rows = TABLES[table].as_array().unwrap();
    assert!(!rows.is_empty(), "{table}");
    rows
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// More reads make Linux read far past the range from the disk.
#[cfg(target_os = "linux")]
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

/// A folder in the place of a file: it opens on Windows too, as Node.js does it, and the read fails.
#[test]
fn a_folder_in_the_place_of_a_file_is_an_error_of_the_read() {
    let folder = tempfile::tempdir().unwrap();
    let results = [runtime::read_text(folder.path()).map(drop), runtime::read_file(folder.path()).map(drop)];
    for error in results.map(Result::unwrap_err) {
        assert_eq!(error_code(&error), "EISDIR");
        assert_eq!(error.to_string(), "EISDIR: illegal operation on a directory, read");
    }
}

/// `in_own_process` with a library that takes the place of some calls of the system. A Rust build always has `cc`.
#[cfg(target_os = "linux")]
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
/// `state-...` say which one (see `fixtures/make-runtime-text.mjs`).
#[cfg(target_os = "linux")]
pub fn with_interrupts(test: &str) -> Option<()> {
    with_library(test, str(&rows("interruptLibrary")[0][0]))
}

/// `with_library` for a disk that interrupts the first delete and the first rename of each path.
#[cfg(target_os = "linux")]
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

#[test]
fn a_bad_json_text_has_the_error_of_v8_and_of_java_script_core() {
    assert!(rows("json").len() > 400);
    let error = |text: &str| js::parse(text).err();
    let v8 = rows("json").iter().map(|row| {
        let got = error(str(&row[0])).map(|error| error.to_string());
        (row[0].clone(), got.into(), row[1].clone())
    });
    compare("V8", v8);
    let bun = rows("json").iter().map(|row| {
        let got = error(str(&row[0])).map(|_| bun::json_message(str(&row[0])));
        (row[0].clone(), got.into(), row[2].clone())
    });
    compare("JavaScriptCore", bun);
    compare(
        "replies",
        rows("replies")
            .iter()
            .map(|row| (row[0].clone(), bun::reply_json_message(str(&row[0])).into(), row[1].clone())),
    );
    assert_eq!(error("[1,\"é😀\"\n x").unwrap().position, 10);
    // The text below the depth limit, and the lossless form, have the same errors.
    let deep = format!("{}{{\"a\" 1}}", "[".repeat(1500));
    assert_eq!(
        error(&deep).unwrap().to_string(),
        "Expected ':' after property name in JSON at position 1505 (line 1 column 1506)"
    );
    assert!(bun::json_message(&"[".repeat(200_000)).ends_with("Unexpected EOF"));
    let blocks = rows("uncaught").iter().map(|row| {
        let error = error(str(&row[0])).unwrap();
        (row[0].clone(), format!("{}SyntaxError: {error}", error.source_block(str(&row[0]))).into(), row[1].clone())
    });
    compare("uncaught", blocks);
    for row in rows("json") {
        let text = str(&row[0]);
        assert_eq!(js::parse_lossless(text).err(), error(text), "{text}");
    }
}

/// The text of each number of the system, also of one that libuv does not name.
#[cfg(target_os = "linux")]
#[test]
fn each_system_error_has_the_text_of_libuv() {
    let texts: Vec<(&str, &str)> = rows("systemTexts").iter().map(|row| (str(&row[0]), str(&row[1]))).collect();
    let mut named = 0;
    for number in 1..140 {
        let error = io::Error::from_raw_os_error(number);
        let code = error_code(&error);
        let text = texts.iter().find(|(name, _)| *name == code).map_or(code.as_str(), |(_, text)| text);
        named += usize::from(text != code);
        let got = Err::<(), _>(error).with_path("open", "/x").unwrap_err();
        assert_eq!(got.to_string(), format!("{code}: {text}, open '/x'"));
        assert_eq!((error_code(&got), got.kind()), (code, io::Error::from_raw_os_error(number).kind()));
    }
    assert!(named > 65, "{named}");
    let other = Err::<(), _>(io::Error::from_raw_os_error(122)).with_call("write").unwrap_err();
    assert_eq!(other.to_string(), "Unknown system error -122: Unknown system error -122, write");
}

#[test]
fn a_described_error_keeps_its_first_text() {
    let missing = || Err::<(), _>(io::Error::from(io::ErrorKind::NotFound));
    let error = missing().with_path("open", "/a").with_path("scandir", "/b").with_call("read").unwrap_err();
    assert_eq!(error.to_string(), "ENOENT: no such file or directory, open '/a'");
    let inner = error.get_ref().and_then(|error| error.downcast_ref::<SystemError>()).unwrap();
    assert_eq!((inner.call, inner.path.as_deref(), inner.errno), ("open", Some("/a"), None));
    let own = Err::<(), _>(io::Error::other("A text of ASB.")).with_path("open", "/a").unwrap_err();
    assert_eq!(own.to_string(), "A text of ASB.");
    let cwd = missing().with_call("uv_cwd").unwrap_err();
    assert_eq!(
        cwd.to_string(),
        "ENOENT: process.cwd failed with error no such file or directory, the current working directory was likely removed without changing the working directory, uv_cwd"
    );
}

#[test]
fn a_lost_connection_has_the_text_of_node() {
    let reset = io::Error::from(io::ErrorKind::ConnectionReset);
    for row in rows("requests") {
        let (code, message) = (str(&row[1]), str(&row[2]));
        let fixed = |error: FixedError| assert_eq!((error.code, error.message), (code, message), "{row}");
        match str(&row[0]) {
            "hang up" | "cut head" => fixed(runtime::SOCKET_HANG_UP),
            "cut body" => fixed(runtime::REPLY_ABORTED),
            "no http" => fixed(runtime::NOT_HTTP),
            "handshake" => fixed(runtime::CLOSED_IN_HANDSHAKE),
            "time limit" => fixed(runtime::ABORTED),
            "reset" => {
                assert_eq!((error_code(&reset).as_str(), runtime::call_message(&reset, "read")), (code, message.into()))
            }
            other => panic!("{other}"),
        }
    }
    for (row, error) in rows("bunFetch").iter().zip([bun::FETCH_REFUSED, bun::FETCH_CLOSED, bun::TIMED_OUT]) {
        assert_eq!((error.code, error.message), (str(&row[1]), str(&row[2])), "{row}");
    }
    for row in rows("bunKill") {
        assert_eq!(bun::kill_message(str(&row[0])), str(&row[1]));
    }
}

/// `ENOTFOUND` and `EAI_AGAIN` need a name service, so the texts of glibc and musl stand here.
#[test]
fn a_host_name_without_an_address_has_the_text_of_node() {
    for (text, code) in [
        ("failed to lookup address information: Name or service not known", "ENOTFOUND"),
        ("failed to lookup address information: No address associated with hostname", "ENOTFOUND"),
        ("failed to lookup address information: Name does not resolve", "ENOTFOUND"),
        ("failed to lookup address information: Temporary failure in name resolution", "EAI_AGAIN"),
        ("failed to lookup address information: Try again", "EAI_AGAIN"),
        ("failed to lookup address information: Non-recoverable failure in name resolution", "EAI_FAIL"),
    ] {
        let error = io::Error::other(text);
        assert_eq!(runtime::lookup_message(&error, "made-up.example"), format!("getaddrinfo {code} made-up.example"));
    }
    let unknown = io::Error::other("failed to lookup address information: Name or service not known");
    let longest = format!("{}x", "x.".repeat(127));
    assert_eq!((longest.len(), runtime::lookup_code(&unknown, &longest)), (255, "ENOTFOUND".into()));
    // A fault of the system, not of the name service.
    #[cfg(target_os = "linux")]
    assert_eq!(
        runtime::lookup_message(&io::Error::from_raw_os_error(24), "made-up.example"),
        "getaddrinfo EMFILE made-up.example"
    );
    compare(
        "longHosts",
        rows("longHosts")
            .iter()
            .map(|row| (row[0].clone(), runtime::lookup_message(&unknown, str(&row[0])).into(), row[1].clone())),
    );
}

#[test]
fn a_database_error_has_the_text_of_node_sqlite() {
    let folder = tempfile::tempdir().unwrap();
    let at = |name: &str| folder.path().join(name);
    std::fs::create_dir(at("dir")).unwrap();
    std::fs::write(at("no-database"), "x".repeat(5000)).unwrap();
    let writer = rusqlite::Connection::open(at("db")).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT NOT NULL UNIQUE, c CHECK(c < 5));
             INSERT INTO t VALUES(1, 'x', 1), (2, 'y', -9007199254740993), (3, 'z', -9007199254740991)",
        )
        .unwrap();
    let results = rows("sqlite").iter().filter(|row| cfg!(unix) || row[0] != "dir").map(|row| {
        let locked = row[0] == "locked";
        if locked {
            writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        }
        let file = at(if locked { "db" } else { str(&row[0]) });
        let error = sqlite::query_sqlite_json(file, str(&row[1])).err();
        if locked {
            writer.execute_batch("COMMIT").unwrap();
        }
        (row.clone(), error.map(|error| runtime::sqlite_message(&error)).into(), row[2].clone())
    });
    compare("sqlite", results);
    // node:sqlite gives a number for the smallest integer.
    let smallest = sqlite::query_sqlite_json(at("db"), "SELECT -9223372036854775808 AS a").unwrap();
    assert_eq!(js::stringify(&Value::Object(smallest[0].0.clone())).as_str(), r#"{"a":-9223372036854776000}"#);
}

#[cfg(target_os = "linux")]
mod system {
    use std::fs;
    use std::io;
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::time::Duration;

    use asb_core::js;
    use asb_core::platform::{Platform, Runtime};
    use asb_core::process::{ErrorForm, Input, RunOptions, error_code, pid_error, run_command};
    use asb_core::runtime_text::{self as runtime, SystemCall, bun};
    use asb_core::unix_socket;
    use asb_core::{folder, path, platform_paths, safe_file};
    use serde_json::{Value, json};

    use super::{compare, rows, str, with_interrupts, with_library};

    /// The folder of `make-runtime-text.mjs`.
    fn made_up_folder() -> tempfile::TempDir {
        let folder = crate::support::short_folder();
        let at = |name: &str| folder.path().join(name);
        fs::create_dir_all(at("dir/sub")).unwrap();
        fs::create_dir(at("closed")).unwrap();
        for name in ["file", "private", "closed/file"] {
            fs::write(at(name), "x").unwrap();
        }
        fs::write(at("no-interpreter"), "#!/made-up/none\n").unwrap();
        symlink(at("loop"), at("loop")).unwrap();
        symlink(at("not-mounted"), at("dangling")).unwrap();
        symlink(at("file"), at("file-link")).unwrap();
        for (name, mode) in [("private", 0), ("no-interpreter", 0o755), ("closed", 0o500)] {
            safe_file::set_mode(at(name), mode).unwrap();
        }
        folder
    }

    /// The calls as the parts write them.
    fn call(name: &str, a: &str, b: &str) -> io::Result<()> {
        let create = |new: bool| fs::OpenOptions::new().write(true).create(true).create_new(new).truncate(!new).open(a);
        match name {
            "readFile" | "readFileSync" => runtime::read_file(a).map(drop),
            "openNoFollow" => safe_file::open_no_follow(a, Platform::Linux).map(drop),
            "readdir" | "readdirSync" => folder::read_dir_sorted(a).map(drop),
            "readdirRecursive" => folder::read_dir_recursive(a).map(drop),
            "stat" => asb_core::data_cache::path_signature(a).map(drop),
            "lstat" => fs::symlink_metadata(a).with_path("lstat", a).map(drop),
            "access" => rustix::fs::access(a, rustix::fs::Access::EXEC_OK).with_path("access", a),
            "readlink" => fs::read_link(a).with_path("readlink", a).map(drop),
            "mkdir" => fs::create_dir(a).with_path("mkdir", a),
            "mkdirRecursive" => safe_file::create_private_dir(a),
            "mkdirSyncRecursive" => safe_file::create_private_dir_sync(a),
            "rmdir" => fs::remove_dir(a).with_path("rmdir", a),
            "unlink" => fs::remove_file(a).with_path("unlink", a),
            "chmod" => safe_file::set_mode(a, 0o600),
            "rename" => fs::rename(a, b).with_paths("rename", a, b),
            "link" => fs::hard_link(a, b).with_paths("link", a, b),
            "symlink" => symlink(a, b).with_paths("symlink", a, b),
            "writeNew" => create(true).with_path("open", a).map(drop),
            "write" => {
                let mut file = create(false).with_path("open", a)?;
                io::Write::write_all(&mut file, b"x").with_call("write")
            }
            "rm" => runtime::remove_known_file(a),
            "rmForce" => runtime::remove_file(a),
            "rmSyncForce" => runtime::remove_file_sync(a),
            other => panic!("{other}"),
        }
    }

    /// The calls with another text in a Bridge process.
    fn bun_call(name: &str, a: &str, b: &str) -> io::Result<()> {
        match name {
            "mkdirRecursive" | "mkdirSyncRecursive" => bun::create_private_dir(a),
            "rmForce" | "rmSyncForce" => bun::remove_file_sync(a, true),
            "rmSync" => bun::remove_file_sync(a, false),
            "realpathSync" => fs::canonicalize(a).with_path("lstat", a).map(drop),
            _ => call(name, a, b),
        }
    }

    /// Compares the texts of one column and the codes two columns later, without the calls that no code makes there.
    fn file_table(column: usize, unused: &[&str], call: fn(&str, &str, &str) -> io::Result<()>) {
        if rustix::process::getuid().is_root() {
            return;
        }
        let folder = made_up_folder();
        let root = folder.path().to_str().unwrap();
        let results = rows("files").iter().filter(|row| !unused.contains(&str(&row[0]))).map(|row| {
            let at = |index: usize| row[1][index].as_str().unwrap_or("").replace("<d>", root);
            let error = call(str(&row[0]), &at(0), &at(1)).err();
            let code = error.as_ref().map(error_code);
            let text = error.map(|error| error.to_string().replace(root, "<d>"));
            (row.clone(), json!([text, code]), json!([row[column], row[column + 2]]))
        });
        compare("files", results);
        safe_file::set_mode(folder.path().join("closed"), 0o700).unwrap();
    }

    /// The code and the text for the number of a row.
    fn described_mkdir(row: &Value) -> Value {
        let error = io::Error::from_raw_os_error(row[0].as_i64().unwrap() as i32);
        let error = Err::<(), _>(error).with_path("mkdir", "/made-up").unwrap_err();
        json!([error_code(&error), error.to_string()])
    }

    /// `write_target` makes the only copy of a file, and it opens the source first.
    #[test]
    fn a_file_error_has_the_text_of_node() {
        file_table(2, &["copyNew", "rmSync", "realpathSync"], call);
        for row in rows("errorNumbers") {
            assert_eq!(described_mkdir(row), row[1]);
        }
    }

    #[test]
    fn a_file_error_of_the_bridge_has_the_text_of_bun() {
        use crate::support::in_own_process;
        if in_own_process("runtime_text::system::a_file_error_of_the_bridge_has_the_text_of_bun", &[]).is_none() {
            return;
        }
        asb_core::program::start(Runtime::Bun);
        file_table(3, &["copyNew", "readdirRecursive", "rm"], bun_call);
        // Bun has no room for a longer path, and it cuts a longer text.
        let results = rows("bunLongPaths").iter().map(|row| {
            let (name, unit, size) =
                (str(&row[0]), str(&row[1]), row[2].as_u64().unwrap() as usize - "/made-up/".len());
            let path = format!("/made-up/{}{}", unit.repeat(size / unit.len()), "w".repeat(size % unit.len()));
            let error = match name {
                "rename to" => bun_call("rename", "/made-up", &path),
                name => bun_call(name, &path, "/made-up"),
            };
            let got = error.err().map(|error| {
                let text = error.to_string();
                let part = |start, end| js::utf16_slice(&text, start, end).into_owned();
                json!([error_code(&error), js::utf16_len(&text), part(0, Some(60)), part(-9, None)])
            });
            (row.clone(), got.into(), row[3].clone())
        });
        compare("bunLongPaths", results);
        for row in rows("errorNumbers") {
            assert_eq!(described_mkdir(row), row[2]);
        }
    }

    /// The sizes are the bytes of the file name, or of the whole path with a name of 100 bytes.
    #[test]
    fn a_private_file_with_a_long_name_has_the_error_of_the_baseline() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_str().unwrap();
        let results = rows("privateFiles").iter().map(|row| {
            let size = row[1].as_u64().unwrap() as usize;
            let file = if row[0] == "name" {
                format!("{root}/private/{}", "n".repeat(size))
            } else {
                let rest = size - 101 - root.len();
                let count = rest / 100 - 1;
                let first = "d".repeat(rest - count * 100 - 1);
                format!("{root}/{first}{}/{}", format!("/{}", "d".repeat(99)).repeat(count), "n".repeat(100))
            };
            assert!(row[0] == "name" || file.len() == size);
            let error = safe_file::write_private_json(&file, &json!({ "a": 1 }), Platform::Linux).err();
            let text = error.map(|error| {
                let text = error.to_string().replace(&file, "<file>");
                let start = text.find("<file>.").map_or(text.len(), |start| start + 7);
                let hex = text[start..].bytes().take_while(u8::is_ascii_hexdigit).count();
                format!("{}{}{}", &text[..start], if hex == 12 { "<hex>" } else { "" }, &text[start + hex..])
            });
            (row.clone(), text.into(), row[2].clone())
        });
        compare("privateFiles", results);
        // The first error stays when there is nothing to delete.
        let file = format!("{root}/private/x");
        let refuse = |_: &mut fs::File| Err(io::ErrorKind::StorageFull.into());
        let error = safe_file::write_private_file(&file, Platform::Linux, refuse).unwrap_err();
        assert_eq!(error.to_string(), "ENOSPC: no space left on device, write");
    }

    #[test]
    fn a_program_search_has_the_error_of_the_baseline() {
        let folder = made_up_folder();
        let root = folder.path().to_str().unwrap();
        symlink(folder.path().join("foo.exe"), folder.path().join("foo.exe")).unwrap();
        let results = rows("search").iter().map(|row| {
            let platform = if row[0] == "win32" { Platform::Windows } else { Platform::Linux };
            let path = str(&row[2]).replace("<d>", root);
            let error = platform_paths::find_executable_in(str(&row[1]), platform, ".EXE", &path, "/").err();
            (row.clone(), error.map(|error| error.to_string().replace(root, "<d>")).into(), row[3].clone())
        });
        compare("search", results);
        safe_file::set_mode(folder.path().join("closed"), 0o700).unwrap();
    }

    /// Here the system refuses the mode of the backup.
    #[test]
    fn a_backup_with_a_refused_mode_names_the_copy() {
        let row = &rows("refusedCopy")[0];
        if with_library("runtime_text::system::a_backup_with_a_refused_mode_names_the_copy", str(&row[0])).is_none() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_str().unwrap();
        let file = format!("{root}/file");
        fs::write(&file, "{}").unwrap();
        let before = fs::metadata(&file).unwrap();
        let error = safe_file::write_target(&file, Some(&before), &json!({}).into(), |_| Ok(())).unwrap_err();
        assert_eq!(error.to_string().replace(root, "<d>"), str(&row[1]));
        assert_eq!(folder::read_dir_sorted(root).unwrap(), ["file"]);
    }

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

    /// The numbers of a broken account or name service module.
    #[test]
    fn an_error_number_that_no_system_has_gives_the_text_of_node() {
        let results = rows("oddNumbers").iter().map(|row| {
            let error = io::Error::from_raw_os_error(row[0].as_i64().unwrap() as i32);
            let code = error_code(&error);
            let home =
                (row[0] != 0).then(|| format!("A system error occurred: uv_os_homedir returned {code} ({code})"));
            let lookup = runtime::lookup_message(&error, "made-up.example");
            (row.clone(), json!([home, lookup]), json!([row[1], row[2]]))
        });
        compare("oddNumbers", results);
        assert_eq!(error_code(&io::Error::from_raw_os_error(i32::MIN)), "Unknown system error 2147483648");
    }

    #[test]
    fn the_functions_of_the_foundation_name_their_call() {
        let folder = made_up_folder();
        let root = folder.path().to_str().unwrap();
        let at = |name: &str| format!("{root}/{name}");
        let text = |error: io::Error| error.to_string().replace(root, "<d>");
        symlink(at("made-up"), at("made-up")).unwrap();
        let search = |name: &str, path: &str| platform_paths::find_executable_in(name, Platform::Linux, "", path, "/");
        assert_eq!(
            text(search("made-up", root).unwrap_err()),
            "ELOOP: too many symbolic links encountered, access '<d>/made-up'"
        );
        assert_eq!(search("file", &format!("{root}:{root}/file:{root}/none")).unwrap(), None);
        let write = |file: &str| safe_file::write_atomic(at(file), b"x", 0o600).unwrap_err();
        let error = text(write("none/x"));
        assert!(error.starts_with("ENOENT: no such file or directory, open '<d>/none/x.") && error.ends_with(".tmp'"));
        let error = text(write("dir"));
        assert!(error.starts_with("EISDIR: illegal operation on a directory, rename '<d>/dir."), "{error}");
        assert!(error.ends_with(".tmp' -> '<d>/dir'"), "{error}");
        let private = |file: &str| safe_file::open_private_file(at(file), Platform::Linux).map(drop).unwrap_err();
        assert_eq!(text(private("none/x")), "ENOENT: no such file or directory, lstat '<d>/none'");
        let modes = || {
            (safe_file::mode(&fs::metadata(at("new")).unwrap()), safe_file::mode(&fs::metadata(at("new/a")).unwrap()))
        };
        safe_file::create_private_dir(at("new/a/b")).unwrap();
        safe_file::create_private_dir(at("new/a/b/")).unwrap();
        assert_eq!(modes(), (0o700, 0o700));
        safe_file::set_mode(at("closed"), 0o700).unwrap();
    }

    fn run_table(table: &str, errors: ErrorForm) {
        let folder = made_up_folder();
        let root = folder.path().to_str().unwrap();
        let results = rows(table).iter().map(|row| {
            let text = |value: &Value| str(value).replace("<d>", root).replace("<long>", &"x".repeat(200_000));
            let args: Vec<String> = row[1].as_array().unwrap().iter().map(text).collect();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let cwd = row[2].get("cwd").map(text);
            let options = RunOptions {
                cwd: cwd.as_deref(),
                input: Input::Empty,
                timeout: row[2].get("timeout").map(|value| Duration::from_millis(value.as_u64().unwrap())),
                max_buffer: row[2].get("maxBuffer").map_or(1 << 20, |value| value.as_u64().unwrap() as usize),
                errors,
                ..RunOptions::default()
            };
            let error = run_command(&text(&row[0]), &args, &options).unwrap_err();
            let got = Value::from(vec![Value::from(error.message.replace(root, "<d>")), error.code.into()]);
            (row.clone(), got, Value::from(vec![row[3].clone(), row[4].clone()]))
        });
        compare(table, results);
        safe_file::set_mode(folder.path().join("closed"), 0o700).unwrap();
    }

    #[test]
    fn a_failed_program_has_the_text_of_its_call() {
        run_table("execFile", ErrorForm::ExecFile);
        run_table("execFileSync", ErrorForm::ExecFileSync);
        // A program that ends well after the time limit is an error only for `execFileSync`.
        for (errors, code) in [(ErrorForm::ExecFile, None), (ErrorForm::ExecFileSync, Some("ETIMEDOUT"))] {
            let options = RunOptions { timeout: Some(Duration::from_millis(200)), errors, ..RunOptions::default() };
            let result = run_command("/bin/sh", &["-c", "trap 'exit 0' TERM; sleep 5 & wait"], &options);
            assert_eq!(result.err().and_then(|error| error.code).as_deref(), code);
        }
    }

    /// One time in a process of each runtime. The process folder is one of the searched folders.
    #[test]
    fn a_program_search_and_a_file_without_a_format_are_those_of_the_runtime() {
        let own = |runtime| {
            let name = "runtime_text::system::a_program_search_and_a_file_without_a_format_are_those_of_the_runtime";
            crate::support::in_own_process(name, &[("ASB_TEST_RUNTIME", runtime)])
        };
        if own("node").is_none() {
            own("bun");
            return;
        }
        let folder = crate::support::short_folder();
        let root = folder.path().to_str().unwrap();
        fs::create_dir_all(folder.path().join("bin/dir")).unwrap();
        symlink(folder.path().join("bin/loop"), folder.path().join("bin/loop")).unwrap();
        for row in rows("searchFiles") {
            let file = folder.path().join(str(&row[0]));
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, str(&row[1])).unwrap();
            safe_file::set_mode(&file, row[2].as_u64().unwrap() as u32).unwrap();
        }
        std::env::set_current_dir(folder.path().join("bin")).unwrap();
        let in_bun = std::env::var("ASB_TEST_RUNTIME").unwrap() == "bun";
        let (table, errors) =
            if in_bun { ("bunSearchRuns", ErrorForm::BunExecFile) } else { ("searchRuns", ErrorForm::ExecFile) };
        asb_core::program::start(if in_bun { Runtime::Bun } else { Runtime::Node });
        let results = rows(table).iter().map(|row| {
            let text = |value: &Value| value.as_str().map(|text| text.replace("<d>", root));
            let env = text(&row[1]).map(|path| [("PATH".to_owned(), path)].into_iter().collect());
            let cwd = text(&row[2]);
            let options = RunOptions { env: env.as_ref(), cwd: cwd.as_deref(), errors, ..RunOptions::default() };
            let (text, code) = match run_command(&text(&row[0]).unwrap(), &["a"], &options) {
                Ok(output) => (output.stdout, None),
                Err(error) => (error.message, error.code),
            };
            (row.clone(), json!([text.replace(root, "<d>"), code]), json!([row[3], row[4]]))
        });
        compare(table, results);
        if in_bun {
            run_table("bunExecFile", errors);
        }
    }

    /// The parent of the process blocks or ignores signals.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_gets_the_signals_of_the_runtime() {
        const NAME: &str = "runtime_text::system::a_program_gets_the_signals_of_the_runtime";
        let own = |index: usize| crate::support::in_own_process(NAME, &[("ASB_TEST_ROW", &index.to_string())]);
        let table = rows("starts");
        if own(0).is_none() {
            (1..table.len()).for_each(|index| assert!(own(index).is_none()));
            return;
        }
        let row = &table[std::env::var("ASB_TEST_ROW").unwrap().parse::<usize>().unwrap()];
        for step in str(&row[1]).split(',') {
            let (kind, number) = step.split_at(1);
            let set = if kind == "b" { crate::support::block_signal } else { crate::support::ignore_signal };
            set(number.parse().unwrap());
        }
        let in_bun = row[0] == "bun";
        asb_core::program::start(if in_bun { Runtime::Bun } else { Runtime::Node });
        let results = row[2].as_array().unwrap().iter().map(|case| {
            let args: Vec<&str> = case[1].as_array().unwrap().iter().map(str).collect();
            let options = RunOptions {
                timeout: case[2].get("timeout").map(|value| Duration::from_millis(value.as_u64().unwrap())),
                max_buffer: case[2].get("maxBuffer").map_or(1 << 20, |value| value.as_u64().unwrap() as usize),
                errors: if in_bun { ErrorForm::BunExecFile } else { ErrorForm::ExecFile },
                ..RunOptions::default()
            };
            let (error, stdout, stderr) = match run_command(str(&case[0]), &args, &options) {
                Ok(output) => (Value::Null, output.stdout, output.stderr),
                Err(error) => {
                    let fault = json!([error.message, error.code, error.exit_code, error.signal, error.killed]);
                    (fault, error.stdout, error.stderr)
                }
            };
            let stdout = if stdout.len() > 1000 { stdout.len().into() } else { Value::from(stdout) };
            (case.clone(), json!([error, stdout, stderr]), json!([case[3], case[4], case[5]]))
        });
        compare(&format!("{} {}", row[0], row[1]), results);
        // A program that does not go through `run_command`, and that ends before the start returns.
        let start = |command: &mut std::process::Command| {
            asb_core::process::start_with(
                command,
                |command| command,
                |command| {
                    let child = command.spawn()?;
                    while asb_core::process::process_start(child.id()).is_some() {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Ok(child)
                },
            )
        };
        let mut child = start(std::process::Command::new("sh").args(["-c", "exit 3"])).unwrap();
        let loses_status = in_bun && str(&row[1]).contains("i17");
        let result = child.wait().map(|status| status.code());
        assert_eq!(
            result.map_err(|error| error_code(&error)),
            if loses_status { Err("ECHILD".into()) } else { Ok(Some(3)) }
        );
    }

    #[test]
    fn exec_file_sync_counts_both_pipes_together() {
        let results = rows("syncLimits").iter().map(|row| {
            let options = RunOptions {
                input: Input::Empty,
                max_buffer: row[1].as_u64().unwrap() as usize,
                errors: ErrorForm::ExecFileSync,
                ..RunOptions::default()
            };
            let got = match run_command("/bin/sh", &["-c", str(&row[0])], &options) {
                Ok(output) => json!([null, null, output.stdout, output.stderr]),
                // The output of the long case depends on the time.
                Err(error) if row[4].is_null() => json!([error.message, error.code, null, null]),
                Err(error) => json!([error.message, error.code, error.stdout, error.stderr]),
            };
            (row.clone(), got, json!([row[2], row[3], row[4], row[5]]))
        });
        compare("syncLimits", results);
    }

    #[test]
    fn a_long_socket_path_has_the_limit_of_node_and_of_bun() {
        let folder = crate::support::short_folder();
        let root = folder.path().to_str().unwrap();
        let live = format!("{root}/live");
        let _server = UnixListener::bind(&live).unwrap();
        let results = rows("longSockets").iter().map(|row| {
            let [size, name] = [0, 1].map(|index| row[index].as_u64().unwrap() as usize);
            let directory = format!("{root}/{}", "d".repeat(size - name - 2 - root.len()));
            let path = format!("{directory}/{}", "n".repeat(name));
            assert_eq!(path.len(), size);
            match str(&row[2]) {
                "no folder" => {}
                "nothing" => fs::create_dir(&directory).unwrap(),
                "file" => fs::write(&path, "").unwrap(),
                _ => fs::rename(&live, &path).unwrap(),
            }
            let text = |text: String| text.replace(&path, "<d>/<long>");
            let node = unix_socket::connect(&path).err().map(|error| text(runtime::connect_message(&error, &path)));
            let in_bun = bun::connect(&path).err().map(|error| text(bun::connect_message(&error, &path)));
            if row[2] == "server" {
                fs::rename(&path, &live).unwrap();
            }
            (row.clone(), json!([node, in_bun]), json!([row[3], row[4]]))
        });
        compare("longSockets", results);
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

    /// A program that another test starts can hold the closed port for a moment.
    fn refused(address: SocketAddr) -> io::Error {
        loop {
            match TcpStream::connect(address) {
                Err(error) => return error,
                Ok(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    #[test]
    fn a_connection_error_has_the_text_of_node() {
        let folder = made_up_folder();
        let root = folder.path().to_str().unwrap();
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        let _socket = UnixListener::bind(format!("{root}/socket")).unwrap();
        let mut free = Some(taken);
        let results = rows("network").iter().map(|row| {
            let call = str(&row[0]);
            let place = str(&row[1]).replace("<port>", &port.to_string()).replace("<d>", root);
            if call != "listen" {
                free = None;
            }
            let address = place.parse::<SocketAddr>();
            let name = address.as_ref().map_or_else(|_| place.clone(), |address| runtime::address_text(*address));
            let got = match (call, address) {
                ("listen", Ok(address)) => runtime::listen_message(&TcpListener::bind(address).unwrap_err(), &name),
                ("connect", Ok(address)) => runtime::connect_message(&refused(address), &name),
                ("connect at once", Ok(address)) => {
                    runtime::connect_at_once_message(&refused(address), &name, address.ip())
                }
                ("connect", Err(_)) => runtime::connect_message(&unix_socket::connect(&place).unwrap_err(), &name),
                ("kill", _) => format!("kill {}", pid_error(place.parse().unwrap()).unwrap()),
                other => panic!("{other:?}"),
            };
            (row.clone(), got.replace(&format!(":{port}"), ":<port>").replace(root, "<d>").into(), row[2].clone())
        });
        // Not as root, which may signal each process.
        compare("network", results.filter(|(row, ..)| !rustix::process::getuid().is_root() || row[1] != "1"));
        drop(free);
        let sockets = rows("bunSockets").iter().map(|row| {
            let place = str(&row[1]).replace("<d>", root);
            let got = match str(&row[0]) {
                "listen" => bun::listen_message(&UnixListener::bind(&place).unwrap_err(), &place),
                _ => bun::connect_message(&bun::connect(&place).unwrap_err(), &place),
            };
            (row.clone(), got.replace(root, "<d>").into(), row[2].clone())
        });
        compare("bunSockets", sockets.filter(|_| !rustix::process::getuid().is_root()));
        let full = io::Error::from(io::ErrorKind::WouldBlock);
        assert_eq!(bun::connect_message(&full, "/x"), "connect ECONNREFUSED /x");
        safe_file::set_mode(folder.path().join("closed"), 0o700).unwrap();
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

    #[test]
    fn a_lost_working_folder_has_the_text_of_node() {
        use crate::support::in_own_process;
        if in_own_process("runtime_text::system::a_lost_working_folder_has_the_text_of_node", &[]).is_none() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        std::env::set_current_dir(folder.path()).unwrap();
        fs::remove_dir(folder.path()).unwrap();
        let error = path::current_dir().unwrap_err().to_string();
        assert!(error.starts_with("ENOENT: process.cwd failed with error no such file or directory, "), "{error}");
        assert!(!Path::new(folder.path()).exists());
    }
}
