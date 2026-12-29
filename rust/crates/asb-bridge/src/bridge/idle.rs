//! Inbound policy, held message rechecking, idle subscriptions, expiry timers,
//! and idle notice flushing for `Bridge`.

use std::io;
use std::rc::Rc;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::process::random_uuid;
use asb_core::program::log_error;
use rusqlite::{OptionalExtension as _, params};
use tokio::task::spawn_local;

use super::db::{MessageRow, cell_opt_i64, query_subscriptions, read_held, read_message, read_policy_text, sqlite_err};
use super::{Bridge, Policy, SUBSCRIPTION_LIFETIME_MS, object};

use crate::outbound::refresh_receiver;
use crate::peer::{Peer, SendError, find_peer_process, peer_address};

impl Bridge {
    /// Current inbound policy (`default`, `accept`, `hold`, or `refuse`).
    pub fn policy(&self) -> io::Result<Policy> {
        let text = self.with_db(read_policy_text)?;
        let value = text.as_deref().map(|t| Lossless::from(Units::from(t)));
        Policy::parse(value.as_ref())
    }

    pub(super) fn decision(&self) -> io::Result<Policy> {
        Ok(match self.policy()? {
            Policy::Default => Policy::Accept,
            other => other,
        })
    }

    /// Incoming held messages ordered oldest first.
    pub fn held(&self) -> io::Result<Vec<MessageRow>> {
        self.with_db(read_held)
    }

    /// Stores a new inbound policy, expires idle requests on `refuse`, rechecks held messages,
    /// flushes idle notices, and refreshes the receiver timer when called from another process.
    pub async fn set_policy(&self, policy: Policy) -> io::Result<()> {
        self.assert_active()?;
        self.run("UPDATE inbound_policy SET policy=? WHERE singleton=1", [policy.as_str()])?;
        let bridge = self.clone();
        self.exclusive(async move {
            if policy == Policy::Refuse {
                bridge.run("UPDATE idle_requests SET status='expired' WHERE status='waiting'", [])?;
            }
            bridge.recheck_held().await?;
            bridge.flush_idle().await
        })
        .await?;
        self.refresh_timers().await
    }

    async fn refresh_timers(&self) -> io::Result<()> {
        if self.0.owns_receiver.get() {
            return self.schedule_expiry();
        }
        let receiver = self.receiver()?;
        refresh_receiver(&self.0.config_dir, &receiver).await.map_err(|err| io::Error::other(err.to_string()))
    }

    async fn recheck_held(&self) -> io::Result<()> {
        for message in self.held()? {
            let decision = self.decision()?;
            if decision == Policy::Accept {
                self.deliver(&message).await?;
            } else if decision == Policy::Refuse {
                let changed =
                    self.run("UPDATE messages SET status='refused' WHERE id=? AND status='held'", [&message.id])?;
                if changed > 0 {
                    self.receipt(&message, "refused", "queue-full", message.status_reason.as_deref()).await;
                }
            }
        }
        self.schedule_expiry()
    }

    pub(super) fn subscribe(&self, id: &str, peer: &Peer, direction: &str) -> io::Result<bool> {
        let addr = peer_address(&peer.messaging_socket_path);
        let inserted = self.with_db(|db| {
            let exists: Option<i64> = db
                .query_row("SELECT 1 FROM idle_requests WHERE id=?", [id], |row| row.get(0))
                .optional()
                .map_err(sqlite_err)?;
            if exists.is_some() {
                return Ok(false);
            }
            let count: i64 = db
                .query_row(
                    "SELECT count(*) AS total FROM idle_requests WHERE direction=? AND status='waiting' AND peer_address<>?",
                    params![direction, addr],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sqlite_err)?
                .unwrap_or(0);
            if count >= 32 {
                return Err(io::Error::other("Idle subscription limit reached"));
            }
            db.execute(
                "INSERT OR REPLACE INTO idle_requests VALUES (?,?,?,?,?,'waiting',?)",
                params![id, peer.session_id, addr, peer.proc_start, direction, js::now_ms() + SUBSCRIPTION_LIFETIME_MS],
            )
            .map_err(sqlite_err)?;
            Ok(true)
        })?;
        if inserted {
            self.schedule_expiry()?;
        }
        Ok(inserted)
    }

    pub(super) async fn expire_subscriptions(&self) -> io::Result<()> {
        let expired = self.with_db(|db| {
            query_subscriptions(
                db,
                "SELECT * FROM idle_requests WHERE status IN ('waiting','unknown') AND expires_at<=?",
                js::now_ms(),
            )
        })?;
        for subscription in expired {
            let changed = self.run(
                "UPDATE idle_requests SET status='expired' WHERE id=? AND status IN ('waiting','unknown')",
                [&subscription.id],
            )?;
            if changed == 0 || subscription.direction != "out" {
                continue;
            }
            let id = random_uuid();
            let (session_id, _) = self.current_peer(
                &subscription.peer_id,
                Some(&subscription.peer_address),
                subscription.peer_start.as_deref(),
            );
            let text = js::stringify_lossless(&object([
                ("event", Units::from("idle_subscription_expired").into()),
                ("subscriptionId", Units::from(subscription.id.as_str()).into()),
                ("sessionId", Units::from(session_id.as_str()).into()),
                (
                    "message",
                    Units::from(
                        "No idle notice arrived before the 12-hour deadline. Do not keep waiting on this subscription.",
                    )
                    .into(),
                ),
            ]));
            let message = self.with_db(|db| {
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,kind) \
                     VALUES (?,?,'in',?,'pending','subscription-expired')",
                    params![id, subscription.peer_id, text],
                )
                .map_err(sqlite_err)?;
                read_message(db, &id)
            })?;
            if let Some(message) = message {
                self.deliver(&message).await?;
            }
        }
        self.schedule_expiry()
    }

    pub(super) fn schedule_expiry(&self) -> io::Result<()> {
        if let Some(handle) = self.0.expiry_timer.borrow_mut().take() {
            handle.abort();
        }
        let deadline = self.with_db(|db| {
            Ok(db
                .query_row(
                    "SELECT min(expires_at) AS deadline FROM idle_requests WHERE status IN ('waiting','unknown')",
                    [],
                    |row| Ok(cell_opt_i64(row, 0)),
                )
                .optional()
                .map_err(sqlite_err)?
                .flatten())
        })?;
        let Some(deadline) = deadline else { return Ok(()) };
        if self.0.closing.get() {
            return Ok(());
        }
        let delay_ms = deadline.saturating_sub(js::now_ms()).max(1) as u64;
        let weak = Rc::downgrade(&self.0);
        let handle = spawn_local(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let Some(inner) = weak.upgrade() else { return };
            let bridge = Bridge(inner);
            let task_bridge = bridge.clone();
            bridge
                .exclusive(async move {
                    if task_bridge.flush_idle().await.is_err() {
                        log_error("Idle expiry failed.");
                    }
                })
                .await;
        })
        .abort_handle();
        self.0.expiry_timer.replace(Some(handle));
        Ok(())
    }

    fn assert_active(&self) -> io::Result<()> {
        let active = self.with_db(|db| {
            db.query_row("SELECT 1 FROM lifecycle WHERE singleton=1 AND active=1", [], |row| row.get::<_, i64>(0))
                .optional()
                .map_err(sqlite_err)
        })?;
        if active.is_none() {
            return Err(io::Error::other("This task has no active receiver"));
        }
        let _ = self.receiver()?;
        Ok(())
    }

    pub async fn flush_idle(&self) -> io::Result<()> {
        if self.0.closing.get() {
            return Ok(());
        }
        self.expire_subscriptions().await?;
        if self.0.closing.get()
            || self.policy()? == Policy::Refuse
            || !self.held()?.is_empty()
            || self.0.incoming_messages.get() > 0
        {
            return Ok(());
        }
        let pending = self.with_db(|db| {
            query_subscriptions(
                db,
                "SELECT * FROM idle_requests WHERE direction='in' AND status='waiting' AND expires_at>?",
                js::now_ms(),
            )
        })?;
        if pending.is_empty() {
            return Ok(());
        }
        let _ = self.sync_inputs().await?;
        if self.unread_count()? > 0 || self.0.host.runtime().await?.status != "idle" {
            return Ok(());
        }
        for subscription in pending {
            let claimed = self.run(
                "UPDATE idle_requests SET status='submitting' WHERE id=? AND status='waiting'",
                [&subscription.id],
            )?;
            if claimed == 0 {
                continue;
            }
            // Keep the post-send policy check and UPDATE inside the same Result block as the write
            // so any error writes `unknown` and proceeds to the next subscription.
            let step: Result<(), SendError> = async {
                let peer = find_peer_process(
                    &self.0.config_dir,
                    &subscription.peer_address,
                    subscription.peer_start.as_deref(),
                )?;
                let updated_at = self.runtime()?.updated_at;
                let mut fields = vec![
                    ("action", Lossless::from(Units::from("peer_idle_notice"))),
                    ("orig_msg_id", Units::from(subscription.id.as_str()).into()),
                    ("state", Units::from("idle").into()),
                ];
                if let Some(finished_at) = updated_at {
                    fields.push(("finished_at", Lossless::Number(finished_at as f64)));
                }
                let check = || self.can_notify_idle();
                let sent = self.control(&peer, fields, Some(&check)).await?;
                let next = if sent {
                    "sent"
                } else if self.policy()? == Policy::Refuse {
                    "expired"
                } else {
                    "waiting"
                };
                self.run("UPDATE idle_requests SET status=? WHERE id=?", params![next, subscription.id])?;
                Ok(())
            }
            .await;
            if step.is_err() {
                self.run("UPDATE idle_requests SET status='unknown' WHERE id=?", [&subscription.id])?;
            }
        }
        Ok(())
    }

    pub fn can_notify_idle(&self) -> io::Result<bool> {
        Ok(!self.0.closing.get()
            && self.runtime()?.status == "idle"
            && self.policy()? != Policy::Refuse
            && self.held()?.is_empty()
            && self.0.incoming_messages.get() == 0
            && self.unread_count()? == 0)
    }
}
