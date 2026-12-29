//! The answer to a question or an approval, from the board, a phone, or another machine.

use std::collections::HashSet;

use asb_core::agy::request::KeyOutcome;
use asb_core::agy::screen::AGY_NO_FORM;
use asb_core::js::{Lossless, Units};
use asb_core::machine_group::{object, text_of};
use asb_core::process::random_uuid;
use asb_core::requests::{
    REPLACED_ERROR, RequestKind, answers_for, checked_approval, checked_decision, checked_questions,
};
use asb_core::row::{Row, key};
use asb_core::uri::decode_component;
use indexmap::IndexMap;

use crate::HttpError;
use crate::gateway::{PeerReply, Right};
use crate::group::PeerDevice;
use crate::questions::{OpenRequest, RequestAnswer, RequestContent};

use super::list::is_on;
use super::message::{Caller, NO_RELAY, device_of, has_bad_control, point_count};
use super::routes::{Answer, Exchange, is_hex};
use super::settings::{has_keys, limit_status};
use super::{Inner, TypedAnswer, refusal};

const INVALID: &str = "Invalid answer.";
const CLOSED: &str = "This question is closed.";

/// The answers that can go out only one time.
#[derive(Default)]
pub(super) struct Answers {
    /// The next-step answers with their times, by request ID.
    next_steps: IndexMap<String, i64>,
    /// The requests whose keys go into the terminal now.
    typing: HashSet<String>,
}

fn answered() -> PeerReply {
    PeerReply { status: 200, body: object([("answered", Lossless::Bool(true))]) }
}

/// `/^m:[a-f0-9]{16}:/`
fn is_member_row_id(id: &str) -> bool {
    id.strip_prefix("m:").and_then(|id| id.split_once(':')).is_some_and(|(machine_id, _)| is_hex(machine_id, 16))
}

fn has_id(request: &Lossless, id: &str) -> bool {
    text_of(request.get("requestId")).as_deref() == Some(id)
}

fn is_kind(request: &Lossless, kind: &str) -> bool {
    text_of(request.get("kind")).as_deref() == Some(kind)
}

/// The text of a next-step answer: exactly one label of the card, or `other` with 1 to 4,000 code points and no control character but a newline and a tab.
fn next_step_reply(card: &Lossless, answers: Option<&Lossless>) -> Option<Units> {
    let Some(Lossless::Array(answers)) = answers else { return None };
    let [item] = answers.as_slice() else { return None };
    let Some(Lossless::Array(selected)) = item.get("selected").filter(|_| has_keys(item, &["selected"], &["other"]))
    else {
        return None;
    };
    let options = match card.get("questions") {
        Some(Lossless::Array(questions)) => questions.first().and_then(|question| question.get("options")),
        _ => None,
    };
    let is_option = |label: &Lossless| matches!(options, Some(Lossless::Array(options)) if options.iter().any(|option| option.get("label") == Some(label)));
    match (selected.as_slice(), item.get("other")) {
        ([label @ Lossless::String(reply)], None | Some(Lossless::Null)) => is_option(label).then(|| reply.clone()),
        ([], Some(Lossless::String(other))) => {
            let text = other.trim();
            ((1..=4_000).contains(&point_count(&text)) && !has_bad_control(&text)).then_some(text)
        }
        _ => None,
    }
}

/// The checked answer for a request; `None` for a body that does not fit it.
fn answer_of(content: &RequestContent, body: &Lossless) -> Option<RequestAnswer> {
    match content {
        RequestContent::Questions(questions) => {
            answers_for(questions, body.get("answers")?).map(RequestAnswer::Answers)
        }
        RequestContent::Approval(approval) => {
            let mut decision = body.clone();
            if let Lossless::Object(fields) = &mut decision {
                fields.shift_remove(&Units::from("requestId"));
            }
            checked_decision(approval, &decision).map(RequestAnswer::Decision)
        }
    }
}

/// The content of an open request of another machine.
fn member_content(request: &Lossless) -> Option<RequestContent> {
    match request.get("approval") {
        Some(approval) => checked_approval(approval).map(RequestContent::Approval),
        None => checked_questions(request.get("questions")?).map(RequestContent::Questions),
    }
}

impl Inner {
    /// `POST /api/threads/<id>/answer`. `thread` keeps its percent codes.
    pub(super) async fn answer_thread(&self, exchange: &mut Exchange, thread: &str) -> Answer {
        let body = match exchange.body_of(64 * 1024).await {
            Ok(body) => body,
            Err(error) => return Answer::error(limit_status(&error), INVALID),
        };
        let (caller, device) = (Caller::of(exchange), device_of(exchange));
        match self.answer_row(decode_component(thread).as_deref(), &body, caller, device).await {
            Ok(reply) => reply.into(),
            Err(_) => Answer::error(500, "Cannot save the answer."),
        }
    }

    /// The answer of a phone of another machine.
    pub(super) async fn answer_for_member(
        &self,
        id: &str,
        body: &Lossless,
        device: Option<PeerDevice>,
    ) -> Result<PeerReply, HttpError> {
        let device = device.unwrap_or_else(|| PeerDevice { id: "loopback".to_owned(), name: "phone".into() });
        self.answer_row(Some(id), body, Caller::Member, device).await
    }

    fn closed(&self, request_id: &str) -> PeerReply {
        let requests = self.options.requests.as_ref();
        let was_replaced = requests.is_some_and(|requests| requests.was_replaced(request_id));
        refusal(409, if was_replaced { REPLACED_ERROR } else { CLOSED })
    }

    /// The machine of the row answers with its own switches and checks. Only a next-step answer has the device.
    async fn answer_elsewhere(&self, row: Row, body: &Lossless, device: Option<PeerDevice>) -> PeerReply {
        match &self.options.group {
            Some(group) => group.answer_member(row, body.clone(), device).await,
            None => refusal(409, CLOSED),
        }
    }

    /// The checks of an answer in the order of 1.26.0. An error is a 500.
    async fn answer_row(
        &self,
        id: Option<&str>,
        body: &Lossless,
        caller: Caller,
        device: PeerDevice,
    ) -> Result<PeerReply, HttpError> {
        let kind = if has_keys(body, &["requestId", "answers"], &[]) {
            RequestKind::Question
        } else if has_keys(body, &["requestId", "decision"], &["note"]) {
            RequestKind::Approval
        } else {
            return Ok(refusal(400, INVALID));
        };
        let is_question = kind == RequestKind::Question;
        let (Some(id), Some(request_id)) = (id, text_of(body.get("requestId"))) else {
            return Ok(refusal(400, INVALID));
        };
        let right = if is_question { Right::Answer } else { Right::Approve };
        if caller != Caller::Member
            && let Some(denial) = self.denial(&device.id, right)
        {
            return Ok(refusal(403, denial));
        }
        let is_member_row = is_member_row_id(id);
        // On the PC of the session, a scan closes an approval that the PC already answered.
        let Some(row) = self.copy_of(id, !is_question && !is_member_row).await? else {
            let is_closed = caller == Caller::Member || is_member_row;
            return Ok(if is_closed { refusal(409, CLOSED) } else { refusal(404, "Thread not found") });
        };
        let is_remote = is_on(&row, key::REMOTE);
        if caller == Caller::Member && is_remote {
            return Ok(refusal(409, CLOSED));
        }
        // The board answers a row of another machine without the switches of this one.
        let is_switch_on = caller == Caller::Board && is_remote || self.is_ready_for(kind);
        if is_question
            && row.hidden.real_question
            && row.hidden.next_step.as_ref().is_some_and(|card| has_id(card, &request_id))
        {
            return Ok(refusal(409, "The session asks another question. Answer that one first."));
        }
        if is_question
            && is_switch_on
            && let Some(card) = self.next_step_card(&row).filter(|card| has_id(card, &request_id))
        {
            let Some(reply) = next_step_reply(&card, body.get("answers")) else {
                return Ok(refusal(400, INVALID));
            };
            if is_remote {
                return Ok(self.answer_elsewhere(row, body, Some(device)).await);
            }
            return Ok(self.answer_next_step(&row, reply, &request_id, &device).await);
        }
        if is_remote {
            let kept = if is_switch_on { row.hidden.member_requests.as_slice() } else { &[] };
            let same_kind = || kept.iter().filter(|request| is_kind(request, kind.name()));
            match same_kind().find(|request| has_id(request, &request_id)) {
                Some(request) if member_content(request).and_then(|content| answer_of(&content, body)).is_none() => {
                    return Ok(refusal(400, INVALID));
                }
                None if same_kind().next().is_none() => return Ok(self.closed(&request_id)),
                // With another open request of this kind there, the machine says if a newer one replaced this one.
                _ => {}
            }
            return Ok(self.answer_elsewhere(row, body, None).await);
        }
        let open = if is_switch_on { self.local_request(&row, kind) } else { None };
        let open = open.filter(|open| open.request_id == request_id);
        let (Some(open), Some(requests)) = (open, &self.options.requests) else {
            return Ok(self.closed(&request_id));
        };
        let Some(answer) = answer_of(&open.content, body) else { return Ok(refusal(400, INVALID)) };
        if matches!(row.text(key::PROVIDER), "antigravity" | "mcode")
            && let Err(refusal) = self.type_into(&row, &open, &answer).await?
        {
            return Ok(refusal);
        }
        Ok(if requests.answer(&request_id, answer) { answered() } else { self.closed(&request_id) })
    }

    /// The next-step card of a row. A hook request takes the row, so the card counts only without one.
    fn next_step_card(&self, row: &Row) -> Option<Lossless> {
        let requests = self.open_requests(row);
        if requests.iter().any(|request| !is_kind(request, "next-step")) {
            return None;
        }
        let card = row.hidden.next_step.clone().or_else(|| requests.into_iter().next());
        card.filter(|card| is_kind(card, "next-step"))
    }

    /// agy and mcode take the answer as keys in their terminal, one answer at a time. The inner error is the reply for keys that the app did not take.
    async fn type_into(
        &self,
        row: &Row,
        open: &OpenRequest,
        answer: &RequestAnswer,
    ) -> Result<Result<(), PeerReply>, HttpError> {
        let id = &open.request_id;
        let is_mcode = row.text(key::PROVIDER) == "mcode";
        let unavailable = refusal(
            409,
            if is_mcode {
                "Cannot answer in MiniMax Code now. Answer on the PC."
            } else {
                "Cannot answer in agy now. Answer on the PC."
            },
        );
        let typed = match (&open.content, answer) {
            (RequestContent::Questions(questions), RequestAnswer::Answers(answers)) => {
                TypedAnswer::Items(questions.iter().map(Into::into).collect(), answers.items.clone())
            }
            (RequestContent::Approval(approval), RequestAnswer::Decision(decision)) => {
                TypedAnswer::Decision(approval.into(), decision.decision)
            }
            // `answer_of` gives the answer of the same kind.
            _ => return Ok(Err(unavailable)),
        };
        let Some(type_answer) = &self.options.type_answer else { return Ok(Err(unavailable)) };
        if !self.answers.borrow_mut().typing.insert(id.clone()) {
            return Ok(Err(unavailable));
        }
        let outcome = type_answer(row.clone(), typed, open.created_at_ms).await;
        self.answers.borrow_mut().typing.remove(id);
        match outcome.map_err(|error| HttpError::new(500, error.to_string()))? {
            KeyOutcome::Done => {
                if !is_mcode {
                    // The end of a watch can use the server.
                    let watch = self.agy_watches.borrow_mut().remove(id);
                    drop(watch);
                }
                Ok(Ok(()))
            }
            // A key went out, but the prompt stayed. The request closes, so no second answer types more keys.
            KeyOutcome::Unknown if is_mcode => {
                if let Some(requests) = &self.options.requests {
                    requests.close(id);
                }
                Ok(Err(refusal(
                    409,
                    "ASB typed the answer, but MiniMax Code still shows the request. Answer on the PC.",
                )))
            }
            // The question stays open for an answer on the PC.
            KeyOutcome::NoForm if !is_mcode => Ok(Err(refusal(409, AGY_NO_FORM))),
            KeyOutcome::Closed if open.kind() == RequestKind::Approval => {
                Ok(Err(refusal(409, "This request is closed.")))
            }
            KeyOutcome::Closed => Ok(Err(refusal(409, CLOSED))),
            KeyOutcome::Failed | KeyOutcome::NoForm | KeyOutcome::Unknown => Ok(Err(unavailable)),
        }
    }

    /// Sends the text of a next-step answer into the session, one time. The mark stays for 10 minutes, and goes away only when nothing went out.
    async fn answer_next_step(&self, row: &Row, reply: Units, request_id: &str, device: &PeerDevice) -> PeerReply {
        const KEPT_MS: i64 = 10 * 60_000;
        const MAX_KEPT: usize = 256;
        const NOT_LIVE: &str = "Open the session on the PC to answer.";
        {
            let now_ms = self.now();
            let sent = &mut self.answers.borrow_mut().next_steps;
            sent.retain(|_, at_ms| now_ms - *at_ms < KEPT_MS);
            if sent.contains_key(request_id) {
                return refusal(409, "Already answered.");
            }
            sent.insert(request_id.to_owned(), now_ms);
            while sent.len() > MAX_KEPT {
                sent.shift_remove_index(0);
            }
        }
        let message_id = random_uuid();
        let result = match self.bind(row, &message_id).await {
            Err(_) => Err(refusal(409, NOT_LIVE)),
            Ok(_) if !self.is_relay_running() => Err(refusal(409, NO_RELAY)),
            Ok(binding) => self.deliver(binding, device, &message_id, reply).await.map_err(|reason| match reason {
                "native-unavailable" => self.native_unavailable(),
                "target-unavailable" | "target-changed" => refusal(409, NOT_LIVE),
                "rate-limited" => refusal(429, "Too many answers. Try again in a minute."),
                _ => refusal(409, "Cannot send now. Answer on the PC."),
            }),
        };
        match result {
            Ok(()) => answered(),
            Err(reply) => {
                self.answers.borrow_mut().next_steps.shift_remove(request_id);
                reply
            }
        }
    }
}
