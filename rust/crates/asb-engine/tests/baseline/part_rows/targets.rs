//! `test/session-targets.test.mjs`. "mcodeBridgeId is a stable UUID v5 ..." is in `asb-core`.

use std::cell::RefCell;
use std::collections::HashMap;

use asb_core::claude::registry::LiveRecord;
use asb_core::js::Units;
use asb_core::mcode::live::mcode_bridge_id;
use asb_core::opencode::rows::open_code_bridge_id;
use asb_core::platform::Platform::{Linux, MacOs, Windows};
use asb_core::references::{Reference, ReferenceType, row_reference, short_reference};
use asb_core::sqlite;
use asb_engine::targets::{
    Bound, Caller, CallerSkills, GroupMember, ListedPeer, MemberTarget, ReferenceContext, ReferenceList, Refusal,
    Registry, Resolved, ReturnTarget, Send, TargetIo, bind_local_target, bind_member_target, member_target,
    not_sent_message, references_for_list, resolve_session_reference,
};
use serde::Serialize;

use super::*;

const SELF: &str = MACHINE;
const MEMBER: &str = "fedcba9876543210";
const OLD: &str = "aaaaaaaaaaaaaaaa";
const OTHER: &str = "1111111111111111";
const SCOPE: &str = "0123456789abcdef0123456789abcdef";
const SCOPE_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SCOPE_M: &str = "cccccccccccccccccccccccccccccccc";
const UUID: [&str; 11] = [
    "11111111-1111-4111-8111-111111111111",
    "22222222-2222-4222-8222-222222222222",
    "33333333-3333-4333-8333-333333333333",
    "44444444-4444-4444-8444-444444444444",
    "77777777-7777-4777-8777-777777777777",
    "88888888-8888-4888-8888-888888888888",
    "99999999-9999-4999-8999-999999999999",
    "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
    "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
    "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
    "019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5d",
];
const CALLER_ID: &str = "55555555-5555-4555-8555-555555555555";
const MESSAGE: &str = "66666666-6666-4666-8666-666666666666";
const MCODE: &str = "mvs_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const CALLER: Caller = Caller { config_dir: "/synthetic/claude", runtime_session_id: CALLER_ID };
const CALLER_HOME: &str = "/synthetic/claude";
const ROOT: &str = "/synthetic/claude/sessions";
const TITLE: &str = "Secret title";

const CLI_NOW: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const CLI_PRIOR: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
const CLI_OTHER: &str = "ffffffff-ffff-4fff-8fff-ffffffffffff";
const DESKTOP_APP: &str = "local_11111111-1111-4111-8111-111111111111";

const SKILLS: CallerSkills = CallerSkills { pipe_proof: false, host_check: true };
const OLD_BRIDGE: CallerSkills = CallerSkills { pipe_proof: false, host_check: false };
const PIPE_PROOF: CallerSkills = CallerSkills { pipe_proof: true, host_check: false };

/// The rows, sources, and members of a request.
#[derive(Clone)]
struct World {
    threads: Vec<Row>,
    sources: Vec<AppSource>,
    tags: HashMap<String, String>,
    machine: Machine,
    members: Vec<GroupMember>,
}

fn full(machine_id: &str, source_id: &str, scope: &str, kind: ReferenceType, app_id: &str) -> String {
    Reference::new(machine_id, source_id, scope, kind, app_id).unwrap().to_string()
}

fn scope_of(source_id: &str) -> String {
    match source_id {
        "claude-desktop-code" => SCOPE_B.to_owned(),
        "claude-2" => SCOPE_M.to_owned(),
        "agy" => "ac".repeat(16),
        "pi" => "ad".repeat(16),
        "mcode" => "ae".repeat(16),
        "opencode" => "de".repeat(16),
        _ => SCOPE.to_owned(),
    }
}

/// A row with the private fields that no reply can have.
fn row_with(fields: Value) -> Row {
    let private =
        json!({ "title": TITLE, "cwd": "/home/someone/private", "path": "/home/someone/private/a.jsonl", "pid": 4242 });
    let Value::Object(fields) = with(&private, fields) else { unreachable!() };
    Row { fields, ..Row::default() }
}

fn set_reference(row: &mut Row, machine_id: &str, scope: &str) {
    let source_id = row.text(key::SOURCE_ID).to_owned();
    match row_reference(row, machine_id, &source_id, scope, "old-peer") {
        Ok(reference) => {
            row.set(key::COMPACT_REFERENCE, reference.compact());
            row.set(key::REFERENCE, reference.to_string());
        }
        Err(reason) => row.set(key::REFERENCE_UNAVAILABLE, reason),
    }
}

/// A local row as the engine makes it.
fn local(provider: &str, source_id: &str, external_id: &str, surface: &str) -> Row {
    let name = match source_id {
        "claude-desktop-code" => "claude",
        "work" => "work-profile",
        other => other,
    };
    let label = match (provider, surface) {
        ("claude-desktop-code", "cli") => "Claude Code CLI",
        ("claude-desktop-code", _) => "Claude Desktop Code",
        ("codex", _) => "Codex",
        (other, _) => other,
    };
    let mut row = row_with(json!({
        "id": external_id, "remote": false, "provider": provider, "sourceId": source_id, "sourceName": name,
        "externalId": external_id, "providerLabel": label, "surface": surface,
    }));
    set_reference(&mut row, SELF, &scope_of(source_id));
    if let Some(reference) = short_reference(&row) {
        row.set(key::SESSION_REFERENCE, reference);
    }
    row
}

fn codex_row() -> Row {
    local("codex", "codex", UUID[0], "app")
}

fn work_row() -> Row {
    local("codex", "work", UUID[0], "app")
}

fn solo_row() -> Row {
    local("codex", "codex", UUID[2], "app")
}

fn cli_row() -> Row {
    local("claude-desktop-code", "claude-desktop-code", UUID[3], "cli")
}

fn cache_row() -> Row {
    let mut row = local("claude-desktop-code", "claude-desktop-code", "cse_abc", "app");
    row.set(key::REMOTE_CACHE, true);
    set_reference(&mut row, SELF, SCOPE_B);
    row.set(key::SESSION_REFERENCE, short_reference(&row).unwrap());
    row
}

fn desktop_row() -> Row {
    let mut row = local("claude-desktop-code", "claude-desktop-code", DESKTOP_APP, "app");
    row.hidden.cli_session_ids = Some(vec![CLI_NOW.to_owned(), CLI_PRIOR.to_owned()]);
    row
}

fn member_row(machine_id: &str) -> Row {
    let mut row = row_with(json!({
        "id": format!("m:{machine_id}:x"), "remote": true, "machineId": machine_id, "provider": "codex",
        "providerLabel": "Codex", "surface": "app", "sourceId": "codex", "sourceLabel": "Home Codex", "externalId": UUID[1],
    }));
    set_reference(&mut row, machine_id, if machine_id == OLD { "" } else { SCOPE_M });
    row
}

fn reference(row: &Row) -> &str {
    let reference = row.text(key::REFERENCE);
    assert!(reference.starts_with("asb:1/"), "{row:?}");
    reference
}

fn compact(row: &Row) -> &str {
    row.text(key::COMPACT_REFERENCE)
}

fn changed(row: &Row, name: &str, value: &str) -> Row {
    let mut row = row.clone();
    row.set(name, value);
    row
}

fn without(row: &Row, name: &str) -> Row {
    let mut row = row.clone();
    row.fields.shift_remove(name);
    row
}

fn member(machine_id: &str, name: &str) -> GroupMember {
    GroupMember {
        machine_id: machine_id.to_owned(),
        name: name.to_owned(),
        is_online: true,
        is_self: machine_id == SELF,
    }
}

impl World {
    fn new(threads: Vec<Row>) -> Self {
        let sources = [
            ("codex", "codex", "Codex"),
            ("claude-desktop-code", "claude-desktop-code", "Claude"),
            ("work", "codex", "Work Profile"),
            ("off", "codex", "Off"),
            ("agy", "antigravity", "Antigravity CLI"),
            ("pi", "pi", "Pi"),
            ("mcode", "mcode", "MiniMax Code"),
            ("opencode", "opencode", "OpenCode"),
            ("claude-2", "claude-desktop-code", "Claude 2"),
        ];
        let tags = sources.iter().map(|(id, _, _)| ((*id).to_owned(), scope_of(id))).collect();
        let sources = sources.iter().map(|(id, provider, label)| {
            let is_on = !matches!(*id, "off" | "claude-2");
            AppSource::from_fields(&json!({ "id": id, "provider": provider, "label": label, "enabled": is_on }))
        });
        Self {
            threads,
            sources: sources.collect(),
            tags,
            machine: Machine { machine_id: SELF.to_owned(), name: "desk".to_owned() },
            members: vec![member(SELF, "desk"), member(MEMBER, "laptop"), member(OLD, "old-box")],
        }
    }

    /// The rows of most tests of the binders.
    fn bound() -> Self {
        Self::new(vec![codex_row(), work_row(), solo_row(), cli_row(), member_row(MEMBER), member_row(OLD)])
    }

    fn and(mut self, rows: impl IntoIterator<Item = Row>) -> Self {
        self.threads.extend(rows);
        self
    }

    fn change(&self, change: impl FnOnce(&mut Self)) -> Self {
        let mut world = self.clone();
        change(&mut world);
        world
    }

    fn context(&self) -> ReferenceContext<'_> {
        let Self { threads, sources, tags, machine, members } = self;
        ReferenceContext { threads, sources, tags, machine, members }
    }

    fn resolve(&self, reference: &str) -> Value {
        self.resolve_in(reference, None)
    }

    fn resolve_in(&self, reference: &str, source_id: Option<&str>) -> Value {
        reply(&resolve_session_reference(reference, source_id, &self.context()))
    }
}

/// The JSON of a reply, which has no private text.
fn reply<T: Serialize>(result: &Result<T, Refusal>) -> Value {
    let value = match result {
        Ok(found) => serde_json::to_value(found).unwrap(),
        Err(refusal) => {
            assert!(refusal.message.ends_with('.') && !refusal.message.contains('—'), "{refusal:?}");
            serde_json::to_value(refusal).unwrap()
        }
    };
    let text = value.to_string();
    for private in [TITLE, "/home/someone", "4242"] {
        assert!(!text.contains(private), "{text}");
    }
    value
}

/// The code of a reply that failed.
fn code(value: &Value) -> &str {
    assert_eq!((&value["apiVersion"], &value["ok"]), (&json!(1), &json!(false)), "{value}");
    value["code"].as_str().unwrap()
}

fn identity(reference: &str, machine_id: &str, source_id: &str, scope: &str, kind: &str, app_id: &str) -> Value {
    json!({
        "reference": reference, "machineId": machine_id, "sourceId": source_id, "scopeTag": scope, "type": kind, "appId": app_id,
    })
}

fn resolved(form: &str, identity: Value, display: Value, location: Value, availability: &str) -> Value {
    json!({
        "apiVersion": 1, "ok": true, "form": form, "identity": identity, "display": display, "location": location,
        "availability": availability,
    })
}

fn display(machine_name: &str, source_name: Value, provider_label: Value) -> Value {
    json!({ "machineName": machine_name, "sourceName": source_name, "providerLabel": provider_label })
}

fn world() -> World {
    World::new(vec![codex_row(), work_row(), cache_row(), member_row(MEMBER), member_row(OLD)])
}

#[test]
fn a_full_local_reference_is_found_with_its_machine_source_and_location() {
    let (world, codex) = (world(), codex_row());
    let codex = reference(&codex);
    let wanted = resolved(
        "full",
        identity(codex, SELF, "codex", SCOPE, "codex", UUID[0]),
        display("desk", json!("codex"), json!("Codex")),
        json!("local"),
        "found",
    );
    assert_eq!(world.resolve(codex), wanted);
    assert_eq!(js::stringify(&world.resolve(codex)), js::stringify(&wanted));
    assert_eq!(world.resolve_in(codex, Some("codex"))["availability"], "found");
    let cache = world.resolve(reference(&cache_row()));
    let parts =
        [&cache["location"], &cache["availability"], &cache["identity"]["type"], &cache["display"]["sourceName"]];
    assert_eq!(parts, ["native-remote-observation", "found", "claude-remote", "claude"]);
}

#[test]
fn full_reference_failures_have_stable_codes_and_never_guess() {
    use ReferenceType::Codex;
    let (world, codex, member) = (world(), codex_row(), member_row(MEMBER));
    let of_codex = reference(&codex);
    let fails = |world: &World, reference: &str, wanted: &str| {
        assert_eq!(code(&world.resolve(reference)), wanted, "{reference}");
    };
    fails(&world, "asb:1/x", "invalid-reference");
    fails(&world, &format!("asb:2/{SELF}/codex/{SCOPE}/codex:{}", UUID[0]), "unsupported-reference-version");
    assert_eq!(code(&world.resolve_in(of_codex, Some("work"))), "scope-mismatch");
    fails(&world.change(|world| world.machine.machine_id.clear()), of_codex, "no-machine-identity");
    fails(&world, &full(SELF, "gone", SCOPE, Codex, UUID[0]), "stale-source");
    let no_source = world.change(|world| world.sources.retain(|source| source.id() != "codex"));
    fails(&no_source, of_codex, "stale-source");
    // A changed folder gives the source a new tag.
    let moved = world.change(|world| _ = world.tags.insert("codex".to_owned(), SCOPE_M.to_owned()));
    fails(&moved, of_codex, "stale-source-scope");
    fails(&world, &full(SELF, "codex", SCOPE_B, Codex, UUID[0]), "stale-source-scope");
    let twice = |row: &Row| World::new(vec![row.clone(), changed(row, "id", "copy")]);
    fails(&twice(&codex), of_codex, "ambiguous-identity");
    fails(&world, &full(OTHER, "codex", SCOPE, Codex, UUID[0]), "unknown-machine");
    fails(&world.change(|world| world.members.clear()), reference(&member), "unknown-machine");
    fails(&world, &full(OLD, "codex", SCOPE_M, Codex, UUID[1]), "evidence-incomplete");
    fails(&twice(&member), reference(&member), "ambiguous-identity");
}

#[test]
fn not_found_and_source_disabled_results_take_the_identity_from_the_text() {
    use ReferenceType::Codex;
    let missing = full(SELF, "codex", SCOPE, Codex, UUID[1]);
    let wanted = resolved(
        "full",
        identity(&missing, SELF, "codex", SCOPE, "codex", UUID[1]),
        display("desk", json!("codex"), Value::Null),
        Value::Null,
        "not-found",
    );
    assert_eq!(world().resolve(&missing), wanted);
    // A disabled source has no row lookup, also when a row has the same text.
    let disabled = full(SELF, "off", SCOPE, Codex, UUID[0]);
    let wanted = resolved(
        "full",
        identity(&disabled, SELF, "off", SCOPE, "codex", UUID[0]),
        display("desk", json!("off"), Value::Null),
        Value::Null,
        "source-disabled",
    );
    assert_eq!(World::new(vec![changed(&codex_row(), key::REFERENCE, &disabled)]).resolve(&disabled), wanted);
    // A member row is never a local match.
    let of_member = changed(&changed(&member_row(MEMBER), key::MACHINE_ID, SELF), key::REFERENCE, &missing);
    assert_eq!(World::new(vec![of_member]).resolve(&missing)["availability"], "not-found");
}

#[test]
fn member_references_use_only_the_rows_that_the_engine_has_with_the_member_state() {
    let (world, member) = (world(), member_row(MEMBER));
    let found = reference(&member);
    let wanted = resolved(
        "full",
        identity(found, MEMBER, "codex", SCOPE_M, "codex", UUID[1]),
        display("laptop", json!("home-codex"), json!("Codex")),
        json!("member"),
        "found",
    );
    assert_eq!(world.resolve(found), wanted);
    let offline = world.change(|world| world.members[1].is_online = false).resolve(found);
    assert_eq!([&offline["availability"], &offline["location"]], ["machine-offline", "member"]);
    let missing = full(MEMBER, "codex", SCOPE_M, ReferenceType::Codex, UUID[0]);
    let wanted = resolved(
        "full",
        identity(&missing, MEMBER, "codex", SCOPE_M, "codex", UUID[0]),
        display("laptop", Value::Null, Value::Null),
        Value::Null,
        "not-found",
    );
    assert_eq!(world.resolve(&missing), wanted);
    // A local row with the same text does not answer for the member, and this machine in the member list is no member.
    let local = World::new(vec![changed(&codex_row(), key::REFERENCE, &missing)]);
    assert_eq!(local.resolve(&missing)["availability"], "not-found");
    let other = world.change(|world| world.machine = Machine { machine_id: OTHER.to_owned(), name: String::new() });
    assert_eq!(code(&other.resolve(reference(&codex_row()))), "unknown-machine");
}

#[test]
fn a_short_reference_resolves_on_this_machine_only_and_asks_for_a_source_when_two_sources_match() {
    let (world, codex) = (world(), codex_row());
    let short = format!("codex/{}", UUID[0]);
    assert_eq!(codex.text(key::SESSION_REFERENCE), short);
    let shown = display("desk", json!("codex"), json!("Codex"));
    let of_codex = identity(reference(&codex), SELF, "codex", SCOPE, "codex", UUID[0]);
    assert_eq!(world.resolve(&short), resolved("short", of_codex, shown.clone(), json!("local"), "found"));
    let cache = world.resolve(cache_row().text(key::SESSION_REFERENCE));
    assert_eq!(cache["location"], "native-remote-observation");
    let two = World::new(vec![codex.clone(), changed(&work_row(), key::SESSION_REFERENCE, &short)]);
    assert_eq!(code(&two.resolve(&short)), "scope-required");
    assert!(two.resolve(&short)["message"].as_str().unwrap().contains("--source"));
    assert_eq!(two.resolve_in(&short, Some("work"))["identity"]["sourceId"], "work");
    let twice = World::new(vec![codex.clone(), changed(&codex, "id", "copy")]);
    assert_eq!(code(&twice.resolve(&short)), "ambiguous-identity");
    let missing = resolved("short", Value::Null, Value::Null, Value::Null, "not-found");
    assert_eq!(world.resolve_in(&short, Some("work")), missing);
    let of_member = format!("codex/{}", UUID[1]);
    assert_eq!(world.resolve(&of_member), missing);
    // Member rows are never searched for a short text.
    let member = World::new(vec![changed(&member_row(MEMBER), key::SESSION_REFERENCE, &of_member)]);
    assert_eq!(member.resolve(&of_member), missing);
    // A row with no full reference gives its reason.
    let bare = without(&codex, key::REFERENCE);
    let bare = changed(&bare, key::REFERENCE_UNAVAILABLE, "no-machine-identity");
    let wanted = resolved("short", Value::Null, shown, json!("local"), "found");
    let wanted = with(&wanted, json!({ "referenceUnavailable": "no-machine-identity" }));
    assert_eq!(World::new(vec![bare]).resolve(&short), wanted);
}

#[test]
fn hostile_input_is_refused_and_full_text_is_never_read_as_short() {
    let codex = codex_row();
    let of_codex = reference(&codex);
    let trap = World::new(vec![changed(&codex, key::SESSION_REFERENCE, "asb:1/x")]);
    assert_eq!(code(&trap.resolve("asb:1/x")), "invalid-reference");
    let id = UUID[0];
    for text in [
        "",
        " ",
        &format!("codex/{id} "),
        &format!("codex/{id}\n"),
        &format!("../codex/{id}"),
        &format!("codex/{}", "x".repeat(400)),
        &format!("{of_codex}\n"),
        &format!("{of_codex}/x"),
        &format!("{of_codex}?x"),
        &format!("codex/{id}/x"),
        "__proto__/x",
    ] {
        assert_eq!(code(&world().resolve(text)), "invalid-reference", "{text:?}");
    }
}

// The binders, with a system and a clock of the test: no files and no processes.

fn record(pid: u32, session_id: &str, entrypoint: &str) -> LiveRecord {
    LiveRecord {
        pid,
        proc_start: (pid * 10).to_string(),
        session_id: session_id.to_owned(),
        host_session_id: None,
        name: Units::from(TITLE),
        status: None,
        waiting_for: None,
        status_updated_at: 0.0,
        cwd: Some("/home/someone/private".to_owned()),
        kind: None,
        entrypoint: Some(entrypoint.to_owned()),
        started_at: 0.0,
        bridge_session_id: None,
        messaging_socket_path: Some(format!("/synthetic/s/{pid}.sock")),
    }
}

fn caller() -> LiveRecord {
    record(10, CALLER_ID, "codex-asb-bridge")
}

fn cli_target() -> LiveRecord {
    record(20, UUID[3], "cli")
}

fn codex_target() -> LiveRecord {
    record(30, UUID[2], "codex-asb-bridge")
}

/// The record of the app for the Desktop session.
fn desktop_record(session_id: &str) -> LiveRecord {
    LiveRecord { host_session_id: Some(DESKTOP_APP.to_owned()), ..record(40, session_id, "claude-desktop-3p") }
}

/// The hidden process of a woken Desktop session: the CLI session ID and no `hostSessionId`.
fn hidden_record(pid: u32, session_id: &str) -> LiveRecord {
    record(pid, session_id, "sdk-cli")
}

fn no_socket(record: LiveRecord) -> LiveRecord {
    LiveRecord { messaging_socket_path: None, ..record }
}

fn entrypoint(record: LiveRecord, entrypoint: &str) -> LiveRecord {
    LiveRecord { entrypoint: Some(entrypoint.to_owned()), ..record }
}

fn pipe(pid: u32) -> String {
    format!(r"\\.\pipe\LOCAL\cc-msg-{pid:032}")
}

/// The record of a Windows process: a pipe, and a FILETIME as its start.
fn on_windows(record: LiveRecord) -> LiveRecord {
    let proc_start = format!("13300000000000000{}", record.pid);
    LiveRecord { proc_start, messaging_socket_path: Some(pipe(record.pid)), ..record }
}

struct FakeIo {
    platform: Platform,
    /// The registry of each home.
    homes: Vec<(String, Registry)>,
    claude_root: String,
    claim: Option<Value>,
    /// The hidden processes that ASB started.
    owned: Vec<(&'static str, u32)>,
    calls: RefCell<Vec<String>>,
}

impl FakeIo {
    fn homes(homes: &[(&str, &[LiveRecord])]) -> Self {
        let homes = homes.iter().map(|(home, records)| {
            let registry = Registry { root: format!("{home}/sessions"), records: Arc::new(records.to_vec()) };
            ((*home).to_owned(), registry)
        });
        Self {
            platform: Linux,
            homes: homes.collect(),
            claude_root: ROOT.to_owned(),
            claim: Some(json!({ "pid": 30, "proc_start": "300" })),
            owned: vec![],
            calls: RefCell::default(),
        }
    }

    /// The registry of the caller has these records.
    fn records(records: &[LiveRecord]) -> Self {
        Self::homes(&[(CALLER_HOME, records)])
    }

    fn new() -> Self {
        Self::records(&[caller(), cli_target(), codex_target()])
    }

    fn windows(records: &[LiveRecord]) -> Self {
        let records: Vec<_> = records.iter().cloned().map(on_windows).collect();
        let claim = Some(json!({ "pid": 30, "proc_start": "1330000000000000030" }));
        Self { platform: Windows, claim, ..Self::records(&records) }
    }

    fn call(&self, call: String) {
        self.calls.borrow_mut().push(call);
    }

    fn take_calls(&self) -> Vec<String> {
        self.calls.take()
    }
}

impl TargetIo for FakeIo {
    fn platform(&self) -> Platform {
        self.platform
    }

    fn now_ms(&self) -> f64 {
        1_000.0
    }

    fn pid(&self) -> u32 {
        999
    }

    async fn registry(&self, config_dir: &str) -> Option<Registry> {
        self.call(format!("registry {config_dir}"));
        self.homes.iter().find(|(home, _)| home == config_dir).map(|(_, registry)| registry.clone())
    }

    async fn claude_root(&self, source: &AppSource) -> Option<String> {
        self.call(format!("claude_root {}", source.id()));
        Some(self.claude_root.clone())
    }

    async fn receiver_claim(&self, source: &AppSource, app_id: &str) -> Option<sqlite::Row> {
        self.call(format!("receiver_claim {} {app_id}", source.id()));
        self.claim.as_ref()?.as_object().cloned().map(sqlite::Row)
    }

    async fn target_homes(&self, kind: ReferenceType, source: &AppSource) -> Vec<String> {
        self.call(format!("target_homes {} {}", kind.name(), source.id()));
        self.homes.iter().map(|(home, _)| home.clone()).collect()
    }

    fn owned_wake(&self, cli_session_id: &str) -> Option<u32> {
        self.owned.iter().find(|(id, _)| *id == cli_session_id).map(|(_, pid)| *pid)
    }

    fn hold_wake(&self, cli_session_id: &str) {
        self.call(format!("hold_wake {cli_session_id}"));
    }
}

const SEND: Send = Send { message_id: Some(MESSAGE), remaining_ms: 10_000.0 };

fn bind_with(reference: &str, skills: CallerSkills, send: Send, world: &World, io: &FakeIo) -> Result<Bound, Refusal> {
    let bound = run(bind_local_target(reference, CALLER, skills, send, &world.context(), io));
    let text = reply(&bound).to_string();
    assert!(bound.is_ok() || !["/synthetic/", "\"pid\"", "procStart"].iter().any(|part| text.contains(part)), "{text}");
    bound
}

fn bind(reference: &str, world: &World, io: &FakeIo) -> Result<Bound, Refusal> {
    bind_with(reference, SKILLS, SEND, world, io)
}

fn bind_member(reference: &str, world: &World, io: &FakeIo) -> Result<Bound, Refusal> {
    run(bind_member_target(reference, SEND, &world.context(), io))
}

fn send_to_member(reference: &str, world: &World, io: &FakeIo) -> Result<MemberTarget, Refusal> {
    run(member_target(reference, CALLER, &world.context(), io))
}

fn code_of<T: std::fmt::Debug>(result: Result<T, Refusal>) -> &'static str {
    result.unwrap_err().code
}

/// The reply with this binding of a record in a registry folder.
fn binding(root: &str, record: &LiveRecord, host_session_id: Option<&str>) -> Value {
    let mut binding = json!({
        "registryHome": root, "runtimeSessionId": record.session_id, "pid": record.pid, "procStart": record.proc_start,
        "messagingSocketPath": record.messaging_socket_path, "msgId": MESSAGE,
    });
    if let Some(id) = host_session_id {
        binding = with(&binding, json!({ "hostSessionId": id }));
    }
    let binding = with(&binding, json!({ "expiresAtMs": 11_000 }));
    json!({ "apiVersion": 1, "ok": true, "pid": 999, "binding": binding })
}

/// The text of the reply, for the order of its keys.
fn text_of<T: Serialize>(value: &T) -> String {
    js::stringify(&serde_json::to_value(value).unwrap())
}

#[test]
fn an_exact_codex_or_claude_cli_target_binds_to_its_live_registry_record_with_a_capped_expiry() {
    let (world, io) = (World::bound(), FakeIo::new());
    let cli = cli_row();
    assert_eq!(text_of(&bind(reference(&cli), &world, &io).unwrap()), text_of(&binding(ROOT, &cli_target(), None)));
    assert_eq!(io.take_calls(), ["registry /synthetic/claude", "claude_root claude-desktop-code"]);
    let solo = solo_row();
    assert_eq!(text_of(&bind(reference(&solo), &world, &io).unwrap()), text_of(&binding(ROOT, &codex_target(), None)));
    for (remaining_ms, expires_at_ms) in [(2_500.0, 3_500.0), (0.0, 1_000.0), (20_000.0, 11_000.0)] {
        let bound = bind_with(reference(&solo), SKILLS, Send { remaining_ms, ..SEND }, &world, &io).unwrap();
        assert_eq!(bound.binding.expires_at_ms, expires_at_ms);
    }
}

#[test]
fn exact_binding_failures_come_in_check_order_and_the_first_steps_read_nothing() {
    use ReferenceType::{ClaudeLocal, Codex};
    let (world, io) = (World::bound(), FakeIo::new());
    let (solo, cli, member) = (solo_row(), cli_row(), member_row(MEMBER));
    let id = UUID[2];
    let early = |reference: &str, world: &World, wanted: &str| {
        assert_eq!(code_of(bind_with(reference, OLD_BRIDGE, SEND, world, &io)), wanted, "{reference}");
    };
    early(&format!("codex/{id}"), &world, "invalid-reference");
    early("asb:1/x", &world, "invalid-reference");
    early(&format!("asb:2/{SELF}/codex/{SCOPE}/codex:{id}"), &world, "unsupported-reference-version");
    early(reference(&solo), &world.change(|world| world.machine.machine_id.clear()), "no-machine-identity");
    early(&full(OTHER, "codex", SCOPE, Codex, id), &world, "unknown-machine");
    early(&full(SELF, "gone", SCOPE, Codex, id), &world, "stale-source");
    early(&full(SELF, "codex", SCOPE_B, Codex, id), &world, "stale-source-scope");
    early(reference(&solo), &World::new(vec![solo.clone(), changed(&solo, "id", "copy")]), "ambiguous-identity");
    early(&full(OLD, "codex", SCOPE_M, Codex, UUID[1]), &world, "peer-upgrade-required");
    early(reference(&member), &world, "member-target");
    early(&full(SELF, "claude-desktop-code", SCOPE_B, ClaudeLocal, DESKTOP_APP), &world, "host-check-required");
    early(reference(&cache_row()), &world.clone().and([cache_row()]), "unsupported-type");
    early(&full(SELF, "off", SCOPE, Codex, id), &world, "source-disabled");
    early(&full(SELF, "codex", SCOPE, Codex, UUID[3]), &world, "not-found");
    let mac = FakeIo { platform: MacOs, ..FakeIo::new() };
    for skills in [OLD_BRIDGE, PIPE_PROOF] {
        assert_eq!(code_of(bind_with(reference(&solo), skills, SEND, &world, &mac)), "unsupported-platform");
    }
    assert_eq!([io.take_calls(), mac.take_calls()], [[""; 0]; 2]);

    let of_cli = |io: &FakeIo| code_of(bind(reference(&cli), &world, io));
    for records in [
        vec![],
        vec![cli_target()],
        vec![record(10, CALLER_ID, "cli")],
        vec![caller(), record(11, CALLER_ID, "codex-asb-bridge")],
    ] {
        assert_eq!(of_cli(&FakeIo::records(&records)), "caller-unregistered");
    }
    assert_eq!(of_cli(&FakeIo::homes(&[])), "caller-unregistered");
    assert_eq!(code_of(bind(reference(&codex_row()), &world, &io)), "ambiguous-source");
    let other_root = FakeIo { claude_root: "/synthetic/other/sessions".to_owned(), ..FakeIo::new() };
    assert_eq!(of_cli(&other_root), "native-scope-unavailable");
    for (target, wanted) in [
        (vec![], "not-live"),
        (vec![no_socket(cli_target())], "not-live"),
        (vec![entrypoint(cli_target(), "asb-relay")], "not-live"),
        (vec![cli_target(), record(21, UUID[3], "cli")], "ambiguous-identity"),
        (vec![entrypoint(cli_target(), "codex-asb-bridge")], "not-mapped"),
    ] {
        assert_eq!(of_cli(&FakeIo::records(&[vec![caller()], target].concat())), wanted);
    }
    let wrong = FakeIo::records(&[caller(), entrypoint(codex_target(), "cli")]);
    assert_eq!(code_of(bind(reference(&solo), &world, &wrong)), "not-mapped");
    for claim in
        [None, Some(json!({ "pid": 31, "proc_start": "300" })), Some(json!({ "pid": 30, "proc_start": "301" }))]
    {
        let io = FakeIo { claim, ..FakeIo::new() };
        assert_eq!(code_of(bind(reference(&solo), &world, &io)), "not-mapped");
    }
}

#[test]
fn on_windows_an_exact_local_target_binds_only_for_a_bridge_that_proves_the_pipe() {
    let world = World::bound();
    let io = FakeIo::windows(&[caller(), cli_target(), codex_target()]);
    let (cli, solo, member) = (cli_row(), solo_row(), member_row(MEMBER));
    for (row, target) in [(&cli, cli_target()), (&solo, codex_target())] {
        let bound = bind_with(reference(row), PIPE_PROOF, SEND, &world, &io);
        assert_eq!(reply(&bound), binding(ROOT, &on_windows(target), None));
    }
    io.take_calls();
    assert_eq!(code_of(bind(reference(&solo), &world, &io)), "bridge-upgrade-required");
    // An old Windows bridge still gets as far as the code that starts a send to a member.
    assert_eq!(code_of(bind(reference(&member), &world, &io)), "member-target");
    assert_eq!(code_of(bind("asb:1/x", &world, &io)), "invalid-reference");
    assert_eq!(io.take_calls(), [""; 0]);
}

/// `list_sessions` for the caller.
fn list(
    world: &World,
    skills: CallerSkills,
    is_compact: bool,
    listed: &[(&str, &str)],
    io: &FakeIo,
) -> Result<ReferenceList, Refusal> {
    let listed = listed.iter().map(|(machine_id, session_id)| ListedPeer {
        machine_id: (*machine_id).to_owned(),
        session_id: (*session_id).to_owned(),
    });
    let listed: Vec<_> = listed.collect();
    let list = run(references_for_list(CALLER, skills, is_compact, &world.context(), io, &listed));
    let text = reply(&list).to_string();
    for private in ["/synthetic/", "procStart", "returnTo", "configDir", "binding", "messagingSocketPath", "\"name\""] {
        assert!(!text.contains(private), "{text}");
    }
    assert_eq!(text.matches("\"pid\"").count(), usize::from(list.is_ok()));
    list
}

/// The local items of the list with these records next to the caller.
fn list_local(world: &World, skills: CallerSkills, records: &[LiveRecord]) -> Value {
    let io = FakeIo::records(&[&[caller()], records].concat());
    serde_json::to_value(list(world, skills, false, &[], &io).unwrap().local).unwrap()
}

fn found(session_id: &str, row: &Row) -> Value {
    json!({ "sessionId": session_id, "reference": reference(row) })
}

fn unavailable(session_id: &str, reason: &str) -> Value {
    json!({ "sessionId": session_id, "referenceUnavailable": reason })
}

#[test]
fn on_windows_the_list_binds_local_items_only_for_a_bridge_that_proves_the_pipe() {
    let world = World::bound();
    let io = FakeIo::windows(&[caller(), cli_target(), codex_target()]);
    let member = member_row(MEMBER);
    let remote = with(&json!({ "machineId": MEMBER }), found(UUID[1], &member));
    let refused = |id| unavailable(id, "bridge-upgrade-required");
    for (skills, local) in [
        (PIPE_PROOF, [found(UUID[3], &cli_row()), found(UUID[2], &solo_row())]),
        (OLD_BRIDGE, [refused(UUID[3]), refused(UUID[2])]),
    ] {
        let wanted = json!({ "apiVersion": 1, "ok": true, "pid": 999, "local": local, "remote": [remote] });
        assert_eq!(text_of(&list(&world, skills, false, &[(MEMBER, UUID[1])], &io).unwrap()), text_of(&wanted));
    }
    // A member send from Windows: the receipts go to the pipe of the caller, through the relay with its folder.
    let wanted = ReturnTarget {
        runtime_session_id: CALLER_ID.to_owned(),
        pid: 10,
        proc_start: "1330000000000000010".to_owned(),
        messaging_socket_path: Some(pipe(10)),
        config_dir: CALLER_HOME.to_owned(),
    };
    assert_eq!(send_to_member(reference(&member), &world, &io).unwrap().return_to, wanted);
}

#[test]
fn a_member_send_is_checked_in_order_with_no_read_before_the_caller_check_and_without_the_cached_member_rows() {
    use ReferenceType::{ClaudeCli, ClaudeRemote, Codex};
    let (world, io, member) = (World::bound(), FakeIo::new(), member_row(MEMBER));
    let member = reference(&member);
    let early = |reference: &str, world: &World, wanted: &str| {
        assert_eq!(code_of(send_to_member(reference, world, &io)), wanted, "{reference}");
    };
    early(&format!("codex/{}", UUID[1]), &world, "invalid-reference");
    early("asb:1/x", &world, "invalid-reference");
    early(&format!("asb:2/{MEMBER}/codex/{SCOPE_M}/codex:{}", UUID[1]), &world, "unsupported-reference-version");
    early(member, &world.change(|world| world.machine.machine_id.clear()), "no-machine-identity");
    early(&full(OTHER, "codex", SCOPE, Codex, UUID[1]), &world, "unknown-machine");
    early(&full(OLD, "codex", SCOPE_M, Codex, UUID[1]), &world, "peer-upgrade-required");
    early(reference(&solo_row()), &world, "local-target");
    early(&full(MEMBER, "codex", SCOPE_M, ClaudeRemote, "cse_abc"), &world, "unsupported-type");
    let mac = FakeIo { platform: MacOs, ..FakeIo::new() };
    assert_eq!(code_of(send_to_member(member, &world, &mac)), "unsupported-platform");
    assert_eq!([io.take_calls(), mac.take_calls()], [[""; 0]; 2]);
    for records in
        [vec![], vec![record(10, CALLER_ID, "cli")], vec![caller(), record(11, CALLER_ID, "codex-asb-bridge")]]
    {
        assert_eq!(code_of(send_to_member(member, &world, &FakeIo::records(&records))), "caller-unregistered");
    }
    assert_eq!(code_of(send_to_member(member, &world, &FakeIo::homes(&[]))), "caller-unregistered");

    let sent = send_to_member(member, &world, &io).unwrap();
    let of_member = identity(member, MEMBER, "codex", SCOPE_M, "codex", UUID[1]);
    assert_eq!(serde_json::to_value(&sent.identity).unwrap(), of_member);
    let wanted = ReturnTarget {
        runtime_session_id: CALLER_ID.to_owned(),
        pid: 10,
        proc_start: "100".to_owned(),
        messaging_socket_path: Some("/synthetic/s/10.sock".to_owned()),
        config_dir: CALLER_HOME.to_owned(),
    };
    assert_eq!((sent.name, sent.return_to), (Units::from(TITLE), wanted));
    assert_eq!(io.take_calls(), ["registry /synthetic/claude"]);
    // The member decides if the session exists, not the cached rows of this engine.
    assert!(send_to_member(&full(MEMBER, "claude-desktop-code", SCOPE_M, ClaudeCli, UUID[0]), &world, &io).is_ok());
    assert!(send_to_member(member, &world.change(|world| world.members[1].is_online = false), &io).is_ok());
    let name_of = |entrypoint: &str, name: Units| {
        let io = FakeIo::records(&[LiveRecord { name, ..record(10, CALLER_ID, entrypoint) }]);
        send_to_member(member, &world, &io).unwrap().name
    };
    let codex_name = |name: &str| name_of("codex-asb-bridge", Units::from(name));
    assert_eq!(codex_name("a\nb\u{7f}c"), Units::from("a b c"));
    // Every control character, the quote and the backslash of a JSON text, and an escape that is only text.
    assert_eq!(codex_name("\u{0}\u{1b}\u{9f}\t\"\\\\n\\u0001\u{a0}"), Units::from("    \"\\\\n\\u0001\u{a0}"));
    assert_eq!(codex_name(&"x".repeat(200)), Units::from("x".repeat(128).as_str()));
    // The cut can split an emoji.
    let half = codex_name(&format!("{}😀", "x".repeat(127)));
    assert_eq!(half, Units::from(format!("{}😀", "x".repeat(127)).as_str()).slice(0, Some(128)));
    for (entrypoint, app) in [
        ("codex-asb-bridge", "Codex"),
        ("opencode-asb-bridge", "OpenCode"),
        ("agy-asb-bridge", "Antigravity CLI"),
        ("pi-asb-bridge", "Pi"),
        ("mcode-asb-bridge", "MiniMax Code"),
    ] {
        assert_eq!(name_of(entrypoint, Units::from("")), Units::from(app));
        assert_eq!(name_of(entrypoint, Units::from("kept")), Units::from("kept"));
    }
}

#[test]
fn the_list_gives_each_session_its_reference_or_the_reason_that_a_send_refuses_it() {
    let codex = |id| local("codex", "codex", id, "app");
    let unnamed = changed(&without(&codex(UUID[7]), key::REFERENCE), key::REFERENCE_UNAVAILABLE, "no-machine-identity");
    let unknown = without(&codex(UUID[8]), key::REFERENCE);
    let world = World::bound().and([unnamed, unknown, local("codex", "off", UUID[9], "app")]);
    let records = [
        caller(),
        cli_target(),
        codex_target(),
        record(40, UUID[0], "codex-asb-bridge"),
        record(50, UUID[4], "cli"),
        record(60, UUID[5], "claude-desktop"),
        record(70, UUID[6], "cli"),
        record(71, UUID[6], "cli"),
        record(80, UUID[7], "cli"),
        record(81, UUID[8], "cli"),
        record(90, UUID[9], "cli"),
        record(91, UUID[1], "asb-relay"),
        no_socket(record(92, UUID[10], "cli")),
    ];
    let io = FakeIo::records(&records);
    let listed = [(MEMBER, UUID[1]), (OLD, UUID[1]), (MEMBER, UUID[2]), (MEMBER, UUID[1])];
    let result = list(&world, OLD_BRIDGE, false, &listed, &io).unwrap();
    let member = |machine_id: &str, item| with(&json!({ "machineId": machine_id }), item);
    let wanted = json!([
        found(UUID[3], &cli_row()),
        found(UUID[2], &solo_row()),
        unavailable(UUID[0], "ambiguous-source"),
        unavailable(UUID[4], "not-found"),
        unavailable(UUID[5], "unsupported-type"),
        unavailable(UUID[6], "ambiguous-identity"),
        unavailable(UUID[7], "no-machine-identity"),
        unavailable(UUID[8], "unknown-source"),
        unavailable(UUID[9], "source-disabled"),
    ]);
    assert_eq!(serde_json::to_value(&result.local).unwrap(), wanted);
    let wanted = json!([
        member(MEMBER, found(UUID[1], &member_row(MEMBER))),
        member(OLD, unavailable(UUID[1], "old-peer")),
        member(MEMBER, unavailable(UUID[2], "not-found")),
    ]);
    assert_eq!(serde_json::to_value(&result.remote).unwrap(), wanted);
    let registries = io.take_calls().into_iter().filter(|call| call.starts_with("registry"));
    assert_eq!(registries.collect::<Vec<_>>(), ["registry /synthetic/claude"]);
    // A refusal of the binder is the reason; two member rows with one ID are ambiguous.
    let other_root =
        FakeIo { claude_root: "/synthetic/other/sessions".to_owned(), ..FakeIo::records(&[caller(), cli_target()]) };
    let scoped = list(&World::bound(), OLD_BRIDGE, false, &[], &other_root).unwrap();
    assert_eq!(serde_json::to_value(scoped.local).unwrap(), json!([unavailable(UUID[3], "native-scope-unavailable")]));
    let row = member_row(MEMBER);
    let twice = World::new(vec![row.clone(), changed(&row, "id", "copy")]);
    let twice = list(&twice, OLD_BRIDGE, false, &[(MEMBER, UUID[1])], &FakeIo::records(&[caller()])).unwrap();
    let wanted = json!([member(MEMBER, unavailable(UUID[1], "ambiguous-source"))]);
    assert_eq!(serde_json::to_value(twice.remote).unwrap(), wanted);
}

#[test]
fn the_list_is_refused_on_macos_or_without_one_caller_registration_and_has_at_most_256_items() {
    let world = World::bound();
    let refused = |io: &FakeIo| code_of(list(&world, OLD_BRIDGE, false, &[], io));
    assert_eq!(refused(&FakeIo { platform: MacOs, ..FakeIo::new() }), "unsupported-platform");
    for records in
        [vec![], vec![record(10, CALLER_ID, "cli")], vec![caller(), record(11, CALLER_ID, "codex-asb-bridge")]]
    {
        assert_eq!(refused(&FakeIo::records(&records)), "caller-unregistered");
    }
    assert_eq!(refused(&FakeIo::homes(&[])), "caller-unregistered");
    let ids: Vec<String> = (0..300).map(|index| format!("00000000-0000-4000-8000-{index:012}")).collect();
    let records = (100..).zip(&ids).map(|(pid, id)| record(pid, id, "cli"));
    let io = FakeIo::records(&[vec![caller()], records.collect()].concat());
    let listed: Vec<_> = ids.iter().map(|id| (MEMBER, &**id)).collect();
    let result = list(&world, OLD_BRIDGE, false, &listed, &io).unwrap();
    assert_eq!((result.local.len(), result.remote.len()), (256, 256));
    assert_eq!(io.take_calls().iter().filter(|call| call.starts_with("registry")).count(), 1);
}

#[test]
fn claude_cli_counts_one_shared_registry_once_and_refuses_two_local_references_for_the_same_session() {
    let cli = cli_row();
    let world = World::new(vec![cli.clone()]);
    // Three homes with a link to one registry folder.
    let shared = |records: &[LiveRecord]| {
        let mut io =
            FakeIo::homes(&["/synthetic/claude", "/synthetic/h1", "/synthetic/h2"].map(|home| (home, records)));
        io.homes.iter_mut().for_each(|(_, registry)| registry.root = ROOT.to_owned());
        io
    };
    let io = shared(&[cli_target()]);
    assert_eq!(reply(&bind_member(reference(&cli), &world, &io)), binding(ROOT, &cli_target(), None));
    let of_twin = |id| {
        let twin = changed(&changed(&cli, key::SOURCE_ID, "claude-2"), key::EXTERNAL_ID, id);
        changed(&twin, key::REFERENCE, &full(SELF, "claude-2", SCOPE_M, ReferenceType::ClaudeCli, id))
    };
    let twice = world.clone().and([of_twin(UUID[3])]);
    assert_eq!(code_of(bind_member(reference(&cli), &twice, &io)), "ambiguous-source");
    let second = of_twin(UUID[1]);
    let two = world.and([second.clone()]).change(|world| {
        world.sources.retain(|source| source.id() != "claude-2");
        let source =
            json!({ "id": "claude-2", "provider": "claude-desktop-code", "label": "Claude 2", "enabled": true });
        world.sources.push(AppSource::from_fields(&source));
    });
    let records = [cli_target(), record(21, UUID[1], "cli")];
    for (row, target) in [&cli, &second].into_iter().zip(&records) {
        assert_eq!(reply(&bind_member(reference(row), &two, &shared(&records))), binding(ROOT, target, None));
    }
    let twice = [cli_target(), record(22, UUID[3], "cli")];
    assert_eq!(code_of(bind_member(reference(&cli), &two, &shared(&twice))), "ambiguous-identity");
}

/// An agy, a Pi, an mcode, and an OpenCode target: its receiver, its reference type, and the ID of its record.
#[test]
fn a_target_of_the_other_apps_binds_by_the_record_of_its_receiver() {
    for (row, receiver, kind, record_id, wrong) in [
        (local("antigravity", "agy", UUID[4], "cli"), "agy-asb-bridge", "agy", UUID[4].to_owned(), "cli"),
        (local("pi", "pi", UUID[10], "cli"), "pi-asb-bridge", "pi", UUID[10].to_owned(), "agy-asb-bridge"),
        (local("mcode", "mcode", MCODE, "cli"), "mcode-asb-bridge", "mcode", mcode_bridge_id(MCODE), "agy-asb-bridge"),
        (
            local("opencode", "opencode", "ses_abc123", "app"),
            "opencode-asb-bridge",
            "opencode",
            open_code_bridge_id("ses_abc123"),
            "cli",
        ),
    ] {
        let world = World::bound().and([row.clone()]);
        let of_row = reference(&row);
        assert_eq!(world.resolve(of_row)["identity"]["type"], kind);
        let target = record(40, &record_id, receiver);
        let bound = bind_with(of_row, OLD_BRIDGE, SEND, &world, &FakeIo::records(&[caller(), target.clone()]));
        assert_eq!(reply(&bound), binding(ROOT, &target, None));
        assert_eq!(code_of(bind(of_row, &world, &FakeIo::new())), "not-live");
        let other = FakeIo::records(&[caller(), entrypoint(target.clone(), wrong)]);
        assert_eq!(code_of(bind(of_row, &world, &other)), "not-mapped");
        if record_id != row.text(key::EXTERNAL_ID) {
            let raw = record(40, row.text(key::EXTERNAL_ID), receiver);
            assert_eq!(code_of(bind(of_row, &world, &FakeIo::records(&[caller(), raw.clone()]))), "not-live");
            // The list has the same rule.
            let listed = list_local(&world, OLD_BRIDGE, &[target.clone(), raw]);
            let missing = unavailable(row.text(key::EXTERNAL_ID), "not-found");
            assert_eq!(listed, json!([found(&record_id, &row), missing]));
        }
        // The member binder asks for the homes of this type.
        let io = FakeIo::homes(&[("/synthetic/h1", std::slice::from_ref(&target))]);
        assert_eq!(reply(&bind_member(of_row, &world, &io)), binding("/synthetic/h1/sessions", &target, None));
        let source_id = row.text(key::SOURCE_ID);
        assert_eq!(io.take_calls(), [format!("target_homes {kind} {source_id}"), "registry /synthetic/h1".to_owned()]);
    }
}

#[test]
fn a_target_of_a_member_send_binds_in_the_homes_of_its_source_only_with_no_caller_registry() {
    use ReferenceType::Codex;
    let (world, solo, cli) = (World::bound(), solo_row(), cli_row());
    let homes = |first: &[LiveRecord], second: &[LiveRecord]| {
        FakeIo::homes(&[("/synthetic/h1", first), ("/synthetic/h2", second)])
    };
    let io = homes(&[cli_target()], &[codex_target()]);
    let wanted = binding("/synthetic/h2/sessions", &codex_target(), None);
    assert_eq!(reply(&bind_member(reference(&solo), &world, &io)), wanted);
    let claim = format!("receiver_claim codex {}", UUID[2]);
    let calls = ["target_homes codex codex", "registry /synthetic/h1", "registry /synthetic/h2", &claim];
    assert_eq!(io.take_calls(), calls);
    let twice = homes(&[codex_target()], &[LiveRecord { pid: 31, ..codex_target() }]);
    assert_eq!(code_of(bind_member(reference(&solo), &world, &twice)), "ambiguous-identity");
    // A CLI session counts only in the home of its own source.
    let empty = FakeIo::records(&[]);
    assert_eq!(code_of(bind_member(reference(&cli), &world, &empty)), "not-live");
    let calls = ["target_homes claude-cli claude-desktop-code", "registry /synthetic/claude"];
    assert_eq!(empty.take_calls()[..2], calls);
    let of_cli = bind_member(reference(&cli), &world, &FakeIo::records(&[cli_target()])).unwrap();
    assert_eq!(of_cli.binding.registry_home, ROOT);
    assert_eq!(code_of(bind_member(reference(&solo), &world, &FakeIo::homes(&[]))), "not-live");
    let world = world.and([cache_row()]);
    for (reference, wanted) in [
        (reference(&member_row(MEMBER)), "unknown-machine"),
        (&full(SELF, "gone", SCOPE, Codex, UUID[2]), "stale-source"),
        (&full(SELF, "off", SCOPE, Codex, UUID[2]), "source-disabled"),
        (&full(SELF, "codex", SCOPE, Codex, UUID[3]), "not-found"),
        (reference(&cache_row()), "unsupported-type"),
        (reference(&codex_row()), "ambiguous-source"),
    ] {
        assert_eq!(code_of(bind_member(reference, &world, &io)), wanted);
    }
    let mac = FakeIo { platform: MacOs, ..io };
    assert_eq!(code_of(bind_member(reference(&solo), &world, &mac)), "unsupported-platform");
    // On Windows as on Linux, with no pipe proof: the relay of this package proves the pipe.
    let io = FakeIo::windows(&[cli_target(), codex_target()]);
    for (row, target) in [(&cli, cli_target()), (&solo, codex_target())] {
        assert_eq!(reply(&bind_member(reference(row), &world, &io)), binding(ROOT, &on_windows(target), None));
    }
}

#[test]
fn a_claude_local_target_binds_with_the_host_check_and_a_cli_id_of_the_row() {
    let row = desktop_row();
    let world = World::bound().and([row.clone()]);
    let of = |records: &[LiveRecord]| FakeIo::records(&[&[caller()], records].concat());
    let now = desktop_record(CLI_NOW);
    let bound = bind(reference(&row), &world, &of(std::slice::from_ref(&now)));
    assert_eq!(text_of(&bound.unwrap()), text_of(&binding(ROOT, &now, Some(DESKTOP_APP))));
    let old = bind_with(reference(&row), OLD_BRIDGE, SEND, &world, &of(std::slice::from_ref(&now)));
    let update =
        "This version of ASB Bridge cannot send by reference to a Claude Desktop Code session. Update ASB Bridge.";
    assert_eq!(old.unwrap_err().message, update);
    // A prior CLI ID passes; another session ID of the same host does not. More candidates are never a choice.
    for (records, wanted) in [
        (vec![desktop_record(CLI_PRIOR)], Ok(CLI_PRIOR)),
        (vec![entrypoint(now.clone(), "claude-desktop")], Ok(CLI_NOW)),
        (vec![desktop_record(CLI_OTHER)], Err("not-mapped")),
        (vec![entrypoint(now.clone(), "cli")], Err("not-mapped")),
        (vec![now.clone(), LiveRecord { pid: 41, ..now.clone() }], Err("ambiguous-identity")),
        (vec![], Err("not-live")),
        (vec![no_socket(now.clone())], Err("not-live")),
        (vec![entrypoint(now.clone(), "asb-relay")], Err("not-live")),
    ] {
        let bound = bind(reference(&row), &world, &of(&records));
        let bound = bound.map(|bound| bound.binding.runtime_session_id).map_err(|refusal| refusal.code);
        assert_eq!(bound, wanted.map(str::to_owned), "{records:?}");
    }
    // Only the hidden CLI IDs of a row count.
    let mut plain = row.clone();
    plain.hidden.cli_session_ids = None;
    let io = of(std::slice::from_ref(&now));
    assert_eq!(code_of(bind(reference(&row), &World::bound().and([plain]), &io)), "not-mapped");
    // A second row for the same app ID, and another registry folder.
    let twin = changed(&row, key::REFERENCE, &full(SELF, "work", SCOPE, ReferenceType::ClaudeLocal, DESKTOP_APP));
    assert_eq!(code_of(bind(reference(&row), &world.clone().and([twin]), &io)), "ambiguous-source");
    let other_root = FakeIo { claude_root: "/synthetic/other/sessions".to_owned(), ..io };
    assert_eq!(code_of(bind(reference(&row), &world, &other_root)), "native-scope-unavailable");
    // A member send: the sender takes the type, and the member binds it in the home of the source.
    let of_member = full(MEMBER, "claude-desktop-code", SCOPE_M, ReferenceType::ClaudeLocal, DESKTOP_APP);
    let sent = send_to_member(&of_member, &world, &FakeIo::new()).unwrap();
    assert_eq!(sent.identity.kind, ReferenceType::ClaudeLocal);
    let io = FakeIo::records(std::slice::from_ref(&now));
    assert_eq!(reply(&bind_member(reference(&row), &world, &io)), binding(ROOT, &now, Some(DESKTOP_APP)));
    let calls = [
        "target_homes claude-local claude-desktop-code",
        "registry /synthetic/claude",
        "claude_root claude-desktop-code",
    ];
    assert_eq!(io.take_calls(), calls);
}

#[test]
fn a_claude_local_target_binds_the_hidden_process_that_asb_owns_and_holds_it_only_for_a_send() {
    let row = desktop_row();
    let world = World::bound().and([row.clone()]);
    let of = |records: &[LiveRecord], owned: &[(&'static str, u32)]| FakeIo {
        owned: owned.to_vec(),
        ..FakeIo::records(&[&[caller()], records].concat())
    };
    let hidden = hidden_record(50, CLI_NOW);
    let owned = [(CLI_NOW, 50)];
    let io = of(std::slice::from_ref(&hidden), &owned);
    let holds = |io: &FakeIo| io.take_calls().into_iter().filter(|call| call.starts_with("hold_wake")).count();
    assert_eq!(reply(&bind(reference(&row), &world, &io)), binding(ROOT, &hidden, None));
    assert_eq!(holds(&io), 1);
    // A check with no time to send holds nothing.
    let check = Send { message_id: None, remaining_ms: 0.0 };
    assert!(bind_with(reference(&row), SKILLS, check, &world, &io).is_ok());
    assert_eq!(holds(&io), 0);
    // The same session ID in another process, a record of an ID that is not the row's, no socket, and no owner: never a candidate.
    for (record, owned) in [
        (hidden_record(51, CLI_NOW), &owned[..]),
        (hidden_record(50, CLI_OTHER), &[(CLI_OTHER, 50)]),
        (no_socket(hidden.clone()), &owned),
        (hidden.clone(), &[]),
    ] {
        assert_eq!(code_of(bind(reference(&row), &world, &of(&[record], owned))), "not-live");
    }
    let two = of(&[hidden.clone(), hidden_record(52, CLI_PRIOR)], &[(CLI_NOW, 50), (CLI_PRIOR, 52)]);
    assert_eq!(code_of(bind(reference(&row), &world, &two)), "ambiguous-identity");
    // The member binder takes the same record.
    let member = FakeIo { owned: owned.to_vec(), ..FakeIo::records(std::slice::from_ref(&hidden)) };
    assert_eq!(reply(&bind_member(reference(&row), &world, &member)), binding(ROOT, &hidden, None));
    // A record of the app wins over the hidden process.
    let both = of(&[hidden, desktop_record(CLI_NOW)], &owned);
    let bound = bind(reference(&row), &world, &both).unwrap().binding;
    assert_eq!((bound.pid, bound.host_session_id.as_deref()), (40, Some(DESKTOP_APP)));
    assert_eq!(holds(&both), 0);
}

#[test]
fn the_list_checks_a_desktop_record_by_its_host_session_id() {
    let row = desktop_row();
    let world = World::bound().and([row.clone()]);
    let now = desktop_record(CLI_NOW);
    assert_eq!(list_local(&world, SKILLS, std::slice::from_ref(&now)), json!([found(CLI_NOW, &row)]));
    assert_eq!(list_local(&world, OLD_BRIDGE, &[now]), json!([unavailable(CLI_NOW, "host-check-required")]));
    for (session_id, entrypoint) in [(CLI_PRIOR, "claude-desktop-3p"), (CLI_OTHER, "claude-desktop")] {
        let listed = list_local(&world, SKILLS, &[record(50, session_id, entrypoint)]);
        assert_eq!(listed, json!([unavailable(session_id, "unsupported-type")]));
    }
}

#[test]
fn compact_references_resolve_across_every_session_type_and_member_rows_and_list_on_opt_in() {
    let member = member_row(MEMBER);
    let rows = [
        (codex_row(), "codex", "local"),
        (desktop_row(), "claude-local", "local"),
        (cli_row(), "claude-cli", "local"),
        (cache_row(), "claude-remote", "native-remote-observation"),
        (local("opencode", "opencode", "ses_abc123", "app"), "opencode", "local"),
        (local("antigravity", "agy", UUID[4], "cli"), "agy", "local"),
        (member.clone(), "codex", "member"),
    ];
    let all = World::new(rows.iter().map(|(row, _, _)| row.clone()).collect());
    for (row, kind, location) in &rows {
        let found = all.resolve(compact(row));
        let parts = [&found["form"], &found["availability"], &found["location"], &found["identity"]["type"]];
        assert_eq!(parts, ["full", "found", *location, *kind]);
        assert_eq!(found["identity"]["reference"], reference(row));
    }
    let offline = all.change(|world| world.members[1].is_online = false).resolve(compact(&member));
    assert_eq!([&offline["availability"], &offline["location"]], ["machine-offline", "member"]);
    assert_eq!(code(&all.resolve_in(compact(&codex_row()), Some("work"))), "scope-mismatch");
    let missing = "asb:0123/aaaaaaaa";
    assert_eq!(all.resolve(missing), resolved("compact", Value::Null, Value::Null, Value::Null, "not-found"));
    // Two rows with one compact reference.
    let codex = codex_row();
    for other in [work_row(), member.clone()] {
        let other = changed(&other, key::COMPACT_REFERENCE, compact(&codex));
        let collision = World::new(vec![codex.clone(), other]).resolve(compact(&codex));
        assert_eq!(code(&collision), "ambiguous-compact-reference");
        assert_eq!(collision["message"], "More than one session has this short reference. Use the full reference.");
    }

    // The binders take the compact form.
    let agy = local("antigravity", "agy", UUID[4], "cli");
    let world = World::bound().and([desktop_row(), agy.clone()]);
    let records =
        [caller(), cli_target(), codex_target(), desktop_record(CLI_NOW), record(41, UUID[4], "agy-asb-bridge")];
    let io = FakeIo::records(&records);
    for row in [solo_row(), cli_row(), desktop_row(), agy] {
        assert_eq!(bind(compact(&row), &world, &io), bind(reference(&row), &world, &io));
        assert!(bind(compact(&row), &world, &io).is_ok());
    }
    let solo = solo_row();
    assert_eq!(bind_member(compact(&solo), &world, &io), bind_member(reference(&solo), &world, &io));
    assert_eq!(code_of(bind(missing, &world, &io)), "not-found");
    assert_eq!(code_of(bind_member(missing, &world, &io)), "not-found");
    let collision =
        |row: &Row, other: Row| World::new(vec![row.clone(), changed(&other, key::COMPACT_REFERENCE, compact(row))]);
    assert_eq!(code_of(bind(compact(&solo), &collision(&solo, work_row()), &io)), "ambiguous-compact-reference");
    assert_eq!(code_of(bind(compact(&member), &world, &io)), "member-target");
    assert_eq!(send_to_member(compact(&member), &world, &io).unwrap().identity.reference, reference(&member));
    assert_eq!(code_of(send_to_member("asb:fedc/aaaaaaaa", &world, &io)), "not-found");
    assert_eq!(code_of(send_to_member(compact(&solo), &world, &io)), "local-target");
    let collision = collision(&member, solo_row());
    assert_eq!(code_of(send_to_member(compact(&member), &collision, &io)), "ambiguous-compact-reference");

    // The list has the compact form only when the caller asks for it.
    let world = World::bound();
    for is_compact in [true, false] {
        let item = |fields: Value, row: &Row| {
            let fields = with(&fields, json!({ "reference": reference(row) }));
            if is_compact { with(&fields, json!({ "compactReference": compact(row) })) } else { fields }
        };
        let result = list(&world, OLD_BRIDGE, is_compact, &[(MEMBER, UUID[1])], &FakeIo::new()).unwrap();
        let local = json!([
            item(json!({ "sessionId": UUID[3] }), &cli_row()),
            item(json!({ "sessionId": UUID[2] }), &solo_row()),
        ]);
        let remote = json!([item(json!({ "machineId": MEMBER, "sessionId": UUID[1] }), &member)]);
        let wanted = json!({ "apiVersion": 1, "ok": true, "pid": 999, "local": local, "remote": remote });
        assert_eq!(text_of(&result), text_of(&wanted));
    }
}

#[test]
fn every_code_has_a_not_sent_message_that_ends_with_a_period_and_has_no_em_dash() {
    for code in [
        "invalid-reference",
        "unsupported-reference-version",
        "scope-mismatch",
        "scope-required",
        "no-machine-identity",
        "unknown-machine",
        "stale-source",
        "stale-source-scope",
        "ambiguous-identity",
        "ambiguous-compact-reference",
        "evidence-incomplete",
        "member-target",
        "peer-upgrade-required",
        "local-target",
        "unsupported-platform",
        "unsupported-type",
        "host-check-required",
        "source-disabled",
        "not-found",
        "caller-unregistered",
        "native-scope-unavailable",
        "ambiguous-source",
        "not-live",
        "not-mapped",
        "machine-offline",
        "capability-unknown",
        "refused",
        "too-large",
        "rate-limited",
        "target-unavailable",
        "relay-unavailable",
        "binding-expired",
        "native-unavailable",
        "target-changed",
        "invalid-request",
        "bridge-upgrade-required",
    ] {
        let message = not_sent_message(code).unwrap_or_else(|| panic!("{code}"));
        assert!(message.ends_with('.') && !message.contains('—'), "{code}");
    }
    assert_eq!(not_sent_message("remote-exact-unsupported"), None);
}

/// The order of the keys of a refusal and of a resolved reference.
#[test]
fn a_reply_has_the_keys_of_the_baseline_in_their_order() {
    let refused = world().resolve("x");
    let text =
        r#"{"apiVersion":1,"ok":false,"code":"invalid-reference","message":"This is not a valid session reference."}"#;
    assert_eq!(js::stringify(&refused), text);
    let _: fn(&Resolved) -> String = text_of;
}
