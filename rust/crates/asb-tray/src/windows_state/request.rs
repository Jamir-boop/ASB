//! The requests of the Windows tray to the engine on this PC.

use std::path::Path;
use std::time::Duration;

use asb_client::net::request::{Body, Method, Request};
use asb_core::js;
use asb_core::runtime_text::read_text;
use serde_json::Value;

use super::NO_PAIRING_LINK;

/// A POST with the port and the token of the runtime file, which it reads again each time. The error is the text for the user.
pub fn post(runtime_file: &Path, route: &str, body: &str) -> Result<Value, String> {
    post_with_limit(runtime_file, route, body, Duration::from_secs(10))
}

/// [`post`] with another time limit.
pub fn post_with_limit(runtime_file: &Path, route: &str, body: &str, limit: Duration) -> Result<Value, String> {
    let (base, token) = engine_of(runtime_file).ok_or(NO_PAIRING_LINK)?;
    let body = Body::Bytes(body.as_bytes());
    let request = Request { body, limit: Some(limit), ..Request::new(&base, route, Method::POST) };
    request.send_with_token(&token, None).map(Value::from).map_err(|error| error.text)
}

fn engine_of(runtime_file: &Path) -> Option<(String, String)> {
    let runtime = js::parse(&read_text(runtime_file).ok()?).ok()?;
    let port: u16 = js::string_of(&runtime["port"]).parse().ok()?;
    Some((format!("http://127.0.0.1:{port}"), js::string_of(&runtime["sourceToken"]).into_owned()))
}
