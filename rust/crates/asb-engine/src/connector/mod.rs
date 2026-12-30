//! `asb connector`: the MCP server, its tools, the inbox events, the tunnel, and the command.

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

use asb_core::js;
use base64::Engine as _;
use base64::alphabet::STANDARD;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use serde_json::{Map, Value};

/// Standard base64, with or without its padding; empty for a text that is not.
fn decode_base64(text: &str) -> Vec<u8> {
    const LOOSE: GeneralPurposeConfig = GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true);
    GeneralPurpose::new(&STANDARD, LOOSE).decode(text).unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn label_ok(label: &str) -> bool {
    (1..=32).contains(&label.len())
        && label.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The device token or the URL secret of a valid entry, as the baseline puts it into a header or a path: also from a list with one text.
fn secret_text(entry: &Value, name: &str) -> String {
    js::string_of(&entry[name]).into_owned()
}

/// `config?.connectors ?? {}`
fn connectors_of(config: Option<&Value>) -> Map<String, Value> {
    config.and_then(|config| config["connectors"].as_object()).cloned().unwrap_or_default()
}

/// The gateway of a valid entry.
fn gateway_of(entry: &Value) -> Gateway {
    let addresses = entry["addresses"].as_array().into_iter().flatten().filter_map(Value::as_str);
    Gateway {
        addresses: addresses.map(str::to_owned).collect(),
        port: entry["gatewayPort"].as_u64().unwrap_or_default() as u32,
        fingerprint: entry["fingerprint"].as_str().unwrap_or_default().to_owned(),
        token: secret_text(entry, "token"),
    }
}

/// `left.length === right.length && timingSafeEqual(left, right)`
fn constant_time(left: &[u8], right: &[u8]) -> bool {
    let difference = left.iter().zip(right).fold(0, |all, (a, b)| std::hint::black_box(all | (a ^ b)));
    left.len() == right.len() && difference == 0
}
