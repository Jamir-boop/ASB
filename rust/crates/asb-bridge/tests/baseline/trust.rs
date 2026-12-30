//! The local user is the limit of trust, and the address of a sender is no identity. Each test bends one property of a good
//! peer.

use std::cell::RefCell;
use std::os::unix::fs::symlink;
use std::rc::Rc;

use asb_bridge::peer::{
    Peer, SendError, SendOptions, find_peer, find_peer_process, native_peer, peer_address, peers, register, send_frames,
};
use asb_bridge::platform::{check_socket, key_name, private_directory, process_start};
use asb_core::js;
use asb_core::platform::Platform;
use asb_core::process::random_uuid;
use asb_core::runtime_text::is_missing_path;
use asb_core::safe_file::set_mode;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::net::UnixListener;
use tokio::task::{JoinSet, spawn_local};

use crate::support::{frame, identity, make_dir, read_json, run, temporary, text, write};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct Fixture {
    _root: TempDir,
    root: String,
    config_dir: String,
    sessions: String,
    directory: String,
    socket: String,
    session: String,
    start: String,
    frame: Value,
    /// The lines that the made-up peer got.
    lines: Rc<RefCell<Vec<Value>>>,
    _server: JoinSet<()>,
}

async fn fixture(socket_name: &str) -> Fixture {
    let folder = temporary("uds-trust-");
    let root = text(folder.path());
    let config_dir = format!("{root}/claude");
    let (sessions, directory) = (format!("{config_dir}/sessions"), format!("{root}/s"));
    make_dir(&sessions);
    make_dir(&directory);
    let socket = format!("{directory}/{socket_name}");
    let listener = UnixListener::bind(&socket).unwrap();
    set_mode(&socket, 0o600).unwrap();
    let lines = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&lines);
    let mut server = JoinSet::new();
    server.spawn_local(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let seen = Rc::clone(&seen);
            spawn_local(async move {
                let mut lines = BufReader::new(stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    seen.borrow_mut().push(js::parse(&line).unwrap());
                }
            });
        }
    });
    let start = process_start(std::process::id()).await.unwrap();
    let fixture = Fixture {
        _root: folder,
        root,
        config_dir,
        sessions,
        directory,
        socket,
        session: random_uuid(),
        start,
        frame: frame("trust probe"),
        lines,
        _server: server,
    };
    fixture.write(json!({}), std::process::id());
    fixture
}

impl Fixture {
    fn write(&self, change: Value, file: u32) {
        let mut row = json!({ "pid": std::process::id(), "sessionId": self.session, "messagingSocketPath": self.socket, "cwd": self.root,
            "peerProtocol": 1, "peerFeatures": [], "procStart": self.start });
        row.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        write(&self.row_path(file), &row);
    }

    fn row_path(&self, pid: u32) -> String {
        format!("{}/{pid}.json", self.sessions)
    }

    fn key_path(&self) -> String {
        format!("{}/{}", self.sessions, key_name(std::process::id(), &self.socket))
    }

    fn peers(&self) -> Vec<Peer> {
        peers(&self.config_dir).unwrap()
    }

    /// Sends the frame, and gives the text of an error.
    async fn send(&self, config_dir: &str, peer: &Peer) -> Result<bool, SendError> {
        send_frames(config_dir, peer, std::slice::from_ref(&self.frame), SendOptions::default()).await
    }

    async fn send_error(&self) -> String {
        let peer = find_peer(&self.config_dir, &self.session).unwrap();
        self.send(&self.config_dir, &peer).await.unwrap_err().to_string()
    }

    /// Another profile whose `sessions` is a link to `target`.
    fn linked(&self, target: &str) -> String {
        let linked = format!("{}/proxy", self.root);
        make_dir(&linked);
        symlink(target, format!("{linked}/sessions")).unwrap();
        linked
    }
}

fn own_name() -> String {
    format!("{}.sock", std::process::id())
}

#[test]
fn discovery_drops_a_session_record_with_a_mismatched_registry_filename_or_missing_socket() {
    run(async {
        let f = fixture(&own_name()).await;
        assert_eq!(f.peers()[0].session_id, f.session);
        // A second file with this process would let one live session answer under two identities.
        f.write(json!({}), 999_999);
        assert_eq!(f.peers().len(), 1);
        std::fs::remove_file(f.row_path(999_999)).unwrap();
        f.write(json!({ "messagingSocketPath": format!("{}/somebody-else.sock", f.directory) }), std::process::id());
        assert_eq!(f.peers(), []);
        // Files that are no row, a row that is too large, and an owner name.
        f.write(json!({ "name": " Phone " }), std::process::id());
        for name in ["01.json", "x.json", "7.json.tmp"] {
            std::fs::copy(f.row_path(std::process::id()), format!("{}/{name}", f.sessions)).unwrap();
        }
        assert_eq!(f.peers()[0].name, "peer- Phone ");
        f.write(json!({ "name": "Phone", "entrypoint": "asb-relay" }), std::process::id());
        assert_eq!(f.peers()[0].name, "Phone");
        // Half an emoji does not lose the row.
        let row = std::fs::read_to_string(f.row_path(std::process::id())).unwrap();
        std::fs::write(f.row_path(std::process::id()), row.replace("Phone", r"a\ud83d")).unwrap();
        assert_eq!(f.peers()[0].name, "a\u{fffd}");
        f.write(json!({ "more": "x".repeat(256 * 1024) }), std::process::id());
        assert_eq!(f.peers(), []);
        assert_eq!(peers("/none/such").unwrap(), []);
        write(&format!("{}/file", f.root), &json!(1));
        let error = peers(&format!("{}/file", f.root)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotADirectory);
    });
}

#[test]
fn only_a_native_claude_row_names_the_folder_of_a_new_receiver_socket() {
    let row = |name: &str, entrypoint: Option<&str>| {
        let mut row = json!({ "pid": 1, "sessionId": random_uuid(), "messagingSocketPath": format!("/tmp/{name}/1.sock"), "name": name,
            "cwd": "/", "peerProtocol": 1 });
        if let Some(entrypoint) = entrypoint {
            row["entrypoint"] = entrypoint.into();
        }
        Peer::from_row(&row).unwrap()
    };
    let relay = row("relay", Some("asb-relay"));
    let receiver = row("receiver", Some("codex-asb-bridge"));
    let (claude, cli) = (row("claude", None), row("cli", Some("cli")));
    let native = |rows: &[&Peer]| native_peer(&rows.iter().map(|row| (*row).clone()).collect::<Vec<_>>()).cloned();
    assert_eq!(native(&[&relay, &claude]), Some(claude.clone()));
    assert_eq!(native(&[&claude, &relay]), Some(claude.clone()));
    assert_eq!(native(&[&relay, &receiver]), None);
    assert_eq!(native(&[]), None);
    assert_eq!(native(&[&cli]), Some(cli.clone()));
    assert_eq!(native(&[&relay, &receiver, &cli, &claude]), Some(cli));
}

#[test]
fn profiles_share_one_registry_through_a_sessions_directory_link() {
    run(async {
        let f = fixture(&own_name()).await;
        let home = format!("{}/.codex", f.root);
        make_dir(&home);
        let linked = f.linked("../claude/sessions");
        let own = std::process::id();
        std::fs::remove_file(f.row_path(own)).unwrap();
        let address = peer_address(&f.socket);
        let join = async |config: &str, id: &str, pid: u32| {
            register(config, id, &address, &f.root, "idle", None, identity(pid, &home)).await
        };
        let registration = join(&linked, &f.session, own).await.unwrap();
        let peer = find_peer(&f.config_dir, &f.session).unwrap();
        assert_eq!(f.peers(), std::slice::from_ref(&peer));
        assert_eq!(peers(&linked).unwrap(), std::slice::from_ref(&peer));
        assert_eq!(find_peer_process(&linked, &address, Some(&f.start)).unwrap(), peer);
        let error = join(&f.config_dir, &random_uuid(), own).await.err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        let title = |id: &str| js::stringify(&json!({ "id": id, "thread_name": "Shared Title" })) + "\n";
        let index = format!("{home}/session_index.jsonl");
        std::fs::write(&index, title(&f.session)).unwrap();
        registration.update("busy", false).unwrap();
        let updated = find_peer(&linked, &f.session).unwrap();
        let end = |id: &str, length: usize| id[id.len() - length..].to_owned();
        assert_eq!(updated.status, "busy");
        assert_eq!(updated.name, format!("codex-shared-title-{}", end(&f.session, 2)));
        assert_eq!(f.peers(), [updated]);
        let other = random_uuid()[..34].to_owned() + &end(&f.session, 2);
        std::fs::write(&index, title(&f.session) + &title(&other)).unwrap();
        let second = join(&linked, &other, std::os::unix::process::parent_id()).await.unwrap();
        let wanted = format!("codex-shared-title-{}", end(&other, 4));
        assert_eq!(find_peer(&linked, &other).unwrap().name, wanted);
        second.close().unwrap();
        let (record, saved) = (f.row_path(own), format!("{}/saved.json", f.root));
        std::fs::rename(&record, &saved).unwrap();
        symlink(&saved, &record).unwrap();
        assert!(is_missing_path(&registration.update("idle", false).unwrap_err()));
        assert!(registration.close().is_err());
        std::fs::remove_file(&record).unwrap();
        std::fs::rename(&saved, &record).unwrap();
        registration.close().unwrap();
        assert_eq!(f.peers(), []);
        assert_eq!(peers(&linked).unwrap(), []);
    });
}

#[test]
fn sending_through_a_shared_registry_uses_its_native_authentication_key_and_refuses_a_linked_key_file() {
    run(async {
        let f = fixture(&own_name()).await;
        let linked = f.linked(&f.sessions);
        write(&f.key_path(), &json!({ "peerToken": TOKEN, "procStart": f.start }));
        let peer = find_peer(&linked, &f.session).unwrap();
        assert!(f.send(&linked, &peer).await.unwrap());
        assert_eq!(*f.lines.borrow(), [json!({ "type": "auth", "token": TOKEN }), f.frame.clone()]);
        let target = format!("{}/key.json", f.root);
        std::fs::rename(f.key_path(), &target).unwrap();
        symlink(&target, f.key_path()).unwrap();
        let Err(SendError::Failed(error)) = f.send(&linked, &peer).await else { panic!("no error") };
        assert!(is_missing_path(&error));
        assert_eq!(f.lines.borrow().len(), 2);
    });
}

#[test]
fn a_native_key_authenticates_only_the_process_that_the_row_names() {
    run(async {
        let f = fixture(&own_name()).await;
        const OTHER: &str = "Claude peer key belongs to a different process";
        write(&f.key_path(), &json!({ "peerToken": TOKEN, "procStartFt": f.start }));
        assert!(f.send(&f.config_dir, &f.peers()[0]).await.unwrap());
        assert_eq!(f.lines.borrow().len(), 2);
        for key in [
            // procStartFt wins when a key has both fields.
            json!({ "peerToken": TOKEN, "procStart": f.start, "procStartFt": "other" }),
            json!({ "peerToken": TOKEN, "procStartFt": format!("{}0", f.start) }),
            json!({ "peerToken": TOKEN }),
        ] {
            write(&f.key_path(), &key);
            assert_eq!(f.send_error().await, OTHER);
        }
        write(&f.key_path(), &json!({ "peerToken": "x" }));
        assert!(f.send_error().await.contains("peerToken: expected text like ^[a-f0-9]{32}$"));
        write(&f.key_path(), &json!({ "peerToken": TOKEN, "more": "x".repeat(4096) }));
        assert_eq!(f.send_error().await, "Invalid local metadata file");
        assert_eq!(f.lines.borrow().len(), 2);
    });
}

/// The wrong owner is root.
#[test]
fn registration_refuses_an_unsafe_shared_registry_target() {
    run(async {
        for kind in ["public", "wrong owner", "file"] {
            let f = fixture(&own_name()).await;
            let mut target = f.sessions.clone();
            match kind {
                "public" => set_mode(&target, 0o755).unwrap(),
                "file" => {
                    target = format!("{}/file", f.root);
                    write(&target, &json!("unchanged"));
                }
                _ => target = if cfg!(target_os = "macos") { "/private/var/root" } else { "/root" }.into(),
            }
            let linked = f.linked(&target);
            std::fs::remove_file(f.row_path(std::process::id())).unwrap();
            let address = peer_address(&f.socket);
            let identity = identity(std::process::id(), "");
            let registration = register(&linked, &random_uuid(), &address, &f.root, "idle", None, identity).await;
            let error = registration.err().expect(kind).to_string();
            let refusal = "Socket/state directory must be private and owned by the current user";
            assert!(kind == "file" || error == refusal, "{kind}: {error}");
        }
    });
}

#[test]
fn shared_registry_discovery_refuses_linked_records_and_ambiguous_identities() {
    run(async {
        let f = fixture(&own_name()).await;
        let linked = f.linked(&f.sessions);
        let parent = std::os::unix::process::parent_id();
        f.write(json!({ "pid": parent }), parent);
        let error = find_peer(&linked, &f.session).unwrap_err().to_string();
        assert_eq!(error, "Claude session is unavailable or ambiguous; list sessions again");
        let error = find_peer_process(&linked, &peer_address(&f.socket), None).unwrap_err().to_string();
        assert_eq!(error, "Claude process is unavailable or has restarted");
        std::fs::remove_file(f.row_path(parent)).unwrap();
        let (record, target) = (f.row_path(std::process::id()), format!("{}/record.json", f.root));
        std::fs::rename(&record, &target).unwrap();
        symlink(&target, &record).unwrap();
        assert_eq!(peers(&linked).unwrap(), []);
        assert_eq!(read_json(&target)["sessionId"], *f.session);
        let sockets = format!("{}/socket-link", f.root);
        symlink(&f.directory, &sockets).unwrap();
        for result in
            [check_socket(&format!("{sockets}/{}", own_name())), private_directory(&sockets, Platform::CURRENT)]
        {
            assert!(result.unwrap_err().to_string().contains("directory must be private"));
        }
        let up = check_socket(&format!("{}/../s/{}", f.directory, own_name()));
        assert_eq!(up.unwrap_err().to_string(), "Invalid socket path");
    });
}

#[test]
fn sending_refuses_a_peer_socket_that_other_users_can_reach() {
    run(async {
        let f = fixture(&own_name()).await;
        let peer = f.peers().remove(0);
        assert!(f.send(&f.config_dir, &peer).await.unwrap());
        set_mode(&f.socket, 0o660).unwrap();
        assert_eq!(f.send(&f.config_dir, &peer).await.unwrap_err().to_string(), "Invalid peer socket");
    });
}

#[test]
fn discovery_and_sending_honor_a_registered_native_alternate_socket_path() {
    run(async {
        let own = format!("{}-f00d1234.sock", std::process::id());
        for name in [&*own, "abcdef0123456789.sock", "custom socket%é.sock"] {
            let f = fixture(name).await;
            let peer = f.peers().remove(0);
            assert_eq!((&peer.session_id, &peer.messaging_socket_path), (&f.session, &f.socket));
            assert!(f.send(&f.config_dir, &peer).await.unwrap());
        }
    });
}

#[test]
fn sending_refuses_a_peer_whose_process_identity_no_longer_matches() {
    run(async {
        let f = fixture(&own_name()).await;
        // A new process can have the PID of a session that ended, so the start time tells the two apart.
        f.write(json!({ "procStart": "Thu Jan  1 00:00:00 2026" }), std::process::id());
        let peer = f.peers().remove(0);
        assert_eq!(peer.proc_start.as_deref(), Some("Thu Jan  1 00:00:00 2026"));
        let error = f.send(&f.config_dir, &peer).await.unwrap_err().to_string();
        assert_eq!(error, "Peer process identity changed; list sessions again");
    });
}
