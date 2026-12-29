//! The text of a session message in the Messages window (`src/activity-messages.mjs`).

use std::borrow::Cow;

use sha2::{Digest, Sha256};

use crate::js;
use crate::limits::MESSAGE_TEXT_LIMIT;

/// The first 16 hexadecimal digits of the SHA-256. ASB keeps this in place of a message text.
pub fn body_hash(body: impl AsRef<[u8]>) -> String {
    Sha256::digest(body)[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The bridge text without the cross-session envelope.
pub fn message_body(text: &str) -> String {
    const END: &str = "</cross-session-message>";
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines[0].starts_with("<cross-session-message") {
        lines.remove(0);
    }
    if let [.., end, ""] = lines[..]
        && js::trim(end) == END
    {
        lines.pop();
    }
    if lines.last().is_some_and(|end| js::trim(end) == END) {
        lines.pop();
    }
    js::trim(&lines.join("\n")).to_owned()
}

/// At most 2000 code points: a longer body ends in an ellipsis.
pub fn cut_text(body: &str) -> Cow<'_, str> {
    if body.chars().nth(MESSAGE_TEXT_LIMIT).is_none() {
        return body.into();
    }
    body.chars().take(MESSAGE_TEXT_LIMIT - 1).chain(['…']).collect::<String>().into()
}

pub fn message_text(text: &str) -> String {
    cut_text(&message_body(text)).into_owned()
}
