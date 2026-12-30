//! What the hook programs of the agents have in common. An agent starts them inside its own turn and reads their one reply, so they end with code 0,
//! whatever happens: bad input, no engine, a full disk, or a panic.

use std::fs;
use std::io::{self, ErrorKind};
use std::sync::{Mutex, PoisonError, TryLockError, mpsc};
use std::time::Duration;

use asb_core::focus::read_proc;
use asb_core::js::{self, Lossless, Units};
use asb_core::platform::{Env, Platform};
use asb_core::process::{Runner, parent_pid, pid_alive, random_uuid, run_command};
pub(crate) use asb_core::requests::MAX_DISPLAY_TEXT as MAX_SHOWN;
use asb_core::requests::is_hidden;
use asb_core::safe_file::TemporaryFile;
use asb_engine::instance::{RequestOptions, read_service_runtime, request_instance};

/// The largest input of a hook, in bytes.
pub(crate) const MAX_INPUT: usize = 256 * 1024;

/// The JSON of the agent on stdin; `None` when it is longer than `max` bytes. The rest then stays unread.
pub(crate) fn read_input(max: usize) -> io::Result<Option<String>> {
    Ok(read_all_input(max)?.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

/// All bytes of stdin, as Node.js reads them; `None` when there are more than `max`.
pub fn read_all_input(max: usize) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        match read_stdin(&mut chunk) {
            Ok(0) => return Ok(Some(bytes)),
            Ok(size) => bytes.extend_from_slice(&chunk[..size]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => wait_for_input()?,
            Err(error) => return Err(error),
        }
        if bytes.len() > max {
            return Ok(None);
        }
    }
}

/// Node.js gives an empty input for a folder, and an error for a stdin that is open only for writing. `std::io::Stdin` hides that error.
///
/// While the other side of a terminal closes, a read gives EIO, and directly after it the end of the input. Node.js sees only the end. Where EIO
/// stays, it is an error there too.
#[cfg(unix)]
fn read_stdin(chunk: &mut [u8]) -> io::Result<usize> {
    use rustix::io::Errno;
    for _ in 0..20 {
        match rustix::io::read(io::stdin(), &mut *chunk) {
            Err(Errno::ISDIR) => return Ok(0),
            Err(Errno::IO) => std::thread::sleep(Duration::from_millis(5)),
            result => return Ok(result?),
        }
    }
    Err(Errno::IO.into())
}

#[cfg(not(unix))]
fn read_stdin(chunk: &mut [u8]) -> io::Result<usize> {
    io::Read::read(&mut io::stdin(), chunk)
}

/// Another program made stdin nonblocking.
#[cfg(unix)]
pub(crate) fn wait_for_input() -> io::Result<()> {
    use rustix::event::{PollFd, PollFlags, poll};
    match poll(&mut [PollFd::new(&io::stdin(), PollFlags::IN)], None) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
pub(crate) fn wait_for_input() -> io::Result<()> {
    Err(ErrorKind::WouldBlock.into())
}

/// The JSON object of the agent.
pub(crate) fn object_of(text: &str) -> io::Result<Option<Lossless>> {
    let value = js::parse_lossless(text).map_err(io::Error::other)?;
    Ok(Some(value).filter(|value| matches!(value, Lossless::Object(_))))
}

/// The text of a field; `None` for another type.
pub(crate) fn text_in<'a>(value: &'a Lossless, key: &str) -> Option<&'a Units> {
    if let Some(Lossless::String(text)) = value.get(key) { Some(text) } else { None }
}

pub(crate) fn is_text(value: Option<&Lossless>, wanted: &str) -> bool {
    matches!(value, Some(Lossless::String(text)) if *text == Units::from(wanted))
}

pub(crate) fn is_hidden_unit(unit: u16) -> bool {
    char::from_u32(unit.into()).is_some_and(is_hidden)
}

pub(crate) fn cut(text: Units, max: usize) -> Units {
    if text.len() > max { text.slice(0, Some(max as isize - 1)).between("", "…") } else { text }
}

/// A display text that the phone may see in part: the hidden characters removed, then cut to its limit.
pub(crate) fn shown(text: &Units, max: usize) -> Units {
    cut(text.as_slice().iter().copied().filter(|unit| !is_hidden_unit(*unit)).collect::<Vec<_>>().into(), max)
}

/// `{ label, text, mono }`
pub(crate) fn item(label: &str, text: Units, is_mono: bool) -> Lossless {
    object([("label", text_of(label)), ("text", text.into()), ("mono", Lossless::Bool(is_mono))])
}

pub(crate) fn object<'a>(entries: impl IntoIterator<Item = (&'a str, Lossless)>) -> Lossless {
    asb_core::machine_group::object(entries)
}

pub(crate) fn text_of(text: &str) -> Lossless {
    asb_core::machine_group::text(text)
}

/// Opens a question or an approval in the engine, if one runs. The agent shows its own dialog in each case, so no answer counts.
pub(crate) fn open_request(env: &Env, platform: Platform, home: &str, body: Lossless) {
    let Some(runtime) = read_service_runtime(env, platform, home) else { return };
    let Ok(program) = asb_engine::runtime() else { return };
    let options = RequestOptions {
        method: "POST",
        body: Some(body),
        timeout: Duration::from_millis(1500),
        max_bytes: 4096,
        headers: Vec::new(),
    };
    let _ = program.block_on(request_instance(&runtime, "/api/agent/wait", options));
}

/// The one reply of a hook. The first text counts.
pub struct Reply {
    is_sent: Mutex<bool>,
    write: Box<dyn Fn(&str) + Send + Sync>,
}

impl Reply {
    pub fn new(write: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self { is_sent: Mutex::new(false), write: Box::new(write) }
    }

    pub fn give(&self, text: &str) {
        // The lock stays until the text is out: another thread can end the program directly after its own call.
        let mut is_sent = self.is_sent.lock().unwrap_or_else(PoisonError::into_inner);
        if !std::mem::replace(&mut *is_sent, true) {
            (self.write)(text);
        }
    }

    /// `give` for a panic, which can come from the write itself.
    fn give_at_panic(&self, text: &str) {
        if !matches!(self.is_sent.try_lock(), Err(TryLockError::WouldBlock)) {
            self.give(text);
        }
    }

    /// A panic of this program gives `text` too, prints nothing, and ends it with code 0.
    pub fn give_for_panics(self: &std::sync::Arc<Self>, text: &'static str) {
        let reply = self.clone();
        std::panic::set_hook(Box::new(move |_| {
            reply.give_at_panic(text);
            asb_core::program::exit(0);
        }));
    }
}

/// Runs `end` in its own thread after `limit`, also while the program waits for a file or its input. The drop of the result stops it.
#[must_use]
pub(crate) fn end_after(limit: Duration, end: impl FnOnce() + Send + 'static) -> mpsc::Sender<()> {
    let (stop, stopped) = mpsc::channel();
    // With no thread, the program goes on without a limit.
    let _ = std::thread::Builder::new().name("asb-hook-limit".into()).spawn(move || {
        if stopped.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
            end();
        }
    });
    stop
}

/// What the record of a session needs from the system. `Default` values of the options are the ones at the write.
#[derive(Clone, Copy)]
pub struct RecordTools<'a> {
    pub env: &'a Env,
    /// `None`: this user has no home folder, so there is no record.
    pub home: Option<&'a str>,
    pub platform: Platform,
    /// The record folder, in place of the one of the platform.
    pub dir: Option<&'a str>,
    pub now_ms: Option<i64>,
    /// The search for the agent starts above this process.
    pub start_pid: Option<u32>,
    pub read: &'a dyn Fn(u32, &str) -> io::Result<String>,
    pub run: Runner<'a>,
    pub is_alive: &'a dyn Fn(u32) -> bool,
}

impl<'a> RecordTools<'a> {
    pub fn system(env: &'a Env, home: Option<&'a str>) -> Self {
        Self {
            env,
            home,
            platform: Platform::CURRENT,
            dir: None,
            now_ms: None,
            start_pid: None,
            read: &read_proc,
            run: &run_command,
            is_alive: &pid_alive,
        }
    }

    pub(crate) fn home(&self) -> io::Result<&'a str> {
        self.home.ok_or_else(|| ErrorKind::NotFound.into())
    }

    pub(crate) fn now_ms(&self) -> Lossless {
        Lossless::Number(self.now_ms.unwrap_or_else(js::now_ms) as f64)
    }

    pub(crate) fn parent_pid(&self) -> u32 {
        self.start_pid.unwrap_or_else(parent_pid)
    }
}

/// Writes a record in one step, with mode 0600.
pub(crate) fn write_record(file: &str, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    TemporaryFile::create(format!("{file}.{}.tmp", random_uuid()), 0o600, |handle| handle.write_all(bytes))?
        .rename_to(file)
}

/// The file is a regular one and has at most `max` bytes.
pub(crate) fn is_small_file(info: &fs::Metadata, max: u64) -> bool {
    info.is_file() && info.len() <= max
}

pub(crate) fn is_truthy(value: &Lossless) -> bool {
    match value {
        Lossless::Null => false,
        Lossless::Bool(value) => *value,
        Lossless::Number(value) => *value != 0.0 && !value.is_nan(),
        Lossless::String(text) => !text.is_empty(),
        Lossless::Array(_) | Lossless::Object(_) => true,
    }
}
