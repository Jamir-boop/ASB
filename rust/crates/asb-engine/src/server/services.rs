//! What the server needs from the other parts of the engine. The engine gives each one as an option of `ServerOptions`; the parts that have the whole
//! function themselves implement the trait here.

use std::cell::{Ref, RefMut};
use std::io;
use std::rc::Rc;
use std::time::Duration;

use asb_core::activity::messages::ThreadFilter;
use asb_core::agy::request::{AnswerItem, Approval, Decision, KeyOutcome, Question};
use asb_core::hook_install::HookResult;
use asb_core::js::{Lossless, Units};
use asb_core::limits::MAX_CHAT_REPLY_BYTES;
use asb_core::machine_group::{object, text};
use asb_core::opener::OpenError;
use asb_core::phone_files::{ClaimedFile, PhoneFiles};
use asb_core::reader::LoadError;
use asb_core::row::{Row, key};
use asb_core::sources::{AppSource, SourceError};
use asb_core::usage::buckets::Period;
use asb_core::usage::ledger::ExportDocument;
use serde_json::Value;

use crate::HttpError;
use crate::activity::ActivityMessages;
use crate::coverage::Coverage;
use crate::gateway::{Gateway, PeerReply, Right};
use crate::group::{GroupError, GroupStatus, MachineGroup, PeerCall, PeerDevice};
use crate::open::{OpenRequest, Opened};
use crate::pending::Mark;
use crate::relay::checks::Outcome as SendOutcome;
use crate::relay::{RelayError, RelaySupervisor};
use crate::snapshot::SharedBoard;
use crate::targets::{Binding, CallerSkills, GroupMember};
use crate::usage::{LocalFuture, UsageBackup};
use crate::watchers::Watch;

/// The result of a function of the engine. The status and the text of an error go to the client only where the route says so.
pub type Outcome<T> = LocalFuture<Result<T, HttpError>>;

/// A row of a board for an action that changes it in place. Never hold `row` or `row_mut` over an `await`.
#[derive(Clone)]
pub struct BoardRow {
    pub board: SharedBoard,
    /// The place in `Board::threads`, which nobody sorts after the scan.
    index: usize,
}

impl BoardRow {
    pub fn find(board: &SharedBoard, id: &str) -> Option<Self> {
        let index = board.borrow().threads.iter().position(|row| row.text(key::ID) == id)?;
        Some(Self { board: board.clone(), index })
    }

    pub fn row(&self) -> Ref<'_, Row> {
        Ref::map(self.board.borrow(), |board| &board.threads[self.index])
    }

    pub fn row_mut(&self) -> RefMut<'_, Row> {
        RefMut::map(self.board.borrow_mut(), |board| &mut board.threads[self.index])
    }
}

/// What an action does with the pin of a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinChange {
    Pin,
    Unpin,
    Up,
    Down,
    /// Before the pin with this row ID, which can be empty.
    Before(String),
    After(String),
}

/// The marks of the user. Each one changes its row in place before its future ends, and goes to the file and the board sync.
pub trait RowActions {
    /// `now_ms` is the time of the request, from which a mute or a time in the drawer counts.
    fn mark(&self, row: BoardRow, mark: Mark, now_ms: i64) -> Outcome<()>;
    /// The new order of the pins.
    fn pin(&self, row: BoardRow, change: PinChange) -> Outcome<Vec<String>>;
    fn set_persistent_unread(&self, is_on: bool, board: SharedBoard) -> Outcome<()>;
}

/// Opens a row (`openThread`).
pub type OpenRow = Rc<dyn Fn(BoardRow, OpenRequest) -> LocalFuture<Result<Opened, OpenError>>>;

/// The app sources of Preferences > Profiles.
pub trait SourceActions {
    /// The report, with the counts of this board.
    fn list(&self, board: SharedBoard) -> Outcome<Lossless>;
    /// The new revision.
    fn update(&self, source: Lossless, expected_revision: Option<String>) -> LocalFuture<Result<String, SourceError>>;
    fn remove(&self, id: String, expected_revision: Option<String>) -> LocalFuture<Result<String, SourceError>>;
}

/// Preferences > Phone.
pub trait PhoneActions {
    fn status(&self) -> Outcome<Lossless>;
    fn update_settings(&self, value: Lossless) -> Outcome<Lossless>;
    fn update_device_permissions(&self, id: String, rights: Lossless) -> Outcome<Lossless>;
    fn revoke_device(&self, id: String) -> Outcome<Lossless>;
    fn create_pairing(&self) -> Outcome<Lossless>;
    /// `None`: the file routes do not exist.
    fn files(&self) -> Option<PhoneFiles>;
    /// Why this phone may not do it.
    fn device_denial(&self, id: &str, right: Right) -> Option<&'static str>;
}

impl PhoneActions for Gateway {
    fn status(&self) -> Outcome<Lossless> {
        let gateway = self.clone();
        Box::pin(async move { Ok(gateway.status().await?.to_json()) })
    }

    fn update_settings(&self, value: Lossless) -> Outcome<Lossless> {
        let gateway = self.clone();
        Box::pin(async move { Ok(gateway.update_settings(value).await?.to_json()) })
    }

    fn update_device_permissions(&self, id: String, rights: Lossless) -> Outcome<Lossless> {
        let gateway = self.clone();
        Box::pin(async move { Ok(gateway.update_device_permissions(&id, rights).await?.to_json()) })
    }

    fn revoke_device(&self, id: String) -> Outcome<Lossless> {
        let gateway = self.clone();
        Box::pin(async move { Ok(gateway.revoke_device(&id).await?.to_json()) })
    }

    fn create_pairing(&self) -> Outcome<Lossless> {
        let gateway = self.clone();
        Box::pin(async move {
            let link = gateway.create_pairing().await?;
            Ok(object([("uri", text(&link.uri)), ("expiresAtMs", Lossless::Number(link.expires_at_ms as f64))]))
        })
    }

    fn files(&self) -> Option<PhoneFiles> {
        Some(self.files().clone())
    }

    fn device_denial(&self, id: &str, right: Right) -> Option<&'static str> {
        self.device_denial(id, right)
    }
}

/// `claudeHookStatus`, `codexHookStatus`: the state of the hook in each profile.
pub type HookStatus = Rc<dyn Fn() -> LocalFuture<io::Result<Vec<HookResult>>>>;

/// A checked message for a session of another machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneMessage {
    pub message_id: String,
    pub text: Units,
    pub device: PeerDevice,
    pub files: Vec<ClaimedFile>,
    /// The board sends, and the member takes messages of boards.
    pub is_from_board: bool,
}

/// Preferences > Machines, and the calls to the sessions of other machines.
pub trait GroupActions {
    fn status(&self) -> LocalFuture<Result<GroupStatus, GroupError>>;
    fn invite(&self) -> LocalFuture<Result<Lossless, GroupError>>;
    fn join(&self, link: String, name: String) -> LocalFuture<Result<Lossless, GroupError>>;
    fn remove(&self, machine_id: String) -> LocalFuture<Result<Lossless, GroupError>>;
    fn leave(&self) -> LocalFuture<Result<Lossless, GroupError>>;
    /// The keys of the request, which can be another key: see `routes-control.md` RTC-285.
    fn set_settings(&self, change: Vec<(String, bool)>) -> LocalFuture<Result<Lossless, GroupError>>;
    fn update(&self, machine_id: String) -> LocalFuture<Result<Lossless, GroupError>>;
    /// A phone of another machine can take a request now.
    fn member_phone_ready(&self, is_question: bool, was_seen: bool) -> bool;
    /// Sends an answer to the machine of the row; the device only for a next-step card.
    fn answer_member(&self, row: Row, answer: Lossless, device: Option<PeerDevice>) -> LocalFuture<PeerReply>;
    fn send_phone_message(&self, row: Row, message: PhoneMessage) -> LocalFuture<PeerReply>;
    /// A chat route of an online member, within 10 s; `None` for no reply.
    fn fetch_chat(&self, machine_id: String, path: String) -> LocalFuture<Option<PeerReply>>;
    /// The member has older chat pages.
    fn chat_older(&self, machine_id: &str) -> bool;
    /// The chat of the member can have tool items.
    fn phone_tools(&self, machine_id: &str) -> bool;
}

impl GroupActions for MachineGroup {
    fn status(&self) -> LocalFuture<Result<GroupStatus, GroupError>> {
        let group = self.clone();
        Box::pin(async move { Ok(group.status().await?) })
    }

    fn invite(&self) -> LocalFuture<Result<Lossless, GroupError>> {
        let group = self.clone();
        Box::pin(async move { Ok(group.invite().await?.to_json()) })
    }

    fn join(&self, link: String, name: String) -> LocalFuture<Result<Lossless, GroupError>> {
        let group = self.clone();
        Box::pin(async move {
            let id = group.join_group(&link, &name).await?;
            Ok(object([("joined", Lossless::Bool(true)), ("groupId", text(&id))]))
        })
    }

    fn remove(&self, machine_id: String) -> LocalFuture<Result<Lossless, GroupError>> {
        let group = self.clone();
        Box::pin(async move { Ok(group.remove(&machine_id).await?.json) })
    }

    fn leave(&self) -> LocalFuture<Result<Lossless, GroupError>> {
        let group = self.clone();
        Box::pin(async move {
            group.leave_group().await?;
            Ok(object([("left", Lossless::Bool(true))]))
        })
    }

    fn set_settings(&self, change: Vec<(String, bool)>) -> LocalFuture<Result<Lossless, GroupError>> {
        let group = self.clone();
        Box::pin(async move { Ok(group.set_settings(change).await?.json) })
    }

    fn update(&self, machine_id: String) -> LocalFuture<Result<Lossless, GroupError>> {
        let group = self.clone();
        Box::pin(async move { Ok(group.update(&machine_id).await?.json) })
    }

    fn member_phone_ready(&self, is_question: bool, was_seen: bool) -> bool {
        self.member_phone_ready(is_question, was_seen)
    }

    fn answer_member(&self, row: Row, answer: Lossless, device: Option<PeerDevice>) -> LocalFuture<PeerReply> {
        let group = self.clone();
        Box::pin(async move { group.answer_member(&row, answer, device).await })
    }

    fn send_phone_message(&self, row: Row, message: PhoneMessage) -> LocalFuture<PeerReply> {
        let group = self.clone();
        let PhoneMessage { message_id, text, device, files, is_from_board } = message;
        Box::pin(async move { group.send_phone_message(&row, &message_id, text, device, files, is_from_board).await })
    }

    fn fetch_chat(&self, machine_id: String, path: String) -> LocalFuture<Option<PeerReply>> {
        let group = self.clone();
        let limits = |call| PeerCall { timeout: Duration::from_secs(10), max_bytes: MAX_CHAT_REPLY_BYTES, ..call };
        Box::pin(async move {
            let reply = group.fetch_from(&machine_id, &path, limits).await.ok()?;
            Some(PeerReply { status: reply.status, body: reply.body })
        })
    }

    fn chat_older(&self, machine_id: &str) -> bool {
        self.chat_older(machine_id)
    }

    fn phone_tools(&self, machine_id: &str) -> bool {
        self.phone_tools(machine_id)
    }
}

/// Takes the message ID and the reason of a phone message that an agent dropped.
pub type OnPhoneDrop = Box<dyn FnOnce(&str, &Units)>;

/// The routes of the message relay.
pub trait RelayActions {
    fn homes(&self, sources: Vec<AppSource>) -> Outcome<Lossless>;
    fn remote_peers(&self) -> Lossless;
    fn send_receipt(&self, body: Lossless, on_phone_drop: OnPhoneDrop) -> LocalFuture<PeerReply>;
    fn send(&self, body: Lossless) -> LocalFuture<PeerReply>;
    /// For `GET /api/group`.
    fn status(&self) -> Lossless;
    fn is_running(&self) -> bool;
    /// One bound write: the target, the sender, the message, and its text as native input.
    fn deliver_bound_phone(
        &self,
        binding: Binding,
        sender: Lossless,
        message: Lossless,
        phone_input: Units,
    ) -> LocalFuture<Result<SendOutcome, RelayError>>;
}

impl RelayActions for RelaySupervisor {
    fn homes(&self, sources: Vec<AppSource>) -> Outcome<Lossless> {
        let relay = self.clone();
        Box::pin(async move { relay.homes(sources).await })
    }

    fn remote_peers(&self) -> Lossless {
        self.remote_peers()
    }

    fn send_receipt(&self, body: Lossless, on_phone_drop: OnPhoneDrop) -> LocalFuture<PeerReply> {
        self.send_receipt(body, on_phone_drop)
    }

    fn send(&self, body: Lossless) -> LocalFuture<PeerReply> {
        self.send(body)
    }

    fn status(&self) -> Lossless {
        self.status().to_json()
    }

    fn is_running(&self) -> bool {
        self.is_running()
    }

    fn deliver_bound_phone(
        &self,
        binding: Binding,
        sender: Lossless,
        message: Lossless,
        phone_input: Units,
    ) -> LocalFuture<Result<SendOutcome, RelayError>> {
        self.deliver_bound_phone(binding, sender, message, Some(phone_input.into()))
    }
}

/// The check and the install of ASB Bridge.
pub trait BridgeActions {
    fn status(&self, is_forced: bool) -> Outcome<Lossless>;
    fn install(&self, body: Lossless) -> LocalFuture<io::Result<PeerReply>>;
}

impl BridgeActions for Coverage {
    fn status(&self, is_forced: bool) -> Outcome<Lossless> {
        let coverage = self.clone();
        Box::pin(async move { Ok(coverage.status(is_forced).await) })
    }

    fn install(&self, body: Lossless) -> LocalFuture<io::Result<PeerReply>> {
        self.install(&body)
    }
}

/// The Messages window.
pub trait MessageActions {
    fn report(&self, period: Period, with_labels: bool) -> LocalFuture<Result<Value, LoadError>>;
    /// `None`: the span of the filter is not in the period.
    fn thread(
        &self,
        period: Period,
        filter: ThreadFilter,
        limit: usize,
    ) -> LocalFuture<Result<Option<Value>, LoadError>>;
}

impl MessageActions for Rc<ActivityMessages> {
    fn report(&self, period: Period, with_labels: bool) -> LocalFuture<Result<Value, LoadError>> {
        let messages = self.clone();
        Box::pin(async move { ActivityMessages::report(&messages, period, with_labels).await })
    }

    fn thread(
        &self,
        period: Period,
        filter: ThreadFilter,
        limit: usize,
    ) -> LocalFuture<Result<Option<Value>, LoadError>> {
        let messages = self.clone();
        Box::pin(async move { ActivityMessages::thread(&messages, period, filter, limit).await })
    }
}

/// The Usage window: `UsageService` with the replies of the members and the titles of the rows.
pub trait UsageActions {
    fn report(&self, period: Period) -> Outcome<Value>;
    fn export_all(&self) -> Outcome<ExportDocument>;
    fn import_all(&self, document: Value) -> Outcome<Value>;
}

/// The daily usage backups.
pub trait BackupActions {
    fn status(&self) -> Outcome<Value>;
    fn save_settings(&self, body: Value) -> Outcome<Value>;
    fn run_now(&self) -> Outcome<Value>;
}

impl BackupActions for UsageBackup {
    fn status(&self) -> Outcome<Value> {
        let backup = self.clone();
        Box::pin(async move { Ok(backup.status().await) })
    }

    fn save_settings(&self, body: Value) -> Outcome<Value> {
        let backup = self.clone();
        Box::pin(async move { backup.save_settings(&body).await })
    }

    fn run_now(&self) -> Outcome<Value> {
        let backup = self.clone();
        Box::pin(async move { backup.run_now().await })
    }
}

/// The sending task of an exact send: its runtime session ID and its absolute config folder. `targets::Caller` borrows both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskCaller {
    pub runtime_session_id: String,
    pub config_dir: String,
}

/// `resolve-session` and `open-session`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveRequest {
    pub reference: String,
    pub source_id: Option<String>,
    pub config_dir: Option<String>,
}

/// `resolve-bound`
#[derive(Clone, Debug)]
pub struct BoundRequest {
    pub reference: String,
    pub caller: TaskCaller,
    pub message_id: String,
    pub remaining_ms: f64,
    pub skills: CallerSkills,
}

/// `list-references`
#[derive(Clone, Debug)]
pub struct ListRequest {
    pub caller: TaskCaller,
    pub skills: CallerSkills,
    pub is_compact: bool,
}

/// `send-member`
#[derive(Clone, Debug, PartialEq)]
pub struct MemberSend {
    pub reference: String,
    pub caller: TaskCaller,
    /// `prompting`, `bypass`, or `unknown`.
    pub mode: String,
    /// Not checked here.
    pub message: Lossless,
    /// What is left after the read of the body and the wait for the board.
    pub remaining_ms: f64,
}

/// The routes of ASB Bridge and `asb agent`. Each function gets the cached board.
pub trait AgentActions {
    fn resolve_session(&self, request: ResolveRequest, board: SharedBoard) -> Outcome<Lossless>;
    fn open_session(&self, request: ResolveRequest, board: SharedBoard) -> Outcome<Lossless>;
    fn resolve_bound(&self, request: BoundRequest, board: SharedBoard) -> Outcome<Lossless>;
    fn list_references(&self, request: ListRequest, board: SharedBoard) -> Outcome<Lossless>;
    fn send_member(&self, request: MemberSend, board: SharedBoard) -> Outcome<Lossless>;
}

/// The machines of the top bar: this one first.
pub type PanelMachines = Rc<dyn Fn() -> Outcome<Vec<GroupMember>>>;

/// Watches the screen of agy for the dialog of an approval: the request ID, the session key, and the approval. The watch ends when the value goes away.
pub type WatchAgy = Rc<dyn Fn(&str, &str, &Lossless) -> Option<Watch>>;

/// One bind of a local row for a phone message or a next-step answer (`bindMemberTarget`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowBind {
    /// Empty for a row without one.
    pub reference: String,
    pub message_id: String,
    pub remaining_ms: i64,
}

/// Why a row has no live target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BindRefusal {
    /// Empty for a fault.
    pub code: &'static str,
    /// The reason of `wake-refused`, for the user.
    pub message: Option<String>,
}

/// Proves the live target of a row now. It can wake a closed session.
pub type BindRow = Rc<dyn Fn(RowBind) -> LocalFuture<Result<Binding, BindRefusal>>>;

/// What ASB types into agy or mcode.
#[derive(Clone, Debug, PartialEq)]
pub enum TypedAnswer {
    Items(Vec<Question>, Vec<AnswerItem>),
    Decision(Approval, Decision),
}

/// Types a checked answer into the terminal of an agy or mcode row. The last value is the time of the request.
pub type TypeAnswer = Rc<dyn Fn(Row, TypedAnswer, i64) -> LocalFuture<io::Result<KeyOutcome>>>;
