//! The open questions and approvals that an agent client holds for the phone (`createClaudeQuestions` of `src/claude-questions.mjs`). One store for
//! every app: an open record is for one app, session, and kind. Memory only.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;
use std::rc::{Rc, Weak};
use std::time::Duration;

use asb_core::process::random_hex;
use asb_core::requests::{
    CODEX_FIRST_MS, MAX_WAIT_MS, PROVIDERS, PhoneAnswers, PhoneApproval, PhoneDecision, PhoneQuestion, RequestKind,
    checked_approval, checked_questions,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::HttpError;
use crate::usage::Clock;

const MAX_OPEN: usize = 128;
const UNSEEN_GRACE_MS: i64 = 30_000;
const WAIT_GAP_MS: i64 = 60_000;
const KEEP_ENDED_MS: i64 = 60_000;
/// A PC "No" kills the Claude hook client with no message: its held wait closes the socket and no next poll comes.
pub const SOCKET_GRACE: Duration = Duration::from_secs(5);

/// The hooks of these apps open a request and never wait on it: the app state closes it, not the wait gap.
fn never_waits(provider: &str) -> bool {
    matches!(provider, "antigravity" | "mcode")
}

#[derive(Clone, Debug, PartialEq)]
pub enum RequestContent {
    Questions(Vec<PhoneQuestion>),
    Approval(PhoneApproval),
}

/// One request, which stays the same from its open to its end.
#[derive(Debug)]
pub struct OpenRequest {
    pub request_id: String,
    pub provider: String,
    pub session_key: String,
    pub content: RequestContent,
    pub created_at_ms: i64,
    /// Only an agy approval has it from the start: `false` until its dialog is on the screen.
    is_on_screen: Cell<Option<bool>>,
}

impl OpenRequest {
    pub fn kind(&self) -> RequestKind {
        match self.content {
            RequestContent::Questions(_) => RequestKind::Question,
            RequestContent::Approval(_) => RequestKind::Approval,
        }
    }

    pub fn is_on_screen(&self) -> bool {
        self.is_on_screen.get() == Some(true)
    }

    fn is_agy_approval(&self) -> bool {
        self.provider == "antigravity" && self.kind() == RequestKind::Approval
    }

    fn is_for(&self, provider: &str, session_key: &str, kind: RequestKind) -> bool {
        self.provider == provider && self.session_key == session_key && self.kind() == kind
    }
}

/// The checked question answer or approval decision.
#[derive(Clone, Debug, PartialEq)]
pub enum RequestAnswer {
    Answers(PhoneAnswers),
    Decision(PhoneDecision),
}

/// What a wait gives.
#[derive(Clone, Debug, PartialEq)]
pub enum WaitReply {
    Open,
    Closed,
    Answered(RequestAnswer),
}

impl WaitReply {
    /// `{ state, ...answer }`
    pub fn to_json(&self) -> Value {
        let (state, answer) = match self {
            Self::Open => ("open", None),
            Self::Closed => ("closed", None),
            Self::Answered(RequestAnswer::Answers(answers)) => ("answered", Some(answers.to_json())),
            Self::Answered(RequestAnswer::Decision(decision)) => ("answered", Some(decision.to_json())),
        };
        let mut reply = json!({ "state": state });
        if let (Value::Object(reply), Some(Value::Object(answer))) =
            (&mut reply, answer.map(|answer| answer.to_value()))
        {
            reply.extend(answer);
        }
        reply
    }
}

struct Waiter {
    number: u64,
    caller: oneshot::Sender<WaitReply>,
}

struct Record {
    request: Rc<OpenRequest>,
    last_wait_at_ms: i64,
    was_pending: bool,
    was_replaced: bool,
    deadline_at_ms: Option<i64>,
    /// The reply and the time of the end; `None` while the request is open.
    end: Option<(WaitReply, i64)>,
    waiters: Vec<Waiter>,
    socket_timer: Option<JoinSet<()>>,
    deadline_timer: Option<JoinSet<()>>,
}

impl Record {
    fn is_past_deadline(&self, now_ms: i64) -> bool {
        self.deadline_at_ms.is_some_and(|deadline| now_ms >= deadline)
    }
}

type Listener = Rc<dyn Fn()>;

struct Store {
    now: Clock,
    socket_grace: Duration,
    records: RefCell<Vec<Record>>,
    listeners: RefCell<Vec<(u64, Listener)>>,
    next_number: Cell<u64>,
}

/// A clone is the same store.
#[derive(Clone)]
pub struct RequestStore(Rc<Store>);

/// `setTimeout`: it ends with this value.
pub(crate) fn timer(delay: Duration, run: impl FnOnce() + 'static) -> JoinSet<()> {
    let mut task = JoinSet::new();
    task.spawn_local(async move {
        tokio::time::sleep(delay).await;
        run();
    });
    task
}

fn milliseconds(ms: i64) -> Duration {
    Duration::from_millis(ms.try_into().unwrap_or_default())
}

/// The held wait of one client. When it goes away without a reply, the client closed its socket.
struct HeldWait {
    store: Weak<Store>,
    request_id: String,
    number: u64,
}

impl HeldWait {
    /// `false` when the wait already has its reply.
    fn settle(&self) -> bool {
        let Some(store) = self.store.upgrade() else { return false };
        let mut records = store.records.borrow_mut();
        let Some(record) = records.iter_mut().find(|record| record.request.request_id == self.request_id) else {
            return false;
        };
        let count = record.waiters.len();
        record.waiters.retain(|waiter| waiter.number != self.number);
        record.waiters.len() != count
    }
}

impl Drop for HeldWait {
    fn drop(&mut self) {
        if self.settle()
            && let Some(store) = self.store.upgrade()
        {
            RequestStore(store).start_socket_timer(&self.request_id);
        }
    }
}

/// Ends a listener.
pub struct Subscription {
    store: Weak<Store>,
    number: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(store) = self.store.upgrade() {
            store.listeners.borrow_mut().retain(|(number, _)| *number != self.number);
        }
    }
}

impl RequestStore {
    /// `socket_grace` is `SOCKET_GRACE`, apart from tests.
    pub fn new(now: Clock, socket_grace: Duration) -> Self {
        Self(Rc::new(Store {
            now,
            socket_grace,
            records: RefCell::default(),
            listeners: RefCell::default(),
            next_number: Cell::default(),
        }))
    }

    fn now(&self) -> i64 {
        (self.0.now)()
    }

    fn next_number(&self) -> u64 {
        self.0.next_number.replace(self.0.next_number.get() + 1)
    }

    /// Calls `listener` for each change of a Codex request and of an agy approval on the screen.
    pub fn on_change(&self, listener: impl Fn() + 'static) -> Subscription {
        let number = self.next_number();
        self.0.listeners.borrow_mut().push((number, Rc::new(listener)));
        Subscription { store: Rc::downgrade(&self.0), number }
    }

    fn changed(&self, request: &OpenRequest) {
        if request.provider == "codex" || (request.is_agy_approval() && request.is_on_screen()) {
            // A listener can use the store.
            let listeners: Vec<Listener> =
                self.0.listeners.borrow().iter().map(|(_, listener)| listener.clone()).collect();
            for listener in listeners {
                listener();
            }
        }
    }

    /// Runs `work` with the record; `None` for an ID that the store does not have.
    fn with<T>(&self, request_id: &str, work: impl FnOnce(&mut Record) -> T) -> Option<T> {
        let mut records = self.0.records.borrow_mut();
        records.iter_mut().find(|record| record.request.request_id == request_id).map(work)
    }

    fn end(&self, request_id: &str, reply: WaitReply) {
        let now_ms = self.now();
        let ended = self.with(request_id, |record| {
            record.end = Some((reply.clone(), now_ms));
            record.socket_timer = None;
            record.deadline_timer = None;
            (record.request.clone(), std::mem::take(&mut record.waiters))
        });
        let Some((request, waiters)) = ended else { return };
        for waiter in waiters {
            // A client that went away takes nothing.
            let _ = waiter.caller.send(reply.clone());
        }
        self.changed(&request);
    }

    fn prune(&self) {
        let now_ms = self.now();
        let is_kept = |record: &Record| record.end.as_ref().is_none_or(|(_, at_ms)| now_ms - at_ms < KEEP_ENDED_MS);
        self.0.records.borrow_mut().retain(is_kept);
    }

    /// A request past its deadline ends here.
    fn is_open(&self, request_id: &str) -> bool {
        let now_ms = self.now();
        let state = self.with(request_id, |record| (record.end.is_none(), record.is_past_deadline(now_ms)));
        if state == Some((true, true)) {
            self.end(request_id, WaitReply::Closed);
        }
        state == Some((true, false))
    }

    fn open_list(&self) -> Vec<Rc<OpenRequest>> {
        let is_open = |record: &&Record| record.end.is_none();
        let mut open: Vec<_> =
            self.0.records.borrow().iter().filter(is_open).map(|record| record.request.clone()).collect();
        open.retain(|request| self.is_open(&request.request_id));
        open
    }

    /// Check admission of an approval without opening or closing any request.
    pub fn can_open(&self, provider: &str, session_key: &str) -> bool {
        let now_ms = self.now();
        let records = self.0.records.borrow();
        let mut open = records.iter().filter(|record| record.end.is_none() && !record.is_past_deadline(now_ms));
        open.clone().count() < MAX_OPEN
            || open.any(|record| record.request.is_for(provider, session_key, RequestKind::Approval))
    }

    /// Opens a request of `questions` or `approval` and gives its ID. It replaces only the open one of its own session and kind.
    pub fn open(
        &self,
        provider: &str,
        session_key: &str,
        questions: Option<&Value>,
        approval: Option<&Value>,
    ) -> Result<String, HttpError> {
        self.prune();
        let fail = |status_code, message: &str| HttpError::new(status_code, message).exposed();
        if !PROVIDERS.contains(&provider) || session_key.is_empty() {
            return Err(fail(400, "Invalid request."));
        }
        let content = match approval {
            None => questions
                .and_then(|questions| checked_questions(&questions.clone().into()))
                .map(RequestContent::Questions),
            Some(approval) => {
                let approval = questions.is_none().then(|| checked_approval(&approval.clone().into())).flatten();
                approval.map(RequestContent::Approval)
            }
        };
        let invalid = if approval.is_none() { "Invalid question." } else { "Invalid approval." };
        let content = content.ok_or_else(|| fail(400, invalid))?;
        let kind = if approval.is_none() { RequestKind::Question } else { RequestKind::Approval };
        let open = self.open_list();
        let is_same = |request: &&Rc<OpenRequest>| request.is_for(provider, session_key, kind);
        if open.len() >= MAX_OPEN && !open.iter().any(|request| is_same(&request)) {
            return Err(fail(503, "Too many open questions."));
        }
        for request in open.iter().filter(is_same) {
            self.with(&request.request_id, |record| record.was_replaced = true);
            self.end(&request.request_id, WaitReply::Closed);
        }
        let now_ms = self.now();
        let is_approval = kind == RequestKind::Approval;
        let request = Rc::new(OpenRequest {
            request_id: random_hex(16),
            provider: provider.to_owned(),
            session_key: session_key.to_owned(),
            content,
            created_at_ms: now_ms,
            is_on_screen: Cell::new((provider == "antigravity" && is_approval).then_some(false)),
        });
        self.0.records.borrow_mut().push(Record {
            request: request.clone(),
            last_wait_at_ms: now_ms,
            was_pending: false,
            was_replaced: false,
            deadline_at_ms: None,
            end: None,
            waiters: Vec::new(),
            socket_timer: None,
            deadline_timer: None,
        });
        self.changed(&request);
        Ok(request.request_id.clone())
    }

    /// Codex shows no dialog while its hook runs, and the hook gives up after 30 s: its card closes before that, so no answer is lost.
    pub fn close_before_codex_hook_ends(&self, request_id: &str) {
        let (store, id) = (Rc::downgrade(&self.0), request_id.to_owned());
        let close = move || {
            if let Some(store) = store.upgrade() {
                Self(store).end(&id, WaitReply::Closed);
            }
        };
        self.with(request_id, |record| {
            record.deadline_at_ms = Some(record.request.created_at_ms + CODEX_FIRST_MS);
            record.deadline_timer = Some(timer(milliseconds(CODEX_FIRST_MS), close));
        });
    }

    /// Holds a client until the request ends, at most `max_ms`. `gone` ends when the client closed its socket: the wait then ends early, and with no next
    /// wait in the grace time the request closes. A wait that is dropped counts as such a client. The wait counts from this call, not from the first poll of
    /// its result. `None` is an unknown request.
    pub fn wait<Gone: Future<Output = ()>>(
        &self,
        request_id: &str,
        max_ms: i64,
        gone: Gone,
    ) -> Option<impl Future<Output = WaitReply> + use<Gone>> {
        self.prune();
        let now_ms = self.now();
        self.with(request_id, |record| {
            record.last_wait_at_ms = now_ms;
            record.socket_timer = None;
        })?;
        let number = self.next_number();
        let (caller, reply) = oneshot::channel();
        self.is_open(request_id);
        let ended = self.with(request_id, |record| match &record.end {
            Some((reply, _)) => Some(reply.clone()),
            None => {
                record.waiters.push(Waiter { number, caller });
                None
            }
        })?;
        let held = HeldWait { store: Rc::downgrade(&self.0), request_id: request_id.to_owned(), number };
        let limit = tokio::time::sleep(milliseconds(max_ms.clamp(0, MAX_WAIT_MS)));
        Some(async move {
            if let Some(reply) = ended {
                return reply;
            }
            tokio::select! {
                biased;
                // It has no value when the store went away.
                reply = reply => return reply.unwrap_or(WaitReply::Closed),
                () = gone => {}
                () = limit => { held.settle(); }
            }
            WaitReply::Open
        })
    }

    /// Closes the request when no client waits again in the grace time.
    fn start_socket_timer(&self, request_id: &str) {
        let (store, id) = (Rc::downgrade(&self.0), request_id.to_owned());
        let close = move || {
            let Some(store) = store.upgrade().map(Self) else { return };
            if store.with(&id, |record| record.end.is_none() && record.waiters.is_empty()) == Some(true) {
                store.end(&id, WaitReply::Closed);
            }
        };
        let grace = self.0.socket_grace;
        self.with(request_id, |record| {
            if !never_waits(&record.request.provider) && record.end.is_none() && record.waiters.is_empty() {
                record.socket_timer = Some(timer(grace, close));
            }
        });
    }

    /// `false` when the request is no longer open.
    pub fn answer(&self, request_id: &str, answer: RequestAnswer) -> bool {
        self.prune();
        let is_open = self.is_open(request_id);
        if is_open {
            self.end(request_id, WaitReply::Answered(answer));
        }
        is_open
    }

    pub fn close(&self, request_id: &str) {
        if self.with(request_id, |record| record.end.is_none()) == Some(true) {
            self.end(request_id, WaitReply::Closed);
        }
        self.prune();
    }

    /// Closes the requests of `kind`; with no kind, all.
    pub fn close_all(&self, kind: Option<RequestKind>) {
        self.close_where(|request, _| kind.is_none_or(|kind| request.kind() == kind));
    }

    /// Ends each open request for which `is_over` gives true.
    fn close_where(&self, is_over: impl Fn(&OpenRequest, &mut Record) -> bool) {
        for request in self.open_list() {
            if self.with(&request.request_id, |record| is_over(&request, record)) == Some(true) {
                self.end(&request.request_id, WaitReply::Closed);
            }
        }
        self.prune();
    }

    /// `true` when this changed something.
    pub fn set_on_screen(&self, request_id: &str, is_on_screen: bool) -> bool {
        if !self.is_open(request_id) {
            return false;
        }
        let Some(request) = self.with(request_id, |record| record.request.clone()) else { return false };
        if request.is_on_screen.replace(Some(is_on_screen)) == Some(is_on_screen) {
            return false;
        }
        self.changed(&request);
        true
    }

    /// The open request of a session; with `kind`, only of that kind. An agy approval counts only while its dialog is on the screen.
    pub fn for_session(&self, provider: &str, session_key: &str, kind: Option<RequestKind>) -> Option<Rc<OpenRequest>> {
        self.prune();
        self.open_list().into_iter().find(|request| {
            let is_wanted = request.is_for(provider, session_key, kind.unwrap_or(request.kind()));
            is_wanted && (!request.is_agy_approval() || request.is_on_screen())
        })
    }

    /// True for a kept request that a newer request of its session and kind closed (kept 60 s, as every ended one).
    pub fn was_replaced(&self, request_id: &str) -> bool {
        self.prune();
        self.with(request_id, |record| record.was_replaced) == Some(true)
    }

    pub fn open_requests(&self) -> Vec<Rc<OpenRequest>> {
        self.prune();
        self.open_list()
    }

    pub fn has_requests(&self) -> bool {
        self.prune();
        !self.0.records.borrow().is_empty()
    }

    /// Closes what the PC answered. `pending_sessions`: the session keys of `provider` whose app shows a pending request of `kind` now. `unknown_sessions`:
    /// the session keys whose app state cannot show it now; their requests stay as they are.
    pub fn reconcile(
        &self,
        provider: &str,
        kind: RequestKind,
        pending_sessions: &HashSet<&str>,
        unknown_sessions: &HashSet<&str>,
    ) {
        let now_ms = self.now();
        self.close_where(|request, record| {
            let session_key = request.session_key.as_str();
            if request.provider != provider || request.kind() != kind {
                return false;
            }
            if pending_sessions.contains(session_key) {
                record.was_pending = true;
                return false;
            }
            let is_old = now_ms - request.created_at_ms > UNSEEN_GRACE_MS;
            !unknown_sessions.contains(session_key) && (record.was_pending || is_old)
        });
    }

    /// Closes the requests whose client did not wait for 60 s.
    pub fn sweep(&self) {
        let now_ms = self.now();
        self.close_where(|request, record| {
            !never_waits(&request.provider) && now_ms - record.last_wait_at_ms > WAIT_GAP_MS
        });
    }
}
