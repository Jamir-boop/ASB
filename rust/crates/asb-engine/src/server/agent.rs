//! The routes of the agents on this PC: the questions and approvals that wait for a phone, and the session references of ASB Bridge and `asb agent`.

use std::rc::Rc;

use asb_core::js::{Lossless, utf16_len};
use asb_core::machine_group::text_of;
use asb_core::path;
use asb_core::references::is_uuid;
use asb_core::requests::{PROVIDERS, RequestKind};
use serde_json::json;
use tokio::task::JoinSet;

use crate::HttpError;
use crate::targets::CallerSkills;

use super::routes::{Answer, Exchange, is_source_id};
use super::settings::{has_keys, is_true, limit_status};
use super::{BoundRequest, Inner, ListRequest, MemberSend, ResolveRequest, TaskCaller, every};

const NO_TOKEN: &str = "Use the current ASB source token for agent access.";
const INVALID_QUESTION: &str = "Invalid question.";
const INVALID_RESOLVE: &str = "Invalid resolve request.";
const NO_REFERENCE: &str = "Cannot resolve the session reference.";
/// A phone that answers an approval of Codex was here in this time.
const RECENT_PHONE_MS: i64 = 60_000;
/// The longest budget of one send.
const MAX_SEND_MS: f64 = 20_000.0;

/// Runs only while the store has a request: a sweep at each tick, and a forced scan from time to time while one is open. So the check that closes a
/// request needs no client.
pub(super) struct QuestionTimer {
    _timer: JoinSet<()>,
    scanned_at_ms: i64,
}

/// What an agent asks: the request of the store, or only if it would take an approval.
struct Wanted {
    provider: String,
    session_key: String,
    questions: Option<Lossless>,
    approval: Option<Lossless>,
    /// OpenCode checks first, so it does not read the session context for a request that stays on the PC.
    is_check: bool,
}

/// `/^[A-Za-z0-9_-]{1,128}$/`
fn is_session_key(key: &str) -> bool {
    (1..=128).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn wanted_of(body: &Lossless, is_claude: bool) -> Option<Wanted> {
    let key_of = |name: &str| text_of(body.get(name)).filter(|key| is_session_key(key));
    if is_claude {
        return has_keys(body, &["questions", "sessionId"], &[]).then_some(Wanted {
            provider: "claude".into(),
            session_key: key_of("sessionId")?,
            questions: body.get("questions").cloned(),
            approval: None,
            is_check: false,
        });
    }
    let provider = text_of(body.get("provider")).filter(|provider| PROVIDERS.contains(&provider.as_str()))?;
    let question = body.get("question").filter(|question| has_keys(question, &["questions"], &[]));
    let is_question = question.is_some() && has_keys(body, &["provider", "question", "sessionKey"], &[]);
    let is_check = has_keys(body, &["checkApproval", "provider", "sessionKey"], &[])
        && provider == "opencode"
        && is_true(body.get("checkApproval"));
    if !is_question && !is_check && !has_keys(body, &["approval", "provider", "sessionKey"], &[]) {
        return None;
    }
    let questions = question.and_then(|question| question.get("questions").cloned());
    Some(Wanted {
        provider,
        session_key: key_of("sessionKey")?,
        questions,
        approval: body.get("approval").cloned(),
        is_check,
    })
}

/// The sending task of an exact send: exactly its runtime session ID and its absolute config folder.
fn caller_of(value: Option<&Lossless>) -> Option<TaskCaller> {
    let value = value.filter(|value| has_keys(value, &["configDir", "runtimeSessionId"], &[]))?;
    Some(TaskCaller {
        runtime_session_id: text_of(value.get("runtimeSessionId")).filter(|id| is_uuid(id))?,
        config_dir: text_of(value.get("configDir")).filter(|folder| is_config_dir(folder))?,
    })
}

fn is_config_dir(folder: &str) -> bool {
    utf16_len(folder) <= 4096 && path::is_absolute(folder)
}

/// A whole number of milliseconds from 0 to 20,000.
fn remaining_of(body: &Lossless) -> Option<f64> {
    match body.get("remainingMs") {
        Some(Lossless::Number(ms)) if ms.fract() == 0.0 && (0.0..=MAX_SEND_MS).contains(ms) => Some(*ms),
        _ => None,
    }
}

/// Each optional flag is absent or `true`.
fn has_good_flags(body: &Lossless, names: &[&str]) -> bool {
    names.iter().all(|name| body.get(name).is_none_or(|value| *value == Lossless::Bool(true)))
}

fn skills_of(body: &Lossless) -> CallerSkills {
    CallerSkills { pipe_proof: is_true(body.get("pipeProof")), host_check: is_true(body.get("hostCheck")) }
}

fn bound_request(body: &Lossless) -> Option<BoundRequest> {
    let has_shape = has_keys(body, &["caller", "msgId", "reference", "remainingMs"], &["hostCheck", "pipeProof"])
        && has_good_flags(body, &["pipeProof", "hostCheck"]);
    let request = BoundRequest {
        reference: text_of(body.get("reference"))?,
        caller: caller_of(body.get("caller"))?,
        message_id: text_of(body.get("msgId")).filter(|id| is_uuid(id))?,
        remaining_ms: remaining_of(body)?,
        skills: skills_of(body),
    };
    has_shape.then_some(request)
}

fn list_request(body: &Lossless) -> Option<ListRequest> {
    const FLAGS: [&str; 3] = ["compact", "hostCheck", "pipeProof"];
    let has_shape = has_keys(body, &["caller"], &FLAGS) && has_good_flags(body, &FLAGS);
    let caller = caller_of(body.get("caller")).filter(|_| has_shape)?;
    Some(ListRequest { caller, skills: skills_of(body), is_compact: is_true(body.get("compact")) })
}

fn resolve_request(body: &Lossless, is_open: bool) -> Option<ResolveRequest> {
    let optional: &[&str] = if is_open { &["configDir"] } else { &["configDir", "sourceId"] };
    // `None` for a bad value of an optional field.
    let field = |name: &str, is_good: fn(&str) -> bool| match body.get(name) {
        None => Some(None),
        value => text_of(value).filter(|text| is_good(text)).map(Some),
    };
    let request = ResolveRequest {
        reference: text_of(body.get("reference"))?,
        source_id: field("sourceId", is_source_id)?,
        config_dir: field("configDir", is_config_dir)?,
    };
    has_keys(body, &["reference"], optional).then_some(request)
}

fn send_request(body: &Lossless) -> Option<MemberSend> {
    let request = MemberSend {
        reference: text_of(body.get("reference"))?,
        caller: caller_of(body.get("caller"))?,
        mode: text_of(body.get("mode")).filter(|mode| matches!(mode.as_str(), "prompting" | "bypass" | "unknown"))?,
        message: body.get("message")?.clone(),
        remaining_ms: remaining_of(body)?,
    };
    has_keys(body, &["caller", "message", "mode", "reference", "remainingMs"], &[]).then_some(request)
}

impl Inner {
    pub(super) async fn phone_approval_recently_seen(&self) -> Result<bool, HttpError> {
        Ok((self.options.approve_ready)() && (self.options.phone_seen_within)(RECENT_PHONE_MS).await?)
    }

    pub(super) fn is_ready_for(&self, kind: RequestKind) -> bool {
        if kind == RequestKind::Approval { (self.options.approve_ready)() } else { (self.options.answer_ready)() }
    }

    /// A phone can take the request now: a paired one, or one of another machine.
    async fn has_phone_for(&self, wanted: &Wanted, kind: RequestKind) -> Result<bool, HttpError> {
        let needs_recent = wanted.provider == "codex" && kind == RequestKind::Approval;
        if !self.is_ready_for(kind) {
            return Ok(false);
        }
        let is_here = if needs_recent {
            self.phone_approval_recently_seen().await?
        } else {
            (self.options.phone_paired)().await?
        };
        let group = self.options.group.as_ref();
        let is_there =
            || group.is_some_and(|group| group.member_phone_ready(kind == RequestKind::Question, needs_recent));
        // The switch can change while the phones are read.
        Ok((is_here || is_there()) && self.is_ready_for(kind))
    }

    /// `POST /api/agent/wait`: opens a request for the phones. The agent then waits with its ID.
    pub(super) async fn open_request(self: &Rc<Self>, exchange: &mut Exchange, is_claude: bool) -> Answer {
        let Some(requests) = &self.options.requests else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, NO_TOKEN);
        }
        let body = match exchange.body_of(256 * 1024).await {
            Ok(body) => body,
            Err(error) => return Answer::error(limit_status(&error), INVALID_QUESTION),
        };
        let Some(wanted) = wanted_of(&body, is_claude) else {
            let is_approval = body.get("approval").is_some();
            return Answer::error(400, if is_approval { "Invalid approval." } else { INVALID_QUESTION });
        };
        let is_approval = wanted.is_check || wanted.approval.is_some();
        let kind = if is_approval { RequestKind::Approval } else { RequestKind::Question };
        match self.has_phone_for(&wanted, kind).await {
            Ok(true) => {}
            Ok(false) => return Answer::json(200, &json!({ "wait": false })),
            Err(error) => return request_error(&error),
        }
        let Wanted { provider, session_key, questions, approval, is_check } = wanted;
        if is_check {
            return Answer::json(200, &json!({ "wait": requests.can_open(&provider, &session_key) }));
        }
        let id = match requests.open(&provider, &session_key, questions.as_ref(), approval.as_ref()) {
            Ok(id) => id,
            Err(error) => return request_error(&error),
        };
        if let (Some(watch_agy), Some(approval), "antigravity") = (&self.options.watch_agy, &approval, &*provider) {
            // The watch of an older request with this ID ends first.
            drop(self.agy_watches.borrow_mut().remove(&id));
            if let Some(watch) = watch_agy(&id, &session_key, approval) {
                self.agy_watches.borrow_mut().insert(id.clone(), watch);
            }
        }
        self.start_question_timer();
        Answer::json(200, &json!({ "wait": true, "requestId": id }))
    }

    /// `POST /api/agent/wait/<request ID>`: holds the agent until the answer, the close, or the end of the wait. A client that leaves early ends its wait.
    pub(super) async fn wait_for_answer(&self, exchange: &mut Exchange, request_id: &str) -> Answer {
        const INVALID: &str = "Invalid request.";
        let Some(requests) = &self.options.requests else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, NO_TOKEN);
        }
        match exchange.body_of(1024).await {
            Ok(body) if has_keys(&body, &[], &[]) => {}
            Ok(_) => return Answer::error(400, INVALID),
            Err(error) => return Answer::error(limit_status(&error), INVALID),
        }
        match requests.wait(request_id, self.options.question_wait_ms, exchange.closed()) {
            Some(reply) => Answer::lossless(200, &reply.await.to_json()),
            None => Answer::error(404, "Unknown question."),
        }
    }

    fn start_question_timer(self: &Rc<Self>) {
        let timer = &mut *self.questions.borrow_mut();
        if timer.is_some() {
            return;
        }
        let server = Rc::downgrade(self);
        let tick = move || {
            if let Some(server) = server.upgrade() {
                server.check_questions();
            }
        };
        *timer = Some(QuestionTimer { _timer: every(self.options.question_tick, tick), scanned_at_ms: self.now() });
    }

    fn check_questions(&self) {
        let Some(requests) = &self.options.requests else { return };
        requests.sweep();
        if !requests.has_requests() {
            self.questions.take();
            return;
        }
        let now_ms = self.now();
        let is_due = |timer: &mut QuestionTimer| {
            let is_due = now_ms - timer.scanned_at_ms >= self.options.question_reload_ms;
            if is_due {
                timer.scanned_at_ms = now_ms;
            }
            is_due
        };
        if !requests.open_requests().is_empty() && self.questions.borrow_mut().as_mut().is_some_and(is_due) {
            // The scan runs without a reader, and an error plans the next one.
            drop(self.snapshot.load(true));
        }
    }

    /// The cached rows and the registry of the caller, then the routes of the member. No state is written here.
    pub(super) async fn send_member(&self, exchange: &mut Exchange) -> Answer {
        const INVALID: &str = "Invalid send request.";
        // The delivery budget counts from here, so the body read and the dashboard wait use it too.
        let started_at_ms = self.now();
        let Some(agent) = &self.options.agent else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, NO_TOKEN);
        }
        let body = match exchange.body_of(2 * 1024 * 1024).await {
            Ok(body) => body,
            Err(error) => return Answer::error(limit_status(&error), INVALID),
        };
        let Some(mut request) = send_request(&body) else { return Answer::error(400, INVALID) };
        const FAILED: &str = "Cannot send the message.";
        let Ok(board) = self.snapshot.load(false).await else { return Answer::error(500, FAILED) };
        request.remaining_ms = (request.remaining_ms - (self.now() - started_at_ms) as f64).max(0.0);
        match agent.send_member(request, board).await {
            Ok(reply) => Answer::lossless(200, &reply),
            Err(_) => Answer::error(500, FAILED),
        }
    }

    /// The checked body of a resolve route, for `read` to make the request of.
    async fn resolve_body<T>(
        &self,
        exchange: &mut Exchange,
        read: impl FnOnce(&Lossless) -> Option<T>,
    ) -> Result<T, Answer> {
        if !self.has_token(&exchange.request) {
            return Err(Answer::error(403, NO_TOKEN));
        }
        let body = exchange.body_of(8 * 1024).await;
        let body = body.map_err(|error| Answer::error(limit_status(&error), INVALID_RESOLVE))?;
        read(&body).ok_or_else(|| Answer::error(400, INVALID_RESOLVE))
    }

    /// `resolve-session` and `open-session`.
    pub(super) async fn resolve_session(&self, exchange: &mut Exchange, is_open: bool) -> Answer {
        let Some(agent) = &self.options.agent else { return Answer::no_route() };
        let request = match self.resolve_body(exchange, |body| resolve_request(body, is_open)).await {
            Ok(request) => request,
            Err(refusal) => return refusal,
        };
        let Ok(board) = self.snapshot.load(false).await else { return Answer::error(500, NO_REFERENCE) };
        let work = if is_open { agent.open_session(request, board) } else { agent.resolve_session(request, board) };
        reference_answer(work.await)
    }

    pub(super) async fn resolve_bound(&self, exchange: &mut Exchange) -> Answer {
        let Some(agent) = &self.options.agent else { return Answer::no_route() };
        let request = match self.resolve_body(exchange, bound_request).await {
            Ok(request) => request,
            Err(refusal) => return refusal,
        };
        let Ok(board) = self.snapshot.load(false).await else { return Answer::error(500, NO_REFERENCE) };
        reference_answer(agent.resolve_bound(request, board).await)
    }

    pub(super) async fn list_references(&self, exchange: &mut Exchange) -> Answer {
        let Some(agent) = &self.options.agent else { return Answer::no_route() };
        let request = match self.resolve_body(exchange, list_request).await {
            Ok(request) => request,
            Err(refusal) => return refusal,
        };
        let Ok(board) = self.snapshot.load(false).await else { return Answer::error(500, NO_REFERENCE) };
        reference_answer(agent.list_references(request, board).await)
    }
}

fn reference_answer(reply: Result<Lossless, HttpError>) -> Answer {
    match reply {
        Ok(reply) => Answer::lossless(200, &reply),
        Err(_) => Answer::error(500, NO_REFERENCE),
    }
}

fn request_error(error: &HttpError) -> Answer {
    match error.status_code {
        400 | 503 => Answer::error(error.status_code, &error.message),
        _ => Answer::error(500, "Cannot hold the question."),
    }
}
