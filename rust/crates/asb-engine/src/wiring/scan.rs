//! One scan of the engine (`loadDashboard` of the server options in `src/switchboard.mjs`): the rows of the readers, their references, what each row can do
//! now, the rows of the group, the marks, and the requests that the PC answered. The order of the steps is part of the result.

use std::collections::{HashMap, HashSet};

use crate::tasks::{scan_work, spawn_blocking};
use asb_core::agy::records::AgyState;
use asb_core::claude::rows::CLAUDE_APPROVAL_GRACE_MS;
use asb_core::js::{self, Lossless, truthy};
use asb_core::machine_group::text;
use asb_core::mcode::rows::McodeOpenCheck;
use asb_core::platform::Platform;
use asb_core::process::random_uuid;
use asb_core::reader::LoadError;
use asb_core::references::{row_reference, short_reference};
use asb_core::requests::RequestKind;
use asb_core::resume::resume_program;
use asb_core::row::{Row, RowHidden, key};
use asb_core::sources::{AppSource, ProviderEntry, app_sources_revision};
use serde_json::Value;

use super::Switchboard;
use super::opens::is_resumable;
use crate::binder::{Reach, Wish};
use crate::board::{Board, switchboard_refresh_interval};
use crate::gateway::ReferenceScopes;
use crate::load::{LoadInput, OpenApprovals};
use crate::snapshot::SourceScans;
use crate::status::CLAUDE;
use crate::targets::ambiguous_claude_source;

/// The rows of an offline member get a new age at this distance.
const OFFLINE_CHECK_MS: f64 = 30_000.0;
const RELAY_OFF: &str = "Answer on the PC: the ASB message relay is not running.";
const SESSION_CLOSED: &str = "Open the session on the PC to answer.";

/// What of a local row changes the ledger.
pub(super) type RowMark = [Option<Value>; 3];

fn row_marks(rows: &[Row]) -> HashMap<String, RowMark> {
    let local = rows.iter().filter(|row| !row.flag(key::REMOTE));
    let mark = |row: &Row| [key::STATE, key::UPDATED_AT_MS, key::ARCHIVED].map(|key| row.fields.get(key).cloned());
    local.map(|row| (row.text(key::ID).to_owned(), mark(row))).collect()
}

/// The rows of this machine.
fn local_rows(rows: &mut [Row]) -> impl Iterator<Item = &mut Row> {
    rows.iter_mut().filter(|row| !row.flag(key::REMOTE))
}

/// `Math.min(board.nextStatusCheckAtMs || Infinity, atMs)`
fn check_at(board: &mut Board, at_ms: f64) {
    let next = &mut board.hidden.next_status_check_at_ms;
    *next = if *next == 0.0 { at_ms } else { next.min(at_ms) };
}

/// The programs that open a session again. `None`: ASB cannot do it for this app on this system.
fn resume_programs(platform: Platform, provider: &str) -> Option<Vec<&'static str>> {
    let program = resume_program(provider)?;
    match platform {
        Platform::Linux => Some(vec!["kitty", program]),
        // Pi and mcode also open in Windows Terminal with PowerShell 7.
        Platform::Windows if matches!(provider, "pi" | "mcode") => Some(vec!["wt", "pwsh", program]),
        _ => None,
    }
}

/// The keys of the requests of a local row: a Claude record is for a CLI session ID; another app's record is for the row's own ID in that app.
fn request_keys(row: &Row) -> Vec<(&str, &str)> {
    match &row.hidden.cli_session_ids {
        Some(ids) => ids.iter().map(|id| ("claude", &**id)).collect(),
        None => vec![(row.text(key::PROVIDER), row.text(key::EXTERNAL_ID))],
    }
}

/// What a member said of the messages to its row, against what this version of ASB can send. A member's own `false` with its reason never becomes a
/// composer.
fn take_member_state(row: &mut Row, has_message_rows: bool) {
    let can_message = row.can_message();
    let reason = row.message_reason().map(str::to_owned);
    row.clear_message_state();
    if !has_message_rows && row.hidden.offline_member {
        return;
    }
    let has_chat = row.flag(key::CHAT);
    // The member sends `chat` only for a row with a reader; a boolean `canMessage` from it is the other evidence for a CLI row.
    let is_supported = can_message.is_some()
        && match row.text(key::PROVIDER) {
            CLAUDE => match row.text(key::SURFACE) {
                "app" => true,
                "cli" => has_chat || can_message == Some(true),
                _ => false,
            },
            "opencode" | "codex" | "pi" | "mcode" => has_chat,
            "antigravity" => true,
            _ => false,
        };
    let can_message = is_supported && can_message == Some(true);
    row.set(key::CAN_MESSAGE, can_message);
    if has_message_rows && can_message && row.hidden.member_files {
        row.set(key::CAN_ATTACH, true);
    }
    if !is_supported {
        row.set(key::MESSAGE_REASON, "unsupported");
    } else if !can_message && let Some(reason) = reason.filter(|reason| !reason.is_empty()) {
        row.set(key::MESSAGE_REASON, reason);
    }
}

/// The session IDs of one hidden list of all rows.
fn sessions(rows: &[Row], list: impl Fn(&RowHidden) -> &Vec<String>) -> HashSet<&str> {
    rows.iter().flat_map(|row| list(&row.hidden)).map(String::as_str).collect()
}

/// The rows of this machine and one app.
fn rows_of<'a>(rows: &'a [Row], provider: &'a str) -> impl Iterator<Item = &'a Row> {
    rows.iter().filter(move |row| !row.flag(key::REMOTE) && row.text(key::PROVIDER) == provider)
}

fn external_ids<'a>(rows: impl Iterator<Item = &'a Row>) -> HashSet<&'a str> {
    rows.map(|row| row.text(key::EXTERNAL_ID)).collect()
}

/// The agent blocks on a question.
fn is_question_blocking(row: &Row) -> bool {
    row.flag("userQuestionBlocking")
}

impl Switchboard {
    pub(super) async fn scan(self, scans: SourceScans) -> Result<Board, LoadError> {
        let sources = self.sources().await?;
        let (_, tagger) = self.identity();
        let mut board = self.load(&sources, scans).await?;
        self.count_local_changes(&board);
        if let Some(positions) = self.options().positions.clone() {
            // The save goes on while the scan does.
            spawn_blocking(move || positions.scan_done());
        }
        (self.options().on_scan_done)();
        self.mark_opens(&mut board, &sources).await;
        self.set_references(&mut board, &sources, tagger.as_ref());
        self.check_next_steps(&mut board).await?;
        // Before the merge, the rows are local only: they set the scan interval of this engine.
        let local_refresh_interval_ms = switchboard_refresh_interval(&board.threads);
        self.raise_approvals(&mut board);
        let has_message_rows = (self.options().message_ready)();
        self.set_message_state(&mut board, &sources, has_message_rows).await;
        let options = self.options();
        if let Some(group) = &options.group {
            group.merge(&mut board);
        }
        for row in board.threads.iter_mut().filter(|row| row.flag(key::REMOTE)) {
            take_member_state(row, has_message_rows);
        }
        if board.threads.iter().any(|row| row.hidden.offline_member) {
            check_at(&mut board, js::now_ms() as f64 + OFFLINE_CHECK_MS);
        }
        let members = options.group.as_ref().and_then(|group| group.known_member_ids());
        self.tracker().observe(&mut board, members.as_ref()).await;
        board.sources_revision = Some(Some(app_sources_revision(&sources)));
        self.reconcile(&board);
        self.close_mcode_approvals(&board).await;
        self.close_codex_approvals(&board);
        self.play_sounds(&board, false);
        self.sync_marks(&mut board).await;
        let message = options.registry.registry.warning();
        if !message.is_empty() {
            board.providers.push(ProviderEntry {
                id: "asb-sources".to_owned(),
                label: "ASB".to_owned(),
                status: "warning",
                provider: None,
                color: None,
                message: message.to_owned(),
            });
        }
        board.refresh_interval_ms = switchboard_refresh_interval(&board.threads);
        board.hidden.local_refresh_interval_ms = Some(local_refresh_interval_ms);
        Ok(board)
    }

    async fn load(&self, sources: &[AppSource], scans: SourceScans) -> Result<Board, LoadError> {
        let options = self.options();
        let machine = (options.machine)();
        // The first scan waits for the saved positions.
        if let Some(positions) = options.positions.clone() {
            let _ = scan_work(move || positions.ready()).await;
        }
        if let Some(load_rows) = &options.load_rows {
            return load_rows().await;
        }
        let input = LoadInput {
            sources,
            machine: &machine,
            codex_watch: scans.codex,
            other_watch: scans.claude,
            now_ms: self.now(),
        };
        let open_approvals = || {
            let open = options.requests.open_requests();
            let of = |provider: &str, is_wanted: fn(&crate::questions::OpenRequest) -> bool| {
                let open = open.iter().filter(|request| {
                    request.provider == provider && request.kind() == RequestKind::Approval && is_wanted(request)
                });
                open.map(|request| (request.session_key.clone(), request.created_at_ms as f64)).collect()
            };
            OpenApprovals {
                codex: of("codex", |_| true),
                agy: of("antigravity", crate::questions::OpenRequest::is_on_screen),
            }
        };
        self.0.readers.load(input, open_approvals).await
    }

    fn count_local_changes(&self, board: &Board) {
        let marks = row_marks(&board.threads);
        if marks != *self.0.local_rows.borrow() {
            self.0.local_changes.set(self.0.local_changes.get() + 1);
        }
        self.0.local_rows.replace(marks);
    }

    /// `canWake` and `canResume` of the rows of this machine.
    async fn mark_opens(&self, board: &mut Board, sources: &[AppSource]) {
        let config = self.wake().config().await.ok().flatten();
        for row in local_rows(&mut board.threads) {
            row.remove(key::CAN_RESUME);
            row.remove(key::CAN_WAKE);
            let is_working = row.text(key::STATE) == "working";
            if !is_working && self.wake_source(row, sources, config.as_ref()).is_some() {
                row.set(key::CAN_WAKE, true);
            }
        }
        // A resume refuses a Working row (and a Waiting mcode row) as live, so such a row offers none.
        let is_free = |row: &Row| {
            let (state, is_mcode) = (row.text(key::STATE), row.text(key::PROVIDER) == "mcode");
            !row.fields.get(key::CAN_FOCUS).is_some_and(truthy)
                && !row.hidden.pi_live
                && state != "working"
                && !(is_mcode && state == "waiting")
        };
        let platform = self.0.resume.platform;
        let candidate = |(index, row): (usize, &Row)| {
            let programs = resume_programs(platform, row.text(key::PROVIDER))?;
            let is_candidate = !row.flag(key::REMOTE) && is_resumable(row) && is_free(row);
            let mcode_id = (row.text(key::PROVIDER) == "mcode").then(|| row.text(key::EXTERNAL_ID).to_owned());
            is_candidate.then_some((index, programs, mcode_id))
        };
        let candidates: Vec<_> = board.threads.iter().enumerate().filter_map(candidate).collect();
        if candidates.is_empty() {
            return;
        }
        let (tools, mcode) = (self.0.resume.clone(), self.0.mcode.clone());
        let search = scan_work(move || {
            let mcode_open = McodeOpenCheck::new(&mcode);
            let is_there = |name: &&str| (tools.find_executable)(name).is_ok_and(|found| found.is_some());
            let can_resume = |(index, programs, mcode_id): (usize, Vec<&str>, Option<String>)| {
                let is_open = || mcode_id.is_some_and(|id| mcode_open.is_open(&id));
                (programs.iter().all(is_there) && !is_open()).then_some(index)
            };
            candidates.into_iter().filter_map(can_resume).collect::<Vec<_>>()
        });
        for index in search.await.unwrap_or_default() {
            board.threads[index].set(key::CAN_RESUME, true);
        }
    }

    fn set_references(&self, board: &mut Board, sources: &[AppSource], tagger: Option<&ReferenceScopes>) {
        let machine_id = if tagger.is_some() { (self.options().machine)().machine_id } else { String::new() };
        // Only a registered source has a tag.
        let tags = self.scope_tags(sources, tagger);
        for row in local_rows(&mut board.threads) {
            let tag = tags.get(row.text(key::SOURCE_ID)).filter(|tag| !tag.is_empty());
            let session_reference = short_reference(row);
            let scope_tag = tag.map_or("", String::as_str);
            let reference = row_reference(row, &machine_id, row.text(key::SOURCE_ID), scope_tag);
            // A shared CLI row gets no reference and sends no scope tag, so a member cannot make one.
            match reference {
                Ok(_) if row.hidden.shared_cli => row.set(key::REFERENCE_UNAVAILABLE, "ambiguous-source"),
                Ok(reference) => {
                    row.set(key::REFERENCE, reference.to_string());
                    row.set(key::COMPACT_REFERENCE, reference.compact());
                }
                Err(reason) => row.set(key::REFERENCE_UNAVAILABLE, reason),
            }
            if let Some(tag) = tag.filter(|_| !row.hidden.shared_cli) {
                row.set(key::REFERENCE_SCOPE, tag.clone());
            }
            if let Some(reference) = session_reference {
                row.set(key::SESSION_REFERENCE, reference);
            }
        }
    }

    /// If the answer of each next-step card can go out now. The row's `question` field is still sent only while the answer switch is on.
    async fn check_next_steps(&self, board: &mut Board) -> Result<(), LoadError> {
        if board.threads.iter().all(|row| row.hidden.next_step.is_none()) {
            return Ok(());
        }
        let context = self.context().await?;
        let has_relay = self.has_relay();
        for index in 0..board.threads.len() {
            let row = &board.threads[index];
            if row.hidden.next_step.is_none() {
                continue;
            }
            let reference = row.text(key::REFERENCE).to_owned();
            let message_id = random_uuid();
            let wish = Wish { wake_ready: true, ..Wish::check(&reference, &message_id) };
            // The same check as the binder: one binding with no message.
            let reach = if reference.is_empty() {
                None
            } else {
                self.bind_member(&wish, &context.with(&board.threads)).await.ok()
            };
            let has_target = matches!(reach, Some(Reach::Bound(_) | Reach::WakeReady));
            if let Some(Lossless::Object(card)) = &mut board.threads[index].hidden.next_step {
                card.insert("live".into(), Lossless::Bool(has_target && has_relay));
                card.insert("unavailable".into(), text(if has_target { RELAY_OFF } else { SESSION_CLOSED }));
            }
        }
        Ok(())
    }

    /// An open approval of a Waiting row that the reader does not show as one (a question wait hides the permission dialog) asks for action too, after
    /// the same grace as a reader wait. Its time is the request's own, for the read mark and the mute.
    fn raise_approvals(&self, board: &mut Board) {
        let now_ms = self.now() as f64;
        let mut due_at_ms = f64::INFINITY;
        for row in local_rows(&mut board.threads) {
            if row.text(key::STATE) != "waiting" || row.fields.get(key::ACTION_REQUIRED).is_some_and(truthy) {
                continue;
            }
            let requests = &self.options().requests;
            let approval = request_keys(row)
                .into_iter()
                .find_map(|(provider, id)| requests.for_session(provider, id, Some(RequestKind::Approval)));
            let Some(approval) = approval else { continue };
            let created_at_ms = approval.created_at_ms as f64;
            if now_ms >= created_at_ms + CLAUDE_APPROVAL_GRACE_MS {
                row.set(key::ACTION_REQUIRED, true);
                row.hidden.action_at_ms = created_at_ms;
            } else {
                due_at_ms = due_at_ms.min(created_at_ms + CLAUDE_APPROVAL_GRACE_MS);
            }
        }
        if due_at_ms < f64::INFINITY {
            check_at(board, due_at_ms);
        }
    }

    /// `canMessage` of the rows of this machine, also for the group export without phone access: it comes from one read of the registries.
    async fn set_message_state(&self, board: &mut Board, sources: &[AppSource], has_message_rows: bool) {
        let options = self.options();
        let members = options.group.as_ref().and_then(|group| group.known_member_ids());
        let is_checked = has_message_rows || members.is_some_and(|members| !members.is_empty());
        board.threads.iter_mut().for_each(Row::clear_message_state);
        if !is_checked {
            return;
        }
        let machine_id = (options.machine)().machine_id;
        let rows: Vec<&Row> = board.threads.iter().collect();
        let inboxes = self.inboxes(sources, &machine_id, &rows).await;
        let has_relay = self.has_relay();
        let reason = |row: &Row| {
            let status = inboxes.status(row);
            let is_ambiguous = || {
                let reference = row.fields.get(key::REFERENCE).and_then(Value::as_str);
                row.text(key::PROVIDER) == CLAUDE
                    && row.text(key::SURFACE) == "cli"
                    && ambiguous_claude_source(&board.threads, row.text(key::EXTERNAL_ID), reference)
            };
            match () {
                () if !status.is_supported || (status.is_live && is_ambiguous()) => Some("unsupported"),
                // A closed row of the app that ASB can wake takes a message: the send wakes it.
                () if !status.is_live && !row.flag(key::CAN_WAKE) => Some("not-live"),
                () if !has_relay => Some("relay"),
                () => None,
            }
        };
        let reasons: Vec<_> = board.threads.iter().map(|row| (!row.flag(key::REMOTE)).then(|| reason(row))).collect();
        for (row, reason) in board.threads.iter_mut().zip(reasons) {
            let Some(reason) = reason else { continue };
            // Without a phone, the fields are only for the group export.
            row.define_message_state(reason, has_message_rows);
            if has_message_rows && reason.is_none() {
                row.set(key::CAN_ATTACH, true);
            }
        }
    }

    /// Closes the phone requests that the PC answered.
    fn reconcile(&self, board: &Board) {
        let (requests, rows, none) = (&self.options().requests, &board.threads, HashSet::new());
        let (question, approval) = (RequestKind::Question, RequestKind::Approval);
        requests.reconcile("claude", question, &sessions(rows, |row| &row.question_sessions), &none);
        // A question wait can hide a permission dialog, so it neither keeps nor closes an open approval of its session.
        let waits = sessions(rows, |row| &row.question_wait_sessions);
        requests.reconcile("claude", approval, &sessions(rows, |row| &row.approval_sessions), &waits);
        requests.reconcile("opencode", approval, &sessions(rows, |row| &row.opencode_approval_sessions), &none);
        requests.reconcile("opencode", question, &sessions(rows, |row| &row.opencode_question_sessions), &none);
        let is_agy_question = |row: &&Row| {
            is_question_blocking(row) || (row.text(key::STATE) == "waiting" && row.flag(key::QUESTION_PENDING))
        };
        let agy = external_ids(rows_of(rows, "antigravity").filter(is_agy_question));
        requests.reconcile("antigravity", question, &agy, &none);
        let mcode = external_ids(rows_of(rows, "mcode").filter(|row| is_question_blocking(row)));
        requests.reconcile("mcode", question, &mcode, &none);
    }

    /// The hook writes its record just before it opens the approval, so any later hook event of the session ends it. An interrupted turn has no hook
    /// event: then the idle local row, from the mcode store, ends it.
    async fn close_mcode_approvals(&self, board: &Board) {
        let requests = &self.options().requests;
        let is_approval = |request: &crate::questions::OpenRequest| {
            request.provider == "mcode" && request.kind() == RequestKind::Approval
        };
        let mut open = requests.open_requests();
        open.retain(|request| is_approval(request));
        if open.is_empty() {
            return;
        }
        let mcode = self.0.mcode.clone();
        let records = scan_work(move || (mcode.hook_records)(())).await.unwrap_or_default();
        let records: HashMap<&str, _> = records.iter().map(|record| (&*record.conversation_id, record)).collect();
        let rows: HashMap<&str, &Row> =
            rows_of(&board.threads, "mcode").map(|row| (row.text(key::EXTERNAL_ID), row)).collect();
        for request in open {
            let (session, created_at_ms) = (&*request.session_key, request.created_at_ms as f64);
            let waits = records
                .get(session)
                .is_some_and(|record| record.state == AgyState::Question && record.state_at_ms <= created_at_ms);
            let is_idle = rows
                .get(session)
                .is_some_and(|row| row.text(key::STATE) == "idle" && row.ms(key::UPDATED_AT_MS) > created_at_ms);
            if !waits || is_idle {
                requests.close(&request.request_id);
            }
        }
    }

    fn close_codex_approvals(&self, board: &Board) {
        let requests = &self.options().requests;
        let mut open = requests.open_requests();
        open.retain(|request| request.provider == "codex" && request.kind() == RequestKind::Approval);
        // A scan that cannot read Codex has no rows of it, and that is not the end of a session.
        let is_unread = |entry: &ProviderEntry| entry.provider.as_deref() == Some("codex") && entry.status == "error";
        if open.is_empty() || board.providers.iter().any(is_unread) {
            return;
        }
        let local = external_ids(rows_of(&board.threads, "codex"));
        for request in open.iter().filter(|request| !local.contains(&*request.session_key)) {
            requests.close(&request.request_id);
        }
    }

    /// The baseline of the sounds keeps the marks of the rows of an offline member, so its return plays only what is new.
    fn play_sounds(&self, board: &Board, is_quiet: bool) {
        if let Some(sounds) = &mut *self.0.sounds.borrow_mut() {
            sounds.update(board.threads.iter().filter(|row| !row.hidden.offline_member), is_quiet);
        }
    }

    /// The marks from the group come after the sounds: what they change plays no sound and starts none.
    async fn sync_marks(&self, board: &mut Board) {
        let has_changed = match self.board_sync() {
            Some(sync) => sync.scan(board).await,
            None => false,
        };
        if !has_changed {
            return;
        }
        let now_ms = if board.generated_at_ms == 0.0 { js::now_ms() as f64 } else { board.generated_at_ms };
        board.threads.iter_mut().for_each(|row| self.tracker().apply(row, now_ms));
        board.pinned_order = Some(self.tracker().pinned_order());
        self.play_sounds(board, true);
    }

    /// The message relay runs.
    pub(crate) fn has_relay(&self) -> bool {
        self.options().relay.as_ref().is_some_and(|relay| relay.is_running())
    }
}
