//! The chat of a row, for the board, the phones, and the other machines. Nothing keeps a chat text.

use std::io;
use std::sync::Arc;

use asb_core::chat::agy::{AgyTranscript, read_agy_chat, read_agy_chat_reply};
use asb_core::chat::claude::{claude_chat_file, read_claude_chat};
use asb_core::chat::codex::{read_codex_chat, read_codex_chat_reply};
use asb_core::chat::mcode::read_mcode_chat;
use asb_core::chat::opencode::read_open_code_chat;
use asb_core::chat::page::{ChatOptions, ChatPage, ChatReply, valid_chat_cursor, valid_chat_reply};
use asb_core::chat::pi::read_pi_chat;
use asb_core::chat::{ChatError, INVALID_CHAT_CURSOR};
use asb_core::claude::desktop::{ClaudeReader, default_claude_projects_dir};
use asb_core::codex::database::discover_codex_state_database;
use asb_core::js::{Lossless, Units, utf16_slice};
use asb_core::machine_group::text_of;
use asb_core::path;
use asb_core::platform::Platform;
use asb_core::references::is_uuid;
use asb_core::row::{Row, key};
use asb_core::sqlite::query_sqlite_json;
use asb_core::uri::decode_component;
use url::form_urlencoded::Serializer;

use crate::HttpError;
use crate::gateway::PeerReply;
use crate::group::MemberChat;
use crate::http::RequestUrl;

use super::list::is_on;
use super::message::SWITCH_OFF;
use super::panel::hash_of;
use super::routes::{Answer, Exchange};
use super::{Inner, blocking, refusal};

fn no_chat() -> PeerReply {
    refusal(404, "No chat for this session.")
}

fn invalid_cursor() -> PeerReply {
    refusal(400, INVALID_CHAT_CURSOR)
}

/// The checked query of a chat.
#[derive(Clone, Default)]
struct ChatQuery {
    /// 1 to 30
    limit: Option<u32>,
    tools: bool,
    before: Option<String>,
}

impl ChatQuery {
    fn read(url: &RequestUrl) -> Result<Self, PeerReply> {
        let values = |name| url.get_all(name).collect::<Vec<_>>();
        let (limits, tools, cursors) = (values("limit"), values("tools"), values("before"));
        if cursors.len() > 1 || cursors.iter().any(|cursor| !valid_chat_cursor(cursor)) {
            return Err(invalid_cursor());
        }
        let is_known = |(name, _): &(String, String)| matches!(name.as_str(), "limit" | "tools" | "before");
        // `/^[1-9][0-9]?$/`
        let is_count =
            |text: &&str| text.len() <= 2 && !text.starts_with('0') && text.bytes().all(|byte| byte.is_ascii_digit());
        let limit = limits.first().filter(|text| is_count(text)).and_then(|text| text.parse().ok());
        let limit = limit.filter(|limit| *limit <= 30);
        let is_good = url.query.iter().all(is_known)
            && limits.len() == usize::from(limit.is_some())
            && matches!(tools.as_slice(), [] | ["1"]);
        if !is_good {
            return Err(refusal(400, "Invalid query."));
        }
        Ok(Self { limit, tools: !tools.is_empty(), before: cursors.first().map(|cursor| (*cursor).to_owned()) })
    }

    fn options(&self) -> ChatOptions<'_> {
        // 0 is the default count.
        let limit = self.limit.map_or(0, |limit| limit as usize);
        ChatOptions { limit, tools: self.tools, before: self.before.as_deref() }
    }

    /// The cursor is bad, or the file of an older page is gone.
    fn is_cursor_error(&self, error: &ChatError) -> bool {
        match error {
            ChatError::InvalidCursor => true,
            ChatError::Missing(_) => self.before.is_some(),
            ChatError::Other { .. } => false,
        }
    }
}

fn not_modified(etag: String) -> Answer {
    Answer { status: 304, headers: vec![("etag", etag)], body: Vec::new() }
}

/// A good newest page gets a tag: the one of its reader, else the hash of its body. An older page has none.
fn tagged(exchange: &Exchange, query: &ChatQuery, etag: Option<String>, mut answer: Answer) -> Answer {
    if answer.status != 200 || query.before.is_some() {
        return answer;
    }
    let etag = etag.unwrap_or_else(|| format!("\"{}\"", hash_of(&String::from_utf8_lossy(&answer.body))));
    if exchange.request.header("if-none-match").as_deref() == Some(&etag) {
        return not_modified(etag);
    }
    answer.headers.insert(0, ("etag", etag));
    answer
}

/// A chat of this machine for one read on a blocking thread.
struct LocalChat {
    row: Row,
    home: String,
    /// Of the source of a Claude row.
    projects_dir: String,
    claude_reader: Arc<ClaudeReader>,
}

/// The rollout of a Codex row in the database of the source that gave the row. Empty when it cannot be found.
fn codex_rollout_path(row: &Row) -> Option<String> {
    let data_dir = row.hidden.source_dir.as_deref().filter(|dir| !dir.is_empty())?;
    // Only a thread UUID is a row of the database, so it holds no SQL text.
    let id = Some(row.text(key::EXTERNAL_ID)).filter(|id| is_uuid(id))?;
    let query = format!("select rollout_path from threads where id = '{id}' limit 1;");
    let rows = query_sqlite_json(discover_codex_state_database(data_dir), &query).ok()?;
    let path = rows.first()?.0.get("rollout_path")?.as_str()?;
    Some(path.to_owned()).filter(|path| !path.is_empty())
}

impl LocalChat {
    /// `None`: the row has no chat file. Only agy and Codex have a tag of their file, and only for a reader with `if_none_match`.
    fn read(&self, query: &ChatQuery, if_none_match: Option<&str>) -> Result<Option<ChatReply>, ChatError> {
        let (row, options) = (&self.row, &query.options());
        let file = |file: &Option<String>| file.clone().filter(|file| !file.is_empty());
        let (id, hidden) = (row.text(key::EXTERNAL_ID), &row.hidden);
        let plain = |page: Result<ChatPage, ChatError>| page.map(|page| ChatReply::Page { etag: None, page });
        let reply = match row.text(key::PROVIDER) {
            "antigravity" => file(&hidden.agy_transcript_path).map(|path| {
                let transcript = AgyTranscript {
                    path: &path,
                    conversation_id: Some(id),
                    home: &self.home,
                    platform: Platform::CURRENT,
                };
                match if_none_match {
                    Some(tag) => read_agy_chat_reply(&transcript, row.text(key::ID), options, tag),
                    None => plain(read_agy_chat(&transcript, options)),
                }
            }),
            "codex" => codex_rollout_path(row).map(|path| match if_none_match {
                Some(tag) => read_codex_chat_reply(&path, options, tag),
                None => plain(read_codex_chat(&path, options)),
            }),
            "pi" => file(&hidden.pi_session_file).map(|file| plain(read_pi_chat(&file, options))),
            "mcode" => file(&hidden.mcode_history_file).map(|file| plain(read_mcode_chat(&file, options))),
            "opencode" => file(&hidden.source_dir)
                .map(|dir| plain(read_open_code_chat(&path::join(&[&dir, "opencode.db"]), id, options))),
            "claude-desktop-code" => {
                let ids = hidden.cli_session_ids.as_deref().unwrap_or_default();
                let file =
                    if ids.is_empty() { None } else { claude_chat_file(&self.claude_reader, &self.projects_dir, ids) };
                file.map(|file| plain(read_claude_chat(&file, options)))
            }
            _ => None,
        };
        reply.transpose()
    }
}

impl Inner {
    /// The chat of a row of this machine; `None` when it has no reader here.
    async fn local_chat(
        &self,
        row: &Row,
        query: &ChatQuery,
        if_none_match: Option<String>,
    ) -> Result<Option<ChatReply>, ChatError> {
        if is_on(row, key::REMOTE) || is_on(row, key::REMOTE_CACHE) {
            return Ok(None);
        }
        let mut projects_dir = default_claude_projects_dir(&self.options.home);
        if row.hidden.cli_session_ids.as_ref().is_some_and(|ids| !ids.is_empty()) {
            let sources = (self.options.read_sources)().await?;
            let source = sources.iter().find(|source| source.id() == row.text(key::SOURCE_ID));
            if let Some(dir) = source.map(|source| source.projects_dir()).filter(|dir| !dir.is_empty()) {
                projects_dir = dir.to_owned();
            }
        }
        let claude_reader = self.options.claude_reader.clone();
        let chat = LocalChat { row: row.clone(), home: self.options.home.clone(), projects_dir, claude_reader };
        let query = query.clone();
        let read = blocking(move || chat.read(&query, if_none_match.as_deref())).await;
        read.unwrap_or_else(|error| Err(io::Error::other(error).into()))
    }

    /// The chat of a row of another machine, from that machine. A phone needs both text switches.
    async fn remote_chat(&self, row: &Row, query: &ChatQuery, is_phone: bool) -> PeerReply {
        let is_open = !is_phone || (self.options.send_text_ready)() && row.hidden.member_phone_chat;
        let Some(group) = self.options.group.as_ref().filter(|_| is_open && row.flag(key::CHAT)) else {
            return no_chat();
        };
        let machine_id = row.text(key::MACHINE_ID);
        let has_older = group.chat_older(machine_id);
        if query.before.is_some() && !has_older {
            return invalid_cursor();
        }
        let prefix = format!("m:{machine_id}:").len();
        let mut path = Serializer::new(String::new());
        path.append_pair("threadId", &utf16_slice(row.text(key::ID), prefix.cast_signed(), None));
        if !is_phone && row.hidden.member_board_chat {
            path.append_pair("board", "1");
        }
        if query.tools && group.phone_tools(machine_id) {
            path.append_pair("tools", "1");
        }
        if has_older {
            path.append_pair("limit", &query.limit.unwrap_or(30).to_string());
        }
        if let Some(before) = &query.before {
            path.append_pair("before", before);
        }
        let reply = group.fetch_chat(machine_id.to_owned(), format!("/peer/v1/chat?{}", path.finish())).await;
        match reply {
            Some(reply) if !is_phone && reply.status == 404 => {
                // The other machine has its switch off, or it is older.
                let is_off = text_of(reply.body.get("error")).as_deref() == Some(SWITCH_OFF);
                if is_off { refusal(404, SWITCH_OFF) } else { no_chat() }
            }
            Some(reply) if query.before.is_some() && reply.status == 400 => invalid_cursor(),
            Some(mut reply) if reply.status == 200 && valid_chat_reply(&reply.body) => {
                if let Lossless::Object(fields) = &mut reply.body
                    && !has_older
                {
                    fields.shift_remove(&Units::from("older"));
                }
                reply
            }
            _ => refusal(503, "Cannot load the chat. Retrying."),
        }
    }

    /// `GET /api/threads/<id>/chat`. `thread` keeps its percent codes and has at most 512 characters.
    pub(super) async fn chat(&self, exchange: &mut Exchange, thread: &str) -> Answer {
        let query = match ChatQuery::read(&exchange.url) {
            Ok(query) => query,
            Err(refusal) => return refusal.into(),
        };
        let Some(id) = decode_component(thread) else { return Answer::error(400, "Invalid query.") };
        let row = match self.find_row(&id, false).await {
            Ok(Some(row)) => row.row().clone(),
            Ok(None) if query.before.is_some() => return invalid_cursor().into(),
            Ok(None) => return no_chat().into(),
            Err(error) if query.before.is_some() && error.code.as_deref() == Some("ENOENT") => {
                return invalid_cursor().into();
            }
            Err(_) => return no_chat().into(),
        };
        if is_on(&row, key::REMOTE) {
            let is_phone = exchange.request.header("x-asb-phone-device-id").is_some();
            let reply = self.remote_chat(&row, &query, is_phone).await;
            return tagged(exchange, &query, None, reply.into());
        }
        // A phone that polls an unchanged chat gets a 304. For these two apps the engine then reads nothing.
        let has_tag = matches!(row.text(key::PROVIDER), "antigravity" | "codex")
            && !is_on(&row, key::REMOTE_CACHE)
            && is_on(&row, key::CHAT);
        let tag = has_tag.then(|| exchange.request.header("if-none-match").unwrap_or_default());
        match self.local_chat(&row, &query, tag).await {
            Ok(Some(ChatReply::NotModified { etag })) => not_modified(etag),
            Ok(Some(ChatReply::Page { etag, page })) => {
                tagged(exchange, &query, etag, Answer::json(200, &page.reply(row.text(key::ID))))
            }
            Err(error) if query.is_cursor_error(&error) => invalid_cursor().into(),
            Err(_) if has_tag => no_chat().into(),
            _ if query.before.is_some() => invalid_cursor().into(),
            _ => no_chat().into(),
        }
    }

    /// `/peer/v1/chat`: the chat of a row of this machine that has a reader.
    pub(super) async fn chat_member(&self, chat: MemberChat) -> Result<PeerReply, HttpError> {
        let MemberChat { thread_id, tools, before, limit } = chat;
        let row = self.copy_of(&thread_id, false).await?.filter(|row| {
            let has = |file: &Option<String>| file.as_ref().is_some_and(|file| !file.is_empty());
            let hidden = &row.hidden;
            let has_reader = match row.text(key::PROVIDER) {
                "codex" | "opencode" => true,
                "antigravity" => has(&hidden.agy_transcript_path),
                "pi" => has(&hidden.pi_session_file),
                "mcode" => has(&hidden.mcode_history_file),
                "claude-desktop-code" => hidden.cli_session_ids.as_ref().is_some_and(|ids| !ids.is_empty()),
                _ => false,
            };
            has_reader && !is_on(row, key::REMOTE) && !is_on(row, key::REMOTE_CACHE)
        });
        let Some(row) = row else { return Ok(refusal(404, "Thread not found")) };
        let query = ChatQuery { limit, tools, before };
        Ok(match self.local_chat(&row, &query, None).await {
            Ok(Some(ChatReply::Page { page, .. })) => PeerReply::new(200, page.reply(row.text(key::ID))),
            Err(error) if query.is_cursor_error(&error) => invalid_cursor(),
            _ => no_chat(),
        })
    }
}
