//! The messages between the sessions of the board: the native session IDs of each row, and the row pairs of the message lights
//! (`src/switchboard.mjs:597-673`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use asb_core::js;
use asb_core::limits::{MAX_SESSION_MESSAGES, SESSION_MESSAGE_WINDOW_MS};
use asb_core::mcode::live::mcode_bridge_id;
use asb_core::opencode::rows::open_code_bridge_id;
use asb_core::references::is_token;
use asb_core::thread::Thread;
use serde::{Serialize, Serializer};

use crate::status::{CLAUDE, REMOTE_CACHE};

/// An incoming message shows from this time before its own time.
const EARLY_MS: f64 = 5_000.0;
const WINDOW_MS: f64 = SESSION_MESSAGE_WINDOW_MS as f64;

pub(crate) fn json_number<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    js::number(*value).serialize(serializer)
}

/// A message between two rows. In `MessageKeys::unresolved`, `from` is a native session key that no local row has.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SessionMessage {
    pub from: String,
    pub to: String,
    #[serde(rename = "atMs", serialize_with = "json_number")]
    pub at_ms: f64,
}

/// The row of each native session key, in the order of the first use of a key. A key of two rows has no row, and never gets one again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyLookup {
    keys: Vec<(String, Option<String>)>,
    places: HashMap<String, usize>,
}

impl KeyLookup {
    /// `sessionKeyLookup`: the pairs of a key and its row, which is `None` for a key that is ambiguous already. An empty key does not count.
    pub fn new<'a>(pairs: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Self {
        let BorrowedLookup { keys, places } = BorrowedLookup::new(pairs);
        Self {
            keys: keys.into_iter().map(|(key, row_id)| (key.to_owned(), row_id.map(str::to_owned))).collect(),
            places: places.into_iter().map(|(key, place)| (key.to_owned(), place)).collect(),
        }
    }

    /// `None`: no row has the key. `Some(None)`: more than one row has it.
    pub fn get(&self, key: &str) -> Option<Option<&str>> {
        self.places.get(key).map(|place| self.keys[*place].1.as_deref())
    }

    /// The row of a key that one row has.
    pub fn row_of(&self, key: &str) -> Option<&str> {
        self.get(key).flatten()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.keys.iter().map(|(key, row_id)| (&**key, row_id.as_deref()))
    }
}

/// `KeyLookup` during one build.
struct BorrowedLookup<'a> {
    keys: Vec<(&'a str, Option<&'a str>)>,
    places: HashMap<&'a str, usize>,
}

impl<'a> BorrowedLookup<'a> {
    fn new(pairs: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Self {
        let mut lookup = Self { keys: Vec::new(), places: HashMap::new() };
        for (key, row_id) in pairs.into_iter().filter(|(key, _)| !key.is_empty()) {
            let place = *lookup.places.entry(key).or_insert(lookup.keys.len());
            if let Some((_, kept)) = lookup.keys.get_mut(place) {
                *kept = kept.filter(|kept| Some(*kept) == row_id);
            } else {
                lookup.keys.push((key, row_id));
            }
        }
        lookup
    }

    fn get(&self, key: &str) -> Option<Option<&'a str>> {
        self.places.get(key).map(|place| self.keys[*place].1)
    }
}

/// The native keys of each row, in the order of their first key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowKeys {
    rows: Vec<(String, Vec<String>)>,
    places: HashMap<String, usize>,
}

impl RowKeys {
    pub fn add(&mut self, row_id: &str, key: &str) {
        let place = match self.places.get(row_id) {
            Some(place) => *place,
            None => {
                self.places.insert(row_id.to_owned(), self.rows.len());
                self.rows.push((row_id.to_owned(), Vec::new()));
                self.rows.len() - 1
            }
        };
        self.rows[place].1.push(key.to_owned());
    }

    pub fn get(&self, row_id: &str) -> Option<&[String]> {
        self.places.get(row_id).map(|place| &*self.rows[*place].1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.rows.iter().map(|(row_id, keys)| (&**row_id, &**keys))
    }
}

/// The keys of the local rows and the incoming messages whose sender is no local key, for the machine group (`sessionMessageKeys`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MessageKeys {
    pub keys_by_row: RowKeys,
    /// The keys of more than one row.
    pub ambiguous: Vec<String>,
    pub unresolved: Vec<SessionMessage>,
}

impl MessageKeys {
    /// The rows of the local keys (`rowKeyLookup` of `src/machine-peers.mjs` before the merge of the group).
    pub fn lookup(&self) -> KeyLookup {
        let ambiguous = self.ambiguous.iter().map(|key| (&**key, None));
        let of_rows =
            self.keys_by_row.iter().flat_map(|(row_id, keys)| keys.iter().map(move |key| (&**key, Some(row_id))));
        KeyLookup::new(ambiguous.chain(of_rows))
    }
}

/// Each message once: a second one with the same sender, receiver, and time changes nothing.
#[derive(Default)]
struct MessageSet {
    messages: Vec<SessionMessage>,
    seen: HashSet<(String, String, u64)>,
}

impl MessageSet {
    fn add(&mut self, from: &str, to: &str, at_ms: f64) {
        // `+ 0.0`: -0 and 0 have the same text.
        if self.seen.insert((from.to_owned(), to.to_owned(), (at_ms + 0.0).to_bits())) {
            self.messages.push(SessionMessage { from: from.to_owned(), to: to.to_owned(), at_ms });
        }
    }
}

/// The keys of a thread, with the row that the thread counts for.
fn add_keys<'a>(thread: &'a Thread, row_id: &'a str, pairs: &mut Vec<(Cow<'a, str>, &'a str)>) {
    let external_id = if thread.external_id.is_empty() { &thread.id } else { &thread.external_id };
    // Both forms of a Bridge alias count.
    let add_bridge = |alias: &str, pairs: &mut Vec<(Cow<'a, str>, &'a str)>| {
        let token = alias.strip_prefix("session_").or_else(|| alias.strip_prefix("cse_"));
        if let Some(token) = token.filter(|token| is_token(token)) {
            pairs.extend(["session", "cse"].map(|prefix| (format!("bridge:{prefix}_{token}").into(), row_id)));
        }
    };
    pairs.push((external_id.into(), row_id));
    match &*thread.provider {
        "opencode" => pairs.push((open_code_bridge_id(external_id).into(), row_id)),
        "mcode" => pairs.push((mcode_bridge_id(external_id).into(), row_id)),
        CLAUDE if thread.source == REMOTE_CACHE => add_bridge(external_id, pairs),
        CLAUDE => {
            pairs.push(((&thread.cli_session_id).into(), row_id));
            pairs.extend(thread.prior_cli_session_ids.iter().map(|id| (id.into(), row_id)));
            thread.bridge_session_ids.iter().for_each(|alias| add_bridge(alias, pairs));
        }
        _ => {}
    }
}

/// Maps the native session IDs of the sources to row IDs, and gives only row ID pairs and times (`resolveSessionMessages`).
pub fn resolve_session_messages<'a>(
    threads: &'a [Thread],
    row_ids: impl IntoIterator<Item = &'a str>,
    now_ms: f64,
) -> (Vec<SessionMessage>, MessageKeys) {
    let row_ids: HashSet<&str> = row_ids.into_iter().collect();
    // A subagent counts for its host row.
    let row_of = |thread: &Thread| {
        let ids = [&thread.id, &thread.host_thread_id];
        ids.into_iter().find_map(|id| row_ids.get(&**id).copied()).filter(|id| !id.is_empty())
    };
    let mut pairs = Vec::new();
    for thread in threads {
        if let Some(row_id) = row_of(thread) {
            add_keys(thread, row_id, &mut pairs);
        }
    }
    let lookup = BorrowedLookup::new(pairs.iter().map(|(key, row_id)| (&**key, Some(*row_id))));
    let (mut messages, mut unresolved) = (MessageSet::default(), MessageSet::default());
    for thread in threads.iter().filter(|thread| !thread.incoming_messages.is_empty()) {
        let Some(to) = row_of(thread) else { continue };
        for message in &thread.incoming_messages {
            if !(message.at_ms >= now_ms - WINDOW_MS && message.at_ms <= now_ms + EARLY_MS) {
                continue;
            }
            match lookup.get(&message.from) {
                // A sender that is not a local key can be a session on another machine.
                None if !message.from.is_empty() => unresolved.add(&message.from, to, message.at_ms),
                Some(Some(from)) if from != to => messages.add(from, to, message.at_ms),
                _ => {}
            }
        }
    }
    let mut keys = MessageKeys { unresolved: unresolved.messages, ..MessageKeys::default() };
    for (key, row_id) in lookup.keys {
        match row_id {
            Some(row_id) => keys.keys_by_row.add(row_id, key),
            None => keys.ambiguous.push(key.to_owned()),
        }
    }
    (sort_session_messages(messages.messages), keys)
}

/// Sorted by time, then sender and receiver row IDs; the newest 50.
pub fn sort_session_messages(mut messages: Vec<SessionMessage>) -> Vec<SessionMessage> {
    messages.sort_by(|a, b| {
        // `+ 0.0`: -0 and 0 are equal.
        (a.at_ms + 0.0)
            .total_cmp(&(b.at_ms + 0.0))
            .then_with(|| js::utf16_compare(&a.from, &b.from))
            .then_with(|| js::utf16_compare(&a.to, &b.to))
    });
    messages.drain(..messages.len().saturating_sub(MAX_SESSION_MESSAGES));
    messages
}

/// The times at which a message comes to the board and leaves it, for the next status check.
pub(super) fn deadlines_of(thread: &Thread) -> impl Iterator<Item = f64> {
    thread.incoming_messages.iter().flat_map(|message| [message.at_ms - EARLY_MS, message.at_ms + WINDOW_MS + 1.0])
}
