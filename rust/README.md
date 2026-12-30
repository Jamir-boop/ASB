# ASB 2.0 in Rust

ASB 2.0.0 was made as a port of ASB 1.26.0 (JavaScript and Python) with the same behavior, and thousands of recorded answers of that release proved it.
That work is done: this code is now the specification, and a wanted change needs no equality with 1.26.0. In this file and in comments, "the baseline" is
the release 1.26.0, and a name such as `src/<name>.mjs` is a file of it.

The JSON files in `crates/*/tests/fixtures/` are small tables of inputs and results. Edit them by hand when a behavior changes.
`android/app/src/test/resources/pet-motion.json` comes from this code: `ASB_UPDATE_PET_FIXTURE=1 cargo test -p asb-client --test pet_motion`.

## Layout

| Folder | Content |
|---|---|
| `crates/asb-core` | JavaScript semantics (`js`), paths, SQLite, safe files, processes, kitty, and the readers of each app. Synchronous code |
| `crates/asb-engine` | HTTP server, switchboard, phone gateway, machine group, relay, connector |
| `crates/asb` | the `asb` command |
| `crates/asb-board` | the GTK 4 board. Not in `default-members`, because it needs the GTK development packages |
| `crates/asb-client` | the logic of the board and its requests to the engine, with no GTK, for the board and the tray |
| `crates/asb-tray` | the tray icon. On Linux it needs only GLib. Not in `default-members`, because it needs the GLib development packages |
| `crates/asb-bridge` | the Bridge processes, as a library for `asb` |

Crate versions are only in `[workspace.dependencies]` of `Cargo.toml`, each with its reason.

## Build and test

```sh
umask 022
cargo build
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p asb-core kitty_paste   # the tests of one module
```

The widget tests need a hidden display. A display of `:9` to `:13` or `ASB_TEST_DISPOSABLE_DISPLAY=1` says that they can use it:

```sh
ASB_TEST_DISPOSABLE_DISPLAY=1 xvfb-run -a -s '-screen 0 1920x1200x24 -noreset' python3 -I ../test/compositor-stub.py cargo test -p asb-board --test widgets
```

## Release

1. Run `.github/workflows/programs.yml` by hand (it never runs on a tag). It builds and checks the programs of all systems. Each job must pass.
2. `sh release/get-programs.sh [<run ID>]` puts the archives and their `sha256.json` in `../programs`. It needs `gh`. With hashes in
   that file, it takes only a run with exactly these hashes, so write `{}` in it before you get new programs. Commit the new `programs/sha256.json`,
   not the archives, and push: this is the release commit.
3. Run `test.yml`, `distros.yml` with all systems (`gh workflow run distros.yml -f full=true`), and `bridge.yml` by hand on the release commit.
   `test.yml` and `distros.yml` get the programs of step 2 by their hashes.
4. Make the npm file from a `git archive`. An `npm pack` in the checkout has no commit in `src/build.txt`. In `rust/`:

   ```sh
   umask 022
   folder=$(mktemp -d)
   git -C .. archive HEAD | tar -x -C "$folder"
   cp ../programs/*.tar.gz "$folder/programs/"
   (cd "$folder" && npm pack)   # agent-switch-board-<version>.tgz
   ```

5. `sh release/check-release.sh <npm file>` checks the versions, the release notes, the archives, and the files of the npm file and of each package. It
   makes these packages in `../dist`. Without `rpmbuild`, it makes and checks no RPM.
6. Make the tag `v<version>` on the release commit and push it. `test.yml`, `distros.yml`, and `bridge.yml` run again.
7. Upload to the release: each `../programs/<system>.tar.gz` with its name unchanged (an npm install from GitHub downloads it from there and checks it
   with `programs/sha256.json`), the npm file, and all files of `dist/` in the artifact `release` of the `distros.yml` run of step 3:
   `gh run download <run ID> --name release --dir <new folder>`. That run made the RPMs too and installed its packages in the images. Do not mix
   them with the files of `../dist`, because `SHA256SUMS` and `PKGBUILD` have the hashes of their own build.

## Write a module

- Most tests of a module are in a folder of `tests`, often `tests/baseline/<name>.rs`, with a `mod` line in the `main.rs` of that folder. The tests of `asb-client` are mostly in `asb-board/tests/baseline`.
- Tests use made-up data in a temporary folder. The Windows code takes the platform, the environment, and the program runner as arguments,
  so its tests run on Linux.

Use these in place of the usual Rust functions, because the results differ. `asb-client`, `asb-board`, and `asb-tray` only show data, so they use the usual ones for numbers, texts, and patterns:

| Not this | This |
|---|---|
| `serde_json::from_str`, `to_string`, `to_string_pretty` | `js::parse`, `js::stringify`, `js::stringify_pretty` |
| the same for JSON of another program that ASB gives back or writes again | `js::parse_lossless` with `js::stringify_lossless` or `js::stringify_pretty_lossless` (type `js::Lossless`); in HTTP, `JsonBody::finish_lossless` |
| `Value::from(f64)`; `as_f64()` for `Number(value)` | `js::number`; `js::number_of` (`as_f64()` is only for `typeof value === 'number' && Number.isFinite(value)`) |
| `js::string_of`, `js::number_of` for a value that can be an object of another program | `js::try_string_of`, `js::try_number_of`: an object with an own `toString` throws in JavaScript |
| `is_object()` for a value that can be `Infinity` or NaN | `js::is_object`: `js::number` holds these two as an object |
| `len()`, a slice, `trim()`, `cmp` of texts | `js::utf16_len`, `js::utf16_slice`, `js::trim`, `js::utf16_compare` or `js::locale_compare` |
| `js::utf16_slice` for a cut that is compared, searched, a key, or sent in JSON; `encodeURIComponent` | `js::Units` |
| `\s`, `\d`, `\w`, `\b` in a pattern | `[\s\u{feff}--\u{85}]`, `[0-9]`, `[A-Za-z0-9_]`, `(?-u:\b)` |
| `.` in a pattern | `[^\n\r\u{2028}\u{2029}]` |
| `std::fs::read`, `read_to_string` for a file that another program can write | `runtime_text::read_file`, `read_text`: a file of more than 2 GiB, or one with no known size and more than 512 MiB (`/dev/zero`), is the error `The file is too large.` |
| `std::fs::read_dir` | `folder::read_dir_sorted`, `read_dir_entries`, `read_dir_recursive` |
| `Metadata::modified` for a saved or compared time | `data_cache::mtime_ms` |
| `dev`, `ino`, `ctime` of a `Metadata` (not on Windows) | `data_cache::path_signature`, `file_signature` |
| `std::process::Command` for a program with output | `process::run_command`. A program that ends with exit code 0 after the time limit is a success. `RunError::end` (`RunEnd`) says how another one ended, and its text has no argument and no input |
| `Command::spawn`, `status`, `output`, also of tokio, for a program that starts in another way | `process::start`, or `process::start_with` for a `Command` of another type, with `platform::current_env` as the environment. A program that starts without them can get the open files, the ignored signals, and the blocked signals of ASB |
| `rusqlite::Connection::open` for a read | `sqlite::open_read_only`, `with_sqlite_database`, or `query_sqlite_json`: only one thread at a time opens or closes a database |
| `rusqlite::Statement::query` | `sqlite::read_rows`, with each JavaScript number bound as `f64`; `sqlite::node_error` for the text of an error of an own statement |
| `MemoryTrim::default` in the engine | `MemoryTrim::of_system(system_trim())` |
| the text of an `io::Error` that ASB can show | `runtime_text::SystemCall`: `.with_path("open", file)?` at the call gives `open /x/a.json: Permission denied (os error 13)`. An error that has its own text already keeps it. `read_file` and `read_text` do this. `sqlite_message` is for SQLite |
| `UnixStream::connect` of std or tokio, which wait with no limit for a server with a full queue | `unix_socket::connect`, which also takes a path of more than 107 bytes on Linux |
| `fs::write`, `fs::copy`, and a written `File` that is only dropped, which loses the error of the close (a full disk on NFS, SMB, or FUSE) | `safe_file::write_atomic` or `write_private_file`; `TemporaryFile::create` for `writeFile` with a step before the rename, `create_with_handle` for a file that the baseline closes in a `finally`; `close_file` for a file that a part writes itself |
| `fs::create_dir_all` for a private folder | `safe_file::create_private_dir` |
| `fs::remove_file` | `runtime_text::remove_file`, where a file that is gone is no error, or `remove_known_file`, where it is one |
| `println!`, `eprintln!`; `panic!` in a program | `program::log`, `log_error`, `write_stdout`, `write_stderr` (but `program::write_or_else` in `app_host`: there a closed stdout is the shutdown, with exit code 0 after its cleanup). A full pipe does not stop the program, and an error of a write can come later in another thread |
| a print directly before an exit | `program::log` or `log_error` for a `console.log` or `console.error`, in Node.js and in a Bridge process; `program::write` for a `process.stdout.write` |
| `std::process::exit` | `program::exit`, which waits for no reader; `program::finish` as the last call of `main` for a normal end (`process.exitCode`), which waits for the readers of stdout and stderr |
| `std::env::current_exe` for a new start of ASB | `program::own_program`: its path stays right after an update replaced the file |
| `std::thread::spawn`, `Scope::spawn`, which panic when the system gives no thread | `std::thread::Builder::spawn` or `spawn_scoped`, and go on without the thread, or do its work in this one |
| `tokio::runtime::Builder`, `#[tokio::main]` in the engine and each command | `asb_engine::runtime()`: its threads for `spawn_blocking` start with the program and stay, because tokio panics when it has none and the system gives none |
| a comparison with an error code or an error text | `io::Error::kind`, `runtime_text::is_missing_path`, `RunError::end`, `process::pid_state`. `process::error_code` is only for JSON output, logs, and `ClientError` |

## The start of a program

`program::start(Runtime::Node)` is the first line of each `main` except the ones of the board and the Linux tray, and `program::start(Runtime::Bun)` the one of each Bridge process. It does what the runtime of the baseline did before the
first line of a script:

- The process folder: Node.js keeps the folder of its start. If that folder is gone and `HOME` is relative, the program ends with an uncaught error. In Bun, `process.cwd()` (`path::current_dir`) keeps the one of its first use, and `path.resolve` (`path::resolve_here`, `path::resolve_dir`) the one of the start. An absolute path needs no folder.
- The signals: SIGPIPE and SIGXFSZ are ignored. In Node.js, the parent has no effect on the others. A Bridge process keeps the signals that its parent ignored. A program that ASB starts gets the usual signals and only the files 0, 1, and 2.
- The limit of open files becomes the hard limit.
- A panic ends the process with the text and the exit code of an uncaught error.

`program::finish()` is the last call of each `main` that starts with `Runtime::Node`. A Bridge process ends with `program::exit`.

The first call of the board and the Linux tray is `program::start_window_program()`: it ignores SIGPIPE and SIGXFSZ, and reads the path of the program and the package folder. The file limit, the other signals, and a panic
stay as they are, because these programs go on after an error in a callback. Their last call is also `program::finish()`.
