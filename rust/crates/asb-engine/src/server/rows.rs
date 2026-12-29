//! The actions on one row: its marks, its pin, and its open.

use asb_core::js::{Lossless, utf16_len};
use asb_core::limits::{DRAWER_DURATIONS_MS, MUTE_DURATIONS_MS};
use asb_core::local_http::BodyError;
use asb_core::machine_group::{has_fields, text_of};
use asb_core::reader::LoadError;
use asb_core::row::{Row, key};
use asb_core::uri::decode_component;
use serde_json::{Map, Value, json};

use crate::HttpError;
use crate::http::JsonError;
use crate::open::{OpenRequest, check_open_target};
use crate::pending::Mark;
use crate::snapshot::Invalidation;

use super::routes::{Answer, Exchange, RowAction, status_of};
use super::settings::{has_keys, is_true};
use super::{BoardRow, Inner, PinChange};

const INVALID: &str = "Invalid ASB session action.";
const FAILED: &str = "Cannot update this ASB session.";

/// The checked body of an action.
enum Change {
    /// The mark, the reason of its event, and what it does to the board in memory.
    Mark(Mark, &'static str, Invalidation),
    Pin(PinChange),
}

/// `{ "durationMs": N }` with an allowed N.
fn duration_of(body: &Lossless, allowed: &[i64]) -> Option<f64> {
    let duration = match body.get("durationMs") {
        Some(Lossless::Number(duration)) if has_fields(body, &["durationMs"]) => *duration,
        _ => return None,
    };
    allowed.iter().any(|item| *item as f64 == duration).then_some(duration)
}

/// `None` for a body that is not good for the action. The end of a mute or of a time in the drawer counts from `now_ms`.
fn change_of(action: RowAction, body: &Lossless, now_ms: i64) -> Option<Change> {
    let is_empty = has_keys(body, &[], &[]);
    let plain = |mark, reason, change| is_empty.then_some(Change::Mark(mark, reason, change));
    // The end, or 0 for no end.
    let until = |allowed: &[i64]| {
        let duration = duration_of(body, allowed).map(|duration| now_ms as f64 + duration);
        duration.or(is_empty.then_some(0.0))
    };
    let (hard, in_place) = (Invalidation::HARD, Invalidation::IN_PLACE);
    match action {
        RowAction::MarkUnread => plain(Mark::Unread, "asb-unread", in_place),
        RowAction::MarkRead => plain(Mark::Read, "asb-read", in_place),
        RowAction::Pin => is_empty.then_some(Change::Pin(PinChange::Pin)),
        RowAction::Unpin => is_empty.then_some(Change::Pin(PinChange::Unpin)),
        RowAction::MovePin => move_of(body).map(Change::Pin),
        RowAction::DiscardResult => {
            // Discard also takes exactly {"next":true}: it arms the next task of an Idle row.
            let is_next = has_fields(body, &["next"]) && is_true(body.get("next"));
            let mark = Mark::Discard { is_on: true, is_next };
            (is_empty || is_next).then_some(Change::Mark(mark, "asb-discard", in_place))
        }
        RowAction::KeepResult => plain(Mark::Discard { is_on: false, is_next: false }, "asb-discard", in_place),
        RowAction::DrawerIn => {
            let until_ms = until(&DRAWER_DURATIONS_MS)?;
            let change = if until_ms == 0.0 { in_place } else { hard };
            Some(Change::Mark(Mark::Drawer { until_ms: Some(until_ms) }, "asb-drawer", change))
        }
        RowAction::DrawerOut => plain(Mark::Drawer { until_ms: None }, "asb-drawer", in_place),
        RowAction::Mute => {
            let until_ms = Some(until(&MUTE_DURATIONS_MS)?);
            Some(Change::Mark(Mark::Mute { until_ms }, "asb-mute", hard))
        }
        RowAction::Unmute => plain(Mark::Mute { until_ms: None }, "asb-mute", hard),
    }
}

/// `{ direction }`, or `{ placement, targetId }`.
fn move_of(body: &Lossless) -> Option<PinChange> {
    let field = |name: &str| text_of(body.get(name));
    if has_fields(body, &["direction"]) {
        return match field("direction")?.as_str() {
            "up" => Some(PinChange::Up),
            "down" => Some(PinChange::Down),
            _ => None,
        };
    }
    let target = field("targetId").filter(|_| has_fields(body, &["placement", "targetId"]))?;
    match field("placement")?.as_str() {
        "before" => Some(PinChange::Before(target)),
        "after" => Some(PinChange::After(target)),
        _ => None,
    }
}

fn failure(error: &HttpError) -> Answer {
    let is_shown = error.status_code == 400 && error.expose;
    Answer::error(error.status_code, if is_shown { &error.message } else { FAILED })
}

impl Inner {
    /// `findThreadForAction`
    pub(super) async fn find_row(&self, id: &str, is_forced: bool) -> Result<Option<BoardRow>, LoadError> {
        let board = self.snapshot.load(is_forced).await?;
        Ok(BoardRow::find(&board, id))
    }

    pub(super) async fn row_action(&self, exchange: &mut Exchange, thread: &str, action: RowAction) -> Answer {
        let body = match exchange.body().await {
            Ok(body) => body,
            Err(error) => return Answer::error(status_of(&error), FAILED),
        };
        // Checks the body before the scan. The scan can take some time, and a mute counts from its end.
        let is_valid = change_of(action, &body, 0).is_some();
        let Some(id) = decode_component(thread).filter(|_| is_valid) else { return Answer::error(400, INVALID) };
        let row = match self.find_row(&id, action == RowAction::DiscardResult).await {
            Ok(Some(row)) => row,
            Ok(None) => return Answer::thread_not_found(),
            Err(_) => return Answer::error(500, FAILED),
        };
        let now_ms = self.now();
        let (Some(rows), Some(change)) = (&self.options.rows, change_of(action, &body, now_ms)) else {
            return Answer::error(500, FAILED);
        };
        match change {
            Change::Mark(mark, reason, change) => {
                if let Err(error) = rows.mark(row.clone(), mark, now_ms).await {
                    return failure(&error);
                }
                self.snapshot.invalidate(reason, change);
                let done = if action == RowAction::MarkUnread { "marked" } else { "changed" };
                // The row after the change.
                let fields = Value::Object(row.row().fields.clone());
                Answer::json(200, &json!({ done: true, "threadId": row.row().text(key::ID), "thread": fields }))
            }
            Change::Pin(change) => {
                if let PinChange::Before(target) | PinChange::After(target) = &change
                    && !target.is_empty()
                {
                    match self.find_row(target, false).await {
                        Ok(Some(_)) => {}
                        Ok(None) => return Answer::thread_not_found(),
                        Err(_) => return Answer::error(500, FAILED),
                    }
                }
                let order = match rows.pin(row.clone(), change).await {
                    Ok(order) => order,
                    Err(error) => return failure(&error),
                };
                self.snapshot.invalidate("asb-pins", Invalidation::HARD);
                let id = row.row().text(key::ID).to_owned();
                Answer::json(200, &json!({ "changed": true, "threadId": id, "pinnedOrder": order }))
            }
        }
    }

    /// Opens a row on this PC, for the board, the top bar, a phone, and the keyboard. The activation token is for one start: it is in no log, no error, and
    /// no reply.
    pub(super) async fn open(&self, exchange: &mut Exchange, thread: &str) -> Answer {
        const FAILED: &str = "Failed to open thread";
        let body = match exchange.body_of(1024).await {
            Ok(body) => body,
            Err(JsonError::Body(BodyError::Syntax(_))) => return Answer::error(400, INVALID),
            Err(JsonError::Body(error @ BodyError::TooLarge)) => return Answer::failed(FAILED, &error.to_string()),
            Err(error @ JsonError::Aborted) => return Answer::failed(FAILED, &format!("{error:?}")),
        };
        let Some(request) = open_request(&body) else { return Answer::error(400, INVALID) };
        let Some(id) = decode_component(thread) else { return Answer::failed(FAILED, "URI malformed") };
        let row = match self.find_row(&id, false).await {
            Ok(Some(row)) => row,
            Ok(None) => return Answer::thread_not_found(),
            Err(error) => return Answer::failed(FAILED, &error.to_string()),
        };
        let via = request.via.clone();
        let copy: Row = row.row().clone();
        if let Err(error) = check_open_target(&copy, via.as_deref()) {
            return Answer::failed(FAILED, &error.to_string());
        }
        let (open_row, opening) = (self.options.open_row.clone(), row.clone());
        let open = async move { open_row(opening, request).await };
        let opened = match self.opens.open_once(&copy, via.as_deref(), open).await {
            Some(Ok(opened)) => opened,
            Some(Err(error)) => return Answer::failed(FAILED, &error.to_string()),
            None => return Answer::failed(FAILED, "The open stopped."),
        };
        // One `asb-raise` event for every origin, limited for each target. A member row has none.
        if let Some(raise) = opened.raise {
            self.snapshot.raise(raise);
        }
        // A scan can replace the snapshot while the open command runs; the next read must show the acknowledgment.
        self.snapshot.invalidate("asb-open", Invalidation::SOFT);
        let row = row.row();
        let provider = Some(row.text(key::PROVIDER)).filter(|provider| !provider.is_empty()).unwrap_or("codex");
        let mut reply: Map<String, Value> = Map::from_iter([
            ("opened".to_owned(), true.into()),
            ("method".to_owned(), opened.method.into()),
            ("threadId".to_owned(), row.text(key::ID).into()),
            ("provider".to_owned(), provider.into()),
        ]);
        if let Some(link) = row.fields.get(key::APP_DEEP_LINK) {
            reply.insert(key::APP_DEEP_LINK.to_owned(), link.clone());
        }
        Answer::json(200, &reply.into())
    }
}

/// The optional target and the optional xdg-activation token: 1 to 256 characters of printable ASCII with no space.
fn open_request(body: &Lossless) -> Option<OpenRequest> {
    let is_token =
        |token: &String| (1..=256).contains(&utf16_len(token)) && token.bytes().all(|byte| byte.is_ascii_graphic());
    let is_target = |via: &String| matches!(via.as_str(), "cli" | "rune" | "resume");
    if !has_keys(body, &[], &["activationToken", "via"]) {
        return None;
    }
    let mut request = OpenRequest::default();
    if let Some(via) = body.get("via") {
        request.via = Some(text_of(Some(via)).filter(is_target)?);
    }
    if let Some(token) = body.get("activationToken") {
        request.activation_token = text_of(Some(token)).filter(is_token)?;
    }
    Some(request)
}
