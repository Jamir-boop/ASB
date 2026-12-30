//! `asb connector`: the MCP server, its tools, the inbox events, the tunnel, and the command
//! (`scripts/asb-connector.mjs`, `src/connector-events.mjs`).

pub mod cli;
mod events;
mod gateway_client;
mod mcp;
mod tools;
mod tunnel;

pub use events::{
    DEFAULT_HOSTS, Events, EventsOptions, Post, callback_allowed, events_path, forget as forget_events, sign_webhook,
    valid_webhook_secret,
};
pub use gateway_client::{Gateway, GatewayCall, GatewayError, GatewayReply, gateway_request};
pub use mcp::{Connector, ConnectorOptions, Timers, UsageOptions, serve};
pub use tools::{INSTRUCTIONS, board_summary, label_from_title};
pub use tunnel::{ExecError, ExecOutput, funnel_command};

use asb_core::js::Lossless;
use asb_core::machine_group::{text, text_of};
use base64::Engine as _;
use base64::alphabet::STANDARD;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};

/// Standard base64, with or without its padding; empty for a text that is not.
fn decode_base64(text: &str) -> Vec<u8> {
    const LOOSE: GeneralPurposeConfig = GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true);
    GeneralPurpose::new(&STANDARD, LOOSE).decode(text).unwrap_or_default()
}

fn text_or_null(value: Option<&str>) -> Lossless {
    value.map_or(Lossless::Null, text)
}

fn number_of(value: Option<&Lossless>) -> Option<f64> {
    match value {
        Some(Lossless::Number(value)) => Some(*value),
        _ => None,
    }
}

fn set(value: &mut Lossless, key: &str, next: Lossless) {
    if let Lossless::Object(fields) = value {
        fields.insert(key.into(), next);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn label_ok(label: &str) -> bool {
    (1..=32).contains(&label.len())
        && label.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The device token or the URL secret of a valid entry, as the baseline puts it into a header or a path: also from a list with one text.
fn secret_text(entry: &Lossless, name: &str) -> String {
    asb_core::connector::tested_text(entry.get(name)).unwrap_or_default()
}

/// `config?.connectors ?? {}`
fn connectors_of(config: Option<&Lossless>) -> Lossless {
    match config.and_then(|value| value.get("connectors")) {
        Some(value @ Lossless::Object(_)) => value.clone(),
        _ => Lossless::Object(Default::default()),
    }
}

/// The gateway of a valid entry.
fn gateway_of(entry: &Lossless) -> Gateway {
    let addresses = match entry.get("addresses") {
        Some(Lossless::Array(items)) => items.iter().filter_map(|item| text_of(Some(item))).collect(),
        _ => Vec::new(),
    };
    let port = number_of(entry.get("gatewayPort")).unwrap_or_default() as u32;
    let fingerprint = text_of(entry.get("fingerprint")).unwrap_or_default();
    Gateway { addresses, port, fingerprint, token: secret_text(entry, "token") }
}

/// `left.length === right.length && timingSafeEqual(left, right)`
fn constant_time(left: &[u8], right: &[u8]) -> bool {
    let difference = left.iter().zip(right).fold(0, |all, (a, b)| std::hint::black_box(all | (a ^ b)));
    left.len() == right.len() && difference == 0
}
