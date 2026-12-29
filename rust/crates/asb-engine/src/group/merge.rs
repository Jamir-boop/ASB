//! The rows of the other machines on the board of this one (`mergePeerRows` of `src/machine-peers.mjs`).

use std::collections::{HashMap, HashSet};

use asb_core::limits::SESSION_MESSAGE_WINDOW_MS;
use asb_core::references::{row_reference, short_reference};
use asb_core::row::{Row, RowHidden, key, sort_by_row_time};
use serde_json::Value;

use super::export::{MemberRow, MemberSessions};
use crate::board::{Board, KeyLookup, RowKeys, SessionMessage, sort_session_messages, switchboard_refresh_interval};

/// The rows of a member that went offline stay for this time.
pub const OFFLINE_KEEP_MS: f64 = 600_000.0;
/// An incoming message shows from this time before its own time.
const EARLY_MS: f64 = 5_000.0;

/// What the merge needs of a member.
#[derive(Clone, Copy)]
pub struct PeerRows<'a> {
    pub machine_id: &'a str,
    pub name: &'a str,
    pub is_online: bool,
    /// The time of the last good poll, or 0.
    pub last_ok_at_ms: f64,
    pub sessions: &'a MemberSessions,
}

impl PeerRows<'_> {
    fn row_id(&self, id: &str) -> String {
        format!("m:{}:{id}", self.machine_id)
    }

    /// The row of the board for a row of the member.
    fn board_row(&self, own: &MemberRow) -> Row {
        let mut row = Row { fields: own.fields.clone(), hidden: RowHidden::default() };
        let id = row.text(key::ID).to_owned();
        // The question and permission times are not row fields: the tracker reads the hidden ones, as for a local row.
        row.hidden.question_at_ms = row.ms(key::QUESTION_AT_MS);
        row.hidden.action_at_ms = row.ms(key::ACTION_AT_MS);
        let scope_tag = row.text(key::REFERENCE_SCOPE).to_owned();
        let is_ambiguous = scope_tag.is_empty() && row.text(key::REFERENCE_UNAVAILABLE) == "ambiguous-source";
        for name in [key::REFERENCE_SCOPE, key::REFERENCE_UNAVAILABLE, key::QUESTION_AT_MS, key::ACTION_AT_MS] {
            row.remove(name);
        }
        // The machine comes only from the pinned member; a member with no scope tag is an older ASB. A member-sent code only blocks: with no tag,
        // `ambiguous-source` (a shared CLI row) replaces `old-peer`.
        let reference = if is_ambiguous {
            Err("ambiguous-source")
        } else {
            row_reference(&row, self.machine_id, row.text(key::SOURCE_ID), &scope_tag, "old-peer")
        };
        let session_reference = short_reference(&row);
        match reference {
            Ok(reference) => {
                row.set(key::REFERENCE, reference.to_string());
                row.set(key::COMPACT_REFERENCE, reference.compact());
            }
            Err(reason) => row.set(key::REFERENCE_UNAVAILABLE, reason),
        }
        if let Some(reference) = session_reference {
            row.set(key::SESSION_REFERENCE, reference);
        }
        row.set(key::ID, self.row_id(&id));
        row.set(key::MACHINE_ID, self.machine_id);
        row.set(key::MACHINE_NAME, self.name);
        row.set(key::REMOTE, true);
        row.set(key::GLOBAL_ID, format!("{}:{id}", self.machine_id));
        row.set(key::REMOTE_CACHE, false);
        row.set(key::CAN_OPEN, false);
        row.set(key::APP_DEEP_LINK, "");
        self.set_rights(own, &mut row);
        if !self.is_online {
            row.set(key::STATE, "unknown");
            row.set(key::REASON, format!("{} is not reachable.", self.name));
            row.set(key::WORKING_SINCE_MS, 0);
            row.hidden.offline_member = true;
        }
        row
    }

    /// The chat and the messages that the member lets this machine have.
    fn set_rights(&self, own: &MemberRow, row: &mut Row) {
        let flags = self.sessions.phone_messages.filter(|_| self.is_online);
        let takes_phone_messages = flags.is_some_and(|flags| flags.takes_messages);
        let has_phone_chat = flags.is_some_and(|flags| flags.has_chat);
        let has_board_chat = self.is_online && self.sessions.board_chat;
        // Contract H1: a Desktop app row, or a Claude Code CLI row whose member set `chat`. Contracts H2 and H3: a row of another app whose member set
        // `chat`.
        let has_reader = match row.text(key::PROVIDER) {
            "claude-desktop-code" => match row.text(key::SURFACE) {
                "app" => true,
                "cli" => own.has_chat,
                _ => false,
            },
            "opencode" | "codex" | "antigravity" | "pi" | "mcode" => own.has_chat,
            _ => false,
        };
        if let Some(can_message) = own.can_message.filter(|_| has_board_chat || takes_phone_messages) {
            row.set(key::CAN_MESSAGE, can_message);
            if let Some(reason) = &own.message_reason {
                row.set(key::MESSAGE_REASON, reason.clone());
            }
        }
        if has_reader && if has_board_chat { own.has_chat } else { has_phone_chat } {
            row.set(key::CHAT, true);
        }
        row.hidden.member_files = takes_phone_messages && own.can_message == Some(true) && self.sessions.phone_files;
        row.hidden.member_board_chat = has_board_chat;
        row.hidden.member_phone_chat = has_phone_chat && has_reader;
        row.hidden.member_phone_message = takes_phone_messages;
        if self.is_online {
            row.hidden.member_requests =
                [&own.phone_request, &own.phone_question].into_iter().flatten().cloned().collect();
        }
    }
}

/// Adds the rows of each member to the board of this machine, in place (plan 13.4.3).
pub fn merge_peer_rows(board: &mut Board, peers: &[PeerRows], own_id: &str, now_ms: f64) {
    let is_shown = |peer: &&PeerRows| {
        let is_known = peer.last_ok_at_ms != 0.0 && peer.machine_id != own_id;
        // `!(age >= limit)`: a clock that went back keeps the rows.
        let is_gone = !peer.is_online && now_ms - peer.last_ok_at_ms >= OFFLINE_KEEP_MS;
        is_known && !is_gone
    };
    let peers: Vec<&PeerRows> = peers.iter().filter(is_shown).collect();
    let mut rows: Vec<Row> = Vec::new();
    let mut member_keys = RowKeys::default();
    let mut member_messages: Vec<SessionMessage> = Vec::new();
    for peer in &peers {
        rows.extend(peer.sessions.rows.iter().map(|row| peer.board_row(row)));
        for (id, keys) in &peer.sessions.keys {
            keys.iter().for_each(|key| member_keys.add(&peer.row_id(id), key));
        }
        let messages = peer.sessions.incoming.iter();
        member_messages
            .extend(messages.map(|message| SessionMessage { to: peer.row_id(&message.to), ..message.clone() }));
    }
    let local = &board.hidden.message_keys;
    let replaced = replaced_rows(&board.threads, &local.keys_by_row, &member_keys);
    board.threads.retain(|row| !replaced.contains_key(row.text(key::ID)));
    board.threads.append(&mut rows);
    sort_by_row_time(&mut board.threads);
    let place_of = |row_id: &str| replaced.get(row_id).map_or_else(|| row_id.to_owned(), Clone::clone);
    let lookup = {
        let own_keys: Vec<(&str, String)> = local
            .keys_by_row
            .iter()
            .flat_map(|(row_id, keys)| keys.iter().map(move |key| (&**key, row_id)))
            .map(|(key, row_id)| (key, place_of(row_id)))
            .collect();
        let ambiguous = local.ambiguous.iter().map(|key| (&**key, None));
        let own_keys = own_keys.iter().map(|(key, row_id)| (*key, Some(&**row_id)));
        let of_members =
            member_keys.iter().flat_map(|(row_id, keys)| keys.iter().map(move |key| (&**key, Some(row_id))));
        KeyLookup::new(ambiguous.chain(own_keys).chain(of_members))
    };
    let row_ids: HashSet<&str> = board.threads.iter().map(|row| row.text(key::ID)).collect();
    let since_ms = now_ms - SESSION_MESSAGE_WINDOW_MS as f64;
    let mut seen = HashSet::new();
    let mut messages = Vec::new();
    let mut keep = |from: &str, to: String, at_ms: f64| {
        let is_shown = !from.is_empty()
            && from != to
            && row_ids.contains(from)
            && row_ids.contains(&*to)
            && at_ms >= since_ms
            && at_ms <= now_ms + EARLY_MS;
        // `+ 0.0`: -0 and 0 have the same text.
        if is_shown && seen.insert((from.to_owned(), to.clone(), (at_ms + 0.0).to_bits())) {
            messages.push(SessionMessage { from: from.to_owned(), to, at_ms });
        }
    };
    for message in &board.messages {
        keep(&place_of(&message.from), place_of(&message.to), message.at_ms);
    }
    for message in local.unresolved.iter().chain(&member_messages) {
        keep(lookup.row_of(&message.from).unwrap_or_default(), place_of(&message.to), message.at_ms);
    }
    board.messages = sort_session_messages(messages);
    board.refresh_interval_ms = switchboard_refresh_interval(&board.threads);
    board.hidden.member_message_keys = Some(member_keys);
    board.hidden.merged_key_lookup = Some(lookup);
}

/// A remote-cache row is the claude.ai view of a session that a member runs: the member's row replaces it. By the ID of the old row.
fn replaced_rows(rows: &[Row], local_keys: &RowKeys, member_keys: &RowKeys) -> HashMap<String, String> {
    let bridge_rows: HashMap<&str, &str> = member_keys
        .iter()
        .flat_map(|(row_id, keys)| keys.iter().map(move |key| (&**key, row_id)))
        .filter(|(key, _)| key.starts_with("bridge:"))
        .collect();
    let remote_cache = rows.iter().filter(|row| row.fields.get(key::REMOTE_CACHE) == Some(&Value::Bool(true)));
    let replaced = remote_cache.filter_map(|row| {
        let id = row.text(key::ID);
        let new = local_keys.get(id)?.iter().find_map(|key| bridge_rows.get(&**key))?;
        Some((id.to_owned(), (*new).to_owned()))
    });
    replaced.collect()
}
