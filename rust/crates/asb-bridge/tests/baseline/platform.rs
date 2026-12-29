//! `bridge/test/platform.test.ts`. Its tests with the real Windows calls are in `windows_pipes` and run only on Windows, and the check of `tokenUsers`
//! has no part here.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use asb_bridge::outbound::{ExactReceipt, OutboundHandlers, outbound_server, refresh_receiver};
use asb_bridge::peer::{Frame, SendOptions, peers, send_frames};
use asb_bridge::pipe_proof::{Handle, ProvedPipe, WindowsApi, pipe_proof};
use asb_bridge::placeholder::placeholder_command;
use asb_bridge::platform::{
    check_peer_socket, check_socket_file, inbox_path, key_name, outbox_path, owned_json, pid_domain, private_directory,
    process_start,
};
use asb_core::js;
use asb_core::platform::Platform;
use asb_core::process::error_code;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::time::Instant;

use crate::support::{contents, env, frame, make_dir, pause, receiver, run, temporary, text, until, write};

const HEX: &str = "abababababababababababababababab";

fn error_text<T>(result: std::io::Result<T>) -> String {
    result.err().expect("an error").to_string()
}

#[test]
fn a_windows_peer_socket_must_be_a_cc_msg_pipe() {
    let upper = HEX.to_uppercase();
    for good in [
        format!(r"\\.\pipe\LOCAL\cc-msg-{HEX}"),
        format!(r"\\.\pipe\cc-msg-{HEX}"),
        format!(r"\\.\PIPE\local\CC-MSG-{upper}"),
    ] {
        assert!(check_peer_socket(&good, Platform::Windows).is_ok(), "{good}");
    }
    for bad in [
        r"\\.\pipe\codex-ipc".to_owned(),
        format!(r"\\.\pipe\LOCAL\cc-msg-{}", &HEX[1..]),
        format!(r"\\.\pipe\LOCAL\cc-msg-{HEX}0"),
        format!(r"\\.\pipe\OTHER\cc-msg-{HEX}"),
        format!(r"\\.\pipe\LOCAL\cc-msg-{}", "g".repeat(32)),
        format!(r"C:\pipe\cc-msg-{HEX}"),
        format!("/tmp/cc-msg-{HEX}"),
    ] {
        assert_eq!(error_text(check_peer_socket(&bad, Platform::Windows)), "Invalid peer socket");
    }
}

#[test]
fn key_names_hash_a_pipe_as_lower_case_and_a_socket_path_as_it_is() {
    let name = |text: &str| {
        let hash: String = Sha256::digest(text).iter().map(|byte| format!("{byte:02x}")).collect();
        format!("42.{hash}.key")
    };
    let pipe = format!(r"\\.\PIPE\LOCAL\CC-MSG-{}", HEX.to_uppercase());
    assert_eq!(key_name(42, &pipe), name(&format!(r"\\.\pipe\local\cc-msg-{HEX}")));
    assert_eq!(key_name(42, "/run/user/1000/cc-socks/A.sock"), name("/run/user/1000/cc-socks/A.sock"));
}

#[test]
fn inbox_and_outbox_paths_follow_each_system() {
    assert_eq!(inbox_path("/run/x", Some("7.sock"), Platform::Linux), asb_core::path::join(&["/run/x", "7.sock"]));
    let pipe = inbox_path("", None, Platform::Windows);
    let id = pipe.strip_prefix(r"\\.\pipe\LOCAL\cc-msg-").unwrap();
    assert!(id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_ne!(inbox_path("", None, Platform::Windows), pipe);
    assert_eq!(outbox_path("/run/x/7.sock", Platform::Linux).unwrap(), "/run/x/7.out");
    let pipe = format!(r"\\.\pipe\LOCAL\cc-msg-{}", HEX.to_uppercase());
    assert_eq!(outbox_path(&pipe, Platform::Windows).unwrap(), format!(r"\\.\pipe\LOCAL\asb-out-{HEX}"));
    assert_eq!(error_text(outbox_path(r"\\.\pipe\codex-ipc", Platform::Windows)), "Invalid peer socket");
}

#[test]
fn owned_json_and_private_folders_refuse_a_too_large_file_and_a_file_as_a_folder_on_each_system() {
    let root = temporary("asb-platform-");
    let folder = text(root.path());
    let file = format!("{folder}/a.json");
    write(&file, &json!({ "a": 1 }));
    for platform in [Platform::Linux, Platform::Windows] {
        if cfg!(windows) && platform == Platform::Linux {
            continue;
        }
        assert_eq!(owned_json(&file, 4096, platform).unwrap().to_value(), json!({ "a": 1 }));
        assert_eq!(error_text(owned_json(&file, 4, platform)), "Invalid local metadata file");
        assert!(owned_json(&folder, 4096, platform).is_err());
        private_directory(&folder, platform).unwrap();
        assert!(error_text(private_directory(&file, platform)).contains("must be private"));
    }
}

#[test]
fn the_windows_app_server_socket_check_finds_the_entry_by_name_in_its_private_folder() {
    let root = temporary("asb-platform-sock-");
    let path = format!("{}/app-server-control.sock", text(root.path()));
    let check = || check_socket_file(&path, Platform::Windows);
    assert_eq!(error_code(&check().unwrap_err()), "ENOENT");
    make_dir(&path);
    assert_eq!(error_text(check()), "Invalid socket path");
    std::fs::remove_dir(&path).unwrap();
    write(&path, &json!(""));
    check().unwrap();
}

#[cfg(unix)]
#[test]
fn owned_json_and_private_folders_refuse_a_symbolic_link_with_the_linux_and_the_windows_rules() {
    use std::os::unix::fs::symlink;
    let root = temporary("asb-platform-link-");
    let root = text(root.path());
    write(&format!("{root}/a.json"), &json!({}));
    make_dir(&format!("{root}/d"));
    symlink(format!("{root}/a.json"), format!("{root}/link.json")).unwrap();
    symlink(format!("{root}/d"), format!("{root}/link")).unwrap();
    for platform in [Platform::Linux, Platform::Windows] {
        assert!(owned_json(&format!("{root}/link.json"), 4096, platform).is_err());
        assert!(error_text(private_directory(&format!("{root}/link"), platform)).contains("must be private"));
    }
}

#[test]
fn process_start_gives_the_start_time_that_the_system_records() {
    run(async {
        let start = process_start(std::process::id()).await.unwrap();
        #[cfg(target_os = "linux")]
        {
            let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
            assert_eq!(start, stat.rsplit(") ").next().unwrap().split(' ').nth(19).unwrap());
            let error = error_text(process_start(i32::MAX as u32).await);
            assert_eq!(error, "ENOENT: no such file or directory, open '/proc/2147483647/stat'");
        }
        assert!(!start.is_empty() && (cfg!(target_os = "macos") || start.bytes().all(|byte| byte.is_ascii_digit())));
    });
}

#[test]
fn pid_domain_names_the_windows_host_and_macos_and_linux_has_none() {
    let windows = pid_domain(Platform::Windows).unwrap();
    assert!(windows.len() > "win32:".len() && windows.starts_with("win32:") && windows == windows.to_lowercase());
    #[cfg(target_os = "linux")]
    assert_eq!(windows[6..], *std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap().trim().to_lowercase());
    assert_eq!(pid_domain(Platform::MacOs).as_deref(), Some("darwin"));
    assert_eq!(pid_domain(Platform::Linux), None);
}

/// `placeholderSpawnOptions` has no function here: the flags are in the start, and the next test starts one.
#[test]
fn placeholder_command_is_findstr_exe_on_windows_and_cat_elsewhere() {
    let join = |system| asb_core::path::join(&[system, "System32", "findstr.exe"]);
    let windows = |env| placeholder_command(Platform::Windows, &env);
    assert_eq!(windows(env(&[("SystemRoot", r"D:\Windows")])), [join(r"D:\Windows"), "x".into()]);
    assert_eq!(windows(env(&[])), [join(r"C:\Windows"), "x".into()]);
    assert_eq!(placeholder_command(Platform::Linux, &env(&[])), ["cat"]);
    assert_eq!(placeholder_command(Platform::MacOs, &env(&[])), ["cat"]);
}

/// No baseline test: a placeholder ends with its stdin.
#[test]
fn a_placeholder_lives_until_its_stdin_ends() {
    use asb_bridge::placeholder::spawn_placeholder;
    use asb_core::platform::current_env;
    run(async {
        let command = placeholder_command(Platform::CURRENT, &current_env());
        let mut child = spawn_placeholder(&command, &current_env()).unwrap();
        pause(50).await;
        assert_eq!(child.try_wait().unwrap(), None);
        drop(child.stdin.take());
        child.wait().await.unwrap();
        let missing = spawn_placeholder(&["asb-no-such-program".into()], &current_env());
        assert_eq!(error_text(missing), "Executable not found in $PATH: \"asb-no-such-program\"");
    });
}

#[cfg(unix)]
async fn raw_send(path: &str, text: &str) {
    let mut socket = tokio::net::UnixStream::connect(path).await.unwrap();
    // The receiver can end the connection before it reads all.
    let _ = socket.write_all(text.as_bytes()).await;
    let _ = socket.shutdown().await;
    let _ = socket.read_to_end(&mut Vec::new()).await;
}

#[cfg(unix)]
#[test]
fn a_registered_receiver_with_a_key_file_gets_frames_only_after_the_right_auth_line() {
    run(async {
        let f = receiver().await;
        let sessions = format!("{}/sessions", f.config_dir);
        let peer = f.peer();
        assert_eq!(peer.messaging_socket_path, f.path);
        let key_file = format!("{sessions}/{}", key_name(std::process::id(), &f.path));
        let start = process_start(std::process::id()).await.unwrap();
        let mut key = json!({ "peerToken": f.token, "procStart": start });
        if let Some(domain) = pid_domain(Platform::CURRENT) {
            key["pidDomain"] = domain.into();
        }
        assert_eq!(std::fs::read_to_string(&key_file).unwrap(), js::stringify(&key));
        let mode = |path: &str| asb_core::safe_file::mode(&std::fs::metadata(path).unwrap()) & 0o777;
        assert_eq!((mode(&key_file), mode(&f.path)), (0o600, 0o600));
        let names = asb_core::folder::read_dir_sorted(&sessions).unwrap();
        assert!(names.len() == 2 && !names.iter().any(|name| name.contains(".tmp")), "{names:?}");

        let line = |value: Value| js::stringify(&value) + "\n";
        let message = |text: &str| js::stringify_lossless(&frame(text)) + "\n";
        raw_send(&f.path, &message("no auth")).await;
        for token in ["f".repeat(32), f.token[1..].to_owned()] {
            raw_send(&f.path, &(line(json!({ "type": "auth", "token": token })) + &message("wrong token"))).await;
        }
        assert!(send_frames(&f.config_dir, &peer, &[frame("through")], SendOptions::default()).await.unwrap());
        until(|| (!f.frames.borrow().is_empty()).then_some(())).await;
        pause(100).await;
        assert_eq!(contents(&f.frames), ["through"]);

        f.registration.close().unwrap();
        assert!(!std::fs::exists(&key_file).unwrap());
        assert_eq!(peers(&f.config_dir).unwrap(), []);
        f.inbox.close().await.unwrap();
    });
}

#[test]
fn a_missing_key_file_sends_without_auth_elsewhere_and_refuses_on_windows() {
    run(async {
        let f = receiver().await;
        let key_file = format!("{}/sessions/{}", f.config_dir, key_name(std::process::id(), &f.path));
        std::fs::remove_file(key_file).unwrap();
        let sent = send_frames(&f.config_dir, &f.peer(), &[frame("no key")], SendOptions::default()).await;
        if cfg!(windows) {
            assert_eq!(sent.unwrap_err().to_string(), "Claude peer key is missing; list sessions again");
        } else {
            // The inbox has a token, so the frame without the auth line does not get through.
            assert!(sent.unwrap());
            pause(100).await;
            assert!(f.frames.borrow().is_empty());
        }
        f.inbox.close().await.unwrap();
    });
}

/// Counts the requests, and lets each frame through.
#[derive(Default)]
struct Counter {
    requests: Cell<usize>,
}

impl OutboundHandlers for Counter {
    fn can_write(&self, _: &[Frame]) -> std::io::Result<bool> {
        Ok(true)
    }

    fn on_request(&self) -> std::io::Result<()> {
        self.requests.set(self.requests.get() + 1);
        Ok(())
    }

    fn on_receipt(&self, _: &ExactReceipt) -> std::io::Result<usize> {
        Err(std::io::Error::other("a full disk"))
    }
}

#[cfg(unix)]
#[test]
fn the_outbound_server_needs_the_auth_line_when_it_has_a_token() {
    run(async {
        let counter = Rc::new(Counter::default());
        for has_token in [false, true] {
            let f = receiver().await;
            let path = outbox_path(&f.path, Platform::CURRENT).unwrap();
            let token = has_token.then_some(&*f.token);
            let server = outbound_server(&path, &f.config_dir, &f.inbox.address, token, counter.clone()).unwrap();
            if !has_token {
                // The client reads the token from the key file of the receiver on Windows only.
                refresh_receiver(&f.config_dir, &f.peer()).await.unwrap();
                assert_eq!(counter.requests.get(), 1);
            } else {
                let auth = |token: &str| js::stringify(&json!({ "type": "auth", "token": token })) + "\n";
                let refresh = "{\"type\":\"refresh\"}\n";
                let failed = "{\"error\":\"Local send failed; inspect status before retrying\"}\n";
                for (request, wanted) in [
                    (refresh.to_owned(), ""),
                    (auth(&"f".repeat(32)) + refresh, ""),
                    ("no JSON\n".to_owned() + refresh, failed),
                    (auth(&f.token) + refresh, "{\"refreshed\":true}\n"),
                ] {
                    let mut socket = tokio::net::UnixStream::connect(&path).await.unwrap();
                    socket.write_all(request.as_bytes()).await.unwrap();
                    let mut reply = String::new();
                    let _ = socket.read_to_string(&mut reply).await;
                    assert_eq!(reply, wanted, "{request}");
                }
                assert_eq!(counter.requests.get(), 2);
            }
            server.close().await.unwrap();
            f.inbox.close().await.unwrap();
        }
    });
}

/// The calls of `pipe_proof` with their arguments.
#[derive(Clone, Debug, PartialEq)]
enum Call {
    CreateFile { path: String, access: u32, share: u32, creation: u32, flags: u32 },
    SetPipeMode(Handle, u32),
    Write(Vec<u8>),
    Read(usize),
    Close(Handle),
    Other,
}

/// A made-up Windows: the server is PID 7, started at 123, with the same user, and the pipe is handle 40. A write that is larger than `free` takes
/// nothing.
struct FakeApi {
    calls: RefCell<Vec<Call>>,
    written: RefCell<Vec<Vec<u8>>>,
    pipe: Handle,
    server: Option<u32>,
    process: Handle,
    creation: Option<u64>,
    token: Option<Handle>,
    /// The users of this process and of the server
    users: [Option<Vec<u8>>; 2],
    write_sizes: RefCell<VecDeque<usize>>,
    free: usize,
    can_write: bool,
    incoming: RefCell<VecDeque<Vec<u8>>>,
    is_open: bool,
}

impl Default for FakeApi {
    fn default() -> Self {
        Self {
            calls: RefCell::default(),
            written: RefCell::default(),
            pipe: 40,
            server: Some(7),
            process: 8,
            creation: Some(123),
            token: Some(9),
            users: [Some(vec![1]), Some(vec![1])],
            write_sizes: RefCell::default(),
            free: usize::MAX,
            can_write: true,
            incoming: RefCell::default(),
            is_open: true,
        }
    }
}

impl FakeApi {
    fn note(&self, call: Call) {
        self.calls.borrow_mut().push(call);
    }

    fn closes_of(&self, handle: Handle) -> usize {
        self.calls.borrow().iter().filter(|call| **call == Call::Close(handle)).count()
    }
}

impl WindowsApi for FakeApi {
    fn create_file(&self, path: &str, access: u32, share: u32, creation: u32, flags: u32) -> Handle {
        self.note(Call::CreateFile { path: path.into(), access, share, creation, flags });
        self.pipe
    }

    fn pipe_server(&self, _: Handle) -> Option<u32> {
        self.note(Call::Other);
        self.server
    }

    fn open_process(&self, access: u32, pid: u32) -> Handle {
        assert_eq!(access, 0x1000);
        self.note(Call::Other);
        // This process has another handle than the server.
        if self.process != 0 && pid == std::process::id() { 80 } else { self.process }
    }

    fn creation_time(&self, _: Handle) -> Option<u64> {
        self.creation
    }

    fn open_token(&self, process: Handle, access: u32) -> Option<Handle> {
        assert_eq!(access, 0x8);
        self.token.map(|token| token * process)
    }

    fn token_user(&self, token: Handle) -> Option<Vec<u8>> {
        self.users[usize::from(token == 9 * 8)].clone()
    }

    fn set_pipe_mode(&self, pipe: Handle, mode: u32) -> bool {
        self.note(Call::SetPipeMode(pipe, mode));
        true
    }

    fn write_file(&self, _: Handle, bytes: &[u8]) -> Option<usize> {
        self.note(Call::Write(bytes.to_vec()));
        let size = self.write_sizes.borrow_mut().pop_front().unwrap_or(bytes.len()).min(bytes.len());
        let size = if bytes.len() > self.free { 0 } else { size };
        self.written.borrow_mut().push(bytes[..size].to_vec());
        self.can_write.then_some(size)
    }

    fn read_file(&self, _: Handle, buffer: &mut [u8]) -> Option<usize> {
        self.note(Call::Read(buffer.len()));
        let mut incoming = self.incoming.borrow_mut();
        let mut chunk = incoming.pop_front()?;
        let size = chunk.len().min(buffer.len());
        let rest = chunk.split_off(size);
        buffer[..size].copy_from_slice(&chunk);
        if !rest.is_empty() {
            incoming.push_front(rest);
        }
        Some(size)
    }

    fn waiting_bytes(&self, _: Handle) -> Option<usize> {
        let incoming = self.incoming.borrow();
        (self.is_open || !incoming.is_empty()).then(|| incoming.front().map_or(0, Vec::len))
    }

    fn close_handle(&self, handle: Handle) {
        self.note(Call::Close(handle));
    }
}

fn out_pipe() -> String {
    format!(r"\\.\pipe\LOCAL\asb-out-{HEX}")
}

fn peer_pipe() -> String {
    format!(r"\\.\pipe\LOCAL\cc-msg-{HEX}")
}

fn prove(path: &str, start: &str, api: &Rc<FakeApi>) -> std::io::Result<ProvedPipe<FakeApi>> {
    pipe_proof(path, 7, start, api)
}

fn soon(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

#[test]
fn pipe_proof_refuses_a_path_that_is_not_a_cc_msg_or_an_asb_out_pipe_before_it_opens_anything() {
    for bad in [
        r"\\.\pipe\codex-ipc".to_owned(),
        format!(r"\\.\pipe\LOCAL\asb-out-{}", HEX.to_uppercase()),
        format!(r"\\.\pipe\asb-out-{HEX}"),
        format!(r"\\.\pipe\LOCAL\asb-out-{HEX}0"),
        "/tmp/a.sock".into(),
        format!(r"\\.\pipe\LOCAL\cc-msg-{HEX}\..\x"),
    ] {
        let api = Rc::new(FakeApi::default());
        assert_eq!(error_text(prove(&bad, "123", &api)), "Invalid peer socket");
        assert!(api.calls.borrow().is_empty());
    }
}

#[test]
fn pipe_proof_opens_the_pipe_for_read_and_write_unshared_with_identification_only_and_sets_pipe_nowait() {
    for path in [peer_pipe(), out_pipe()] {
        let api = Rc::new(FakeApi::default());
        drop(prove(&path, "123", &api).unwrap());
        let calls = api.calls.borrow();
        let create = Call::CreateFile { path, access: 0xC000_0000, share: 0, creation: 3, flags: 0x0011_0000 };
        assert_eq!(calls[0], create);
        assert!(calls.contains(&Call::SetPipeMode(40, 1)));
        // The pipe, the two processes, and their tokens.
        let mut closed: Vec<Handle> =
            calls.iter().filter_map(|call| if let Call::Close(handle) = call { Some(*handle) } else { None }).collect();
        closed.sort_unstable();
        assert_eq!(closed, [8, 40, 72, 80, 720]);
        assert_eq!(calls.last(), Some(&Call::Close(40)));
    }
}

#[test]
fn each_failed_pipe_proof_check_is_an_error_closes_the_pipe_and_never_writes_or_sets_the_pipe_state() {
    let api = |change: &dyn Fn(&mut FakeApi)| {
        let mut api = FakeApi::default();
        change(&mut api);
        Rc::new(api)
    };
    for (name, api, start) in [
        ("another server PID", api(&|api| api.server = Some(8)), "123"),
        ("no server PID", api(&|api| api.server = None), "123"),
        ("another creation time", api(&|_| {}), "124"),
        ("no creation time", api(&|api| api.creation = None), "123"),
        ("another user", api(&|api| api.users[1] = Some(vec![2])), "123"),
        ("no token", api(&|api| api.token = None), "123"),
        ("no token user", api(&|api| api.users = [None, None]), "123"),
        ("OpenProcess fails", api(&|api| api.process = 0), "123"),
    ] {
        // `GetProcessTimes` failed.
        let wanted = if api.creation.is_none() {
            "Cannot verify receiver process"
        } else {
            "The pipe server is not the registered process"
        };
        assert_eq!(error_text(prove(&out_pipe(), start, &api)), wanted);
        assert_eq!(api.closes_of(40), 1, "{name}");
        let calls = api.calls.borrow();
        assert!(!calls.iter().any(|call| matches!(call, Call::Write(_) | Call::SetPipeMode(..))), "{name}");
    }
    for handle in [-1, 0] {
        let api = api(&|api| api.pipe = handle);
        assert!(prove(&out_pipe(), "123", &api).is_err());
        assert!(!api.calls.borrow().contains(&Call::Other));
    }
}

#[test]
fn a_proved_pipe_writes_the_auth_line_first_and_continues_partial_and_empty_writes_at_the_right_offset() {
    run(async {
        let api = Rc::new(FakeApi { write_sizes: RefCell::new([3, 0, 5, 0, 7].into()), ..FakeApi::default() });
        let pipe = prove(&peer_pipe(), "123", &api).unwrap();
        let bytes =
            format!("{{\"type\":\"auth\",\"token\":\"{HEX}\"}}\n{{\"msgV\":1,\"type\":\"user\"}}\n").into_bytes();
        pipe.write(&bytes, soon(5000)).await.unwrap();
        let mut offset = 0;
        let written = api.written.borrow().clone();
        let calls = api.calls.borrow().clone();
        let requests = calls.iter().filter_map(|call| if let Call::Write(bytes) = call { Some(bytes) } else { None });
        for (request, part) in requests.zip(&written) {
            assert_eq!(request, &bytes[offset..]);
            offset += part.len();
        }
        assert_eq!(written[..5].iter().map(Vec::len).collect::<Vec<_>>(), [3, 0, 5, 0, 7]);
        assert_eq!(written.concat(), bytes);
        drop(pipe);
        assert_eq!(api.closes_of(40), 1);
    });
}

#[test]
fn a_proved_pipe_splits_a_large_write_into_4096_byte_requests_at_the_right_offsets() {
    run(async {
        let sizes = RefCell::new([4096, 0, 1000].into());
        let api = Rc::new(FakeApi { write_sizes: sizes, free: 4096, ..FakeApi::default() });
        let bytes: Vec<u8> = (0..10_000).map(|index| (index % 251) as u8).collect();
        prove(&peer_pipe(), "123", &api).unwrap().write(&bytes, soon(5000)).await.unwrap();
        let calls = api.calls.borrow();
        let requests: Vec<&Vec<u8>> =
            calls.iter().filter_map(|call| if let Call::Write(bytes) = call { Some(bytes) } else { None }).collect();
        let wanted = [(0, 4096), (4096, 4096), (4096, 4096), (5096, 4096), (9192, 808)];
        assert_eq!(requests, wanted.map(|(start, size)| &bytes[start..start + size]));
        let sizes: Vec<usize> = api.written.borrow().iter().map(Vec::len).collect();
        assert_eq!(sizes, [4096, 0, 1000, 4096, 808]);
        assert_eq!(api.written.borrow().concat(), bytes);
    });
}

#[test]
fn a_proved_pipe_write_stops_at_the_deadline_and_on_a_failed_write_file() {
    run(async {
        let write = async |api: &Rc<FakeApi>, deadline| {
            error_text(prove(&peer_pipe(), "123", api).unwrap().write(b"x\n", deadline).await)
        };
        // What goes out with no pause goes out also when the time is over.
        let late = Rc::new(FakeApi::default());
        prove(&peer_pipe(), "123", &late).unwrap().write(b"x\n", Instant::now()).await.unwrap();
        assert_eq!(late.written.borrow().concat(), b"x\n");
        let full = Rc::new(FakeApi { write_sizes: RefCell::new([1, 0].into()), ..FakeApi::default() });
        assert_eq!(write(&full, Instant::now()).await, "The operation timed out.");
        assert_eq!(full.written.borrow().concat(), b"x");
        let stuck = Rc::new(FakeApi { write_sizes: RefCell::new(vec![0; 1000].into()), ..FakeApi::default() });
        assert_eq!(write(&stuck, soon(50)).await, "The operation timed out.");
        let failed = Rc::new(FakeApi { can_write: false, ..FakeApi::default() });
        assert_eq!(write(&failed, soon(5000)).await, "Pipe write failed");
    });
}

#[test]
fn a_proved_pipe_reads_the_first_line_stops_at_max_bytes_and_fails_when_the_pipe_closes_with_no_line() {
    run(async {
        let api = |incoming: &[&str]| FakeApi {
            incoming: RefCell::new(incoming.iter().map(|text| text.as_bytes().to_vec()).collect()),
            ..FakeApi::default()
        };
        let read = async |api: &Rc<FakeApi>, max, deadline| {
            prove(&out_pipe(), "123", api).unwrap().read_line(max, deadline).await
        };
        let reply = Rc::new(api(&["{\"writ", "ten\":true}\nrest"]));
        assert_eq!(read(&reply, 1024, soon(5000)).await.unwrap(), "{\"written\":true}");
        let long = Rc::new(api(&["abcdefgh"]));
        assert_eq!(error_text(read(&long, 4, soon(5000)).await), "Pipe line too long");
        let reads =
            long.calls.borrow().iter().filter(|call| matches!(call, Call::Read(_))).cloned().collect::<Vec<_>>();
        assert_eq!(reads, [Call::Read(4)]);
        let closed = Rc::new(FakeApi { is_open: false, ..api(&["no newline"]) });
        assert_eq!(error_text(read(&closed, 1024, soon(5000)).await), "Pipe closed before a full line");
        let slow = Rc::new(FakeApi::default());
        assert_eq!(error_text(read(&slow, 1024, soon(50)).await), "The operation timed out.");
        let mut two = prove(&out_pipe(), "123", &Rc::new(api(&["a\nb\n"]))).unwrap();
        assert_eq!(two.read_line(9, soon(5000)).await.unwrap(), "a");
        assert_eq!(two.read_line(9, soon(5000)).await.unwrap(), "b");
    });
}

/// No baseline test file has these: the folder of the receiver sockets, and the file of a plugin.
#[cfg(unix)]
#[test]
fn a_plugin_receiver_takes_the_runtime_folder_and_a_damaged_config_file_gives_the_default_homes() {
    use asb_bridge::platform::bridge_socket_directory;
    use asb_bridge::plugin_config::read_plugin_config;
    let root = temporary("asb-plugin-");
    let root = text(root.path());
    let folder = bridge_socket_directory(&env(&[("XDG_RUNTIME_DIR", &root)])).unwrap();
    assert_eq!(folder, format!("{root}/asb-bridge-socks"));
    private_directory(&folder, Platform::CURRENT).unwrap();

    let read = |values: &[(&str, &str)]| {
        let config = read_plugin_config(&root, "/state", &env(values));
        (config.claude_config_dir, config.state_dir)
    };
    let pair = |claude: &str, state: &str| (claude.to_owned(), state.to_owned());
    let home = [("HOME", "/h")];
    assert_eq!(read(&home), pair("/h/.claude", "/state"));
    assert_eq!(read(&[]), pair(".claude", "/state"));
    assert_eq!(read(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "")]), pair("", "/state"));
    let file = format!("{root}/asb-bridge.json");
    write(&file, &json!({ "claudeConfigDir": "/c", "stateDir": "/s", "more": 1 }));
    assert_eq!(read(&home), pair("/c", "/s"));
    for damaged in ["{", "{\"claudeConfigDir\":\"/c\"}", "\u{feff}{\"claudeConfigDir\":\"/c\",\"stateDir\":\"/s\"}"] {
        std::fs::write(&file, damaged).unwrap();
        assert_eq!(read(&home), pair("/h/.claude", "/state"), "{damaged}");
    }
}

/// The tests with the real calls of Windows.
#[cfg(windows)]
mod windows_pipes {
    use std::process::Stdio;

    use asb_bridge::outbound::{
        Binding, bound_peer, outbound_server, request_receiver, send_bound, send_bound_via_receiver,
    };
    use asb_bridge::peer::{Peer, PeerProcess, SendError, SendOptions, send_frames};
    use asb_bridge::pipe_proof::System;
    use asb_core::js::Lossless;
    use asb_core::platform_paths::strip_windows_verbatim_path;
    use asb_core::process::{RunOptions, random_uuid, run_command, start_with};
    use tokio::io::{AsyncBufReadExt as _, BufReader, Lines};
    use tokio::net::windows::named_pipe::ServerOptions;
    use tokio::process::{Child, ChildStdout, Command};

    use super::*;

    const PROVED: SendOptions = SendOptions { can_write: None, timeout: None, prove: true };
    const CHANGED: &str = "The target session changed after ASB found it. Nothing sent (target-changed).";

    /// Near the 1 MiB limit of one frame.
    fn big(letter: &str) -> String {
        letter.repeat(1_040_000)
    }

    fn user_frame(from: &str, session_id: &str, content: &str, id: &str) -> Lossless {
        json!({ "msgV": 1, "type": "user", "msg_id": id, "from": from, "session_id": session_id,
            "message": { "role": "user", "content": content } })
        .into()
    }

    /// A binding with the real path of the engine.
    fn binding(config_dir: &str, peer: &Peer) -> Binding {
        let home = text(std::fs::canonicalize(format!("{config_dir}/sessions")).unwrap());
        Binding {
            registry_home: strip_windows_verbatim_path(&home),
            runtime_session_id: peer.session_id.clone(),
            pid: peer.pid.into(),
            proc_start: peer.proc_start.clone().unwrap(),
            messaging_socket_path: peer.messaging_socket_path.clone(),
            msg_id: random_uuid(),
            expires_at_ms: (js::now_ms() + 10_000) as f64,
            host_session_id: None,
        }
    }

    #[test]
    fn a_proved_send_frames_delivers_the_frame_after_the_auth_line_and_a_frame_of_about_1_mib_arrives_whole() {
        run(async {
            let f = receiver().await;
            let big = big("x");
            for content in ["proved", &big] {
                assert!(send_frames(&f.config_dir, &f.peer(), &[frame(content)], PROVED).await.unwrap());
            }
            until(|| (f.frames.borrow().len() == 2).then_some(())).await;
            assert!(contents(&f.frames) == ["proved", &big]);
            f.registration.close().unwrap();
            f.inbox.close().await.unwrap();
        });
    }

    #[test]
    fn a_proved_bound_send_through_the_receiver_outbox_answers_written_and_the_target_gets_the_frame() {
        run(async {
            let (sender, target) = (receiver().await, receiver().await);
            let path = outbox_path(&sender.path, Platform::CURRENT).unwrap();
            let handlers = Rc::new(Counter::default());
            let address = &sender.inbox.address;
            let server = outbound_server(&path, &target.config_dir, address, Some(&sender.token), handlers).unwrap();
            let peer = target.peer();
            let big = big("y");
            for content in ["bound", &big] {
                let binding = binding(&target.config_dir, &peer);
                let frames = [user_frame(address, &peer.session_id, content, &binding.msg_id)];
                let sent = send_bound_via_receiver(&sender.config_dir, &sender.peer(), &binding, &frames).await;
                assert!(sent.unwrap());
            }
            until(|| (target.frames.borrow().len() == 2).then_some(())).await;
            assert!(contents(&target.frames) == ["bound", &big]);
            server.close().await.unwrap();
            for f in [sender, target] {
                f.registration.close().unwrap();
                f.inbox.close().await.unwrap();
            }
        });
    }

    /// Counts the receipts.
    #[derive(Default)]
    struct Receipts(Cell<usize>);

    impl OutboundHandlers for Receipts {
        fn can_write(&self, _: &[Frame]) -> std::io::Result<bool> {
            Ok(true)
        }

        fn on_request(&self) -> std::io::Result<()> {
            Ok(())
        }

        fn on_receipt(&self, _: &ExactReceipt) -> std::io::Result<usize> {
            self.0.set(self.0.get() + 1);
            Ok(self.0.get())
        }
    }

    #[test]
    fn a_proved_receipt_reaches_the_receiver_outbox_and_a_receipt_for_another_pid_or_start_time_is_not_sent() {
        run(async {
            let f = receiver().await;
            let path = outbox_path(&f.path, Platform::CURRENT).unwrap();
            let receipts = Rc::new(Receipts::default());
            let address = &f.inbox.address;
            let server = outbound_server(&path, &f.config_dir, address, Some(&f.token), receipts.clone()).unwrap();
            let pid = std::process::id();
            let start = process_start(pid).await.unwrap();
            // The path of `POST /outbox` of the relay: a receiver only from the fields of the receipt.
            let write_receipt = async |pid: u32, start: &str| {
                let receipt = json!({ "exactReceipt": { "runtimeSessionId": random_uuid(), "pid": pid, "procStart": start,
                    "reference": format!("asb:1/{}/x", "b".repeat(16)), "msgIds": [random_uuid()], "status": "delivered" } });
                let process = PeerProcess { pid, proc_start: Some(start), messaging_socket_path: &f.path };
                let unsent = || SendError::from(std::io::Error::other("Nothing sent."));
                let reply = request_receiver(&f.config_dir, &process, &receipt.into(), Some(&unsent), true).await;
                reply.map(|reply| js::stringify_lossless(&reply)).map_err(|error| error.to_string())
            };
            assert_eq!(write_receipt(pid, &start).await, Ok("{\"applied\":1}".into()));
            // Another PID with its own key file: the key file passes, and the proof refuses before any byte.
            let key_file = format!("{}/sessions/{}", f.config_dir, key_name(pid + 1, &f.path));
            write(&key_file, &json!({ "peerToken": f.token, "procStart": start }));
            assert_eq!(write_receipt(pid + 1, &start).await, Err("Nothing sent.".into()));
            // Another start time: the key file of this process refuses before the pipe opens.
            assert_eq!(write_receipt(pid, "1").await, Err("Nothing sent.".into()));
            assert_eq!(receipts.0.get(), 1);
            server.close().await.unwrap();
            f.registration.close().unwrap();
            f.inbox.close().await.unwrap();
        });
    }

    /// Not a test: the program that `PipeChild` starts. It serves a pipe and prints the count of the bytes of each connection when it ends.
    #[test]
    #[ignore = "a part of the test of the other process"]
    fn pipe_child() {
        let Ok(path) = std::env::var("ASB_TEST_PIPE") else { return };
        run(async {
            let mut next = ServerOptions::new().first_pipe_instance(true).create(&path).unwrap();
            println!("\nready");
            loop {
                let is_connected = next.connect().await.is_ok();
                let mut server = std::mem::replace(&mut next, ServerOptions::new().create(&path).unwrap());
                let (mut bytes, mut buffer) = (0, [0; 4096]);
                while is_connected && let Ok(count @ 1..) = server.read(&mut buffer).await {
                    bytes += count;
                }
                println!("\nclosed:{bytes}");
            }
        });
    }

    /// 1.26.0 on Windows, measured: the send does not see that nobody reads, and all bytes arrive later.
    #[test]
    fn a_send_with_no_proof_to_a_receiver_that_reads_later_gives_true_and_arrives_whole() {
        run(async {
            let f = receiver().await;
            let path = inbox_path("", None, Platform::Windows);
            let mut server = ServerOptions::new().first_pipe_instance(true).create(&path).unwrap();
            let peer = Peer { messaging_socket_path: path, ..f.peer() };
            let key = format!("{}/sessions/{}", f.config_dir, key_name(peer.pid, &peer.messaging_socket_path));
            write(&key, &json!({ "peerToken": f.token, "procStart": peer.proc_start }));
            let options = SendOptions { timeout: Some(Duration::from_millis(1500)), ..SendOptions::default() };
            let start = Instant::now();
            assert!(send_frames(&f.config_dir, &peer, &[frame(&big("z"))], options).await.unwrap());
            assert!(start.elapsed() < Duration::from_millis(1400));
            pause(500).await;
            server.connect().await.unwrap();
            let (mut bytes, mut buffer) = (Vec::new(), [0; 4096]);
            while let Ok(count @ 1..) = server.read(&mut buffer).await {
                bytes.extend_from_slice(&buffer[..count]);
            }
            assert!(bytes.len() > 1_040_000 && bytes.ends_with(b"\n"), "{}", bytes.len());
            f.registration.close().unwrap();
            f.inbox.close().await.unwrap();
        });
    }

    /// 1.26.0 on Windows, measured: 4 proofs open while the thread of the receiver stands still. The fifth is refused.
    #[test]
    fn a_receiver_that_stands_still_has_4_free_pipe_instances_and_new_ones_when_it_runs_again() {
        run(async {
            let f = receiver().await;
            let pid = std::process::id();
            let start = process_start(pid).await.unwrap();
            let open = || pipe_proof(&f.path, pid, &start, &Rc::new(System));
            pause(100).await;
            for round in 0..3 {
                // No `await` between them, so the receiver does not run.
                let opened: Vec<_> = (0..5).map(|_| open()).collect();
                let refused = opened.iter().map(Result::is_err).collect::<Vec<_>>();
                assert_eq!(refused, [false, false, false, false, true], "{round}");
                let line = js::stringify_lossless(&frame("x")) + "\n";
                let auth = js::stringify(&json!({ "type": "auth", "token": f.token })) + "\n";
                for pipe in opened.into_iter().flatten() {
                    pipe.write((auth.clone() + &line).as_bytes(), soon(5000)).await.unwrap();
                    // The first ones are gone before the receiver takes them.
                    drop(pipe);
                }
                pause(300).await;
            }
            assert!(send_frames(&f.config_dir, &f.peer(), &[frame("last")], PROVED).await.unwrap());
            until(|| contents(&f.frames).contains(&"last".into()).then_some(())).await;
            // All frames of the 12 clients that were gone at once arrived too.
            assert_eq!(f.frames.borrow().len(), 13);
            f.registration.close().unwrap();
            f.inbox.close().await.unwrap();
        });
    }

    #[test]
    fn process_start_is_the_file_time_of_the_system_and_a_pid_that_is_gone_has_none() {
        run(async {
            let script = format!("(Get-Process -Id {}).StartTime.ToFileTimeUtc()", std::process::id());
            let args = ["-NoProfile", "-Command", &script];
            let output = run_command("powershell", &args, &RunOptions::default()).unwrap();
            assert_eq!(process_start(std::process::id()).await.unwrap(), output.stdout.trim());
            let error = error_text(process_start(i32::MAX as u32 - 1).await);
            assert_eq!(error, "Cannot verify receiver process");
        });
    }

    struct PipeChild {
        child: Child,
        lines: Lines<BufReader<ChildStdout>>,
        path: String,
    }

    impl PipeChild {
        async fn start() -> Self {
            let path = inbox_path("", None, Platform::Windows);
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", "platform::windows_pipes::pipe_child", "--ignored", "--nocapture"]);
            command.env("ASB_TEST_PIPE", &path).kill_on_drop(true);
            command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
            let mut child = start_with(&mut command, Command::as_std_mut, Command::spawn).unwrap();
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut server = Self { child, lines, path };
            server.line("ready").await;
            server
        }

        /// The rest of the next line that starts with `start`.
        async fn line(&mut self, start: &str) -> String {
            loop {
                let line = self.lines.next_line().await.unwrap().expect("the child ended");
                if let Some(rest) = line.strip_prefix(start) {
                    return rest.to_owned();
                }
            }
        }

        async fn closed(&mut self) -> usize {
            self.line("closed:").await.parse().unwrap()
        }
    }

    #[test]
    fn a_pipe_served_by_another_process_or_with_another_start_time_gets_0_bytes_and_send_bound_gives_target_changed() {
        run(async {
            let root = temporary("asb-platform-proof-");
            let root = text(root.path());
            let config_dir = format!("{root}/claude");
            let sessions = format!("{config_dir}/sessions");
            make_dir(&sessions);
            let mut server = PipeChild::start().await;
            let path = server.path.clone();
            let send = async |pid: u32, start: &str| {
                for name in asb_core::folder::read_dir_sorted(&sessions).unwrap() {
                    std::fs::remove_file(format!("{sessions}/{name}")).unwrap();
                }
                let row = json!({ "pid": pid, "sessionId": random_uuid(), "messagingSocketPath": path, "cwd": root, "peerProtocol": 1,
                    "procStart": start });
                write(&format!("{sessions}/{pid}.json"), &row);
                write(
                    &format!("{sessions}/{}", key_name(pid, &path)),
                    &json!({ "peerToken": HEX, "procStart": start }),
                );
                let binding = binding(&config_dir, &peers(&config_dir).unwrap()[0]);
                let frames = [user_frame("uds:/dev/null", &binding.runtime_session_id, "probe", &binding.msg_id)];
                send_bound(&config_dir, &binding, &frames, &|| Ok(true)).await.map_err(|error| error.to_string())
            };
            // The row names this process, but the child serves the pipe.
            let (own, other) = (std::process::id(), server.child.id().unwrap());
            assert_eq!(send(own, &process_start(own).await.unwrap()).await, Err(CHANGED.into()));
            assert_eq!(server.closed().await, 0);
            // The right PID with another start time: the proof itself refuses.
            let proof = pipe_proof(&path, other, "1", &Rc::new(System));
            assert_eq!(error_text(proof), "The pipe server is not the registered process");
            assert_eq!(server.closed().await, 0);
            // `send_frames` sees the other start time before it opens the pipe, so the child gets no connection.
            assert_eq!(send(other, "1").await, Err(CHANGED.into()));
            // The control: the row of the serving process passes, so the refusals come from the proof.
            assert_eq!(send(other, &process_start(other).await.unwrap()).await, Ok(true));
            assert!(server.closed().await > 0);
            server.child.kill().await.unwrap();
        });
    }

    /// The temporary folder of a Windows runner has 8.3 names (`RUNNER~1`). The registry home of a binding comes from the engine, which was Node.
    #[test]
    fn the_realpath_of_bound_peer_equals_the_realpath_of_the_node_engine_for_a_temporary_folder() {
        run(async {
            let f = receiver().await;
            let script =
                "require('node:fs').promises.realpath(process.argv[1]).then(path => process.stdout.write(path))";
            let sessions = format!("{}/sessions", f.config_dir);
            let node = run_command("node", &["-e", script, &sessions], &RunOptions::default()).unwrap();
            let own = binding(&f.config_dir, &f.peer());
            assert_eq!(own.registry_home, node.stdout);
            assert!(bound_peer(&f.config_dir, &own).unwrap().is_some());
            f.registration.close().unwrap();
            f.inbox.close().await.unwrap();
        });
    }
}
