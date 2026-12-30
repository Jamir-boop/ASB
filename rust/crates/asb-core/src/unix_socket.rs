//! Connections to a socket path, and the servers of the Bridge.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

/// A server with a full queue is an error at once, where `connect` of std and tokio waits with no limit. For tokio, call `set_nonblocking(true)`
/// and then `UnixStream::from_std`.
pub fn connect(path: impl AsRef<Path>) -> io::Result<UnixStream> {
    use rustix::io::{ioctl_fionbio, retry_on_intr};
    with_short_path(path.as_ref(), |path| {
        let (socket, address) = socket(path)?;
        // The socket is nonblocking only for the call.
        ioctl_fionbio(&socket, true)?;
        retry_on_intr(|| rustix::net::connect(&socket, &address))?;
        ioctl_fionbio(&socket, false)?;
        Ok(socket.into())
    })
}

/// A server with the longest queue that the system allows.
pub fn listen(path: impl AsRef<Path>) -> io::Result<UnixListener> {
    with_short_path(path.as_ref(), |path| {
        let (socket, address) = socket(path)?;
        rustix::net::bind(&socket, &address)?;
        rustix::net::listen(&socket, -1)?;
        Ok(socket.into())
    })
}

/// Linux has room for a socket path of 107 bytes. A longer one goes through its open folder, as `/proc/self/fd/<number>/<name>`, so only the name has
/// a limit then.
fn with_short_path<T>(path: &Path, call: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    #[cfg(target_os = "linux")]
    if path.as_os_str().len() >= 108
        && let (Some(folder), Some(name)) = (path.parent(), path.file_name())
    {
        use rustix::fs::{Mode, OFlags, open};
        use std::os::fd::AsRawFd as _;
        // It stays open for the call.
        let folder = open(folder, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        return call(&Path::new(&format!("/proc/self/fd/{}", folder.as_raw_fd())).join(name));
    }
    call(path)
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
