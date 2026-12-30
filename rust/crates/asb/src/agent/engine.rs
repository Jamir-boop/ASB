//! The requests of `asb agent` to the running engine, and the checks of their replies.

use std::time::Duration;

use asb_core::js;
use asb_core::path;
use asb_engine::instance::{RequestOptions, ServiceRuntime, request_instance};
use serde_json::{Value, json};

use super::Failure;

/// The engine leaves out a board that sent no report in this time.
const REPORT_AGE_MS: f64 = 45_000.0;

pub(super) struct Engine<'a> {
    pub runtime: &'a ServiceRuntime,
}

impl Engine<'_> {
    /// The body of a reply with status 200.
    pub async fn api(&self, route: &str, options: RequestOptions) -> Result<Value, Failure> {
        let reply = request_instance(self.runtime, route, options).await;
        let reply = reply.map_err(|error| Failure::new("connection_failed", error.message))?;
        let body = reply.body.to_value();
        let code = match reply.status_code {
            200 => return Ok(body),
            409 => {
                let message = "App sources changed. Read the current sources and repeat the command.";
                return Err(Failure::new("revision_conflict", message));
            }
            403 => "access_denied",
            400 => "invalid_source",
            _ => "api_error",
        };
        let message = body["error"].as_str().map(str::to_owned);
        let message = message.unwrap_or_else(|| format!("ASB returned HTTP {}.", reply.status_code));
        Err(Failure { code: code.into(), message })
    }

    pub async fn status(&self, timeout: Duration) -> Result<Value, Failure> {
        let options = RequestOptions { timeout, max_bytes: 16 * 1024, ..RequestOptions::default() };
        let value = self.api("/api/agent/status", options).await?;
        checked_status(&value, self.runtime.pid).ok_or_else(|| {
            let message = "ASB could not verify the running instance. Start the current ASB desktop or service.";
            Failure::new("unsupported_instance", message)
        })
    }

    /// The reply with the app sources, and the sources in it.
    pub async fn sources(&self) -> Result<(Value, Vec<Value>), Failure> {
        let options = RequestOptions { timeout: Duration::from_secs(15), ..RequestOptions::default() };
        let value = self.api("/api/sources", options).await?;
        let is_source = |source: &Value| ["id", "provider", "dataDir"].iter().all(|key| source[key].is_string());
        match value["sources"].as_array() {
            Some(sources) if is_revision(&value["revision"]) && sources.iter().all(is_source) => {
                let sources = sources.clone();
                Ok((value, sources))
            }
            _ => Err(Failure::new("invalid_response", "ASB sent an invalid source list.")),
        }
    }
}

/// 64 lower-case hex digits
pub(super) fn is_revision(value: &Value) -> bool {
    let is_hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    value.as_str().is_some_and(|text| text.len() == 64 && text.bytes().all(is_hex))
}

/// The field is there, and it is a revision or `null`.
fn is_revision_or_null(value: Option<&Value>) -> bool {
    value.is_some_and(|value| value.is_null() || is_revision(value))
}

/// The known fields of a status reply of this engine.
fn checked_status(value: &Value, pid: u32) -> Option<Value> {
    let is_folder = |key: &str| value[key].as_str().is_some_and(path::is_absolute);
    let is_valid = value["apiVersion"].as_f64() == Some(1.0)
        && value["pid"].as_f64() == Some(pid.into())
        && matches!(value["mode"].as_str(), Some("service" | "desktop"))
        && value["appVersion"].is_string()
        && is_folder("rootDir")
        && is_folder("sourcesPath")
        && is_revision(&value["sourcesRevision"])
        && is_revision_or_null(value.get("backendRevision"));
    let clients = value["ui"]["clients"].as_array().filter(|_| is_valid)?;
    let now_ms = js::now_ms() as f64;
    let clients = clients.iter().filter(|client| is_current(client, now_ms));
    let clients = clients.map(|client| {
        copy(client, &["clientId", "sourcesRevision", "profilesRevision", "profilesVisible", "dirty", "reportedAtMs"])
    });
    let clients: Vec<_> = clients.collect();
    let mut status = copy(
        value,
        &["apiVersion", "pid", "mode", "appVersion", "rootDir", "sourcesPath", "sourcesRevision", "backendRevision"],
    );
    status["ui"] = json!({ "clients": clients });
    Some(status)
}

/// A complete report of a board that is open now.
fn is_current(client: &Value, now_ms: f64) -> bool {
    client["clientId"].is_string()
        && is_revision_or_null(client.get("sourcesRevision"))
        && is_revision_or_null(client.get("profilesRevision"))
        && ["profilesVisible", "dirty"].iter().all(|key| client[key].is_boolean())
        && client["reportedAtMs"]
            .as_f64()
            .is_some_and(|at_ms| now_ms - at_ms < REPORT_AGE_MS && at_ms <= now_ms + 1000.0)
}

/// An object with these fields of `value`, in this order.
pub(super) fn copy(value: &Value, keys: &[&'static str]) -> Value {
    keys.iter().filter_map(|key| Some(((*key).to_owned(), value.get(key)?.clone()))).collect()
}

/// If the open boards show the app sources of the revision `target`: `{ status, clients }`.
pub(super) fn ui_evidence(instance: &Value, target: Option<&Value>, acknowledged_after_ms: f64) -> Value {
    let status_of = |client: &Value| {
        let is_reported = client["reportedAtMs"].as_f64().is_some_and(|at_ms| at_ms >= acknowledged_after_ms);
        let is_shown = client["profilesVisible"] != true || client.get("profilesRevision") == target;
        if !is_reported || client.get("sourcesRevision") != target || !is_shown {
            "pending"
        } else if client["dirty"] == true {
            "dirty"
        } else {
            "verified"
        }
    };
    let mut clients = instance["ui"]["clients"].as_array().cloned().unwrap_or_default();
    let states: Vec<_> = clients.iter().map(status_of).collect();
    let status = match states[..] {
        [] => "not-open",
        _ if states.contains(&"pending") => "pending",
        _ if states.contains(&"dirty") => "dirty",
        _ => "verified",
    };
    for (client, state) in clients.iter_mut().zip(states) {
        client["status"] = state.into();
    }
    json!({ "status": status, "clients": clients })
}

/// `left === right` for two values of two JSON texts: two objects are never the same.
pub(super) fn is_same(left: Option<&Value>, right: Option<&Value>) -> bool {
    !left.is_some_and(js::is_object) && left == right
}
