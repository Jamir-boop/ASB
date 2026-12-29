//! The open approvals in the log of the Claude app, `<app folder>/logs/main.log` (port of `src/claude-registry.mjs`). The log is no published
//! API, so callers treat it as best effort.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::sync::{LazyLock, Mutex};

use indexmap::IndexMap;
use regex::{Captures, Regex};

use super::{lock, pattern};
use crate::data_cache::{StatSignature, file_signature};
use crate::js;
use crate::path;
use crate::reader::FileScan;
use crate::runtime_text::{read_range, uninterrupted};

const APPROVAL_WINDOW_BYTES: u64 = 1024 * 1024;
/// On Windows the ino of a file ID above 2^53 is rounded, so a new log can have the identity of the old one; the bytes before the offset must
/// match too, as in `transcript`.
const APPROVAL_GUARD_BYTES: usize = 64;
const MAX_OPEN_REQUESTS: usize = 256;

const UUID: &str = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
const TOOL: &str = "[A-Za-z0-9_:.-]{1,128}";

fn log_line(text: &str) -> Regex {
    let digits = "([0-9]{4})-([0-9]{2})-([0-9]{2}) ([0-9]{2}):([0-9]{2}):([0-9]{2})";
    pattern(&format!(r"^{digits} \[info\] {text}"))
}

static EMITTED: LazyLock<Regex> = LazyLock::new(|| {
    log_line(&format!("Emitted tool permission request ({UUID}) for ({TOOL}) in session (local_{UUID})$"))
});
static RECEIVED: LazyLock<Regex> = LazyLock::new(|| log_line(&format!("Received permission response for ({UUID}):")));
static RESPONDED: LazyLock<Regex> =
    LazyLock::new(|| log_line(&format!(r"LocalSessions\.respondToToolPermission: requestId=({UUID}),")));
static ABORTED: LazyLock<Regex> =
    LazyLock::new(|| log_line(&format!("Permission request ({UUID}) for {TOOL} aborted$")));
/// Only a finished quit writes willQuit; a vetoed quit and a second app launch keep the approvals open.
static QUIT: LazyLock<Regex> = LazyLock::new(|| log_line("willQuit: handler fired"));

/// The newest open request of a session.
#[derive(Clone, Debug, PartialEq)]
pub struct AppApproval {
    pub tool: String,
    pub at_ms: f64,
}

/// The open requests by session ID.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppApprovals {
    pub by_session: IndexMap<String, AppApproval>,
    /// Many responses with no request mean that the app changed its request line.
    pub format_changed: bool,
}

struct OpenRequest {
    session_id: String,
    approval: AppApproval,
}

/// Where the last read of a log stopped, and what is open there.
#[derive(Default)]
struct ApprovalLog {
    dev: f64,
    ino: f64,
    offset: u64,
    /// The first line can be the end of a line that began before the window.
    skip_first: bool,
    guard: Vec<u8>,
    open: IndexMap<String, OpenRequest>,
    emitted: usize,
    received: usize,
}

/// The reader of the app logs with its read positions. One engine has one.
#[derive(Default)]
pub struct ApprovalLogs {
    logs: Mutex<HashMap<String, ApprovalLog>>,
}

impl ApprovalLogs {
    /// A missing log and a read error give no approvals, and the next read starts again.
    // shortcut: Requests older than the read window or open across a log rotation are not seen; upgrade when the app writes open approvals to a state file.
    pub fn read(&self, app_dir: &str, windows: bool, scan: &FileScan) -> AppApprovals {
        let file_path = path::join(&[app_dir, "logs", "main.log"]);
        let mut logs = lock(&self.logs);
        let opened = open_log(&file_path, windows).and_then(|file| Ok((uninterrupted(|| file.metadata())?, file)));
        if opened.as_ref().is_ok_and(|(info, _)| !info.is_file()) {
            return AppApprovals::default();
        }
        let previous = logs.remove(&file_path);
        let read = opened.and_then(|(_, mut file)| {
            // One stat for the noted size and the read: a line that the app writes after it must look new to the next scan.
            let signature = file_signature(&file)?;
            scan.note_status_file(&file_path, signature);
            read_log(&mut file, signature, previous)
        });
        let Ok(log) = read else { return AppApprovals::default() };
        let approvals = log.approvals();
        logs.insert(file_path, log);
        approvals
    }
}

/// With no wait for a pipe. A link is followed, and there is no owner check.
fn open_log(file_path: &str, windows: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    if !windows {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed());
    }
    #[cfg(not(unix))]
    let _ = windows;
    options.open(file_path)
}

fn read_log(file: &mut File, signature: StatSignature, previous: Option<ApprovalLog>) -> io::Result<ApprovalLog> {
    let size = signature.size as u64;
    let mut log = match previous.filter(|log| log.goes_on(signature, size)) {
        Some(log) if log.has_guard(file)? => log,
        _ => ApprovalLog::start(signature, size),
    };
    let bytes = read_range(file, log.offset, size - log.offset)?;
    log.apply(&bytes);
    Ok(log)
}

impl ApprovalLog {
    fn start(signature: StatSignature, size: u64) -> Self {
        let offset = size.saturating_sub(APPROVAL_WINDOW_BYTES);
        Self { dev: signature.dev, ino: signature.ino, offset, skip_first: offset > 0, ..Self::default() }
    }

    fn goes_on(&self, signature: StatSignature, size: u64) -> bool {
        self.dev == signature.dev
            && self.ino == signature.ino
            && size >= self.offset
            && size - self.offset <= 4 * APPROVAL_WINDOW_BYTES
    }

    fn has_guard(&self, file: &mut File) -> io::Result<bool> {
        let length = self.guard.len() as u64;
        Ok(length == 0 || read_range(file, self.offset - length, length)? == self.guard)
    }

    fn apply(&mut self, bytes: &[u8]) {
        let complete_end = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
        let complete = &bytes[..complete_end];
        self.offset += complete_end as u64;
        self.guard.extend_from_slice(&complete[complete.len().saturating_sub(APPROVAL_GUARD_BYTES)..]);
        self.guard.drain(..self.guard.len().saturating_sub(APPROVAL_GUARD_BYTES));
        for line in String::from_utf8_lossy(complete).split_terminator('\n') {
            if !std::mem::take(&mut self.skip_first) {
                self.apply_line(line.strip_suffix('\r').unwrap_or(line));
            }
        }
    }

    fn apply_line(&mut self, line: &str) {
        if let Some(emitted) = EMITTED.captures(line) {
            let approval = AppApproval { tool: emitted[8].to_owned(), at_ms: line_time(&emitted) };
            self.open.shift_remove(&emitted[7]);
            self.open.insert(emitted[7].to_owned(), OpenRequest { session_id: emitted[9].to_owned(), approval });
            if self.open.len() > MAX_OPEN_REQUESTS {
                self.open.shift_remove_index(0);
            }
            self.emitted += 1;
            return;
        }
        let received = RECEIVED.captures(line);
        self.received += usize::from(received.is_some());
        if let Some(closed) = received.or_else(|| RESPONDED.captures(line)).or_else(|| ABORTED.captures(line)) {
            self.open.shift_remove(&closed[7]);
        } else if QUIT.is_match(line) {
            self.open.clear();
        }
    }

    fn approvals(&self) -> AppApprovals {
        let mut by_session: IndexMap<String, AppApproval> = IndexMap::new();
        for OpenRequest { session_id, approval } in self.open.values() {
            if by_session.get(session_id).is_none_or(|newest| approval.at_ms >= newest.at_ms) {
                by_session.insert(session_id.clone(), approval.clone());
            }
        }
        AppApprovals { by_session, format_changed: self.received >= 3 && self.emitted == 0 }
    }
}

/// `new Date(year, month - 1, day, hour, minute, second)`, which reads the years 0 to 99 as 1900 to 1999.
fn line_time(line: &Captures) -> f64 {
    let part = |index: usize| line[index].parse::<i64>().unwrap_or(0);
    let year = if part(1) < 100 { part(1) + 1900 } else { part(1) };
    js::local_ms(year, part(2) - 1, part(3), part(4), part(5), part(6), 0) as f64
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    #[test]
    fn a_line_after_the_stat_stays_for_the_next_read() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("main.log");
        let mut writer = File::create(&path).unwrap();
        writer.write_all(b"first\n").unwrap();
        let mut file = File::open(&path).unwrap();
        let signature = file_signature(&file).unwrap();
        writer.write_all(b"second\n").unwrap();
        let log = read_log(&mut file, signature, None).unwrap();
        assert_eq!((log.offset, &*log.guard), (6, &b"first\n"[..]));
        let signature = file_signature(&file).unwrap();
        let log = read_log(&mut file, signature, Some(log)).unwrap();
        assert_eq!((log.offset, &*log.guard), (13, &b"first\nsecond\n"[..]));
    }
}
