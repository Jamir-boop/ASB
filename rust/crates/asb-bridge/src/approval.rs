//! Questions and approvals for the phone: the wait loop on `/api/agent/wait` of the engine.

use std::io;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::js::{Lossless, Units};
use asb_core::requests::is_hidden;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::json;
use tokio::time::sleep;

use crate::abort::AbortSignal;
use crate::engine_client::{EngineRequest, EngineRuntime, HTTP_ERROR, engine_request};
use crate::zod::{self, Field, Schema, TextRule, pattern, text_of};

/// The limit of `shown` and `whole` when the caller has no own one.
pub const MAX_SHOWN: usize = 4000;
const POLL: Duration = Duration::from_secs(30);
/// So many polls in a row with no engine end the wait.
const GONE_POLLS: usize = 3;
/// The time between two polls with no engine.
pub const RETRY_DELAY: Duration = Duration::from_secs(1);

/// A text that the phone can show in part: without the hidden characters, and then cut to `max`.
pub fn shown(value: &Units, max: usize) -> Units {
    let is_shown = |unit: &u16| !char::from_u32(u32::from(*unit)).is_some_and(is_hidden);
    let text = Units::from(value.as_slice().iter().copied().filter(is_shown).collect::<Vec<u16>>());
    if text.len() > max { text.slice(0, Some(max as isize - 1)).between("", "…") } else { text }
}

/// A text that the phone user allows: it is shown whole and with no change, or not at all.
pub fn whole(value: &Lossless, max: usize) -> bool {
    matches!(value, Lossless::String(text) if text.len() <= max && !text.to_string_lossy().contains(is_hidden))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    AllowAlways,
    Deny { note: Option<Units> },
}

/// Asks the phone, and gives the answered record; `None` after a refusal, a close, an abort, or the loss of the engine. `request` is `approval` or
/// `question` with its value.
async fn wait_for_answer(
    runtime: Option<&EngineRuntime>,
    provider: &str,
    session_key: &str,
    request: (&str, Lossless),
    signal: &AbortSignal,
    retry_delay: Duration,
) -> Option<Lossless> {
    static REQUEST_ID: LazyLock<Regex> = LazyLock::new(|| pattern("^[0-9a-f]{32}$"));
    let runtime = runtime.filter(|_| !signal.is_aborted())?;
    let mut body = Lossless::from(json!({ "provider": provider, "sessionKey": session_key }));
    if let Lossless::Object(body) = &mut body {
        body.insert(request.0.into(), request.1);
    }
    let post = EngineRequest { is_post: true, body: Some(&body), timeout: None, signal: Some(signal) };
    let opened = engine_request(runtime, "/api/agent/wait", post).await.ok()?;
    let is_open = opened.get("wait") == Some(&Lossless::Bool(true));
    let request_id = text_of(&opened, "requestId").filter(|id| is_open && REQUEST_ID.is_match(id))?;
    let route = format!("/api/agent/wait/{request_id}");
    let empty = Lossless::Object(IndexMap::new());
    let poll = EngineRequest { body: Some(&empty), timeout: Some(POLL), ..post };
    let mut gone = 0;
    while !signal.is_aborted() {
        let reply = match engine_request(runtime, &route, poll).await {
            Ok(reply) => reply,
            Err(error) => {
                gone += 1;
                // An HTTP reply (404, 403) ends the wait; an engine that is gone gets two more tries.
                if signal.is_aborted() || is_http_error(&error) || gone >= GONE_POLLS {
                    return None;
                }
                tokio::select! { () = sleep(retry_delay) => {} () = signal.aborted() => {} }
                continue;
            }
        };
        gone = 0;
        match text_of(&reply, "state").as_deref() {
            Some("answered") => return (!signal.is_aborted()).then_some(reply),
            Some("open") => {}
            _ => return None,
        }
    }
    None
}

fn is_http_error(error: &io::Error) -> bool {
    error.to_string().starts_with(HTTP_ERROR)
}

/// The decision of the phone user. `retry_delay` is `RETRY_DELAY`.
pub async fn wait_for_decision(
    runtime: Option<&EngineRuntime>,
    provider: &str,
    session_key: &str,
    approval: Lossless,
    signal: &AbortSignal,
    retry_delay: Duration,
) -> Option<Decision> {
    let request = ("approval", approval);
    let reply = wait_for_answer(runtime, provider, session_key, request, signal, retry_delay).await?;
    match (text_of(&reply, "decision").as_deref(), reply.get("note")) {
        (Some("allow"), _) => Some(Decision::Allow),
        (Some("allow_always"), _) => Some(Decision::AllowAlways),
        (Some("deny"), None) => Some(Decision::Deny { note: None }),
        (Some("deny"), Some(Lossless::String(note))) => Some(Decision::Deny { note: Some(note.clone()) }),
        _ => None,
    }
}

fn questions_request(questions: Lossless) -> (&'static str, Lossless) {
    ("question", Lossless::Object([("questions".into(), questions)].into_iter().collect()))
}

/// The answers of the phone user as a list of `{ selected, other? }`, one for each question.
pub async fn wait_for_question(
    runtime: Option<&EngineRuntime>,
    provider: &str,
    session_key: &str,
    questions: Lossless,
    signal: &AbortSignal,
) -> Option<Lossless> {
    static ITEMS: LazyLock<Schema> = LazyLock::new(|| {
        let other = Schema::Text(vec![TextRule::Min(1), TextRule::Max(2000)]);
        let item = Schema::Object(vec![
            ("selected", Field::Needed(Schema::List(zod::text().into(), None, Some(8)))),
            ("other", Field::Optional(other)),
        ]);
        Schema::List(item.into(), Some(1), Some(4))
    });
    let request = questions_request(questions);
    let reply = wait_for_answer(runtime, provider, session_key, request, signal, RETRY_DELAY).await?;
    ITEMS.fit(reply.get("answerItems")?)
}

/// The older map from the text of a question to its answer, for the forms of OpenCode.
pub async fn wait_for_answers(
    runtime: Option<&EngineRuntime>,
    provider: &str,
    session_key: &str,
    questions: Lossless,
    signal: &AbortSignal,
) -> Option<IndexMap<Units, Units>> {
    let request = questions_request(questions);
    let reply = wait_for_answer(runtime, provider, session_key, request, signal, RETRY_DELAY).await?;
    let Some(Lossless::Object(answers)) = reply.get("answers") else { return None };
    let answer = |(key, value): (&Units, &Lossless)| match value {
        Lossless::String(value) => Some((key.clone(), value.clone())),
        _ => None,
    };
    answers.iter().map(answer).collect()
}
