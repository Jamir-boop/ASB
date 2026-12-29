//! Connections to a socket path, and the servers of the Bridge.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

/// `net.createConnection(path)` of Node.js: a path of at most 108 bytes on Linux, and `EINVAL` for a longer one. A server with a full queue is an error
/// at once (`EAGAIN`), where `connect` of std and tokio waits with no limit. `runtime_text::bun` has the one of the Bridge. For tokio, call
/// `set_nonblocking(true)` and then `UnixStream::from_std`.
// shortcut: macOS has the same rule with 104 bytes, and rustix refuses that one length there; it needs the system call.
pub fn connect(path: impl AsRef<Path>) -> io::Result<UnixStream> {
    let path = path.as_ref();
    #[cfg(target_os = "linux")]
    if path.as_os_str().len() == 108 {
        return connect_long(path);
    }
    connect_short(path)
}

/// Connects with a short name of the same file: rustix and std want room for a zero at the end, which Linux does not need.
#[cfg(target_os = "linux")]
fn connect_long(path: &Path) -> io::Result<UnixStream> {
    use rustix::fs::{Mode, OFlags, open};
    use std::os::fd::AsRawFd;
    let file = open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?;
    connect_short(format!("/proc/self/fd/{}", file.as_raw_fd()).as_ref())
}

/// A new socket, and the address of `path`.
fn socket(path: &Path) -> io::Result<(OwnedFd, rustix::net::SocketAddrUnix)> {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};
    let address = SocketAddrUnix::new(path).map_err(|_| rustix::io::Errno::INVAL)?;
    let (family, kind) = (AddressFamily::UNIX, SocketType::STREAM);
    #[cfg(target_os = "linux")]
    let socket = rustix::net::socket_with(family, kind, rustix::net::SocketFlags::CLOEXEC, None)?;
    #[cfg(not(target_os = "linux"))]
    let socket = {
        let socket = rustix::net::socket(family, kind, None)?;
        rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::CLOEXEC)?;
        socket
    };
    Ok((socket, address))
}

/// A server with the longest queue that the system allows.
pub(crate) fn listen_short(path: &Path) -> io::Result<UnixListener> {
    let (socket, address) = socket(path)?;
    rustix::net::bind(&socket, &address)?;
    rustix::net::listen(&socket, -1)?;
    Ok(socket.into())
}

/// The socket is nonblocking only for the call.
pub(crate) fn connect_short(path: &Path) -> io::Result<UnixStream> {
    use rustix::io::{ioctl_fionbio, retry_on_intr};
    use rustix::net::connect;
    let (socket, address) = socket(path)?;
    ioctl_fionbio(&socket, true)?;
    retry_on_intr(|| connect(&socket, &address))?;
    ioctl_fionbio(&socket, false)?;
    Ok(socket.into())
}
