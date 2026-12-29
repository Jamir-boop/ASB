//! `asb agent sources`: reads and changes the app sources of the running engine, and checks that the engine and its boards took a change.

use std::fs::OpenOptions;
use std::io::{self, Read as _};
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::path;
use asb_core::sources::store_identity;
use asb_engine::instance::RequestOptions;

use super::engine::{Engine, copy, is_revision, is_same, ui_evidence};
use super::{Failure, set, success};
use crate::hook::{is_text, is_truthy, object, read_input, text_in, text_of};

const FIELDS: &[&str] = &[
    "id",
    "provider",
    "label",
    "dataDir",
    "launcher",
    "enabled",
    "projectsDir",
    "remoteClaude",
    "color",
    "showMarker",
];
/// The fields that a user can change.
const EDITABLE: &[&str] = FIELDS.split_at(1).1;
const CLAUDE: &str = "claude-desktop-code";
const MAX_INPUT: usize = 64 * 1024;
/// The time for the engine and its boards to take a change.
const VERIFY_MS: i64 = 2_500;

pub(super) enum SourceCommand<'a> {
    List,
    Get(&'a str),
    Remove(&'a str),
    Add { file: &'a str },
    Update { id: &'a str, file: &'a str },
}

impl SourceCommand<'_> {
    fn name(&self) -> &'static str {
        match self {
            Self::List => "sources.list",
            Self::Get(_) => "sources.get",
            Self::Remove(_) => "sources.remove",
            Self::Add { .. } => "sources.add",
            Self::Update { .. } => "sources.update",
        }
    }

    /// The fields from the JSON file of the user, or from stdin.
    pub fn read_input(&self) -> Result<Option<Lossless>, Failure> {
        let (Self::Add { file } | Self::Update { file, .. }) = self else { return Ok(None) };
        let invalid = |message: &str| Failure::new("invalid_input", message);
        let text = if *file == "-" { read_input(MAX_INPUT).map_err(unreadable) } else { read_file(file) };
        let text = text.map_err(invalid)?;
        let text = text.ok_or_else(|| invalid("The source JSON must be at most 64 KiB."))?;
        let value = js::parse_lossless(&text);
        let value = value.map_err(|_| invalid("The source file must contain one JSON object."))?;
        let is_editable = |key: &Units| EDITABLE.iter().any(|name| *key == Units::from(*name));
        match &value {
            Lossless::Object(fields) if !fields.is_empty() && fields.keys().all(is_editable) => Ok(Some(value)),
            _ => Err(invalid(&format!("Use only these editable source fields: {}.", EDITABLE.join(", ")))),
        }
    }
}

fn unreadable(_: io::Error) -> &'static str {
    "Cannot read the source JSON file."
}

/// `None` for a file that is too large. The error is the text for the user.
fn read_file(file: &str) -> Result<Option<String>, &'static str> {
    let mut options = OpenOptions::new();
    options.read(true);
    // No wait for the other end of a named pipe.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, rustix::fs::OFlags::NONBLOCK.bits().cast_signed());
    // FILE_FLAG_BACKUP_SEMANTICS: Node.js also opens a folder.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0200_0000);
    let handle = options.open(file).map_err(unreadable)?;
    if !handle.metadata().map_err(unreadable)?.is_file() {
        return Err("The source JSON path must be a regular file.");
    }
    let mut bytes = Vec::new();
    handle.take(MAX_INPUT as u64 + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    Ok((bytes.len() <= MAX_INPUT).then(|| String::from_utf8_lossy(&bytes).into_owned()))
}

/// The source with this ID, else the one with this name.
fn find_source<'a>(sources: &'a [Lossless], selector: &str) -> Result<Option<&'a Lossless>, Failure> {
    let with = |key: &'static str| sources.iter().filter(move |source| is_text(source.get(key), selector));
    if let Some(source) = with("id").next() {
        return Ok(Some(source));
    }
    if with("name").count() > 1 {
        let message = format!("More than one app source uses the name {selector}. Use its id.");
        return Err(Failure::new("source_ambiguous", &message));
    }
    Ok(with("name").next())
}

/// `path.resolve` of an absolute path, for a comparison. The rules of a path look only at ASCII characters, so a private character can stand for each
/// surrogate. Both halves of a pair get one too: a real private character is then never equal to half an emoji.
fn resolved(folder: &Units) -> String {
    let letter = |unit: &u16| {
        let unit = u32::from(*unit);
        char::from_u32(unit)
            .or_else(|| char::from_u32(0x10_0000 + unit - 0xd800))
            .unwrap_or(char::REPLACEMENT_CHARACTER)
    };
    let text: String = folder.as_slice().iter().map(letter).collect();
    path::resolve_here(&text).unwrap_or(text)
}

fn is_equal_field(key: &Units, left: Option<&Lossless>, right: Option<&Lossless>) -> bool {
    let (Some(Lossless::String(old)), Some(Lossless::String(new))) = (left, right) else {
        return is_same(left, right);
    };
    let is_absolute = |folder: &Units| path::is_absolute(&folder.to_string_lossy());
    match key.to_string_lossy().as_str() {
        "color" => old.to_lower_case() == new.to_lower_case(),
        "label" => old.trim() == new.trim(),
        "dataDir" | "projectsDir" | "launcher" if !old.is_empty() && !new.is_empty() => {
            is_absolute(old) && is_absolute(new) && resolved(old) == resolved(new)
        }
        _ => old == new,
    }
}

/// The source already has each field of the input. An input for the same store can name its folder in another way.
fn has_fields(source: &Lossless, input: &Lossless, is_same_store: bool) -> bool {
    let Lossless::Object(fields) = input else { return false };
    let source_field = |key: &Units| if let Lossless::Object(fields) = source { fields.get(key) } else { None };
    fields.iter().all(|(key, value)| {
        is_same_store && *key == Units::from("dataDir") || is_equal_field(key, source_field(key), Some(value))
    })
}

fn identity_of(source: &Lossless) -> io::Result<Option<Units>> {
    let (Some(provider), Some(folder)) = (text_in(source, "provider"), text_in(source, "dataDir")) else {
        return Ok(None);
    };
    store_identity(&provider.to_string_lossy(), folder).map(Some)
}

/// The registered source of the store that the input names.
fn source_of_store<'a>(sources: &'a [Lossless], input: &Lossless) -> Result<Option<&'a Lossless>, Failure> {
    let is_absolute = |folder: &Units| path::is_absolute(&folder.to_string_lossy());
    if text_in(input, "provider").is_none() || !text_in(input, "dataDir").is_some_and(is_absolute) {
        return Err(Failure::new("invalid_input", "A new source needs a provider and an absolute dataDir."));
    }
    let identity = identity_of(input)?;
    for source in sources {
        if identity_of(source)? == identity {
            return Ok(Some(source));
        }
    }
    Ok(None)
}

/// `{ ...left, ...right }`
fn merged(mut left: Lossless, right: &Lossless) -> Lossless {
    if let (Lossless::Object(fields), Lossless::Object(more)) = (&mut left, right) {
        fields.extend(more.iter().map(|(key, value)| (key.clone(), value.clone())));
    }
    left
}

/// The editable fields of a source with the ones of the input.
fn updated(source: &Lossless, input: &Lossless) -> Lossless {
    let mut next = merged(copy(source, FIELDS), input);
    if !is_text(next.get("provider"), CLAUDE)
        && let Lossless::Object(fields) = &mut next
    {
        for key in ["projectsDir", "remoteClaude"] {
            if input.get(key).is_none() {
                fields.shift_remove(&Units::from(key));
            }
        }
    }
    next
}

pub(super) async fn run(
    engine: &Engine<'_>,
    command: SourceCommand<'_>,
    input: Option<Lossless>,
) -> Result<Lossless, Failure> {
    let (report, sources) = engine.sources().await?;
    let input = input.unwrap_or(Lossless::Null);
    let not_found = || Failure::new("source_not_found", "This app source is not registered.");
    let (current, change) = match command {
        SourceCommand::List => return Ok(merged(success(command.name(), []), &report)),
        SourceCommand::Get(selector) => {
            let source = find_source(&sources, selector)?.ok_or_else(not_found)?;
            let revision = report.get("revision").cloned().unwrap_or(Lossless::Null);
            return Ok(success(command.name(), [("revision", revision), ("source", source.clone())]));
        }
        SourceCommand::Remove(selector) => {
            let current = find_source(&sources, selector)?;
            (current, current.map(|_| None))
        }
        SourceCommand::Add { .. } => match source_of_store(&sources, &input)? {
            Some(source) if has_fields(source, &input, true) => (Some(source), None),
            Some(source) => {
                let id = text_in(source, "id").cloned().unwrap_or_else(|| "".into());
                let message = id.between("This session store is registered as ", ". Use sources update ");
                let message = [message.as_slice(), id.between("", " --file <json-file>.").as_slice()].concat();
                return Err(Failure { code: "source_exists".into(), message: message.into() });
            }
            None => (None, Some(Some(merged(object([("enabled", Lossless::Bool(true))]), &input)))),
        },
        SourceCommand::Update { id, .. } => {
            let current = find_source(&sources, id)?.ok_or_else(not_found)?;
            (Some(current), (!has_fields(current, &input, false)).then(|| Some(updated(current, &input))))
        }
    };
    save(engine, command.name(), &report, &sources, current.cloned(), change).await
}

/// Writes a change, and checks the result. `change` is `None` for no change, `Some(None)` for a removal of `source`, and else the new settings.
async fn save(
    engine: &Engine<'_>,
    command: &str,
    report: &Lossless,
    sources: &[Lossless],
    mut source: Option<Lossless>,
    change: Option<Option<Lossless>>,
) -> Result<Lossless, Failure> {
    let is_changed = change.is_some();
    let acknowledged_after_ms = if is_changed { js::now_ms() as f64 } else { 0.0 };
    let mut target = report.get("revision").cloned();
    if let Some(next) = change {
        let revision = text_in(report, "revision").map(Units::to_string_lossy).unwrap_or_default();
        let (route, body) = match &next {
            Some(next) => ("/api/sources".to_owned(), object([("source", next.clone())])),
            None => {
                let id = source.as_ref().and_then(|source| text_in(source, "id")).map(Units::to_string_lossy);
                (format!("/api/sources/{}/remove", id.unwrap_or_default()), object([]))
            }
        };
        let options = RequestOptions {
            method: "POST",
            body: Some(body),
            headers: vec![("If-Match", format!("\"{revision}\""))],
            timeout: Duration::from_secs(15),
            ..RequestOptions::default()
        };
        let saved = engine.api(&route, options).await?;
        let invalid = |message: &str| Err(Failure::new("invalid_response", message));
        if !is_revision(saved.get("revision")) {
            return invalid("ASB saved the request but did not return a source revision.");
        }
        if !is_revision(saved.get("savedRevision")) {
            return invalid("ASB saved the request but did not return its write revision.");
        }
        target = saved.get("savedRevision").cloned();
        if let (Some(next), Some(Lossless::Array(items))) = (next, saved.get("sources")) {
            source = saved_source(&next, items, sources)?.cloned();
        }
    }
    let target = target.unwrap_or(Lossless::Null);
    let verification = verify(engine, &target, acknowledged_after_ms).await;
    let is_verified = |part: &str| verification.get(part).is_some_and(|part| is_text(part.get("status"), "verified"));
    let is_ok = is_verified("saved") && is_verified("backend");
    let source = source.filter(is_truthy).map(|source| ("source", source));
    let mut result =
        success(command, [("changed", Lossless::Bool(is_changed)), ("revision", target)].into_iter().chain(source));
    set(&mut result, "ok", Lossless::Bool(is_ok));
    set(&mut result, "verification", verification);
    Ok(result)
}

/// The saved source in the reply: the one with the same ID, or for a new one the first with an ID that was not there before.
fn saved_source<'a>(
    next: &Lossless,
    items: &'a [Lossless],
    old_sources: &[Lossless],
) -> Result<Option<&'a Lossless>, Failure> {
    let id = next.get("id").filter(|id| is_truthy(id));
    for item in items {
        if *item == Lossless::Null {
            return Err(Failure::new("", "Cannot read properties of null (reading 'id')"));
        }
        let is_saved = match id {
            Some(_) => is_same(item.get("id"), id),
            None => !old_sources.iter().any(|old| is_same(old.get("id"), item.get("id"))),
        };
        if is_saved {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

/// `{ saved, backend, ui, error }`: what the engine and its boards have now. An error stays in the result.
async fn verify(engine: &Engine<'_>, target: &Lossless, acknowledged_after_ms: f64) -> Lossless {
    let unverified = || ("status", text_of("unverified"));
    let mut result = object([
        ("saved", object([unverified(), ("revision", target.clone())])),
        ("backend", object([unverified()])),
        ("ui", object([unverified(), ("clients", Lossless::Array(Vec::new()))])),
    ]);
    if let Err(failure) = check(engine, target, acknowledged_after_ms, &mut result).await {
        set(&mut result, "error", failure.into_json("verification_failed"));
    }
    result
}

async fn check(
    engine: &Engine<'_>,
    target: &Lossless,
    acknowledged_after_ms: f64,
    result: &mut Lossless,
) -> Result<(), Failure> {
    let (report, _) = engine.sources().await?;
    let revision = report.get("revision").cloned().unwrap_or(Lossless::Null);
    let status = if revision == *target { "verified" } else { "changed-after-write" };
    set(result, "saved", object([("status", text_of(status)), ("revision", revision)]));
    let end_ms = js::now_ms() + VERIFY_MS;
    let wait = |most_ms: i64| Duration::from_millis((end_ms - js::now_ms()).clamp(1, most_ms).unsigned_abs());
    loop {
        let instance = engine.status(wait(2_000)).await?;
        let revision = instance.get("backendRevision").cloned().unwrap_or(Lossless::Null);
        let status = if revision == *target { "verified" } else { "pending" };
        set(result, "backend", object([("status", text_of(status)), ("sourcesRevision", revision)]));
        let ui = ui_evidence(&instance, Some(target), acknowledged_after_ms);
        let is_pending = is_text(ui.get("status"), "pending");
        set(result, "ui", ui);
        if !is_pending || js::now_ms() >= end_ms {
            return Ok(());
        }
        tokio::time::sleep(wait(100)).await;
        if js::now_ms() >= end_ms {
            return Ok(());
        }
    }
}
