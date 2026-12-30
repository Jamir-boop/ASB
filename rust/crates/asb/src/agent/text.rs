//! The output of the engine commands of `asb agent` for a person.

use asb_core::js;
use serde_json::Value;

use super::engine::ui_evidence;

/// A field of a reply as text. A missing one is empty.
fn text(value: &Value, key: &str) -> String {
    if value[key].is_null() { String::new() } else { js::string_of(&value[key]).into_owned() }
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

fn line(value: &Value, key: &str) -> String {
    printable(&text(value, key))
}

fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}

fn is_set(value: &Value, key: &str) -> bool {
    js::truthy(&value[key])
}

pub(super) fn human(result: &Value) -> String {
    if !is_set(result, "ok") && is_set(result, "error") {
        return format!("ASB agent: {}", text(&result["error"], "message"));
    }
    match text(result, "command").as_str() {
        "status" => status(result),
        "peers" => peers(result),
        "sources.list" => sources(result),
        "sources.get" => result.get("source").map(js::stringify_pretty).unwrap_or_default(),
        "open-session" => open_session(result),
        "resolve-session" => resolve_session(result),
        _ => saved_sources(result),
    }
}

fn status(result: &Value) -> String {
    let instance = &result["instance"];
    let text = |key: &str| text(instance, key);
    let revision = text("sourcesRevision");
    let backend = if text("backendRevision") == revision { "verified" } else { "pending" };
    let evidence = ui_evidence(instance, instance.get("sourcesRevision"), 0.0);
    let ui = evidence["status"].as_str().unwrap_or_default();
    format!(
        "ASB {}: {}, PID {}.\nRoot: {}\nSources file: {}\nSources revision: {revision}.\nBackend: {backend}. UI: {ui}.",
        text("appVersion"),
        text("mode"),
        text("pid"),
        text("rootDir"),
        text("sourcesPath")
    )
}

fn peers(value: &Value) -> String {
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
    let mut missing = missing.map(|entry| format!("  {}\t{}", line(entry, "provider"), line(entry, "home"))).peekable();
    if missing.peek().is_some() {
        lines.push("Not in ASB:".to_owned());
    }
    lines.extend(missing);
    lines.join("\n")
}

fn sources(value: &Value) -> String {
    let line = |source: &Value| {
        let text = |key: &str| text(source, key);
        let state = if is_set(source, "enabled") { "enabled" } else { "disabled" };
        [text("id"), text("name"), text("provider"), state.to_owned(), text("label"), text("dataDir")].join("\t")
    };
    let lines: Vec<_> = items(value, "sources").map(line).collect();
    if lines.is_empty() { "No app sources.".to_owned() } else { lines.join("\n") }
}

fn open_session(value: &Value) -> String {
    let notes = items(value, "notes").map(|note| printable(&js::string_of(note)));
    match text(value, "result").as_str() {
        "live" => {
            let name = text(value, "sendName");
            let name = if name.is_empty() { "no Send name (its name is not unique)" } else { &name };
            let mut lines = vec![format!("live: {name}")];
            // A member session keeps its note: how a closed one runs.
            if value["location"] == "member" {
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

fn resolve_session(value: &Value) -> String {
    let mut lines = vec![format!("Session reference ({}): {}.", text(value, "form"), text(value, "availability"))];
    if is_set(value, "compactReference") {
        lines.push(format!("Short reference: {}", line(value, "compactReference")));
    }
    if is_set(value, "identity") {
        lines.push(format!("Reference: {}", line(&value["identity"], "reference")));
    }
    if is_set(value, "referenceUnavailable") {
        lines.push(format!("No full reference: {}.", line(value, "referenceUnavailable")));
    }
    if is_set(value, "display") {
        let display = &value["display"];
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

fn saved_sources(value: &Value) -> String {
    let changed = if is_set(value, "changed") { "saved" } else { "unchanged" };
    let verification = &value["verification"];
    let status = |key: &str| text(&verification[key], "status");
    let mut result = format!(
        "App sources {changed}.\nSaved: {}. Backend: {}. UI: {}.",
        status("saved"),
        status("backend"),
        status("ui")
    );
    if is_set(verification, "error") {
        result += &format!("\n{}", text(&verification["error"], "message"));
    }
    result
}
