//! The line before a peer message body, and the refusals of a delivery.

use std::sync::LazyLock;

use asb_core::js::Units;
use asb_core::text::UNICODE_17;
use regex::Regex;

use crate::zod::pattern;

/// The receipt text of a typed agy message whose paste check failed: the text is in the prompt box on the PC, and not sent.
pub const PASTE_UNVERIFIED: &str =
    "The text is in the session's prompt box on the PC, not sent. Clear or send it there.";

/// `DeliveryRefused`: the text of a delivery that proves that the task did not get the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRefused(pub String);

impl std::fmt::Display for DeliveryRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for DeliveryRefused {}

/// The name when it is safe in the header line, which the model trusts: a comma, a bracket, or a line break could add a false session ID or a second
/// header.
pub fn named_peer(name: Option<&Units>) -> Option<String> {
    static PLAIN: LazyLock<Regex> =
        LazyLock::new(|| pattern(&format!(r"^(?:[^,\[\]\p{{C}}\u{{2028}}\u{{2029}}]|[{UNICODE_17}]){{1,64}}$")));
    let name = name.filter(|name| name.is_well_formed() && !name.trim().is_empty())?.to_string_lossy();
    PLAIN.is_match(&name).then_some(name)
}

/// `Peer message <input> from <name>, sessionId <session>`
pub fn peer_header(session_id: &str, name: Option<&Units>, input_id: Option<&str>) -> String {
    let name = named_peer(name).map_or_else(String::new, |name| format!("{name}, "));
    let input_id = input_id.filter(|id| !id.is_empty()).map_or_else(String::new, |id| format!(" {id}"));
    format!("Peer message{input_id} from {name}sessionId {session_id}")
}

/// The input that a header line names. Only the start of the output counts, so a body can never name another input.
pub fn header_input_id(output: &str) -> Option<String> {
    // `\s` of JavaScript has U+FEFF and not U+0085.
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"^Peer message ([^[\s\u{feff}--\u{85}]]+) from (?:[^,\[\]\r\n]+, )?sessionId [^[\s\u{feff}--\u{85}]]+(?:\r?\n|$)",
        )
    });
    static OLD_HEADER: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^\[ASB Bridge peer message ([^[\s\u{feff}--\u{85}]]+) from "));
    let found = HEADER.captures(output).or_else(|| OLD_HEADER.captures(output))?;
    Some(found[1].to_owned())
}
