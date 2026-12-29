//! The frames of the wire, and the text around a peer message.

use std::io;
use std::sync::LazyLock;

use asb_core::claude::registry::is_phone_name;
use asb_core::js::{self, Lossless, Units};
use asb_core::uri::decode_component;
use regex::Regex;
use serde_json::json;

use super::registry::{Peer, is_connector_name, is_known_mode};
use super::send::{SendError, SendRefused};
use crate::zod::{self, Field, NumberRule, Schema, TextRule, pattern, units_of};

/// The longest line of a frame in UTF-16 units, so also the longest message text.
pub const MAX_LINE_LENGTH: usize = 1_048_576;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// The words of the owner from a phone. It is not a user frame, so an older receiver refuses it and does not show it as a peer message.
    PhoneInput,
    User,
    MessageStatus,
    NotifyWhenIdle,
    IdleNotice,
}

/// A checked frame, with its keys in the order of its form.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub kind: FrameKind,
    value: Lossless,
}

/// `frameSchema`: the first form that fits gives the kind, so the order counts.
fn forms() -> [(FrameKind, Schema); 5] {
    let content = || Schema::Text(vec![TextRule::Min(1), TextRule::Max(MAX_LINE_LENGTH)]);
    let head = |kind: &str| vec![("msgV", Field::Needed(zod::literal(1))), ("type", Field::Needed(zod::literal(kind)))];
    let with = |mut fields: Vec<(&'static str, Field)>, more: Vec<(&'static str, Field)>| {
        fields.extend(more);
        fields
    };
    let control = |action: &str, more| {
        let fields = vec![
            ("from", Field::Needed(zod::text())),
            ("session_id", Field::Optional(zod::uuid())),
            ("action", Field::Needed(zod::literal(action))),
        ];
        Schema::Object(with(with(head("control"), fields), more))
    };
    let message =
        Schema::Object(vec![("role", Field::Needed(zod::literal("user"))), ("content", Field::Needed(content()))]);
    let phone = with(
        head("phone-input"),
        vec![
            ("msg_id", Field::Needed(zod::uuid())),
            ("from", Field::Needed(zod::text())),
            ("session_id", Field::Needed(zod::uuid())),
            ("text", Field::Needed(content())),
        ],
    );
    let user = with(
        head("user"),
        vec![
            ("msg_id", Field::Needed(zod::uuid())),
            ("from", Field::Needed(zod::text())),
            ("session_id", Field::Optional(zod::uuid())),
            ("priority", Field::Optional(zod::one_of(&["now", "next", "later"]))),
            ("file_attachments", Field::Optional(Schema::List(Schema::Unknown.into(), None, None))),
            ("message", Field::Needed(message)),
        ],
    );
    let status = vec![
        ("orig_msg_id", Field::Needed(zod::uuid())),
        ("status", Field::Needed(zod::one_of(&["held", "denied", "expired", "delivered", "refused", "dropped"]))),
        ("status_detail", Field::Optional(zod::text())),
        ("reason", Field::Optional(zod::text())),
        ("drop_reason", Field::Optional(zod::text())),
        ("dropped_msg_ids", Field::Optional(Schema::List(zod::uuid().into(), None, Some(256)))),
    ];
    let notify = vec![("msg_id", Field::Needed(zod::uuid())), ("from_mode", Field::Optional(zod::text()))];
    let idle = vec![
        ("msg_id", Field::Optional(zod::uuid())),
        ("orig_msg_id", Field::Needed(zod::uuid())),
        ("state", Field::Needed(zod::text())),
        ("finished_at", Field::Optional(Schema::Number(vec![NumberRule::Min(0.0)]))),
        ("detail", Field::Optional(Schema::Text(vec![TextRule::Max(65_536)]))),
        ("from_mode", Field::Optional(zod::text())),
    ];
    [
        (FrameKind::PhoneInput, Schema::Strict(phone)),
        (FrameKind::User, Schema::Object(user)),
        (FrameKind::MessageStatus, control("peer_message_status", status)),
        (FrameKind::NotifyWhenIdle, control("notify_when_idle", notify)),
        (FrameKind::IdleNotice, control("peer_idle_notice", idle)),
    ]
}

/// `frameSchema` as a part of another schema.
pub fn frame_schema() -> Schema {
    Schema::Union(forms().map(|(_, schema)| schema).into())
}

impl Frame {
    /// `frameSchema.safeParse(value).data`. The error is the one that `safeParse` throws (`ZodError::is_thrown`).
    pub fn parse(value: &Lossless) -> io::Result<Option<Self>> {
        static FORMS: LazyLock<[(FrameKind, Schema); 5]> = LazyLock::new(forms);
        for (kind, schema) in &*FORMS {
            match schema.parse(Some(value)) {
                Ok(value) => return Ok(Some(Self { kind: *kind, value })),
                Err(error) if error.is_thrown() => return Err(error.into()),
                Err(_) => {}
            }
        }
        Ok(None)
    }

    pub fn value(&self) -> &Lossless {
        &self.value
    }

    /// `frame[key]` of a text; `None` for a missing key.
    pub fn units(&self, key: &str) -> Option<&Units> {
        units_of(&self.value, key)
    }

    /// `units` with U+FFFD for each lone surrogate: enough for an ID, a status, or an address.
    pub fn text(&self, key: &str) -> Option<String> {
        self.units(key).map(Units::to_string_lossy)
    }

    /// `frame.message.content` of a user frame.
    pub fn content(&self) -> Option<&Units> {
        units_of(self.value.get("message")?, "content")
    }

    pub fn is_control(&self) -> bool {
        !matches!(self.kind, FrameKind::PhoneInput | FrameKind::User)
    }
}

/// `uds:` and the path, where each byte of another character is `%XX`.
pub fn peer_address(path: &str) -> String {
    let mut address = String::from("uds:");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b":_/.\\-".contains(&byte) {
            address.push(char::from(byte));
        } else {
            address += &format!("%{byte:02X}");
        }
    }
    address
}

/// The path of a peer address.
pub fn socket_path(address: &str) -> io::Result<String> {
    let path = address.strip_prefix("uds:").ok_or_else(|| io::Error::other("Invalid peer address"))?;
    decode_component(path).ok_or_else(|| io::Error::other("URI error"))
}

/// The frame that gives the words of the owner to the session `target_id`.
pub fn phone_input_frame(sender: &Peer, target_id: &str, id: &str, text: &Units) -> Lossless {
    let mut frame = Lossless::from(json!({ "msgV": 1, "type": "phone-input", "msg_id": id,
        "from": peer_address(&sender.messaging_socket_path), "session_id": target_id }));
    if let Lossless::Object(map) = &mut frame {
        map.insert("text".into(), text.clone().into());
    }
    frame
}

/// A `phone-input` frame counts only from a relay row with a name of the owner or of an AI account.
pub fn verify_phone_input(frame: &Frame, sender: &Peer, target_session_id: &str) -> bool {
    let name = sender.name.to_string_lossy();
    sender.is_relay()
        && (is_phone_name(&name) || is_connector_name(&name))
        && frame.units("from") == Some(&(&*peer_address(&sender.messaging_socket_path)).into())
        && frame.units("session_id") == Some(&target_session_id.into())
}

/// The first tag, when the text starts with it.
fn envelope(text: &str) -> Option<&str> {
    // `\s` of JavaScript has U+FEFF and not U+0085.
    static ENVELOPE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^<cross-session-message[\s\u{feff}--\u{85}][^>]*>"));
    Some(ENVELOPE.find(text)?.as_str())
}

/// The permission mode of the sender in the tag of a peer message.
pub fn sender_mode(text: &str) -> Option<String> {
    static MODE: LazyLock<Regex> = LazyLock::new(|| pattern(r#"[\s\u{feff}--\u{85}]from-mode="([^"]*)""#));
    Some(MODE.captures(envelope(text)?)?[1].to_owned())
}

/// The hop tokens in the tag of a peer message.
pub fn hop_chain(text: &str) -> Vec<String> {
    static CHAIN: LazyLock<Regex> =
        LazyLock::new(|| pattern(r#"[\s\u{feff}--\u{85}]hop-chain="([a-f0-9]{24}(?:,[a-f0-9]{24}){0,31})""#));
    let found = envelope(text).and_then(|envelope| CHAIN.captures(envelope));
    found.map_or_else(Vec::new, |found| found[1].split(',').map(str::to_owned).collect())
}

/// The sender of a `user_frame`. `name` is the registered name: the receiver replies to what its list of agents shows.
#[derive(Clone, Copy, Debug)]
pub struct Sender<'a> {
    pub address: &'a str,
    pub name: &'a str,
    pub session_id: &'a str,
    pub mode: &'a str,
    /// The hop token of the sender.
    pub token: Option<&'a str>,
}

/// The frame of a peer message for the session `target_id`. `previous` is the hop chain of the message that this one answers.
pub fn user_frame(target_id: &str, sender: &Sender, id: &str, text: &Units, previous: &[String]) -> Lossless {
    let Sender { address, name, session_id, mode, token } = *sender;
    let token = token.filter(|token| !token.is_empty());
    let chain: Vec<&str> = previous.iter().map(String::as_str).chain(token).collect();
    let chain = chain[chain.len().saturating_sub(32)..].join(",");
    let chain = if chain.is_empty() { chain } else { format!(" hop-chain=\"{chain}\"") };
    let mode = if is_known_mode(mode) { format!(" from-mode=\"{mode}\"") } else { String::new() };
    let head = format!(
        "<cross-session-message from=\"{address}\" from-session=\"{session_id}\"{chain} from-name=\"{name}\"{mode}>\n"
    );
    let content = text
        .replace_all("</cross-session-message", "<\\/cross-session-message")
        .between(&head, "\n</cross-session-message>");
    let mut message = Lossless::from(json!({ "role": "user" }));
    let mut frame =
        Lossless::from(json!({ "msgV": 1, "msg_id": id, "type": "user", "priority": "next", "from": address,
        "session_id": target_id }));
    if let (Lossless::Object(frame), Lossless::Object(fields)) = (&mut frame, &mut message) {
        fields.insert("content".into(), content.into());
        frame.insert("message".into(), message);
    }
    frame
}

/// The line of a frame, without its line end.
pub fn serialize_frame(frame: &Lossless) -> Result<String, SendError> {
    let line = js::stringify_lossless(frame);
    let length = js::utf16_len(&line);
    if length > MAX_LINE_LENGTH {
        return Err(SendRefused::new(format!(
            "Message too large: serialized length {length} exceeds {MAX_LINE_LENGTH} characters; nothing sent"
        ))
        .into());
    }
    Ok(line)
}
