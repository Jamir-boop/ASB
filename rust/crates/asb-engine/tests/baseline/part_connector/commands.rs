//! The commands of `test/asb-connector.test.mjs` that need no certificate, and `run`.

use asb_engine::connector::cli::LOCAL_CHECK_MS;
use asb_engine::http::{Request, Response, ServerSettings};
use tokio::net::TcpListener;

use super::*;
#[cfg(unix)]
use crate::support::in_own_process;
use asb_core::safe_file::set_mode;

const PAIRED: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

/// A port that was free a moment ago.
async fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port()
}

fn on_port(port: u16, connectors: Value) -> Value {
    json!({ "schema": 2, "port": port, "connectors": connectors })
}

#[test]
fn a_connector_file_that_is_not_valid_stops_pair_and_keeps_its_secrets() {
    let folder = short_folder();
    let cli = Cli::new(folder.path().to_str().unwrap());
    let text = r#"{"schema":2,"port":4631,"connectors":{"Bad Label":{}}}"#;
    cli.write_config(&js::parse(text).unwrap());
    assert_eq!(limited(cli.run(&["pair"])), 1);
    assert!(cli.err.all().join("\n").contains("is not a valid connector file"));
    assert_eq!(std::fs::read_to_string(cli.config_file()).unwrap(), text);
}

#[test]
fn list_with_no_file_says_the_connector_is_not_paired() {
    let folder = short_folder();
    let cli = Cli::new(folder.path().to_str().unwrap());
    assert_eq!(limited(cli.run(&["list"])), 0);
    assert_eq!(cli.out.all(), ["The connector is not paired."]);
}

/// CON-485: a link is read as its target, and the next write puts a file of the owner in its place.
#[cfg(unix)]
#[test]
fn a_write_replaces_a_link_to_the_config_and_not_its_target() {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = short_folder();
    let cli = Cli::new(folder.path().to_str().unwrap());
    let target = at(&cli.home, "target.json");
    let text = js::stringify(&three_accounts());
    std::fs::write(&target, &text).unwrap();
    std::fs::create_dir_all(at(&cli.home, "config/asb")).unwrap();
    std::os::unix::fs::symlink(&target, cli.config_file()).unwrap();
    assert_eq!(limited(cli.run(&["rename", "--name", "work", "--title", "New"])), 0);
    let info = std::fs::symlink_metadata(cli.config_file()).unwrap();
    assert!(info.is_file() && info.permissions().mode() & 0o777 == 0o600);
    assert_eq!(read_json(cli.config_file())["connectors"]["work"]["title"], "New");
    assert_eq!(std::fs::read_to_string(target).unwrap(), text);
}

/// Finding 20: each request of `check` waits until the requests of all labels are there.
#[test]
fn check_asks_for_all_labels_at_the_same_time() {
    limited(async {
        let folder = short_folder();
        let cli = Cli::new(folder.path().to_str().unwrap());
        let all = Rc::new(tokio::sync::Barrier::new(3));
        let handler = move |_: Request, response: Response| {
            let all = all.clone();
            async move {
                all.wait().await;
                response.send(asb_engine::http::Reply::new(200).sized(r#"{"result":{"tools":[]}}"#));
            }
        };
        let address = ([127, 0, 0, 1], 0).into();
        let server = Server::listen(address, ServerSettings::LOOPBACK, None, handler).await.unwrap();
        cli.write_config(&on_port(server.address().port(), three_accounts()["connectors"].clone()));
        assert_eq!(cli.run(&["check"]).await, 0);
        let local: Vec<_> = cli.out.all().into_iter().filter(|line| line.contains("  local  ")).collect();
        assert!(local.len() == 3 && local.iter().all(|line| line.contains("  ok  ")), "{local:?}");
    });
    assert_eq!(LOCAL_CHECK_MS, 3_000);
}

/// `run` in the same thread as its test, with the end by `stop`.
struct Running {
    cli: Rc<Cli>,
    _folder: TempDir,
    port: u16,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<i32>,
}

/// Starts `run` after `prepare`, which gets the home folder.
async fn start_run(connectors: Value, prepare: impl FnOnce(&str)) -> Running {
    start_run_until(connectors, prepare, true).await
}

/// `has_stop` is false for a `run` that waits for a signal.
async fn start_run_until(connectors: Value, prepare: impl FnOnce(&str), has_stop: bool) -> Running {
    let folder = short_folder();
    let cli = Rc::new(Cli::new(folder.path().to_str().unwrap()));
    let port = free_port().await;
    cli.write_config(&on_port(port, connectors));
    prepare(&cli.home);
    let (stop, stopped) = oneshot::channel();
    let own = cli.clone();
    let task = tokio::task::spawn_local(async move { own.run_with(&["run"], &[], has_stop.then_some(stopped)).await });
    until(|| !cli.out.all().is_empty() || !cli.err.all().is_empty()).await;
    Running { cli, _folder: folder, port, stop, task }
}

impl Running {
    async fn ping(&self, letter: &str) -> u16 {
        request(self.port, "POST", &format!("/mcp/{}", secret(letter)), &[], PAIRED).await.status
    }

    async fn stop(self) -> (i32, Rc<Cli>, TempDir) {
        self.stop.send(()).unwrap();
        (self.task.await.unwrap(), self.cli, self._folder)
    }
}

/// Findings 1 to 3 and 12: `run` tells what it does, removes the old lists of Claude Duet, sees a changed file, keeps the last good one, and saves the
/// counts at its end.
#[test]
fn run_serves_the_config_of_the_moment_and_saves_the_counts_at_its_end() {
    limited(async {
        let one = json!({ "default": entry("a", json!({})) });
        let run = start_run(one, |home| {
            std::fs::create_dir_all(at(home, "state/asb/duet")).unwrap();
            std::fs::write(at(home, "state/asb/duet/default.json"), "{}").unwrap();
        })
        .await;
        let port = run.port;
        let listening =
            format!("ASB connector: listening on http://127.0.0.1:{port} for 1 label(s). Stop it with Ctrl+C.");
        assert_eq!((run.cli.out.all(), run.cli.err.all()), (vec![listening], Vec::new()));
        assert!(!std::path::Path::new(&at(&run.cli.home, "state/asb/duet")).exists());
        assert_eq!((run.ping("a").await, run.ping("c").await), (200, 404));
        // A label that was paired later works at once.
        run.cli.write_config(&on_port(port, three_accounts()["connectors"].clone()));
        assert_eq!(run.ping("c").await, 200);
        // A bad file keeps the last good config, and `run` tells it once.
        let file = run.cli.config_file();
        std::fs::write(&file, r#"{"schema":2"#).unwrap();
        assert_eq!((run.ping("a").await, run.ping("c").await), (200, 200));
        let bad = format!(
            "asb connector: {file} is not a valid connector file. Fix it or remove it. Keeping the last good config."
        );
        assert_eq!(run.cli.err.all(), [bad]);
        run.cli.write_config(&on_port(port, three_accounts()["connectors"].clone()));
        let (code, cli, _folder) = run.stop().await;
        assert_eq!(code, 0);
        let usage = read_json(at(&cli.home, "state/asb/connector-usage.json"));
        let count = |label: &str| usage["labels"][label]["requestCount"].clone();
        assert_eq!((count("default"), count("work")), (json!(2), json!(2)));
        assert!(!js::stringify(&usage).contains(&secret("a")));
    });
}

/// Finding 1: an engine that does not answer changes nothing; the addresses of its answer replace the ones of the file.
#[test]
#[cfg_attr(windows, ignore = "the file of the engine has the private mode of Linux")]
fn run_keeps_the_saved_gateway_until_the_engine_gives_another_one() {
    limited(async {
        let phone = Rc::new(RefCell::new((500_u16, json!({ "error": "x" }))));
        let given = phone.clone();
        let handler = move |_: Request, response: Response| {
            let (status, body) = given.borrow().clone();
            async move {
                response.send(asb_engine::http::Reply::new(status).sized(js::stringify(&body)));
            }
        };
        let address = ([127, 0, 0, 1], 0).into();
        let engine = Server::listen(address, ServerSettings::LOOPBACK, None, handler).await.unwrap();
        let closed = free_port().await;
        let one = json!({ "default": entry("a", json!({ "gatewayPort": closed })) });
        let run = start_run(one, |home| write_service_file(home, engine.address().port())).await;
        let board = async || {
            let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"board"}}"#;
            let reply = request(run.port, "POST", &format!("/mcp/{}", secret("a")), &[], body).await.json();
            str(&reply["result"]["content"][0]["text"]).to_owned()
        };
        let refused = format!("Cannot reach ASB on the PC: connect ECONNREFUSED 127.0.0.1:{closed}");
        assert_eq!(board().await, refused);
        // The config loads again only when its file changes. An answer with no list of addresses keeps the saved ones too.
        let reload = |extra: Value| {
            let mut value = on_port(run.port, json!({ "default": entry("a", json!({ "gatewayPort": closed })) }));
            value["note"] = extra;
            run.cli.write_config(&value);
        };
        phone.replace((200, json!({ "fingerprint": "a".repeat(64), "port": 1, "listening": [] })));
        reload(json!("a"));
        assert_eq!(board().await, refused);
        // The answer has two entries, and one of them has no address.
        let listening = json!([{ "address": "127.0.0.2" }, {}]);
        phone.replace((200, json!({ "fingerprint": "a".repeat(64), "port": closed, "listening": listening })));
        reload(json!("ab"));
        assert_eq!(board().await, format!("Cannot reach ASB on the PC: connect ECONNREFUSED 127.0.0.2:{closed}"));
        // Another certificate is another gateway.
        phone.replace((200, json!({ "fingerprint": "b".repeat(64), "port": closed, "listening": listening })));
        reload(json!("abc"));
        assert_eq!(board().await, refused);
        assert_eq!(run.stop().await.0, 0);
    });
}

/// Finding 46: with a file in place of the inbox folder, 1.26 prints the error, not that it listens, and serves on.
#[test]
fn run_goes_on_when_the_inbox_folder_is_a_file() {
    limited(async {
        let one = json!({ "default": entry("a", json!({})) });
        let run = start_run(one, |home| {
            std::fs::create_dir_all(at(home, "state/asb")).unwrap();
            std::fs::write(at(home, "state/asb/connector-inbox"), "x").unwrap();
            std::fs::create_dir(at(home, "state/asb/connector-usage.json")).unwrap();
        })
        .await;
        let folder = at(&run.cli.home, "state/asb/connector-inbox");
        let error = format!("asb connector: EEXIST: file already exists, mkdir '{folder}'");
        assert_eq!((run.cli.out.all(), run.cli.err.all()), (Vec::new(), vec![error]));
        assert_eq!(run.ping("a").await, 200);
        assert!(!run.task.is_finished());
        // Finding 2: a line of the events, and the one of the counts.
        let path = format!("/mcp/{}", secret("a"));
        let subscribe = r#"{"jsonrpc":"2.0","id":1,"method":"events/subscribe","params":{"name":"x"}}"#;
        assert_eq!(request(run.port, "POST", &path, &[], subscribe).await.status, 200);
        assert_eq!(run.cli.err.all()[1..], ["ASB connector: events default subscribe failed unknown_event"]);
        let hello = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
        assert_eq!(request(run.port, "POST", &path, &[], hello).await.status, 200);
        assert_eq!(run.cli.err.all()[2..], ["asb connector: Cannot save the usage of the accounts."]);
        run.stop().await;
    });
}

#[test]
fn run_tells_that_its_port_is_in_use() {
    limited(async {
        let folder = short_folder();
        let cli = Cli::new(folder.path().to_str().unwrap());
        let used = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = used.local_addr().unwrap().port();
        cli.write_config(&on_port(port, json!({ "default": entry("a", json!({})) })));
        assert_eq!(cli.run(&["run"]).await, 1);
        assert_eq!(cli.err.all(), [format!("asb connector: Port {port} is in use.")]);
    });
}

/// The baseline test starts the script. Here the process of this one test is the service, and it sends the signal to itself.
#[cfg(unix)]
#[test]
fn asb_connector_run_saves_the_usage_file_in_its_state_folder_and_saves_what_is_left_when_it_stops() {
    const NAME: &str = concat!(
        "part_connector::commands::",
        "asb_connector_run_saves_the_usage_file_in_its_state_folder_and_saves_what_is_left_when_it_stops"
    );
    if in_own_process(NAME, &[]).is_none() {
        return;
    }
    limited(async {
        let folder = short_folder();
        let cli = Rc::new(Cli::new(folder.path().to_str().unwrap()));
        let port = free_port().await;
        cli.write_config(&on_port(port, json!({ "default": entry("a", json!({})) })));
        let own = cli.clone();
        let task = tokio::task::spawn_local(async move { own.run(&["run"]).await });
        until(|| cli.out.all().iter().any(|line| line.contains("listening on"))).await;
        let path = format!("/mcp/{}", secret("a"));
        let hello = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"claude-ai"}}}"#;
        request(port, "POST", &path, &[], hello).await;
        let usage = || {
            let file = at(&cli.home, "state/asb/connector-usage.json");
            assert!(!std::fs::read_to_string(&file).unwrap().contains(&secret("a")));
            read_json(file)["labels"]["default"].clone()
        };
        assert_eq!((&usage()["requestCount"], &usage()["lastClient"]), (&json!(1), &json!("claude-ai")));
        assert!(usage()["lastRequestAtMs"].as_u64().unwrap() > 0);
        // These two requests wait for the 5 s timer. A stop saves them at once.
        request(port, "POST", &path, &[], PAIRED).await;
        request(port, "GET", &path, &[], "").await;
        assert_eq!(usage()["requestCount"], 1);
        let own_pid = rustix::process::getpid();
        rustix::process::kill_process(own_pid, rustix::process::Signal::TERM).unwrap();
        assert_eq!(task.await.unwrap(), 0);
        assert_eq!((&usage()["requestCount"], &usage()["lastClient"]), (&json!(3), &json!("claude-ai")));
        let printed = [cli.out.all(), cli.err.all()].concat().join("\n");
        assert!(!printed.contains(&secret("a")));
    });
}

/// C-01: a second equal signal ends the connector by this signal, also while it waits for a request.
#[cfg(unix)]
#[test]
fn a_second_equal_signal_ends_run() {
    use std::os::unix::process::ExitStatusExt as _;
    const NAME: &str = "part_connector::commands::a_second_equal_signal_ends_run";
    const CHILD: &str = "ASB_TEST_CONNECTOR_SIGNALS";
    if std::env::var_os(CHILD).is_none() {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", NAME, "--nocapture"]).env(CHILD, "1");
        let output = crate::support::output_of(&mut command).unwrap();
        assert_eq!(output.status.signal(), Some(libc::SIGTERM), "{}", String::from_utf8_lossy(&output.stdout));
        return;
    }
    limited(async {
        let one = json!({ "default": entry("a", json!({})) });
        let run = start_run_until(one.clone(), |_| {}, false).await;
        assert_eq!(run.ping("a").await, 200);
        // The save at the end reads the changed config, and for this it asks an engine that never answers: `run` still stops at the second signal.
        let engine = TcpListener::bind("127.0.0.1:0").await.unwrap();
        write_service_file(&run.cli.home, engine.local_addr().unwrap().port());
        let mut changed = on_port(run.port, one);
        changed["note"] = "x".into();
        run.cli.write_config(&changed);
        let end = || rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::TERM).unwrap();
        end();
        let _asked = engine.accept().await.unwrap();
        // The process ends with no cleanup.
        std::fs::remove_dir_all(&run.cli.home).unwrap();
        end();
        let _ = run.task.await;
        panic!("the second signal did not end the process");
    });
}

/// R1: SIGTERM while the gateway holds the board request of a `send_message` closes the client socket at once,
/// stops accepting new requests, and still lets the in-flight `send_message` send its POST.
#[cfg(unix)]
#[test]
fn sigterm_during_send_message_still_sends_the_post() {
    use asb_engine::http::tls;
    const NAME: &str = "part_connector::commands::sigterm_during_send_message_still_sends_the_post";
    if in_own_process(NAME, &[]).is_none() {
        return;
    }
    limited(async {
        let board_seen = Rc::new(tokio::sync::Notify::new());
        let board_release = Rc::new(tokio::sync::Notify::new());
        let posted = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
        let (bs, br, ps) = (board_seen.clone(), board_release.clone(), posted.clone());
        let gateway_id = crate::http::identity(&["gateway"]);
        let pin = tls::fingerprint(&gateway_id.chain[0]);
        let tls_cfg = tls::server_config(&gateway_id).unwrap();
        let gateway = Server::listen(
            ([127, 0, 0, 1], 0).into(),
            ServerSettings::LOOPBACK,
            Some(tls_cfg),
            move |mut req: Request, response: Response| {
                let (bs, br, ps) = (bs.clone(), br.clone(), ps.clone());
                async move {
                    let body = req.body.bytes(usize::MAX).await.unwrap();
                    let route = format!("{} {}", req.method, req.target);
                    if route == "GET /phone/v1/dashboard" {
                        bs.notify_one();
                        br.notified().await;
                        let board = json!({ "threads": [{
                            "id": "s1", "title": "S1", "provider": "codex", "state": "idle",
                            "canMessage": true, "reference": "asb:1a2b/s1xxxxxx"
                        }] });
                        response.send(asb_engine::http::Reply::new(200).sized(js::stringify(&board)));
                    } else {
                        ps.borrow_mut().push((route, String::from_utf8_lossy(&body).into_owned()));
                        response.send(asb_engine::http::Reply::new(200).sized(r#"{"sent":true}"#));
                    }
                }
            },
        )
        .await
        .unwrap();
        let one = json!({
            "default": entry("a", json!({ "gatewayPort": gateway.address().port(), "fingerprint": pin }))
        });
        let run = start_run_until(one, |_| {}, false).await;
        let port = run.port;
        let client_done = tokio::task::spawn_local(async move {
            let body = js::stringify(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "send_message", "arguments": { "session_id": "asb:1a2b/s1xxxxxx", "text": "Still sent" } }
            }));
            request(port, "POST", &format!("/mcp/{}", secret("a")), &[], &body).await
        });
        board_seen.notified().await;
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::TERM).unwrap();
        // The client connection closes at once even though the gateway is still holding the dashboard response.
        let reply = client_done.await.unwrap();
        assert_eq!(reply.status, 0);
        // No new request is accepted while the open tool call finishes.
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
        board_release.notify_one();
        assert_eq!(run.task.await.unwrap(), 0);
        let sent = posted.borrow();
        assert_eq!(sent.len(), 1, "expected POST to /phone/v1/threads/s1/message, got {sent:?}");
        assert_eq!(sent[0].0, "POST /phone/v1/threads/s1/message");
        assert!(sent[0].1.contains("Still sent"), "{}", sent[0].1);
    });
}

/// R3: deleting `<state>/duet` tries `rmdir` first so a read-only parent keeps inner files and names `rmdir`,
/// `read-only` child folders report `unlink`, shut folders report `scandir`, and symlinks are not followed.
#[cfg(unix)]
#[test]
fn remove_old_duet_lists_matches_node_rm_order_and_errors() {
    use std::os::unix::fs::PermissionsExt as _;
    let chmod = |path: &str, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    limited(async {
        // 1. Read-only parent keeps inner files and reports `rmdir '<duet>'`.
        let folder = short_folder();
        let cli = Cli::new(folder.path().to_str().unwrap());
        let parent = at(&cli.home, "state/asb");
        let duet = at(&cli.home, "state/asb/duet");
        let inner = at(&cli.home, "state/asb/duet/a");
        std::fs::create_dir_all(&duet).unwrap();
        std::fs::write(&inner, "keep").unwrap();
        chmod(&parent, 0o500);
        let code = cli.run(&["unpair"]).await;
        let err = cli.err.all().join("\n");
        let still_there = std::path::Path::new(&inner).exists();
        chmod(&parent, 0o700);
        assert_eq!(code, 1);
        assert_eq!(err, format!("asb connector: EACCES: permission denied, rmdir '{duet}'"));
        assert!(still_there, "inner file must not be deleted when rmdir on read-only parent fails");

        // 2. Read-only child folder reports `unlink '<duet>/a/b'`, still deletes sibling `c`, and keeps `a/b`.
        let folder2 = short_folder();
        let cli2 = Cli::new(folder2.path().to_str().unwrap());
        let a_dir = at(&cli2.home, "state/asb/duet/a");
        let a_file = at(&cli2.home, "state/asb/duet/a/b");
        let c_dir = at(&cli2.home, "state/asb/duet/c");
        std::fs::create_dir_all(&a_dir).unwrap();
        std::fs::create_dir_all(&c_dir).unwrap();
        std::fs::write(&a_file, "x").unwrap();
        std::fs::write(at(&cli2.home, "state/asb/duet/c/d"), "x").unwrap();
        chmod(&a_dir, 0o500);
        let code2 = cli2.run(&["unpair"]).await;
        let err2 = cli2.err.all().join("\n");
        let c_gone = !std::path::Path::new(&c_dir).exists();
        let ab_kept = std::path::Path::new(&a_file).exists();
        chmod(&a_dir, 0o700);
        assert_eq!(code2, 1);
        assert_eq!(err2, format!("asb connector: EACCES: permission denied, unlink '{a_file}'"));
        assert!(c_gone && ab_kept, "c_gone={c_gone} ab_kept={ab_kept}");

        // 3. Shut folder reports `scandir '<duet>'`.
        let folder3 = short_folder();
        let cli3 = Cli::new(folder3.path().to_str().unwrap());
        let duet3 = at(&cli3.home, "state/asb/duet");
        std::fs::create_dir_all(&duet3).unwrap();
        std::fs::write(at(&cli3.home, "state/asb/duet/a"), "x").unwrap();
        chmod(&duet3, 0o000);
        let code3 = cli3.run(&["unpair"]).await;
        let err3 = cli3.err.all().join("\n");
        chmod(&duet3, 0o700);
        assert_eq!(code3, 1);
        assert_eq!(err3, format!("asb connector: EACCES: permission denied, scandir '{duet3}'"));

        // 4. Symlink to a directory is removed without touching its target.
        let folder4 = short_folder();
        let cli4 = Cli::new(folder4.path().to_str().unwrap());
        let duet4 = at(&cli4.home, "state/asb/duet");
        let keep = at(&cli4.home, "keep");
        std::fs::create_dir_all(&duet4).unwrap();
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::write(at(&cli4.home, "keep/x"), "safe").unwrap();
        std::os::unix::fs::symlink(&keep, at(&cli4.home, "state/asb/duet/link")).unwrap();
        assert_eq!(cli4.run(&["unpair"]).await, 0);
        assert!(!std::path::Path::new(&duet4).exists());
        assert_eq!(std::fs::read_to_string(at(&cli4.home, "keep/x")).unwrap(), "safe");
    });
}

/// Missing test half 1: `pair --message` is a usage error, and removing `connector.json` while `run` works ends all
/// labels at once.
#[test]
fn pair_rejects_unknown_message_option_and_run_drops_removed_config() {
    limited(async {
        let folder = short_folder();
        let cli = Cli::new(folder.path().to_str().unwrap());
        assert_eq!(cli.run(&["pair", "--message"]).await, 2);

        let one = json!({ "default": entry("a", json!({})) });
        let run = start_run(one, |_| {}).await;
        assert_eq!(run.ping("a").await, 200);
        std::fs::remove_file(run.cli.config_file()).unwrap();
        assert_eq!(run.ping("a").await, 404);
        assert_eq!(run.stop().await.0, 0);
    });
}

/// Missing test half 3: `check` with a public address whose certificate the system trusts reports HTTP 500, a non-tool
/// list reply, and a valid tool list without leaking secrets or URLs.
#[test]
fn check_with_trusted_public_certificate_reports_500_non_list_and_tools() {
    use asb_engine::http::tls;
    use base64::prelude::{BASE64_STANDARD, Engine as _};
    limited(async {
        let folder = short_folder();
        let mut cli = Cli::new(folder.path().to_str().unwrap());
        // Write the test root CA as PEM and trust it via NODE_EXTRA_CA_CERTS.
        let root_der = crate::http::identity(&["root"]).chain.remove(0);
        let root_pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            BASE64_STANDARD.encode(root_der.as_ref())
        );
        let ca_file = at(&cli.home, "ca.pem");
        std::fs::write(&ca_file, root_pem).unwrap();
        cli.env.insert("NODE_EXTRA_CA_CERTS".into(), ca_file);

        let reply_state = Rc::new(RefCell::new((500_u16, String::new())));
        let seen = Rc::new(RefCell::new(Vec::<(String, String, Option<String>)>::new()));
        let (rs, sn) = (reply_state.clone(), seen.clone());
        let tls_cfg = tls::server_config(&crate::http::identity(&["good"])).unwrap();
        let remote = Server::listen(
            ([127, 0, 0, 1], 0).into(),
            ServerSettings::LOOPBACK,
            Some(tls_cfg),
            move |mut req: Request, response: Response| {
                let (rs, sn) = (rs.clone(), sn.clone());
                async move {
                    let _ = req.body.bytes(usize::MAX).await;
                    let check = req.header("x-asb-connector-check");
                    sn.borrow_mut().push((req.method, req.target, check));
                    let (status, body) = rs.borrow().clone();
                    response.send(asb_engine::http::Reply::new(status).sized(body));
                }
            },
        )
        .await
        .unwrap();

        let local = Server::listen(
            ([127, 0, 0, 1], 0).into(),
            ServerSettings::LOOPBACK,
            None,
            |_: Request, response: Response| async move {
                response.send(asb_engine::http::Reply::new(200).sized(r#"{"result":{"tools":[{},{},{},{},{},{}]}}"#));
            },
        )
        .await
        .unwrap();
        let mut cfg = on_port(local.address().port(), json!({ "default": entry("a", json!({})) }));
        cfg["publicUrl"] = format!("https://localhost:{}", remote.address().port()).into();
        cli.write_config(&cfg);

        let run_public_step = async |cli: &Cli| -> Value {
            cli.out.0.borrow_mut().clear();
            cli.err.0.borrow_mut().clear();
            assert_eq!(cli.run(&["check", "--json", "--name", "default"]).await, 0);
            let raw = cli.out.all().join("\n");
            for leaked in [secret("a"), "a".repeat(43), "/mcp/".into(), "https://".into()] {
                assert!(!raw.contains(&leaked), "leaked {leaked} in {raw}");
            }
            let parsed = js::parse(&raw).unwrap();
            parsed["accounts"][0]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["step"] == "public")
                .unwrap()
                .clone()
        };

        assert_eq!(
            run_public_step(&cli).await,
            json!({ "step": "public", "ok": false, "detail": "The public address answered HTTP 500." })
        );
        reply_state.replace((200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#.into()));
        assert_eq!(
            run_public_step(&cli).await,
            json!({ "step": "public", "ok": false, "detail": "The public address sent a reply that is not a tool list." })
        );
        reply_state.replace((200, r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{},{}]}}"#.into()));
        assert_eq!(
            run_public_step(&cli).await,
            json!({ "step": "public", "ok": true, "detail": "The public address answers with 2 tools." })
        );
        assert_eq!(
            seen.borrow().last().cloned(),
            Some(("POST".into(), format!("/mcp/{}", secret("a")), Some("1".into())))
        );
    });
}

/// Missing test half 4: `unpair --json` prints nothing on stdout when the engine refuses revoking one device, keeps
/// the failed label, and the text form still prints what it removed before failing.
#[test]
#[cfg_attr(windows, ignore = "the file of the engine has the private mode of Linux")]
fn unpair_json_prints_nothing_when_engine_refuses_one_device_and_keeps_that_label() {
    limited(async {
        let folder = short_folder();
        let cli = Cli::new(folder.path().to_str().unwrap());
        let kept_id = "1".repeat(12);
        let gone_id = "2".repeat(12);
        let second_id = "3".repeat(12);
        let (kept_ref, gone_ref, second_ref) = (kept_id.clone(), gone_id.clone(), second_id.clone());
        let engine = Server::listen(
            ([127, 0, 0, 1], 0).into(),
            ServerSettings::LOOPBACK,
            None,
            move |mut req: Request, response: Response| {
                let (k, g, s) = (kept_ref.clone(), gone_ref.clone(), second_ref.clone());
                async move {
                    let _ = req.body.bytes(usize::MAX).await;
                    let route = format!("{} {}", req.method, req.target);
                    if route == "GET /api/phone" {
                        let body = json!({ "devices": [
                            { "id": k, "name": "Claude connector (kept)" },
                            { "id": g, "name": "Claude connector (gone)" },
                            { "id": s, "name": "Claude connector (second)" }
                        ] });
                        response.send(asb_engine::http::Reply::new(200).sized(js::stringify(&body)));
                    } else if route == format!("POST /api/phone/devices/{k}/revoke") {
                        response.send(
                            asb_engine::http::Reply::new(500).sized(r#"{"error":"ASB cannot save phone settings."}"#),
                        );
                    } else {
                        response.send(asb_engine::http::Reply::new(200).sized("{}"));
                    }
                }
            },
        )
        .await
        .unwrap();
        write_service_file(&cli.home, engine.address().port());
        cli.write_config(&on_port(
            4631,
            json!({
                "kept": entry("a", json!({ "deviceId": kept_id })),
                "gone": entry("b", json!({ "deviceId": gone_id }))
            }),
        ));
        assert_eq!(cli.run(&["unpair", "--all", "--json"]).await, 1);
        assert_eq!(cli.out.all(), Vec::<String>::new());
        assert_eq!(cli.err.all(), ["asb connector: ASB cannot save phone settings."]);
        let after = read_json(cli.config_file());
        let labels: Vec<&String> = after["connectors"].as_object().unwrap().keys().collect();
        assert_eq!(labels, ["kept"]);

        // Text form prints the removed label before failing.
        cli.out.0.borrow_mut().clear();
        cli.err.0.borrow_mut().clear();
        cli.write_config(&on_port(
            4631,
            json!({
                "kept": entry("a", json!({ "deviceId": kept_id })),
                "second": entry("c", json!({ "deviceId": second_id }))
            }),
        ));
        assert_eq!(cli.run(&["unpair", "--all"]).await, 1);
        assert_eq!(cli.out.all(), ["Removed the connector \"second\". Its URL no longer works."]);
        assert_eq!(cli.err.all(), ["asb connector: ASB cannot save phone settings."]);
    });
}

fn write_service_file(home: &str, port: u16) {
    let file = at(home, "runtime/asb/service.json");
    let folder = at(home, "runtime/asb");
    std::fs::create_dir_all(&folder).unwrap();
    let value = json!({ "schema": 1, "pid": std::process::id(), "port": port, "sourceToken": "c".repeat(64) });
    std::fs::write(&file, js::stringify(&value)).unwrap();
    set_mode(folder, 0o700).unwrap();
    set_mode(file, 0o600).unwrap();
}
