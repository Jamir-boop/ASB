//! The state of the board window that needs no widget: which request runs, which one waits, and what the engine has.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::logic::cards::actions::ShownList;
use crate::logic::light::MessageKey;
use crate::logic::row::Row;
pub use crate::ui::callback::Source;

/// One read of the session list runs at a time.
#[derive(Debug, Default)]
pub struct RefreshQueue {
    pub is_loading: Cell<bool>,
    pub is_queued: Cell<bool>,
    pub is_force_queued: Cell<bool>,
}

impl RefreshQueue {
    /// `true` when the caller must read now. While a read runs, a forced or queued one waits.
    pub fn begin(&self, is_forced: bool, is_queued: bool) -> bool {
        if self.is_loading.replace(true) {
            self.is_queued.set(self.is_queued.get() || is_forced || is_queued);
            self.is_force_queued.set(self.is_force_queued.get() || is_forced);
            return false;
        }
        true
    }

    /// The read that waited: `Some(true)` is a forced one.
    pub fn take(&self) -> Option<bool> {
        self.is_queued.replace(false).then(|| self.is_force_queued.replace(false))
    }
}

/// The route of a read of the session list.
pub fn dashboard_route(is_forced: bool, is_stale: bool, has_text: bool) -> String {
    let params = [(is_forced, "force=1"), (is_stale, "stale=1"), (has_text, "text=1")];
    let params: Vec<_> = params.into_iter().filter_map(|(is_set, param)| is_set.then_some(param)).collect();
    if params.is_empty() { "/api/dashboard".into() } else { format!("/api/dashboard?{}", params.join("&")) }
}

/// The session list and its reads
#[derive(Debug, Default)]
pub struct Refresh {
    pub queue: RefreshQueue,
    pub dashboard: RefCell<Option<Rc<Row>>>,
    pub etag: RefCell<Option<String>>,
    /// `None`: the cards render at the next list.
    pub shown: RefCell<Option<ShownList>>,
    pub sources_revision: RefCell<Option<String>>,
    /// The ms between two ticks
    pub interval_ms: Cell<u32>,
    pub timer: Source,
    pub heap_trim: Source,
}

/// The stream of events and its number of connections. A new stream has another number.
pub type StreamMark = (u64, u64);

/// The time after which the engine forgets a UI client that no stream holds
const REPORT_INTERVAL: Duration = Duration::from_secs(25);

/// The report of the open windows to the engine
#[derive(Debug, Default)]
pub struct Report {
    pub last: RefCell<Option<Value>>,
    pub sent_at: Cell<Option<Instant>>,
    pub is_sending: Cell<bool>,
    pub has_failed: Cell<bool>,
    pub stream: Cell<Option<StreamMark>>,
}

impl Report {
    /// `true` when the caller must send this report now. While the event stream holds the client, the engine keeps it: one report for each change
    /// and each new connection; else every 25 s. `stream` is `None` without a connection.
    pub fn begin(&self, payload: &Value, stream: Option<StreamMark>, holds_ui: bool, now: Instant) -> bool {
        let is_new_connection = stream.is_some() && stream != self.stream.get();
        let is_old = self.sent_at.get().is_none_or(|at| now.saturating_duration_since(at) >= REPORT_INTERVAL);
        let is_due = is_new_connection || !(stream.is_some() && holds_ui) && is_old;
        if self.is_sending.get() || self.last.borrow().as_ref() == Some(payload) && !is_due {
            return false;
        }
        self.last.replace(Some(payload.clone()));
        self.sent_at.set(Some(now));
        self.is_sending.set(true);
        self.stream.set(stream);
        true
    }

    pub fn end(&self, has_failed: bool) {
        self.is_sending.set(false);
        self.has_failed.set(has_failed);
        if has_failed {
            // The tick sends it again, also while the stream holds the client.
            self.stream.set(None);
        }
    }
}

/// The colors that the engine has for the phone: one request at a time, and the newest colors win.
#[derive(Debug, Default)]
pub struct PaletteShare {
    pub sent: RefCell<Option<Value>>,
    pub wanted: RefCell<Option<Value>>,
    pub is_sending: Cell<bool>,
}

impl PaletteShare {
    /// The colors to send now. `None` while a request runs, and when the engine has them.
    pub fn begin(&self, wanted: Value) -> Option<Value> {
        let must_send = !self.is_sending.get() && self.sent.borrow().as_ref() != Some(&wanted);
        self.is_sending.set(self.is_sending.get() || must_send);
        let sent = must_send.then(|| wanted.clone());
        self.wanted.replace(Some(wanted));
        sent
    }

    /// `true` when newer colors wait. After an error, only the next apply of the colors tries again.
    pub fn end(&self, sent: Value, has_failed: bool) -> bool {
        self.is_sending.set(false);
        if has_failed {
            return false;
        }
        let is_newest = self.wanted.borrow().as_ref() == Some(&sent);
        self.sent.replace(Some(sent));
        !is_newest
    }
}

/// The line below the toolbar
#[derive(Debug, Default)]
pub struct Notice {
    pub timer: Source,
    pub generation: Cell<u64>,
    /// The last text of the providers
    pub provider: RefCell<String>,
}

/// The messages between the sessions
#[derive(Debug, Default)]
pub struct Messages {
    /// `None` until the first fresh list, which is the baseline: its messages do not play.
    pub seen: RefCell<Option<HashSet<MessageKey>>>,
    /// The messages that wait for the end of the card motion
    pub pending: RefCell<Vec<MessageKey>>,
}
