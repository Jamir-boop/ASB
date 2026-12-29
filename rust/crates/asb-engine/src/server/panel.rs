//! The reply for the top bar: the counts, the newest rows, and the machines. Its tag goes with each `dashboard` event.

use asb_core::js;
use asb_core::row::{Row, key};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::board::Board;
use crate::snapshot::SharedBoard;
use crate::targets::GroupMember;

use super::Inner;
use super::routes::Answer;

/// The rows of a list in the panel.
const MAX_ROWS: usize = 6;

/// `createHash('sha256').update(text).digest('base64url')`
pub(super) fn hash_of(text: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(text))
}

struct PanelRow {
    id: String,
    at_ms: f64,
    fields: Value,
}

/// The newest first, then by the ID.
fn newest(mut rows: Vec<PanelRow>) -> Vec<Value> {
    rows.sort_by(|a, b| b.at_ms.total_cmp(&a.at_ms).then_with(|| js::utf16_compare(&a.id, &b.id)));
    rows.into_iter().take(MAX_ROWS).map(|row| row.fields).collect()
}

fn first_text(texts: [&str; 3]) -> &str {
    texts.into_iter().find(|text| !text.is_empty()).unwrap_or_default()
}

/// `machines` has this machine first: a local row of an unknown machine counts there.
pub fn panel_summary(board: &Board, machines: &[GroupMember]) -> Value {
    let mut counts = vec![[0_u32; 3]; machines.len()];
    let (mut needs_rows, mut working_rows, mut total) = (Vec::new(), Vec::new(), 0);
    for row in board.threads.iter().filter(|row| !row.flag(key::ARCHIVED)) {
        total += 1;
        let place = row.fields.get(key::MACHINE_ID).and_then(Value::as_str);
        let place = place.and_then(|id| machines.iter().position(|machine| machine.machine_id == id));
        let place = place.or((!row.flag(key::REMOTE)).then_some(0));
        let (needs, is_working) = (row.flag(key::PENDING), row.text(key::STATE) == "working");
        if let Some([total, needs_here, working_here]) = place.and_then(|place| counts.get_mut(place)) {
            *total += 1;
            *needs_here += u32::from(needs);
            *working_here += u32::from(is_working);
        }
        let machine = place.map_or(-1, |place| place.try_into().unwrap_or(-1_i64));
        let updated_at_ms = row.ms(key::UPDATED_AT_MS).max(0.0).floor();
        if needs {
            needs_rows.push(panel_row(row, machine, updated_at_ms, Some(kind_of(row))));
        }
        if is_working {
            let since_ms = row.ms(key::WORKING_SINCE_MS);
            let at_ms = if since_ms > 0.0 { since_ms.floor() } else { updated_at_ms };
            working_rows.push(panel_row(row, machine, at_ms, None));
        }
    }
    let machines = machines.iter().zip(counts).map(|(machine, [total, needs, working])| {
        json!({ "name": machine.name, "self": machine.is_self, "online": machine.is_online, "total": total, "needs": needs, "working": working })
    });
    json!({
        "needs": needs_rows.len(),
        "working": working_rows.len(),
        "total": total,
        "needsRows": newest(needs_rows),
        "workingRows": newest(working_rows),
        "machines": machines.collect::<Vec<Value>>(),
    })
}

fn kind_of(row: &Row) -> &'static str {
    match row.text(key::PENDING_SOURCE) {
        "user-action" => "approval",
        "user-question" => "question",
        _ if row.flag(key::ALERT) => "failed",
        _ => "done",
    }
}

fn panel_row(row: &Row, machine: i64, at_ms: f64, kind: Option<&str>) -> PanelRow {
    let id = row.text(key::ID).to_owned();
    let mut fields = json!({
        "id": id,
        "title": first_text([row.text(key::TITLE), row.text(key::PROJECT_NAME), "Untitled session"]),
        "app": first_text([row.text(key::SOURCE_LABEL), row.text(key::PROVIDER_LABEL), ""]),
        "provider": first_text([row.text(key::PROVIDER), "codex", ""]),
    });
    if let Some(kind) = kind {
        fields["kind"] = kind.into();
    }
    fields["machine"] = machine.into();
    fields["atMs"] = js::number(at_ms);
    fields["canOpen"] = row.flag(key::CAN_OPEN).into();
    PanelRow { id, at_ms, fields }
}

impl Inner {
    fn panel_reply(&self, board: &Board, machines: &[GroupMember]) -> Value {
        let mut reply = panel_summary(board, machines);
        reply["accent"] = self.palette.accent().into();
        reply
    }

    /// The top-bar extension of ASB (`gnome-shell/`).
    pub(super) async fn panel(&self) -> Answer {
        let Some(machines) = &self.options.panel_machines else { return Answer::no_route() };
        let board = async { self.snapshot.load(false).await.map_err(drop) };
        // The first error is the answer.
        match tokio::try_join!(board, async { machines().await.map_err(drop) }) {
            Ok((board, machines)) => Answer::json(200, &self.panel_reply(&board.borrow(), &machines)),
            Err(()) => Answer::error(500, "ASB cannot read the sessions."),
        }
    }

    /// The short tag of the panel reply for a `dashboard` event. It changes exactly when the reply would change.
    pub(super) async fn panel_fields(&self, board: SharedBoard) -> Option<Map<String, Value>> {
        let machines = self.options.panel_machines.as_ref()?().await.ok()?;
        let hash = hash_of(&js::stringify(&self.panel_reply(&board.borrow(), &machines)));
        Some(Map::from_iter([("panel".to_owned(), hash[..16].into())]))
    }
}
