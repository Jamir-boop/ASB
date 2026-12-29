//! The session list that this machine gives to the other machines of the group, and the check of the one that a member sends
//! (`exportLocalSessions`, `exportBody`, and `validExport` of `src/machine-peers.mjs`).

use std::collections::{HashMap, HashSet};

use asb_core::js::{self, Lossless, Units};
use asb_core::limits::MAX_MEMBER_REPLY_BYTES;
use asb_core::machine_group::{Own, has_fields, object, text, text_of};
use asb_core::references::valid_scope_tag;
use asb_core::requests::{checked_approval, checked_questions};
use asb_core::row::{Row, key, row_effort_value, row_model_value};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

use crate::board::{Board, SessionMessage};

/// The most that a member reads from an export: `MemberSessions::read` takes 5000 rows and 500 incoming messages. The byte limit leaves room for
/// the incoming messages and the envelope.
const MAX_EXPORT_ROWS: usize = 5000;
const MAX_EXPORT_INCOMING: usize = 500;
const MAX_EXPORT_BYTES: usize = MAX_MEMBER_REPLY_BYTES - 512 * 1024;
const MAX_TEXT_UNITS: usize = 4096;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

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
const EXPORT_FIELDS: [(&str, Kind); 37] = [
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

    fn is_valid(self, value: &Lossless) -> bool {
        match (self, value) {
            (Self::Flag, Lossless::Bool(_))
            | (Self::True, Lossless::Bool(true))
            | (Self::NullOrFlag, Lossless::Null | Lossless::Bool(_))
            | (Self::NullOrText, Lossless::Null) => true,
            (Self::Number, Lossless::Number(number)) => number.is_finite(),
            (Self::PositiveCount, Lossless::Number(number)) => {
                number.fract() == 0.0 && *number > 0.0 && *number <= MAX_SAFE_INTEGER
            }
            (Self::Text | Self::NullOrText, Lossless::String(text)) => text.len() <= MAX_TEXT_UNITS,
            (Self::OneOf(texts), Lossless::String(text)) => texts.contains(&&*text.to_string_lossy()),
            (Self::ScopeTag, Lossless::String(text)) => valid_scope_tag(&text.to_string_lossy()),
            (Self::Model | Self::Effort, Lossless::String(text)) => self.is_known_text(&text.to_string_lossy()),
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
    pub fn body(&self, flags: &Lossless, more: impl Fn(&str) -> String) -> ExportBody {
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
            let keys = keys_of.get(&*row.id).map_or(4, |keys| js::stringify(&(*keys).clone().into()).len());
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
        flags: &Lossless,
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
        match js::stringify_lossless(flags).strip_prefix('{') {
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
    pub fn to_json(self) -> Lossless {
        object([("approve", Lossless::Bool(self.can_approve)), ("recent", Lossless::Bool(self.is_recent))])
    }
}

/// `phoneMessages` of an export: what a member lets the phones do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhoneMessageFlags {
    pub takes_device: bool,
    pub has_chat: bool,
    pub takes_messages: bool,
}

impl PhoneMessageFlags {
    pub fn to_json(self) -> Lossless {
        object([
            ("api", Lossless::Number(1.0)),
            ("device", Lossless::Bool(self.takes_device)),
            ("chat", Lossless::Bool(self.has_chat)),
            ("message", Lossless::Bool(self.takes_messages)),
        ])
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
    /// The open request, or the next-step card. The texts keep a lone surrogate: the answer must have the same label (C-13).
    pub phone_request: Option<Lossless>,
    /// The open question of the same session, only beside an approval.
    pub phone_question: Option<Lossless>,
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
    /// The chat of the member can have tool items.
    pub phone_tools: bool,
    pub phone_files: bool,
    pub board_chat: bool,
    pub chat_older: bool,
}

fn flag_of(value: Option<&Lossless>) -> Option<bool> {
    if let Some(Lossless::Bool(value)) = value { Some(*value) } else { None }
}

fn request_id(value: &Lossless) -> Option<Lossless> {
    let id = value.get("requestId").filter(|id| text_of(Some(id)).is_some_and(|id| valid_scope_tag(&id)))?;
    Some(id.clone())
}

fn questions_json(value: &Lossless) -> Option<Lossless> {
    let questions = checked_questions(value.get("questions")?)?;
    Some(Lossless::Array(questions.iter().map(|question| question.to_json()).collect()))
}

/// The next-step card of a member row: the same fields as a local card, strict. A bad field drops only the card.
fn checked_next_step(value: &Lossless, id: Lossless) -> Option<Lossless> {
    let is_live = flag_of(value.get("live"))?;
    let unavailable = match value.get("unavailable") {
        Some(Lossless::String(text)) if text.len() <= 200 => Some(text.clone()),
        Some(_) => return None,
        None => None,
    };
    let Some(Lossless::Array(actions)) = value.get("appActions") else { return None };
    let is_label =
        |label: &Lossless| text_of(Some(label)).is_some_and(|label| (1..=200).contains(&label.chars().count()));
    if actions.len() > 8 || !actions.iter().all(is_label) {
        return None;
    }
    let questions = questions_json(value)?;
    let fields = [
        ("kind", text("next-step")),
        ("requestId", id),
        ("questions", questions),
        ("live", Lossless::Bool(is_live)),
        ("appActions", Lossless::Array(actions.clone())),
    ];
    Some(object(fields.into_iter().chain(unavailable.map(|text| ("unavailable", text.into())))))
}

/// Optional content from newer members. A bad request does not drop the row.
fn checked_phone_request(value: &Lossless) -> Option<Lossless> {
    let id = request_id(value)?;
    let kind = text_of(value.get("kind"))?;
    let (name, content) = match &*kind {
        "question" => ("questions", questions_json(value)?),
        "approval" => ("approval", checked_approval(value.get("approval")?)?.to_json()),
        // The request ID of a card must be the next-step ID of a card, not any 32 hexadecimal characters.
        "next-step" => return checked_next_step(value, id),
        _ => return None,
    };
    Some(object([("kind", text(&kind)), ("requestId", id), (name, content)]))
}

fn checked_row(row: &Lossless) -> Option<MemberRow> {
    let Some(Lossless::String(id)) = row.get(key::ID) else { return None };
    if id.is_empty() || id.len() > 512 || text_of(row.get(key::PROVIDER)).as_deref() == Some("claude-duet") {
        return None;
    }
    let mut fields = Map::new();
    for (name, kind) in EXPORT_FIELDS {
        let Some(value) = row.get(name) else { continue };
        // A bad message, model, or effort field drops only that field, never the row.
        match kind.is_valid(value) {
            true => drop(fields.insert(name.to_owned(), value.to_value())),
            false if kind.is_optional() => {}
            false => return None,
        }
    }
    let kind_of = |request: Option<&Lossless>| request.and_then(|request| text_of(request.get("kind")));
    let phone_request = row.get(key::PHONE_REQUEST).and_then(checked_phone_request);
    // A second request goes only with an approval: the open question of the same session.
    let is_approval = kind_of(phone_request.as_ref()).as_deref() == Some("approval");
    let question = row
        .get(key::PHONE_QUESTION)
        .filter(|question| is_approval && kind_of(Some(question)).as_deref() == Some("question"));
    let reason = text_of(row.get(key::MESSAGE_REASON));
    Some(MemberRow {
        fields,
        can_message: flag_of(row.get(key::CAN_MESSAGE)),
        message_reason: reason.filter(|reason| ["unsupported", "not-live", "relay"].contains(&&**reason)),
        has_chat: flag_of(row.get(key::CHAT)) == Some(true),
        phone_question: question.and_then(checked_phone_request),
        phone_request,
    })
}

impl MemberSessions {
    /// A reply from a member: only valid rows and the listed fields.
    pub fn read(value: &Lossless, machine_id: &str) -> Option<Self> {
        let list = |name: &str| match value.get(name) {
            Some(Lossless::Array(items)) => Some(items),
            _ => None,
        };
        let is_of_member = value.get("api") == Some(&Lossless::Number(1.0))
            && text_of(value.get("machineId")).as_deref() == Some(machine_id);
        let rows = list("rows").filter(|rows| is_of_member && rows.len() <= MAX_EXPORT_ROWS)?;
        let Some(Lossless::Object(keys)) = value.get("keys") else { return None };
        let incoming = list("incoming")?;
        let rows: Vec<MemberRow> = rows.iter().filter_map(checked_row).collect();
        let ids: HashSet<&str> = rows.iter().filter_map(|row| row.fields.get(key::ID)?.as_str()).collect();
        // The ID of a row is well formed after its check, so a raw ID with half an emoji is the ID of no row.
        let row_id = |id: &Units| {
            Some(id).filter(|id| id.is_well_formed()).map(Units::to_string_lossy).filter(|id| ids.contains(&**id))
        };
        let message_key = |key: &Lossless| match key {
            Lossless::String(key) if (1..=300).contains(&key.len()) => Some(key.to_string_lossy()),
            _ => None,
        };
        let keys = keys.iter().filter_map(|(id, keys)| {
            let Lossless::Array(keys) = keys else { return None };
            Some((row_id(id)?, keys.iter().filter_map(message_key).take(64).collect()))
        });
        let incoming = incoming.iter().filter_map(|message| {
            let Some(Lossless::String(to)) = message.get("to") else { return None };
            let at_ms = match message.get("atMs") {
                Some(Lossless::Number(at_ms)) if at_ms.is_finite() => *at_ms,
                _ => return None,
            };
            Some(SessionMessage { from: message_key(message.get("from")?)?, to: row_id(to)?, at_ms })
        });
        let answers = value.get("phoneAnswers");
        let answer = |name: &str| flag_of(answers.and_then(|answers| answers.get(name)));
        let phone_answers = answer("approve").zip(answer("recent"));
        let messages = value
            .get("phoneMessages")
            .filter(|messages| has_fields(messages, &["api", "device", "chat", "message"]))
            .filter(|messages| messages.get("api") == Some(&Lossless::Number(1.0)));
        let phone_messages = messages.and_then(|messages| {
            Some(PhoneMessageFlags {
                takes_device: flag_of(messages.get("device"))?,
                has_chat: flag_of(messages.get("chat"))?,
                takes_messages: flag_of(messages.get("message"))?,
            })
        });
        let is_on = |name: &str| value.get(name) == Some(&Lossless::Bool(true));
        Some(Self {
            refresh_interval_ms: if value.get("refreshIntervalMs") == Some(&Lossless::Number(2_000.0)) {
                2_000
            } else {
                5_000
            },
            keys: keys.collect(),
            incoming: incoming.take(MAX_EXPORT_INCOMING).collect(),
            rows,
            phone_answers: phone_answers.map(|(can_approve, is_recent)| PhoneAnswerFlags { can_approve, is_recent }),
            phone_messages,
            phone_tools: is_on("phoneTools"),
            phone_files: is_on("phoneFiles"),
            board_chat: is_on("boardChat"),
            chat_older: is_on("chatOlder"),
        })
    }
}
