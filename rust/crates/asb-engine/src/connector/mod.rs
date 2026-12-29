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

/// `Buffer.from(text, 'base64')`: the first `=` ends the text, both alphabets count, and each other character is left out.
fn node_base64(text: &str) -> Vec<u8> {
    use base64::Engine as _;
    use base64::alphabet::STANDARD;
    use base64::engine::general_purpose::{GeneralPurpose, NO_PAD};
    let mut letters: String = text
        .chars()
        .take_while(|letter| *letter != '=')
        .map(|letter| match letter {
            '-' => '+',
            '_' => '/',
            letter => letter,
        })
        .filter(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '+' | '/'))
        .collect();
    if letters.len() % 4 == 1 {
        letters.pop();
    }
    let engine = GeneralPurpose::new(&STANDARD, NO_PAD.with_decode_allow_trailing_bits(true));
    engine.decode(letters).unwrap_or_default()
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
    let text = |value: &Lossless| match value {
        Lossless::String(units) => Some(units.to_string_lossy()),
        _ => None,
    };
    let addresses = match entry.get("addresses") {
        Some(Lossless::Array(items)) => items.iter().filter_map(text).collect(),
        _ => Vec::new(),
    };
    let port = match entry.get("gatewayPort") {
        Some(Lossless::Number(port)) => *port as u32,
        _ => 0,
    };
    // The baseline compares the fingerprint with `!==`, so a list never matches.
    let fingerprint = entry.get("fingerprint").and_then(text).unwrap_or_default();
    Gateway { addresses, port, fingerprint, token: secret_text(entry, "token") }
}

/// `left.length === right.length && timingSafeEqual(left, right)`
fn constant_time(left: &[u8], right: &[u8]) -> bool {
    let difference = left.iter().zip(right).fold(0, |all, (a, b)| std::hint::black_box(all | (a ^ b)));
    left.len() == right.len() && difference == 0
}
