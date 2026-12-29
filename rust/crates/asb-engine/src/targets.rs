//! From a session reference to its session, and to the one live process that can take a message for it (`src/session-targets.mjs`; `SYSTEM_OVERVIEW.md`,
//! "Session references"). The rows, sources, and members come from the engine; `TargetIo` reads the registries. The first check that fails is the
//! reply, and the checks before the first call of `TargetIo` read nothing.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::LazyLock;

use asb_core::activity::messages::Machine;
use asb_core::claude::registry::{LiveRecord, LiveRecords};
use asb_core::js::{self, Lossless, Units};
use asb_core::mcode::live::mcode_bridge_id;
use asb_core::opencode::rows::open_code_bridge_id;
use asb_core::platform::Platform;
use asb_core::references::{
    Reference, ReferenceType, parse_compact_reference, parse_reference, parse_short_reference, valid_machine_id,
};
use asb_core::row::{Row, key};
use asb_core::sources::{AppSource, source_name};
use asb_core::sqlite;
use regex::{Captures, Regex};
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::board::json_number;
use crate::load::join_all;
use crate::status::CLAUDE;

const API_VERSION: u8 = 1;
const BINDING_LIFE_MS: f64 = 10_000.0;
const LIST_MAX: usize = 256;
const MAX_NAME: isize = 128;
pub const NATIVE_UNAVAILABLE: &str = "This session cannot take typing from the phone. Send it on the PC.";
pub const NATIVE_UNAVAILABLE_LINUX: &str = "This session cannot take typing from the phone. Send it on the PC. Run the session in kitty or tmux to send from the phone.";

/// The text of a code of the resolver.
fn resolver_message(code: &str) -> Option<&'static str> {
    Some(match code {
        "invalid-reference" => "This is not a valid session reference.",
        "unsupported-reference-version" => "This session reference has an unsupported version.",
        "scope-mismatch" => "The --source value is not the source in this full reference.",
        "scope-required" => {
            "More than one source has this short reference. Give the source with --source, or use the full reference."
        }
        "no-machine-identity" => "This ASB has no machine identity, so it cannot resolve a full reference.",
        "unknown-machine" => "The machine in this reference is not this machine or a member of its machine group.",
        "stale-source" => "The source in this reference is not registered now.",
        "stale-source-scope" => "The folders of this source changed after ASB made this reference.",
        "ambiguous-identity" => "More than one session has this reference. ASB does not select one.",
        "ambiguous-compact-reference" => "More than one session has this short reference. Use the full reference.",
        "evidence-incomplete" => "The member machine has an older ASB that does not send full references.",
        _ => return None,
    })
}

/// The text of a code of a send.
fn bound_message(code: &str) -> Option<&'static str> {
    Some(match code {
        "member-target" => {
            "This reference is for a session on another machine. This version of ASB Bridge cannot send to it."
        }
        "peer-upgrade-required" => {
            "The member machine has an older ASB that cannot take a message for one exact session. Update ASB on that machine."
        }
        "local-target" => "This reference is for a session on this machine, not on another machine.",
        "unsupported-platform" => "ASB can send by reference only on Linux and Windows.",
        "bridge-upgrade-required" => {
            "This version of ASB Bridge cannot send by reference on Windows. Update ASB Bridge."
        }
        "unsupported-type" => {
            "ASB can send by reference only to Codex, Claude Code CLI, Claude Desktop Code, OpenCode, and Antigravity CLI sessions."
        }
        "host-check-required" => {
            "This version of ASB Bridge cannot send by reference to a Claude Desktop Code session. Update ASB Bridge."
        }
        "source-disabled" => "The source of this session is disabled.",
        "not-found" => "ASB has no session with this reference.",
        "caller-unregistered" => "The sending task has no single live registration in its session registry.",
        "native-scope-unavailable" => "The target session is not in the session registry of the sending task.",
        "ambiguous-source" => "More than one source can have this session. ASB does not select one.",
        "not-live" => "The target session has no live receiver now.",
        "not-mapped" => "The live receiver of this session does not belong to the source in this reference.",
        "machine-offline" => "The member machine is not reachable now.",
        "capability-unknown" => "ASB cannot tell if the member machine can send to one exact session.",
        "refused" => "The member machine refused the request.",
        "too-large" => "The message is too large for the member machine.",
        "rate-limited" => "Too many messages to this session just now. Wait, or send the text in one message.",
        "target-unavailable" => "The target session on the member machine is not available now.",
        "relay-unavailable" => "The message relay on the member machine is not available now.",
        "binding-expired" => "The time for this send ended before the write.",
        "native-unavailable" => NATIVE_UNAVAILABLE,
        "target-changed" => "The target session changed after ASB found it.",
        "invalid-request" => "ASB cannot make a valid request for this message.",
        _ => return None,
    })
}

/// The message for a send that did not go out: the codes of a send first, then the ones of the resolver.
pub fn not_sent_message(code: &str) -> Option<&'static str> {
    bound_message(code).or_else(|| resolver_message(code))
}

/// The reply of a check that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    api_version: u8,
    ok: bool,
    pub code: &'static str,
    pub message: &'static str,
}

impl Refusal {
    fn new(code: &'static str, message: Option<&'static str>) -> Self {
        Self { api_version: API_VERSION, ok: false, code, message: message.unwrap_or_default() }
    }
}

/// A code of the resolver.
fn fail<T>(code: &'static str) -> Result<T, Refusal> {
    Err(Refusal::new(code, resolver_message(code)))
}

/// A code of a send.
fn refuse<T>(code: &'static str) -> Result<T, Refusal> {
    Err(Refusal::new(code, bound_message(code)))
}

fn kind_name<S: Serializer>(kind: &ReferenceType, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(kind.name())
}

/// The parts of a full reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub reference: String,
    pub machine_id: String,
    pub source_id: String,
    pub scope_tag: String,
    #[serde(rename = "type", serialize_with = "kind_name")]
    pub kind: ReferenceType,
    pub app_id: String,
}

impl Identity {
    fn new(parsed: &Reference, reference: &str) -> Self {
        Self {
            reference: reference.to_owned(),
            machine_id: parsed.machine_id().to_owned(),
            source_id: parsed.source_id().to_owned(),
            scope_tag: parsed.scope_tag().to_owned(),
            kind: parsed.kind(),
            app_id: parsed.app_id().to_owned(),
        }
    }
}

/// The names that a person reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Display {
    pub machine_name: Option<String>,
    pub source_name: Option<String>,
    pub provider_label: Option<String>,
}

/// The reply of the resolver.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Resolved {
    api_version: u8,
    ok: bool,
    /// `full`, `short`, or `compact`.
    pub form: &'static str,
    pub identity: Option<Identity>,
    pub display: Option<Display>,
    /// `local`, `member`, or `native-remote-observation`.
    pub location: Option<&'static str>,
    /// `found`, `not-found`, `source-disabled`, or `machine-offline`.
    pub availability: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_unavailable: Option<String>,
}

impl Resolved {
    fn new(
        form: &'static str,
        identity: Option<Identity>,
        display: Option<Display>,
        location: Option<&'static str>,
        availability: &'static str,
    ) -> Self {
        Self {
            api_version: API_VERSION,
            ok: true,
            form,
            identity,
            display,
            location,
            availability,
            reference_unavailable: None,
        }
    }
}

/// Another machine of the group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupMember {
    pub machine_id: String,
    pub name: String,
    pub is_online: bool,
    pub is_self: bool,
}

/// What the engine knows at a request.
#[derive(Clone, Copy)]
pub struct ReferenceContext<'a> {
    pub threads: &'a [Row],
    pub sources: &'a [AppSource],
    /// The scope tag of each source, by its ID.
    pub tags: &'a HashMap<String, String>,
    /// The ID is empty while this machine makes no full reference.
    pub machine: &'a Machine,
    pub members: &'a [GroupMember],
}

/// The text of a field, or `None` when it is absent or no text.
fn text<'a>(row: &'a Row, key: &str) -> Option<&'a str> {
    row.fields.get(key).and_then(Value::as_str)
}

fn is_local(row: &&Row) -> bool {
    !row.flag(key::REMOTE)
}

fn location_of(row: &Row) -> &'static str {
    if row.flag(key::REMOTE) {
        "member"
    } else if row.flag(key::REMOTE_CACHE) {
        "native-remote-observation"
    } else {
        "local"
    }
}

/// A member row has only the source label; this gives the same name text as a local source.
fn row_source_name(row: &Row) -> Option<String> {
    let of_label = || Some(source_name(text(row, key::SOURCE_LABEL)?, text(row, key::SOURCE_ID)?));
    text(row, key::SOURCE_NAME).map(str::to_owned).or_else(of_label)
}

fn provider_label(row: &Row) -> Option<String> {
    text(row, key::PROVIDER_LABEL).map(str::to_owned)
}

/// Why a row has no reference.
fn unavailable_reason(row: &Row) -> String {
    text(row, key::REFERENCE_UNAVAILABLE).unwrap_or("unknown-source").to_owned()
}

/// Finds the session of a reference in the rows that the engine has. `source_id` is the value of `--source`.
pub fn resolve_session_reference(
    reference: &str,
    source_id: Option<&str>,
    context: &ReferenceContext,
) -> Result<Resolved, Refusal> {
    if reference.starts_with("asb:") {
        if parse_compact_reference(reference).is_err() {
            return resolve_full(reference, source_id, context);
        }
        let mut matches = context.threads.iter().filter(|row| text(row, key::COMPACT_REFERENCE) == Some(reference));
        let Some(row) = matches.next() else {
            return Ok(Resolved::new("compact", None, None, None, "not-found"));
        };
        if matches.next().is_some() {
            return fail("ambiguous-compact-reference");
        }
        return match text(row, key::REFERENCE) {
            Some(reference) => resolve_full(reference, source_id, context),
            None => fail("invalid-reference"),
        };
    }
    if parse_short_reference(reference).is_err() {
        return fail("invalid-reference");
    }
    let is_match = |row: &&Row| {
        text(row, key::SESSION_REFERENCE) == Some(reference)
            && source_id.is_none_or(|id| text(row, key::SOURCE_ID) == Some(id))
    };
    let rows: Vec<&Row> = context.threads.iter().filter(is_local).filter(is_match).collect();
    let Some(row) = rows.first() else { return Ok(Resolved::new("short", None, None, None, "not-found")) };
    if rows.iter().any(|other| text(other, key::SOURCE_ID) != text(row, key::SOURCE_ID)) {
        return fail("scope-required");
    }
    if rows.len() > 1 {
        return fail("ambiguous-identity");
    }
    let display = Display {
        machine_name: Some(context.machine.name.clone()),
        source_name: row_source_name(row),
        provider_label: provider_label(row),
    };
    let found = |identity| Resolved::new("short", identity, Some(display), Some(location_of(row)), "found");
    match text(row, key::REFERENCE) {
        Some(reference) => match parse_reference(reference) {
            Ok(parsed) => Ok(found(Some(Identity::new(&parsed, reference)))),
            Err(error) => fail(error.code()),
        },
        None => Ok(Resolved { reference_unavailable: Some(unavailable_reason(row)), ..found(None) }),
    }
}

fn resolve_full(reference: &str, source_id: Option<&str>, context: &ReferenceContext) -> Result<Resolved, Refusal> {
    let parsed = match parse_reference(reference) {
        Ok(parsed) => parsed,
        Err(error) => return fail(error.code()),
    };
    // A full reference names its own source; --source cannot change it.
    if source_id.is_some_and(|id| id != parsed.source_id()) {
        return fail("scope-mismatch");
    }
    let machine = context.machine;
    if !valid_machine_id(&machine.machine_id) {
        return fail("no-machine-identity");
    }
    let identity = Some(Identity::new(&parsed, reference));
    let found = |rows: &mut dyn Iterator<Item = &Row>, display: Display, availability| {
        let mut matches = rows.filter(|row| text(row, key::REFERENCE) == Some(reference));
        let Some(row) = matches.next() else {
            return Ok(Resolved::new("full", identity.clone(), Some(display), None, "not-found"));
        };
        if matches.next().is_some() {
            return fail("ambiguous-identity");
        }
        let source_name = display.source_name.or_else(|| row_source_name(row));
        let display = Display { source_name, provider_label: provider_label(row), ..display };
        Ok(Resolved::new("full", identity.clone(), Some(display), Some(location_of(row)), availability))
    };
    if parsed.machine_id() == machine.machine_id {
        let Some(source) = context.sources.iter().find(|source| source.id() == parsed.source_id()) else {
            return fail("stale-source");
        };
        if context.tags.get(parsed.source_id()).map(String::as_str) != Some(parsed.scope_tag()) {
            return fail("stale-source-scope");
        }
        let display = Display {
            machine_name: Some(machine.name.clone()),
            source_name: Some(source_name(&source.label(), &source.id())),
            provider_label: None,
        };
        if !source.is_enabled() {
            return Ok(Resolved::new("full", identity, Some(display), None, "source-disabled"));
        }
        return found(&mut context.threads.iter().filter(is_local), display, "found");
    }
    let is_member = |member: &&GroupMember| member.machine_id == parsed.machine_id() && !member.is_self;
    let Some(member) = context.members.iter().find(is_member) else { return fail("unknown-machine") };
    let is_of_member = |row: &&Row| row.flag(key::REMOTE) && text(row, key::MACHINE_ID) == Some(&*member.machine_id);
    let rows = || context.threads.iter().filter(is_of_member);
    if rows().any(|row| text(row, key::REFERENCE_UNAVAILABLE) == Some("old-peer")) {
        return fail("evidence-incomplete");
    }
    let display = Display { machine_name: Some(member.name.clone()), source_name: None, provider_label: None };
    found(&mut rows(), display, if member.is_online { "found" } else { "machine-offline" })
}

/// The private registry folder of a Claude home with its live records.
#[derive(Clone, Debug)]
pub struct Registry {
    pub root: String,
    pub records: LiveRecords,
}

/// What the checks read. Tests give their own.
pub trait TargetIo {
    fn platform(&self) -> Platform;
    fn now_ms(&self) -> f64;
    /// The process of this engine.
    fn pid(&self) -> u32;
    /// The registry of a Claude home, only when it is private to this user.
    fn registry(&self, config_dir: &str) -> impl Future<Output = Option<Registry>>;
    /// The registry folder of a Claude source.
    fn claude_root(&self, source: &AppSource) -> impl Future<Output = Option<String>>;
    /// The row `receiver` (`pid` and `proc_start`) of the ASB Bridge database of a Codex session.
    fn receiver_claim(&self, source: &AppSource, app_id: &str) -> impl Future<Output = Option<sqlite::Row>>;
    /// The Claude homes where the receivers of a source register.
    fn target_homes(&self, kind: ReferenceType, source: &AppSource) -> impl Future<Output = Vec<String>>;
    /// The hidden process that ASB started for this CLI session (`src/desktop-wake.mjs`).
    fn owned_wake(&self, cli_session_id: &str) -> Option<u32>;
    /// Keeps that process until the delivery.
    fn hold_wake(&self, cli_session_id: &str);
}

/// The task that sends.
#[derive(Clone, Copy, Debug)]
pub struct Caller<'a> {
    pub config_dir: &'a str,
    pub runtime_session_id: &'a str,
}

/// What the ASB Bridge of the caller can check.
#[derive(Clone, Copy, Debug, Default)]
pub struct CallerSkills {
    /// It proves the server of a Windows pipe.
    pub pipe_proof: bool,
    /// It takes a binding with `hostSessionId`.
    pub host_check: bool,
}

/// One send.
#[derive(Clone, Copy, Debug)]
pub struct Send<'a> {
    /// `None` is `null`: a check with no message.
    pub message_id: Option<&'a str>,
    /// A check has 0.
    pub remaining_ms: f64,
}

const CHECK: Send = Send { message_id: None, remaining_ms: 0.0 };

/// The one live process that can take the message.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    pub registry_home: String,
    pub runtime_session_id: String,
    pub pid: u32,
    pub proc_start: String,
    pub messaging_socket_path: String,
    pub msg_id: Option<String>,
    /// The relay checks it against the record, and a hidden process record has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_session_id: Option<String>,
    #[serde(serialize_with = "json_number")]
    pub expires_at_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bound {
    api_version: u8,
    ok: bool,
    pub pid: u32,
    pub binding: Binding,
}

/// A writer must prove its target before the first byte: Linux checks the socket owner, and on Windows ASB Bridge proves the pipe server.
fn is_exact_platform(io: &impl TargetIo) -> bool {
    matches!(io.platform(), Platform::Linux | Platform::Windows)
}

/// The one live registration of the sending task, with its registry.
struct Own {
    registry: Registry,
    record: LiveRecord,
}

fn entrypoint(record: &LiveRecord) -> &str {
    record.entrypoint.as_deref().unwrap_or_default()
}

async fn caller_record(caller: Caller<'_>, io: &impl TargetIo) -> Result<Own, Refusal> {
    let Some(registry) = io.registry(caller.config_dir).await else { return refuse("caller-unregistered") };
    let mut own = registry.records.iter().filter(|record| record.session_id == caller.runtime_session_id);
    let is_receiver = |record: &LiveRecord| {
        matches!(
            entrypoint(record),
            "codex-asb-bridge" | "opencode-asb-bridge" | "agy-asb-bridge" | "pi-asb-bridge" | "mcode-asb-bridge"
        )
    };
    match (own.next().cloned(), own.next()) {
        (Some(record), None) if is_receiver(&record) => Ok(Own { registry, record }),
        _ => refuse("caller-unregistered"),
    }
}

/// Another local row of this provider has the same session ID. Two rows with no full reference (`None`) are not different.
fn has_other_row(threads: &[Row], provider: &str, session_id: &str, reference: Option<&str>) -> bool {
    threads.iter().filter(is_local).any(|row| {
        row.text(key::PROVIDER) == provider
            && text(row, key::EXTERNAL_ID) == Some(session_id)
            && text(row, key::REFERENCE) != reference
    })
}

pub fn ambiguous_claude_source(threads: &[Row], session_id: &str, reference: Option<&str>) -> bool {
    has_other_row(threads, CLAUDE, session_id, reference)
}

/// The records that can take a message for a session. `is_desktop`: the ID is the one of the Claude app.
pub fn session_candidates<'a>(
    records: &'a [LiveRecord],
    session_id: &str,
    is_desktop: bool,
) -> impl Iterator<Item = &'a LiveRecord> {
    records.iter().filter(move |record| {
        let id = if is_desktop { record.host_session_id.as_deref() } else { Some(&*record.session_id) };
        entrypoint(record) != "asb-relay" && id == Some(session_id) && record.messaging_socket_path.is_some()
    })
}

/// The live receiver of the identity in the given registries. It never selects one of more candidates.
async fn bind_in(
    identity: &Identity,
    context: &ReferenceContext<'_>,
    io: &impl TargetIo,
    registries: &[Registry],
    send: Send<'_>,
) -> Result<Bound, Refusal> {
    let Identity { reference, app_id, kind, .. } = identity;
    let Some(source) = context.sources.iter().find(|source| source.id() == identity.source_id) else {
        return fail("stale-source");
    };
    let provider = match kind {
        ReferenceType::Codex => "codex",
        ReferenceType::Agy => "antigravity",
        ReferenceType::Pi => "pi",
        ReferenceType::Mcode => "mcode",
        ReferenceType::OpenCode => "opencode",
        ReferenceType::ClaudeCli | ReferenceType::ClaudeLocal | ReferenceType::ClaudeRemote => CLAUDE,
    };
    if has_other_row(context.threads, provider, app_id, Some(reference)) {
        return refuse("ambiguous-source");
    }
    let mut registries: Vec<&Registry> = registries.iter().collect();
    if provider == CLAUDE {
        let root = io.claude_root(source).await;
        if !registries.iter().any(|registry| Some(&registry.root) == root.as_ref()) {
            return refuse("native-scope-unavailable");
        }
        if *kind == ReferenceType::ClaudeCli {
            // Linked Claude homes can return the same registry more than once: the last one counts.
            let mut roots = HashSet::new();
            registries.reverse();
            registries.retain(|registry| roots.insert(&registry.root));
        }
    }
    // An OpenCode or mcode receiver registers under the bridge ID of its session.
    let receiver_id = match kind {
        ReferenceType::OpenCode => open_code_bridge_id(app_id),
        ReferenceType::Mcode => mcode_bridge_id(app_id),
        _ => app_id.clone(),
    };
    let is_desktop = *kind == ReferenceType::ClaudeLocal;
    let in_registry = |registry: &&'_ Registry| {
        let records = session_candidates(&registry.records, &receiver_id, is_desktop);
        records.map(|record| (registry.root.clone(), record.clone())).collect::<Vec<_>>()
    };
    let mut candidates: Vec<(String, LiveRecord)> = registries.iter().flat_map(in_registry).collect();
    let row = || context.threads.iter().filter(is_local).find(|row| text(row, key::REFERENCE) == Some(reference));
    let session_ids = if is_desktop { row().and_then(|row| row.hidden.cli_session_ids.as_ref()) } else { None };
    let is_of_row = |record: &LiveRecord| session_ids.is_some_and(|ids| ids.contains(&record.session_id));
    if candidates.is_empty() && is_desktop {
        // With no app record: the hidden process that ASB started for this row. It has no `hostSessionId`, so only its PID proves it; an
        // `sdk-cli` record of another process is never a candidate.
        let is_hidden = |record: &&LiveRecord| {
            entrypoint(record) == "sdk-cli"
                && is_of_row(record)
                && record.messaging_socket_path.is_some()
                && io.owned_wake(&record.session_id) == Some(record.pid)
        };
        for registry in &registries {
            let hidden = registry.records.iter().filter(is_hidden);
            candidates.extend(hidden.map(|record| (registry.root.clone(), record.clone())));
        }
    }
    if candidates.len() > 1 {
        return fail("ambiguous-identity");
    }
    let Some((registry_home, target)) = candidates.pop() else { return refuse("not-live") };
    let entrypoint = entrypoint(&target);
    let is_mapped = match kind {
        ReferenceType::Codex => {
            entrypoint == "codex-asb-bridge"
                && io.receiver_claim(source, app_id).await.is_some_and(|claim| {
                    claim.get("pid").and_then(Value::as_f64) == Some(f64::from(target.pid))
                        && claim.get("proc_start").is_some_and(|start| js::string_of(start) == target.proc_start)
                })
        }
        ReferenceType::ClaudeLocal => {
            matches!(entrypoint, "claude-desktop" | "claude-desktop-3p" | "sdk-cli") && is_of_row(&target)
        }
        ReferenceType::Mcode => entrypoint == "mcode-asb-bridge",
        ReferenceType::Agy => entrypoint == "agy-asb-bridge",
        ReferenceType::Pi => entrypoint == "pi-asb-bridge",
        ReferenceType::OpenCode => entrypoint == "opencode-asb-bridge",
        ReferenceType::ClaudeCli | ReferenceType::ClaudeRemote => entrypoint == "cli",
    };
    if !is_mapped {
        return refuse("not-mapped");
    }
    let is_hidden = entrypoint == "sdk-cli";
    // A bind with time to send holds the hidden process until the delivery; a check does not.
    if is_hidden && send.remaining_ms > 0.0 {
        io.hold_wake(&target.session_id);
    }
    let binding = Binding {
        registry_home,
        pid: target.pid,
        msg_id: send.message_id.map(str::to_owned),
        host_session_id: (is_desktop && !is_hidden).then(|| app_id.clone()),
        expires_at_ms: io.now_ms() + send.remaining_ms.min(BINDING_LIFE_MS),
        runtime_session_id: target.session_id,
        proc_start: target.proc_start,
        messaging_socket_path: target.messaging_socket_path.unwrap_or_default(),
    };
    Ok(Bound { api_version: API_VERSION, ok: true, pid: io.pid(), binding })
}

/// The identity of a full or compact reference for a send of this machine, and its availability.
fn resolve_for_send(reference: &str, context: &ReferenceContext) -> Result<(Identity, &'static str), Refusal> {
    if !reference.starts_with("asb:") {
        return fail("invalid-reference");
    }
    match resolve_session_reference(reference, None, context) {
        Ok(Resolved { identity: Some(identity), availability, .. }) => Ok((identity, availability)),
        Ok(_) => refuse("not-found"),
        Err(refusal) if refusal.code == "evidence-incomplete" => refuse("peer-upgrade-required"),
        Err(refusal) => Err(refusal),
    }
}

/// The checks of `bind_local_target` that read nothing.
fn local_identity(
    reference: &str,
    skills: CallerSkills,
    context: &ReferenceContext,
    io: &impl TargetIo,
) -> Result<Identity, Refusal> {
    let (identity, availability) = resolve_for_send(reference, context)?;
    if identity.machine_id != context.machine.machine_id {
        return refuse("member-target");
    }
    if !is_exact_platform(io) {
        return refuse("unsupported-platform");
    }
    if io.platform().is_windows() && !skills.pipe_proof {
        return refuse("bridge-upgrade-required");
    }
    if identity.kind == ReferenceType::ClaudeRemote {
        return refuse("unsupported-type");
    }
    // An older bridge gets no binding with an extra key that its strict schema would refuse.
    if identity.kind == ReferenceType::ClaudeLocal && !skills.host_check {
        return refuse("host-check-required");
    }
    check_availability(availability)?;
    Ok(identity)
}

fn check_availability(availability: &'static str) -> Result<(), Refusal> {
    if matches!(availability, "source-disabled" | "not-found") { refuse(availability) } else { Ok(()) }
}

/// The live local process of one full reference, for one send by the ASB Bridge.
pub async fn bind_local_target(
    reference: &str,
    caller: Caller<'_>,
    skills: CallerSkills,
    send: Send<'_>,
    context: &ReferenceContext<'_>,
    io: &impl TargetIo,
) -> Result<Bound, Refusal> {
    let identity = local_identity(reference, skills, context, io)?;
    let own = caller_record(caller, io).await?;
    bind_in(&identity, context, io, &[own.registry], send).await
}

/// The receipts of the member go to the outbox of this receiver process only. No route reply has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReturnTarget {
    pub runtime_session_id: String,
    pub pid: u32,
    pub proc_start: String,
    pub messaging_socket_path: Option<String>,
    pub config_dir: String,
}

/// A session on another machine, for one send of the relay.
#[derive(Clone, Debug, PartialEq)]
pub struct MemberTarget {
    pub identity: Identity,
    /// The name of the sending task. The cut can split an emoji.
    pub name: Units,
    pub return_to: ReturnTarget,
}

/// The checks of `member_target` that read nothing.
fn member_identity(reference: &str, context: &ReferenceContext, io: &impl TargetIo) -> Result<Identity, Refusal> {
    let (identity, _) = resolve_for_send(reference, context)?;
    if identity.machine_id == context.machine.machine_id {
        return refuse("local-target");
    }
    // No pipe proof here: the bridge writes no pipe in this path, and on Windows the relay proves the pipe of each receipt.
    if !is_exact_platform(io) {
        return refuse("unsupported-platform");
    }
    if identity.kind == ReferenceType::ClaudeRemote {
        return refuse("unsupported-type");
    }
    Ok(identity)
}

/// The name of a record, with a space for each control character, and at most 128 UTF-16 units.
fn caller_name(name: &Units) -> Units {
    // The control characters of a JSON text, and in the group every other escape, which stays. The JSON text keeps half an emoji.
    static CONTROLS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\\(?:[bfnrt]|u00[01][0-9a-f])|[\x7f-\u{9f}]|(\\.)").expect("a constant pattern"));
    let json = js::stringify_lossless(&Lossless::String(name.clone()));
    let keep = |found: &Captures| found.get(1).map_or(" ", |escape| escape.as_str()).to_owned();
    match js::read_lossless(&CONTROLS.replace_all(&json, keep)) {
        Ok(Lossless::String(name)) => name.slice(0, Some(MAX_NAME)),
        _ => Units::from(""),
    }
}

/// The checks of the sending engine for an exact send to a member (`SYSTEM_OVERVIEW.md`, "Exact member sends"). The member decides if the session
/// exists, so the cached member rows are not used here.
pub async fn member_target(
    reference: &str,
    caller: Caller<'_>,
    context: &ReferenceContext<'_>,
    io: &impl TargetIo,
) -> Result<MemberTarget, Refusal> {
    let identity = member_identity(reference, context, io)?;
    let record = caller_record(caller, io).await?.record;
    let name = caller_name(&record.name);
    let app_name = match entrypoint(&record) {
        "opencode-asb-bridge" => "OpenCode",
        "agy-asb-bridge" => "Antigravity CLI",
        "pi-asb-bridge" => "Pi",
        "mcode-asb-bridge" => "MiniMax Code",
        _ => "Codex",
    };
    Ok(MemberTarget {
        identity,
        name: if name.is_empty() { Units::from(app_name) } else { name },
        return_to: ReturnTarget {
            runtime_session_id: record.session_id,
            pid: record.pid,
            proc_start: record.proc_start,
            messaging_socket_path: record.messaging_socket_path,
            config_dir: caller.config_dir.to_owned(),
        },
    })
}

/// A session of the list: its reference, or why a send to it is not possible.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedReference {
    /// Only for a session on another machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_unavailable: Option<String>,
}

impl ListedReference {
    fn unavailable(reason: impl Into<String>) -> Self {
        Self { reference_unavailable: Some(reason.into()), ..Self::default() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceList {
    api_version: u8,
    ok: bool,
    pub pid: u32,
    pub local: Vec<ListedReference>,
    pub remote: Vec<ListedReference>,
}

/// A session on another machine that the relay lists.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListedPeer {
    pub machine_id: String,
    pub session_id: String,
}

/// The reference of the one row that matches, checked with `target`, else the reason that it has none.
async fn check_row(
    context: &ReferenceContext<'_>,
    is_match: impl Fn(&Row) -> bool,
    is_compact: bool,
    target: impl AsyncFnOnce(&str) -> Result<(), Refusal>,
) -> ListedReference {
    let mut rows = context.threads.iter().filter(|row| is_match(row));
    let Some(row) = rows.next() else { return ListedReference::unavailable("not-found") };
    if rows.next().is_some() {
        return ListedReference::unavailable("ambiguous-source");
    }
    let Some(reference) = text(row, key::REFERENCE) else {
        return ListedReference::unavailable(unavailable_reason(row));
    };
    if let Err(refusal) = target(reference).await {
        return ListedReference::unavailable(refusal.code);
    }
    let compact = text(row, key::COMPACT_REFERENCE).filter(|_| is_compact);
    ListedReference {
        reference: Some(reference.to_owned()),
        compact_reference: compact.map(str::to_owned),
        ..ListedReference::default()
    }
}

/// The records of each other session of the registry of the caller, in the order of the registry.
fn other_sessions<'a>(records: &'a [LiveRecord], caller: Caller) -> Vec<(&'a str, Vec<&'a LiveRecord>)> {
    let mut sessions: Vec<(&str, Vec<&LiveRecord>)> = Vec::new();
    let mut places = HashMap::new();
    for record in records {
        if entrypoint(record) == "asb-relay"
            || record.messaging_socket_path.is_none()
            || record.session_id == caller.runtime_session_id
        {
            continue;
        }
        let place = *places.entry(&*record.session_id).or_insert_with(|| {
            sessions.push((&record.session_id, Vec::new()));
            sessions.len() - 1
        });
        sessions[place].1.push(record);
    }
    sessions
}

/// The references that a send of this caller accepts now, for `list_sessions`. The registry of the caller is read one time; each item is checked like a
/// send, and only the reference or the reason code goes out.
pub async fn references_for_list(
    caller: Caller<'_>,
    skills: CallerSkills,
    is_compact: bool,
    context: &ReferenceContext<'_>,
    io: &impl TargetIo,
    listed: &[ListedPeer],
) -> Result<ReferenceList, Refusal> {
    if !is_exact_platform(io) {
        return refuse("unsupported-platform");
    }
    let Own { registry, .. } = caller_record(caller, io).await?;
    let registries = [registry.clone()];
    let check_local = async |reference: &str| {
        let identity = local_identity(reference, skills, context, io)?;
        bind_in(&identity, context, io, &registries, CHECK).await.map(|_| ())
    };
    let mut local = Vec::new();
    for (session_id, records) in other_sessions(&registry.records, caller).into_iter().take(LIST_MAX) {
        // The receivers of OpenCode and mcode register under the bridge ID of the ID of the row.
        let has_receiver_id = |row: &Row| match entrypoint(records[0]) {
            "mcode-asb-bridge" => {
                row.text(key::PROVIDER) == "mcode" && mcode_bridge_id(row.text(key::EXTERNAL_ID)) == session_id
            }
            "opencode-asb-bridge" => {
                row.text(key::PROVIDER) == "opencode" && open_code_bridge_id(row.text(key::EXTERNAL_ID)) == session_id
            }
            _ => text(row, key::EXTERNAL_ID) == Some(session_id),
        };
        let item = match (&records[..], entrypoint(records[0])) {
            ([record], "claude-desktop" | "claude-desktop-3p") => match record.host_session_id.as_deref() {
                Some(id) => {
                    let is_match = |row: &Row| is_local(&row) && text(row, key::EXTERNAL_ID) == Some(id);
                    check_row(context, is_match, is_compact, check_local).await
                }
                None => ListedReference::unavailable("unsupported-type"),
            },
            (
                [_],
                "cli"
                | "codex-asb-bridge"
                | "agy-asb-bridge"
                | "pi-asb-bridge"
                | "mcode-asb-bridge"
                | "opencode-asb-bridge",
            ) => {
                let is_match = |row: &Row| is_local(&row) && has_receiver_id(row);
                check_row(context, is_match, is_compact, check_local).await
            }
            ([_], _) => ListedReference::unavailable("unsupported-type"),
            _ => ListedReference::unavailable("ambiguous-identity"),
        };
        local.push(ListedReference { session_id: session_id.to_owned(), ..item });
    }
    let mut remote = Vec::new();
    let mut seen = HashSet::new();
    for peer in listed {
        if remote.len() >= LIST_MAX {
            break;
        }
        if !seen.insert(peer) {
            continue;
        }
        let ListedPeer { machine_id, session_id } = peer;
        let is_match = |row: &Row| {
            row.flag(key::REMOTE)
                && text(row, key::MACHINE_ID) == Some(machine_id)
                && text(row, key::EXTERNAL_ID) == Some(session_id)
        };
        let check_member = async |reference: &str| member_identity(reference, context, io).map(|_| ());
        let item = check_row(context, is_match, is_compact, check_member).await;
        let (machine_id, session_id) = (Some(machine_id.clone()), session_id.clone());
        remote.push(ListedReference { machine_id, session_id, ..item });
    }
    Ok(ReferenceList { api_version: API_VERSION, ok: true, pid: io.pid(), local, remote })
}

/// The binding of the receiving engine for an exact send from a member: no registry of a caller, only the homes of the target source.
pub async fn bind_member_target(
    reference: &str,
    send: Send<'_>,
    context: &ReferenceContext<'_>,
    io: &impl TargetIo,
) -> Result<Bound, Refusal> {
    let Resolved { identity, availability, .. } = resolve_session_reference(reference, None, context)?;
    let Some(identity) = identity else { return refuse("not-found") };
    if identity.machine_id != context.machine.machine_id {
        return fail("unknown-machine");
    }
    // No pipe proof here: the relay of this ASB package makes the write, and it proves the pipe on Windows.
    if !is_exact_platform(io) {
        return refuse("unsupported-platform");
    }
    if identity.kind == ReferenceType::ClaudeRemote {
        return refuse("unsupported-type");
    }
    check_availability(availability)?;
    let Some(source) = context.sources.iter().find(|source| source.id() == identity.source_id) else {
        return fail("stale-source");
    };
    let homes = io.target_homes(identity.kind, source).await;
    let registries = join_all(homes.iter().map(|home| io.registry(home))).await;
    let registries: Vec<Registry> = registries.into_iter().flatten().collect();
    // No private registry to read: no live receiver can be checked.
    if registries.is_empty() {
        return refuse("not-live");
    }
    bind_in(&identity, context, io, &registries, send).await
}
