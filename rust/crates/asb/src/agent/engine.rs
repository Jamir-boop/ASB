//! The requests of `asb agent` to the running engine, and the checks of their replies.

use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::path;
use asb_engine::instance::{RequestOptions, ServiceRuntime, request_instance};

use super::Failure;
use crate::hook::{is_text, object, text_in, text_of};

/// The engine leaves out a board that sent no report in this time.
const REPORT_AGE_MS: f64 = 45_000.0;

pub(super) struct Engine<'a> {
    pub runtime: &'a ServiceRuntime,
}

impl Engine<'_> {
    /// The body of a reply with status 200.
    pub async fn api(&self, route: &str, options: RequestOptions) -> Result<Lossless, Failure> {
        let reply = request_instance(self.runtime, route, options).await;
        let reply = reply.map_err(|error| Failure::new("connection_failed", error.message))?;
        let code = match reply.status_code {
            200 => return Ok(reply.body),
            409 => {
                let message = "App sources changed. Read the current sources and repeat the command.";
                return Err(Failure::new("revision_conflict", message));
            }
            403 => "access_denied",
            400 => "invalid_source",
            _ => "api_error",
        };
        let message = text_in(&reply.body, "error").cloned();
        let message = message.unwrap_or_else(|| (&*format!("ASB returned HTTP {}.", reply.status_code)).into());
        Err(Failure { code: code.into(), message })
    }

    pub async fn status(&self, timeout: Duration) -> Result<Lossless, Failure> {
        let options = RequestOptions { timeout, max_bytes: 16 * 1024, ..RequestOptions::default() };
        let value = self.api("/api/agent/status", options).await?;
        checked_status(&value, self.runtime.pid).ok_or_else(|| {
            let message = "ASB could not verify the running instance. Start the current ASB desktop or service.";
            Failure::new("unsupported_instance", message)
        })
    }

    /// The reply with the app sources, and the sources in it.
    pub async fn sources(&self) -> Result<(Lossless, Vec<Lossless>), Failure> {
        let options = RequestOptions { timeout: Duration::from_secs(15), ..RequestOptions::default() };
        let value = self.api("/api/sources", options).await?;
        let is_source =
            |source: &Lossless| ["id", "provider", "dataDir"].iter().all(|key| text_in(source, key).is_some());
        match value.get("sources") {
            Some(Lossless::Array(sources)) if is_revision(value.get("revision")) && sources.iter().all(is_source) => {
                let sources = sources.clone();
                Ok((value, sources))
            }
            _ => Err(Failure::new("invalid_response", "ASB sent an invalid source list.")),
        }
    }
}

/// 64 lower-case hex digits
pub(super) fn is_revision(value: Option<&Lossless>) -> bool {
    let is_hex = |unit: &u16| matches!(*unit, 0x30..=0x39 | 0x61..=0x66);
    matches!(value, Some(Lossless::String(text)) if text.len() == 64 && text.as_slice().iter().all(is_hex))
}

fn is_revision_or_null(value: Option<&Lossless>) -> bool {
    value == Some(&Lossless::Null) || is_revision(value)
}

/// The known fields of a status reply of this engine.
fn checked_status(value: &Lossless, pid: u32) -> Option<Lossless> {
    let field = |key: &str| value.get(key);
    let is_folder = |key: &str| text_in(value, key).is_some_and(|folder| path::is_absolute(&folder.to_string_lossy()));
    let is_valid = field("apiVersion") == Some(&Lossless::Number(1.0))
        && field("pid") == Some(&Lossless::Number(pid.into()))
        && ["service", "desktop"].iter().any(|mode| is_text(field("mode"), mode))
        && text_in(value, "appVersion").is_some()
        && is_folder("rootDir")
        && is_folder("sourcesPath")
        && is_revision(field("sourcesRevision"))
        && is_revision_or_null(field("backendRevision"));
    let Some(Lossless::Array(clients)) = field("ui").and_then(|ui| ui.get("clients")).filter(|_| is_valid) else {
        return None;
    };
    let now_ms = js::now_ms() as f64;
    let clients = clients.iter().filter(|client| is_current(client, now_ms));
    let clients = clients.map(|client| {
        copy(client, &["clientId", "sourcesRevision", "profilesRevision", "profilesVisible", "dirty", "reportedAtMs"])
    });
    let ui = object([("clients", Lossless::Array(clients.collect()))]);
    let mut status = copy(
        value,
        &["apiVersion", "pid", "mode", "appVersion", "rootDir", "sourcesPath", "sourcesRevision", "backendRevision"],
    );
    super::set(&mut status, "ui", ui);
    Some(status)
}

/// A complete report of a board that is open now.
fn is_current(client: &Lossless, now_ms: f64) -> bool {
    let field = |key: &str| client.get(key);
    text_in(client, "clientId").is_some()
        && is_revision_or_null(field("sourcesRevision"))
        && is_revision_or_null(field("profilesRevision"))
        && ["profilesVisible", "dirty"].iter().all(|key| matches!(field(key), Some(Lossless::Bool(_))))
        && matches!(field("reportedAtMs"), Some(Lossless::Number(at_ms))
            if at_ms.is_finite() && now_ms - at_ms < REPORT_AGE_MS && *at_ms <= now_ms + 1000.0)
}

/// An object with these fields of `value`, in this order.
pub(super) fn copy(value: &Lossless, keys: &[&'static str]) -> Lossless {
    object(keys.iter().filter_map(|key| Some((*key, value.get(key)?.clone()))))
}

/// If the open boards show the app sources of the revision `target`: `{ status, clients }`.
pub(super) fn ui_evidence(instance: &Lossless, target: Option<&Lossless>, acknowledged_after_ms: f64) -> Lossless {
    let status_of = |client: &Lossless| {
        let is_reported =
            matches!(client.get("reportedAtMs"), Some(Lossless::Number(at)) if *at >= acknowledged_after_ms);
        let is_shown =
            client.get("profilesVisible") != Some(&Lossless::Bool(true)) || client.get("profilesRevision") == target;
        match client.get("dirty") {
            _ if !is_reported || client.get("sourcesRevision") != target || !is_shown => "pending",
            Some(Lossless::Bool(true)) => "dirty",
            _ => "verified",
        }
    };
    let clients = match instance.get("ui").and_then(|ui| ui.get("clients")) {
        Some(Lossless::Array(clients)) => &clients[..],
        _ => &[],
    };
    let states: Vec<_> = clients.iter().map(status_of).collect();
    let status = match states[..] {
        [] => "not-open",
        _ if states.contains(&"pending") => "pending",
        _ if states.contains(&"dirty") => "dirty",
        _ => "verified",
    };
    let clients = clients.iter().zip(&states).map(|(client, state)| {
        let mut client = client.clone();
        super::set(&mut client, "status", text_of(state));
        client
    });
    object([("status", text_of(status)), ("clients", Lossless::Array(clients.collect()))])
}

/// `left === right` for two values of two JSON texts: two objects are never the same.
pub(super) fn is_same(left: Option<&Lossless>, right: Option<&Lossless>) -> bool {
    !matches!(left, Some(Lossless::Array(_) | Lossless::Object(_))) && left == right
}
