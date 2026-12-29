//! The inbox socket of a receiver.

use std::io;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::platform::Platform;
use tokio::io::AsyncReadExt as _;
use tokio::time::{Instant, timeout_at};

use super::frame::{Frame, MAX_LINE_LENGTH, peer_address};
use crate::platform::{inbox_path, private_directory};
use crate::sockets::{Lines, READ_BYTES, Server, ServerConnection};
use crate::zod::{self, Field, Schema, text_of};

/// How long a new connection can wait before its first line.
const FIRST_LINE: Duration = Duration::from_secs(30);

/// The value is the `auth` line with the token of the receiver.
pub fn authorized(value: &Lossless, token: &str) -> bool {
    static AUTH: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![("type", Field::Needed(zod::literal("auth"))), ("token", Field::Needed(zod::text()))])
    });
    let given = AUTH.fit(value).and_then(|value| text_of(&value, "token"));
    given.is_some_and(|given| {
        // It reads all bytes also after a wrong one, so the time tells nothing.
        given.len() == token.len()
            && given.bytes().zip(token.bytes()).fold(0, |wrong, (left, right)| wrong | (left ^ right)) == 0
    })
}

/// An open inbox. It stays open when this value is gone; only `close` ends it.
pub struct Inbox {
    /// `uds:` and the path of the socket
    pub address: String,
    server: Server,
}

impl Inbox {
    /// Ends the connections, and deletes the socket file.
    pub async fn close(&self) -> io::Result<()> {
        self.server.close().await
    }
}

type Receive = Rc<dyn Fn(Frame) -> io::Result<()>>;

/// Listens in `directory` and gives each good frame to `receive`, whose error ends the connection. `file_name` is `<own PID>.sock` when it is `None`.
///
/// With a token, each connection must start with the `auth` line; Windows always needs it. Elsewhere Claude sends the line only when the receiver
/// has a key file, and an inbox with no token skips it as a wrong frame.
pub fn inbox(
    directory: &str,
    receive: impl Fn(Frame) -> io::Result<()> + 'static,
    file_name: Option<&str>,
    token: Option<&str>,
) -> io::Result<Inbox> {
    let token: Option<Rc<str>> = token.filter(|token| !token.is_empty()).map(Rc::from);
    if cfg!(windows) {
        if token.is_none() {
            return Err(io::Error::other("A Windows inbox needs a peer token"));
        }
    } else {
        private_directory(directory, Platform::CURRENT)?;
    }
    let path = inbox_path(directory, file_name, Platform::CURRENT);
    let receive: Receive = Rc::new(receive);
    let address = peer_address(&path);
    let serve = move |connection| serve(connection, token.clone(), Rc::clone(&receive));
    Ok(Inbox { address, server: Server::listen(path, serve)? })
}

async fn serve(mut connection: ServerConnection, token: Option<Rc<str>>, receive: Receive) {
    let mut deadline = Some(Instant::now() + FIRST_LINE);
    let mut is_open = token.is_none();
    let mut lines = Lines::default();
    let mut buffer = vec![0; READ_BYTES];
    loop {
        let read = connection.read(&mut buffer);
        let count = match deadline {
            Some(deadline) => timeout_at(deadline, read).await.unwrap_or(Ok(0)),
            None => read.await,
        };
        let Ok(count @ 1..) = count else { return };
        lines.push(&buffer[..count]);
        while let Some(line) = lines.next() {
            if js::utf16_len(&line) > MAX_LINE_LENGTH {
                return;
            }
            let value = js::read_lossless(&line);
            if !is_open {
                is_open = value.is_ok_and(|value| authorized(&value, token.as_deref().unwrap_or_default()));
                if !is_open {
                    return;
                }
                continue;
            }
            deadline = None;
            let Ok(value) = value else { return };
            let Ok(frame) = Frame::parse(&value) else { return };
            if let Some(frame) = frame
                && receive(frame).is_err()
            {
                return;
            }
        }
        if lines.rest.len() > MAX_LINE_LENGTH && js::utf16_len(&lines.rest) > MAX_LINE_LENGTH {
            return;
        }
    }
}
