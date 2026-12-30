//! Pure proxy row planning and naming rules for the ASB message relay (`bridge/src/relay.ts`).

use std::collections::HashSet;

use asb_core::agy::mailbox::AGY_MAILBOX_TTL_MS;
use asb_core::claude::registry::is_phone_name;
use asb_core::js::Units;
use indexmap::IndexMap;

/// How long a listed sender keeps its reverse row (30 minutes).
pub const REVERSE_MS: f64 = 30.0 * 60_000.0;
/// How long an unlisted sender keeps its reverse row (120 seconds).
pub const UNLISTED_MS: f64 = 120_000.0;
/// Maximum number of proxy rows per local Claude config home.
pub const ROWS_PER_HOME: usize = 256;
/// How long a phone reverse row survives for an exact agy phone drop receipt.
pub const AGY_PHONE_RECEIPT_MS: f64 = AGY_MAILBOX_TTL_MS + 120_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteClaude {
    Auto,
    Bridge,
    Native,
}

impl RemoteClaude {
    pub(crate) fn from_str_exact(text: &str) -> Option<Self> {
        match text {
            "auto" => Some(Self::Auto),
            "bridge" => Some(Self::Bridge),
            "native" => Some(Self::Native),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteAgent {
    Claude,
    Codex,
    Phone,
}

impl RemoteAgent {
    pub(crate) fn from_str_exact(text: &str) -> Option<Self> {
        match text {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "phone" => Some(Self::Phone),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home {
    pub path: String,
    pub remote_claude: RemoteClaude,
    pub has_remote_control: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotePeer {
    pub machine_id: String,
    pub machine_name: Units,
    pub online: bool,
    pub session_id: String,
    pub name: Units,
    pub agent: RemoteAgent,
    pub status: Units,
    pub remote_control: bool,
}

/// The data of the last delivery that needed a reverse row in a home.
#[derive(Clone, Debug, PartialEq)]
pub struct ReverseNeed {
    pub home: String,
    pub machine_id: String,
    pub session_id: String,
    pub at_ms: f64,
    pub peer: RemotePeer,
    pub agy_phone_until: Option<f64>,
}

/// Unique key of a proxy row within the relay.
pub fn row_key(home: &str, machine_id: &str, session_id: &str) -> String {
    format!("{home}\0{machine_id}\0{session_id}")
}

/// Plan 9.6: which remote sessions get a proxy row in each local Claude config home.
pub fn proxy_plan(
    homes: &[Home],
    remote: &[RemotePeer],
    reverse: &[ReverseNeed],
    now_ms: f64,
) -> IndexMap<String, Vec<RemotePeer>> {
    let mut plan = IndexMap::new();
    for home in homes {
        // A listed sender keeps its reverse row 30 minutes; a sender that is not listed yet keeps it 120 s.
        let mut reverse_rows = Vec::new();
        for need in reverse.iter().filter(|need| need.home == home.path) {
            let listed = remote.iter().find(|p| p.machine_id == need.machine_id && p.session_id == need.session_id);
            let limit = if listed.is_some() { REVERSE_MS } else { UNLISTED_MS };
            if need.agy_phone_until.unwrap_or(0.0) <= now_ms && now_ms - need.at_ms >= limit {
                continue;
            }
            // A phone row keeps its phone rules even if a listing names the same session.
            let chosen = if need.peer.agent == RemoteAgent::Phone {
                need.peer.clone()
            } else {
                listed.cloned().unwrap_or_else(|| need.peer.clone())
            };
            reverse_rows.push(chosen);
        }

        let needed: HashSet<String> =
            reverse_rows.iter().map(|p| row_key(&home.path, &p.machine_id, &p.session_id)).collect();

        // Claude Remote Control already lists a remote Claude session in Claude when both sides have it.
        let wanted = |peer: &RemotePeer| {
            peer.agent == RemoteAgent::Codex
                || home.remote_claude == RemoteClaude::Bridge
                || (home.remote_claude == RemoteClaude::Auto && !(peer.remote_control && home.has_remote_control))
        };

        let mut list = Vec::with_capacity(ROWS_PER_HOME.min(reverse_rows.len() + remote.len()));
        for peer in reverse_rows {
            if list.len() == ROWS_PER_HOME {
                break;
            }
            list.push(peer);
        }
        for peer in remote {
            if list.len() == ROWS_PER_HOME {
                break;
            }
            if !needed.contains(&row_key(&home.path, &peer.machine_id, &peer.session_id)) && wanted(peer) {
                list.push(peer.clone());
            }
        }
        plan.insert(home.path.clone(), list);
    }
    plan
}

fn clean_hyphens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_hyphen = false;
    for ch in text.chars() {
        if ch == '-' {
            if !prev_hyphen {
                out.push('-');
                prev_hyphen = true;
            }
        } else {
            out.push(ch);
            prev_hyphen = false;
        }
    }
    out.trim_matches('-').to_owned()
}

/// The machine name keeps a proxy row apart from the local sessions in Claude's ListAgents.
pub fn proxy_name<'a>(machine_name: &str, name: &str, taken: impl IntoIterator<Item = &'a str>) -> String {
    let raw = format!("{machine_name}-{name}").to_lowercase();
    let mapped: String = raw
        .chars()
        .map(|ch| if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-' { ch } else { '-' })
        .collect();
    let mut base = clean_hyphens(&mapped);
    if is_phone_name(&base) {
        base = format!("peer-{base}");
    }
    let used: HashSet<&str> = taken.into_iter().collect();
    for number in 1u64.. {
        let suffix = if number == 1 { String::new() } else { format!("-{number}") };
        let cut = 64usize.saturating_sub(suffix.len()).min(base.len());
        let candidate = format!("{}{suffix}", clean_hyphens(&base[..cut]));
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!()
}

/// A phone sender's reverse row keeps the case and has no machine prefix (contract P2a).
pub fn phone_name<'a>(taken: impl IntoIterator<Item = &'a str>, name: &str) -> String {
    let used: HashSet<&str> = taken.into_iter().collect();
    for number in 1u64.. {
        let candidate = if number == 1 { name.to_owned() } else { format!("{name}-{number}") };
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!()
}
