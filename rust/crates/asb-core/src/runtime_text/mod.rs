//! The texts that Node.js 24 gives for a fault of the system, the network, or SQLite, where ASB shows them. A Rust text
//! (`No such file or directory (os error 2)`) never shows. `js::JsonSyntaxError` has the JSON texts of V8, `process::RunError` the texts
//! of a program, and `bun` the texts of the Bridge processes where Bun has other ones.

pub mod bun;
mod system;

use std::io;
use std::net::{IpAddr, SocketAddr};

pub(crate) use system::{
    CodedError, MAX_TEXT_LENGTH, buffer_text, describe, read_options, refused_value, text_of, too_long,
};
pub use system::{
    SystemCall, SystemError, read_file, read_range, read_text, read_text_of, remove_file, remove_file_sync,
    remove_known_file, uninterrupted,
};

use crate::process::error_code;

/// An error with a fixed text and `error.code`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixedError {
    pub code: &'static str,
    pub message: &'static str,
}

/// The server closed the connection before the head of its reply was complete.
pub const SOCKET_HANG_UP: FixedError = FixedError { code: "ECONNRESET", message: "socket hang up" };
/// The server closed the connection inside the body of its reply.
pub const REPLY_ABORTED: FixedError = FixedError { code: "ECONNRESET", message: "aborted" };
/// The server closed the connection inside the TLS handshake.
pub const CLOSED_IN_HANDSHAKE: FixedError = FixedError {
    code: "ECONNRESET",
    message: "Client network socket disconnected before secure TLS connection was established",
};
/// The reply is not HTTP.
pub const NOT_HTTP: FixedError =
    FixedError { code: "HPE_INVALID_CONSTANT", message: "Parse Error: Expected HTTP/, RTSP/ or ICE/" };
/// An `AbortError`: the signal of a request ended it, also at a time limit.
pub const ABORTED: FixedError = FixedError { code: "ABORT_ERR", message: "The operation was aborted" };

/// The address in the text of a connection error: IPv6 has no brackets, and a port 0 does not show.
pub fn address_text(address: SocketAddr) -> String {
    match address.port() {
        0 => address.ip().to_string(),
        port => format!("{}:{port}", address.ip()),
    }
}

/// `connect ECONNREFUSED 127.0.0.1:4629`. `address` is an `address_text` or the path of a socket. This is the text for a connection that failed
/// while the program waited for it; `connect_at_once_message` has the other one. A path that is too long always fails at once, so its text is
/// also here. `unix_socket::connect` makes the connection with the limit of Node.js.
pub fn connect_message(error: &io::Error, address: &str) -> String {
    let code = error_code(error);
    let is_path = address.contains(['/', '\\']);
    let local = if is_path && code == "EINVAL" { " - Local (undefined:undefined)" } else { "" };
    format!("connect {code} {address}{local}")
}

/// `connect ENETUNREACH 192.168.77.2:4630 - Local (0.0.0.0:0)`: the system call `connect` itself failed, for example because the network is down,
/// so Node.js also gives the local address. The caller must know this, because the same code can also come later. With tokio, `TcpStream::connect`
/// of a `SocketAddr` then gives its error at the first poll. `address` is the text of `ip`, which can have another form (`::ffff:102:304:81`).
// shortcut: on Windows, libuv gives the socket a local port before the call, so the text can have that port and not 0; read it from the socket if someone needs it.
pub fn connect_at_once_message(error: &io::Error, address: &str, ip: IpAddr) -> String {
    let message = connect_message(error, address);
    // libuv always gives this code later.
    if error_code(error) == "ECONNREFUSED" {
        return message;
    }
    format!("{message} - Local ({}:0)", if ip.is_ipv4() { "0.0.0.0" } else { "::" })
}

/// `connect EMFILE 127.0.0.1:4630 - Local (undefined:undefined)`: there is no socket, for example because no more files can be opened.
pub fn connect_without_socket_message(error: &io::Error, address: &str) -> String {
    format!("{} - Local (undefined:undefined)", connect_message(error, address))
}

/// `listen EADDRINUSE: address already in use 127.0.0.1:4629`. `address` is an `address_text`; `bun::listen_message` is for a socket path.
pub fn listen_message(error: &io::Error, address: &str) -> String {
    format!("listen {} {address}", system::code_and_text(&error_code(error)))
}

/// `read ECONNRESET`, `write EPIPE`: a call on an open connection. Also `kill ESRCH` of `process.kill`.
pub fn call_message(error: &io::Error, call: &str) -> String {
    format!("{call} {}", error_code(error))
}

/// The `error.code` of a host name that has no address: `ENOTFOUND`, or `EAI_AGAIN` when the name service did not answer. `host` is the
/// `hostname` of a URL, which is ASCII.
pub fn lookup_code(error: &io::Error, host: &str) -> String {
    // libuv has no room for a longer name, and asks no name service.
    if host.len() > 255 {
        return "EINVAL".into();
    }
    match error.raw_os_error() {
        // The name service of Windows.
        Some(11001) => return "ENOTFOUND".into(),
        Some(11002) => return "EAI_AGAIN".into(),
        Some(11003) => return "EAI_FAIL".into(),
        // A name service that fails with no error number: libuv takes this for an empty answer.
        Some(0) => return "ENOTFOUND".into(),
        // Another fault of the system, for example no more files can be opened.
        Some(_) => return error_code(error),
        None => {}
    }
    // On Unix, std gives only the text of the C library, in English because ASB sets no locale.
    let text = error.to_string();
    let has = |part| text.contains(part);
    let code = if has("Temporary failure") || has("Try again") {
        "EAI_AGAIN"
    } else if has("Non-recoverable") {
        "EAI_FAIL"
    } else {
        "ENOTFOUND"
    };
    code.into()
}

/// `spawn` of Node.js gives these start errors to its `error` event. It throws each other one.
pub fn is_spawn_event(error: &io::Error) -> bool {
    matches!(error_code(error).as_str(), "EACCES" | "EAGAIN" | "EMFILE" | "ENFILE" | "ENOENT")
}

/// `spawn made-up ENOENT`: the program did not start. The text of an error that Node.js throws has no program.
pub fn spawn_message(error: &io::Error, program: &str) -> String {
    let code = error_code(error);
    if is_spawn_event(error) { format!("spawn {program} {code}") } else { format!("spawn {code}") }
}

/// `getaddrinfo ENOTFOUND example.invalid`
pub fn lookup_message(error: &io::Error, host: &str) -> String {
    format!("getaddrinfo {} {host}", lookup_code(error, host))
}

/// The text of a `node:sqlite` error: `sqlite3_errmsg` with none of the additions of rusqlite.
pub fn sqlite_message(error: &rusqlite::Error) -> String {
    use rusqlite::Error;
    match error {
        // rusqlite adds the path of a database that it cannot open.
        Error::SqliteFailure(_, Some(text)) if text.starts_with("unable to open database file") => {
            "unable to open database file".to_owned()
        }
        Error::SqlInputError { msg, .. } => msg.clone(),
        Error::IntegralValueOutOfRange(_, value) => {
            format!("Value is too large to be represented as a JavaScript number: {value}")
        }
        error => error.to_string(),
    }
}
