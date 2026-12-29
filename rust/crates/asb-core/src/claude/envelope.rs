//! The envelope of a message from another session in a transcript.

use std::sync::LazyLock;

use regex::Regex;

use super::pattern;
use super::registry::is_phone_name;
use crate::js;
use crate::references::is_uuid;

const TAG: &str = "<cross-session-message";
const END_TAG: &str = "</cross-session-message>";
static OPEN_TAG: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r#"^<cross-session-message((?:[\s\u{feff}--\u{85}]+[A-Za-z0-9_-]+="[^"]*")*)[\s\u{feff}--\u{85}]*>"#)
});
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| pattern(r#"([A-Za-z0-9_-]+)="([^"]*)""#));
static BRIDGE_SENDER: LazyLock<Regex> = LazyLock::new(|| pattern(r"^bridge:(?:session|cse)_[A-Za-z0-9]{1,128}$"));
/// `^\[Sent from the owner's phone \([^\n]*\) through ASB\. It answers your question: "`: a legacy next-step answer from the phone. Its first
/// line says which question it answers. A free phone message has no such line, so it answers nothing and the app keeps its box.
static PHONE_ANSWER_LINE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"^\[Sent from the owner's phone \([^\n]*\) through ASB\. It answers your question: ""#));

/// A message from another session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Envelope {
    /// `local_<uuid>`, a UUID, or `bridge:<Remote Control ID>`; empty when the envelope names no valid sender.
    pub sender: String,
    /// At most 120 UTF-16 units. A cut inside a surrogate pair gives U+FFFD.
    pub name: String,
    pub body: String,
}

fn is_local_session(id: &str) -> bool {
    id.strip_prefix("local_").is_some_and(is_uuid)
}

/// The envelope whose open tag starts at the UTF-16 index `max_index` or before (`parseCrossSessionEnvelope`).
pub fn parse_cross_session_envelope(text: &str, max_index: usize) -> Option<Envelope> {
    // A tag after other markup is quoted text, for example in a task notification.
    let index = text.find('<')?;
    let envelope = &text[index..];
    if !envelope.starts_with(TAG) || js::utf16_len(&text[..index]) > max_index {
        return None;
    }
    let start = js::utf16_slice(envelope, 0, Some(4096));
    let tag = OPEN_TAG.captures(&start)?;
    let attribute = |name: &str| {
        let found = ATTRIBUTE.captures_iter(tag.get(1)?.as_str()).filter(|found| &found[1] == name).last()?;
        Some(found[2].to_owned())
    };
    let session = attribute("from-session").unwrap_or_default();
    let from = attribute("from").unwrap_or_default();
    let sender = if is_local_session(&session) || is_uuid(&session) {
        session
    } else if is_local_session(&from) || BRIDGE_SENDER.is_match(&from) {
        from
    } else {
        String::new()
    };
    let name = attribute("from-name").filter(|name| !name.is_empty()).or_else(|| attribute("name")).unwrap_or_default();
    let body = &envelope[tag[0].len()..];
    Some(Envelope {
        sender,
        name: js::utf16_slice(js::trim(&name), 0, Some(120)).into_owned(),
        body: body.rfind(END_TAG).map_or("", |end| js::trim(&body[..end])).to_owned(),
    })
}

/// The valid sender of the envelope, or an empty text.
pub(super) fn cross_session_sender(text: &str, max_index: usize) -> String {
    parse_cross_session_envelope(text, max_index).map(|envelope| envelope.sender).unwrap_or_default()
}

/// Phone input comes through the ASB proxy row for `user` (or the legacy `Phone` name). The sender identity is enough; the text needs no
/// attribution prefix.
pub fn is_phone_peer(name: &str) -> bool {
    is_phone_name(name)
}

/// The text of a next-step answer, when a phone peer sent it.
pub(super) fn is_phone_answer_text(text: &str) -> bool {
    PHONE_ANSWER_LINE.is_match(text)
}
