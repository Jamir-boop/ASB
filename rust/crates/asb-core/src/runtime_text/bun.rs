//! The texts of Bun 1.4.2, where they are not those of Node.js. Of the calls of the Bridge, these have the text of Node.js: reads, writes,
//! `lstat`, `unlink`, `rename`, `chmod`, `readdir`, `readlink`, and `mkdir` of one folder. `realpathSync(path)` is
//! `fs::canonicalize(path).with_path("lstat", path)`, but Bun takes an empty path as the process folder and `none/../file` as `file`. The other rules of Bun for an empty, refused, or long path are in `SystemError` and `with_path`.

use std::fs;
use std::io;
use std::path::Path;

use super::system::{describe, path_is_directory};
use super::{FixedError, SystemCall as _, SystemError, listen_message as node_listen_message};
use crate::js::{first_unit, utf16_len, utf16_slice};
use crate::process::error_code;
use crate::program::{self, Origin, Stream};
use crate::runtime_text::uninterrupted;
use crate::safe_file::{MakeDir, make_dir};

/// `fetch` to a port where nothing listens.
pub const FETCH_REFUSED: FixedError =
    FixedError { code: "ConnectionRefused", message: "Unable to connect. Is the computer able to access the url?" };
/// `fetch` to a server that closes the connection before its reply.
pub const FETCH_CLOSED: FixedError = FixedError {
    code: "ECONNRESET",
    message: "The socket connection was closed unexpectedly. For more information, pass `verbose: true` in the second argument to fetch()",
};
/// The `TimeoutError` of `AbortSignal.timeout`, whose `code` is the number 23.
pub const TIMED_OUT: FixedError = FixedError { code: "23", message: "The operation timed out." };

/// `kill() failed: EPERM: Operation not permitted`. `code` is a `process::pid_error`.
pub fn kill_message(code: &str) -> String {
    match code {
        "EPERM" => "kill() failed: EPERM: Operation not permitted".into(),
        "ESRCH" => "kill() failed: ESRCH: No such process".into(),
        code => format!("kill() failed: {code}"),
    }
}

/// The error of a program in a Bridge process whose parent ignores SIGCHLD: the system then keeps no exit status. It comes when the program ends.
pub const NO_EXIT_STATUS: FixedError = FixedError { code: "ECHILD", message: "ECHILD: unknown error, waitpid" };

/// The text for a program that did not start. `error` has no number of the system when the search on `PATH` found no file, as `run_command`
/// gives it.
pub fn spawn_message(error: &io::Error, program: &str) -> String {
    if error.raw_os_error().is_none() {
        return format!("Executable not found in $PATH: \"{program}\"");
    }
    let (code, path) = (error_code(error), Some(program.to_owned()));
    let (errno, kind) = (error.raw_os_error(), error.kind());
    SystemError { code, errno, call: "posix_spawn", path, second_path: None, kind }.to_string()
}

/// The size of two buffers of Bun: the one for a path on Linux, with a NUL at its end, and the one for the text of a system error.
pub(super) const BUFFER: usize = 4096;

/// Each file call then gives the error of an `open`.
pub(super) fn has_no_room(path: &Path) -> bool {
    cfg!(target_os = "linux") && path.as_os_str().len() >= BUFFER
}

/// A refused path in an error text.
pub(super) fn quote(text: &str) -> String {
    let mut quoted = String::from("\"");
    for char in text.chars() {
        match char {
            '"' | '\\' => quoted.extend(['\\', char]),
            '\u{8}' => quoted += "\\b",
            '\t' => quoted += "\\t",
            '\n' => quoted += "\\n",
            '\u{c}' => quoted += "\\f",
            '\r' => quoted += "\\r",
            '\0'..' ' | '\u{2028}' | '\u{2029}' | '\u{feff}' => quoted += &format!("\\u{:04X}", u32::from(char)),
            _ => quoted.push(char),
        }
    }
    quoted + "\""
}

/// `mkdirSync(folder, { recursive: true, mode: 0o700 })`
pub fn create_private_dir(folder: impl AsRef<Path>) -> io::Result<()> {
    make_dir(folder.as_ref(), 0o700, MakeDir::Bun)
}

/// `rmSync(file, { force })`
pub fn remove_file_sync(file: impl AsRef<Path>, force: bool) -> io::Result<()> {
    let file = file.as_ref();
    if has_no_room(file) || file.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(io::Error::from(io::ErrorKind::InvalidFilename)).with_path("open", file);
    }
    let Err(error) = fs::remove_file(file) else { return Ok(()) };
    if uninterrupted(|| fs::symlink_metadata(file)).is_ok_and(|info| info.is_dir()) {
        return Err(path_is_directory(file));
    }
    let code = error_code(&error);
    let (code, call) = match code.as_str() {
        "ENOENT" if force => return Ok(()),
        "ENOENT" => (code, "lstat"),
        "EACCES" | "EBUSY" | "ELOOP" | "ENAMETOOLONG" | "ENOMEM" | "EROFS" => (code, "rm"),
        // Bun has no other codes here.
        _ => ("EFAULT".to_owned(), "rm"),
    };
    let path = Some(file.to_string_lossy().into_owned());
    Err(SystemError { code, errno: error.raw_os_error(), call, path, second_path: None, kind: error.kind() }.into())
}

/// `process.stdout.write(text)`: a closed pipe ends the process with exit code 1. Bun shows no name before the text of a system error.
///
/// Not for `pi-host`: an error of stdout is its shutdown (`bridge/src/pi-host.ts:185`), which ends with exit code 0. It calls
/// `program::write_or_else`.
pub fn write_stdout(text: &str) {
    program::write_or_else(Stream::Stdout, text, |error| {
        program::end(Origin::Exception, "", &describe(error, "write", None, None).to_string());
    });
}

/// Bun reaches a socket path of 108 bytes and more through its open folder, as `/proc/self/fd/<number>/<name>`, so only a name that is too long for
/// this is `EINVAL`, and also a folder that does not open. The folder must stay open for the call with this path.
#[cfg(target_os = "linux")]
fn through_folder(path: &Path) -> io::Result<(std::os::fd::OwnedFd, std::path::PathBuf)> {
    use rustix::fs::{Mode, OFlags, open};
    use std::ffi::OsStr;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    let end = bytes.iter().rposition(|byte| *byte == b'/').ok_or(rustix::io::Errno::INVAL)?;
    let name = OsStr::from_bytes(&bytes[end + 1..]);
    // The room for the name beside a number of two digits, which a Bun process has here.
    if name.len() > 91 {
        return Err(rustix::io::Errno::INVAL.into());
    }
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let folder = open(OsStr::from_bytes(&bytes[..end]), flags, Mode::empty()).map_err(|_| rustix::io::Errno::INVAL)?;
    let short = Path::new(&format!("/proc/self/fd/{}", folder.as_raw_fd())).join(name);
    Ok((folder, short))
}

/// `net.createConnection(path)`
#[cfg(unix)]
pub fn connect(path: impl AsRef<Path>) -> io::Result<std::os::unix::net::UnixStream> {
    let path = path.as_ref();
    #[cfg(target_os = "linux")]
    if path.as_os_str().len() >= 108 {
        let (_folder, short) = through_folder(path)?;
        return crate::unix_socket::connect_short(&short);
    }
    crate::unix_socket::connect_short(path)
}

/// `server.listen(path)`
#[cfg(unix)]
pub fn listen(path: impl AsRef<Path>) -> io::Result<std::os::unix::net::UnixListener> {
    let path = path.as_ref();
    #[cfg(target_os = "linux")]
    if path.as_os_str().len() >= 108 {
        let (_folder, short) = through_folder(path)?;
        return crate::unix_socket::listen_short(&short);
    }
    crate::unix_socket::listen_short(path)
}

/// The text for a connection to a socket path, for example `connect ECONNREFUSED /run/x.sock`. The code in the text is also `error.code`.
pub fn connect_message(error: &io::Error, path: &str) -> String {
    let code = error_code(error);
    // Bun has no other codes here: a socket whose queue is full (EAGAIN) also refuses.
    let known = matches!(code.as_str(), "EACCES" | "EADDRNOTAVAIL" | "EINVAL" | "ENOENT");
    format!("connect {} {path}", if known { &code } else { "ECONNREFUSED" })
}

/// The text for a server on a socket path.
pub fn listen_message(error: &io::Error, path: &str) -> String {
    match error_code(error).as_str() {
        "EACCES" | "EADDRINUSE" | "EINVAL" => node_listen_message(error, path),
        _ => format!("Failed to listen at {path}"),
    }
}

/// `await reply.json()`: an empty reply has another text than `JSON.parse`.
pub fn reply_json_message(text: &str) -> String {
    if text.is_empty() { "Unexpected end of JSON input".into() } else { json_message(text) }
}

/// The text of the `SyntaxError` of JavaScriptCore for a text that `js::parse` refused.
pub fn json_message(text: &str) -> String {
    let fault = Reader { text, at: 0, stuck: false }.document().err();
    format!("JSON Parse error: {}", fault.as_deref().unwrap_or(NO_REASON))
}

const NO_REASON: &str = "Unable to parse JSON string";
/// A name with more UTF-16 units is cut.
const MAX_NAME: usize = 200;

enum Token<'a> {
    End,
    Mark(char),
    Text,
    /// A number or a word of JSON.
    Value,
    Name(&'a str),
    /// What comes after a number with no digits in its exponent: JavaScriptCore reads no more, and has no text of its own for it.
    Stuck,
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
    stuck: bool,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn document(&mut self) -> Result<(), String> {
        // For each open container: it is an object.
        let mut open = Vec::new();
        let mut token = self.token()?;
        loop {
            // A value starts with this token.
            match token {
                Token::Mark('[') => {
                    token = self.token()?;
                    if !matches!(token, Token::Mark(']')) {
                        open.push(false);
                        continue;
                    }
                }
                Token::Mark('{') => match self.token()? {
                    Token::Mark('}') => {}
                    Token::Text => {
                        open.push(true);
                        token = self.after_colon()?;
                        continue;
                    }
                    _ => return Err("Expected '}'".into()),
                },
                Token::Text | Token::Value => {}
                Token::End => return Err("Unexpected EOF".into()),
                Token::Mark(mark) => return Err(format!("Unexpected token '{mark}'")),
                Token::Name(name) if utf16_len(name) > MAX_NAME => {
                    let start = utf16_slice(name, 0, Some(MAX_NAME as isize));
                    return Err(format!("Unexpected identifier \"{start}...\""));
                }
                Token::Name(name) => return Err(format!("Unexpected identifier \"{name}\"")),
                Token::Stuck => return Err(NO_REASON.into()),
            }
            // The value is complete: close the containers that end here, and go to the next value.
            loop {
                let next = self.token()?;
                match (open.last(), next) {
                    (None, Token::End) => return Ok(()),
                    (None, _) => return Err(NO_REASON.into()),
                    (Some(true), Token::Mark('}')) | (Some(false), Token::Mark(']')) => {
                        open.pop();
                    }
                    (Some(true), Token::Mark(',')) => {
                        if !matches!(self.token()?, Token::Text) {
                            return Err("Property name must be a string literal".into());
                        }
                        token = self.after_colon()?;
                        break;
                    }
                    (Some(false), Token::Mark(',')) => {
                        token = self.token()?;
                        if matches!(token, Token::Mark(']')) {
                            return Err("Unexpected comma at the end of array expression".into());
                        }
                        break;
                    }
                    (Some(true), _) => return Err("Expected '}'".into()),
                    (Some(false), _) => return Err("Expected ']'".into()),
                }
            }
        }
    }

    /// The colon after a name, and the first token of the value.
    fn after_colon(&mut self) -> Result<Token<'a>, String> {
        match self.token()? {
            Token::Mark(':') => self.token(),
            _ => Err("Expected ':' before value in object property definition".into()),
        }
    }

    fn token(&mut self) -> Result<Token<'a>, String> {
        if self.stuck {
            return Ok(Token::Stuck);
        }
        let rest = self.rest();
        self.at += rest.len() - rest.trim_start_matches([' ', '\t', '\n', '\r']).len();
        let Some(first) = self.peek() else { return Ok(Token::End) };
        match first {
            '"' => return self.string(),
            '-' | '0'..='9' => return self.number(),
            '[' | ']' | '{' | '}' | ',' | ':' | '(' | ')' | ';' | '=' | '.' => {
                self.at += 1;
                return Ok(Token::Mark(first));
            }
            '\'' => return Err("Single quotes (') are not allowed in JSON".into()),
            _ => {}
        }
        if let Some(word) = ["true", "false", "null"].iter().find(|word| self.rest().starts_with(**word)) {
            self.at += word.len();
            return Ok(Token::Value);
        }
        // JavaScriptCore knows only these two joiners outside ASCII, and not at the start.
        let starts_name = |char: char| char.is_ascii_alphanumeric() || matches!(char, '_' | '$');
        let in_name = |char: char| starts_name(char) || matches!(char, '\u{200c}' | '\u{200d}');
        if !starts_name(first) {
            return Err(format!("Unrecognized token '{}'", first_unit(first)));
        }
        let rest = self.rest();
        let name = &rest[..rest.find(|char| !in_name(char)).unwrap_or(rest.len())];
        self.at += name.len();
        Ok(Token::Name(name))
    }

    fn string(&mut self) -> Result<Token<'a>, String> {
        self.at += 1;
        loop {
            let char = self.peek().filter(|char| *char >= ' ');
            self.at += char.map_or(0, char::len_utf8);
            match char {
                None => return Err("Unterminated string".into()),
                Some('"') => return Ok(Token::Text),
                Some('\\') => self.escape()?,
                Some(_) => {}
            }
        }
    }

    fn escape(&mut self) -> Result<(), String> {
        match self.peek() {
            None => return Err("Unterminated string".into()),
            Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => self.at += 1,
            Some('u') => {
                self.at += 1;
                let rest = self.rest();
                // At most five characters have the four units.
                let near: String = rest.chars().take(5).collect();
                if utf16_len(&near) < 4 {
                    return Err("\\u must be followed by 4 hex digits".into());
                }
                let digits = utf16_slice(&near, 0, Some(4));
                if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(format!("\"\\u{digits}\" is not a valid unicode escape"));
                }
                self.at += 4;
            }
            Some(other) => return Err(format!("Invalid escape character {}", first_unit(other))),
        }
        Ok(())
    }

    /// Reads digits, and tells if there was one.
    fn digits(&mut self) -> bool {
        let rest = self.rest();
        let count = rest.len() - rest.trim_start_matches(|char: char| char.is_ascii_digit()).len();
        self.at += count;
        count > 0
    }

    fn number(&mut self) -> Result<Token<'a>, String> {
        self.at += usize::from(self.peek() == Some('-'));
        if self.peek() == Some('0') {
            self.at += 1;
        } else if !self.digits() {
            return Err("Invalid number".into());
        }
        if self.peek() == Some('.') {
            self.at += 1;
            if !self.digits() {
                return Err("Invalid digits after decimal point".into());
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.at += 1;
            self.at += usize::from(matches!(self.peek(), Some('+' | '-')));
            self.stuck = !self.digits();
        }
        Ok(Token::Value)
    }
}
