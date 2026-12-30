//! The output of the engine commands of `asb agent` for a person.

use asb_core::js::{self, Lossless, Units, stringify_pretty_lossless};

use super::engine::ui_evidence;
use crate::hook::{is_text, is_truthy, text_in};

/// A field of a reply as text. A missing one is empty.
fn text(value: &Lossless, key: &str) -> String {
    let value = value.get(key).filter(|value| **value != Lossless::Null);
    value.map(|value| js::string_of(&value.to_value()).into_owned()).unwrap_or_default()
}

/// A text on one line of a terminal: each control character as `\x0a`.
pub(super) fn printable(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for char in text.chars() {
        if char.is_control() {
            result += &format!("\\x{:02x}", u32::from(char));
        } else {
            result.push(char);
        }
    }
    result
}

fn line(value: &Lossless, key: &str) -> String {
    printable(&text(value, key))
}

fn items<'a>(value: &'a Lossless, key: &str) -> &'a [Lossless] {
    match value.get(key) {
        Some(Lossless::Array(items)) => items,
        _ => &[],
    }
}

fn is_set(value: &Lossless, key: &str) -> bool {
    value.get(key).is_some_and(is_truthy)
}

pub(super) fn human(result: &Lossless) -> String {
    if !is_set(result, "ok")
        && let Some(error) = result.get("error").filter(|error| is_truthy(error))
    {
        return format!("ASB agent: {}", text(error, "message"));
    }
    match text(result, "command").as_str() {
        "status" => status(result),
        "peers" => peers(result),
        "sources.list" => sources(result),
        "sources.get" => result.get("source").map(stringify_pretty_lossless).unwrap_or_default(),
        "open-session" => open_session(result),
        "resolve-session" => resolve_session(result),
        _ => saved_sources(result),
    }
}

fn status(result: &Lossless) -> String {
    let instance = result.get("instance").unwrap_or(&Lossless::Null);
    let text = |key: &str| text(instance, key);
    let revision = text("sourcesRevision");
    let backend = if text("backendRevision") == revision { "verified" } else { "pending" };
    let evidence = ui_evidence(instance, instance.get("sourcesRevision"), 0.0);
    let ui = text_in(&evidence, "status").map(Units::to_string_lossy).unwrap_or_default();
    format!(
        "ASB {}: {}, PID {}.\nRoot: {}\nSources file: {}\nSources revision: {revision}.\nBackend: {backend}. UI: {ui}.",
        text("appVersion"),
        text("mode"),
        text("pid"),
        text("rootDir"),
        text("sourcesPath")
    )
}

fn peers(value: &Lossless) -> String {
    let mut lines = Vec::new();
    for peer in items(value, "peers") {
        let pid = format!("pid {}", text(peer, "pid"));
        let mut parts = vec![line(peer, "address"), line(peer, "status"), pid, line(peer, "cwd")];
        if is_set(peer, "duplicate") {
            parts.push("duplicate name".to_owned());
        }
        lines.push(parts.join("\t"));
    }
    if lines.is_empty() {
        lines.push("No live agents.".to_owned());
    }
    let missing = items(value, "notInAsb");
    if !missing.is_empty() {
        lines.push("Not in ASB:".to_owned());
    }
    lines.extend(missing.iter().map(|entry| format!("  {}\t{}", line(entry, "provider"), line(entry, "home"))));
    lines.join("\n")
}

fn sources(value: &Lossless) -> String {
    let line = |source: &Lossless| {
        let text = |key: &str| text(source, key);
        let state = if is_set(source, "enabled") { "enabled" } else { "disabled" };
        [text("id"), text("name"), text("provider"), state.to_owned(), text("label"), text("dataDir")].join("\t")
    };
    let lines: Vec<_> = items(value, "sources").iter().map(line).collect();
    if lines.is_empty() { "No app sources.".to_owned() } else { lines.join("\n") }
}

fn open_session(value: &Lossless) -> String {
    let notes = items(value, "notes").iter().map(|note| printable(&js::string_of(&note.to_value())));
    match text(value, "result").as_str() {
        "live" => {
            let name = text(value, "sendName");
            let name = if name.is_empty() { "no Send name (its name is not unique)" } else { &name };
            let mut lines = vec![format!("live: {name}")];
            // A member session keeps its note: how a closed one runs.
            if is_text(value.get("location"), "member") {
                lines.extend(notes);
            }
            lines.join("\n")
        }
        "refused" => format!("refused: {}", line(value, "message")),
        _ => {
            let notes = notes.collect::<Vec<_>>().join(" ");
            let notes = if notes.is_empty() { "it is not live yet" } else { &notes };
            format!("opened, not live: {notes}")
        }
    }
}

fn resolve_session(value: &Lossless) -> String {
    let mut lines = vec![format!("Session reference ({}): {}.", text(value, "form"), text(value, "availability"))];
    if is_set(value, "compactReference") {
        lines.push(format!("Short reference: {}", line(value, "compactReference")));
    }
    if let Some(identity) = value.get("identity").filter(|identity| is_truthy(identity)) {
        lines.push(format!("Reference: {}", line(identity, "reference")));
    }
    if is_set(value, "referenceUnavailable") {
        lines.push(format!("No full reference: {}.", line(value, "referenceUnavailable")));
    }
    if let Some(display) = value.get("display").filter(|display| is_truthy(display)) {
        let name = |key: &str| Some(line(display, key)).filter(|name| !name.is_empty()).unwrap_or("unknown".to_owned());
        let mut line = format!("Machine: {}. Source: {}.", name("machineName"), name("sourceName"));
        if is_set(display, "providerLabel") {
            line += &format!(" App: {}.", name("providerLabel"));
        }
        lines.push(line);
    }
    if is_set(value, "location") {
        lines.push(format!("Location: {}.", text(value, "location")));
    }
    let name = text(value, "sendName");
    lines.push(if name.is_empty() {
        "Send name: none (the session is not open here, or its name is not unique)".to_owned()
    } else {
        format!("Send name: {name}")
    });
    lines.join("\n")
}

fn saved_sources(value: &Lossless) -> String {
    let changed = if is_set(value, "changed") { "saved" } else { "unchanged" };
    let verification = value.get("verification").unwrap_or(&Lossless::Null);
    let status = |key: &str| verification.get(key).map(|part| text(part, "status")).unwrap_or_default();
    let mut result = format!(
        "App sources {changed}.\nSaved: {}. Backend: {}. UI: {}.",
        status("saved"),
        status("backend"),
        status("ui")
    );
    if let Some(error) = verification.get("error").filter(|error| is_truthy(error)) {
        result += &format!("\n{}", text(error, "message"));
    }
    result
}
