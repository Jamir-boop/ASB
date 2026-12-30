//! `/api/dashboard`: the list of the board for the windows and the phones, with its tag. Each list is made and compressed one time.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use asb_core::js::{self, Lossless, Units};
use asb_core::local_http::{GzipHead, accepts_gzip, gzip_head, gzip_with_tail, parse_boolean_search_param};
use asb_core::machine_group::{object, text, text_of};
use asb_core::requests::RequestKind;
use asb_core::row::{Row, key};
use indexmap::IndexMap;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use tokio::task::spawn_blocking;

use crate::board::Board;
use crate::gateway::Right;
use crate::questions::{OpenRequest, RequestContent};
use crate::saved_list::content_text;
use crate::snapshot::SharedBoard;

use super::Inner;
use super::message::DropNotes;
use super::panel::hash_of;
use super::routes::{Answer, Exchange};

/// The fields of a row that no phone uses.
const PHONE_OMITTED_FIELDS: [&str; 17] = [
    key::SESSION_REFERENCE,
    key::APP_DEEP_LINK,
    key::EXTERNAL_ID,
    key::REFERENCE_SCOPE,
    key::SOURCE_ID,
    key::SOURCE_NAME,
    key::RETAINED_UNREAD_SOURCE,
    key::QUESTION_PENDING,
    key::RETAINED_UNREAD,
    key::READ_STATUS,
    key::NATIVE_UNREAD,
    key::REMOTE_CACHE,
    key::SUBAGENT_COUNT,
    key::SOURCE_NUMBER,
    key::OPENS_IN_RUNE,
    key::OPEN_CHOICE,
    key::OPENS_IN_KITTY,
];

/// A list for the replies: its tag hashes a prefix and the list.
struct Entry {
    /// The list text and the palette that it is for.
    text: Rc<str>,
    palette: Rc<str>,
    list: Arc<str>,
    etag: String,
    gzip: OnceCell<Arc<GzipHead>>,
}

impl Entry {
    fn new(text: Rc<str>, palette: Rc<str>, content: &str, tag_prefix: &str) -> Rc<Self> {
        let list = format!("{},\"palette\":{palette}}}", &content[..content.len() - 1]);
        let etag = format!("\"{}\"", hash_of(&format!("{tag_prefix}{list}")));
        Rc::new(Self { text, palette, list: list.into(), etag, gzip: OnceCell::new() })
    }

    /// The list without its last brace, and `end` after it, as the compressed start of a reply. `None` when the engine ends.
    async fn gzip(&self, end: &'static str) -> Option<Arc<GzipHead>> {
        let compress = async || {
            let list = self.list.clone();
            let work = spawn_blocking(move || Arc::new(gzip_head(&format!("{}{end}", &list[..list.len() - 1]))));
            work.await
        };
        self.gzip.get_or_try_init(compress).await.ok().cloned()
    }
}

/// The saved lists of one list text and one palette. A scan with the same content keeps them.
#[derive(Default)]
pub(super) struct Lists {
    plain: Option<Rc<Entry>>,
    /// The lists with more or fewer fields, by the rights of the reader and never by device.
    texts: HashMap<String, Rc<Entry>>,
    /// The board of the last phone reply: a switch of a member can change without a change of the list text.
    phone_board: Weak<RefCell<Board>>,
    /// The hash of the question texts and the open requests in `texts`.
    questions: String,
}

impl Lists {
    pub fn drop_texts(&mut self) {
        self.texts.clear();
    }
}

/// The readers of the phone gateway, which sets the device header itself. It counts also when it is empty.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reader {
    Board,
    /// Without the archived rows.
    Phone,
    PhoneWithArchived,
}

impl Reader {
    fn of(exchange: &Exchange) -> Self {
        match exchange.request.header("x-asb-phone-device-id") {
            None => Self::Board,
            Some(_) if exchange.url.get("archived") == Some("1") => Self::PhoneWithArchived,
            Some(_) => Self::Phone,
        }
    }

    fn is_phone(self) -> bool {
        self != Self::Board
    }

    fn name(self) -> &'static str {
        match self {
            Self::Board => "",
            Self::Phone => "active",
            Self::PhoneWithArchived => "all",
        }
    }
}

pub(super) fn is_on(row: &Row, name: &str) -> bool {
    row.fields.get(name).is_some_and(js::truthy)
}

fn is_approval(request: &Lossless) -> bool {
    text_of(request.get("kind")).as_deref() == Some("approval")
}

/// `{ kind, requestId, ... }` of an open request of this machine.
fn request_json(request: &OpenRequest) -> Lossless {
    let (kind, content) = match &request.content {
        RequestContent::Approval(approval) => ("approval", ("approval", approval.to_json())),
        RequestContent::Questions(questions) => {
            let questions = questions.iter().map(asb_core::requests::PhoneQuestion::to_json).collect();
            ("question", ("questions", Lossless::Array(questions)))
        }
    };
    object([
        ("kind", text(kind)),
        ("requestId", text(&request.request_id)),
        content,
        ("createdAtMs", Lossless::Number(request.created_at_ms as f64)),
    ])
}

/// A hash of the kept question texts and the open phone requests with their row IDs (a hash, so nothing holds a second copy); empty when no row has one.
/// A request ID stands for its questions, which never change.
fn question_hash(board: &Board, requests: &impl Fn(&Row) -> Vec<Lossless>) -> String {
    let entry = |row: &Row| {
        let ids: Vec<String> = requests(row).iter().filter_map(|request| text_of(request.get("requestId"))).collect();
        let question = row.hidden.question_text.as_deref().unwrap_or_default();
        (!question.is_empty() || !ids.is_empty()).then(|| json!([row.text(key::ID), question, ids.join(",")]))
    };
    let rows: Vec<Value> = board.threads.iter().filter_map(entry).collect();
    if rows.is_empty() { String::new() } else { hash_of(&js::stringify(&rows.into())) }
}

/// What a reader gets of a row.
struct ListForm<'a> {
    requests: &'a dyn Fn(&Row) -> Vec<Lossless>,
    /// The reader may not send messages.
    hides_message: bool,
    notes: Option<&'a DropNotes>,
    reader: Reader,
    has_question_text: bool,
}

impl ListForm<'_> {
    /// The card of the question: a next-step card has the state of its session.
    fn question(&self, row: &Row, question: &Lossless) -> Lossless {
        let field = |name: &'static str| question.get(name).map(|value| (name, value.clone()));
        if text_of(question.get("kind")).as_deref() == Some("next-step") {
            let is_live = matches!(question.get("live"), Some(Lossless::Bool(true)));
            let start = [field("requestId"), Some(("kind", text("next-step")))];
            let rest = [field("live"), field("questions"), field("appActions")];
            let reason = (!is_live).then(|| field("unavailable")).flatten();
            return object(start.into_iter().chain(rest).chain([reason]).flatten());
        }
        // A local agy question with no answer form on screen: the card shows the reason and no controls.
        let is_agy = row.text(key::PROVIDER) == "antigravity" && !is_on(row, key::REMOTE);
        let reason = row.fields.get(key::QUESTION_UNAVAILABLE).filter(|reason| is_agy && js::truthy(reason));
        let reason = reason.map(|reason| [("live", Lossless::Bool(false)), ("unavailable", reason.clone().into())]);
        object([field("requestId"), field("questions")].into_iter().flatten().chain(reason.into_iter().flatten()))
    }

    fn row(&self, row: &Row) -> Lossless {
        let mut fields = match Lossless::from(Value::Object(row.fields.clone())) {
            Lossless::Object(fields) => fields,
            _ => IndexMap::new(),
        };
        let mut set = |name: &str, value: Lossless| fields.insert(Units::from(name), value);
        let question_text =
            row.hidden.question_text.as_deref().filter(|text| self.has_question_text && !text.is_empty());
        if let Some(question_text) = question_text {
            set(key::QUESTION_TEXT, text(question_text));
        }
        let is_own_agy =
            row.text(key::PROVIDER) == "antigravity" && !is_on(row, key::REMOTE) && !is_on(row, key::REMOTE_CACHE);
        let notes = self.notes.filter(|_| is_own_agy).and_then(|notes| notes.get(row.text(key::ID)));
        if let Some(notes) = notes.filter(|notes| !notes.is_empty()) {
            set(key::UNDELIVERED, Lossless::Array(notes.clone()));
        }
        // A row can have an approval and a question.
        let requests = (self.requests)(row);
        if let Some(question) = requests.iter().find(|request| !is_approval(request)) {
            set(key::QUESTION, self.question(row, question));
        }
        if let Some(approval) = requests.iter().find(|request| is_approval(request)) {
            let mut card = IndexMap::new();
            card.extend(approval.get("requestId").map(|id| (Units::from("requestId"), id.clone())));
            if let Some(Lossless::Object(approval)) = approval.get("approval") {
                card.extend(approval.clone());
            }
            set(key::APPROVAL, Lossless::Object(card));
        }
        if !self.reader.is_phone() && fields.len() == row.fields.len() {
            return Lossless::Object(fields);
        }
        if self.hides_message && fields.get(&Units::from(key::CAN_MESSAGE)) == Some(&Lossless::Bool(true)) {
            fields.insert(key::CAN_MESSAGE.into(), Lossless::Bool(false));
        }
        if self.reader.is_phone() {
            self.adapt_to_phone(row, &mut fields);
        }
        Lossless::Object(fields)
    }

    fn adapt_to_phone(&self, row: &Row, fields: &mut IndexMap<Units, Lossless>) {
        if is_on(row, key::REMOTE) {
            if !row.hidden.member_phone_chat {
                fields.shift_remove(&Units::from(key::CHAT));
            }
            if !row.hidden.member_phone_message {
                fields.shift_remove(&Units::from(key::CAN_ATTACH));
                fields.insert(key::CAN_MESSAGE.into(), Lossless::Bool(false));
                fields.insert(key::MESSAGE_REASON.into(), text("unsupported"));
            }
        }
        for name in PHONE_OMITTED_FIELDS {
            fields.shift_remove(&Units::from(name));
        }
    }

    /// The list text with the rows of this reader.
    fn list_text(&self, board: &Board) -> String {
        let is_shown = |row: &&Row| self.reader != Reader::Phone || !is_on(row, key::ARCHIVED);
        let rows: Vec<String> =
            board.threads.iter().filter(is_shown).map(|row| js::stringify_lossless(&self.row(row))).collect();
        let rest = Board {
            generated_at_ms: board.generated_at_ms,
            providers: board.providers.clone(),
            threads: Vec::new(),
            refresh_interval_ms: board.refresh_interval_ms,
            messages: board.messages.clone(),
            pinned_order: board.pinned_order.clone(),
            persistent_unread: board.persistent_unread,
            sources_revision: board.sources_revision.clone(),
            hidden: Default::default(),
        };
        // No text of the board can have these quotes, so the first place is the field of the board.
        content_text(&rest).replacen("\"threads\":[]", &format!("\"threads\":[{}]", rows.join(",")), 1)
    }
}

/// `answerDevice(headers).id`
pub(super) fn device_id(exchange: &Exchange) -> String {
    let id = exchange.request.header("x-asb-phone-device-id").unwrap_or_default();
    let is_id = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
    if (1..=64).contains(&id.len()) && id.bytes().all(is_id) { id } else { "loopback".to_owned() }
}

impl Inner {
    pub(super) fn open_requests(&self, row: &Row) -> Vec<Lossless> {
        if is_on(row, key::REMOTE) {
            return row.hidden.member_requests.clone();
        }
        let requests = [RequestKind::Approval, RequestKind::Question].map(|kind| self.local_request(row, kind));
        requests.into_iter().flatten().map(|request| request_json(&request)).collect()
    }

    /// The open question or approval of a row of this machine.
    pub(super) fn local_request(&self, row: &Row, kind: RequestKind) -> Option<Rc<OpenRequest>> {
        let requests = self.options.requests.as_ref()?;
        // A Claude record is for a CLI session ID; another app's record is for the row's own ID in that app.
        let keys: Vec<(&str, &str)> = match &row.hidden.cli_session_ids {
            Some(ids) => ids.iter().map(|id| ("claude", id.as_str())).collect(),
            None => vec![(row.text(key::PROVIDER), row.text(key::EXTERNAL_ID))],
        };
        keys.iter().find_map(|(provider, id)| requests.for_session(provider, id, Some(kind)))
    }

    /// The open requests of a row: its hook requests, else its next-step card when the session asks no real question.
    /// The desktop board always gets all local and remote requests; phone callers respect the phone switches.
    pub(super) fn phone_requests(&self, row: &Row, is_board: bool) -> Vec<Lossless> {
        let mut requests = self.open_requests(row);
        if !requests.is_empty() {
            let kind =
                |request: &Lossless| if is_approval(request) { RequestKind::Approval } else { RequestKind::Question };
            requests.retain(|request| is_board || self.is_ready_for(kind(request)));
            return requests;
        }
        // A next-step card of a local row, from the build; the card of a member row is one of its requests above.
        let card = row.hidden.next_step.as_ref().filter(|card| {
            let is_next_step = text_of(card.get("kind")).as_deref() == Some("next-step");
            is_next_step && !row.hidden.real_question && (is_board || (self.options.answer_ready)())
        });
        card.cloned().into_iter().collect()
    }

    /// Why this device may not do it.
    pub(super) fn denial(&self, device_id: &str, right: Right) -> Option<&'static str> {
        self.options.phone.as_ref()?.device_denial(device_id, right)
    }

    fn is_denied(&self, exchange: &Exchange, right: Right) -> bool {
        self.denial(&device_id(exchange), right).is_some()
    }

    pub(super) async fn dashboard(&self, exchange: &mut Exchange) -> Answer {
        const FAILED: &str = "Failed to load dashboard data";
        let is_gzip = accepts_gzip(exchange.request.header("accept-encoding").as_deref());
        let reader = Reader::of(exchange);
        // Only `stale=1` takes the saved last list while the first scan has not ended. The phone gateway never asks with it.
        if !reader.is_phone()
            && exchange.url.get("stale") == Some("1")
            && let Some(stale) = self.snapshot.stale_list().await
        {
            let entry = Entry::new(stale.text.clone(), self.palette.json(), &stale.text, "stale\0");
            let extra = js::stringify(&json!({ "stale": true, "savedAtMs": js::number(stale.saved_at_ms) }));
            if !is_gzip {
                return list_answer(
                    &entry,
                    format!("{},{}", &extra[..extra.len() - 1], &entry.list[1..]).into(),
                    false,
                );
            }
            let Some(head) = entry.gzip(",").await else { return Answer::failed(FAILED, "The engine stops.") };
            return list_answer(&entry, gzip_with_tail(&head, &extra[1..]), true);
        }
        let board = match self.snapshot.load(parse_boolean_search_param(exchange.url.get("force"))).await {
            Ok(board) => board,
            Err(error) => return Answer::failed(FAILED, &error.to_string()),
        };
        let time = js::stringify(&json!({ "generatedAtMs": js::number(board.borrow().generated_at_ms) }));
        let entry = self.list_for(exchange, reader, &board);
        if exchange.request.header("if-none-match").as_deref() == Some(&entry.etag) {
            return Answer { status: 304, headers: list_headers(&entry), body: Vec::new() };
        }
        if !is_gzip {
            return list_answer(&entry, format!("{},{}", &time[..time.len() - 1], &entry.list[1..]).into(), false);
        }
        // The list compresses once; the time goes after it as the short tail of each reply.
        let Some(head) = entry.gzip("").await else { return Answer::failed(FAILED, "The engine stops.") };
        list_answer(&entry, gzip_with_tail(&head, &format!(",{}", &time[1..])), true)
    }

    /// The saved list of this reader. The rows can change in place between scans, and each such change moves the snapshot revision, so the snapshot then
    /// makes the list text again.
    fn list_for(&self, exchange: &Exchange, reader: Reader, board: &SharedBoard) -> Rc<Entry> {
        let (text, palette) = (self.snapshot.list_text(board), self.palette.json());
        // Without `text=1` a reply never has a question, a request, or a note.
        let has_text = exchange.url.get("text") == Some("1");
        let hides_message =
            reader.is_phone() && (!(self.options.message_ready)() || self.is_denied(exchange, Right::Message));
        let notes = if has_text { self.drop_notes() } else { None };
        let lists = &mut *self.lists.borrow_mut();
        let plain = match &lists.plain {
            Some(plain) if plain.text == text && plain.palette == palette => plain.clone(),
            _ => {
                lists.texts.clear();
                lists.plain.insert(Entry::new(text.clone(), palette.clone(), &text, "")).clone()
            }
        };
        if reader.is_phone() && !lists.phone_board.upgrade().is_some_and(|last| Rc::ptr_eq(&last, board)) {
            lists.phone_board = Rc::downgrade(board);
            lists.texts.clear();
        }
        let board = &*board.borrow();
        if !has_text {
            if !reader.is_phone() {
                return plain;
            }
            let form =
                ListForm { requests: &|_| Vec::new(), hides_message, notes: None, reader, has_question_text: false };
            let key = format!("plain-{}{}", u8::from(hides_message), reader.name());
            return kept_list(lists, key, &plain, &form, board);
        }
        // The phone takes the request cards and `canMessage` from these rows, not from its hello.
        let hides_answer = self.is_denied(exchange, Right::Answer);
        let hides_approve = self.is_denied(exchange, Right::Approve);
        // The requests of the board are a superset of the ones of a phone, so a change of either moves the hash.
        let questions = question_hash(board, &|row: &Row| self.phone_requests(row, true));
        if lists.questions != questions {
            lists.questions.clone_from(&questions);
            lists.texts.clear();
        }
        if questions.is_empty() && notes.is_none() && !reader.is_phone() {
            return plain;
        }
        let requests = |row: &Row| {
            let mut requests = self.phone_requests(row, !reader.is_phone());
            requests.retain(|request| if is_approval(request) { !hides_approve } else { !hides_answer });
            requests
        };
        let flags = [
            hides_answer,
            hides_approve,
            hides_message,
            notes.is_some(),
            (self.options.answer_ready)(),
            (self.options.approve_ready)(),
        ]
        .map(|flag| u8::from(flag).to_string());
        let form =
            ListForm { requests: &requests, hides_message, notes: notes.as_deref(), reader, has_question_text: true };
        kept_list(lists, format!("{}{}", flags.concat(), reader.name()), &plain, &form, board)
    }
}

/// The saved list with this key, or a new one.
fn kept_list(lists: &mut Lists, key: String, plain: &Entry, form: &ListForm, board: &Board) -> Rc<Entry> {
    if let Some(entry) = lists.texts.get(&key) {
        return entry.clone();
    }
    let tag_prefix = if form.reader.is_phone() { format!("phone-{key}\0") } else { "text=1\0".to_owned() };
    let entry = Entry::new(plain.text.clone(), plain.palette.clone(), &form.list_text(board), &tag_prefix);
    lists.texts.insert(key, entry.clone());
    entry
}

fn list_headers(entry: &Entry) -> Vec<(&'static str, String)> {
    vec![("etag", entry.etag.clone()), ("cache-control", "no-store".into())]
}

fn list_answer(entry: &Entry, body: Vec<u8>, is_gzip: bool) -> Answer {
    let mut headers = vec![("content-type", "application/json; charset=utf-8".to_owned())];
    headers.extend(list_headers(entry));
    if is_gzip {
        headers.extend([("content-encoding", "gzip".into()), ("vary", "Accept-Encoding".into())]);
    }
    Answer { status: 200, headers, body }
}
