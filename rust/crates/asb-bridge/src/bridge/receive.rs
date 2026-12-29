//! Inbound frame handling, routing, guard admission, host delivery, input sync,
//! and peer receipt generation for `Bridge`.

use std::io;
use std::rc::Rc;

use asb_core::js::{self, Lossless, Units};
use asb_core::process::random_uuid;
use indexmap::IndexMap;
use rusqlite::{OptionalExtension as _, params};

use super::db::{
    MessageRow, cell_opt_text, cell_text, deferred_transaction, immediate_transaction, query_messages, read_message,
    sqlite_err, unread_count,
};
use super::{Bridge, Policy, message_body};

use crate::delivery::{PASTE_UNVERIFIED, peer_header};
use crate::guard::admit;
use crate::host::{AgyQueue, Delivery, DeliveryError, Inputs};
use crate::peer::{
    Frame, FrameKind, Peer, account_receipt, find_peer_process, hop_chain, peer_address, peers, sender_mode,
    verify_phone_input,
};
use crate::platform::process_start;
use crate::zod::list_of;

impl Bridge {
    pub(super) async fn sync_inputs(&self) -> io::Result<Inputs> {
        let awaiting = self.with_db(|db| {
            let mut stmt = db
                .prepare("SELECT desktop_input_id FROM messages WHERE direction='in' AND awaiting_input=1")
                .map_err(sqlite_err)?;
            let rows = stmt.query_map([], |row| Ok(cell_opt_text(row, 0))).map_err(sqlite_err)?;
            let mut ids = Vec::new();
            for row in rows {
                if let Some(id) = row.map_err(sqlite_err)?.filter(|id| !id.is_empty()) {
                    ids.push(id);
                }
            }
            Ok(ids)
        })?;
        let inputs = self.0.host.inputs(awaiting).await?;
        let uses_agy = self.uses_agy_queue()?;
        let (delivered, withdrawn) = self.with_db(|db| {
            deferred_transaction(db, || {
                let mut delivered = Vec::new();
                for input in &inputs.consumed {
                    if uses_agy {
                        let released = db
                            .query_row(
                                "SELECT * FROM messages WHERE direction='in' AND desktop_input_id=? \
                                 AND status='accepted' AND released_from_hold=1 AND awaiting_input=1",
                                [&input.client_id],
                                MessageRow::from_row,
                            )
                            .optional()
                            .map_err(sqlite_err)?;
                        if let Some(row) = released {
                            delivered.push(row);
                        }
                    }
                    db.execute(
                        "UPDATE messages SET awaiting_input=0,expires_at=NULL,native_input_id=? \
                         WHERE direction='in' AND (desktop_input_id=? OR native_input_id=?) \
                         AND status IN ('submitting','started','steered','accepted','unknown')",
                        params![input.id, input.client_id, input.id],
                    )
                    .map_err(sqlite_err)?;
                }
                for input in &inputs.lost {
                    db.execute(
                        "UPDATE messages SET status='unknown',awaiting_input=0,expires_at=NULL \
                         WHERE direction='in' AND desktop_input_id=? AND status='accepted'",
                        [&input.client_id],
                    )
                    .map_err(sqlite_err)?;
                }
                let mut withdrawn = Vec::new();
                for item in &inputs.withdrawn {
                    let reason = item.reason.as_deref().unwrap_or("delivery-refused");
                    let mut stmt = db
                        .prepare(
                            "UPDATE messages SET status='dropped',drop_reason=?,awaiting_input=0,expires_at=NULL \
                             WHERE direction='in' AND desktop_input_id=? AND status='accepted' RETURNING *",
                        )
                        .map_err(sqlite_err)?;
                    let rows = stmt
                        .query_map(params![reason, item.input.client_id], MessageRow::from_row)
                        .map_err(sqlite_err)?;
                    for row in rows {
                        withdrawn.push(row.map_err(sqlite_err)?);
                    }
                }
                Ok((delivered, withdrawn))
            })
        })?;
        for message in &delivered {
            self.receipt(message, "delivered", "queue-full", message.status_reason.as_deref()).await;
        }
        for message in &withdrawn {
            let drop_reason = message.drop_reason.as_deref().unwrap_or("delivery-refused");
            let reason = (drop_reason == "paste-unverified").then_some(PASTE_UNVERIFIED);
            self.receipt(message, "dropped", drop_reason, reason).await;
        }
        Ok(inputs)
    }

    pub(super) async fn receive(&self, frame: Frame) -> io::Result<()> {
        if self.0.closing.get() {
            return Ok(());
        }
        let Some(from) = frame.text("from") else { return Ok(()) };
        let peer = peers(&self.0.config_dir)?
            .into_iter()
            .find(|peer| peer.session_id != self.0.thread_id && from == peer_address(&peer.messaging_socket_path));
        let Some(peer) = peer else { return Ok(()) };
        if let Some(expected_start) = peer.proc_start.as_deref().filter(|s| !s.is_empty())
            && process_start(peer.pid).await? != expected_start
        {
            return Ok(());
        }
        if let Some(target) = frame.text("session_id")
            && target != self.0.thread_id
        {
            return Ok(());
        }
        match frame.kind {
            FrameKind::PhoneInput => {
                if verify_phone_input(&frame, &peer, &self.0.thread_id)
                    && let (Some(msg_id), Some(text)) = (frame.text("msg_id"), frame.units("text"))
                {
                    self.accept_incoming(&msg_id, &peer, &text.to_string_lossy(), None, "message", true).await?;
                }
            }
            FrameKind::MessageStatus => {
                let raw_status = frame.text("status").unwrap_or_default();
                let status_detail = frame.text("status_detail");
                let status = if raw_status == "expired" && status_detail.as_deref() == Some("refused") {
                    "refused"
                } else {
                    raw_status.as_str()
                };
                let mut ids = Vec::new();
                if let Some(orig) = frame.text("orig_msg_id") {
                    ids.push(orig);
                }
                if status == "dropped" {
                    for item in list_of(frame.value(), "dropped_msg_ids") {
                        if let Lossless::String(id) = item {
                            let id = id.to_string_lossy();
                            if !ids.contains(&id) {
                                ids.push(id);
                            }
                        }
                    }
                }
                let drop_reason = frame.text("drop_reason");
                let reason = frame.text("reason");
                for id in ids {
                    let previous = self.with_db(|db| {
                        let prev = db
                            .query_row(
                                "SELECT status FROM messages WHERE id=? AND peer_address=? AND peer_start IS ? \
                                 AND direction='out' AND status IN ('submitting','socket-written','unknown','held')",
                                params![id, from, peer.proc_start],
                                |row| Ok(cell_text(row, 0)),
                            )
                            .optional()
                            .map_err(sqlite_err)?;
                        if prev.is_some() {
                            db.execute(
                                "UPDATE messages SET status=?,drop_reason=?,status_reason=? WHERE id=?",
                                params![status, drop_reason, reason, id],
                            )
                            .map_err(sqlite_err)?;
                        }
                        Ok(prev)
                    })?;
                    if let Some(previous) = previous {
                        account_receipt(&peer, status, &previous);
                    }
                }
            }
            FrameKind::NotifyWhenIdle => {
                if self.policy()? == Policy::Refuse {
                    return Ok(());
                }
                let Some(msg_id) = frame.text("msg_id") else { return Ok(()) };
                if !self.subscribe(&msg_id, &peer, "in")? {
                    return Ok(());
                }
                self.flush_idle().await?;
            }
            FrameKind::IdleNotice => {
                let Some(orig_id) = frame.text("orig_msg_id") else { return Ok(()) };
                let consumed = self.run(
                    "UPDATE idle_requests SET status='received' WHERE id=? AND direction='out' \
                     AND peer_address=? AND peer_start IS ? AND status IN ('waiting','unknown') AND expires_at>?",
                    params![orig_id, from, peer.proc_start, js::now_ms()],
                )?;
                if consumed == 0 {
                    return Ok(());
                }
                let id = frame.text("msg_id").unwrap_or_else(random_uuid);
                let state = match frame.text("state").as_deref() {
                    Some("idle") => "idle",
                    Some("exited") => "exited",
                    _ => "unavailable",
                };
                let mut notice = IndexMap::new();
                notice.insert("event".into(), Units::from("peer_idle_notice").into());
                notice.insert("state".into(), Units::from(state).into());
                notice.insert("subscriptionId".into(), Units::from(orig_id.as_str()).into());
                if let Some(finished_at) = frame.value().get("finished_at") {
                    notice.insert("finishedAt".into(), finished_at.clone());
                }
                if let Some(detail) = frame.value().get("detail") {
                    notice.insert("detail".into(), detail.clone());
                }
                let text = js::stringify_lossless(&Lossless::Object(notice));
                let from_mode = frame.text("from_mode");
                self.accept_incoming(&id, &peer, &text, from_mode.as_deref(), "idle-notice", false).await?;
            }
            FrameKind::User => {
                let Some(msg_id) = frame.text("msg_id") else { return Ok(()) };
                let Some(content) = frame.content() else { return Ok(()) };
                let content_str = content.to_string_lossy();
                let has_attachments = !list_of(frame.value(), "file_attachments").is_empty();
                if has_attachments {
                    let stored = self.with_db(|db| {
                        let changes = db
                            .execute(
                                "INSERT OR IGNORE INTO messages \
                                 (id,peer_id,direction,text,status,peer_address,peer_start,kind,status_reason) \
                                 VALUES (?,?,'in',?,'refused',?,?,'message',?)",
                                params![
                                    msg_id,
                                    peer.session_id,
                                    content_str,
                                    from,
                                    peer.proc_start,
                                    "File attachments are unsupported; send plain text or a shared filesystem path."
                                ],
                            )
                            .map_err(sqlite_err)?;
                        if changes > 0 { read_message(db, &msg_id) } else { Ok(None) }
                    })?;
                    if let Some(message) = stored {
                        self.receipt(&message, "refused", "queue-full", message.status_reason.as_deref()).await;
                    }
                    return Ok(());
                }
                let mode = sender_mode(&content_str);
                self.accept_incoming(&msg_id, &peer, &content_str, mode.as_deref(), "message", false).await?;
            }
        }
        Ok(())
    }

    async fn accept_incoming(
        &self,
        id: &str,
        peer: &Peer,
        text: &str,
        mode: Option<&str>,
        kind: &str,
        phone: bool,
    ) -> io::Result<()> {
        let addr = peer_address(&peer.messaging_socket_path);
        let message = self.with_db(|db| {
            let changes = db
                .execute(
                    "INSERT OR IGNORE INTO messages \
                     (id,peer_id,direction,text,status,peer_address,peer_start,from_mode,kind,phone_input) \
                     VALUES (?,?,'in',?,'pending',?,?,?,?,?)",
                    params![id, peer.session_id, text, addr, peer.proc_start, mode, kind, i64::from(phone)],
                )
                .map_err(sqlite_err)?;
            if changes == 0 {
                return Ok(None);
            }
            read_message(db, id)
        })?;
        if let Some(message) = message {
            self.route(&message).await?;
        }
        Ok(())
    }

    pub(super) async fn route(&self, message: &MessageRow) -> io::Result<()> {
        if message.phone_input != 0 {
            return self.deliver(message).await;
        }
        let decision = self.decision()?;
        if decision == Policy::Accept {
            return self.deliver(message).await;
        }
        if message.kind == "idle-notice" {
            let status = if decision == Policy::Hold { "recorded" } else { "refused" };
            self.run(
                "UPDATE messages SET status=?,text='' WHERE id=? AND status='pending'",
                params![status, message.id],
            )?;
            return Ok(());
        }
        let status = if decision == Policy::Hold { "held" } else { "refused" };
        self.run(
            "UPDATE messages SET status=?,expires_at=NULL WHERE id=? AND status='pending'",
            params![status, message.id],
        )?;
        self.receipt(message, status, "queue-full", message.status_reason.as_deref()).await;
        let overflow = self.with_db(|db| {
            query_messages(
                db,
                "SELECT * FROM messages WHERE direction='in' AND status='held' \
                 ORDER BY created_at DESC,rowid DESC LIMIT -1 OFFSET 100",
            )
        })?;
        for old in &overflow {
            self.run("UPDATE messages SET status='dropped' WHERE id=? AND status='held'", [&old.id])?;
            self.receipt(old, "dropped", "queue-full", old.status_reason.as_deref()).await;
        }
        self.schedule_expiry()?;
        Ok(())
    }

    pub(super) async fn receipt(&self, message: &MessageRow, status: &str, drop_reason: &str, reason: Option<&str>) {
        if message.kind != "message" {
            return;
        }
        let Some(address) = message.peer_address.as_deref() else { return };
        let Ok(peer) = find_peer_process(&self.0.config_dir, address, message.peer_start.as_deref()) else { return };
        let mut extra = vec![
            ("action", Lossless::from(Units::from("peer_message_status"))),
            ("orig_msg_id", Units::from(message.id.as_str()).into()),
            ("status", Units::from(if status == "refused" { "expired" } else { status }).into()),
        ];
        if status == "refused" {
            extra.push(("status_detail", Units::from("refused").into()));
        }
        if let Some(reason) = reason.filter(|r| !r.is_empty()) {
            extra.push(("reason", Units::from(reason).into()));
        }
        if status == "dropped" {
            extra.push(("drop_reason", Units::from(drop_reason).into()));
            extra.push(("dropped_msg_ids", Lossless::Array(vec![Units::from(message.id.as_str()).into()])));
        }
        let _ = self.control(&peer, extra, None).await;
    }

    pub(super) fn current_peer(
        &self,
        peer_id: &str,
        peer_address: Option<&str>,
        peer_start: Option<&str>,
    ) -> (String, Option<Units>) {
        if let Some(address) = peer_address
            && let Ok(peer) = find_peer_process(&self.0.config_dir, address, peer_start)
        {
            return (peer.session_id, Some(peer.name));
        }
        (peer_id.to_owned(), None)
    }

    pub(super) async fn deliver(&self, message: &MessageRow) -> io::Result<()> {
        let body = message_body(message).to_owned();
        if message.kind == "message" && self.sync_inputs().await.is_err() {
            let changed = self.run(
                "UPDATE messages SET status='dropped',drop_reason='delivery-refused',awaiting_input=0 \
                 WHERE id=? AND status IN ('pending','held')",
                [&message.id],
            )?;
            if changed > 0 {
                self.receipt(message, "dropped", "delivery-refused", message.status_reason.as_deref()).await;
            }
            return Ok(());
        }
        let input_id = random_uuid();
        let is_message = message.kind == "message";
        let released_from_hold = i64::from(self.uses_agy_queue()? && message.status == "held");
        let claim = self.with_db(|db| {
            immediate_transaction(db, || {
                let full = is_message && unread_count(db)? >= 50;
                let status = if full { "dropped" } else { "submitting" };
                let awaiting = i64::from(!full && is_message);
                let drop_reason = full.then_some("queue-full");
                let desktop_id = (!full).then_some(input_id.as_str());
                let changes = db
                    .execute(
                        "UPDATE messages SET status=?,awaiting_input=?,drop_reason=?,desktop_input_id=?,released_from_hold=? \
                         WHERE id=? AND status IN ('pending','held')",
                        params![status, awaiting, drop_reason, desktop_id, released_from_hold, message.id],
                    )
                    .map_err(sqlite_err)?;
                Ok(if changes == 0 {
                    "unchanged"
                } else if full {
                    "full"
                } else {
                    "claimed"
                })
            })
        })?;
        if claim == "unchanged" {
            return Ok(());
        }
        if claim == "full" {
            self.receipt(message, "dropped", "queue-full", message.status_reason.as_deref()).await;
            return Ok(());
        }
        if is_message && message.phone_input == 0 {
            // Preserve baseline template string `${peer_address}:${peer_start ?? ''}` where null formats as "null".
            let sender_key = format!(
                "{}:{}",
                message.peer_address.as_deref().unwrap_or("null"),
                message.peer_start.as_deref().unwrap_or("")
            );
            let chain = hop_chain(&message.text);
            let own = self.own_hop()?;
            let reason = self.with_db(|db| {
                admit(db, &sender_key, &body, &chain, own.as_deref(), js::now_ms()).map_err(sqlite_err)
            })?;
            if let Some(reason) = reason {
                self.run(
                    "UPDATE messages SET status='dropped',drop_reason=?,awaiting_input=0 WHERE id=?",
                    params![reason, message.id],
                )?;
                self.receipt(message, "dropped", reason, message.status_reason.as_deref()).await;
                return Ok(());
            }
        }
        self.deliver_to_host(message, &input_id, &body).await
    }

    pub(super) async fn deliver_to_host(&self, message: &MessageRow, input_id: &str, body: &str) -> io::Result<()> {
        let outcome: Result<(), DeliveryError> = async {
            let transport = self.0.host.transport()?;
            let uses_agy = matches!(transport.as_str(), "agy" | "mcode");
            let text = if message.phone_input != 0 {
                Units::from(body)
            } else {
                let (session_id, name) =
                    self.current_peer(&message.peer_id, message.peer_address.as_deref(), message.peer_start.as_deref());
                let embed_input = (transport == "app-server").then_some(input_id);
                let header = peer_header(&session_id, name.as_ref(), embed_input);
                Units::from(format!("{header}\n{body}").as_str())
            };
            let agy_queue = if uses_agy {
                let weak = Rc::downgrade(&self.0);
                let msg_id = message.id.clone();
                Some(AgyQueue {
                    created_at: message.created_at.saturating_mul(1000),
                    expires_at: message.expires_at,
                    checkpoint: Rc::new(move |expires_at| {
                        let Some(inner) = weak.upgrade() else { return Ok(()) };
                        Bridge(inner)
                            .run("UPDATE messages SET expires_at=? WHERE id=?", params![expires_at, msg_id])?;
                        Ok(())
                    }),
                })
            } else {
                None
            };
            let delivery = Delivery {
                input_id: input_id.to_owned(),
                text,
                named_message: message.kind == "message",
                agy_queue,
                phone: message.phone_input != 0,
            };
            let delivered = self.0.host.deliver(delivery).await?;
            self.run(
                "UPDATE messages SET status=?,turn_id=? WHERE id=?",
                params![delivered.status, delivered.turn_id, message.id],
            )?;
            if message.status == "held" && !uses_agy {
                self.receipt(message, "delivered", "queue-full", message.status_reason.as_deref()).await;
            }
            Ok(())
        }
        .await;
        match outcome {
            Ok(()) => {}
            Err(DeliveryError::Refused(_)) => {
                self.run(
                    "UPDATE messages SET status='dropped',drop_reason='delivery-refused',awaiting_input=0,expires_at=NULL \
                     WHERE id=?",
                    [&message.id],
                )?;
                self.receipt(message, "dropped", "delivery-refused", message.status_reason.as_deref()).await;
            }
            Err(DeliveryError::Failed(_)) => {
                self.run("UPDATE messages SET status='unknown' WHERE id=?", [&message.id])?;
            }
        }
        Ok(())
    }
}
