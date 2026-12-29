//! What the switchboard gives its server and the machine group: the marks, the sources, the usage, and the routes of the agents.

use std::io;
use std::rc::Rc;

use asb_core::hook_install::{PermissionRequestHook, phone_hook_launcher};
use asb_core::js::{self, Lossless};
use asb_core::machine_group::{object, text, text_of};
use asb_core::sources::{AppSource, SourceError};
use asb_core::usage::buckets::Period;
use asb_core::usage::ledger::ExportDocument;
use serde_json::Value;
use tokio::task::spawn_blocking;

use super::{Switchboard, export_all, session_titles};
use crate::HttpError;
use crate::binder::{BoundIo, NotBound, Reach, Wish};
use crate::board_sync::{BoardReply, SyncMark};
use crate::group::{GroupServer, MemberChat, MemberMessage, PeerDevice, Reply};
use crate::pending::{Mark, PinMove};
use crate::relay::ExactSend;
use crate::server::{
    AgentActions, BoardRow, BoundRequest, HookStatus, ListRequest, MemberSend, Outcome, PinChange, ResolveRequest,
    RowActions, SourceActions, TaskCaller, UsageActions,
};
use crate::snapshot::SharedBoard;
use crate::targets::{
    Bound, Caller, GroupMember, ListedPeer, Refusal, Send, bind_local_target, member_target, not_sent_message,
    references_for_list,
};
use crate::tasks::catch_panic;
use crate::usage::LocalFuture;

fn internal(error: impl std::fmt::Display) -> HttpError {
    HttpError::new(500, error.to_string())
}

/// The JSON of a reply of `targets`, or of its refusal.
fn json_of<T: serde::Serialize>(reply: &T) -> Result<Lossless, HttpError> {
    serde_json::to_value(reply).map(Lossless::from).map_err(internal)
}

fn reply_of<T: serde::Serialize>(reply: Result<T, Refusal>) -> Result<Lossless, HttpError> {
    match reply {
        Ok(reply) => json_of(&reply),
        Err(refusal) => json_of(&refusal),
    }
}

fn caller_of(caller: &TaskCaller) -> Caller<'_> {
    Caller { config_dir: &caller.config_dir, runtime_session_id: &caller.runtime_session_id }
}

/// `{ peers: [{ machineId, sessionId }] }`
fn listed_peers(remote: &Lossless) -> Vec<ListedPeer> {
    let Some(Lossless::Array(peers)) = remote.get("peers") else { return Vec::new() };
    let peer = |peer: &Lossless| {
        Some(ListedPeer { machine_id: text_of(peer.get("machineId"))?, session_id: text_of(peer.get("sessionId"))? })
    };
    peers.iter().filter_map(peer).collect()
}

/// The mark as it goes to the other machines. A discard stays on this machine.
fn sync_mark(mark: Mark, now_ms: i64) -> Option<SyncMark> {
    Some(match mark {
        Mark::Read => SyncMark::Read { is_unread: false },
        Mark::Unread => SyncMark::Read { is_unread: true },
        Mark::Drawer { until_ms } => {
            SyncMark::Drawer { is_in: until_ms.is_some(), until_ms: until_ms.unwrap_or_default() }
        }
        Mark::Mute { until_ms } => SyncMark::Mute {
            is_on: until_ms.is_some(),
            until_ms: until_ms.unwrap_or_default(),
            muted_at_ms: if until_ms.is_some() { now_ms as f64 } else { 0.0 },
        },
        Mark::Discard { .. } => return None,
    })
}

impl Switchboard {
    /// Marks a row of this machine's board, and saves the mark.
    pub(super) async fn set_mark(&self, place: &BoardRow, mark: Mark, now_ms: i64) -> Result<(), HttpError> {
        let tracker = self.tracker();
        tracker.load().await;
        tracker.mark(&place.row(), mark, now_ms as f64)?;
        tracker.save().await;
        // The end of the time in the drawer counts from the click.
        let apply_ms = if matches!(mark, Mark::Drawer { .. }) { now_ms } else { self.now() };
        tracker.apply(&mut place.row_mut(), apply_ms as f64);
        Ok(())
    }

    /// Sends an action of the user to the group.
    pub(super) async fn record(&self, place: &BoardRow, mark: Option<SyncMark>, with_pin_order: bool) {
        if let Some(sync) = self.board_sync() {
            let id = place.row().text(asb_core::row::key::ID).to_owned();
            // The pushes go on alone.
            drop(sync.record(&id, mark, with_pin_order).await);
        }
    }

    pub(super) async fn panel_machines(&self) -> Vec<GroupMember> {
        let machine = (self.options().machine)();
        let own = GroupMember { machine_id: machine.machine_id, name: machine.name, is_online: true, is_self: true };
        let members = match &self.options().group {
            Some(group) => group.status().await.map(|status| status.members).unwrap_or_default(),
            None => Vec::new(),
        };
        let mut members: Vec<_> = members.into_iter().filter(|member| !member.is_self).collect();
        let sort_key = |member: &GroupMember| format!("{}\0{}", member.name.to_lowercase(), member.machine_id);
        members.sort_by(|a, b| js::utf16_compare(&sort_key(a), &sort_key(b)));
        [own].into_iter().chain(members).collect()
    }

    /// The state of the phone hook in the profile of each source of its app.
    pub(super) fn hook_status(
        &self,
        hook: &'static PermissionRequestHook,
        targets: fn(&[AppSource]) -> Vec<String>,
    ) -> HookStatus {
        let board = self.clone();
        Rc::new(move || {
            let board = board.clone();
            Box::pin(async move {
                let sources = board.sources().await?;
                let (env, platform) = (board.options().env.clone(), board.options().platform);
                let read = move || {
                    let launcher = phone_hook_launcher(&env, platform)?;
                    Ok(hook.status(&targets(&sources), &launcher, platform))
                };
                spawn_blocking(read).await?
            })
        })
    }

    /// Other sources: no reader keeps anything of the old ones.
    async fn sources_changed(&self) -> io::Result<()> {
        let sources = self.sources().await?;
        self.0.readers.readers.retain(&sources, &self.options().home);
        self.0.readers.readers.invalidate_all();
        Ok(())
    }
}

impl RowActions for Switchboard {
    fn mark(&self, row: BoardRow, mark: Mark, now_ms: i64) -> Outcome<()> {
        let board = self.clone();
        Box::pin(async move {
            let is_remote = row.row().flag(asb_core::row::key::REMOTE);
            if matches!(mark, Mark::Discard { .. }) && is_remote {
                const REFUSED: &str = "Mark read when done does not work on a session on another machine.";
                return Err(HttpError::new(400, REFUSED).exposed());
            }
            board.set_mark(&row, mark, now_ms).await?;
            if let Some(mark) = sync_mark(mark, now_ms) {
                board.record(&row, Some(mark), false).await;
            }
            Ok(())
        })
    }

    fn pin(&self, row: BoardRow, change: PinChange) -> Outcome<Vec<String>> {
        let board = self.clone();
        Box::pin(async move {
            let id = row.row().text(asb_core::row::key::ID).to_owned();
            let tracker = board.tracker();
            tracker.load().await;
            let pin = match &change {
                PinChange::Pin | PinChange::Unpin => {
                    let is_pinned = change == PinChange::Pin;
                    tracker.set_pinned(&id, is_pinned)?;
                    Some(SyncMark::Pin { is_pinned })
                }
                PinChange::Up => tracker.move_pin(&id, PinMove::Up).map(|()| None)?,
                PinChange::Down => tracker.move_pin(&id, PinMove::Down).map(|()| None)?,
                PinChange::Before(target) => tracker.move_pin(&id, PinMove::Before(target)).map(|()| None)?,
                PinChange::After(target) => tracker.move_pin(&id, PinMove::After(target)).map(|()| None)?,
            };
            tracker.save().await;
            let order = tracker.pinned_order();
            tracker.apply(&mut row.row_mut(), board.now() as f64);
            board.record(&row, pin, true).await;
            Ok(order)
        })
    }

    fn set_persistent_unread(&self, is_on: bool, board: SharedBoard) -> Outcome<()> {
        let tracker = self.tracker().clone();
        Box::pin(async move {
            tracker.load().await;
            tracker.set_persistent_unread(is_on, &mut board.borrow_mut());
            tracker.save().await;
            Ok(())
        })
    }
}

impl SourceActions for Switchboard {
    fn list(&self, board: SharedBoard) -> Outcome<Lossless> {
        let registry = self.options().registry.registry.clone();
        Box::pin(async move {
            let (providers, rows) = {
                let board = board.borrow();
                (board.providers.clone(), board.threads.clone())
            };
            spawn_blocking(move || registry.report(&providers, &rows)).await.map_err(internal)
        })
    }

    fn update(&self, source: Lossless, expected_revision: Option<String>) -> LocalFuture<Result<String, SourceError>> {
        let (board, saved) = (self.clone(), self.options().registry.update(source, expected_revision));
        Box::pin(async move {
            let revision = saved.await?;
            board.sources_changed().await?;
            Ok(revision)
        })
    }

    fn remove(&self, id: String, expected_revision: Option<String>) -> LocalFuture<Result<String, SourceError>> {
        let (board, saved) = (self.clone(), self.options().registry.remove(id, expected_revision));
        Box::pin(async move {
            let revision = saved.await?;
            board.sources_changed().await?;
            Ok(revision)
        })
    }
}

impl UsageActions for Switchboard {
    fn report(&self, period: Period) -> Outcome<Value> {
        let board = self.clone();
        Box::pin(async move {
            let usage = board.usage();
            usage.ready().await;
            let members = async {
                match &board.options().group {
                    Some(group) => group.activity(period).await,
                    None => Vec::new(),
                }
            };
            let (members, titles) = tokio::join!(members, session_titles(&board.0.server));
            let members: Vec<_> = members.iter().map(|member| member.usage()).collect();
            Ok(usage.report(period, &members, &|app, id| titles.title_of(app, id)))
        })
    }

    fn export_all(&self) -> Outcome<ExportDocument> {
        Box::pin(export_all(self.options().group.clone(), self.usage().clone()))
    }

    fn import_all(&self, document: Value) -> Outcome<Value> {
        let usage = self.usage().clone();
        Box::pin(async move { usage.import_all(document).await })
    }
}

impl AgentActions for Switchboard {
    fn resolve_session(&self, request: ResolveRequest, board: SharedBoard) -> Outcome<Lossless> {
        let switchboard = self.clone();
        Box::pin(async move {
            let rows = switchboard.request_board(&board).await.map_err(internal)?;
            match switchboard.resolve(&request, &rows).await {
                Err(refusal) => json_of(&refusal),
                Ok((resolved, name)) => {
                    let mut reply = json_of(&resolved)?;
                    if let (Lossless::Object(reply), Some(name)) = (&mut reply, name) {
                        reply.insert("sendName".into(), Lossless::String(name));
                    }
                    Ok(reply)
                }
            }
        })
    }

    fn open_session(&self, request: ResolveRequest, board: SharedBoard) -> Outcome<Lossless> {
        let switchboard = self.clone();
        Box::pin(async move {
            let rows = switchboard.request_board(&board).await.map_err(internal)?;
            let reply = catch_panic(switchboard.open_session_reply(&request, &rows)).await;
            reply.ok_or_else(|| internal("The open stopped."))
        })
    }

    fn resolve_bound(&self, request: BoundRequest, board: SharedBoard) -> Outcome<Lossless> {
        let switchboard = self.clone();
        Box::pin(async move {
            let rows = switchboard.request_board(&board).await.map_err(internal)?;
            let context = rows.context.with(&rows.threads);
            let BoundRequest { reference, caller, message_id, remaining_ms, skills } = &request;
            let wish = Wish { remaining_ms: *remaining_ms, ..Wish::check(reference, message_id) };
            let send = Send { message_id: Some(message_id), remaining_ms: *remaining_ms };
            let io = BoundIo(&switchboard);
            let bind = async || -> Result<Bound, Refusal> {
                bind_local_target(reference, caller_of(caller), *skills, send, &context, &io).await
            };
            match switchboard.bind_or_wake(&wish, &context, bind).await {
                Ok(Reach::Bound(bound)) => json_of(&bound),
                Ok(Reach::WakeReady) => Err(internal("A send got no target.")),
                Err(NotBound { code, message }) => Ok(object([
                    ("apiVersion", Lossless::Number(1.0)),
                    ("ok", Lossless::Bool(false)),
                    ("code", text(code)),
                    ("message", text(&message)),
                ])),
            }
        })
    }

    fn list_references(&self, request: ListRequest, board: SharedBoard) -> Outcome<Lossless> {
        let switchboard = self.clone();
        Box::pin(async move {
            let rows = switchboard.request_board(&board).await.map_err(internal)?;
            let peers = switchboard.options().relay.as_ref().map(|relay| listed_peers(&relay.remote_peers()));
            let (caller, context) = (caller_of(&request.caller), rows.context.with(&rows.threads));
            let (io, peers) = (BoundIo(&switchboard), peers.unwrap_or_default());
            reply_of(references_for_list(caller, request.skills, request.is_compact, &context, &io, &peers).await)
        })
    }

    fn send_member(&self, request: MemberSend, board: SharedBoard) -> Outcome<Lossless> {
        let started_at_ms = js::now_ms();
        let switchboard = self.clone();
        Box::pin(async move {
            let MemberSend { reference, caller, mode, message, remaining_ms } = request;
            let message_id = message.get("msgId").cloned().unwrap_or(Lossless::Null);
            let reply = |outcome: &str, code: Option<&str>| {
                let start = [
                    ("apiVersion", Lossless::Number(1.0)),
                    ("pid", Lossless::Number(f64::from(std::process::id()))),
                    ("msgId", message_id),
                    ("outcome", text(outcome)),
                ];
                let reason = code.into_iter().flat_map(|code| {
                    let message = not_sent_message(code).map(|message| ("message", text(message)));
                    [("code", text(code))].into_iter().chain(message)
                });
                object(start.into_iter().chain(reason))
            };
            let not_sent = |code| ("not-sent", Some(code));
            let rows = switchboard.request_board(&board).await.map_err(internal)?;
            let context = rows.context.with(&rows.threads);
            let io = BoundIo(&switchboard);
            let target = match member_target(&reference, caller_of(&caller), &context, &io).await {
                Ok(target) => target,
                Err(refusal) => {
                    let (outcome, code) = not_sent(refusal.code);
                    return Ok(reply(outcome, code));
                }
            };
            let Some(relay) = &switchboard.options().relay else {
                let (outcome, code) = not_sent("unknown-machine");
                return Ok(reply(outcome, code));
            };
            let sender = object([
                ("sessionId", text(&caller.runtime_session_id)),
                ("name", Lossless::String(target.name)),
                ("mode", text(&mode)),
                ("agent", text("codex")),
            ]);
            let used_ms = (js::now_ms() - started_at_ms) as f64;
            let send = ExactSend {
                identity: target.identity,
                sender,
                message,
                remaining_ms: (remaining_ms - used_ms).max(0.0) as i64,
                return_to: target.return_to,
                receipt_reference: Some(reference),
            };
            let outcome = relay.send_exact(send).await;
            Ok(reply(outcome.name(), outcome.reason()))
        })
    }
}

/// The member routes of the group.
impl GroupServer for Switchboard {
    fn dashboard(&self, force: bool) -> LocalFuture<Result<(), HttpError>> {
        let board = self.server().dashboard(force);
        Box::pin(async move { board.await.map(drop).map_err(internal) })
    }

    fn phone_approval_recently_seen(&self) -> LocalFuture<bool> {
        let server = self.server().clone();
        Box::pin(async move { server.phone_approval_recently_seen().await.unwrap_or_default() })
    }

    fn has_open_phone_requests(&self) -> bool {
        self.server().has_open_phone_requests()
    }

    fn has_running_wake(&self) -> bool {
        self.wake().is_running()
    }

    fn open_requests(&self, row: &asb_core::row::Row) -> Vec<Lossless> {
        self.server().open_requests(row)
    }

    fn answer_local_thread(&self, thread_id: &str, answer: Lossless, device: Option<PeerDevice>) -> Option<Reply> {
        self.server().answer_local_thread(thread_id, answer, device)
    }

    fn chat_member(&self, chat: MemberChat) -> Option<Reply> {
        Some(self.server().chat_member(chat))
    }

    fn message_member(&self, message: MemberMessage) -> Option<Reply> {
        Some(self.server().message_member(message))
    }

    fn activity_member(&self, period: Period) -> LocalFuture<Result<Option<String>, HttpError>> {
        let messages = self.0.messages.clone();
        Box::pin(async move { Ok(Some(js::stringify(&messages.member_reply(period).await.map_err(internal)?))) })
    }

    fn board_pull(&self, machine_id: &str) -> LocalFuture<()> {
        let (sync, machine_id) = (self.board_sync().cloned(), machine_id.to_owned());
        crate::tasks::run_to_end(async move {
            if let Some(sync) = sync {
                sync.pull(&machine_id).await;
            }
        })
    }

    fn board_resume(&self) -> LocalFuture<()> {
        let sync = self.board_sync().cloned();
        Box::pin(async move {
            if let Some(sync) = sync {
                sync.resume().await;
            }
        })
    }

    fn board_peer_push(&self, value: Lossless, caller_id: &str) -> Option<LocalFuture<BoardReply>> {
        let (sync, caller_id) = (self.board_sync()?.clone(), caller_id.to_owned());
        Some(Box::pin(async move { sync.peer_push(&value, &caller_id).await }))
    }

    fn board_peer_pull(&self, since_ms: i64) -> Option<LocalFuture<BoardReply>> {
        let sync = self.board_sync()?.clone();
        Some(Box::pin(async move { sync.peer_pull(since_ms as f64).await }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_mute_that_starts_has_a_start_for_the_group() {
        let mute = |until_ms| sync_mark(Mark::Mute { until_ms }, 7);
        assert_eq!(mute(Some(0.0)), Some(SyncMark::Mute { is_on: true, until_ms: 0.0, muted_at_ms: 7.0 }));
        assert_eq!(mute(None), Some(SyncMark::Mute { is_on: false, until_ms: 0.0, muted_at_ms: 0.0 }));
        assert_eq!(sync_mark(Mark::Discard { is_on: true, is_next: false }, 7), None);
    }
}
