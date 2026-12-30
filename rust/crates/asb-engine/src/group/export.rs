//! The session list that this machine gives to the other machines of the group, and the check of the one that a member sends.

use std::collections::{HashMap, HashSet};

use asb_core::js::{self, Lossless};
use asb_core::limits::MAX_MEMBER_REPLY_BYTES;
use asb_core::local_http::exact_keys;
use asb_core::machine_group::Own;
use asb_core::references::valid_scope_tag;
use asb_core::requests::{checked_approval, checked_questions};
use asb_core::row::{Row, key, row_effort_value, row_model_value};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::board::{Board, SessionMessage};

/// The most that a member reads from an export: `MemberSessions::read` takes 5000 rows and 500 incoming messages. The byte limit leaves room for
/// the incoming messages and the envelope.
const MAX_EXPORT_ROWS: usize = 5000;
const MAX_EXPORT_INCOMING: usize = 500;
const MAX_EXPORT_BYTES: usize = MAX_MEMBER_REPLY_BYTES - 512 * 1024;
const MAX_TEXT_UNITS: usize = 4096;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// The type of a row field that goes to group members.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Number,
    Flag,
    True,
    PositiveCount,
    NullOrFlag,
    NullOrText,
    OneOf(&'static [&'static str]),
    ScopeTag,
    // An empty text is no known value: the row fields are absent when unknown, never empty.
    Model,
    Effort,
}

/// The row fields that go to group members (plan 9.2), with their types. `questionAtMs` is the time of the latest open question, sent only while
/// `questionPending`. `actionAtMs` is the time of the current permission request, sent only while `actionRequired`. The merge keeps both as hidden times.
const EXPORT_FIELDS: [(&str, Kind); 38] = [
    (key::ID, Kind::Text),
    (key::EXTERNAL_ID, Kind::Text),
    (key::PROVIDER, Kind::Text),
    (key::PROVIDER_LABEL, Kind::Text),
    (key::SURFACE, Kind::OneOf(&["app", "cli"])),
    (key::IN_TERMINAL, Kind::True),
    (key::TITLE, Kind::Text),
    (key::CWD, Kind::Text),
    (key::PROJECT_NAME, Kind::Text),
    (key::ARCHIVED, Kind::Flag),
    (key::UPDATED_AT_MS, Kind::Number),
    (key::SUBAGENT_COUNT, Kind::Number),
    (key::STATE, Kind::OneOf(&["working", "waiting", "idle", "unknown"])),
    (key::REASON, Kind::Text),
    (key::WORKING_SINCE_MS, Kind::Number),
    (key::NATIVE_UNREAD, Kind::NullOrFlag),
    (key::READ_STATUS, Kind::Text),
    (key::QUESTION_PENDING, Kind::Flag),
    (key::QUESTION_AT_MS, Kind::Number),
    (key::ACTION_REQUIRED, Kind::Flag),
    (key::ACTION_AT_MS, Kind::Number),
    (key::LAST_OUTCOME, Kind::Text),
    (key::PROCESS_ENDED, Kind::Flag),
    (key::FAILED_AT_MS, Kind::Number),
    (key::COMPLETION_AT_MS, Kind::Number),
    (key::LIMIT_RESETS_AT_MS, Kind::Number),
    (key::BACKGROUND_COMMANDS, Kind::PositiveCount),
    (key::BACKGROUND_AGENTS, Kind::PositiveCount),
    (key::MULTI_AGENT_MODE_IS_ON, Kind::True),
    (key::SOURCE_ID, Kind::Text),
    (key::SOURCE_LABEL, Kind::Text),
    (key::SOURCE_COLOR, Kind::NullOrText),
    (key::SOURCE_SHOW_MARKER, Kind::Flag),
    (key::SOURCE_COUNT, Kind::Number),
    (key::REFERENCE_SCOPE, Kind::ScopeTag),
    (key::REFERENCE_UNAVAILABLE, Kind::Text),
    (key::MODEL, Kind::Model),
    (key::EFFORT, Kind::Effort),
];

impl Kind {
    /// A bad value of this field drops only the field, not the row.
    fn is_optional(self) -> bool {
        matches!(self, Self::Model | Self::Effort)
    }

    fn is_valid(self, value: &Value) -> bool {
        match (self, value) {
            (Self::Flag, Value::Bool(_))
            | (Self::True, Value::Bool(true))
            | (Self::NullOrFlag, Value::Null | Value::Bool(_))
            | (Self::NullOrText, Value::Null)
            | (Self::Number, Value::Number(_)) => true,
            (Self::PositiveCount, Value::Number(number)) => {
                number.as_u64().is_some_and(|number| (1..=MAX_SAFE_INTEGER).contains(&number))
            }
            (Self::Text | Self::NullOrText, Value::String(text)) => js::utf16_len(text) <= MAX_TEXT_UNITS,
            (Self::OneOf(texts), Value::String(text)) => texts.contains(&&**text),
            (Self::ScopeTag, Value::String(text)) => valid_scope_tag(text),
            (Self::Model | Self::Effort, Value::String(text)) => self.is_known_text(text),
            _ => false,
        }
    }

    fn is_known_text(self, text: &str) -> bool {
        !text.is_empty()
            && if self == Self::Model { row_model_value(text) == text } else { row_effort_value(text) == text }
    }
}

/// A local row in the export.
#[derive(Clone, Debug)]
struct ExportRow {
    id: String,
    /// Its JSON object.
    json: String,
    updated_at_ms: f64,
    is_working: bool,
}

impl ExportRow {
    fn of(row: &Row) -> Self {
        let time = |is_open: bool, at_ms: f64| (is_open && at_ms > 0.0).then(|| js::number(at_ms));
        // A member needs the time of an open question to tell a new question from one that the user read, and the times of a question and of a permission
        // request to tell one that the session made after the start of a mute.
        let question_at_ms = time(row.flag(key::QUESTION_PENDING), row.hidden.question_at_ms);
        let action_at_ms = time(row.flag(key::ACTION_REQUIRED), row.hidden.action_at_ms);
        let mut fields = Map::new();
        for (name, kind) in EXPORT_FIELDS {
            let own = match name {
                key::QUESTION_AT_MS => question_at_ms.as_ref(),
                key::ACTION_AT_MS => action_at_ms.as_ref(),
                // The row has `null` for a value that the baseline leaves undefined.
                key::ACTION_REQUIRED => row.fields.get(name).filter(|value| !value.is_null()),
                _ => row.fields.get(name),
            };
            let is_good =
                |value: &&Value| !kind.is_optional() || value.as_str().is_some_and(|text| kind.is_known_text(text));
            if let Some(value) = own.filter(is_good) {
                fields.insert(name.to_owned(), value.clone());
            }
        }
        Self {
            id: row.text(key::ID).to_owned(),
            json: js::stringify(&Value::Object(fields)),
            updated_at_ms: row.ms(key::UPDATED_AT_MS),
            is_working: row.text(key::STATE) == "working",
        }
    }

    /// The JSON object with more fields, for example `,"chat":true`.
    fn with(&self, more: &str) -> String {
        match (more, &*self.json) {
            ("", json) => json.to_owned(),
            (more, "{}") => format!("{{{}}}", more.trim_start_matches(',')),
            (more, json) => format!("{}{more}}}", &json[..json.len() - 1]),
        }
    }
}

/// The reply of `GET /peer/v1/sessions` as JSON text, and its tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportBody {
    pub body: String,
    pub etag: String,
}

/// The local rows only, with their native message keys and the incoming messages from senders on other machines (plan 9.2). Archived rows stay out,
/// so the Archive filter of a member shows only its own archived rows.
#[derive(Clone, Debug)]
pub struct LocalExport {
    own: Own,
    generated_at_ms: f64,
    rows: Vec<ExportRow>,
    keys: Vec<(String, Vec<String>)>,
    incoming: Vec<SessionMessage>,
}

fn incoming_json(message: &SessionMessage) -> Value {
    let mut fields = Map::new();
    fields.insert("to".into(), message.to.clone().into());
    fields.insert("from".into(), message.from.clone().into());
    fields.insert("atMs".into(), js::number(message.at_ms));
    Value::Object(fields)
}

fn text_json(text: &str) -> String {
    js::stringify(&Value::from(text))
}

impl LocalExport {
    /// `exportLocalSessions`
    pub fn of(board: &Board, own: Own, now_ms: f64) -> Self {
        let is_local =
            |row: &&Row| ![key::REMOTE, key::REMOTE_CACHE, key::ARCHIVED].into_iter().any(|name| row.flag(name));
        let rows: Vec<ExportRow> = board.threads.iter().filter(is_local).map(ExportRow::of).collect();
        let message_keys = &board.hidden.message_keys;
        // In row order with sorted keys and messages, so the scan order of the source threads does not move the export tag.
        let keys = rows.iter().filter_map(|row| {
            let mut keys = message_keys.keys_by_row.get(&row.id)?.to_vec();
            keys.sort_by(|a, b| js::utf16_compare(a, b));
            Some((row.id.clone(), keys))
        });
        let keys = keys.collect();
        let ids: HashSet<&str> = rows.iter().map(|row| &*row.id).collect();
        let to_local = |message: &&SessionMessage| ids.contains(&*message.to);
        let mut incoming: Vec<SessionMessage> = message_keys.unresolved.iter().filter(to_local).cloned().collect();
        incoming.sort_by(|a, b| {
            (a.at_ms + 0.0)
                .total_cmp(&(b.at_ms + 0.0))
                .then_with(|| js::utf16_compare(&a.to, &b.to))
                .then_with(|| js::utf16_compare(&a.from, &b.from))
        });
        Self { own, generated_at_ms: now_ms, rows, keys, incoming }
    }

    /// The reply and its tag (`exportBody`). `flags` are the fields after `incoming`. `more` gives the fields that a row has besides the exported ones. The
    /// tag leaves out the time, so an unchanged list gives 304.
    ///
    /// A member drops a reply of more than `MAX_EXPORT_ROWS` rows or `MAX_MEMBER_REPLY_BYTES` bytes whole and shows this machine offline, so a longer list
    /// sends only its newest rows.
    pub fn body(&self, flags: &Value, more: impl Fn(&str) -> String) -> ExportBody {
        let rows: Vec<(&ExportRow, String)> = self.rows.iter().map(|row| (row, row.with(&more(&row.id)))).collect();
        let whole = self.text(
            &rows.iter().collect::<Vec<_>>(),
            &self.keys.iter().collect::<Vec<_>>(),
            self.incoming.iter(),
            flags,
        );
        if rows.len() <= MAX_EXPORT_ROWS && whole.body.len() <= MAX_EXPORT_BYTES {
            return whole;
        }
        let mut newest: Vec<usize> = (0..rows.len()).collect();
        newest.sort_by(|a, b| {
            let updated_at_ms = |index: usize| rows[index].0.updated_at_ms;
            updated_at_ms(*b).partial_cmp(&updated_at_ms(*a)).unwrap_or(std::cmp::Ordering::Equal)
        });
        newest.truncate(MAX_EXPORT_ROWS);
        let keys_of: HashMap<&str, &Vec<String>> = self.keys.iter().map(|(id, keys)| (&**id, keys)).collect();
        let mut bytes = 0;
        newest.retain(|index| {
            let (row, json) = &rows[*index];
            let keys = keys_of.get(&*row.id).map_or(4, |keys| js::stringify(*keys).len());
            // `[row, row.id, keys]`; a row that does not fit counts too.
            bytes += json.len() + text_json(&row.id).len() + keys + 4;
            bytes <= MAX_EXPORT_BYTES
        });
        newest.sort_unstable();
        let rows: Vec<&(&ExportRow, String)> = newest.into_iter().map(|index| &rows[index]).collect();
        let ids: HashSet<&str> = rows.iter().map(|(row, _)| &*row.id).collect();
        let keys: Vec<_> = self.keys.iter().filter(|(id, _)| ids.contains(&**id)).collect();
        let incoming = self.incoming.iter().filter(|message| ids.contains(&*message.to)).take(MAX_EXPORT_INCOMING);
        self.text(&rows, &keys, incoming, flags)
    }

    fn text<'a>(
        &self,
        rows: &[&(&ExportRow, String)],
        keys: &[&(String, Vec<String>)],
        incoming: impl Iterator<Item = &'a SessionMessage>,
        flags: &Value,
    ) -> ExportBody {
        let Own { machine_id, name } = &self.own;
        let start = format!(r#"{{"api":1,"machineId":{},"name":{}"#, text_json(machine_id), text_json(name));
        let time = format!(r#","generatedAtMs":{}"#, js::stringify(&js::number(self.generated_at_ms)));
        let refresh_interval_ms = if rows.iter().any(|(row, _)| row.is_working) { 2_000 } else { 5_000 };
        let keys: Map<String, Value> = keys.iter().map(|(id, keys)| (id.clone(), keys.clone().into())).collect();
        let mut end = format!(r#","refreshIntervalMs":{refresh_interval_ms},"rows":["#);
        for (index, (_, json)) in rows.iter().enumerate() {
            if index > 0 {
                end.push(',');
            }
            end.push_str(json);
        }
        end.push_str(r#"],"keys":"#);
        end.push_str(&js::stringify(&Value::Object(keys)));
        end.push_str(r#","incoming":"#);
        end.push_str(&js::stringify(&Value::Array(incoming.map(incoming_json).collect())));
        match js::stringify(flags).strip_prefix('{') {
            Some(flags) if flags != "}" => {
                end.push(',');
                end.push_str(flags);
            }
            _ => end.push('}'),
        }
        let digest = Sha256::new().chain_update(&start).chain_update(&end).finalize();
        let etag = digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        ExportBody { body: format!("{start}{time}{end}"), etag: format!("\"{etag}\"") }
    }
}

/// `phoneAnswers` of an export: the phones of this machine can answer now. `is_recent`: one of them was here in the last minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhoneAnswerFlags {
    pub can_approve: bool,
    pub is_recent: bool,
}

impl PhoneAnswerFlags {
    pub fn to_json(self) -> Value {
        json!({ "approve": self.can_approve, "recent": self.is_recent })
    }
}

/// `phoneMessages` of an export: what a member lets the phones do. Each ASB takes the device of an answer, but an earlier 2.0.0 sends it only to a member
/// with `device`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhoneMessageFlags {
    pub has_chat: bool,
    pub takes_messages: bool,
}

impl PhoneMessageFlags {
    pub fn to_json(self) -> Value {
        json!({ "api": 1, "device": true, "chat": self.has_chat, "message": self.takes_messages })
    }
}

/// A row of a member after its check.
#[derive(Clone, Debug, PartialEq)]
pub struct MemberRow {
    /// Only the fields of the export, in their order.
    pub fields: Map<String, Value>,
    pub can_message: Option<bool>,
    pub message_reason: Option<String>,
    pub has_chat: bool,
    /// The open request, or the next-step card.
    pub phone_request: Option<Value>,
    /// The open question of the same session, only beside an approval.
    pub phone_question: Option<Value>,
}

/// The last good session list of a member (`validExport`).
#[derive(Clone, Debug, PartialEq)]
pub struct MemberSessions {
    pub refresh_interval_ms: u32,
    pub rows: Vec<MemberRow>,
    /// The native message keys by row ID.
    pub keys: Vec<(String, Vec<String>)>,
    pub incoming: Vec<SessionMessage>,
    pub phone_answers: Option<PhoneAnswerFlags>,
    pub phone_messages: Option<PhoneMessageFlags>,
    pub phone_files: bool,
}

fn questions_json(value: &Value) -> Option<Value> {
    let questions = checked_questions(&Lossless::from(value["questions"].clone()))?;
    Some(questions.iter().map(|question| question.to_json().to_value()).collect())
}

/// The next-step card of a member row: the same fields as a local card, strict. A bad field drops only the card.
fn checked_next_step(value: &Value, id: &str) -> Option<Value> {
    let is_live = value["live"].as_bool()?;
    let actions = value["appActions"].as_array()?;
    let is_label = |label: &Value| label.as_str().is_some_and(|label| (1..=200).contains(&label.chars().count()));
    if actions.len() > 8 || !actions.iter().all(is_label) {
        return None;
    }
    let mut card = json!({ "kind": "next-step", "requestId": id, "questions": questions_json(value)?, "live": is_live,
        "appActions": actions });
    if let Some(unavailable) = value.get("unavailable") {
        card["unavailable"] = unavailable.as_str().filter(|text| js::utf16_len(text) <= 200)?.into();
    }
    Some(card)
}

/// Optional content from newer members. A bad request does not drop the row.
fn checked_phone_request(value: &Value) -> Option<Value> {
    let id = value["requestId"].as_str().filter(|id| valid_scope_tag(id))?;
    match value["kind"].as_str()? {
        "question" => Some(json!({ "kind": "question", "requestId": id, "questions": questions_json(value)? })),
        "approval" => {
            let approval = checked_approval(&Lossless::from(value["approval"].clone()))?;
            Some(json!({ "kind": "approval", "requestId": id, "approval": approval.to_json().to_value() }))
        }
        // The request ID of a card must be the next-step ID of a card, not any 32 hexadecimal characters.
        "next-step" => checked_next_step(value, id),
        _ => None,
    }
}

fn checked_row(row: &Value) -> Option<MemberRow> {
    let id = row[key::ID].as_str()?;
    if !(1..=512).contains(&js::utf16_len(id)) || row[key::PROVIDER] == "claude-duet" {
        return None;
    }
    let mut fields = Map::new();
    for (name, kind) in EXPORT_FIELDS {
        let Some(value) = row.get(name) else { continue };
        // A bad message, model, or effort field drops only that field, never the row.
        match kind.is_valid(value) {
            true => drop(fields.insert(name.to_owned(), value.clone())),
            false if kind.is_optional() => {}
            false => return None,
        }
    }
    let phone_request = checked_phone_request(&row[key::PHONE_REQUEST]);
    // A second request goes only with an approval: the open question of the same session.
    let is_approval = phone_request.as_ref().is_some_and(|request| request["kind"] == "approval");
    let question = Some(&row[key::PHONE_QUESTION]).filter(|question| is_approval && question["kind"] == "question");
    let reason = row[key::MESSAGE_REASON].as_str();
    Some(MemberRow {
        fields,
        can_message: row[key::CAN_MESSAGE].as_bool(),
        message_reason: reason
            .filter(|reason| ["unsupported", "not-live", "relay"].contains(reason))
            .map(str::to_owned),
        has_chat: row[key::CHAT] == true,
        phone_question: question.and_then(checked_phone_request),
        phone_request,
    })
}

impl MemberSessions {
    /// A reply from a member: only valid rows and the listed fields.
    pub fn read(value: &Value, machine_id: &str) -> Option<Self> {
        let is_of_member = value["api"] == 1 && value["machineId"] == machine_id;
        let rows = value["rows"].as_array().filter(|rows| is_of_member && rows.len() <= MAX_EXPORT_ROWS)?;
        let (keys, incoming) = (value["keys"].as_object()?, value["incoming"].as_array()?);
        let rows: Vec<MemberRow> = rows.iter().filter_map(checked_row).collect();
        let ids: HashSet<&str> = rows.iter().filter_map(|row| row.fields.get(key::ID)?.as_str()).collect();
        // U+FFFD can be half an emoji of another ID, so an ID with it is the ID of no row.
        let row_id = |id: &str| (!id.contains('\u{fffd}') && ids.contains(id)).then(|| id.to_owned());
        let message_key =
            |key: &Value| key.as_str().filter(|key| (1..=300).contains(&js::utf16_len(key))).map(str::to_owned);
        let keys = keys.iter().filter_map(|(id, keys)| {
            Some((row_id(id)?, keys.as_array()?.iter().filter_map(message_key).take(64).collect()))
        });
        let incoming = incoming.iter().filter_map(|message| {
            Some(SessionMessage {
                from: message_key(&message["from"])?,
                to: row_id(message["to"].as_str()?)?,
                at_ms: message["atMs"].as_f64()?,
            })
        });
        let (answers, messages) = (&value["phoneAnswers"], &value["phoneMessages"]);
        let phone_answers = answers["approve"].as_bool().zip(answers["recent"].as_bool());
        let is_known = messages["api"] == 1 && exact_keys(messages, &["api", "device", "chat", "message"], &[]);
        let phone_messages = messages["chat"].as_bool().zip(messages["message"].as_bool()).filter(|_| is_known);
        Some(Self {
            refresh_interval_ms: if value["refreshIntervalMs"] == 2_000 { 2_000 } else { 5_000 },
            keys: keys.collect(),
            incoming: incoming.take(MAX_EXPORT_INCOMING).collect(),
            rows,
            phone_answers: phone_answers.map(|(can_approve, is_recent)| PhoneAnswerFlags { can_approve, is_recent }),
            phone_messages: phone_messages
                .map(|(has_chat, takes_messages)| PhoneMessageFlags { has_chat, takes_messages }),
            phone_files: value["phoneFiles"] == true,
        })
    }
}
