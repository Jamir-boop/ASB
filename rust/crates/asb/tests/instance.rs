//! Ported baseline tests and edge-case tests for `asb::instance` (`scripts/asb-instance.mjs`).

use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use asb::instance::{
    InstanceError, RequestOptions, RuntimeHooks, ServiceRuntime, api, find_running_service, prepare_instance_runtime,
    protect_windows_folder, publish_instance_runtime, quit_marker_path, read_quit_marker, read_service_runtime,
    remove_instance_runtime, request_instance, service_runtime_path, valid_quit_marker, valid_runtime,
    write_quit_marker,
};
#[cfg(unix)]
use asb::instance::{read_quit_marker_with, read_service_runtime_with};
use asb_core::js::{self, Lossless};
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOptions, RunOutput, error_code};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::LocalSet;

const TOKEN_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TOKEN_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn run_local<F: std::future::Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = LocalSet::new();
    local.block_on(&runtime, future)
}

/// `windows-phone-hooks.test.mjs` 87
#[test]
fn the_windows_wait_clients_and_engine_use_the_local_appdata_runtime_path() {
    let env = env_with(&[("LOCALAPPDATA", "D:\\App Data\\Local"), ("XDG_RUNTIME_DIR", "/other")]);
    let file = service_runtime_path(&env, Platform::Windows, "C:\\Users\\one");
    assert_eq!(file, "D:\\App Data\\Local\\asb\\run\\service.json");
}

fn env_with(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

/// The environment of a home whose folder of `service.json` exists, on this system.
fn env_of_home(dir: &Path) -> (Env, String) {
    let home = dir.to_str().unwrap();
    let env = env_with(&[
        ("HOME", home),
        ("XDG_RUNTIME_DIR", dir.join("runtime").to_str().unwrap()),
        ("LOCALAPPDATA", dir.join("local").to_str().unwrap()),
    ]);
    let file = service_runtime_path(&env, Platform::CURRENT, home);
    fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
    #[cfg(unix)]
    chmod(Path::new(&file).parent().unwrap(), 0o700);
    (env, file)
}

fn sha256_hex(input: &str) -> String {
    Sha256::digest(input.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(unix)]
fn chmod(path: impl AsRef<Path>, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn valid_runtime_and_quit_marker_enforce_exact_schema_keys_and_ranges() {
    let ok_json = format!("{{\"schema\":1,\"pid\":42,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}");
    let parsed = valid_runtime(&js::parse_lossless(&ok_json).unwrap()).unwrap();
    assert_eq!(parsed, ServiceRuntime { pid: 42, port: 4629, source_token: TOKEN_A.to_owned() });

    let bad_runtimes = [
        format!("{{\"schema\":2,\"pid\":42,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}"),
        format!("{{\"schema\":1,\"pid\":0,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}"),
        format!("{{\"schema\":1,\"pid\":-1,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}"),
        format!("{{\"schema\":1,\"pid\":2147483648,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}"),
        format!("{{\"schema\":1,\"pid\":1.5,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}"),
        format!("{{\"schema\":1,\"pid\":42,\"port\":0,\"sourceToken\":\"{TOKEN_A}\"}}"),
        format!("{{\"schema\":1,\"pid\":42,\"port\":65536,\"sourceToken\":\"{TOKEN_A}\"}}"),
        format!("{{\"schema\":1,\"pid\":42,\"port\":4629,\"sourceToken\":\"{}\"}}", "A".repeat(64)),
        format!("{{\"schema\":1,\"pid\":42,\"port\":4629,\"sourceToken\":\"{}\"}}", "a".repeat(63)),
        format!("{{\"schema\":1,\"pid\":42,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\",\"extra\":1}}"),
        format!("{{\"schema\":1,\"pid\":42,\"port\":\"4629\",\"sourceToken\":\"{TOKEN_A}\"}}"),
        "null".to_owned(),
        "[]".to_owned(),
    ];
    for text in bad_runtimes {
        assert_eq!(valid_runtime(&js::parse_lossless(&text).unwrap()), None, "{text}");
    }

    // Quit marker accepts both current `{schema, token}` and 1.11.0 `{pid, schema, token}` forms.
    let current = format!("{{\"schema\":1,\"token\":\"{TOKEN_A}\"}}");
    let legacy = format!("{{\"schema\":1,\"pid\":99,\"token\":\"{TOKEN_A}\"}}");
    assert_eq!(valid_quit_marker(&js::parse_lossless(&current).unwrap()).unwrap().token, TOKEN_A);
    assert_eq!(valid_quit_marker(&js::parse_lossless(&legacy).unwrap()).unwrap().token, TOKEN_A);
    for bad in [
        format!("{{\"schema\":2,\"token\":\"{TOKEN_A}\"}}"),
        format!("{{\"schema\":1,\"token\":\"{}\"}}", "A".repeat(64)),
        format!("{{\"schema\":1,\"token\":\"{TOKEN_A}\",\"extra\":1}}"),
        "{}".to_owned(),
        format!("{{\"pid\":99,\"token\":\"{TOKEN_A}\"}}"),
        "{\"schema\":1,\"pid\":1}".to_owned(),
        format!("{{\"schema\":1,\"pid\":99,\"token\":\"{TOKEN_A}\",\"extra\":1}}"),
    ] {
        assert_eq!(valid_quit_marker(&js::parse_lossless(&bad).unwrap()), None, "{bad}");
    }
}

#[test]
fn quit_marker_round_trip_and_security_checks() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_str().unwrap();
    let (env, service_file) = env_of_home(dir.path());
    let marker_file = quit_marker_path(&env, Platform::CURRENT, home);

    assert_eq!(read_quit_marker(&env, Platform::CURRENT, home), None);
    fs::write(&service_file, "made-up").unwrap();
    write_quit_marker(&marker_file, TOKEN_A).unwrap();
    assert_eq!(fs::read_to_string(&service_file).unwrap(), "made-up");
    let expected = sha256_hex(TOKEN_A);
    assert_eq!(fs::read_to_string(&marker_file).unwrap(), format!("{{\"schema\":1,\"token\":\"{expected}\"}}\n"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::symlink_metadata(&marker_file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let read = read_quit_marker(&env, Platform::CURRENT, home).unwrap();
    assert_eq!(read.token, expected);

    // 1.11.0 legacy marker with pid is accepted.
    fs::write(&marker_file, format!("{{\"schema\":1,\"pid\":123,\"token\":\"{expected}\"}}\n")).unwrap();
    #[cfg(unix)]
    chmod(&marker_file, 0o600);
    assert_eq!(read_quit_marker(&env, Platform::CURRENT, home).unwrap().token, expected);

    // Wrong file mode or foreign UID is rejected.
    #[cfg(unix)]
    {
        let other_uid = rustix::process::getuid().as_raw().wrapping_add(1);
        assert_eq!(read_quit_marker_with(&env, Platform::CURRENT, home, Some(other_uid)), None);

        let folder = Path::new(&marker_file).parent().unwrap();
        for (path, wrong, right) in [(Path::new(&marker_file), 0o644, 0o600), (folder, 0o755, 0o700)] {
            chmod(path, wrong);
            assert_eq!(read_quit_marker(&env, Platform::CURRENT, home), None);
            chmod(path, right);
            assert!(read_quit_marker(&env, Platform::CURRENT, home).is_some());
        }

        // Symlink is rejected.
        let target = dir.path().join("other.json");
        fs::write(&target, format!("{{\"schema\":1,\"token\":\"{expected}\"}}\n")).unwrap();
        chmod(&target, 0o600);
        fs::remove_file(&marker_file).unwrap();
        std::os::unix::fs::symlink(&target, &marker_file).unwrap();
        assert_eq!(read_quit_marker(&env, Platform::CURRENT, home), None);
    }
}

#[test]
fn runtime_validation_rejects_malformed_unsafe_linked_oversized_fifo_and_foreign_uid() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_str().unwrap();
    let (env, file) = env_of_home(dir.path());
    let valid_text =
        format!("{{\"schema\":1,\"pid\":{},\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}\n", std::process::id());

    fs::write(&file, &valid_text).unwrap();
    #[cfg(unix)]
    chmod(&file, 0o600);
    assert!(read_service_runtime(&env, Platform::CURRENT, home).is_some());

    // Oversized (> 4096 bytes) is rejected.
    let padded = format!("{}{}", " ".repeat(4097 - valid_text.len()), valid_text);
    assert!(padded.len() > 4096);
    fs::write(&file, &padded).unwrap();
    #[cfg(unix)]
    chmod(&file, 0o600);
    assert_eq!(read_service_runtime(&env, Platform::CURRENT, home), None);

    // Exactly 4096 bytes is accepted.
    let exact = format!("{}{}", " ".repeat(4096 - valid_text.len()), valid_text);
    assert_eq!(exact.len(), 4096);
    fs::write(&file, &exact).unwrap();
    #[cfg(unix)]
    chmod(&file, 0o600);
    assert!(read_service_runtime(&env, Platform::CURRENT, home).is_some());

    #[cfg(unix)]
    {
        // Foreign UID check via injectable own_uid.
        let other_uid = rustix::process::getuid().as_raw().wrapping_add(1);
        assert_eq!(read_service_runtime_with(&env, Platform::CURRENT, home, Some(other_uid)), None);

        // Wrong file mode.
        chmod(&file, 0o644);
        assert_eq!(read_service_runtime(&env, Platform::CURRENT, home), None);
        chmod(&file, 0o600);

        // Wrong folder mode.
        let asb_dir = dir.path().join("runtime/asb");
        chmod(&asb_dir, 0o755);
        assert_eq!(read_service_runtime(&env, Platform::CURRENT, home), None);
        chmod(&asb_dir, 0o700);

        // Named pipe (FIFO): must fail immediately without blocking.
        fs::remove_file(&file).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &file,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        assert_eq!(read_service_runtime(&env, Platform::CURRENT, home), None);

        // Symlinked runtime file is rejected on Linux and Windows rules.
        let target = dir.path().join("real.json");
        fs::write(&target, &valid_text).unwrap();
        chmod(&target, 0o600);
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert_eq!(read_service_runtime(&env, Platform::CURRENT, home), None);
    }
}

/// The engine files on a real Windows disk: a hard link for a new file, a rename for an old one, and the check of a live process by its answer.
#[cfg(windows)]
#[test]
fn the_engine_files_on_windows() {
    run_local(async {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        let env = env_with(&[("LOCALAPPDATA", dir.path().join("local").to_str().unwrap())]);
        let prepare = async |answers: bool| {
            let answers = Some(move |_: ServiceRuntime| std::future::ready(answers));
            prepare_instance_runtime(&env, Platform::Windows, home, answers, &RuntimeHooks::default()).await
        };
        let own = ServiceRuntime { pid: std::process::id(), port: 4629, source_token: TOKEN_A.to_owned() };
        let first = prepare(true).await.unwrap();
        assert_eq!(first.previous, None);
        publish_instance_runtime(&first, &own, None).unwrap();
        assert_eq!(read_service_runtime(&env, Platform::Windows, home), Some(own.clone()));
        assert_eq!(error_code(&publish_instance_runtime(&first, &own, None).unwrap_err()), "EEXIST");
        let live = prepare(true).await.unwrap_err();
        assert_eq!(live.to_string(), "The ASB runtime file belongs to a running process.");
        let other = ServiceRuntime { port: 4630, source_token: TOKEN_B.to_owned(), ..own.clone() };
        publish_instance_runtime(&prepare(false).await.unwrap(), &other, None).unwrap();
        assert_eq!(read_service_runtime(&env, Platform::Windows, home), Some(other.clone()));
        remove_instance_runtime(&first.file, own.pid, TOKEN_A, Platform::Windows, None).unwrap();
        assert!(Path::new(&first.file).exists());
        remove_instance_runtime(&first.file, own.pid, TOKEN_B, Platform::Windows, None).unwrap();
        // No temporary file stays.
        assert_eq!(asb_core::folder::read_dir_sorted(Path::new(&first.directory)).unwrap(), Vec::<String>::new());
    });
}

#[cfg(unix)]
#[test]
fn prepare_publish_and_remove_cover_stale_live_eperm_fallback_windows_and_concurrent_change() {
    run_local(async {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();

        // Missing XDG_RUNTIME_DIR root fails with the exact error.
        let missing_rt = dir.path().join("missing-rt");
        let env_missing = env_with(&[("HOME", home), ("XDG_RUNTIME_DIR", missing_rt.to_str().unwrap())]);
        let err = prepare_instance_runtime::<fn(ServiceRuntime) -> std::future::Ready<bool>, _>(
            &env_missing,
            Platform::Linux,
            home,
            None,
            &RuntimeHooks::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("ASB will not use a missing, linked, or foreign runtime folder: {}", missing_rt.display())
        );

        // Fallback when XDG_RUNTIME_DIR is relative or empty uses XDG_STATE_HOME/asb/run.
        let state_dir = dir.path().join("state");
        let env_fallback = env_with(&[
            ("HOME", home),
            ("XDG_RUNTIME_DIR", "relative"),
            ("XDG_STATE_HOME", state_dir.to_str().unwrap()),
        ]);
        let prepared = prepare_instance_runtime::<fn(ServiceRuntime) -> std::future::Ready<bool>, _>(
            &env_fallback,
            Platform::Linux,
            home,
            None,
            &RuntimeHooks::default(),
        )
        .await
        .unwrap();
        assert!(prepared.file.ends_with("/asb/run/service.json"), "{}", prepared.file);
        assert_eq!(prepared.previous, None);

        let rt1 = ServiceRuntime { pid: 1001, port: 4629, source_token: TOKEN_A.to_owned() };
        publish_instance_runtime(&prepared, &rt1, None).unwrap();

        // Publishing again with previous=None fails with EEXIST (concurrent startup protection).
        let err = publish_instance_runtime(&prepared, &rt1, None).unwrap_err();
        assert_eq!(error_code(&err), "EEXIST");

        // Live PID in fallback folder only blocks if serviceAnswers returns true.
        let live_pid = |_: u32| None;
        let hooks = RuntimeHooks { pid_error: Some(&live_pid), ..RuntimeHooks::default() };
        let blocked = prepare_instance_runtime(&env_fallback, Platform::Linux, home, Some(|_| async { true }), &hooks)
            .await
            .unwrap_err();
        assert_eq!(blocked.to_string(), "The ASB runtime file belongs to a running process.");

        let replaced =
            prepare_instance_runtime(&env_fallback, Platform::Linux, home, Some(|_| async { false }), &hooks)
                .await
                .unwrap();
        assert!(replaced.previous.is_some());

        // If the file changed between prepare and publish, publish keeps the newer file.
        let rt_other = ServiceRuntime { pid: 2002, port: 4630, source_token: TOKEN_B.to_owned() };
        fs::write(
            &replaced.file,
            format!(
                "{{\"schema\":1,\"pid\":{},\"port\":{},\"sourceToken\":\"{}\"}}\n",
                rt_other.pid, rt_other.port, rt_other.source_token
            ),
        )
        .unwrap();
        #[cfg(unix)]
        chmod(&replaced.file, 0o600);
        let changed = publish_instance_runtime(&replaced, &rt1, None).unwrap_err();
        assert_eq!(changed.to_string(), "ASB kept a runtime file that changed during startup.");

        // remove_instance_runtime keeps the file when pid or token does not match.
        remove_instance_runtime(&replaced.file, rt1.pid, &rt1.source_token, Platform::Linux, None).unwrap();
        assert!(Path::new(&replaced.file).exists());
        remove_instance_runtime(&replaced.file, rt_other.pid, &rt_other.source_token, Platform::Linux, None).unwrap();
        assert!(!Path::new(&replaced.file).exists());

        // Non-fallback Linux with EPERM checks answers(); normal live PID blocks without calling answers().
        let rt_root = dir.path().join("rt");
        fs::create_dir_all(&rt_root).unwrap();
        let env_rt = env_with(&[("HOME", home), ("XDG_RUNTIME_DIR", rt_root.to_str().unwrap())]);
        let prep = prepare_instance_runtime::<fn(ServiceRuntime) -> std::future::Ready<bool>, _>(
            &env_rt,
            Platform::Linux,
            home,
            None,
            &RuntimeHooks::default(),
        )
        .await
        .unwrap();
        publish_instance_runtime(&prep, &rt1, None).unwrap();

        let eperm_pid = |_: u32| Some("EPERM".to_owned());
        let hooks_eperm = RuntimeHooks { pid_error: Some(&eperm_pid), ..RuntimeHooks::default() };
        let ok_stale =
            prepare_instance_runtime(&env_rt, Platform::Linux, home, Some(|_| async { false }), &hooks_eperm)
                .await
                .unwrap();
        assert!(ok_stale.previous.is_some());

        let blocked_eperm =
            prepare_instance_runtime(&env_rt, Platform::Linux, home, Some(|_| async { true }), &hooks_eperm)
                .await
                .unwrap_err();
        assert_eq!(blocked_eperm.to_string(), "The ASB runtime file belongs to a running process.");

        // Non-fallback live PID (not EPERM) refuses without needing serviceAnswers.
        let blocked_live = prepare_instance_runtime(&env_rt, Platform::Linux, home, Some(|_| async { false }), &hooks)
            .await
            .unwrap_err();
        assert_eq!(blocked_live.to_string(), "The ASB runtime file belongs to a running process.");

        // Malformed runtime file refuses to start and keeps the file.
        fs::write(&prep.file, "not-json").unwrap();
        #[cfg(unix)]
        chmod(&prep.file, 0o600);
        let malformed = prepare_instance_runtime::<fn(ServiceRuntime) -> std::future::Ready<bool>, _>(
            &env_rt,
            Platform::Linux,
            home,
            None,
            &RuntimeHooks::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(malformed.to_string(), "ASB kept an invalid service.json. Remove it before starting ASB.");

        // Unsafe existing folder permissions with existing runtime file refuses before chmod.
        #[cfg(unix)]
        {
            chmod(&prep.directory, 0o755);
            let unsafe_dir = prepare_instance_runtime::<fn(ServiceRuntime) -> std::future::Ready<bool>, _>(
                &env_rt,
                Platform::Linux,
                home,
                None,
                &RuntimeHooks::default(),
            )
            .await
            .unwrap_err();
            assert_eq!(
                unsafe_dir.to_string(),
                "ASB kept an invalid service.json. Check its runtime folder permissions."
            );
            chmod(&prep.directory, 0o700);
        }
    });
}

#[test]
fn protect_windows_folder_matches_asb_windows_test_102() {
    // Missing USERNAME warns and runs nothing.
    let logs = RefCell::new(Vec::<String>::new());
    let called = Mutex::new(Vec::<(String, Vec<String>, bool)>::new());
    let runner = |program: &str, args: &[&str], options: &RunOptions| -> Result<RunOutput, RunError> {
        called.lock().unwrap().push((
            program.to_owned(),
            args.iter().map(|s| (*s).to_owned()).collect(),
            options.windows_hide,
        ));
        Ok(RunOutput::default())
    };
    let ok = protect_windows_folder("C:\\Users\\demo\\AppData\\Local\\asb\\run", &Env::new(), &runner, |m| {
        logs.borrow_mut().push(m.to_owned());
    });
    assert!(!ok);
    assert!(called.lock().unwrap().is_empty());
    assert_eq!(
        *logs.borrow(),
        vec!["ASB cannot limit C:\\Users\\demo\\AppData\\Local\\asb\\run to this user: USERNAME is not set."]
    );

    // USERDOMAIN alone is no user.
    let domain = env_with(&[("USERDOMAIN", "WORKPC")]);
    assert!(!protect_windows_folder("C:\\run", &domain, &runner, |m| logs.borrow_mut().push(m.to_owned())));
    assert!(called.lock().unwrap().is_empty());
    assert_eq!(logs.borrow()[1], "ASB cannot limit C:\\run to this user: USERNAME is not set.");

    // With USERDOMAIN and USERNAME, calls icacls with DOMAIN\USER:(OI)(CI)F and windowsHide=true.
    logs.borrow_mut().clear();
    let env = env_with(&[("USERDOMAIN", "WORKPC"), ("USERNAME", "alice")]);
    let ok = protect_windows_folder("C:\\run", &env, &runner, |m| logs.borrow_mut().push(m.to_owned()));
    assert!(ok);
    assert!(logs.borrow().is_empty());
    assert_eq!(
        *called.lock().unwrap(),
        vec![(
            "icacls".to_owned(),
            vec![
                "C:\\run".to_owned(),
                "/inheritance:r".to_owned(),
                "/grant:r".to_owned(),
                "WORKPC\\alice:(OI)(CI)F".to_owned(),
            ],
            true,
        )]
    );

    // Without USERDOMAIN, grants USERNAME alone.
    called.lock().unwrap().clear();
    let env_no_domain = env_with(&[("USERNAME", "alice")]);
    assert!(protect_windows_folder("C:\\run", &env_no_domain, &runner, |_| {}));
    assert_eq!(called.lock().unwrap()[0].1[3], "alice:(OI)(CI)F");

    // Failed icacls logs warning and returns false.
    let fail_runner = |_: &str, _: &[&str], _: &RunOptions| -> Result<RunOutput, RunError> {
        Err(RunError { message: "Access is denied.".to_owned(), ..RunError::default() })
    };
    let ok = protect_windows_folder("C:\\run", &env, &fail_runner, |m| logs.borrow_mut().push(m.to_owned()));
    assert!(!ok);
    assert_eq!(*logs.borrow(), vec!["ASB cannot limit C:\\run to this user: Access is denied."]);
}

#[test]
fn request_instance_headers_five_error_texts_find_running_service_and_api() {
    run_local(async {
        // 1. Valid reply + verify headers (Origin, Host, X-ASB-Source-Token, Connection: close, no override).
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::task::spawn_local(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = r#"{"ok":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
            req
        });
        let runtime = ServiceRuntime { pid: 1, port, source_token: TOKEN_A.to_owned() };
        let reply = request_instance(
            &runtime,
            "/api/health",
            RequestOptions {
                method: "POST",
                body: Some(js::parse_lossless(r#"{"a":1}"#).unwrap()),
                headers: vec![("origin", "http://evil.invalid".into()), ("x-custom", "yes".into())],
                ..RequestOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(reply.status_code, 200);
        assert_eq!(reply.body.get("ok"), Some(&Lossless::Bool(true)));
        let raw_req = server.await.unwrap();
        assert!(raw_req.contains(&format!("origin: http://127.0.0.1:{port}\r\n")), "{raw_req}");
        assert!(raw_req.contains(&format!("X-ASB-Source-Token: {TOKEN_A}\r\n")), "{raw_req}");
        assert!(raw_req.contains("x-custom: yes\r\n"), "{raw_req}");
        assert!(raw_req.contains("connection: close\r\n"), "{raw_req}");
        assert!(!raw_req.contains("evil.invalid"), "{raw_req}");

        // 2. CONNECT_FAILED on closed port.
        let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = unused.local_addr().unwrap().port();
        drop(unused);
        let closed_rt = ServiceRuntime { pid: 1, port: closed_port, source_token: TOKEN_A.to_owned() };
        assert_eq!(
            request_instance(&closed_rt, "/api/health", RequestOptions::default()).await.unwrap_err(),
            InstanceError::CONNECT_FAILED
        );

        // 3. TIMEOUT on silent server.
        let silent_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent_port = silent_listener.local_addr().unwrap().port();
        let _silent = tokio::task::spawn_local(async move {
            let (_s, _) = silent_listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let silent_rt = ServiceRuntime { pid: 1, port: silent_port, source_token: TOKEN_A.to_owned() };
        assert_eq!(
            request_instance(
                &silent_rt,
                "/api/health",
                RequestOptions { timeout: Duration::from_millis(80), ..RequestOptions::default() }
            )
            .await
            .unwrap_err(),
            InstanceError::TIMEOUT
        );

        // 4. TOO_LARGE when body exceeds max_bytes.
        let big_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let big_port = big_listener.local_addr().unwrap().port();
        tokio::task::spawn_local(async move {
            let (mut s, _) = big_listener.accept().await.unwrap();
            let mut b = [0u8; 1024];
            let _ = s.read(&mut b).await;
            let body = format!("\"{}\"", "x".repeat(200));
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            let _ = s.write_all(resp.as_bytes()).await;
        });
        let big_rt = ServiceRuntime { pid: 1, port: big_port, source_token: TOKEN_A.to_owned() };
        assert_eq!(
            request_instance(&big_rt, "/x", RequestOptions { max_bytes: 50, ..RequestOptions::default() })
                .await
                .unwrap_err(),
            InstanceError::TOO_LARGE
        );

        // 5. INVALID_JSON when body is not JSON.
        let bad_json_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad_json_port = bad_json_listener.local_addr().unwrap().port();
        tokio::task::spawn_local(async move {
            let (mut s, _) = bad_json_listener.accept().await.unwrap();
            let mut b = [0u8; 1024];
            let _ = s.read(&mut b).await;
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nnot").await;
        });
        let bad_json_rt = ServiceRuntime { pid: 1, port: bad_json_port, source_token: TOKEN_A.to_owned() };
        assert_eq!(
            request_instance(&bad_json_rt, "/x", RequestOptions::default()).await.unwrap_err(),
            InstanceError::INVALID_JSON
        );

        // 6. READ_FAILED when connection drops mid-body after response head.
        let cut_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cut_port = cut_listener.local_addr().unwrap().port();
        tokio::task::spawn_local(async move {
            let (mut s, _) = cut_listener.accept().await.unwrap();
            let mut b = [0u8; 1024];
            let _ = s.read(&mut b).await;
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{\"ok\":").await;
            drop(s);
        });
        let cut_rt = ServiceRuntime { pid: 1, port: cut_port, source_token: TOKEN_A.to_owned() };
        assert_eq!(
            request_instance(&cut_rt, "/x", RequestOptions::default()).await.unwrap_err(),
            InstanceError::READ_FAILED
        );

        // 7. find_running_service (`/api/service` with matching pid) and api() error formatting.
        let api_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_port = api_listener.local_addr().unwrap().port();
        tokio::task::spawn_local(async move {
            for response in [
                "HTTP/1.1 200 OK\r\nContent-Length: 24\r\n\r\n{\"service\":true,\"pid\":1}",
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 18\r\n\r\n{\"error\":\"Denied\"}",
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 2\r\n\r\n{}",
            ] {
                let (mut s, _) = api_listener.accept().await.unwrap();
                let mut b = [0u8; 1024];
                let _ = s.read(&mut b).await;
                let _ = s.write_all(response.as_bytes()).await;
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        let (env, file) = env_of_home(dir.path());
        fs::write(&file, format!("{{\"schema\":1,\"pid\":1,\"port\":{api_port},\"sourceToken\":\"{TOKEN_A}\"}}\n"))
            .unwrap();
        #[cfg(unix)]
        chmod(&file, 0o600);

        let found = find_running_service(&env, Platform::CURRENT, home).await.unwrap();
        assert_eq!(found.port, api_port);
        assert_eq!(api(&found, "/x", "GET", None).await.unwrap_err(), "Denied");
        assert_eq!(api(&found, "/x", "GET", None).await.unwrap_err(), "ASB returned HTTP 500.");
    });
}

/// Each text is the one of `requestInstance` under Node.js 24 for the same bytes.
#[test]
fn a_damaged_reply_has_the_text_of_node() {
    const HEAD: &str = "HTTP/1.1 200 OK\r\n";
    let connect = Err(InstanceError::CONNECT_FAILED);
    let cases = [
        ("transfer-encoding: chunked\r\n\r\nzz\r\n{}\r\n0\r\n\r\n", connect.clone()),
        ("content-length: 50\r\n\r\n{\"a\":1}", Err(InstanceError::READ_FAILED)),
        ("transfer-encoding: chunked\r\n\r\n5\r\n{\"a\"", Err(InstanceError::READ_FAILED)),
        ("\r\n{\"a\":1}", Ok((200, r#"{"a":1}"#))),
        ("content-length: 5\r\n", connect.clone()),
        ("content-length: 2\r\n\r\n{}HTTP/1.1 garbage", connect.clone()),
        ("content-length: 5\r\n\r\n\u{feff}{}", Err(InstanceError::INVALID_JSON)),
        ("content-length: x\r\n\r\n{}", connect.clone()),
        ("content-length: 2\r\ncontent-length: 3\r\n\r\n{}x", connect.clone()),
    ]
    .map(|(rest, expected)| (format!("{HEAD}{rest}"), expected));
    let others = [
        ("hello\r\n\r\n", connect.clone()),
        ("", connect),
        ("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}", Ok((200, "{}"))),
        ("HTTP/1.1 101 Switching\r\nupgrade: x\r\nconnection: upgrade\r\n\r\n{}", Err(InstanceError::TIMEOUT)),
        ("HTTP/1.1 204 No\r\n\r\n", Err(InstanceError::INVALID_JSON)),
        ("HTTP/1.1 503 X\r\ncontent-length: 2\r\n\r\n[]", Ok((503, "[]"))),
    ]
    .map(|(text, expected)| (text.to_owned(), expected));
    run_local(async {
        for (text, expected) in cases.into_iter().chain(others) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let bytes = text.clone();
            tokio::task::spawn_local(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let _ = socket.read(&mut [0; 4096]).await;
                let _ = socket.write_all(bytes.as_bytes()).await;
                let _ = socket.shutdown().await;
                // The end of the socket is no reset while Node.js would still have it.
                let _ = socket.read(&mut [0; 16]).await;
            });
            let runtime = ServiceRuntime { pid: 1, port, source_token: TOKEN_A.to_owned() };
            let options = RequestOptions { timeout: Duration::from_millis(700), ..RequestOptions::default() };
            let reply = request_instance(&runtime, "/x", options).await;
            let reply = reply.map(|reply| (reply.status_code, js::stringify_lossless(&reply.body)));
            assert_eq!(reply, expected.map(|(status, body)| (status, body.to_owned())), "{text:?}");
        }
    });
}

/// An error of the socket goes to the request in Node.js, also after the head. Only an end in the middle of a body has the other text.
#[test]
fn a_reset_after_the_head_of_a_reply_is_a_failed_connection() {
    run_local(async {
        for body in ["", "{\"a\":"] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::task::spawn_local(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                socket.readable().await.unwrap();
                let head = format!("HTTP/1.1 200 OK\r\ncontent-length: 50\r\n\r\n{body}");
                socket.write_all(head.as_bytes()).await.unwrap();
                // The request stays unread, so the close is a reset.
            });
            let runtime = ServiceRuntime { pid: 1, port, source_token: TOKEN_A.to_owned() };
            let reply = request_instance(&runtime, "/x", RequestOptions::default()).await;
            let error = reply.unwrap_err();
            // macOS can give the end of the connection in place of the reset.
            let is_cut = cfg!(target_os = "macos") && error.to_string().contains("Cannot read");
            assert!(error == InstanceError::CONNECT_FAILED || is_cut, "{body:?} {error:?}");
        }
    });
}

/// `asb-win32-files.test.mjs` 22, 38, and 56, with the rules of this system: only Windows asks the engine of a process that lives, and each system asks
/// when the signal is denied.
#[test]
fn a_saved_process_counts_by_the_answer_of_its_engine_where_its_number_can_belong_to_another_program() {
    const RUNNING: Option<&str> = Some("The ASB runtime file belongs to a running process.");
    run_local(async {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        let (env, file) = env_of_home(dir.path());
        let saved = ServiceRuntime { pid: 4044, port: 4629, source_token: TOKEN_A.to_owned() };
        let text = format!("{{\"schema\":1,\"pid\":4044,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}");
        let write = |file: &str| {
            fs::write(file, &text).unwrap();
            #[cfg(unix)]
            chmod(file, 0o600);
        };
        write(&file);
        let is_windows = cfg!(windows);
        for (code, answer, error, is_asked) in [
            (None, true, RUNNING, is_windows),
            (None, false, if is_windows { None } else { RUNNING }, is_windows),
            (Some("EPERM"), true, RUNNING, true),
            (Some("EPERM"), false, None, true),
            (Some("ESRCH"), true, None, false),
            (Some("EINVAL"), false, Some("kill EINVAL"), false),
        ] {
            let asked = RefCell::new(Vec::new());
            let answers = |runtime: ServiceRuntime| {
                asked.borrow_mut().push(runtime);
                std::future::ready(answer)
            };
            let pid_error = |pid: u32| {
                assert_eq!(pid, 4044);
                code.map(str::to_owned)
            };
            let hooks = RuntimeHooks { pid_error: Some(&pid_error), ..RuntimeHooks::default() };
            let prepared = prepare_instance_runtime(&env, Platform::CURRENT, home, Some(answers), &hooks).await;
            match error {
                Some(error) => assert_eq!(prepared.unwrap_err().to_string(), error, "{code:?} {answer}"),
                None => assert_eq!(prepared.unwrap().previous.unwrap(), text.as_bytes(), "{code:?} {answer}"),
            }
            assert_eq!(*asked.borrow(), if is_asked { vec![saved.clone()] } else { Vec::new() }, "{code:?} {answer}");
        }
        // A link is no record, also on Windows.
        let other = dir.path().join("other.json");
        write(other.to_str().unwrap());
        fs::remove_file(&file).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, &file).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&other, &file).unwrap();
        let answers = Some(|_: ServiceRuntime| std::future::ready(false));
        let linked = prepare_instance_runtime(&env, Platform::CURRENT, home, answers, &RuntimeHooks::default()).await;
        assert_eq!(linked.unwrap_err().to_string(), "ASB kept an invalid service.json. Remove it before starting ASB.");
        assert_eq!(fs::read_to_string(&other).unwrap(), text);
    });
}

/// `asb-service.test.mjs` 404 and 434: the private folders and the private record
#[cfg(unix)]
#[test]
fn with_no_absolute_runtime_folder_the_record_goes_into_private_folders_of_the_state() {
    use std::os::unix::fs::PermissionsExt;
    run_local(async {
        for runtime_folder in ["", "relative"] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().to_str().unwrap();
            let at = |name: &str| format!("{home}/{name}");
            let env = env_with(&[("XDG_RUNTIME_DIR", runtime_folder), ("XDG_STATE_HOME", &at("state"))]);
            let answers = || Some(|_: ServiceRuntime| std::future::ready(false));
            let hooks = RuntimeHooks::default();
            let prepared = prepare_instance_runtime(&env, Platform::Linux, home, answers(), &hooks).await.unwrap();
            let runtime = ServiceRuntime { pid: 1, port: 4629, source_token: TOKEN_A.to_owned() };
            publish_instance_runtime(&prepared, &runtime, None).unwrap();
            assert_eq!(read_service_runtime(&env, Platform::Linux, home), Some(runtime));
            let mode = |name: &str| fs::symlink_metadata(at(name)).unwrap().permissions().mode() & 0o777;
            let modes = ["state/asb", "state/asb/run", "state/asb/run/service.json"].map(mode);
            assert_eq!(modes, [0o700, 0o700, 0o600]);

            fs::create_dir_all(at("elsewhere")).unwrap();
            fs::create_dir_all(at("parent")).unwrap();
            chmod(at("elsewhere"), 0o700);
            std::os::unix::fs::symlink(at("elsewhere"), at("parent/asb")).unwrap();
            let env = env_with(&[("XDG_RUNTIME_DIR", runtime_folder), ("XDG_STATE_HOME", &at("parent"))]);
            let linked = prepare_instance_runtime(&env, Platform::Linux, home, answers(), &hooks).await.unwrap_err();
            assert_eq!(
                linked.to_string(),
                format!("ASB will not use a missing, linked, or foreign runtime folder: {}", at("parent/asb"))
            );
            assert_eq!(asb_core::folder::read_dir_sorted(at("elsewhere")).unwrap(), Vec::<String>::new());
        }
    });
}

/// `asb-service.test.mjs` 510
#[test]
fn only_the_own_answer_of_a_service_engine_finds_it() {
    run_local(async {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        let (env, file) = env_of_home(dir.path());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        fs::write(&file, format!("{{\"schema\":1,\"pid\":7,\"port\":{port},\"sourceToken\":\"{TOKEN_A}\"}}\n"))
            .unwrap();
        #[cfg(unix)]
        chmod(&file, 0o600);
        let own = r#"{"service":true,"pid":7}"#;
        let replies = [
            (200, own.to_owned(), true),
            (200, r#"{"service":false,"pid":7}"#.to_owned(), false),
            (200, r#"{"service":true,"pid":8}"#.to_owned(), false),
            (200, "{".to_owned(), false),
            (200, "x".repeat(5000), false),
            // A good answer above the limit of 4,096 bytes
            (200, format!("{own}{}", " ".repeat(4096)), false),
            (403, own.to_owned(), false),
            // No answer
            (0, String::new(), false),
        ];
        for (status, body, is_found) in replies {
            let find = find_running_service(&env, Platform::CURRENT, home);
            let answer = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = vec![0; 4096];
                let length = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..length]);
                assert!(request.starts_with("GET /api/service HTTP/1.1\r\n"), "{request}");
                assert!(request.contains(&format!("X-ASB-Source-Token: {TOKEN_A}\r\n")), "{request}");
                if status != 0 {
                    let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n", body.len());
                    socket.write_all(format!("{head}{body}").as_bytes()).await.unwrap();
                }
                // The client ends the connection.
                let _ = socket.read(&mut [0; 16]).await;
            };
            let (found, ()) = tokio::join!(find, answer);
            assert_eq!(found.is_some(), is_found, "{status} {}", &body[..body.len().min(40)]);
        }
    });
}
