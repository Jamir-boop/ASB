//! The output of the engine commands of `asb agent` for a person.

use asb_core::js::{self, Lossless, Units, stringify_pretty_lossless};

use super::engine::ui_evidence;
use crate::hook::{self, is_text, text_in};

/// The text of a `TypeError`: 1.26.0 has no check for a reply that the engine never sends.
type Thrown = String;

/// `value.key`
fn field<'a>(value: Option<&'a Lossless>, key: &str) -> Result<Option<&'a Lossless>, Thrown> {
    match value {
        None => Err(format!("Cannot read properties of undefined (reading '{key}')")),
        Some(Lossless::Null) => Err(format!("Cannot read properties of null (reading '{key}')")),
        Some(value) => Ok(value.get(key)),
    }
}

/// `${value}`
fn shown(value: Option<&Lossless>) -> Result<String, Thrown> {
    match value {
        None => Ok("undefined".to_owned()),
        Some(value) => js::try_string_of(&value.to_value()).map(Into::into).map_err(|error| error.to_string()),
    }
}

fn is_missing(value: Option<&Lossless>) -> bool {
    matches!(value, None | Some(Lossless::Null))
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

/// `printable(value ?? '')`
fn printable_of(value: Option<&Lossless>) -> Result<String, Thrown> {
    if is_missing(value) { Ok(String::new()) } else { shown(value).map(|text| printable(&text)) }
}

fn items<'a>(value: Option<&'a Lossless>, name: &str, method: &str) -> Result<&'a [Lossless], Thrown> {
    match value {
        Some(Lossless::Array(items)) => Ok(items),
        Some(Lossless::Null) | None => field(value, method).map(|_| &[][..]),
        Some(_) => Err(format!("{name}.{method} is not a function")),
    }
}

fn is_truthy(value: Option<&Lossless>) -> bool {
    value.is_some_and(hook::is_truthy)
}

pub(super) fn human(result: &Lossless) -> Result<String, Thrown> {
    let get = |key: &str| result.get(key);
    if !is_truthy(get("ok")) && is_truthy(get("error")) {
        return Ok(format!("ASB agent: {}", shown(field(get("error"), "message")?)?));
    }
    match text_in(result, "command").map(Units::to_string_lossy).as_deref() {
        Some("status") => status(result),
        Some("peers") => peers(result),
        Some("sources.list") => sources(result),
        Some("sources.get") => Ok(get("source").map_or_else(|| "undefined".to_owned(), stringify_pretty_lossless)),
        Some("open-session") => open_session(result),
        Some("resolve-session") => resolve_session(result),
        _ => saved_sources(result),
    }
}

fn status(result: &Lossless) -> Result<String, Thrown> {
    let instance = result.get("instance");
    let text = |key: &str| shown(field(instance, key)?);
    let (version, mode, pid, root) = (text("appVersion")?, text("mode")?, text("pid")?, text("rootDir")?);
    let (file, revision) = (text("sourcesPath")?, text("sourcesRevision")?);
    let backend = if text("backendRevision")? == revision { "verified" } else { "pending" };
    let evidence = instance.map(|instance| ui_evidence(instance, instance.get("sourcesRevision"), 0.0));
    let ui = evidence.as_ref().and_then(|evidence| text_in(evidence, "status")).map(Units::to_string_lossy);
    let ui = ui.unwrap_or_default();
    Ok(format!(
        "ASB {version}: {mode}, PID {pid}.\nRoot: {root}\nSources file: {file}\nSources revision: {revision}.\nBackend: {backend}. UI: {ui}."
    ))
}

fn peers(value: &Lossless) -> Result<String, Thrown> {
    let mut lines = Vec::new();
    for peer in items(value.get("peers"), "result.peers", "map")? {
        let peer = Some(peer);
        let pid = format!("pid {}", shown(field(peer, "pid")?)?);
        let text = |key: &str| printable_of(field(peer, key)?);
        let mut parts = vec![text("address")?, text("status")?, pid, text("cwd")?];
        if is_truthy(field(peer, "duplicate")?) {
            parts.push("duplicate name".to_owned());
        }
        lines.push(parts.join("\t"));
    }
    if lines.is_empty() {
        lines.push("No live agents.".to_owned());
    }
    let missing = items(value.get("notInAsb"), "result.notInAsb", "length")?;
    if !missing.is_empty() {
        lines.push("Not in ASB:".to_owned());
    }
    for entry in missing {
        let text = |key: &str| printable_of(field(Some(entry), key)?);
        lines.push(format!("  {}\t{}", text("provider")?, text("home")?));
    }
    Ok(lines.join("\n"))
}

fn sources(value: &Lossless) -> Result<String, Thrown> {
    let line = |source: &Lossless| {
        let text = |key: &str| shown(source.get(key));
        let name = source
            .get("name")
            .filter(|name| **name != Lossless::Null)
            .map_or(Ok(String::new()), |name| shown(Some(name)))?;
        let state = if is_truthy(source.get("enabled")) { "enabled" } else { "disabled" };
        Ok([text("id")?, name, text("provider")?, state.to_owned(), text("label")?, text("dataDir")?].join("\t"))
    };
    let lines: Vec<_> =
        items(value.get("sources"), "result.sources", "map")?.iter().map(line).collect::<Result<_, Thrown>>()?;
    Ok(if lines.is_empty() { "No app sources.".to_owned() } else { lines.join("\n") })
}

fn open_session(value: &Lossless) -> Result<String, Thrown> {
    let notes = value.get("notes");
    match text_in(value, "result").map(Units::to_string_lossy).as_deref() {
        Some("live") => {
            let name = value.get("sendName").filter(|name| **name != Lossless::Null);
            let name = name.map_or(Ok("no Send name (its name is not unique)".to_owned()), |name| shown(Some(name)))?;
            let mut lines = vec![format!("live: {name}")];
            // A member session keeps its note: how a closed one runs.
            if is_text(value.get("location"), "member")
                && let Some(Lossless::Array(notes)) = notes
            {
                for note in notes {
                    lines.push(printable_of(Some(note))?);
                }
            }
            Ok(lines.join("\n"))
        }
        Some("refused") => Ok(format!("refused: {}", printable_of(value.get("message"))?)),
        _ => {
            let notes = if is_missing(notes) { &[] } else { items(notes, "result.notes?", "join")? };
            let notes =
                notes.iter().map(|note| if *note == Lossless::Null { Ok(String::new()) } else { shown(Some(note)) });
            let notes = notes.collect::<Result<Vec<_>, _>>()?.join(" ");
            let notes = if notes.is_empty() { "it is not live yet" } else { &notes };
            Ok(format!("opened, not live: {}", printable(notes)))
        }
    }
}

fn resolve_session(value: &Lossless) -> Result<String, Thrown> {
    let get = |key: &str| value.get(key);
    let mut lines = vec![format!("Session reference ({}): {}.", shown(get("form"))?, shown(get("availability"))?)];
    if let Some(Lossless::String(reference)) = get("compactReference") {
        lines.push(format!("Short reference: {}", printable(&reference.to_string_lossy())));
    }
    if is_truthy(get("identity")) {
        lines.push(format!("Reference: {}", printable_of(field(get("identity"), "reference")?)?));
    }
    if is_truthy(get("referenceUnavailable")) {
        lines.push(format!("No full reference: {}.", printable_of(get("referenceUnavailable"))?));
    }
    if let Some(display) = get("display").filter(|display| hook::is_truthy(display)) {
        let name = |key: &str| match display.get(key) {
            None | Some(Lossless::Null) => Ok("unknown".to_owned()),
            name => printable_of(name),
        };
        let mut line = format!("Machine: {}. Source: {}.", name("machineName")?, name("sourceName")?);
        if is_truthy(display.get("providerLabel")) {
            line += &format!(" App: {}.", printable_of(display.get("providerLabel"))?);
        }
        lines.push(line);
    }
    if is_truthy(get("location")) {
        lines.push(format!("Location: {}.", shown(get("location"))?));
    }
    lines.push(match get("sendName") {
        None => "Send name: none (the session is not open here, or its name is not unique)".to_owned(),
        name => format!("Send name: {}", shown(name)?),
    });
    Ok(lines.join("\n"))
}

fn saved_sources(value: &Lossless) -> Result<String, Thrown> {
    let changed = if is_truthy(value.get("changed")) { "saved" } else { "unchanged" };
    let verification = value.get("verification");
    let status = |key: &str| shown(field(field(verification, key)?, "status")?);
    let mut text = format!(
        "App sources {changed}.\nSaved: {}. Backend: {}. UI: {}.",
        status("saved")?,
        status("backend")?,
        status("ui")?
    );
    let error = field(verification, "error")?;
    if is_truthy(error) {
        text += &format!("\n{}", shown(field(error, "message")?)?);
    }
    Ok(text)
}
