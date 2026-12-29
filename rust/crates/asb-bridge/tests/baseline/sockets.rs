//! No baseline tests: the edges of the servers and of the sends, whose wanted results come from runs of the baseline modules under Bun 1.4.2.

use std::cell::Cell;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use asb_bridge::outbound::{
    Binding, OutboundHandlers, outbound_server, refresh_receiver, request_receiver, send_bound_via_receiver,
};
use asb_bridge::peer::{Frame, MAX_LINE_LENGTH, Peer, SendError, SendOptions, inbox, send_frames};
use asb_core::js::{self, Lossless};
use asb_core::process::random_uuid;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::Instant;

use crate::support::{Frames, collect, contents, frame, pause, run, temporary, text, until};

fn line(content: &str) -> String {
    js::stringify_lossless(&frame(content)) + "\n"
}

/// The server ended the connection: the end of the data, or a reset when it did not read all.
async fn is_ended(socket: &mut UnixStream) -> bool {
    let read = tokio::time::timeout(Duration::from_millis(500), socket.read(&mut [0; 16])).await;
    matches!(read, Ok(Ok(0) | Err(_)))
}

#[test]
fn an_inbox_joins_cut_lines_skips_strange_frames_and_ends_at_a_line_that_is_no_json_or_too_long() {
    run(async {
        let root = temporary("asb-inbox-");
        let frames = Frames::default();
        let server = inbox(&text(root.path()), collect(&frames), Some("a.sock"), None).unwrap();
        let path = format!("{}/a.sock", text(root.path()));
        assert_eq!(asb_core::safe_file::mode(&std::fs::metadata(&path).unwrap()) & 0o777, 0o600);
        let open = async || UnixStream::connect(&path).await.unwrap();

        // Each byte alone: an emoji that is cut stays whole. A strange frame is skipped.
        let mut socket = open().await;
        for byte in format!("{{}}\n[]\n3\n{}", line("cut 😀 é")).bytes() {
            socket.write_all(&[byte]).await.unwrap();
            tokio::task::yield_now().await;
        }
        until(|| (frames.borrow().len() == 1).then_some(())).await;
        // Bad bytes are U+FFFD, and the line at the end of the data does not count without its line end.
        let bad = line("bad X");
        let (start, end) = bad.split_once('X').unwrap();
        socket
            .write_all(
                &[start.as_bytes(), b"\xff\xe2\x82", end.as_bytes(), line("no end").trim_end().as_bytes()].concat(),
            )
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
        assert!(is_ended(&mut socket).await);
        assert_eq!(contents(&frames), ["cut 😀 é", "bad \u{fffd}\u{fffd}"]);

        // `safeParse` throws for the last one, where another strange frame is skipped.
        let thrown = line("x").replace("\"x\"", "{\"length\":{\"toString\":1}}");
        for bad in ["x\n", "\n", "{\n", &thrown] {
            let mut socket = open().await;
            socket.write_all(format!("{}{bad}{}", line("before"), line("after")).as_bytes()).await.unwrap();
            assert!(is_ended(&mut socket).await, "{bad:?}");
        }
        assert_eq!(contents(&frames)[2..], ["before"; 4]);

        // The limit counts UTF-16 units: this rest has two bytes for each.
        let mut socket = open().await;
        socket.write_all("é".repeat(MAX_LINE_LENGTH).as_bytes()).await.unwrap();
        assert!(!is_ended(&mut socket).await);
        socket.write_all(b"x").await.unwrap();
        assert!(is_ended(&mut socket).await);

        // An error of the handler ends the connection.
        let refusing = inbox(&text(root.path()), |_| Err(io::Error::other("x")), Some("b.sock"), None).unwrap();
        let mut socket = UnixStream::connect(format!("{}/b.sock", text(root.path()))).await.unwrap();
        socket.write_all(line("one").as_bytes()).await.unwrap();
        assert!(is_ended(&mut socket).await);
        refusing.close().await.unwrap();

        let mut socket = open().await;
        tokio::task::yield_now().await;
        server.close().await.unwrap();
        assert!(is_ended(&mut socket).await);
        assert!(!std::fs::exists(&path).unwrap());
        assert_eq!(server.close().await.unwrap_err().to_string(), "Server is not running.");
    });
}

#[test]
fn a_connection_has_30_s_for_its_first_line_and_then_no_limit() {
    run(async {
        let root = temporary("asb-inbox-time-");
        let frames = Frames::default();
        let token = "a".repeat(32);
        let server = inbox(&text(root.path()), collect(&frames), Some("a.sock"), Some(&token)).unwrap();
        let path = format!("{}/a.sock", text(root.path()));
        let auth = js::stringify(&json!({ "type": "auth", "token": token })) + "\n";
        let (mut silent, mut open) =
            (UnixStream::connect(&path).await.unwrap(), UnixStream::connect(&path).await.unwrap());
        // The auth line does not count as the first one.
        silent.write_all(auth.as_bytes()).await.unwrap();
        open.write_all((auth + &line("first")).as_bytes()).await.unwrap();
        until(|| (!frames.borrow().is_empty()).then_some(())).await;
        tokio::time::pause();
        let start = Instant::now();
        let _ = silent.read(&mut [0; 1]).await;
        let waited = start.elapsed();
        assert!((Duration::from_secs(28)..Duration::from_secs(31)).contains(&waited), "{waited:?}");
        tokio::time::advance(Duration::from_secs(200)).await;
        tokio::time::resume();
        open.write_all(line("late").as_bytes()).await.unwrap();
        until(|| (frames.borrow().len() == 2).then_some(())).await;
        server.close().await.unwrap();
    });
}

#[test]
fn a_server_keeps_a_file_at_its_path_and_takes_a_long_path() {
    run(async {
        let root = temporary("asb-listen-");
        let root = text(root.path());
        let listen = |directory: &str, name: &str| inbox(directory, |_| Ok(()), Some(name), None);
        let error = |directory: &str, name: &str| listen(directory, name).err().unwrap().to_string();
        std::fs::write(format!("{root}/file.sock"), "x").unwrap();
        assert_eq!(error(&root, "file.sock"), format!("listen EADDRINUSE: address already in use {root}/file.sock"));
        assert_eq!(std::fs::read_to_string(format!("{root}/file.sock")).unwrap(), "x");
        let name = |length: usize| format!("{}.sock", "a".repeat(length - root.len() - 1 - 5));
        if cfg!(target_os = "linux") {
            let long = format!("{root}/{}", "d".repeat(150));
            crate::support::make_dir(&long);
            for (directory, name) in
                [(&root, name(107)), (&root, name(108)), (&root, name(109)), (&long, "a.sock".into())]
            {
                let frames = Frames::default();
                let server = inbox(directory, collect(&frames), Some(&name), None).unwrap();
                let path = format!("{directory}/{name}");
                assert_eq!(asb_core::safe_file::mode(&std::fs::metadata(&path).unwrap()) & 0o777, 0o600);
                assert!(send_frames(&root, &peer(&path), &[frame("x")], SendOptions::default()).await.unwrap());
                until(|| (frames.borrow().len() == 1).then_some(())).await;
                server.close().await.unwrap();
                assert!(!std::fs::exists(&path).unwrap());
            }
            let name = "a".repeat(92);
            assert_eq!(error(&root, &name), format!("listen EINVAL: invalid argument {root}/{name}"));
        }
        let missing = error(&format!("{root}/none"), "a.sock");
        assert_eq!(missing, format!("ENOENT: no such file or directory, lstat '{root}/none'"));
        asb_core::safe_file::set_mode(&root, 0o750).unwrap();
        assert_eq!(error(&root, "a.sock"), "Socket/state directory must be private and owned by the current user");
    });
}

/// A peer with no start time and this socket.
fn peer(path: &str) -> Peer {
    let row = json!({ "pid": std::process::id(), "sessionId": random_uuid(), "messagingSocketPath": path, "cwd": "/", "peerProtocol": 1 });
    Peer::from_row(&row.into()).unwrap()
}

#[test]
fn a_send_waits_only_until_its_deadline_and_sees_a_connection_that_ends_in_the_flush() {
    run(async {
        let root = temporary("asb-send-");
        let root = text(root.path());
        let path = format!("{root}/a.sock");
        let listener = UnixListener::bind(&path).unwrap();
        asb_core::safe_file::set_mode(&path, 0o600).unwrap();
        let peer = peer(&path);
        let send = async |content: &str, after: &dyn Fn(UnixStream) -> std::pin::Pin<Box<dyn Future<Output = ()>>>| {
            let start = Instant::now();
            let options = SendOptions { timeout: Some(Duration::from_millis(400)), ..SendOptions::default() };
            let frames = [frame(content)];
            let accept = async {
                let (stream, _) = listener.accept().await.unwrap();
                after(stream).await;
            };
            let (result, ()) = tokio::join!(send_frames(&root, &peer, &frames, options), accept);
            (result.map_err(|error| error.to_string()), start.elapsed().as_millis())
        };
        // The upper limits below are under the 5 s of a send with no own time, with room for a busy PC.
        let big = "x".repeat(1_000_000);
        // A peer that never reads: a small frame fits in the queue of the system, and a big one waits.
        let (result, ms) = send("small", &|stream| {
            Box::pin(async move {
                pause(300).await;
                drop(stream);
            })
        })
        .await;
        assert_eq!(result, Ok(true));
        assert!((150..4000).contains(&ms), "{ms}");
        let (result, ms) = send(&big, &|stream| {
            Box::pin(async move {
                pause(600).await;
                drop(stream);
            })
        })
        .await;
        assert_eq!(result, Err("The operation timed out.".into()));
        assert!((400..4000).contains(&ms), "{ms}");
        // The check before the first byte takes longer than the time that is left: a small frame still goes out at once.
        let slow = || {
            std::thread::sleep(Duration::from_millis(500));
            Ok(true)
        };
        for (content, wanted) in [("small", Ok(true)), (&*big, Err("The operation timed out.".to_owned()))] {
            let timeout = Some(Duration::from_millis(400));
            let options = SendOptions { can_write: Some(&slow), timeout, ..SendOptions::default() };
            let frames = [frame(content)];
            let (result, _stream) = tokio::join!(send_frames(&root, &peer, &frames, options), listener.accept());
            assert_eq!(result.map_err(|error| error.to_string()), wanted);
        }
        // It ends in the middle of the write.
        for count in [0, 1, 300_000] {
            let (result, ms) = send(&big, &|mut stream| {
                Box::pin(async move {
                    stream.read_exact(&mut vec![0; count]).await.unwrap();
                    pause(50).await;
                })
            })
            .await;
            assert_eq!(result, Err("The operation timed out.".into()), "{count}");
            assert!((400..4000).contains(&ms), "{ms}");
        }
        // It ended before the write.
        let ended = format!("{root}/b.sock");
        let accepting = std::os::unix::net::UnixListener::bind(&ended).unwrap();
        asb_core::safe_file::set_mode(&ended, 0o600).unwrap();
        let end = || Ok(accepting.accept().is_ok());
        let options = SendOptions { can_write: Some(&end), ..SendOptions::default() };
        let start = Instant::now();
        let error = send_frames(&root, &self::peer(&ended), &[frame(&big)], options).await.unwrap_err();
        assert_eq!(error.to_string(), "write EPIPE");
        assert!(start.elapsed().as_millis() < 4000);
        // It ends in the flush with data that it did not read.
        let (result, ms) = send("small", &|stream| {
            Box::pin(async move {
                pause(50).await;
                drop(stream);
            })
        })
        .await;
        // macOS tells the sender nothing about the data that nobody read.
        assert_eq!(result, if cfg!(target_os = "macos") { Ok(true) } else { Err("read ECONNRESET".into()) });
        assert!(ms >= 150, "{ms}");
        // It reads all, answers, and ends.
        let (result, _) = send(&big, &|mut stream| {
            Box::pin(async move {
                let mut bytes = Vec::new();
                stream.write_all(&vec![b'y'; 500_000]).await.unwrap();
                while bytes.last() != Some(&b'\n') {
                    assert!(stream.read_buf(&mut bytes).await.unwrap() > 0);
                }
            })
        })
        .await;
        assert_eq!(result, Ok(true));
        // A peer that ends its own side still gets all.
        let (result, _) = send(&big, &|mut stream| {
            Box::pin(async move {
                stream.shutdown().await.unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).await.unwrap();
                assert!(bytes.len() > 1_000_000);
            })
        })
        .await;
        assert_eq!(result, Ok(true));
        // It ends before the turn of the connect, also with a reply: nothing went out, and `can_write` is not asked.
        for reply in [&b""[..], b"{}\n"] {
            let is_asked = Cell::new(false);
            let can_write = || {
                is_asked.set(true);
                Ok(true)
            };
            let peer = self::peer(&ended);
            let options = SendOptions { can_write: Some(&can_write), ..SendOptions::default() };
            let frames = [frame("x")];
            let send = send_frames(&root, &peer, &frames, options);
            let (result, ()) = tokio::join!(send, async { accept_and_end(&accepting, reply) });
            assert_eq!(result.unwrap_err().to_string(), format!("connect ECONNRESET {ended}"));
            assert!(!is_asked.get());
        }
        // The budget of 30 messages came back each time.
        for _ in 0..40 {
            let (peer, frames) = (self::peer(&ended), [frame("x")]);
            let send = send_frames(&root, &peer, &frames, SendOptions::default());
            let (result, ()) = tokio::join!(send, async { accept_and_end(&accepting, b"") });
            assert_eq!(result.unwrap_err().to_string(), format!("connect ECONNRESET {ended}"));
        }
        drop(listener);
        let error = send_frames(&root, &peer, &[frame("x")], SendOptions::default()).await.unwrap_err();
        assert_eq!(error.to_string(), format!("connect ECONNREFUSED {path}"));
    });
}

/// A server that writes `reply` and ends the connection at once.
fn accept_and_end(listener: &std::os::unix::net::UnixListener, reply: &[u8]) {
    let (mut stream, _) = listener.accept().unwrap();
    io::Write::write_all(&mut stream, reply).unwrap();
}

struct Open(Cell<usize>);

impl OutboundHandlers for Open {
    fn can_write(&self, _: &[Frame]) -> io::Result<bool> {
        Ok(true)
    }

    fn on_request(&self) -> io::Result<()> {
        self.0.set(self.0.get() + 1);
        Ok(())
    }
}

#[test]
fn an_outbox_connection_that_ends_does_not_stop_its_send_and_a_long_request_gets_no_reply() {
    run(async {
        let root = temporary("asb-outbox-end-");
        let root = text(root.path());
        std::fs::create_dir_all(format!("{root}/sessions")).unwrap();
        asb_core::safe_file::set_mode(format!("{root}/sessions"), 0o700).unwrap();
        let frames = Frames::default();
        let target = inbox(&root, collect(&frames), Some("t.sock"), None).unwrap();
        let row = json!({ "pid": std::process::id(), "sessionId": random_uuid(), "messagingSocketPath": format!("{root}/t.sock"), "cwd": "/",
            "peerProtocol": 1 });
        crate::support::write(&format!("{root}/sessions/{}.json", std::process::id()), &row);
        let open = Rc::new(Open(Cell::new(0)));
        let path = format!("{root}/r.out");
        let server = outbound_server(&path, &root, "uds:/r", None, open.clone()).unwrap();
        let request = |content: &str| {
            let message = json!({ "msgV": 1, "type": "user", "msg_id": random_uuid(), "from": "uds:/r", "message": { "role": "user", "content": content } });
            let request = json!({ "sessionId": row["sessionId"], "socketPath": row["messagingSocketPath"], "procStart": null, "frames": [message] });
            js::stringify(&request) + "\n"
        };
        let ask = async |text: &str, is_ended: bool| {
            let mut socket = UnixStream::connect(&path).await.unwrap();
            let _ = socket.write_all(text.as_bytes()).await;
            if is_ended {
                let _ = socket.shutdown().await;
            }
            let mut reply = String::new();
            let _ = socket.read_to_string(&mut reply).await;
            reply
        };
        // A reply with no wait comes also after the end of the client.
        assert_eq!(ask("{\"type\":\"refresh\"}\n", true).await, "{\"refreshed\":true}\n");
        assert_eq!(ask("{\"type\":\"refresh\"}\n{\"type\":\"refresh\"}\n", false).await, "{\"refreshed\":true}\n");
        assert_eq!(open.0.get(), 2);
        assert_eq!(ask("{\"type\":\"refresh\"}", true).await, "");
        assert_eq!(ask(&request("one"), false).await, "{\"written\":true}\n");
        // The send goes on.
        assert_eq!(ask(&request("two"), true).await, "");
        until(|| (frames.borrow().len() == 2).then_some(())).await;
        let mut socket = UnixStream::connect(&path).await.unwrap();
        socket.write_all(request("three").as_bytes()).await.unwrap();
        until(|| (open.0.get() == 5).then_some(())).await;
        server.close().await.unwrap();
        assert!(is_ended(&mut socket).await);
        until(|| (frames.borrow().len() == 3).then_some(())).await;
        assert_eq!(contents(&frames), ["one", "two", "three"]);

        let server = outbound_server(&path, &root, "uds:/r", None, open.clone()).unwrap();
        let long = "x".repeat(8 * 1024 * 1024 + 1);
        assert_eq!(ask(&long, false).await, "");
        // A complete line before the long rest counts, but it gets no reply when both come together.
        assert_eq!(ask(&long[1..], true).await, "");
        server.close().await.unwrap();
        target.close().await.unwrap();
    });
}

#[test]
fn the_asking_side_has_a_text_for_each_fault_of_the_outbox() {
    run(async {
        let root = temporary("asb-asking-");
        let root = text(root.path());
        let listener = UnixListener::bind(format!("{root}/a.out")).unwrap();
        asb_core::safe_file::set_mode(format!("{root}/a.out"), 0o600).unwrap();
        let peer = peer(&format!("{root}/a.sock"));
        let request = Lossless::from(json!({ "type": "refresh" }));
        let ask = async |reply: Option<Vec<u8>>, wait: u64| {
            let answer = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 64];
                let count = stream.read(&mut bytes).await.unwrap();
                assert_eq!(&bytes[..count], b"{\"type\":\"refresh\"}\n");
                if let Some(reply) = reply {
                    let _ = stream.write_all(&reply).await;
                }
                pause(wait).await;
            };
            let process = peer.process();
            let asked = request_receiver(&root, &process, &request, None, false);
            let (result, ()) = tokio::join!(asked, answer);
            result.map(|reply| js::stringify_lossless(&reply)).map_err(|error| error.to_string())
        };
        assert_eq!(ask(Some(b"{\"a\":1}\nx".to_vec()), 0).await, Ok("{\"a\":1}".into()));
        assert_eq!(ask(Some(b"x\n".to_vec()), 0).await, Err("Invalid local send request".into()));
        let ended = "Local sender disconnected; send outcome may be unknown".to_owned();
        assert_eq!(ask(Some(b"{}".to_vec()), 0).await, Err(ended.clone()));
        assert_eq!(ask(Some(vec![b'x'; 8 * 1024 * 1024 + 1]), 0).await, Err("Local send request too large".into()));
        // A receiver that ends the connection before the request goes out: a proved refusal for an exact send.
        let stopping = std::os::unix::net::UnixListener::bind(format!("{root}/b.out")).unwrap();
        asb_core::safe_file::set_mode(format!("{root}/b.out"), 0o600).unwrap();
        let receiver = self::peer(&format!("{root}/b.sock"));
        for reply in [&b""[..], b"{\"written\":true}\n"] {
            let refresh = refresh_receiver(&root, &receiver);
            let (result, ()) = tokio::join!(refresh, async { accept_and_end(&stopping, reply) });
            assert_eq!(result.unwrap_err().to_string(), format!("connect ECONNRESET {root}/b.out"));
            let id = random_uuid();
            let binding = json!({ "registryHome": "/a", "runtimeSessionId": id, "pid": 7, "procStart": "1", "messagingSocketPath": "/b",
                "msgId": id, "expiresAtMs": 1 });
            let binding = Binding::parse(&binding.into()).unwrap();
            let frames = [frame("x")];
            let send = send_bound_via_receiver(&root, &receiver, &binding, &frames);
            let (result, ()) = tokio::join!(send, async { accept_and_end(&stopping, reply) });
            let Err(SendError::Refused(refused)) = result else { panic!("{result:?}") };
            assert_eq!(refused.code, Some("receiver-stopped"));
        }
        // The 15 s start when the request is out: a receiver that first stands still for 28 s still answers.
        tokio::time::pause();
        let request = Lossless::from(json!({ "frames": ["x".repeat(1_000_000)] }));
        let process = peer.process();
        let asked = request_receiver(&root, &process, &request, None, false);
        let answer = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            pause(28_000).await;
            let mut bytes = Vec::new();
            while bytes.last() != Some(&b'\n') {
                assert!(stream.read_buf(&mut bytes).await.unwrap() > 0);
            }
            stream.write_all(b"{\"written\":true}\n").await.unwrap();
        };
        let (result, ()) = tokio::join!(asked, answer);
        assert_eq!(js::stringify_lossless(&result.unwrap()), "{\"written\":true}");
        // 15 s with no data end the connection.
        let start = Instant::now();
        assert_eq!(ask(None, 16_000).await, Err(ended));
        assert!(start.elapsed() >= Duration::from_secs(15));
    });
}
