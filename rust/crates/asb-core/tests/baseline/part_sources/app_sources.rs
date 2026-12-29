//! `test/app-sources.test.mjs`: the registry. The tests that load a board are in `asb-engine`; the ones of the opener, the server, and the watchers are in
//! later parts.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Barrier;
use std::thread;
use std::time::{Duration, Instant};

use asb_core::js::{self, Lossless, Units};
use asb_core::platform::{Env, Platform};
use asb_core::row::Row;
use asb_core::sources::{
    AppSource, AppSourceRegistry, MAX_APP_SOURCES, ProviderEntry, RegistryOptions, SourceError, app_sources_revision,
    default_app_sources, number_app_sources, source_name, validate_source_launcher,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::{at, env};

const FIXED_IDS: [&str; 4] = ["opencode", "antigravity", "pi", "mcode"];
const LAUNCHER_TEXT: &str = "#!/bin/sh\nexit 0\n";
const UNREADABLE: &str = "ASB cannot read its profile settings. The last valid profiles are still in use.";

/// A temporary home with a launcher.
struct Home {
    folder: TempDir,
    launcher: String,
}

impl Home {
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let launcher = at(&folder, ".local/bin/chatgpt-personal");
        fs::create_dir_all(at(&folder, ".local/bin")).unwrap();
        fs::write(&launcher, LAUNCHER_TEXT).unwrap();
        set_mode(&launcher, 0o755);
        Self { folder, launcher }
    }

    fn at(&self, part: &str) -> String {
        at(&self.folder, part)
    }

    fn registry_with(&self, env: &Env, discover_personal: bool) -> AppSourceRegistry {
        let options = RegistryOptions::new(self.folder.path().to_str().unwrap(), env, Platform::Linux);
        AppSourceRegistry::new(&RegistryOptions { discover_personal, ..options }).unwrap()
    }

    fn registry(&self) -> AppSourceRegistry {
        self.registry_with(&Env::new(), false)
    }

    /// The fields of a new Codex profile.
    fn source(&self, folder: &str, extra: Value) -> Value {
        let fields = json!({
            "provider": "codex", "label": format!("App {folder}"), "dataDir": self.at(folder), "launcher": self.launcher,
            "enabled": true,
        });
        with(&fields, extra)
    }

    fn personal_store(&self) {
        fs::create_dir(self.at(".codex-personal")).unwrap();
        fs::write(self.at(".codex-personal/state_5.sqlite"), "synthetic").unwrap();
    }
}

fn set_mode(file: &str, mode: u32) {
    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
}

/// `{ ...fields, ...extra }`
fn with(fields: &Value, extra: Value) -> Value {
    let mut fields = fields.clone();
    let Value::Object(extra) = extra else { panic!("{extra}") };
    fields.as_object_mut().unwrap().extend(extra);
    fields
}

/// `const { [keys], ...rest } = fields`
fn without(fields: &Value, keys: &[&str]) -> Value {
    let mut fields = fields.clone();
    for key in keys {
        fields.as_object_mut().unwrap().shift_remove(*key);
    }
    fields
}

fn json_of(sources: &[AppSource]) -> Vec<Value> {
    sources.iter().map(|source| source.to_json().to_value()).collect()
}

fn read(registry: &AppSourceRegistry) -> Vec<Value> {
    json_of(&registry.read())
}

fn by_id(sources: &[Value], id: &str) -> Value {
    sources.iter().find(|source| source["id"] == id).unwrap().clone()
}

fn update_at(registry: &AppSourceRegistry, source: Value, revision: Option<&str>) -> Result<String, SourceError> {
    registry.update(&Lossless::from(source), revision)
}

fn update(registry: &AppSourceRegistry, source: Value) -> Result<String, SourceError> {
    update_at(registry, source, None)
}

#[track_caller]
fn assert_refused(result: Result<impl std::fmt::Debug, SourceError>, status: u16, message: &str) {
    let error = result.unwrap_err();
    assert_eq!(error.status_code(), Some(status), "{error}");
    assert!(error.to_string().contains(message), "{error}");
}

fn revision_of(sources: &[Value]) -> String {
    app_sources_revision(&sources.iter().map(AppSource::from_fields).collect::<Vec<_>>())
}

fn stored(registry: &AppSourceRegistry) -> Value {
    js::parse(&fs::read_to_string(registry.config_path()).unwrap()).unwrap()
}

fn write_settings(registry: &AppSourceRegistry, sources: &[Value]) -> String {
    fs::create_dir_all(Path::new(registry.config_path()).parent().unwrap()).unwrap();
    let text = json!({ "version": 1, "sources": sources }).to_string();
    fs::write(registry.config_path(), &text).unwrap();
    text
}

fn report(registry: &AppSourceRegistry, providers: &[ProviderEntry], rows: &[Row]) -> Value {
    registry.report(providers, rows).to_value()
}

#[test]
fn source_revisions_use_normalized_settings_only_and_leave_schema_1_unchanged() {
    let home = Home::new();
    let registry = home.registry();
    let sources = read(&registry);
    let revision = revision_of(&sources);
    assert!(revision.len() == 64 && revision.bytes().all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9')));
    let reversed = |source: &Value| {
        Value::Object(
            source.as_object().unwrap().iter().rev().map(|(key, value)| (key.clone(), value.clone())).collect(),
        )
    };
    assert_eq!(revision_of(&sources.iter().map(reversed).collect::<Vec<_>>()), revision);
    let plain: Vec<Value> = sources.iter().map(|source| without(source, &["color", "showMarker"])).collect();
    assert_eq!(revision_of(&plain), revision);
    let first = report(&registry, &[], &[]);
    let mut row = Row::default();
    row.set("sourceId", "codex");
    let ready = ProviderEntry { id: "codex".into(), status: "ready", ..ProviderEntry::default() };
    let busy = report(&registry, &[ready], &[row]);
    assert_eq!(first["revision"], *revision);
    assert_eq!(busy["revision"], *revision);
    assert_ne!(first["sources"], busy["sources"]);
    assert_eq!(revision_of(busy["sources"].as_array().unwrap()), revision);
    for change in [
        json!({ "label": "Changed" }),
        json!({ "dataDir": "/synthetic/store" }),
        json!({ "launcher": "/synthetic/codex" }),
        json!({ "enabled": false }),
        json!({ "color": "#123456" }),
        json!({ "showMarker": false }),
    ] {
        assert_ne!(revision_of(&[with(&sources[0], change), sources[1].clone()]), revision);
    }
    update_at(&registry, without(&sources[0], &["builtin"]), Some(&revision)).unwrap();
    assert_eq!(app_sources_revision(&registry.read()), revision);
    let stored = stored(&registry);
    assert_eq!(stored.as_object().unwrap().keys().collect::<Vec<_>>(), ["version", "sources"]);
    assert_eq!(stored["version"], 1);
}

#[test]
fn source_names_come_from_labels_stay_unique_against_names_and_ids_and_are_reported_but_not_stored() {
    let home = Home::new();
    let registry = home.registry();
    update(&registry, home.source("work", json!({ "label": "  Work -- Profile!  " }))).unwrap();
    let sources = read(&registry);
    let work = sources.iter().find(|source| source["dataDir"] == *home.at("work")).unwrap();
    update(&registry, with(&without(work, &["builtin"]), json!({ "label": "work profile" }))).unwrap();
    assert_refused(
        update(&registry, home.source("copy", json!({ "label": "WORK profile" }))),
        400,
        "Another profile already uses the name work-profile. Choose another name.",
    );
    let codex = without(&by_id(&sources, "codex"), &["builtin"]);
    update(&registry, with(&codex, json!({ "label": "Main" }))).unwrap();
    assert_refused(
        update(&registry, home.source("copy", json!({ "label": "Codex" }))),
        400,
        "already uses the name codex.",
    );
    update(&registry, home.source("symbols", json!({ "label": "!!!" }))).unwrap();
    let report = report(&registry, &[], &[]);
    let reported = report["sources"].as_array().unwrap();
    let symbols = reported.iter().find(|source| source["label"] == "!!!").unwrap();
    let names: Vec<&Value> = reported.iter().map(|source| &source["name"]).collect();
    let expected = [
        "main",
        "claude-desktop-code",
        "opencode",
        "antigravity-cli",
        "pi",
        "minimax-code",
        "work-profile",
        symbols["id"].as_str().unwrap(),
    ];
    assert_eq!(names, expected);
    assert_eq!(source_name(&format!("{} b", "a".repeat(79)), "x"), "a".repeat(79));
    assert_eq!(report["revision"], *app_sources_revision(&registry.read()));
    assert!(stored(&registry)["sources"].as_array().unwrap().iter().all(|source| source.get("name").is_none()));
}

/// The order of two updates at the same time is a test of `asb_engine::sources`.
#[test]
fn queued_source_changes_check_the_current_revision_and_stale_edits_or_removals_preserve_saved_settings() {
    let home = Home::new();
    let registry = home.registry();
    update(&registry, home.source("second", json!({}))).unwrap();
    let sources = read(&registry);
    let revision = revision_of(&sources);
    let edit = without(sources.last().unwrap(), &["builtin"]);
    let id = edit["id"].as_str().unwrap();
    update_at(&registry, with(&edit, json!({ "label": "Saved label" })), Some(&revision)).unwrap();
    assert_refused(
        update_at(&registry, with(&edit, json!({ "color": "#123456" })), Some(&revision)),
        409,
        "Reload Profiles",
    );
    let saved = fs::read_to_string(registry.config_path()).unwrap();
    assert_refused(registry.remove(id, Some(&revision)), 409, "");
    assert_eq!(fs::read_to_string(registry.config_path()).unwrap(), saved);
    let current = app_sources_revision(&registry.read());
    let mut external = js::parse(&saved).unwrap();
    external["sources"].as_array_mut().unwrap().last_mut().unwrap()["label"] = "External label".into();
    fs::write(registry.config_path(), external.to_string()).unwrap();
    assert_refused(update_at(&registry, with(&edit, json!({ "label": "Stale label" })), Some(&current)), 409, "");
    assert_eq!(read(&registry).last().unwrap()["label"], "External label");
    registry.remove(id, Some(&app_sources_revision(&registry.read()))).unwrap();
    assert_eq!(registry.read().len(), 6);
}

#[test]
fn source_edits_validate_local_app_paths_protect_defaults_and_save_only_asb_settings_with_owner_access() {
    let home = Home::new();
    let registry = home.registry();
    fs::create_dir(home.at("second")).unwrap();
    let mut changes = vec![
        json!({ "enabled": "yes" }),
        json!({ "label": "" }),
        json!({ "label": "x".repeat(81) }),
        json!({ "label": "line\nbreak" }),
        json!({ "dataDir": "~/.codex" }),
        json!({ "dataDir": "/tmp/line\nbreak" }),
        json!({ "dataDir": format!("/{}", "a".repeat(4096)) }),
        json!({ "launcher": "" }),
        json!({ "launcher": "/bin/sh" }),
        json!({ "launcher": "/bin/echo" }),
        json!({ "launcher": format!("{}\n", home.launcher) }),
        json!({ "launcher": home.at("chatgpt-missing") }),
        json!({ "environment": {} }),
        json!({ "command": "echo" }),
        json!({ "projectsDir": home.at("") }),
        json!({ "id": "new-client-id" }),
    ];
    changes
        .extend([json!(null), json!("true"), json!(1), json!([]), json!({})].map(|flag| json!({ "showMarker": flag })));
    changes
        .extend([json!(null), json!(false), json!(8296), json!([]), json!({})].map(|color| json!({ "color": color })));
    changes.extend(
        ["", "#abc", "#8296b480", "8296b4", "#8296b4\n", " #8296b4", "red", "var(--accent)", "url(file:///tmp/color)"]
            .map(|color| json!({ "color": color })),
    );
    for change in changes {
        assert_refused(update(&registry, home.source("second", change)), 400, "");
    }
    set_mode(&home.launcher, 0o644);
    assert_refused(update(&registry, home.source("second", json!({}))), 400, "");
    set_mode(&home.launcher, 0o755);
    let shell_alias = home.at("codex-shell");
    symlink("/bin/sh", &shell_alias).unwrap();
    assert_refused(validate_source_launcher(&Units::from(&*shell_alias), Platform::CURRENT), 400, "");
    update(&registry, home.source("second", json!({ "label": "  Personal  " }))).unwrap();
    let records = read(&registry);
    let added = records.iter().find(|source| source["builtin"] == false).unwrap();
    let id = added["id"].as_str().unwrap();
    assert!(id.strip_prefix("codex-").is_some_and(|id| id.len() == 36), "{id}");
    assert_eq!(added["label"], "Personal");
    let mode_of = |file: &Path| fs::metadata(file).unwrap().permissions().mode() & 0o777;
    let config = Path::new(registry.config_path());
    assert_eq!(mode_of(config), 0o600);
    assert_eq!(mode_of(config.parent().unwrap()), 0o700);
    assert_eq!(read(&home.registry()), records);
    assert_refused(registry.remove("codex", None), 400, "");
    // An `undefined` of JavaScript is no JSON, so here `builtin` has a value.
    assert_refused(update(&registry, records[0].clone()), 400, "");
    let edit = without(&records[0], &["builtin"]);
    assert_refused(update(&registry, with(&edit, json!({ "provider": "claude-desktop-code" }))), 400, "");
    update(&registry, with(&edit, json!({ "enabled": false }))).unwrap();
    assert_eq!(read(&registry)[0]["enabled"], false);
    registry.remove(id, None).unwrap();
    assert_eq!(registry.read().len(), 6);
}

#[test]
fn the_built_in_codex_and_claude_sources_follow_an_absolute_codex_home_and_claude_config_dir_a_saved_file_keeps_its_folders()
 {
    let home = Home::new();
    let folder = home.folder.path().to_str().unwrap();
    let pick = |sources: &[AppSource]| {
        let sources = json_of(sources);
        [by_id(&sources, "codex")["dataDir"].clone(), by_id(&sources, "claude-desktop-code")["projectsDir"].clone()]
    };
    let defaults_with = |env: &Env| default_app_sources(folder, env, Platform::Linux).unwrap();
    let (codex_home, claude_home) = (home.at("codex-home"), home.at("claude-home"));
    let defaults = [json!(home.at(".codex")), json!(home.at(".claude/projects"))];
    let of_env = [json!(codex_home), json!(home.at("claude-home/projects"))];
    assert_eq!(pick(&defaults_with(&Env::new())), defaults);
    assert_eq!(pick(&defaults_with(&env(&[("CODEX_HOME", "relative"), ("CLAUDE_CONFIG_DIR", "")]))), defaults);
    let homes = env(&[("CODEX_HOME", &format!("{codex_home}/")), ("CLAUDE_CONFIG_DIR", &claude_home)]);
    assert_eq!(pick(&defaults_with(&homes)), of_env);
    // The same env gives the same paths to every registry (the engine service and the board's engine).
    let first = home.registry_with(&homes, false);
    assert_eq!(pick(&first.read()), of_env);
    // A saved file keeps the folders it has, with or without the env.
    let saved = json_of(&defaults_with(&Env::new()));
    write_settings(&first, &saved.iter().map(|source| without(source, &["color", "showMarker"])).collect::<Vec<_>>());
    assert_eq!(pick(&home.registry_with(&homes, false).read()), defaults);
}

#[test]
fn version_1_settings_without_colors_or_marker_flags_gain_defaults_without_changing_stored_settings_or_profile_ids() {
    let home = Home::new();
    let registry = home.registry();
    let mut legacy: Vec<Value> =
        read(&registry).iter().map(|source| without(source, &["color", "showMarker"])).collect();
    legacy.push(with(&home.source("personal", json!({ "id": "codex-personal" })), json!({ "builtin": false })));
    let studio = json!({ "id": "claude-studio", "provider": "claude-desktop-code", "builtin": false });
    legacy.push(home.source("studio", studio));
    let original = write_settings(&registry, &legacy);
    let migrated = read(&registry);
    assert_eq!(fs::read_to_string(registry.config_path()).unwrap(), original);
    let plain: Vec<Value> = migrated.iter().map(|source| without(source, &["color", "showMarker"])).collect();
    assert_eq!(plain, legacy);
    let number = |sources: &[Value]| {
        json_of(&number_app_sources(&sources.iter().map(AppSource::from_fields).collect::<Vec<_>>()))
    };
    let colors_of = |sources: &[Value]| {
        let mut colors: Vec<(String, String)> =
            sources.iter().map(|source| (source["id"].to_string(), source["color"].to_string())).collect();
        colors.sort();
        colors
    };
    assert!(migrated.iter().chain(&number(&legacy)).all(|source| source["showMarker"] == true));
    assert_eq!(by_id(&migrated, "codex")["color"], "#8296b4");
    assert_eq!(by_id(&migrated, "codex-personal")["color"], "#b28f80");
    assert_eq!(by_id(&migrated, "claude-desktop-code")["color"], "#a28caa");
    let colors = colors_of(&migrated);
    assert!(colors.iter().all(|(_, color)| color.starts_with("\"#") && color.len() == 9));
    assert_eq!(colors_of(&number(&legacy)), colors);
    let renamed = |source: &Value| with(source, json!({ "label": format!("Renamed {}", source["label"]) }));
    write_settings(&registry, &legacy.iter().rev().map(renamed).collect::<Vec<_>>());
    assert_eq!(colors_of(&read(&home.registry())), colors);
    assert_eq!(colors_of(&read(&registry)), colors);
    let studio = by_id(&migrated, "claude-studio");
    assert_eq!(number(&legacy[legacy.len() - 1..])[0]["color"], studio["color"]);
}

#[test]
fn profile_colors_and_dot_flags_save_and_reload_preserve_omitted_edits_and_remain_isolated_per_source() {
    let home = Home::new();
    let registry = home.registry();
    let initial = read(&registry);
    update(&registry, home.source("second", json!({ "color": "#404040", "showMarker": false }))).unwrap();
    let studio = json!({ "provider": "claude-desktop-code", "color": "#899E91" });
    update(&registry, home.source("studio", studio)).unwrap();
    let is_builtin = |source: &&Value| source["builtin"] == true;
    let added: Vec<Value> = read(&registry).into_iter().filter(|source| !is_builtin(&source)).collect();
    assert_eq!((&added[0]["color"], &added[1]["color"]), (&json!("#404040"), &json!("#899e91")));
    assert_eq!((&added[0]["showMarker"], &added[1]["showMarker"]), (&json!(false), &json!(true)));
    let edit = without(&added[0], &["builtin", "color", "showMarker"]);
    let id = edit["id"].as_str().unwrap();
    update(&registry, with(&edit, json!({ "label": "Renamed profile", "enabled": false }))).unwrap();
    let records = read(&registry);
    assert_eq!(by_id(&records, id)["color"], "#404040");
    assert_eq!(by_id(&records, id)["showMarker"], false);
    assert_eq!(read(&home.registry()), records);
    update(&registry, with(&edit, json!({ "showMarker": true }))).unwrap();
    let records = read(&registry);
    let edited = by_id(&records, id);
    assert_eq!(edited["color"], "#404040");
    assert_eq!((&edited["showMarker"], &edited["enabled"]), (&json!(true), &json!(true)));
    assert_eq!(records.iter().filter(is_builtin).cloned().collect::<Vec<_>>(), initial);
    assert_eq!(by_id(&records, added[1]["id"].as_str().unwrap())["color"], "#899e91");
    let default = without(&initial[0], &["builtin"]);
    for preset in ["#8296b4", "#b28f80", "#a28caa", "#899e91", "#000000", "#242424", "#666666", "#404040"] {
        update(&registry, with(&default, json!({ "color": preset }))).unwrap();
        assert_eq!(read(&registry)[0]["color"], preset);
    }
    let records = read(&registry);
    let mut stored = stored(&registry);
    assert_eq!(stored["version"], 1);
    assert_eq!(stored["sources"], json!(records));
    assert_eq!(read(&home.registry()), records);
    for change in [json!({ "color": "#12345g" }), json!({ "showMarker": "false" })] {
        stored["sources"][0] = with(&records[0], change);
        fs::write(registry.config_path(), stored.to_string()).unwrap();
        assert_eq!(read(&registry), records);
        assert_eq!(registry.warning(), UNREADABLE);
    }
    assert_eq!(fs::read_to_string(&home.launcher).unwrap(), LAUNCHER_TEXT);
}

#[test]
fn the_registry_rejects_the_same_real_store_and_caps_source_count_including_disabled_sources() {
    let home = Home::new();
    let registry = home.registry();
    fs::create_dir(home.at("store")).unwrap();
    fs::write(home.at("store/state_5.sqlite"), "synthetic database identity").unwrap();
    update(&registry, home.source("store", json!({}))).unwrap();
    symlink(home.at("store"), home.at("store-alias")).unwrap();
    let alias = home.source("store-alias", json!({ "enabled": false }));
    assert_refused(update(&registry, alias), 400, "already registered");
    fs::create_dir(home.at("linked")).unwrap();
    fs::hard_link(home.at("store/state_5.sqlite"), home.at("linked/state_5.sqlite")).unwrap();
    assert_refused(update(&registry, home.source("linked", json!({}))), 400, "already registered");
    // The cap counts the added profiles; the four fixed app sources (OpenCode, agy, Pi, MiniMax Code) do not count.
    let profiles = || registry.read().iter().filter(|source| !FIXED_IDS.contains(&&*source.id())).count();
    while profiles() < MAX_APP_SOURCES {
        update(&registry, home.source(&format!("missing-{}", profiles()), json!({}))).unwrap();
    }
    assert_eq!(profiles(), MAX_APP_SOURCES);
    assert_eq!(registry.read().len(), MAX_APP_SOURCES + FIXED_IDS.len());
    assert_refused(update(&registry, home.source("one-too-many", json!({}))), 400, "up to 8");
}

#[test]
fn initial_personal_discovery_ignores_an_absent_launcher_without_a_warning() {
    let home = Home::new();
    home.personal_store();
    fs::remove_file(&home.launcher).unwrap();
    let registry = home.registry_with(&Env::new(), true);
    assert_eq!(read(&registry), read(&home.registry()));
    assert_eq!(registry.warning(), "");
    assert!(!Path::new(registry.config_path()).exists());
}

/// DSH-286: a hook command reads the sources with no discovery.
#[test]
fn a_registry_with_no_discovery_never_writes_its_file() {
    let home = Home::new();
    home.personal_store();
    let registry = home.registry();
    assert_eq!((registry.read().len(), registry.read().len(), registry.warning()), (6, 6, ""));
    assert!(!Path::new(registry.config_path()).exists());
    assert_eq!(home.registry_with(&Env::new(), true).read().len(), 7);
    assert!(Path::new(registry.config_path()).exists());
}

/// DSH-265: only a new folder gets the mode of ASB, and each save gives the file its own.
#[test]
fn a_save_keeps_the_mode_of_a_folder_and_sets_the_one_of_the_file() {
    let home = Home::new();
    let registry = home.registry();
    let config = registry.config_path();
    let folder = Path::new(config).parent().unwrap().to_str().unwrap();
    fs::create_dir_all(folder).unwrap();
    set_mode(folder, 0o750);
    update(&registry, home.source("second", json!({}))).unwrap();
    set_mode(config, 0o644);
    update(&registry, home.source("third", json!({ "label": "Third" }))).unwrap();
    let modes = [folder, config].map(|file| fs::metadata(file).unwrap().permissions().mode() & 0o777);
    assert_eq!(modes, [0o750, 0o600]);
}

/// DSH-315
#[test]
fn an_edit_with_no_transcript_folder_keeps_the_earlier_one() {
    let home = Home::new();
    let registry = home.registry_with(&env(&[("CLAUDE_CONFIG_DIR", &home.at("claude-config"))]), false);
    let claude = json!({ "provider": "claude-desktop-code" });
    let own = json!({ "projectsDir": home.at("transcripts") });
    update(&registry, home.source("own", with(&claude, own.clone()))).unwrap();
    update(&registry, home.source("default", claude.clone())).unwrap();
    update(&registry, home.source("codex", json!({}))).unwrap();
    let added = || read(&registry).into_iter().filter(|source| source["builtin"] == false).collect::<Vec<_>>();
    let folders = || added().iter().map(|source| source["projectsDir"].clone()).collect::<Vec<_>>();
    let default = json!(home.at(".claude/projects"));
    assert_eq!(folders(), [own["projectsDir"].clone(), default.clone(), Value::Null]);
    for source in added() {
        update(&registry, with(&without(&source, &["builtin", "projectsDir"]), claude.clone())).unwrap();
    }
    assert_eq!(folders(), [own["projectsDir"].clone(), default.clone(), default]);
}

#[test]
fn initial_personal_discovery_warns_for_a_present_invalid_launcher() {
    let home = Home::new();
    home.personal_store();
    fs::remove_file(&home.launcher).unwrap();
    symlink(home.at("missing-chatgpt-personal"), &home.launcher).unwrap();
    let registry = home.registry_with(&Env::new(), true);
    assert_eq!(read(&registry), read(&home.registry()));
    assert_eq!(
        registry.warning(),
        "ASB could not register ChatGPT Personal. Check its local launcher and ASB settings folder."
    );
}

#[test]
fn initial_personal_discovery_needs_its_known_store_and_launcher_and_never_changes_an_existing_registry() {
    let home = Home::new();
    home.personal_store();
    let registry = home.registry_with(&Env::new(), true);
    let start = Barrier::new(2);
    let reads = std::thread::scope(|scope| {
        let read_now = || {
            start.wait();
            read(&registry)
        };
        [scope.spawn(read_now), scope.spawn(read_now)].map(|read| read.join().unwrap())
    });
    assert_eq!(reads[0], reads[1]);
    let personal = by_id(&reads[0], "codex-personal");
    assert_eq!(personal["dataDir"], *home.at(".codex-personal"));
    assert_eq!(personal["launcher"], *home.launcher);
    assert_eq!(personal["label"], "ChatGPT Personal");
    assert_eq!(personal["color"], "#b28f80");
    assert_ne!(personal["color"], by_id(&reads[0], "codex")["color"]);
    registry.remove("codex-personal", None).unwrap();
    assert_eq!(home.registry_with(&Env::new(), true).read().len(), 6);
    fs::remove_file(registry.config_path()).unwrap();
    fs::remove_file(&home.launcher).unwrap();
    assert_eq!(home.registry_with(&Env::new(), true).read().len(), 6);
    assert!(!Path::new(registry.config_path()).exists());
}

#[test]
fn invalid_settings_keep_the_last_valid_sources_and_failed_persistence_does_not_change_live_sources() {
    let home = Home::new();
    let registry = home.registry();
    update(&registry, home.source("second", json!({}))).unwrap();
    let expected = read(&registry);
    fs::write(registry.config_path(), "{bad").unwrap();
    assert_eq!(read(&registry), expected);
    assert_eq!(registry.warning(), UNREADABLE);
    fs::remove_file(registry.config_path()).unwrap();
    fs::create_dir(registry.config_path()).unwrap();
    let error = update(&registry, home.source("third", json!({}))).unwrap_err();
    assert_eq!(error.status_code(), None);
    assert_eq!(read(&registry), expected);
    assert_eq!(fs::read_to_string(&home.launcher).unwrap(), LAUNCHER_TEXT);
}

#[test]
fn settings_that_asb_cannot_use_are_kept_as_bad_before_the_next_save() {
    let home = Home::new();
    let registry = home.registry();
    update(&registry, home.source("second", json!({}))).unwrap();
    let last_id = || registry.read().last().unwrap().id();
    let bad_file = format!("{}.bad", registry.config_path());
    let broken = "{\"version\":1,\"sources\":[";
    for content in [with(&stored(&registry), json!({ "extra": true })).to_string(), broken.to_owned()] {
        fs::write(registry.config_path(), &content).unwrap();
        registry.read();
        assert_eq!(registry.warning(), UNREADABLE);
        update(&registry, home.source(&format!("third-{}", content.len()), json!({}))).unwrap();
        assert_eq!(fs::read_to_string(&bad_file).unwrap(), content);
        assert_eq!(registry.warning(), "");
        assert_eq!(stored(&registry)["sources"], json!(read(&registry)));
        registry.remove(&last_id(), None).unwrap();
    }
    registry.remove(&registry.read()[6].id(), None).unwrap();
    assert_eq!(fs::read_to_string(&bad_file).unwrap(), broken);
}

#[test]
fn claude_sources_keep_an_optional_remote_claude_setting_that_only_claude_sources_accept() {
    let home = Home::new();
    let registry = home.registry();
    let id = "claude-desktop-code";
    let edit = without(&by_id(&read(&registry), id), &["builtin"]);
    let before = app_sources_revision(&registry.read());
    for remote_claude in [json!(""), json!("Auto"), json!("remote"), json!(null), json!(true), json!(1)] {
        assert_refused(
            update(&registry, with(&edit, json!({ "remoteClaude": remote_claude }))),
            400,
            "Remote Claude sessions must be Automatic, Through ASB, or Claude Remote Control only.",
        );
    }
    fs::create_dir(home.at("codex-extra")).unwrap();
    assert_refused(update(&registry, home.source("codex-extra", json!({ "remoteClaude": "auto" }))), 400, "");
    let saved = update(&registry, with(&edit, json!({ "remoteClaude": "native" }))).unwrap();
    assert_ne!(saved, before);
    assert_eq!(by_id(&read(&registry), id)["remoteClaude"], "native");
    // An edit without the field keeps it.
    update(&registry, with(&edit, json!({ "label": "Claude edited" }))).unwrap();
    assert_eq!(by_id(&read(&registry), id)["remoteClaude"], "native");
    update(&registry, with(&edit, json!({ "remoteClaude": "bridge" }))).unwrap();
    let stored = stored(&registry);
    assert_eq!(stored["version"], 1);
    assert_eq!(by_id(stored["sources"].as_array().unwrap(), id)["remoteClaude"], "bridge");
    let report = report(&registry, &[], &[]);
    let reported = report["sources"].as_array().unwrap();
    assert_eq!(by_id(reported, id)["remoteClaude"], "bridge");
    assert_eq!(by_id(reported, "codex").get("remoteClaude"), None);
}

/// The registry half of "an extra profile without a launcher retains its rows but cannot use the default URL handler".
#[test]
fn an_extra_profile_without_a_launcher_can_be_off_but_not_on() {
    let home = Home::new();
    let registry = home.registry();
    update(&registry, home.source("second", json!({}))).unwrap();
    let mut settings = stored(&registry);
    let extra = settings["sources"].as_array_mut().unwrap().last_mut().unwrap();
    extra["launcher"] = "".into();
    let edit = without(extra, &["builtin"]);
    fs::write(registry.config_path(), settings.to_string()).unwrap();
    update(&registry, with(&edit, json!({ "enabled": false }))).unwrap();
    assert_eq!(read(&registry).last().unwrap()["enabled"], false);
    assert_refused(update(&registry, with(&edit, json!({ "enabled": true }))), 400, "own installed app launcher");
    let edit = with(&edit, json!({ "launcher": home.launcher }));
    update(&registry, edit.clone()).unwrap();
    fs::remove_file(&home.launcher).unwrap();
    update(&registry, with(&edit, json!({ "enabled": false }))).unwrap();
    assert_refused(update(&registry, with(&edit, json!({ "enabled": true }))), 400, "existing executable");
}

#[test]
fn a_saved_file_with_eight_profiles_stays_valid_and_still_gains_the_fixed_app_sources() {
    let home = Home::new();
    let registry = home.registry();
    let mut sources = read(&registry);
    sources.truncate(2);
    sources.extend((0..6).map(|index| {
        let extra = json!({ "id": format!("codex-extra-{index}"), "builtin": false });
        home.source(&format!("extra-{index}"), extra)
    }));
    write_settings(&registry, &sources);
    let full = home.registry();
    let sources = full.read();
    assert_eq!(sources.len(), MAX_APP_SOURCES + FIXED_IDS.len());
    assert_eq!(sources[MAX_APP_SOURCES..].iter().map(AppSource::id).collect::<Vec<_>>(), FIXED_IDS);
    assert_eq!(full.warning(), "");
}

#[test]
fn opencode_is_the_third_default_source_old_settings_gain_it_in_memory_and_only_the_default_can_change_its_own_fields()
{
    let home = Home::new();
    let registry = home.registry();
    let defaults = read(&registry);
    let ids: Vec<&Value> = defaults.iter().map(|source| &source["id"]).collect();
    assert_eq!(ids, ["codex", "claude-desktop-code", "opencode", "antigravity", "pi", "mcode"]);
    assert!(defaults.iter().all(|source| source["provider"] == source["id"] && source["builtin"] == true));
    let default = |id: &str, label: &str, folder: &str, color: &str| {
        json!({
            "id": id, "provider": id, "label": label, "dataDir": home.at(folder), "launcher": "", "enabled": true,
            "builtin": true, "color": color, "showMarker": true
        })
    };
    let open_code = default("opencode", "OpenCode", ".local/share/opencode", "#899e91");
    assert_eq!(defaults[2], open_code);
    assert_eq!(defaults[4], default("pi", "Pi", ".pi/agent/sessions", "#c678dd"));
    assert_eq!(defaults[5], default("mcode", "MiniMax Code", ".minimax", "#e0705a"));
    let data_dir = |name: &str, value: &str, id: &str| {
        by_id(&read(&home.registry_with(&env(&[(name, value)]), false)), id)["dataDir"].clone()
    };
    assert_eq!(data_dir("MINIMAX_DATA_DIR", "/mcode-data", "mcode"), "/mcode-data");
    assert_eq!(data_dir("PI_CODING_AGENT_SESSION_DIR", "/pi-sessions", "pi"), "/pi-sessions");
    assert_eq!(data_dir("XDG_DATA_HOME", &home.at("xdg"), "opencode"), *home.at("xdg/opencode"));

    let old = write_settings(&registry, &defaults[..2]);
    let migrated = home.registry();
    assert_eq!(read(&migrated), defaults);
    assert_eq!(migrated.warning(), "");
    assert_eq!(fs::read_to_string(registry.config_path()).unwrap(), old);
    let edit = without(&open_code, &["builtin"]);
    let change = json!({ "label": "Open Code", "color": "#404040", "showMarker": false, "enabled": false });
    update(&migrated, with(&edit, change.clone())).unwrap();
    let saved = stored(&registry)["sources"].as_array().unwrap().clone();
    assert_eq!(by_id(&saved, "opencode"), with(&open_code, change));

    let refused = |change: Value, message: &str| {
        assert_refused(update(&migrated, with(&edit, change)), 400, message);
    };
    refused(json!({ "dataDir": home.at("other") }), "The OpenCode data folder cannot change.");
    refused(json!({ "launcher": home.launcher }), "The OpenCode profile takes no launcher.");
    refused(json!({ "provider": "codex" }), "");
    let copy = home.source("opencode-copy", json!({ "provider": "opencode", "launcher": "" }));
    assert_refused(update(&migrated, copy), 400, "Only the default OpenCode profile is supported.");
    assert_refused(migrated.remove("opencode", None), 400, "");

    for change in [json!({ "provider": "codex", "dataDir": home.at("store") }), json!({ "id": "opencode-two" })] {
        let sources = [saved[0].clone(), saved[1].clone(), with(&saved[2], change)];
        write_settings(&registry, &sources);
        migrated.read();
        assert_eq!(migrated.warning(), UNREADABLE);
    }
}

/// `platform-paths.test.mjs`
#[test]
fn a_windows_launcher_must_be_an_existing_exe_file_with_an_app_name_the_execute_bit_is_not_checked() {
    let folder = TempDir::new().unwrap();
    for name in ["Claude.exe", "ChatGPT.exe", "codex.cmd", "Claude"] {
        fs::write(at(&folder, name), "").unwrap();
        set_mode(&at(&folder, name), 0o644);
    }
    let check = |launcher: &str| validate_source_launcher(&Units::from(launcher), Platform::Windows);
    for name in ["Claude.exe", "ChatGPT.exe"] {
        assert_eq!(check(&at(&folder, name)).unwrap(), Units::from(&*at(&folder, name)));
    }
    for name in ["Claude", "codex.cmd"] {
        assert_refused(check(&at(&folder, name)), 400, "Select an installed ChatGPT, Codex, or Claude launcher.");
    }
    assert_refused(check(&at(&folder, "Codex.exe")), 400, "must be an existing executable app file");
    assert_eq!(check("").unwrap(), Units::from(""));
}

/// `antigravity-data.test.mjs`. The records folder of the hook has the same path (`records_dir` in `antigravity_focus.rs`).
#[test]
fn windows_stores_agy_records_in_localappdata_as_the_engine_source_does() {
    let windows = env(&[("LOCALAPPDATA", "D:\\Local"), ("XDG_STATE_HOME", "/ignored")]);
    let sources = json_of(&default_app_sources("C:\\Users\\test", &windows, Platform::Windows).unwrap());
    assert_eq!(by_id(&sources, "antigravity")["dataDir"], "D:\\Local\\asb\\state\\agy");
}

/// `antigravity-data.test.mjs`. The row and the watch path are in `asb-engine`.
#[test]
fn antigravity_cli_is_a_default_source_with_fixed_folder_no_launcher_and_outside_the_profile_limit() {
    let home = Home::new();
    let state = env(&[("XDG_STATE_HOME", &home.at("state"))]);
    let registry = home.registry_with(&state, false);
    let sources = read(&registry);
    let agy = by_id(&sources, "antigravity");
    let wanted = json!({ "id": "antigravity", "provider": "antigravity", "label": "Antigravity CLI", "dataDir": home.at("state/asb/agy"),
        "launcher": "", "enabled": true, "builtin": true, "color": "#ae9c78", "showMarker": true });
    assert_eq!(agy, wanted);
    assert_ne!(by_id(&sources, "codex")["color"], agy["color"]);
    let edit = without(&agy, &["builtin"]);
    let refused = |source: Value, message: &str| assert_refused(update(&registry, source), 400, message);
    refused(with(&edit, json!({ "dataDir": home.at("other") })), "The Antigravity CLI data folder cannot change.");
    refused(with(&edit, json!({ "launcher": "/usr/bin/codex" })), "The Antigravity CLI profile takes no launcher.");
    let copy = with(&without(&edit, &["id"]), json!({ "dataDir": home.at("copy") }));
    refused(copy, "Only the default Antigravity CLI profile is supported.");
    assert_refused(registry.remove("antigravity", None), 400, "");
    // A file from before the support gains the source in memory, also a file with eight sources: the fixed sources do not count.
    let mut old: Vec<Value> = sources.iter().filter(|source| source["id"] != "antigravity").cloned().collect();
    let gains = |stored: &[Value]| {
        write_settings(&registry, stored);
        let migrated = home.registry_with(&state, false);
        let sources = read(&migrated);
        assert_eq!((migrated.warning(), sources.len()), ("", stored.len() + 1));
        assert_eq!(sources.last(), Some(&agy));
    };
    gains(&old);
    old.extend((1..=3).map(|number| {
        let extra = json!({ "id": format!("claude-extra-{number}"), "provider": "claude-desktop-code", "enabled": false, "builtin": false,
            "projectsDir": home.at(&format!("extra-{number}/projects")) });
        home.source(&format!("extra-{number}"), extra)
    }));
    gains(&old);
}

/// In the baseline the checks of an update can wait for a folder that does not answer, and a read goes on. Here a Codex folder with many files makes
/// the check slow: one lock over both would hold a read for almost the whole update.
#[test]
fn a_read_does_not_wait_for_the_checks_of_an_update() {
    let home = Home::new();
    let registry = home.registry();
    fs::create_dir(home.at("large")).unwrap();
    for number in 0..20_000 {
        fs::write(home.at(&format!("large/{number}")), "").unwrap();
    }
    update(&registry, home.source("large", json!({}))).unwrap();
    let revision = app_sources_revision(&registry.read());
    // More than one attempt, because a busy PC can also stop a read for some time.
    let has_free_reads = (0..5).any(|number| {
        let (longest_read, update_time) = thread::scope(|scope| {
            let saving = scope.spawn(|| {
                let start = Instant::now();
                update(&registry, home.source(&format!("next-{number}"), json!({ "dataDir": home.at("large") })))
                    .unwrap_err();
                start.elapsed()
            });
            let mut longest = Duration::ZERO;
            while !saving.is_finished() {
                let start = Instant::now();
                registry.read();
                registry.report(&[], &[]);
                longest = longest.max(start.elapsed());
            }
            (longest, saving.join().unwrap())
        });
        println!("{longest_read:?} {update_time:?}");
        longest_read < update_time / 3
    });
    assert!(has_free_reads);
    assert_eq!(app_sources_revision(&registry.read()), revision);
}
