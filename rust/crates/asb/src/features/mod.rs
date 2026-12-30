//! `asb features` (port of `scripts/asb-features.mjs`): the state of each optional feature, its changes, and the features that setup and each update add.

use std::borrow::Cow;
use std::cell::RefCell;
use std::fs;
use std::io;

use asb_core::connector::connector_path;
use asb_core::folder::is_folder;
use asb_core::hook_install::QUESTIONS_ONLY;
use asb_core::hook_install::agy::{CHANGED, agy_home, agy_hooks_file};
use asb_core::hook_install::mcode::{mcode_hook_status, mcode_hooks_file};
use asb_core::js::{self, Lossless};
use asb_core::machine_group::{Group, group_path, object, text, valid_peer_address};
use asb_core::mcode::live::mcode_data_dir;
use asb_core::path;
use asb_core::platform::{Env, Platform, env_text, home_dir};
use asb_core::platform_paths::config_dir;
use asb_core::process::{Runner, error_code, run_command};
use asb_core::program;
#[cfg(unix)]
use asb_core::runtime_text::SystemCall as _;
use asb_core::runtime_text::{read_text, uninterrupted};
use asb_core::safe_file::{create_dir, write_private_json};
use asb_engine::gateway::phone_settings_path;
use asb_engine::instance::find_running_service;
use indexmap::IndexSet;
use serde_json::{Value, json};

use crate::agent::hooks::{self, HookSetup};
use crate::bridge_install::{CodexResult, SkillState};
use crate::doctor::read_or_empty;
use crate::engine::FindFn;
use crate::group::{GroupOptions, items, main_with as group_main};

pub mod bridge;
pub mod phone;

use bridge::{AsbBridge, Bridge, BridgeState, PiState, setup_bridge};
use phone::{PhoneSetup, enable_phone, is_ipv4};

const USAGE: &str = "Usage: asb features [list] [--json] | add <id>... [--json] | remove <id>... [--json]";
/// The word before the arguments of the shim `scripts/asb-features.mjs`, which npm runs after an install.
pub const SHIM_COMMAND: &str = "asb-features";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureId {
    Bridge,
    Phone,
    PhoneAnswers,
    AgySessions,
    PiSessions,
    Panel,
    Group,
    Connector,
}

#[derive(Debug)]
pub struct Feature {
    pub id: FeatureId,
    /// The ID on the command line and in `features.json`.
    pub word: &'static str,
    pub name: &'static str,
    /// The page of Preferences.
    pub page: Option<&'static str>,
    pub has_switch: bool,
    /// Only for a feature that is on by default: the program whose traces turn it on.
    pub found: Option<&'static str>,
}

pub static FEATURES: [Feature; 8] = {
    const fn feature(
        id: FeatureId,
        word: &'static str,
        name: &'static str,
        page: Option<&'static str>,
        has_switch: bool,
    ) -> Feature {
        Feature { id, word, name, page, has_switch, found: None }
    }
    [
        feature(FeatureId::Bridge, "bridge", "ASB Bridge", Some("profiles"), false),
        feature(FeatureId::Phone, "phone", "Phone access", Some("phone"), false),
        Feature {
            found: Some("claude"),
            ..feature(FeatureId::PhoneAnswers, "phone-answers", "Phone answers and approvals", Some("phone"), true)
        },
        Feature {
            found: Some("agy"),
            ..feature(FeatureId::AgySessions, "agy-sessions", "Antigravity CLI sessions", None, true)
        },
        Feature { found: Some("pi"), ..feature(FeatureId::PiSessions, "pi-sessions", "Pi sessions", None, true) },
        feature(FeatureId::Panel, "panel", "GNOME top bar", None, true),
        feature(FeatureId::Group, "group", "Machine group", Some("machines"), false),
        feature(FeatureId::Connector, "connector", "AI accounts", Some("ai-accounts"), false),
    ]
};

impl Feature {
    pub fn of(word: &str) -> Option<&'static Self> {
        FEATURES.iter().find(|feature| feature.word == word)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    On,
    Partial,
    Off,
    Unavailable,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Partial => "partial",
            Self::Off => "off",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Partial => "partly on",
            Self::Off => "off",
            Self::Unavailable => "not available",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Unchanged,
    /// The user must do it.
    Manual,
    Unavailable,
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Unchanged => "unchanged",
            Self::Manual => "manual",
            Self::Unavailable => "unavailable",
            Self::Failed => "failed",
        }
    }

    pub fn is_failure(self) -> bool {
        matches!(self, Self::Unavailable | Self::Failed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Add,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub outcome: Outcome,
    pub detail: String,
    /// Only for an install of the Pi extension.
    pub folder: Option<String>,
}

impl Change {
    fn new(outcome: Outcome, detail: impl Into<String>) -> Self {
        Self { outcome, detail: detail.into(), folder: None }
    }
}

/// The hook commands of `asb agent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hook {
    Claude,
    Codex,
    Agy,
    Mcode,
}

pub type HookFn<'a> = &'a dyn Fn(Hook, &[String], &HookSetup) -> io::Result<i32>;

/// The hook command itself.
pub fn run_hook(hook: Hook, args: &[String], setup: &HookSetup) -> io::Result<i32> {
    match hook {
        Hook::Claude => hooks::claude_hook(args, setup),
        Hook::Codex => hooks::codex_hook(args, setup),
        Hook::Agy => hooks::agy_hook_setup(args, setup),
        Hook::Mcode => hooks::mcode_hook_setup(args, setup),
    }
}

/// The top-bar extension in the settings of GNOME Shell (`asb::panel`).
#[derive(Clone, Copy)]
pub struct Panel<'a> {
    pub uuid: &'a str,
    pub gnome_shell_major: &'a dyn Fn(Runner) -> f64,
    /// `None` when the list cannot be read.
    pub enabled_extensions: &'a dyn Fn(Runner) -> Option<Vec<String>>,
    pub enable: &'a dyn Fn(Runner) -> bool,
    pub disable: &'a dyn Fn(Runner) -> bool,
}

impl Panel<'_> {
    /// For the default features, which have no top bar.
    const NONE: Self = Self {
        uuid: "",
        gnome_shell_major: &|_| 0.0,
        enabled_extensions: &|_| None,
        enable: &|_| false,
        disable: &|_| false,
    };
}

/// What the features use of the system. `with_system` gives the values of this PC, and tests give their own.
#[derive(Clone, Copy)]
pub struct FeatureContext<'a> {
    pub env: &'a Env,
    pub home: &'a str,
    pub platform: Platform,
    /// `None` on Windows.
    pub uid: Option<u32>,
    /// The folder of the ASB package.
    pub root: &'a str,
    /// The program that listens on the network.
    pub program: &'a str,
    pub run: Runner<'a>,
    /// A missing file has an empty text.
    pub read: &'a dyn Fn(&str) -> io::Result<String>,
    pub find: FindFn<'a>,
    pub bridge: &'a dyn Bridge,
    pub run_hook: HookFn<'a>,
    pub panel: Panel<'a>,
    /// The features that the user turned off.
    pub features_file: &'a str,
    /// The details have all lines, because nothing else is printed.
    pub is_json: bool,
    pub print: &'a dyn Fn(&str),
    pub print_error: &'a dyn Fn(&str),
}

pub fn features_file(env: &Env, platform: Platform, home: &str) -> String {
    path::join(&[&config_dir(env, platform, home), "features.json"])
}

/// Calls `work` with the values of this PC.
pub fn with_system<T>(
    (env, home, platform): (&Env, &str, Platform),
    (root, program): (&str, &str),
    panel: Panel<'_>,
    work: impl FnOnce(FeatureContext<'_>) -> T,
) -> T {
    work(FeatureContext {
        env,
        home,
        platform,
        uid: own_uid(),
        root,
        program,
        run: &run_command,
        read: &read_or_empty,
        find: &|| Box::pin(find_running_service(env, platform, home)),
        bridge: &AsbBridge { env, home, platform, root },
        run_hook: &run_hook,
        panel,
        features_file: &features_file(env, platform, home),
        is_json: false,
        print: &program::log,
        print_error: &program::log_error,
    })
}

#[cfg(unix)]
fn own_uid() -> Option<u32> {
    Some(rustix::process::getuid().as_raw())
}

#[cfg(not(unix))]
fn own_uid() -> Option<u32> {
    None
}

impl FeatureContext<'_> {
    fn run_hook(&self, hook: Hook, args: &[&str], log: &dyn Fn(&str), error: &dyn Fn(&str)) -> io::Result<i32> {
        let has_launcher = self.platform.is_windows() || !env_text(self.env, "ASB_INSTALLED_LAUNCHER").is_empty();
        let env = if has_launcher || matches!(hook, Hook::Claude | Hook::Codex) {
            Cow::Borrowed(self.env)
        } else {
            // npm links the program directly, without the per-user install wrapper. 1.26.0 also has this launcher, for the way back.
            let launcher = path::join(&[self.root, "scripts", "asb"]);
            let mut env = self.env.clone();
            env.insert("ASB_INSTALLED_LAUNCHER".into(), launcher);
            Cow::Owned(env)
        };
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let setup = HookSetup { env: &env, platform: self.platform, log, error, before_rename: &|_| Ok(()) };
        (self.run_hook)(hook, &args, &setup)
    }

    /// The home folder of `phone.json` and `group.json`.
    fn phone_home(&self) -> &str {
        match env_text(self.env, "HOME") {
            "" => self.home,
            home => home,
        }
    }
}

/// What a change needs of the state that it read.
enum Found {
    Nothing,
    Bridge(BridgeState),
    Hooks {
        hooks: Vec<Hook>,
        /// ASB Bridge in agy. `None` for the other hooks, and on a system that has no Bridge for agy.
        registered: Option<bool>,
    },
    Pi(PiState),
    Panel {
        is_unreadable: bool,
    },
}

struct Current {
    state: State,
    detail: String,
    found: Found,
}

impl Current {
    fn new(state: State, detail: impl Into<String>) -> Self {
        Self { state, detail: detail.into(), found: Found::Nothing }
    }
}

/// `None` for a file that is missing, cannot be read, or has no JSON.
fn settings(file: &str) -> Option<Lossless> {
    js::parse_lossless(&read_text(file).ok()?).ok()
}

/// One target of an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Installed,
    QuestionsOnly,
    NotInstalled,
}

impl From<bool> for Target {
    fn from(is_installed: bool) -> Self {
        if is_installed { Self::Installed } else { Self::NotInstalled }
    }
}

/// `new Intl.ListFormat('en').format(names)`
fn name_list(names: &[&str]) -> String {
    match names {
        [first, second] => format!("{first} and {second}"),
        [first @ .., last] if !first.is_empty() => format!("{}, and {last}", first.join(", ")),
        names => names.concat(),
    }
}

/// Counts individual targets, but names each app once.
fn installation(apps: &[(&str, Vec<Target>)]) -> Current {
    let has = |target| apps.iter().any(|(_, targets)| targets.contains(&target));
    let state = match (has(Target::Installed), has(Target::QuestionsOnly), has(Target::NotInstalled)) {
        (_, false, false) => State::On,
        (false, false, true) => State::Off,
        _ => State::Partial,
    };
    let mut lines = Vec::new();
    for (is_installed, text) in [(true, "Installed"), (false, "Not installed")] {
        let is_named = |targets: &[Target]| {
            !targets.contains(&Target::QuestionsOnly) && targets.contains(&Target::NotInstalled) != is_installed
        };
        let names: Vec<&str> = apps.iter().filter(|(_, targets)| is_named(targets)).map(|(name, _)| *name).collect();
        if !names.is_empty() {
            lines.push(format!("{text} for {}.", name_list(&names)));
        }
    }
    if has(Target::QuestionsOnly) {
        lines.push("Claude Code has a questions-only hook.".to_owned());
    }
    Current::new(state, lines.join(" "))
}

/// The rows of `asb agent <hook> status --json` without the folders that the app never used.
fn hook_targets(hook: Hook, context: &FeatureContext) -> io::Result<Vec<Value>> {
    let (output, message) = (RefCell::new(String::new()), RefCell::new(String::new()));
    let log = |line: &str| *output.borrow_mut() = line.to_owned();
    let error = |line: &str| *message.borrow_mut() = line.to_owned();
    if context.run_hook(hook, &["status", "--json"], &log, &error)? != 0 {
        let message = message.take();
        return Err(io::Error::other(if message.is_empty() { "Cannot check the hook.".to_owned() } else { message }));
    }
    let mut status = js::parse(&output.take()).map_err(io::Error::other)?;
    let Value::Array(mut targets) = status["targets"].take() else { return Ok(Vec::new()) };
    targets.retain(|target| target["state"] != "not found");
    Ok(targets)
}

fn bridge_state(bridge: BridgeState) -> Current {
    let is_there = |state: SkillState| Target::from(matches!(state, SkillState::Ok | SkillState::Modified));
    let mut apps = Vec::new();
    if !bridge.codex.is_empty() {
        apps.push(("Codex", bridge.codex.iter().map(|codex| codex.is_installed.into()).collect()));
    }
    apps.extend(bridge.claude.iter().map(|claude| ("Claude Code", vec![is_there(claude.skill)])));
    apps.extend(bridge.opencode.iter().map(|opencode| ("OpenCode", vec![is_there(opencode.plugin)])));
    let current = if apps.is_empty() {
        Current::new(State::Unavailable, "ASB did not find Codex, Claude Code, or OpenCode.")
    } else {
        installation(&apps)
    };
    Current { found: Found::Bridge(bridge), ..current }
}

fn phone_state(context: &FeatureContext) -> io::Result<Current> {
    let phone = settings(&phone_settings_path(context.env, context.platform, context.phone_home()));
    let phone = phone.as_ref().filter(|phone| phone.get("enabled") == Some(&Lossless::Bool(true)));
    let mut addresses = Vec::new();
    for address in items(phone.and_then(|phone| phone.get("bindAddresses"))) {
        let address = address.to_value();
        let address = js::try_string_of(&address).map_err(|error| io::Error::other(error.to_string()))?;
        if !is_ipv4(&address) {
            addresses.clear();
            break;
        }
        addresses.push(address.into_owned());
    }
    Ok(if addresses.is_empty() {
        Current::new(State::Off, "Phones and other machines cannot reach ASB.")
    } else {
        Current::new(State::On, format!("On for {}.", addresses.join(", ")))
    })
}

fn phone_answers_state(context: &FeatureContext) -> io::Result<Current> {
    let (mut apps, mut hooks) = (Vec::new(), Vec::new());
    for (name, hook) in [("Claude Code", Hook::Claude), ("Codex", Hook::Codex)] {
        let targets = hook_targets(hook, context)?;
        if targets.is_empty() {
            continue;
        }
        hooks.push(hook);
        let target = |target: &Value| match target["state"].as_str() {
            Some(QUESTIONS_ONLY) => Target::QuestionsOnly,
            state => (state == Some("installed")).into(),
        };
        apps.push((name, targets.iter().map(target).collect()));
    }
    if hooks.is_empty() {
        return Ok(Current::new(State::Unavailable, "ASB did not find Claude Code or Codex."));
    }
    Ok(Current { found: Found::Hooks { hooks, registered: None }, ..installation(&apps) })
}

fn agy_state(context: &FeatureContext, is_registered: impl FnOnce() -> io::Result<bool>) -> io::Result<Current> {
    let file = agy_hooks_file(&agy_home(context.env, context.platform)?);
    if !is_folder(path::dirname(path::dirname(&file))) {
        return Ok(Current::new(State::Unavailable, "agy has not run for this user."));
    }
    let targets = hook_targets(Hook::Agy, context)?;
    let hook = targets.iter().find(|target| target["kind"] == "hooks");
    let hook = hook.and_then(|target| target["state"].as_str()).unwrap_or_default();
    let registered = if context.platform == Platform::Linux { Some(is_registered()?) } else { None };
    let state = match (hook, registered) {
        ("installed", None | Some(true)) => State::On,
        ("not installed", None | Some(false)) => State::Off,
        _ => State::Partial,
    };
    let bridge = registered.map_or_else(String::new, |is_registered| {
        format!(" ASB Bridge is {}registered.", if is_registered { "" } else { "not " })
    });
    Ok(Current {
        state,
        detail: format!("The agy hook is {hook}.{bridge}"),
        found: Found::Hooks { hooks: vec![Hook::Agy], registered },
    })
}

fn pi_state(pi: PiState) -> Current {
    if !pi.is_detected {
        return Current::new(State::Unavailable, "Pi is not installed.");
    }
    let (state, words) = match pi.extension {
        "current" => (State::On, "is installed"),
        "missing" => (State::Off, "is not installed"),
        "old" => (State::Partial, "is out of date"),
        _ => (State::Partial, "folder was changed. ASB does not change it"),
    };
    Current { found: Found::Pi(pi), ..Current::new(state, format!("The ASB Pi extension {words}.")) }
}

fn panel_state(context: &FeatureContext) -> Current {
    let FeatureContext { panel, run, platform, .. } = *context;
    if platform != Platform::Linux || (panel.gnome_shell_major)(run) < 45.0 {
        return Current::new(State::Unavailable, "Needs GNOME Shell 45 or later.");
    }
    let list = (panel.enabled_extensions)(run);
    let is_on = list.as_ref().is_some_and(|list| list.iter().any(|name| name == panel.uuid));
    Current {
        state: if is_on { State::On } else { State::Off },
        detail: "Shows the sessions that need you in the GNOME top bar.".to_owned(),
        found: Found::Panel { is_unreadable: list.is_none() },
    }
}

/// Read only: a load of the group would move an invalid file, and a list must change nothing.
fn group_state(context: &FeatureContext) -> io::Result<Current> {
    let group = settings(&group_path(context.env, Platform::CURRENT, context.phone_home()));
    let Some(group) = group.filter(|group| js::truthy(&group.to_value())) else {
        return Ok(Current::new(State::Off, "Not in a group."));
    };
    let group = Group::read(&group, true, valid_peer_address);
    let group = group.map_err(|_| io::Error::other("Cannot convert object to primitive value"))?;
    Ok(match group.map(|group| group.active_members().count()) {
        None => Current::new(State::Off, "group.json is not valid."),
        Some(1) => Current::new(State::On, "1 machine."),
        Some(count) => Current::new(State::On, format!("{count} machines.")),
    })
}

fn connector_state(context: &FeatureContext) -> Current {
    let config = settings(&connector_path(context.env, context.platform, context.home));
    let field = |name: &str| config.as_ref().and_then(|config| config.get(name));
    let count = match (field("schema"), field("connectors")) {
        (Some(Lossless::Number(2.0)), Some(Lossless::Object(connectors))) => connectors.len(),
        (Some(Lossless::Number(1.0)), _) => usize::from(field("deviceId").is_some_and(|id| js::truthy(&id.to_value()))),
        _ => 0,
    };
    match count {
        0 => Current::new(State::Off, "No accounts paired."),
        1 => Current::new(State::On, "1 account paired."),
        count => Current::new(State::On, format!("{count} accounts paired.")),
    }
}

fn feature_state(id: FeatureId, context: &FeatureContext) -> io::Result<Current> {
    match id {
        FeatureId::Bridge => Ok(bridge_state(context.bridge.status()?)),
        FeatureId::Phone => phone_state(context),
        FeatureId::PhoneAnswers => phone_answers_state(context),
        FeatureId::AgySessions => agy_state(context, || context.bridge.is_agy_registered()),
        FeatureId::PiSessions => Ok(pi_state(context.bridge.pi()?)),
        FeatureId::Panel => Ok(panel_state(context)),
        FeatureId::Group => group_state(context),
        FeatureId::Connector => Ok(connector_state(context)),
    }
}

#[derive(Clone, Debug)]
pub struct FeatureRow {
    pub feature: &'static Feature,
    pub state: State,
    pub detail: String,
}

/// The rows in the order of the table. It reads the state of ASB Bridge one time for all of them.
pub fn list_features(context: &FeatureContext) -> Vec<FeatureRow> {
    let bridge = context.bridge.status();
    // Its text does not show.
    let bridge = || bridge.as_ref().map_err(|error| io::Error::other(error.to_string()));
    let row = |feature: &'static Feature| {
        let current = match feature.id {
            FeatureId::Bridge => bridge().map(|bridge| bridge_state(bridge.clone())),
            FeatureId::AgySessions => agy_state(context, || Ok(bridge()?.is_agy_registered)),
            FeatureId::PiSessions => bridge().map(|bridge| pi_state(bridge.pi.clone())),
            id => feature_state(id, context),
        };
        let current =
            current.unwrap_or_else(|_| Current::new(State::Unavailable, format!("Cannot check {}.", feature.name)));
        FeatureRow { feature, state: current.state, detail: current.detail }
    };
    FEATURES.iter().map(row).collect()
}

/// How another machine of the group lets this one join.
pub fn group_hint(platform: Platform) -> &'static str {
    if platform.is_windows() {
        "On a machine in the group: asb group invite. Here: asb group join --name <name>, then paste the link."
    } else {
        "On a machine in the group: asb group invite. Here: asb group join '<link>' --name <name>."
    }
}

/// The lines of a change: they show at once, and they are the detail of the result.
struct Lines<'a> {
    lines: RefCell<Vec<String>>,
    print: &'a dyn Fn(&str),
}

impl<'a> Lines<'a> {
    fn new(print: &'a dyn Fn(&str)) -> Self {
        Self { lines: RefCell::default(), print }
    }

    fn log(&self, text: &str) {
        self.lines.borrow_mut().extend(text.split('\n').map(str::to_owned));
        (self.print)(text);
    }

    fn joined(self) -> String {
        self.lines.into_inner().join(" ")
    }
}

async fn change(
    id: FeatureId,
    action: Action,
    context: &FeatureContext<'_>,
    phone: &PhoneSetup<'_>,
) -> io::Result<Change> {
    match id {
        FeatureId::Phone => {
            // A `phone.json` that cannot be checked stops the change before the first request.
            phone_state(context)?;
            change_phone(action, context, phone).await
        }
        id => change_now(id, action, context, None),
    }
}

async fn change_phone(action: Action, context: &FeatureContext<'_>, phone: &PhoneSetup<'_>) -> io::Result<Change> {
    let lines = Lines::new(context.print);
    let log = |line: &str| lines.log(line);
    if action == Action::Add {
        enable_phone(phone, context, &log).await?;
        let detail = if context.is_json { lines.joined() } else { "Phone access is on.".to_owned() };
        return Ok(Change::new(Outcome::Done, detail));
    }
    let FeatureContext { env, platform, home, .. } = *context;
    let options = GroupOptions { env, home, platform, write: &|_| {}, print: &log, print_error: &log };
    if group_main(&["network", "disable"], &options, &mut io::empty()).await != 0 {
        return Ok(Change::new(Outcome::Failed, lines.joined()));
    }
    Ok(Change::new(Outcome::Done, "Phone access is off. Paired phones are kept."))
}

/// Every change that asks no engine. `current` is the state when the caller already read it.
fn change_now(id: FeatureId, action: Action, context: &FeatureContext, current: Option<Current>) -> io::Result<Change> {
    let is_add = action == Action::Add;
    let manual = match (id, action) {
        (FeatureId::Group, Action::Add) => Some(group_hint(context.platform)),
        (FeatureId::Group, Action::Remove) => Some("To leave the group, run: asb group leave."),
        (FeatureId::Connector, Action::Add) => {
            Some("Open Preferences > AI accounts, or run: asb connector pair --title <title>.")
        }
        (FeatureId::Connector, Action::Remove) => {
            Some("To remove an account, run: asb connector unpair --name <label>.")
        }
        _ => None,
    };
    if let Some(detail) = manual {
        return Ok(Change::new(Outcome::Manual, detail));
    }
    let Current { state, detail, found } = current.map_or_else(|| feature_state(id, context), Ok)?;
    if state == State::Unavailable {
        return Ok(Change::new(Outcome::Unavailable, detail));
    }
    match found {
        Found::Bridge(bridge) if is_add => Ok(add_bridge(&bridge, context)),
        Found::Bridge(bridge) => remove_bridge(&bridge, context),
        Found::Hooks { hooks, registered } => change_hooks(id, action, &hooks, registered, context),
        Found::Pi(pi) => change_pi(action, state, detail, pi, context),
        Found::Panel { .. } if is_add => add_panel(state, detail, context),
        Found::Panel { is_unreadable } => Ok(if state == State::Off && !is_unreadable {
            Change::new(Outcome::Unchanged, detail)
        } else if (context.panel.disable)(context.run) {
            Change::new(Outcome::Done, "The top bar is off.")
        } else {
            Change::new(Outcome::Failed, "Turn off ASB in the Extensions app.")
        }),
        Found::Nothing => Ok(Change::new(Outcome::Unchanged, detail)),
    }
}

fn change_pi(
    action: Action,
    state: State,
    detail: String,
    pi: PiState,
    context: &FeatureContext,
) -> io::Result<Change> {
    if action == Action::Remove {
        if state == State::Off {
            return Ok(Change::new(Outcome::Unchanged, detail));
        }
        context.bridge.uninstall_pi()?;
        return Ok(Change::new(Outcome::Done, "Removed. Running Pi sessions keep it until they end."));
    }
    if state == State::On {
        return Ok(Change { folder: Some(pi.directory), ..Change::new(Outcome::Unchanged, detail) });
    }
    let installed = context.bridge.install_pi()?;
    let change = if installed.is_changed {
        Change::new(Outcome::Done, "Start new Pi sessions to use it.")
    } else {
        Change::new(Outcome::Unchanged, detail)
    };
    Ok(Change { folder: Some(installed.directory), ..change })
}

fn add_bridge(bridge: &BridgeState, context: &FeatureContext) -> Change {
    let lines = Lines::new(context.print);
    let result = setup_bridge(bridge, context.bridge, &|line| lines.log(line));
    let (outcome, words) = match (result.has_failure, result.has_install) {
        (true, _) => (Outcome::Failed, "Some apps are not set up."),
        (false, true) => (Outcome::Done, "Installed."),
        (false, false) => (Outcome::Unchanged, "Already installed."),
    };
    Change::new(outcome, if context.is_json { lines.joined() } else { words.to_owned() })
}

fn remove_bridge(bridge: &BridgeState, context: &FeatureContext) -> io::Result<Change> {
    let removed = context.bridge.uninstall_apps(bridge)?;
    let warning = |result: &CodexResult| match result {
        CodexResult::Skipped { home, warning } => Some(format!("Warning: {home}: {warning}")),
        _ => None,
    };
    let mut warnings: Vec<String> = removed.codex.iter().filter_map(warning).collect();
    let outcome = if warnings.is_empty() { Outcome::Done } else { Outcome::Failed };
    if removed.has_opencode {
        warnings.push("Restart OpenCode to unload the ASB Bridge plugin.".to_owned());
    }
    Ok(Change::new(outcome, if warnings.is_empty() { "Removed.".to_owned() } else { warnings.join(" ") }))
}

/// A line of a hook command that says no change: its last word, alone or after a colon.
fn is_unchanged(line: &str) -> bool {
    ["unchanged", "not installed", "not found", "other", "no agy"]
        .iter()
        .filter_map(|word| line.strip_suffix(word))
        .any(|start| start.is_empty() || start.ends_with(": "))
}

fn change_hooks(
    id: FeatureId,
    action: Action,
    hooks: &[Hook],
    registered: Option<bool>,
    context: &FeatureContext,
) -> io::Result<Change> {
    let is_add = action == Action::Add;
    let lines = Lines::new(context.print);
    let log = |line: &str| lines.log(line);
    let mut has_failure = false;
    for hook in hooks {
        let code = context.run_hook(*hook, &[if is_add { "install" } else { "remove" }], &log, &log)?;
        has_failure |= code != 0;
    }
    if registered.is_some_and(|is_registered| is_registered != is_add) && !(is_add && has_failure) {
        if is_add { context.bridge.install_agy() } else { context.bridge.uninstall_agy() }?;
        log(&format!("agy Bridge: {}", if is_add { "registered" } else { "removed" }));
    }
    let has_change = lines.lines.borrow().iter().any(|line| !is_unchanged(line));
    let mut detail = lines.joined();
    if is_add && has_change && !has_failure {
        let apps = if id == FeatureId::AgySessions { "agy" } else { "Claude Code and Codex" };
        detail += &format!(" Start new {apps} sessions to use it.");
    }
    let outcome = match (has_failure, has_change) {
        (true, _) => Outcome::Failed,
        (false, true) => Outcome::Done,
        (false, false) => Outcome::Unchanged,
    };
    Ok(Change::new(outcome, detail))
}

#[cfg(unix)]
fn link(target: &str, link: &str) -> io::Result<()> {
    uninterrupted(|| std::os::unix::fs::symlink(target, link)).with_paths("symlink", target, link)
}

/// Only Linux has the top bar.
#[cfg(not(unix))]
fn link(_target: &str, _link: &str) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

fn add_panel(state: State, detail: String, context: &FeatureContext) -> io::Result<Change> {
    let relative = path::join(&["gnome-shell", "extensions", context.panel.uuid]);
    let data = match (env_text(context.env, "XDG_DATA_HOME"), context.env.get("HOME")) {
        ("", Some(home)) => path::join(&[home, ".local", "share"]),
        ("", None) => {
            return Err(io::Error::other(r#"The "path" argument must be of type string. Received undefined"#));
        }
        (data, _) => data.to_owned(),
    };
    let places = [&*data, "/usr/share", "/usr/local/share"].map(|folder| path::join(&[folder, &relative]));
    let extension = &places[0];
    let mut is_linked = false;
    if !places.iter().any(|place| uninterrupted(|| fs::metadata(place)).is_ok()) {
        create_dir(path::dirname(extension), 0o777)?;
        match link(&path::join(&[context.root, "gnome-shell"]), extension) {
            Err(error) if error_code(&error) != "EEXIST" => return Err(error),
            result => is_linked = result.is_ok(),
        }
    }
    Ok(if !(context.panel.enable)(context.run) {
        Change::new(Outcome::Failed, "Turn on ASB in the Extensions app.")
    } else if !is_linked && state == State::On {
        Change::new(Outcome::Unchanged, detail)
    } else {
        Change::new(
            Outcome::Done,
            "Restart GNOME Shell to show it: on X11, press Alt+F2, type r, and press Enter. On Wayland, log out and log in again.",
        )
    })
}

/// The IDs that `features.json` keeps off, also the ones that this version does not know.
fn remembered_off(context: &FeatureContext) -> io::Result<IndexSet<String>> {
    let file = context.features_file;
    let content = uninterrupted(|| fs::symlink_metadata(file)).and_then(|info| {
        if info.is_file() { read_text(file) } else { Err(io::Error::other("The path is not a file.")) }
    });
    if content.as_ref().is_err_and(|error| error_code(error) == "ENOENT") {
        return Ok(IndexSet::new());
    }
    let data =
        content.ok().and_then(|content| js::parse(&content).ok()).filter(|data| data["version"].as_f64() == Some(1.0));
    let is_id = |id: &str| {
        id.split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()))
    };
    let id = |id: &Value| id.as_str().filter(|id| is_id(id)).map(str::to_owned);
    let off = data.as_ref().and_then(|data| data["off"].as_array()?.iter().map(id).collect());
    off.ok_or_else(|| {
        io::Error::other("Cannot read features.json. Check the file before you change the default features.")
    })
}

/// The default features that the user did not turn off.
pub fn default_features(context: &FeatureContext) -> Vec<&'static Feature> {
    match remembered_off(context) {
        Ok(off) => FEATURES.iter().filter(|feature| feature.found.is_some() && !off.contains(feature.word)).collect(),
        Err(error) => {
            (context.print)(&format!("Warning: {error}"));
            Vec::new()
        }
    }
}

/// `is_update`: an install or update of the package (not `asb setup`); it names the folder of a new Pi extension once.
pub fn add_default_features(
    context: &FeatureContext,
    selected: &[&'static Feature],
    is_update: bool,
) -> io::Result<()> {
    if context.uid == Some(0) {
        (context.print)("Skipped default features: running as root. Run asb setup --yes as your user to add them.");
        return Ok(());
    }
    refresh_mcode_hook(context)?;
    for feature in default_features(context) {
        if selected.iter().any(|other| other.id == feature.id) {
            continue;
        }
        if let Err(error) = add_default_feature(feature, context, is_update) {
            (context.print)(&format!("Warning: {}: {error}", feature.name));
        }
    }
    Ok(())
}

fn add_default_feature(feature: &Feature, context: &FeatureContext, is_update: bool) -> io::Result<()> {
    let Feature { id, name, word, .. } = *feature;
    let current = feature_state(id, context)?;
    let state = current.state;
    if !matches!(state, State::Off | State::Partial) {
        return Ok(());
    }
    let quiet = FeatureContext { print: &|_| {}, ..*context };
    let Change { outcome, detail, folder } = change_now(id, Action::Add, &quiet, Some(current))?;
    if outcome == Outcome::Failed {
        return Err(io::Error::other(detail));
    }
    if !(is_update && id == FeatureId::PiSessions) {
        let found = feature.found.unwrap_or(word);
        (context.print)(&format!("Turned on: {name} ({found} found). To turn it off: asb features remove {word}."));
    } else if state == State::Off && outcome == Outcome::Done {
        let folder = folder.unwrap_or_default();
        (context.print)(&format!(
            "ASB added its Pi extension to {folder}. To turn it off: asb features remove pi-sessions"
        ));
    }
    Ok(())
}

/// An ASB mcode hook that is not current (an older ASB wrote no `"enabled": true`, so mcode ran none of it) is installed again.
/// A user without the ASB mcode hook gets no change. A top-level `enabled: false` is the user's choice (true also turns on their
/// other hooks in the file), so only the explicit install command changes it.
fn refresh_mcode_hook(context: &FeatureContext) -> io::Result<()> {
    let file = mcode_hooks_file(&mcode_data_dir(context.env, context.home)?);
    if mcode_hook_status(&file, "", context.platform) != CHANGED {
        return Ok(());
    }
    // The file can change after the check: only a read error is no error here.
    if let Ok(content) = read_text(&file)
        && js::parse(&content).map_err(io::Error::other)?["enabled"] == json!(false)
    {
        (context.print)(
            "The mcode hooks file has enabled: false, so mcode runs no ASB hook. Run: asb agent mcode-hook install",
        );
        return Ok(());
    }
    let code = context.run_hook(Hook::Mcode, &["install"], &|_| {}, &|_| {})?;
    (context.print)(if code == 0 {
        "Updated the ASB mcode hook. Start new mcode sessions to use it."
    } else {
        "Warning: ASB could not update its mcode hook. Run: asb agent mcode-hook install"
    });
    Ok(())
}

/// Remembers the choice for a default feature, before its change: it stays also when the change fails.
fn remember(feature: &Feature, action: Action, context: &FeatureContext) -> io::Result<()> {
    if feature.found.is_none() {
        return Ok(());
    }
    let mut off = remembered_off(context)?;
    let is_changed = match action {
        Action::Remove => off.insert(feature.word.to_owned()),
        Action::Add => off.shift_remove(feature.word),
    };
    if is_changed {
        let off: Vec<_> = off.into_iter().collect();
        write_private_json(context.features_file, &json!({ "version": 1, "off": off }), context.platform)?;
    }
    Ok(())
}

/// Changes the features one after the other. An error is a result, and the next one still runs.
pub async fn change_features(
    selected: &[&'static Feature],
    action: Action,
    context: &FeatureContext<'_>,
    phone: &PhoneSetup<'_>,
) -> Vec<(&'static Feature, Change)> {
    let mut results = Vec::new();
    for feature in selected {
        let result = match remember(feature, action, context) {
            Ok(()) => change(feature.id, action, context, phone).await,
            Err(error) => Err(error),
        };
        let result = result.unwrap_or_else(|error| Change::new(Outcome::Failed, error.to_string()));
        (context.print)(&format!("{}: {}", feature.name, result.detail));
        results.push((*feature, result));
    }
    results
}

fn row_json(row: &FeatureRow) -> Lossless {
    let Feature { word, name, page, has_switch, .. } = *row.feature;
    object([
        ("id", text(word)),
        ("name", text(name)),
        ("page", page.map_or(Lossless::Null, text)),
        ("switch", Lossless::Bool(has_switch)),
        ("state", text(row.state.as_str())),
        ("detail", text(&row.detail)),
    ])
}

fn result_json((feature, change): &(&Feature, Change)) -> Lossless {
    let folder = change.folder.as_deref().map(|folder| ("folder", text(folder)));
    let fields =
        [("id", text(feature.word)), ("result", text(change.outcome.as_str())), ("detail", text(&change.detail))];
    object(fields.into_iter().chain(folder))
}

/// `main(args, options)` of `scripts/asb-features.mjs`: the exit code. It needs a `LocalSet`.
pub async fn main(args: &[&str], context: &FeatureContext<'_>) -> i32 {
    let (is_json, words) = match args {
        [words @ .., "--json"] => (true, words),
        words => (false, words),
    };
    let print_json = |name: &str, rows: Vec<Lossless>| {
        (context.print)(&js::stringify_lossless(&object([(name, Lossless::Array(rows))])));
    };
    let (action, words) = match words {
        [] | ["list"] => {
            let rows = list_features(context);
            if is_json {
                print_json("features", rows.iter().map(row_json).collect());
            } else {
                for FeatureRow { feature, state, detail } in rows {
                    (context.print)(&format!("{}: {}. {detail}", feature.name, state.words()));
                }
            }
            return 0;
        }
        ["add", words @ ..] => (Action::Add, words),
        ["remove", words @ ..] => (Action::Remove, words),
        _ => (Action::Add, &[][..]),
    };
    let selected = words.iter().map(|word| Feature::of(word)).collect::<Option<Vec<_>>>();
    let Some(selected) = selected.filter(|selected| !selected.is_empty()) else {
        (context.print_error)(USAGE);
        return 2;
    };
    let silent: &dyn Fn(&str) = &|_| {};
    let own = FeatureContext { is_json, print: if is_json { silent } else { context.print }, ..*context };
    let results = change_features(&selected, action, &own, &PhoneSetup::default()).await;
    if is_json {
        print_json("results", results.iter().map(result_json).collect());
    }
    results.iter().any(|(_, change)| change.outcome.is_failure()).into()
}

/// The step of each install and update of the package: the default features of this PC, with the environment of the installer.
pub fn update_default_features(env: &Env) -> io::Result<()> {
    let key = if Platform::CURRENT.is_windows() { "USERPROFILE" } else { "HOME" };
    let home = env.get(key).cloned().map_or_else(home_dir, Ok)?;
    let (root, program) = (program::package_root()?.to_string_lossy(), program::own_program()?.to_string_lossy());
    with_system((env, &home, Platform::CURRENT), (&root, &program), Panel::NONE, |context| {
        add_default_features(&context, &[], true)
    })
}

/// `postinstall` of npm. `add` is `update_default_features`. The exit code is 0 whatever happens.
pub fn run_postinstall(env: &Env, add: &dyn Fn(&Env) -> io::Result<()>, warn: &dyn Fn(&str)) -> i32 {
    if env_text(env, "npm_config_global") == "true" {
        let mut env = env.clone();
        // Not the launcher of another install: the hooks start this package.
        env.insert("ASB_INSTALLED_LAUNCHER".into(), String::new());
        if let Err(error) = add(&env) {
            warn(&format!("Warning: ASB default features: {error}"));
        }
    }
    0
}
