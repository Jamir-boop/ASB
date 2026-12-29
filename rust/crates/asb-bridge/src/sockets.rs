//! The private servers and the client connections of the Bridge (`net` of Bun): Unix sockets, and named pipes on Windows.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use asb_core::process::error_code;
use asb_core::runtime_text::ABORTED;
use asb_core::text::Utf8Decoder;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::task::{JoinHandle, JoinSet, spawn_local};
use tokio::time::{Instant, sleep, timeout_at};

use crate::platform::unlink;

#[cfg(unix)]
pub(crate) use unix::{ClientConnection, ServerConnection};
#[cfg(unix)]
use unix::{Listener, open};
#[cfg(windows)]
pub(crate) use windows::{ClientConnection, ServerConnection};
#[cfg(windows)]
use windows::{Listener, open};

pub(crate) const READ_BYTES: usize = 64 * 1024;

/// A server that only this user can reach.
pub(crate) struct Server {
    path: String,
    accept: RefCell<Option<JoinHandle<()>>>,
    connections: Rc<RefCell<JoinSet<()>>>,
}

impl Server {
    /// Listens at `path` and runs `serve` for each connection. The end of `serve` ends the connection.
    pub(crate) fn listen<F: Future<Output = ()> + 'static>(
        path: String,
        serve: impl Fn(ServerConnection) -> F + 'static,
    ) -> io::Result<Self> {
        let mut listener = Listener::bind(&path)?;
        let connections = Rc::new(RefCell::new(JoinSet::new()));
        let open = Rc::clone(&connections);
        let accept = spawn_local(async move {
            loop {
                match listener.accept().await {
                    Ok(connection) => {
                        let mut open = open.borrow_mut();
                        while open.try_join_next().is_some() {}
                        open.spawn_local(serve(connection));
                    }
                    // For example, no file number is free: the connection waits in the queue.
                    Err(_) => sleep(Duration::from_millis(50)).await,
                }
            }
        });
        Ok(Self { path, accept: RefCell::new(Some(accept)), connections })
    }

    /// Ends the connections and then the server. As Bun does, it deletes the file at the path also when it is a new one.
    pub(crate) async fn close(&self) -> io::Result<()> {
        let accept = self.accept.take().ok_or_else(|| io::Error::other("Server is not running."))?;
        accept.abort();
        let mut connections = self.connections.take();
        connections.shutdown().await;
        let _ = accept.await;
        if cfg!(unix) {
            let _ = unlink(&self.path);
        }
        Ok(())
    }
}

/// `net.createConnection(path)` and the wait for its `connect` until the deadline.
pub(crate) async fn connect(path: &str, deadline: Instant) -> io::Result<ClientConnection> {
    timeout_at(deadline, open(path))
        .await
        .unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, ABORTED.message)))
}

/// The text of an error on an open connection: `write EPIPE`.
pub(crate) fn call_error(call: &str, error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{call} {}", error_code(error)))
}

/// The lines of a connection that reads with `setEncoding('utf8')`.
#[derive(Default)]
pub(crate) struct Lines {
    decoder: Utf8Decoder,
    /// The text after the lines that `next` gave.
    pub(crate) rest: String,
    /// The part of `rest` that has no line end.
    searched: usize,
}

impl Lines {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.rest += &self.decoder.push(bytes);
    }

    /// The next complete line, without its line end.
    pub(crate) fn next(&mut self) -> Option<String> {
        let Some(end) = self.rest[self.searched..].find('\n') else {
            self.searched = self.rest.len();
            return None;
        };
        let rest = self.rest.split_off(self.searched + end + 1);
        let mut line = std::mem::replace(&mut self.rest, rest);
        line.pop();
        self.searched = 0;
        Some(line)
    }
}

/// Reads until the end of the data, and gives an error of the connection.
pub(crate) async fn drain(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<()> {
    let mut buffer = vec![0; READ_BYTES];
    while reader.read(&mut buffer).await.map_err(|error| call_error("read", &error))? > 0 {}
    Ok(())
}

#[cfg(unix)]
mod unix {
    use std::io;

    use asb_core::runtime_text::bun;
    use asb_core::safe_file::set_mode;
    use rustix::fs::Mode;
    use rustix::process::umask;
    use tokio::io::Interest;
    use tokio::net::{UnixListener, UnixStream};

    pub type ServerConnection = UnixStream;
    pub type ClientConnection = UnixStream;

    pub struct Listener(UnixListener);

    impl Listener {
        pub fn bind(path: &str) -> io::Result<Self> {
            // The umask is one value for the process, but this thread makes no other file until it is back.
            let mask = umask(Mode::from_raw_mode(0o077));
            let listener = bun::listen(path);
            umask(mask);
            let listener = listener.map_err(|error| io::Error::new(error.kind(), bun::listen_message(&error, path)))?;
            set_mode(path, 0o600)?;
            listener.set_nonblocking(true)?;
            UnixListener::from_std(listener).map(Self)
        }

        pub async fn accept(&mut self) -> io::Result<ServerConnection> {
            self.0.accept().await.map(|(connection, _)| connection)
        }
    }

    pub async fn open(path: &str) -> io::Result<ClientConnection> {
        let stream = bun::connect(path);
        let stream = stream.map_err(|error| io::Error::new(error.kind(), bun::connect_message(&error, path)))?;
        stream.set_nonblocking(true)?;
        let stream = UnixStream::from_std(stream)?;
        // Bun sees the connect in its next turn: a server that ended the connection until then is a failed connect, so nothing was sent.
        if stream.ready(Interest::WRITABLE).await?.is_write_closed() {
            return Err(io::Error::new(io::ErrorKind::ConnectionReset, format!("connect ECONNRESET {path}")));
        }
        Ok(stream)
    }
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::time::Duration;

    use asb_core::runtime_text::bun;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};
    use tokio::time::sleep;
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

    pub type ServerConnection = NamedPipeServer;
    pub type ClientConnection = NamedPipeClient;

    /// As libuv, it keeps 4 free pipe instances. `pipe_proof` opens a pipe only once, so a client with no free instance is refused.
    pub struct Listener {
        path: String,
        free: [NamedPipeServer; 4],
    }

    impl Listener {
        pub fn bind(path: &str) -> io::Result<Self> {
            // The first instance fails when another process has the name.
            let create = |is_first| {
                let instance = ServerOptions::new().first_pipe_instance(is_first).create(path);
                instance.map_err(|error| io::Error::new(error.kind(), bun::listen_message(&error, path)))
            };
            Ok(Self { path: path.to_owned(), free: [create(true)?, create(false)?, create(false)?, create(false)?] })
        }

        pub async fn accept(&mut self) -> io::Result<ServerConnection> {
            let [first, second, third, fourth] = &self.free;
            // The oldest instance first, because it gets the first client.
            let (index, connected) = tokio::select! {
                biased;
                connected = first.connect() => (0, connected),
                connected = second.connect() => (1, connected),
                connected = third.connect() => (2, connected),
                connected = fourth.connect() => (3, connected),
            };
            let next = ServerOptions::new().create(&self.path)?;
            self.free[index..].rotate_left(1);
            let connection = std::mem::replace(&mut self.free[3], next);
            // A client that is gone again uses up its instance.
            connected.map(|()| connection)
        }
    }

    /// As libuv, it waits while all instances of the pipe are busy.
    pub async fn open(path: &str) -> io::Result<ClientConnection> {
        loop {
            match ClientOptions::new().open(path) {
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    sleep(Duration::from_millis(5)).await;
                }
                result => {
                    return result.map_err(|error| io::Error::new(error.kind(), bun::connect_message(&error, path)));
                }
            }
        }
    }
}
