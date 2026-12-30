//! Shared queue, Stop mailbox, kitty typing, and Windows console delivery host for agy and MiniMax Code.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write as _};
use std::rc::Rc;
use std::time::Duration;

use asb_core::agy::mailbox::{
    AGY_MAILBOX_TTL_MS, private_agy_mailbox, read_agy_mailbox_file, safe_agy_text, typed_agy_text,
};
use asb_core::agy::records::{AgyRecord, AgyState};
use asb_core::focus::{KittyTarget, is_kitty_listen_on};
use asb_core::folder::read_dir_sorted;
use asb_core::js::{self, Lossless, Units};
use asb_core::kitty_paste::{collapse, typed_as_one};
use asb_core::mcode::console::{HelperOutcome, mcode_console_text};
use asb_core::path::join;
use asb_core::process::random_uuid;
use asb_core::runtime_text::{read_text, remove_file, uninterrupted};
use asb_core::safe_file::{TemporaryFile, set_file_time};
use indexmap::IndexMap;
use serde_json::json;
use tokio::time::{sleep, timeout};

use crate::delivery::DeliveryRefused;
use crate::host::{
    AgyQueue, Delivered, Delivery, DeliveryError, Host, Input, Inputs, LatestInput, LocalFuture, Runtime,
    WithdrawnInput,
};
use crate::peer::{NameBase, bridge_name_base};
use crate::platform::exec_file;
use crate::terminal_host::screen::{PromptLayout, Provider, file_list_open, prompt_layout, same_above_tail};

pub const AGY_QUEUE_MAX_MS: f64 = 24.0 * 60.0 * 60_000.0;
pub const PROOF_MS: f64 = 5_000.0;
pub const CLAIM_MS: f64 = 10_000.0;
pub const TYPE_SETTLE_MS: f64 = 30_000.0;
pub const CONSOLE_RETRY_MS: f64 = 10_000.0;

const KITTY_MAX_BUFFER: usize = 512 * 1024;

pub const AGY_RECEIVER_ERROR: &str =
    "This agy conversation has no active ASB receiver or another receiver already registered it.";
pub const MCODE_RECEIVER_ERROR: &str =
    "This MiniMax Code session has no active ASB receiver or another receiver already registered it.";

/// Reasons an unread input is withdrawn so the sender receives a specific drop reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WithdrawnReason {
    AgyNotAtStop,
    ExpiredInMailbox,
    PasteUnverified,
    ReceiverClosed,
}

impl WithdrawnReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AgyNotAtStop => "agy-not-at-stop",
            Self::ExpiredInMailbox => "expired-in-mailbox",
            Self::PasteUnverified => "paste-unverified",
            Self::ReceiverClosed => "receiver-closed",
        }
    }
}

/// Maps a hook record to the Bridge runtime status (`unknown`, `busy`, or `idle`; mode is always `unknown`).
pub fn agy_runtime(record: Option<&AgyRecord>) -> Runtime {
    let status = match record {
        None => "unknown",
        Some(r) if r.background || matches!(r.state, AgyState::Working | AgyState::Question) => "busy",
        Some(_) => "idle",
    };
    Runtime::new(status, "unknown")
}

fn old_enough(record: Option<&AgyRecord>, now: f64) -> bool {
    record.is_some_and(|r| {
        matches!(r.event.as_deref(), Some("Stop" | "SessionStart"))
            && agy_runtime(Some(r)).status == "idle"
            && now - r.state_at_ms >= 1000.0
    })
}

fn same_event(a: &AgyRecord, b: Option<&AgyRecord>) -> bool {
    b.is_some_and(|r| a.event == r.event && a.state_at_ms == r.state_at_ms)
}

fn same_target(a: &AgyRecord, b: Option<&AgyRecord>) -> bool {
    b.is_some_and(|r| {
        a.kitty_pid == r.kitty_pid && a.kitty_window_id == r.kitty_window_id && a.kitty_listen_on == r.kitty_listen_on
    })
}

fn proof(record: Option<&AgyRecord>, after: f64) -> bool {
    record.is_some_and(|r| {
        r.event.as_deref() == Some("PreInvocation") && r.state_at_ms > after && r.state_at_ms <= after + PROOF_MS
    })
}

fn kitty_session(record: Option<&AgyRecord>) -> bool {
    record
        .is_some_and(|r| r.kitty_listen_on.as_deref().is_some_and(|l| l.starts_with("unix:/") && is_kitty_listen_on(l)))
}

/// Deletes `<id>.msg`, `<id>.taken`, `<id>.continued`, and `<id>.msg.*` inside a private 0700 mailbox directory.
pub fn clean_agy_mailbox(dir: Option<&str>, id: &str) {
    let Some(dir) = dir.filter(|d| private_agy_mailbox(d)) else {
        return;
    };
    let Ok(names) = read_dir_sorted(dir) else {
        return;
    };
    let msg = format!("{id}.msg");
    let taken = format!("{id}.taken");
    let continued = format!("{id}.continued");
    let prefix = format!("{id}.msg.");
    for name in names {
        if name == msg || name == taken || name == continued || name.starts_with(&prefix) {
            let _ = remove_file(join(&[dir, &name]));
        }
    }
}

/// Runs `kitty` with a time limit of 3 s, and without a text also with a limit of its output. A text goes over stdin, so kitty never parses Python
/// escapes in argv.
pub async fn kitty(args: &[String], input: Option<&str>) -> io::Result<String> {
    let max_buffer = if input.is_some() { usize::MAX } else { KITTY_MAX_BUFFER };
    exec_file("kitty".to_owned(), args.to_vec(), input.map(str::to_owned), max_buffer).await
}

pub type ReadRecordFn = Rc<dyn Fn() -> LocalFuture<'static, io::Result<Option<AgyRecord>>>>;
pub type FocusFn = Rc<dyn Fn(AgyRecord) -> LocalFuture<'static, Option<KittyTarget>>>;
pub type ExecFn = Rc<dyn Fn(Vec<String>, Option<String>) -> LocalFuture<'static, io::Result<String>>>;
pub type WaitFn = Rc<dyn Fn(u64) -> LocalFuture<'static, ()>>;
pub type NowFn = Rc<dyn Fn() -> f64>;
pub type ConsoleInputFn = Rc<dyn Fn(AgyRecord, String) -> LocalFuture<'static, io::Result<HelperOutcome>>>;

/// Injectable dependencies and identity for `TerminalHost`.
pub struct TerminalHostConfig {
    pub id: String,
    pub pid: u32,
    pub state_dir: Option<String>,
    pub mailbox: Option<String>,
    pub read: ReadRecordFn,
    pub kitty_delivery: bool,
    pub focus: FocusFn,
    pub exec: ExecFn,
    pub wait: WaitFn,
    pub now: NowFn,
    pub provider: Provider,
    pub console_input: Option<ConsoleInputFn>,
}

impl TerminalHostConfig {
    pub fn default_focus() -> FocusFn {
        Rc::new(|record: AgyRecord| Box::pin(async move { record.focus_target("/proc") }))
    }

    pub fn default_exec() -> ExecFn {
        Rc::new(|args: Vec<String>, input: Option<String>| {
            Box::pin(async move { kitty(&args, input.as_deref()).await })
        })
    }

    pub fn default_wait() -> WaitFn {
        Rc::new(|ms: u64| Box::pin(sleep(Duration::from_millis(ms))))
    }

    pub fn default_now() -> NowFn {
        Rc::new(|| js::now_ms() as f64)
    }
}

type CheckpointFn = Rc<dyn Fn(Option<i64>) -> io::Result<()>>;

struct Waiting {
    id: String,
    text: String,
    message: bool,
    created: f64,
    expires: f64,
    written_expires: f64,
    checkpoint: Option<CheckpointFn>,
    published: bool,
    typing_started: bool,
    gone_at: Option<f64>,
    taken_at: Option<f64>,
    returned_at: Option<f64>,
    retry_at: Option<f64>,
}

impl Waiting {
    fn set_checkpoint(&mut self, deadline: Option<f64>) -> io::Result<()> {
        if let Some(cb) = &self.checkpoint {
            cb(deadline.map(|v| v as i64))?;
        }
        self.written_expires = self.expires;
        Ok(())
    }
}

type WaitingCell = Rc<RefCell<Waiting>>;

#[derive(Clone, Copy)]
enum Outcome {
    Consumed,
    Lost,
    Withdrawn,
}

#[derive(Default)]
struct Results {
    consumed: Vec<Input>,
    lost: Vec<Input>,
    withdrawn: Vec<WithdrawnInput>,
}

struct HostInner {
    id: String,
    pid: u32,
    state_dir: Option<String>,
    mailbox: Option<String>,
    base: Option<String>,
    read: ReadRecordFn,
    kitty_delivery: bool,
    focus: FocusFn,
    exec: ExecFn,
    wait: WaitFn,
    now: NowFn,
    provider: Provider,
    console_input: Option<ConsoleInputFn>,
    waiting: RefCell<Vec<WaitingCell>>,
    results: RefCell<Results>,
    known: RefCell<HashSet<String>>,
    latest: RefCell<LatestInput>,
    last_invocation: Cell<f64>,
    closed: Cell<bool>,
    first_read: Cell<bool>,
}

/// Terminal host implementing `Host`, `poll`, and `close` for agy and MiniMax Code.
#[derive(Clone)]
pub struct TerminalHost(Rc<HostInner>);

impl TerminalHost {
    pub fn new(config: TerminalHostConfig) -> Self {
        let base = config.mailbox.as_deref().map(|dir| join(&[dir, &config.id]));
        Self(Rc::new(HostInner {
            id: config.id,
            pid: config.pid,
            state_dir: config.state_dir,
            mailbox: config.mailbox,
            base,
            read: config.read,
            kitty_delivery: config.kitty_delivery,
            focus: config.focus,
            exec: config.exec,
            wait: config.wait,
            now: config.now,
            provider: config.provider,
            console_input: config.console_input,
            waiting: RefCell::new(Vec::new()),
            results: RefCell::new(Results::default()),
            known: RefCell::new(HashSet::new()),
            latest: RefCell::new(LatestInput::None),
            last_invocation: Cell::new(0.0),
            closed: Cell::new(false),
            first_read: Cell::new(true),
        }))
    }

    fn now(&self) -> f64 {
        (self.0.now)()
    }

    fn settle(&self, item: &WaitingCell, outcome: Outcome, reason: Option<WithdrawnReason>) {
        let item_id = item.borrow().id.clone();
        let mut queue = self.0.waiting.borrow_mut();
        if let Some(pos) = queue.iter().position(|w| Rc::ptr_eq(w, item)) {
            queue.remove(pos);
        }
        drop(queue);

        let input = Input { id: item_id.clone(), client_id: Some(item_id) };
        let mut results = self.0.results.borrow_mut();
        match outcome {
            Outcome::Consumed => {
                results.consumed.push(input.clone());
                self.0.latest.replace(LatestInput::Input(input));
            }
            Outcome::Lost => results.lost.push(input),
            Outcome::Withdrawn => {
                results.withdrawn.push(WithdrawnInput { input, reason: reason.map(|r| r.as_str().to_owned()) });
            }
        }
    }

    fn withdraw(&self) -> bool {
        let (Some(base), Some(mailbox)) = (self.0.base.as_deref(), self.0.mailbox.as_deref()) else {
            return false;
        };
        if !private_agy_mailbox(mailbox) {
            return false;
        }
        let claim = format!("{base}.msg.{}.tmp", random_uuid());
        if uninterrupted(|| fs::rename(format!("{base}.msg"), &claim)).is_err() {
            return false;
        }
        let _ = remove_file(&claim);
        true
    }

    fn publish(&self, item: &WaitingCell) -> io::Result<()> {
        let (Some(base), Some(mailbox)) = (self.0.base.as_deref(), self.0.mailbox.as_deref()) else {
            return Ok(());
        };
        if let Err(err) = create_dir_0700(mailbox)
            && err.kind() != io::ErrorKind::AlreadyExists
        {
            return Ok(());
        }
        if !private_agy_mailbox(mailbox) {
            return Ok(());
        }
        let temp = format!("{base}.msg.{}.tmp", random_uuid());
        let (id, text, expires) = {
            let w = item.borrow();
            (w.id.clone(), w.text.clone(), w.expires)
        };
        let step: io::Result<()> = (|| {
            let body = js::stringify(&json!({ "id": id, "text": text }));
            let temp_file = TemporaryFile::create(&temp, 0o600, |f| f.write_all(body.as_bytes()))?;
            set_file_time(temp_file.path(), (expires - AGY_MAILBOX_TTL_MS) as i64)?;
            item.borrow_mut().set_checkpoint(None)?;
            uninterrupted(|| fs::hard_link(temp_file.path(), format!("{base}.msg")))?;
            item.borrow_mut().published = true;
            Ok(())
        })();
        // TemporaryFile::drop already removes `temp`; also clear if creation succeeded before drop.
        let _ = remove_file(&temp);
        if step.is_err() {
            item.borrow_mut().set_checkpoint(Some(expires))?;
        }
        Ok(())
    }

    async fn command<'a>(
        &'a self,
        record: &AgyRecord,
        action: &str,
        args: &[&str],
        before: Option<&'a dyn Fn() -> LocalFuture<'a, bool>>,
        input: Option<&str>,
    ) -> io::Result<String> {
        let target = (self.0.focus)(record.clone()).await;
        let Some(target) = target.filter(|t| t.listen_on.starts_with("unix:/")) else {
            return Err(io::Error::other("agy kitty target changed"));
        };
        if let Some(check) = before
            && !check().await
        {
            return Err(io::Error::other("agy kitty target changed"));
        }
        if self.0.closed.get() {
            return Err(io::Error::other("agy kitty target changed"));
        }
        let mut argv = vec![
            "@".into(),
            "--to".into(),
            target.listen_on,
            action.into(),
            "--match".into(),
            format!("id:{}", target.window_id),
        ];
        argv.extend(args.iter().map(|s| (*s).to_owned()));
        (self.0.exec)(argv, input.map(str::to_owned)).await
    }

    fn log_failure(&self, code: &str, text: &str) {
        let Some(state) = self.0.state_dir.as_deref() else {
            return;
        };
        let file = join(&[state, "kitty-verify.log"]);
        let temp = format!("{file}.{}", random_uuid());
        let iso = js::to_iso_string(self.now()).unwrap_or_default();
        let line =
            format!("{iso} {} {code} {} {}\n", self.0.provider.as_str(), js::utf16_len(text), text.split('\n').count());
        let step: io::Result<()> = (|| {
            let previous = match read_text(&file) {
                Ok(s) => s,
                Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
                Err(err) => return Err(err),
            };
            let prev_lines: Vec<&str> = previous.split('\n').collect();
            let tail_start = prev_lines.len().saturating_sub(200);
            let mut content = prev_lines[tail_start..].join("\n");
            content.push_str(&line);
            let temp_file = TemporaryFile::create(&temp, 0o600, |f| f.write_all(content.as_bytes()))?;
            temp_file.rename_to(&file)
        })();
        if step.is_err() {
            let _ = remove_file(&temp);
        }
    }

    async fn read_unchanged(&self, gate: &AgyRecord) -> bool {
        let current = (self.0.read)().await.ok().flatten();
        !self.0.closed.get()
            && same_event(gate, current.as_ref())
            && same_target(gate, current.as_ref())
            && old_enough(current.as_ref(), self.now())
    }

    async fn prompt_ready(&self, gate: &AgyRecord) -> Option<PromptLayout> {
        let first_screen = self.command(gate, "get-text", &["--extent", "screen"], None, None).await.ok()?;
        let first = prompt_layout(&first_screen, self.0.provider);
        let first_zone = first.zone.as_ref()?;
        if first_zone.iter().any(|l| !l.is_empty()) {
            return None;
        }
        (self.0.wait)(300).await;
        let second_screen = self.command(gate, "get-text", &["--extent", "screen"], None, None).await.ok()?;
        let current = prompt_layout(&second_screen, self.0.provider);
        let cur_zone = current.zone.as_ref()?;
        if current.above == first.above
            && cur_zone.len() == first_zone.len()
            && !cur_zone.iter().any(|l| !l.is_empty())
            && self.read_unchanged(gate).await
        {
            Some(current)
        } else {
            None
        }
    }

    async fn type_text<'a>(
        &'a self,
        gate: &'a AgyRecord,
        text: &str,
        failure: &RefCell<&'static str>,
        before: &'a dyn Fn() -> LocalFuture<'a, bool>,
        returned: &'a dyn Fn(),
        above: &str,
    ) -> io::Result<()> {
        let typed = text.replace('\t', "    ");
        let args = ["--bracketed-paste=disable", "--stdin"];
        self.command(gate, "send-text", &args, Some(before), Some(&typed)).await?;

        let deadline = self.now() + TYPE_SETTLE_MS;
        let collapsed_typed = collapse(&typed);
        let end_units = last_utf16_units(&collapsed_typed, 16);
        let mut equal_reads = 0usize;
        let mut tail_missing = false;
        let mut previous: Option<PromptLayout> = None;
        let mut closing_file_list = false;
        let mut delay = 150.0_f64;
        let mut elapsed = 0.0_f64;

        let unchanged_fn = || -> LocalFuture<'_, bool> { Box::pin(self.read_unchanged(gate)) };

        while elapsed < TYPE_SETTLE_MS && self.now() + delay <= deadline {
            (self.0.wait)(delay as u64).await;
            elapsed += delay;
            delay = 150.0;

            let screen = self.command(gate, "get-text", &["--extent", "screen"], None, None).await?;
            let layout = prompt_layout(&screen, self.0.provider);
            let zone_nonempty = layout.zone.as_ref().is_some_and(|z| z.iter().any(|l| !l.is_empty()));
            *failure.borrow_mut() = if layout.zone.is_none() {
                "no-prompt-box"
            } else if !zone_nonempty {
                "zone-empty"
            } else if tail_missing {
                "tail-missing"
            } else {
                "never-stable"
            };
            if self.now() > deadline || (closing_file_list && file_list_open(&screen)) {
                break;
            }
            let cur_joined = layout.zone.as_ref().map(|z| z.join("\n"));
            let prev_joined = previous.as_ref().and_then(|p| p.zone.as_ref().map(|z| z.join("\n")));
            equal_reads = if cur_joined == prev_joined { equal_reads + 1 } else { 1 };
            let same_above = previous.as_ref().is_some_and(|p| p.above == layout.above);
            previous = Some(layout.clone());

            let Some(zone) = &layout.zone else {
                continue;
            };
            if !zone_nonempty {
                continue;
            }
            let zone_refs: Vec<&str> = zone.iter().map(String::as_str).collect();
            let as_one = typed_as_one(typed.as_str(), &zone_refs);
            let matches = (closing_file_list || (equal_reads >= 2 && same_above))
                && same_above_tail(above, &layout.above)
                && as_one;
            if !matches && equal_reads < 3 {
                continue;
            }
            // A folded paste hides the end of the text, while its counts prove the full text.
            tail_missing = !matches && !as_one && !contains_utf16_subslice(&collapse(&zone.concat()), &end_units);
            if tail_missing {
                continue;
            }
            *failure.borrow_mut() = "record-changed";
            if !matches && !self.read_unchanged(gate).await {
                break;
            }
            if file_list_open(&screen) {
                self.command(gate, "send-text", &args, Some(&unchanged_fn), Some(" ")).await?;
                closing_file_list = true;
                delay = 300.0;
                continue;
            }
            let before_enter = || -> LocalFuture<'_, bool> {
                Box::pin(async move {
                    if !self.read_unchanged(gate).await {
                        return false;
                    }
                    returned();
                    true
                })
            };
            self.command(gate, "send-key", &["enter"], Some(&before_enter), None).await?;
            return Ok(());
        }
        Err(io::Error::other("agy typed text could not be verified"))
    }

    async fn type_in_console(&self, item: &WaitingCell, gate: &AgyRecord) -> io::Result<bool> {
        let Some(console_input) = self.0.console_input.clone() else {
            return Ok(false);
        };
        let (is_msg, retry_at, text, expires) = {
            let w = item.borrow();
            (w.message, w.retry_at.unwrap_or(0.0), w.text.clone(), w.expires)
        };
        if !is_msg || !old_enough(Some(gate), self.now()) || self.now() < retry_at || gate.process.is_none() {
            return Ok(false);
        }
        let current = (self.0.read)().await?;
        if self.0.closed.get()
            || current.is_none()
            || !same_event(gate, current.as_ref())
            || !old_enough(current.as_ref(), self.now())
        {
            return Ok(false);
        }
        item.borrow_mut().set_checkpoint(None)?;
        let result = console_input(gate.clone(), text).await.ok();
        let Some(result) = result else {
            self.settle(item, Outcome::Lost, None);
            return Ok(true);
        };
        if !result.typed {
            item.borrow_mut().set_checkpoint(Some(expires))?;
            item.borrow_mut().retry_at = Some(self.now() + CONSOLE_RETRY_MS);
            return Ok(false);
        }
        item.borrow_mut().typing_started = true;
        if result.complete {
            item.borrow_mut().returned_at = Some(self.now());
        } else {
            self.settle(item, Outcome::Withdrawn, Some(WithdrawnReason::PasteUnverified));
        }
        Ok(true)
    }

    async fn paste(&self, item: &WaitingCell, gate: &AgyRecord) -> io::Result<bool> {
        if self.0.console_input.is_some() {
            return self.type_in_console(item, gate).await;
        }
        let is_msg = item.borrow().message;
        if !self.0.kitty_delivery || !is_msg || !old_enough(Some(gate), self.now()) {
            return Ok(false);
        }
        let Some(before) = self.prompt_ready(gate).await else {
            return Ok(false);
        };
        if item.borrow().published {
            if !self.withdraw() {
                return Ok(false);
            }
            let expires = item.borrow().expires;
            let mut w = item.borrow_mut();
            w.published = false;
            w.set_checkpoint(Some(expires))?;
        }
        let failure = RefCell::new("record-changed");
        let text = item.borrow().text.clone();
        let before_send = || -> LocalFuture<'_, bool> {
            Box::pin(async move {
                if !self.read_unchanged(gate).await {
                    return false;
                }
                if item.borrow_mut().set_checkpoint(None).is_err() {
                    return false;
                }
                item.borrow_mut().typing_started = true;
                true
            })
        };
        let on_returned = || {
            item.borrow_mut().returned_at = Some(self.now());
        };
        if self.type_text(gate, &text, &failure, &before_send, &on_returned, &before.above).await.is_err() {
            let (started, returned) = {
                let w = item.borrow();
                (w.typing_started, w.returned_at)
            };
            if !started {
                return Ok(false);
            }
            if self.0.closed.get() || returned.is_some() {
                return Ok(true);
            }
            self.log_failure(&failure.borrow(), &text);
            self.settle(item, Outcome::Withdrawn, Some(WithdrawnReason::PasteUnverified));
        }
        Ok(true)
    }

    fn follow_mailbox(&self, item: &WaitingCell, record: Option<&AgyRecord>) -> bool {
        let now = self.now();
        match (self.0.base.as_deref(), self.0.mailbox.as_deref()) {
            (Some(base), Some(mailbox)) if private_agy_mailbox(mailbox) => {
                let taken_path = format!("{base}.taken");
                if let Some(taken) = read_agy_mailbox_file(&taken_path)
                    && taken.text == item.borrow().id
                {
                    item.borrow_mut().taken_at = Some(taken.at_ms);
                    let _ = remove_file(&taken_path);
                }
                let is_gone = item.borrow().taken_at.is_none()
                    && uninterrupted(|| fs::symlink_metadata(format!("{base}.msg"))).is_err();
                if is_gone {
                    item.borrow_mut().gone_at.get_or_insert(now);
                }
            }
            _ => {
                item.borrow_mut().gone_at.get_or_insert(now);
            }
        }
        self.finish_mailbox_wait(item, record, now)
    }

    fn finish_mailbox_wait(&self, item: &WaitingCell, record: Option<&AgyRecord>, now: f64) -> bool {
        let (taken_at, gone_at) = {
            let w = item.borrow();
            (w.taken_at, w.gone_at)
        };
        if let Some(taken_at) = taken_at {
            if proof(record, taken_at) {
                self.settle(item, Outcome::Consumed, None);
            } else if now >= taken_at + PROOF_MS {
                self.settle(item, Outcome::Lost, None);
            }
            return true;
        }
        let Some(gone_at) = gone_at else {
            return false;
        };
        if now >= gone_at + CLAIM_MS {
            self.settle(item, Outcome::Lost, None);
        }
        true
    }

    /// Advances queued delivery, mailbox tracking, expiry, and proof checks against the latest hook record.
    pub async fn poll(&self, record: Option<AgyRecord>) -> io::Result<()> {
        if self.0.closed.get() {
            return Ok(());
        }
        if let Some(r) = &record
            && r.event.as_deref() == Some("PreInvocation")
            && r.state_at_ms != self.0.last_invocation.get()
        {
            self.0.last_invocation.set(r.state_at_ms);
            self.0.latest.replace(LatestInput::None);
        }
        let typed = if self.0.console_input.is_some() {
            record.as_ref().is_some_and(|r| r.process.is_some())
        } else {
            self.0.kitty_delivery && kitty_session(record.as_ref())
        };
        let uses_kitty = |is_msg: bool| typed && is_msg;
        let expiry_reason = |is_msg: bool| {
            if uses_kitty(is_msg) { WithdrawnReason::AgyNotAtStop } else { WithdrawnReason::ExpiredInMailbox }
        };

        let head = {
            let q = self.0.waiting.borrow();
            q.first().cloned()
        };
        let Some(head) = head else {
            return Ok(());
        };

        if record.as_ref().is_some_and(|r| r.state == AgyState::Working) {
            let deadline = self.now() + AGY_MAILBOX_TTL_MS;
            let items: Vec<WaitingCell> = self.0.waiting.borrow().clone();
            for item in items {
                let (skip, published, new_expires) = {
                    let mut w = item.borrow_mut();
                    if w.returned_at.is_some() || w.typing_started {
                        (true, false, 0.0)
                    } else {
                        w.expires = deadline.min(w.created + AGY_QUEUE_MAX_MS);
                        if w.expires - w.written_expires < 60_000.0 {
                            (true, false, 0.0)
                        } else {
                            (false, w.published, w.expires)
                        }
                    }
                };
                if skip {
                    continue;
                }
                if published {
                    if let Some(base) = self.0.base.as_deref() {
                        let _ = set_file_time(format!("{base}.msg"), (new_expires - AGY_MAILBOX_TTL_MS) as i64);
                    }
                    item.borrow_mut().written_expires = new_expires;
                } else {
                    item.borrow_mut().set_checkpoint(Some(new_expires))?;
                }
            }
        }

        let tail: Vec<WaitingCell> = {
            let q = self.0.waiting.borrow();
            if q.len() > 1 { q[1..].to_vec() } else { Vec::new() }
        };
        for queued in tail {
            let (returned_at, expires, is_msg) = {
                let w = queued.borrow();
                (w.returned_at, w.expires, w.message)
            };
            if returned_at.is_none() && self.now() >= expires {
                self.settle(&queued, Outcome::Withdrawn, Some(expiry_reason(is_msg)));
            }
        }

        self.poll_item(&head, record.as_ref(), typed).await?;

        let (head_is_msg, head_published) = {
            let w = head.borrow();
            (w.message, w.published)
        };
        if !head_is_msg && head_published {
            let next_msg = self.0.waiting.borrow().iter().find(|w| w.borrow().message).cloned();
            if let Some(msg) = next_msg
                && (typed || msg.borrow().returned_at.is_some())
            {
                self.poll_item(&msg, record.as_ref(), typed).await?;
            }
        }
        Ok(())
    }

    async fn poll_item(&self, item: &WaitingCell, record: Option<&AgyRecord>, typed: bool) -> io::Result<()> {
        let (returned_at, text, published, expires, is_msg) = {
            let w = item.borrow();
            (w.returned_at, w.text.clone(), w.published, w.expires, w.message)
        };
        if let Some(returned_at) = returned_at {
            if proof(record, returned_at) {
                self.settle(item, Outcome::Consumed, None);
            } else if self.now() >= returned_at + PROOF_MS {
                self.settle(item, Outcome::Lost, None);
                self.log_failure("enter-no-turn", &text);
            }
            return Ok(());
        }
        if published && self.follow_mailbox(item, record) {
            return Ok(());
        }
        if self.now() >= expires {
            if published && !self.withdraw() {
                return Ok(());
            }
            clean_agy_mailbox(self.0.mailbox.as_deref(), &self.0.id);
            let reason =
                if typed && is_msg { WithdrawnReason::AgyNotAtStop } else { WithdrawnReason::ExpiredInMailbox };
            self.settle(item, Outcome::Withdrawn, Some(reason));
            return Ok(());
        }
        let Some(record) = record else {
            return Ok(());
        };
        if typed && is_msg {
            let _ = self.paste(item, record).await?;
        } else if !published {
            self.publish(item)?;
        }
        Ok(())
    }

    /// Stops new delivery, checks pending proofs for up to 2 s, marks uncertain items lost, and cleans mailbox files.
    pub async fn close(&self) -> io::Result<()> {
        self.0.closed.set(true);
        let items: Vec<WaitingCell> = self.0.waiting.borrow().clone();
        for item in items {
            let (published, taken_at, expires) = {
                let w = item.borrow();
                (w.published, w.taken_at, w.expires)
            };
            if published && taken_at.is_none() && self.withdraw() {
                let mut w = item.borrow_mut();
                w.published = false;
                w.set_checkpoint(Some(expires))?;
            }
        }
        let deadline = self.now() + 2000.0;
        for attempt in 0..=20 {
            let pending: Vec<WaitingCell> = self
                .0
                .waiting
                .borrow()
                .iter()
                .filter(|w| {
                    let b = w.borrow();
                    b.returned_at.is_some() || b.published
                })
                .cloned()
                .collect();
            if pending.is_empty() || self.now() >= deadline {
                break;
            }
            if attempt > 0 {
                let remaining = (deadline - self.now()).clamp(0.0, 100.0);
                (self.0.wait)(remaining as u64).await;
            }
            let remaining_ms = (deadline - self.now()).max(0.0) as u64;
            let read_fut = (self.0.read)();
            let record = match timeout(Duration::from_millis(remaining_ms), read_fut).await {
                Ok(Ok(rec)) => rec,
                _ => None,
            };
            for item in pending {
                let (published, returned_at) = {
                    let w = item.borrow();
                    (w.published, w.returned_at)
                };
                if published {
                    let _ = self.follow_mailbox(&item, record.as_ref());
                } else if let Some(ret) = returned_at
                    && proof(record.as_ref(), ret)
                {
                    self.settle(&item, Outcome::Consumed, None);
                }
            }
        }
        let remaining: Vec<WaitingCell> = self.0.waiting.borrow().clone();
        for item in remaining {
            let (typing_started, published) = {
                let w = item.borrow();
                (w.typing_started, w.published)
            };
            if typing_started || published {
                self.settle(&item, Outcome::Lost, None);
            }
        }
        self.0.waiting.borrow_mut().clear();
        clean_agy_mailbox(self.0.mailbox.as_deref(), &self.0.id);
        Ok(())
    }
}

impl Host for TerminalHost {
    fn entrypoint(&self) -> &'static str {
        match self.0.provider {
            Provider::Agy => "agy-asb-bridge",
            Provider::Mcode => "mcode-asb-bridge",
        }
    }

    fn transport(&self) -> io::Result<String> {
        Ok(self.0.provider.as_str().to_owned())
    }

    fn remote_agent(&self) -> &'static str {
        "claude"
    }

    fn pid(&self) -> u32 {
        self.0.pid
    }

    fn name_base(&self) -> Option<NameBase> {
        let provider = self.0.provider.as_str();
        Some(Rc::new(move |cwd: &str, _id: &str| bridge_name_base(provider, None, cwd)))
    }

    fn extra_row(&self) -> IndexMap<Units, Lossless> {
        let mut map = IndexMap::new();
        let key = match self.0.provider {
            Provider::Agy => "agyConversationId",
            Provider::Mcode => "mcodeSessionId",
        };
        map.insert(Units::from(key), Units::from(self.0.id.as_str()).into());
        map
    }

    fn receiver_error(&self) -> &'static str {
        match self.0.provider {
            Provider::Agy => AGY_RECEIVER_ERROR,
            Provider::Mcode => MCODE_RECEIVER_ERROR,
        }
    }

    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
        Box::pin(async move {
            let rec = (self.0.read)().await?;
            Ok(agy_runtime(rec.as_ref()))
        })
    }

    fn inputs(&self, awaiting: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>> {
        Box::pin(async move {
            if self.0.first_read.replace(false) {
                let known = self.0.known.borrow();
                let mut results = self.0.results.borrow_mut();
                for input_id in awaiting {
                    if !known.contains(&input_id) {
                        results.lost.push(Input { id: input_id.clone(), client_id: Some(input_id) });
                    }
                }
            }
            let drained = {
                let mut results = self.0.results.borrow_mut();
                Inputs {
                    latest: self.0.latest.borrow().clone(),
                    consumed: std::mem::take(&mut results.consumed),
                    lost: std::mem::take(&mut results.lost),
                    withdrawn: std::mem::take(&mut results.withdrawn),
                }
            };
            {
                let mut known = self.0.known.borrow_mut();
                for inp in &drained.consumed {
                    known.remove(&inp.id);
                }
                for inp in &drained.lost {
                    known.remove(&inp.id);
                }
                for w in &drained.withdrawn {
                    known.remove(&w.input.id);
                }
            }
            Ok(drained)
        })
    }

    fn deliver(&self, delivery: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>> {
        Box::pin(async move {
            let mut clean = typed_agy_text(&delivery.text.to_string_lossy(), delivery.phone);
            if self.0.closed.get() || !safe_agy_text(&clean) {
                return Err(DeliveryRefused(format!(
                    "{} accepts at most {} characters and {} lines after control characters are removed.",
                    self.0.provider.as_str(),
                    asb_core::agy::mailbox::AGY_TEXT_MAX_CHARS,
                    asb_core::agy::mailbox::AGY_TEXT_MAX_LINES,
                ))
                .into());
            }
            if self.0.console_input.is_some() {
                let Some(line) = mcode_console_text(&Units::from(clean.as_str())) else {
                    return Err(DeliveryRefused(
                        "MiniMax Code on Windows takes one line of text with no emoji.".into(),
                    )
                    .into());
                };
                clean = line.to_string_lossy();
            }
            self.0.known.borrow_mut().insert(delivery.input_id.clone());
            let now = self.now();
            let created = delivery.agy_queue.as_ref().map_or(now, |q| q.created_at as f64);
            let saved_expires = delivery.agy_queue.as_ref().and_then(|q| q.expires_at);
            let expires = saved_expires.map_or(now + AGY_MAILBOX_TTL_MS, |e| e as f64).min(created + AGY_QUEUE_MAX_MS);
            if saved_expires.is_some() && now >= expires {
                self.0.results.borrow_mut().withdrawn.push(WithdrawnInput {
                    input: Input { id: delivery.input_id.clone(), client_id: Some(delivery.input_id) },
                    reason: Some(WithdrawnReason::ReceiverClosed.as_str().to_owned()),
                });
            } else {
                let checkpoint = delivery.agy_queue.as_ref().map(|q: &AgyQueue| Rc::clone(&q.checkpoint));
                let mut item = Waiting {
                    id: delivery.input_id,
                    text: clean,
                    message: delivery.named_message,
                    created,
                    expires,
                    written_expires: expires,
                    checkpoint,
                    published: false,
                    typing_started: false,
                    gone_at: None,
                    taken_at: None,
                    returned_at: None,
                    retry_at: None,
                };
                item.set_checkpoint(Some(expires))?;
                self.0.waiting.borrow_mut().push(Rc::new(RefCell::new(item)));
            }
            Ok(Delivered { status: "accepted".into(), turn_id: None })
        })
    }
}

fn last_utf16_units(text: &str, count: usize) -> Vec<u16> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let start = units.len().saturating_sub(count);
    units[start..].to_vec()
}

fn contains_utf16_subslice(haystack: &str, needle: &[u16]) -> bool {
    if needle.is_empty() {
        return true;
    }
    let hay: Vec<u16> = haystack.encode_utf16().collect();
    hay.windows(needle.len()).any(|w| w == needle)
}

fn create_dir_0700(path: &str) -> io::Result<()> {
    uninterrupted(|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            fs::DirBuilder::new().mode(0o700).create(path)
        }
        #[cfg(not(unix))]
        {
            fs::create_dir(path)
        }
    })
}
