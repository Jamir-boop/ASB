//! The Profiles, AI accounts, and Phone editors of Preferences: the tests of the baseline, and the end of each editor and its dialogs.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use asb_board::logic::backup::{backup_next_text, backup_when, usage_export_name};
use asb_board::logic::cards::bridge::{BRIDGE_INSTALL_FAILED, BRIDGE_NONE_BODY};
use asb_board::logic::cards::source_form::{PROFILE_CONFLICT, REMOTE_CLAUDE, SOURCE_COLOR_PRESETS};
use asb_board::logic::machine_text::{MACHINE_GROUP_LOST, machine_confirm_body, machine_invite_text};
use asb_board::logic::phone_text::{group_fingerprint, home_folder, qr_matrix};
use asb_board::logic::row::Row;
use asb_board::logic::tooltip::short_home_path;
use asb_board::prefs::backup::UsageBackupEditor;
use asb_board::prefs::connector::{AIAccountsEditor, AccountRow, ConnectorAccounts};
use asb_board::prefs::features::FeaturesEditor;
use asb_board::prefs::machines::MachinesEditor;
use asb_board::prefs::phone::{PhoneEditor, draw_qr};
use asb_board::prefs::sources::{AppSourcesEditor, ProfileDialog, ProfileRow};
use asb_board::ui::helpers::{hex_color, rgba, theme_color};
use gtk::{cairo, gdk, gio, glib, pango};
use serde_json::{Value, json};

use crate::comparison::{accessible_text, show_style};
use crate::engine::Engine;
use crate::harness::{FixedClock, advance_clock, run_for, settle, wait_until};
use crate::preferences_scenes::{FakeOwner, FakePreferences, HeldEngine, clipboard_text, widgets};
use crate::window::Board;
use crate::window_scenes::{NOW, Settings, dashboard};

const MINUTE: i64 = 60_000;

fn object(value: Value) -> Row {
    let Value::Object(value) = value else { panic!("no object: {value}") };
    value
}

/// The object with other values
fn with(value: &Value, changes: Value) -> Value {
    let mut value = object(value.clone());
    value.extend(object(changes));
    value.into()
}

fn name_of(widget: &impl IsA<gtk::Widget>) -> String {
    let label = accessible_text(widget.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL);
    label.unwrap_or_default()
}

fn description_of(widget: &impl IsA<gtk::Widget>) -> String {
    accessible_text(widget.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION).unwrap_or_default()
}

pub fn all<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<T> {
    widgets(root).into_iter().filter_map(|widget| widget.downcast().ok()).collect()
}

/// The button with this label or tooltip
#[track_caller]
fn button(root: &impl IsA<gtk::Widget>, text: &str) -> gtk::Button {
    let has_text = |button: &gtk::Button| [button.label(), button.tooltip_text()].iter().flatten().any(|it| it == text);
    all::<gtk::Button>(root).into_iter().find(has_text).unwrap_or_else(|| panic!("no button {text}"))
}

fn body(request: &str) -> Value {
    serde_json::from_str(request.split_once("] ").unwrap().1).unwrap()
}

/// An editor in its window, with a made-up engine
pub struct Page {
    engine: HeldEngine,
    owner: Rc<FakeOwner>,
    preferences: Rc<FakePreferences>,
    /// GTK warns about a cursor that blinks in an entry which a save makes insensitive, also in 1.26.0.
    _settings: Settings,
}

impl Page {
    fn new(width: i32) -> Self {
        let _settings = Settings::new();
        let engine = HeldEngine::new();
        let owner = FakeOwner::new(&engine.base);
        Self { engine, owner, preferences: FakePreferences::new(width), _settings }
    }

    /// The methods and paths of the requests since the last call
    fn requests(&self) -> Vec<String> {
        self.engine.sync();
        self.engine.take_lines().iter().map(|line| line.split_once(" [").unwrap().0.to_owned()).collect()
    }

    pub fn window(&self) -> &gtk::Window {
        self.preferences.window.upcast_ref()
    }

    pub fn settle(&self) {
        self.engine.sync();
        settle(&self.preferences.window);
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.preferences.window.destroy();
    }
}

// Profiles

const SOURCES: &str = "/api/sources";
const BRIDGE: &str = "/api/bridge";
const INSTALL: &str = "/api/bridge/install";

fn revision(letter: &str) -> String {
    letter.repeat(64)
}

fn main_source(changes: Value) -> Value {
    let source = json!({ "id": "main", "provider": "codex", "label": "Main", "dataDir": "/example/main", "launcher": "/example/app", "enabled": true,
        "color": "#8296b4", "showMarker": true, "status": "ok", "sessionCount": 2 });
    with(&source, changes)
}

fn other_source(changes: Value) -> Value {
    with(&main_source(json!({ "id": "other", "label": "Other", "enabled": false })), changes)
}

pub struct Profiles {
    pub page: Page,
    editor: Rc<AppSourcesEditor>,
}

impl std::ops::Deref for Profiles {
    type Target = AppSourcesEditor;

    fn deref(&self) -> &AppSourcesEditor {
        &self.editor
    }
}

impl Profiles {
    fn new(width: i32) -> Self {
        let page = Page::new(width);
        let editor = AppSourcesEditor::new(page.owner.clone(), page.preferences.weak());
        page.preferences.show(editor.widget());
        editor.set_active(true).unwrap();
        Self { page, editor }
    }

    /// With the profiles `main` and `other`, and the dialog of `main` open
    pub fn open() -> Self {
        let editor = Self::new(900);
        editor.reply(&[main_source(json!({})), other_source(json!({}))], &json!(revision("a")));
        editor.open_row("Main");
        editor.page.requests();
        editor
    }

    /// The reply of a read, and an error for the read of ASB Bridge after it, which nobody sees
    #[track_caller]
    fn reply(&self, sources: &[Value], revision: &Value) {
        self.page.engine.reply(SOURCES, 200, &json!({ "sources": sources, "revision": revision, "maxSources": 8 }));
        self.page.engine.reply(BRIDGE, 500, &json!({}));
    }

    /// The reply of a save, which reads nothing after it
    #[track_caller]
    fn reply_saved(&self, sources: &[Value], revision: &Value) -> String {
        let reply = json!({ "changed": true, "sources": sources, "revision": revision, "maxSources": 8 });
        self.page.engine.reply(SOURCES, 200, &reply)
    }

    #[track_caller]
    fn fail(&self, path: &str, text: &str) -> String {
        self.page.engine.reply(path, 400, &json!({ "error": text }))
    }

    pub fn dialog(&self) -> &ProfileDialog {
        self.editor.dialog().unwrap()
    }

    pub fn row(&self, title: &str) -> Rc<ProfileRow> {
        self.rows().into_iter().find(|row| row.row.title() == title).unwrap()
    }

    fn open_row(&self, title: &str) {
        self.table.emit_by_name::<()>("row-activated", &[&self.row(title).row]);
        self.page.settle();
    }

    fn sources(&self) -> Vec<Value> {
        self.rows().iter().map(|row| row.source().into()).collect()
    }

    fn message(&self) -> String {
        self.message.label().into()
    }

    fn dialog_message(&self) -> String {
        self.dialog().message.label().into()
    }

    fn values(&self) -> Value {
        let dialog = self.dialog();
        json!([
            dialog.provider.selected(),
            dialog.name.text().as_str(),
            dialog.data_dir.text().as_str(),
            dialog.launcher.text().as_str(),
            dialog.projects_dir.text().as_str(),
            dialog.enabled.is_active(),
            hex_color(&dialog.source_color.rgba()),
            dialog.show_marker.is_active(),
            dialog.remote_claude.selected(),
        ])
    }

    fn edit_all_fields(&self) -> Value {
        let dialog = self.dialog();
        dialog.provider.set_selected(1);
        dialog.name.set_text("  draft \t");
        dialog.data_dir.set_text("~/draft/../exact ");
        dialog.launcher.set_text(" /draft/app ");
        dialog.projects_dir.set_text(" ~/draft/transcripts ");
        dialog.enabled.set_active(false);
        dialog.show_marker.set_active(false);
        dialog.source_color.set_rgba(&rgba("#404040"));
        dialog.remote_claude.set_selected(2);
        self.values()
    }

    fn save(&self) {
        self.dialog().save_button.emit_clicked();
    }

    fn reload(&self) {
        // The button of the page takes the text of the last action away, and asks for a new check of ASB Bridge.
        self.set_active(false).unwrap();
        self.set_active(true).unwrap();
    }

    fn has_conflict(&self) -> bool {
        self.save();
        let has_conflict = self.dialog_message() == PROFILE_CONFLICT;
        assert_eq!(has_conflict, self.page.requests().is_empty());
        has_conflict
    }
}

pub fn external_add_reuses_selection_and_keeps_every_raw_dirty_field() {
    let editor = Profiles::open();
    let row = editor.row("Main").row.clone();
    let raw = editor.edit_all_fields();
    assert!(editor.is_dirty());
    editor.observe_revision(Some(&revision("b"))).unwrap();
    assert!(editor.table.get_sensitive() && editor.dialog().form.get_sensitive());
    let updated = [
        main_source(json!({ "sessionCount": 3 })),
        other_source(json!({})),
        main_source(json!({ "id": "new", "label": "Added" })),
    ];
    editor.reply(&updated, &json!(revision("b")));
    assert_eq!(editor.sources(), updated);
    assert_eq!(editor.row("Main").row, row);
    assert_eq!(editor.values(), raw);
    assert!(editor.is_dirty());
    editor.page.requests();
    editor.observe_revision(Some(&revision("b"))).unwrap();
    assert_eq!(editor.page.requests(), [""; 0]);
    // The form starts from the new revision, so its save is no conflict.
    editor.dialog().name.set_text("Draft");
    editor.dialog().data_dir.set_text("/draft");
    editor.save();
    assert!(editor.fail(SOURCES, "Made up").contains(&format!("if-match=\"{}\"", revision("b"))));
}

pub fn remote_claude_choice_loads_clean_makes_the_form_dirty_and_is_saved() {
    let editor = Profiles::open();
    let claude =
        json!({ "id": "claude", "provider": "claude-desktop-code", "label": "Claude", "remoteClaude": "bridge" });
    editor.open_source(&object(main_source(claude))).unwrap();
    assert_eq!(editor.dialog().remote_claude.selected(), 1);
    assert!(!editor.is_dirty());
    editor.dialog().remote_claude.set_selected(2);
    assert!(editor.is_dirty());
    editor.dialog().provider.set_selected(1);
    editor.save();
    let request = editor.fail(SOURCES, "Made up");
    assert_eq!(body(&request)["source"]["remoteClaude"], "native");
}

pub fn clean_selected_source_syncs_and_get_can_finish_after_selection_changes() {
    let editor = Profiles::open();
    let row = editor.row("Main").row.clone();
    editor.reload();
    let changed = main_source(json!({ "label": "Saved elsewhere", "color": "#404040", "showMarker": false }));
    editor.reply(&[changed.clone(), other_source(json!({}))], &json!(revision("b")));
    assert_eq!(editor.row("Saved elsewhere").row, row);
    let dialog = editor.dialog();
    let shown = (dialog.name.text(), hex_color(&dialog.source_color.rgba()), dialog.show_marker.is_active());
    assert_eq!(shown, ("Saved elsewhere".into(), "#404040".into(), false));
    assert!(!editor.is_dirty());
    editor.reload();
    editor.open_row("Other");
    let other = other_source(json!({ "label": "Other updated" }));
    editor.reply(&[changed, other], &json!(revision("c")));
    assert_eq!((dialog.source_id.label(), dialog.name.text()), ("ID: other".into(), "Other updated".into()));
}

pub fn dirty_changed_or_deleted_source_keeps_old_baseline_and_blocks_overwrite() {
    for is_deleted in [false, true] {
        let editor = Profiles::open();
        let raw = editor.edit_all_fields();
        editor.reload();
        let other = other_source(json!({}));
        let changed = main_source(json!({ "label": "External edit" }));
        let updated = if is_deleted { vec![other] } else { vec![changed, other] };
        editor.reply(&updated, &json!(revision("b")));
        assert_eq!(editor.values(), raw);
        assert!(editor.is_dirty());
        assert_eq!(editor.dialog_message(), PROFILE_CONFLICT);
        assert!(PROFILE_CONFLICT.contains("Your edits are kept"));
        editor.page.requests();
        assert!(editor.has_conflict());
        editor.dialog().remove_button.emit_clicked();
        assert_eq!(editor.page.requests(), [""; 0]);
        editor.dialog().cancel_button.emit_clicked();
        editor.page.settle();
        assert!(!editor.is_dirty() && !editor.is_editing.get());
        editor.open_row(if is_deleted { "Other" } else { "External edit" });
        assert_eq!(editor.dialog().name.text(), if is_deleted { "Other" } else { "External edit" });
        assert_eq!(editor.dialog_message(), "");
    }
}

pub fn if_match_failure_keeps_edits_and_own_success_updates_baseline() {
    let editor = Profiles::open();
    let sources = editor.sources();
    editor.dialog().name.set_text("My edit");
    let raw = editor.values();
    editor.save();
    let request = editor.fail(SOURCES, "App sources changed. Refresh the source list and try again.");
    assert!(request.contains(&format!("if-match=\"{}\"", revision("a"))));
    assert_eq!(editor.values(), raw);
    assert!(editor.is_dirty());
    editor.reload();
    editor.reply(&sources, &json!(revision("b")));
    editor.save();
    let saved = [main_source(json!({ "label": "My edit" })), sources[1].clone()];
    let request = editor.reply_saved(&saved, &json!(revision("c")));
    assert!(request.contains(&format!("if-match=\"{}\"", revision("b"))));
    assert!(!editor.is_dirty() && !editor.is_editing.get());
    assert_eq!(editor.message(), "Saved.");
    let calls = editor.page.owner.calls.take();
    assert_eq!(calls.iter().filter(|call| *call == "refresh True").count(), 1);
}

pub fn revision_changes_during_a_mutation_coalesce_and_are_not_lost() {
    let editor = Profiles::open();
    let mut sources = vec![main_source(json!({ "label": "My edit" })), other_source(json!({}))];
    editor.dialog().name.set_text("My edit");
    editor.save();
    for letter in ["b", "c"] {
        editor.observe_revision(Some(&revision(letter))).unwrap();
    }
    editor.reload();
    assert_eq!(editor.page.requests(), ["POST /api/sources"]);
    editor.reply_saved(&sources, &json!(revision("b")));
    assert_eq!(editor.page.requests(), ["GET /api/sources"]);
    assert!(editor.is_loading.get());
    sources.push(main_source(json!({ "id": "added-later" })));
    editor.reply(&sources, &json!(revision("c")));
    assert_eq!((editor.report().revision, editor.rows().len()), (Some(revision("c")), 3));
    assert!(!editor.is_loading.get());
    editor.reload();
    editor.observe_revision(Some(&revision("a"))).unwrap();
    editor.page.requests();
    // The reply of the first read starts the second one.
    editor.reply(&sources, &json!(revision("c")));
    assert!(editor.page.requests().contains(&"GET /api/sources".into()));
    editor.reply(&sources, &json!(revision("a")));
    editor.page.requests();
    assert!(!editor.is_loading.get());
}

pub fn failed_revision_refresh_retries_once_on_the_next_304() {
    let editor = Profiles::open();
    let mut sources = editor.sources();
    let raw = editor.edit_all_fields();
    editor.observe_revision(Some(&revision("b"))).unwrap();
    editor.reload();
    editor.fail(SOURCES, "Cannot load app sources.");
    assert_eq!(editor.page.requests(), ["GET /api/sources"]);
    assert!(!editor.is_loading.get());
    assert_eq!(editor.values(), raw);
    assert_eq!(editor.message(), "Cannot load app sources.");
    // The board names the revision again with each reply of the list.
    editor.observe_revision(Some(&revision("b"))).unwrap();
    assert_eq!(editor.page.requests(), ["GET /api/sources"]);
    assert!(editor.is_loading.get());
    sources.push(main_source(json!({ "id": "added-later" })));
    editor.reply(&sources, &json!(revision("b")));
    assert_eq!((editor.report().revision, editor.rows().len()), (Some(revision("b")), 3));
    assert_eq!(editor.values(), raw);
    editor.page.requests();
    editor.observe_revision(Some(&revision("b"))).unwrap();
    assert_eq!(editor.page.requests(), [""; 0]);
}

pub fn legacy_and_invalid_revision_response_keeps_form_and_omits_if_match() {
    let editor = Profiles::new(900);
    let sources = [main_source(json!({})), other_source(json!({}))];
    editor.reply(&sources, &Value::Null);
    editor.open_row("Main");
    editor.dialog().name.set_text("Draft");
    for revision in [json!(null), json!(1), json!("invalid"), json!("A".repeat(64))] {
        editor.reload();
        editor.reply(&sources, &revision);
        assert_eq!(editor.report().revision, None);
        assert_eq!(editor.dialog().name.text(), "Draft");
        assert_eq!(editor.dialog_message(), "");
    }
    editor.save();
    assert!(!editor.fail(SOURCES, "Made up").contains("if-match"));
}

fn bridge(state: &str) -> Value {
    json!({ "api": 1, "machines": [{ "name": "atlas", "isSelf": true, "state": "ok", "apps": [
        { "sourceId": "main", "label": "Main", "provider": "codex", "state": state, "canInstall": true }] }] })
}

pub fn sources_get_then_bridge_and_manual_refresh_uses_refresh_query() {
    let editor = Profiles::open();
    let reply = json!({ "sources": editor.sources(), "revision": revision("a") });
    editor.reload();
    editor.page.engine.reply(SOURCES, 200, &reply);
    assert_eq!(editor.page.requests(), ["GET /api/bridge", "GET /api/sources"]);
    editor.page.engine.reply(BRIDGE, 200, &bridge("missing"));
    assert_eq!(editor.row("Main").state_label.borrow().as_ref().unwrap().label(), "Not installed");
    assert_eq!(editor.rows().len(), 2);
    editor.reload_button.emit_clicked();
    assert_eq!(editor.page.requests(), ["GET /api/sources"]);
    editor.page.engine.reply(SOURCES, 200, &reply);
    assert_eq!(editor.page.requests(), ["GET /api/bridge?refresh=1"]);
    editor.page.engine.reply("/api/bridge?refresh=1", 200, &bridge("missing"));
    assert_eq!(editor.dialog_message(), "");
}

pub fn install_body_busy_results_last_twelve_lines_and_followup_get() {
    let editor = Profiles::open();
    let lines = |numbers: std::ops::Range<i32>| numbers.map(|number| number.to_string()).collect::<Vec<_>>().join("\n");
    let failed = format!("{BRIDGE_INSTALL_FAILED}\n{}", lines(8..20));
    let engine = &editor.page.engine;
    for (state, status, result, text, is_monospace) in [
        ("missing", 200, json!({ "ok": true, "output": "ok" }), "Installed.", false),
        ("update", 200, json!({ "ok": true }), "Updated.", false),
        ("missing", 200, json!({ "ok": false, "output": lines(0..20) }), &failed, true),
        ("missing", 500, json!({ "error": "Install error." }), "Install error.", false),
    ] {
        editor.reload();
        engine.reply(SOURCES, 200, &json!({ "sources": editor.sources(), "revision": revision("a") }));
        engine.reply(BRIDGE, 200, &bridge(state));
        editor.page.requests();
        let dialog = editor.dialog();
        dialog.install_button.emit_clicked();
        assert_eq!(dialog.install_button.label().unwrap(), "Installing…");
        assert!(!dialog.install_button.get_sensitive() && !dialog.install_result.get_visible());
        dialog.install_button.emit_clicked();
        assert_eq!(editor.page.requests(), ["POST /api/bridge/install"]);
        let request = engine.reply(INSTALL, status, &result);
        assert_eq!(body(&request), json!({ "sourceId": "main" }));
        assert_eq!(dialog.install_result.label(), text);
        assert_eq!(dialog.install_result.has_css_class("monospace"), is_monospace);
        assert_ne!(dialog.install_button.label().unwrap(), "Installing…");
        assert_eq!(editor.page.requests(), ["GET /api/bridge"]);
        engine.reply(BRIDGE, 200, &bridge(state));
    }
    editor.dialog().install_button.emit_clicked();
    editor.dialog().cancel_button.emit_clicked();
    engine.reply(INSTALL, 200, &json!({ "ok": true }));
    assert_eq!(editor.message(), "Installed.");
    engine.reply(BRIDGE, 200, &bridge("missing"));
    editor.open_row("Main");
    editor.dialog().install_button.emit_clicked();
    editor.close();
    editor.page.requests();
    engine.reply(INSTALL, 200, &json!({ "ok": true }));
    assert_eq!(editor.message(), "");
    assert_eq!(editor.dialog().install_result.label(), "");
    assert_eq!(editor.page.requests(), [""; 0]);
}

/// The editor of the default profile of an app that ASB does not start: `test_only_the_default_opencode_source_is_accepted_and_its_editor_is_fixed`,
/// `test_pi_and_mcode_name_icon_order_query_and_fixed_source`, `test_only_the_default_antigravity_source_can_be_edited`, and
/// `test_antigravity_source_editor_keeps_fixed_fields_and_saves_enabled`
pub fn the_editor_of_a_fixed_app_keeps_its_fields_and_saves_enabled() {
    let not_used = "Not used: an OpenCode session opens in the OpenCode app when it is installed.";
    for (provider, label, launcher) in [
        ("opencode", "OpenCode", not_used),
        ("pi", "Pi", "Not used: ASB opens Pi sessions in kitty or Windows Terminal."),
        ("mcode", "MiniMax Code", "Not used: ASB opens MiniMax Code sessions in kitty."),
        ("antigravity", "Antigravity CLI", "Not used: ASB does not open CLI sessions."),
    ] {
        let editor = Profiles::new(900);
        let default = json!({ "id": provider, "provider": provider, "label": label, "builtin": true, "enabled": true, "launcher": "",
            "dataDir": format!("/example/{provider}"), "color": "#899e91" });
        editor.reply(&[default, main_source(json!({}))], &json!(revision("a")));
        editor.open_row(label);
        let dialog = editor.dialog();
        assert_eq!(dialog.provider_fixed_name.label(), label);
        assert_eq!(dialog.launcher_fixed.subtitle().unwrap(), launcher);
        assert!(dialog.provider_fixed.get_visible() && dialog.launcher_fixed.get_visible());
        assert!(!dialog.provider.get_visible() && !dialog.launcher.get_visible());
        assert!(!dialog.data_dir.is_editable() && !dialog.launcher.is_editable());
        assert!(!dialog.projects_dir.get_visible() && !dialog.remote_claude.get_visible());
        assert!(!dialog.remote_claude_note.get_visible() && !dialog.remove_button.get_visible());
        assert!(!button(&dialog.data_dir, "Choose session folder").get_sensitive());
        dialog.enabled.set_active(false);
        editor.save();
        let source = body(&editor.fail(SOURCES, "Made up"))["source"].clone();
        let expected = json!({ "id": provider, "provider": provider, "label": label, "dataDir": format!("/example/{provider}"), "launcher": "",
            "enabled": false, "color": "#899e91", "showMarker": true });
        assert_eq!(source, expected);
        dialog.cancel_button.emit_clicked();
        editor.page.settle();
        editor.open_row("Main");
        assert!(dialog.provider.get_visible() && !dialog.provider_fixed.get_visible());
        assert!(dialog.data_dir.is_editable() && dialog.launcher.is_editable());
    }
}

pub fn source_requests_serialize_keep_failed_form_and_refresh_after_changes() {
    let editor = Profiles::new(900);
    let builtin = json!({ "id": "codex", "provider": "codex", "label": "Codex", "enabled": true, "builtin": true, "dataDir": "/default" });
    let personal = json!({ "id": "codex-personal", "provider": "codex", "label": "Personal", "enabled": true, "builtin": false, "dataDir": "/profile",
        "launcher": "/bin/chatgpt-personal", "showMarker": false, "color": "#404040" });
    editor.reply(&[builtin.clone(), personal.clone()], &Value::Null);
    editor.open_row("Personal");
    editor.page.requests();
    let refreshes = || editor.page.owner.calls.take().iter().filter(|call| *call == "refresh True").count();
    let dialog = editor.dialog();
    editor.save();
    assert!(editor.is_loading.get() && !dialog.save_button.get_sensitive());
    editor.save();
    editor.reload();
    assert_eq!(editor.page.requests(), ["POST /api/sources"]);
    let raw = editor.values();
    let request = editor.fail(SOURCES, "This session store is already registered.");
    let source = json!({ "id": "codex-personal", "provider": "codex", "label": "Personal", "dataDir": "/profile", "launcher": "/bin/chatgpt-personal",
        "enabled": true, "color": "#404040", "showMarker": false });
    assert_eq!(body(&request), json!({ "source": source }));
    assert_eq!(editor.dialog_message(), "This session store is already registered.");
    assert_eq!(editor.values(), raw);
    assert_eq!(refreshes(), 0);
    // The read that waited for the save
    editor.reply(&[builtin.clone(), personal.clone()], &Value::Null);
    assert!(!editor.is_loading.get() && dialog.save_button.get_sensitive());
    dialog.cancel_button.emit_clicked();
    editor.page.settle();

    editor.add_button.emit_clicked();
    editor.page.settle();
    dialog.name.set_text("New");
    dialog.data_dir.set_text("/new");
    dialog.launcher.set_text("/bin/new");
    editor.save();
    let created = with(&personal, json!({ "id": "codex-new", "label": "New", "dataDir": "/new" }));
    editor.page.engine.reply(SOURCES, 200, &json!({ "changed": true, "sources": [builtin, created] }));
    assert_eq!(refreshes(), 1);
    assert_eq!(editor.message(), "Saved.");
    editor.page.requests();

    editor.open_row("Codex");
    dialog.remove_button.emit_clicked();
    assert_eq!(editor.page.requests(), [""; 0]);
    assert!(!dialog.remove_button.get_sensitive() && !dialog.provider.get_sensitive());
    dialog.cancel_button.emit_clicked();
    editor.page.settle();

    editor.open_row("New");
    dialog.remove_button.emit_clicked();
    let reply = json!({ "changed": true, "sources": [builtin], "maxSources": 1 });
    let request = editor.page.engine.reply("/api/sources/codex-new/remove", 200, &reply);
    assert!(request.starts_with("POST ") && body(&request) == json!({}));
    assert_eq!(editor.sources(), [builtin]);
    assert_eq!(refreshes(), 1);
    assert_eq!(editor.message(), "Removed.");
    assert!(!editor.add_button.get_sensitive());

    editor.reload();
    editor.close();
    editor.page.engine.reply(SOURCES, 200, &json!({ "sources": [] }));
    assert_eq!(editor.rows().len(), 1);
}

pub fn profiles_show_remote_claude_sessions_only_for_claude_and_save_the_choice() {
    let editor = Profiles::new(900);
    show_style(0);
    let window = &editor.page.preferences.window;
    assert_eq!(editor.message(), "Loading profiles…");
    assert!(!editor.bridge_header.get_visible() && editor.editor.dialog().is_none());
    let source = |id: &str, provider: &str, label: &str, changes| {
        let source = json!({ "id": id, "provider": provider, "label": label, "enabled": true, "dataDir": format!("/example/profiles/{id}"),
            "launcher": "", "color": "#8296b4", "showMarker": true, "sessionCount": 5, "status": "ok" });
        with(&source, changes)
    };
    let studio = json!({ "launcher": "/example/apps/studio.desktop", "projectsDir": "/example/transcripts", "color": "#b28f80", "sessionCount": 1,
        "status": "ready", "remoteClaude": "native" });
    let off =
        json!({ "enabled": false, "color": "#a28caa", "showMarker": false, "sessionCount": 0, "status": "disabled" });
    let sources = [
        source("codex", "codex", "Personal", json!({ "builtin": true })),
        source("studio", "claude-desktop-code", "Studio", studio),
        source("opencode", "opencode", "OpenCode", json!({ "builtin": true, "color": "#899e91", "sessionCount": 2 })),
        source("off", "codex", "Test", off),
    ];
    let reply =
        |sources: &[Value]| json!({ "changed": true, "sources": sources, "maxSources": 8, "revision": revision("a") });
    let engine = &editor.page.engine;
    engine.reply(SOURCES, 200, &reply(&sources));
    assert!(!editor.message.get_visible() && !editor.bridge_header.get_visible());
    let app = |id: &str, provider: &str, state: &str, version: Value, live: i32, can_install: bool| json!({ "sourceId": id, "label": id, "provider": provider, "state": state, "version": version, "live": live, "canInstall": can_install });
    let apps = [
        app("codex", "codex", "ready", json!("0.8.0"), 2, false),
        app("studio", "claude-desktop-code", "missing", json!(null), 0, true),
        app("opencode", "opencode", "update", json!("0.7.0"), 1, false),
    ];
    let bridge = json!({ "api": 1, "machines": [{ "machineId": "self123456", "name": "atlas", "isSelf": true, "state": "ok", "apps": apps }] });
    engine.reply(BRIDGE, 200, &bridge);
    editor.page.settle();
    assert!(editor.bridge_header.get_visible());
    let rows = editor.rows();
    let texts = |text: fn(&ProfileRow) -> glib::GString| rows.iter().map(|row| text(row)).collect::<Vec<_>>();
    assert_eq!(texts(|row| row.row.title()), ["Personal", "Studio", "OpenCode", "Test"]);
    let subtitles = ["Codex · 5 chats", "Claude Desktop Code · 1 chat", "OpenCode · 2 chats", "Codex · Off"];
    assert_eq!(texts(|row| row.row.subtitle().unwrap()), subtitles);
    let state = |row: &ProfileRow| row.state_label.borrow().clone().unwrap();
    for ((row, source), text) in rows.iter().zip(&sources).zip(["Ready", "Not installed", "Old version", "Off"]) {
        assert_eq!(state(row).label(), text);
        let color = source["color"].as_str().unwrap();
        assert_eq!(description_of(&row.row), format!("ASB Bridge: {text}. Profile color: {color}"));
    }
    let right = |widget: &gtk::Label| {
        let bounds = widget.compute_bounds(editor.widget()).unwrap();
        bounds.x() + bounds.width()
    };
    assert!((right(&editor.bridge_header) - right(&state(&rows[0]))).abs() <= 4.0);
    assert_eq!(editor.count.label(), "4 of 8 profiles");

    editor.open_row("Studio");
    let dialog = editor.dialog();
    for (entry, title) in
        [(&dialog.projects_dir, "Choose transcript folder"), (&dialog.data_dir, "Choose session folder")]
    {
        button(entry, title).emit_clicked();
        let calls = editor.page.owner.calls.take();
        assert!(calls.iter().any(|call| call.starts_with(&format!("choose folder {title} "))), "{calls:?}");
        editor.page.owner.choose(Err(glib::Error::new(gtk::DialogError::Dismissed, "Dismissed by user")));
        assert!(dialog.save_button.get_sensitive());
    }
    assert_eq!(dialog.name.delegate().and_downcast::<gtk::Text>().unwrap().max_length(), 80);
    assert_eq!(dialog.enabled.subtitle().unwrap(), "Show the chats of this profile on the board.");
    assert_eq!(dialog.bridge_row.title(), "Not installed");
    assert_eq!(dialog.bridge_row.subtitle().unwrap(), BRIDGE_NONE_BODY);
    assert_eq!(dialog.install_button.label().unwrap(), "Install");
    let description = "Choose the app profile folder with claude-code-sessions or Cache. Added profiles need an installed app launcher. An empty Transcript folder uses ~/.claude/projects.";
    assert_eq!(dialog.files_group.description().unwrap(), description);
    assert!(dialog.projects_dir.get_visible() && dialog.remote_claude.get_visible());
    assert_eq!(dialog.remote_claude.selected(), 2);
    assert_eq!(dialog.remote_claude_note.label(), REMOTE_CLAUDE[2].note);
    let top = |widget: &gtk::Widget| widget.compute_bounds(&dialog.form).unwrap().y();
    let choice_end = top(dialog.remote_claude.upcast_ref()) + dialog.remote_claude.height() as f32;
    assert!(top(dialog.remote_claude_note.upcast_ref()) >= choice_end);
    assert!(dialog.remove_button.get_visible());
    assert_eq!(dialog.color_row.subtitle().unwrap(), "#b28f80");
    assert_eq!(dialog.preset_markers.len(), SOURCE_COLOR_PRESETS.len());
    for (marker, (name, color)) in dialog.preset_markers.iter().zip(SOURCE_COLOR_PRESETS) {
        let button = marker.parent().unwrap();
        assert!(button.has_css_class("flat") && button.has_css_class("circular"));
        assert_eq!(button.tooltip_text().unwrap(), format!("{name}: {color}"));
        assert_eq!(name_of(&button), format!("Use {name} profile color"));
        assert!(marker.width() >= 14);
    }
    dialog.remote_claude.set_selected(1);
    assert_eq!(dialog.remote_claude_note.label(), REMOTE_CLAUDE[1].note);
    assert_eq!(description_of(&dialog.remote_claude), REMOTE_CLAUDE[1].note);

    dialog.name.set_text("Draft Studio");
    editor.save();
    let request = editor.fail(SOURCES, "The store is in use.");
    let saved = json!({ "id": "studio", "provider": "claude-desktop-code", "label": "Draft Studio", "dataDir": "/example/profiles/studio",
        "launcher": "/example/apps/studio.desktop", "projectsDir": "/example/transcripts", "enabled": true, "color": "#b28f80", "showMarker": true,
        "remoteClaude": "bridge" });
    assert_eq!(body(&request), json!({ "source": saved }));
    assert!(request.contains(&format!("if-match=\"{}\"", revision("a"))));
    assert!(editor.is_editing.get());
    assert_eq!(editor.dialog_message(), "The store is in use.");
    assert_eq!(dialog.name.text(), "Draft Studio");
    dialog.install_button.emit_clicked();
    engine.reply(INSTALL, 200, &json!({ "ok": true, "output": "ok" }));
    editor.page.settle();
    assert_eq!(dialog.install_result.label(), "Installed.");
    assert!(dialog.install_result.is_mapped() && dialog.remote_claude_note.is_mapped());
    assert!(top(dialog.install_result.upcast_ref()) > top(dialog.remote_claude_note.upcast_ref()));
    engine.reply(BRIDGE, 200, &bridge);

    // The page goes away with the draft and comes again.
    editor.reload();
    engine.reply(SOURCES, 200, &reply(&sources));
    engine.reply(BRIDGE, 200, &bridge);
    assert!(editor.is_editing.get());
    assert_eq!(dialog.name.text(), "Draft Studio");
    editor.save();
    let mut sources = sources;
    sources[1] = with(&sources[1], json!({ "label": "Draft Studio", "remoteClaude": "bridge" }));
    engine.reply(SOURCES, 200, &reply(&sources));
    editor.page.settle();
    assert!(!editor.is_editing.get());
    assert_eq!(editor.message(), "Saved.");
    editor.open_row("OpenCode");
    assert_eq!(dialog.bridge_row.title(), "Old version · 0.7.0 · 1 live");
    assert_eq!(dialog.bridge_row.subtitle().unwrap(), "Update, then restart OpenCode.");
    assert_eq!(dialog.files_group.description().unwrap_or_default(), "");
    assert!(editor.dialog_key(gdk::Key::Escape, gdk::ModifierType::empty()).is_stop());
    editor.page.settle();
    assert!(!editor.is_editing.get());

    // The list and every form at phone width
    window.set_default_size(420, 700);
    editor.page.settle();
    assert_eq!(window.width(), 420);
    for title in ["", "Personal", "Draft Studio", "OpenCode", "Test"] {
        if !title.is_empty() {
            editor.open_row(title);
        }
        for scroll in all::<gtk::ScrolledWindow>(window).iter().filter(|scroll| scroll.is_mapped()) {
            let place = scroll.hadjustment();
            assert!(place.upper() <= place.page_size() + 1.0, "{title}");
            for row in all::<gtk::ListBoxRow>(scroll).iter().filter(|row| row.is_mapped()) {
                let bounds = row.compute_bounds(scroll).unwrap();
                assert!(bounds.x() >= -1.0 && bounds.x() + bounds.width() <= scroll.width() as f32 + 1.0, "{title}");
            }
        }
        if !title.is_empty() {
            dialog.cancel_button.emit_clicked();
            editor.page.settle();
        }
    }
}

/// The part of `test_every_dropdown_and_profile_combo_has_no_grab` for the pages of this file
pub fn every_app_list_of_the_editors_has_no_grab() {
    let editor = Profiles::open();
    let accounts = Accounts::new(json!([account(json!({}))]), json!({}));
    let combos = [&editor.dialog().provider, &editor.dialog().remote_claude].map(|row| row.clone().upcast());
    let lists = all::<gtk::DropDown>(accounts.editor.widget()).into_iter().map(Cast::upcast);
    let choices: Vec<gtk::Widget> = combos.into_iter().chain(lists).collect();
    assert_eq!(choices.len(), 4);
    for choice in choices {
        let popovers = all::<gtk::Popover>(&choice);
        assert!(!popovers.is_empty() && popovers.iter().all(|popover| !popover.is_autohide()));
    }
}

// AI accounts

const URL: &str = "https://pc.example.net/mcp/0123456789abcdef0123456789abcdef";
const PHONE: &str = "/api/phone";

/// One account of `asb connector list --json`
fn account(changes: Value) -> Value {
    let account = json!({ "label": "work", "app": "chatgpt", "appName": "ChatGPT", "title": "Work", "message": true, "deviceId": "000000000002",
        "deviceMissing": false, "lastRequestAtMs": 0, "requestCount": 0, "lastClient": null, "clientMismatch": false });
    with(&account, changes)
}

/// What the made-up `asb connector` answers
struct Replies {
    url: Value,
    error: Option<&'static str>,
    list_error: Option<&'static str>,
    list: Value,
    /// The replies of `tunnel <name>`: an object or an error text
    tunnel: Value,
}

/// The AI accounts page with a made-up `asb connector`, after its first list
struct Accounts {
    page: Page,
    editor: Rc<AIAccountsEditor>,
    replies: RefCell<Replies>,
    calls: RefCell<Vec<Vec<String>>>,
}

impl std::ops::Deref for Accounts {
    type Target = ConnectorAccounts;

    fn deref(&self) -> &ConnectorAccounts {
        &self.editor.connectors
    }
}

impl Accounts {
    fn new(accounts: Value, changes: Value) -> Self {
        let page = Page::new(900);
        let editor = AIAccountsEditor::new(page.owner.clone(), page.preferences.weak());
        page.preferences.show(editor.widget());
        let list = json!({ "publicUrl": "https://pc.example.net", "publicUrlSource": "saved", "port": 4631, "running": true, "accounts": accounts });
        let status = json!({ "platform": "linux", "next": "sign-in", "funnel": "off" });
        let replies = Replies {
            url: URL.into(),
            error: None,
            list_error: None,
            list: with(&list, changes),
            tunnel: json!({ "status": status }),
        };
        let this = Self { page, editor, replies: replies.into(), calls: RefCell::default() };
        assert_eq!(this.public_address_row.subtitle().unwrap(), "Not set");
        this.editor.set_active(true).unwrap();
        this.serve();
        this
    }

    /// Answers each command until none waits.
    fn serve(&self) {
        while !self.page.owner.commands.borrow().is_empty() {
            let (arguments, done) = self.page.owner.commands.borrow_mut().remove(0);
            let reply = self.reply(&arguments);
            self.calls.borrow_mut().push(arguments);
            done(reply.map(object));
        }
    }

    fn reply(&self, arguments: &[String]) -> Result<Value, String> {
        let mut replies = self.replies.borrow_mut();
        let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
        match arguments[..] {
            ["list"] => replies.list_error.map_or(Ok(replies.list.clone()), |error| Err(error.into())),
            ["tunnel", name] => match &replies.tunnel[name] {
                Value::String(error) => Err(error.clone()),
                reply => Ok(reply.clone()),
            },
            _ if replies.error.is_some() => Err(replies.error.unwrap().into()),
            ["url" | "rotate" | "pair", ..] => Ok(json!({ "label": "x", "url": replies.url, "path": "/mcp/x" })),
            ["check", _, label] => {
                let steps = json!([
                    { "step": "local", "ok": true, "detail": "The connector answers on 127.0.0.1:4631 with 4 tools." },
                    { "step": "public", "ok": false, "detail": "TLS failed: certificate has expired." },
                ]);
                Ok(json!({ "accounts": [{ "label": label, "ok": false, "steps": steps }] }))
            }
            ["unpair", _, label] => {
                replies.list["accounts"].as_array_mut().unwrap().retain(|account| account["label"] != label);
                Ok(json!({ "removed": [label] }))
            }
            _ => Ok(json!({ "label": "x" })),
        }
    }

    fn set_tunnel(&self, name: &str, reply: Value) {
        self.replies.borrow_mut().tunnel[name] = reply;
    }

    fn change_status(&self, changes: Value) {
        let status = with(&self.replies.borrow().tunnel["status"], changes);
        self.set_tunnel("status", status);
    }

    fn change_list(&self, changes: Value) {
        let mut replies = self.replies.borrow_mut();
        replies.list = with(&replies.list, changes);
    }

    fn read(&self) {
        self.refresh();
        self.serve();
    }

    fn click(&self, button: &gtk::Button) {
        button.emit_clicked();
        self.serve();
    }

    fn row(&self, label: &str) -> Rc<AccountRow> {
        self.rows().into_iter().find(|row| row.label() == label).unwrap()
    }

    fn titles(&self) -> Vec<glib::GString> {
        self.rows().iter().map(|row| row.row.title()).collect()
    }

    /// The commands since the last call
    fn calls(&self) -> Vec<String> {
        self.calls.take().iter().map(|call| call.join(" ")).collect()
    }

    fn status(&self) -> (String, bool) {
        (self.status_label.label().into(), self.status_label.has_css_class("error"))
    }

    fn choice(&self, root: &impl IsA<gtk::Widget>) -> gtk::DropDown {
        all(root).remove(0)
    }
}

fn after(command: &str) -> [String; 3] {
    [command.into(), "list".into(), "tunnel status".into()]
}

/// The part of `test_connector_inbox_button_rows_prompt_and_preferences` for the page
pub fn the_accounts_show_their_waiting_messages() {
    let _clock = FixedClock::new(NOW);
    let accounts = Accounts::new(json!([account(json!({}))]), json!({}));
    let say = |waiting: i32, age: i64| {
        let inbox = object(json!({ "label": "work", "waiting": waiting, "oldestAtMs": NOW - age }));
        accounts.page.owner.inbox.replace(vec![inbox]);
        accounts.editor.update_inbox();
    };
    say(2, 12 * MINUTE);
    let row = accounts.row("work");
    assert!(row.row.subtitle().ends_with("\n2 waiting · oldest 12m"));
    assert!(row.prompt.get_visible());
    let accent = theme_color(&row.subtitle, "accent_color").unwrap();
    let attributes = row.subtitle.downcast_ref::<gtk::Label>().unwrap().attributes().unwrap().attributes();
    let color = attributes[0].downcast_ref::<pango::AttrColor>().unwrap().color();
    for (actual, expected) in
        [(color.red(), accent.red()), (color.green(), accent.green()), (color.blue(), accent.blue())]
    {
        assert!((f32::from(actual) / 65535.0 - expected.clamp(0.0, 1.0)).abs() < 1e-4);
    }
    say(1, 0);
    assert!(row.row.subtitle().ends_with("\n1 waiting · oldest now"));
    accounts.page.owner.inbox.take();
    accounts.editor.update_inbox();
    assert!(row.row.subtitle().ends_with("\nNo messages"));
    assert!(!row.prompt.get_visible());
}

pub fn ai_accounts_page_holds_the_group_with_no_title_and_lists_the_accounts() {
    let _clock = FixedClock::new(NOW);
    let used = json!({ "label": "duet-1", "app": "claude-duet", "appName": "Claude Duet", "title": "Duet 1", "lastRequestAtMs": NOW - 2 * MINUTE,
        "requestCount": 12, "lastClient": "claude-ai" });
    let waiting = json!({ "deviceId": "000000000003", "lastClient": "claude-ai", "clientMismatch": true });
    let missing = json!({ "label": "old", "app": "other", "appName": "Other", "title": "Old tool", "deviceId": "00000000ffff", "deviceMissing": true });
    let accounts =
        Accounts::new(json!([account(used), account(waiting), account(missing)]), json!({ "running": false }));
    assert_eq!(accounts.calls(), ["list", "tunnel status"]);
    let group = &accounts.group;
    assert_eq!(accounts.editor.widget().first_child().as_ref(), Some(group.upcast_ref()));
    assert!(group.next_sibling().is_none());
    let description = "Claude Duet, ChatGPT, and other AI accounts that use this PC through asb connector. Each account has its own URL.";
    assert_eq!((group.title(), group.description().unwrap()), ("".into(), description.into()));
    assert_eq!(accounts.public_address_row.subtitle().unwrap(), "https://pc.example.net (saved)");
    let service = &accounts.service_row;
    assert_eq!(service.title(), "The connector service does not run. Start it: systemctl --user start asb-connector");
    assert!(service.get_visible() && service.has_css_class("warning"));
    assert_eq!(accounts.titles(), ["Claude Duet · Duet 1", "ChatGPT · Work", "Other · Old tool"]);
    let rows = accounts.rows();
    let subtitles: Vec<_> = rows.iter().map(|row| row.row.subtitle()).collect();
    let expected = [
        "Label duet-1 · Last request 2m ago · 12 requests · claude-ai\nNo messages",
        "Label work · Waiting for the first request from Work\nRequests come from claude-ai, which is not ChatGPT. This account may use the URL of another account.\nNo messages",
        "Label old · Its device was removed. Remove this account or pair it again.\nNo messages",
    ];
    assert_eq!(subtitles, expected);
    let styles: Vec<_> =
        rows.iter().map(|row| ["warning", "error"].map(|class| row.subtitle.has_css_class(class))).collect();
    assert_eq!(styles, [[false, false], [true, false], [false, true]]);
    let mut order = vec![accounts.public_address_row.clone().upcast::<gtk::Widget>()];
    while let Some(next) = order.last().unwrap().next_sibling() {
        order.push(next);
    }
    let mut expected: Vec<gtk::Widget> = vec![
        accounts.public_address_row.clone().upcast(),
        accounts.public_address_entry.clone().upcast(),
        accounts.service_row.clone().upcast(),
        accounts.messages_row.clone().upcast(),
    ];
    expected.extend(rows.iter().map(|row| row.row.clone().upcast()));
    expected.push(accounts.add_account_row.clone().upcast());
    assert_eq!(order, expected);
    accounts.change_list(json!({ "running": true }));
    accounts.read();
    assert!(!service.get_visible());
}

pub fn connector_row_buttons_copy_test_rotate_and_remove_without_showing_the_url() {
    let accounts = Accounts::new(json!([account(json!({}))]), json!({}));
    accounts.calls();
    let row = accounts.row("work");
    let click = |text: &str| {
        let button = button(&row.row, text);
        assert_eq!(name_of(&button), format!("{text} (ChatGPT · Work)"));
        accounts.click(&button);
    };
    let only_on_the_clipboard = |expected: &str| {
        assert!(clipboard_text() == expected);
        for widget in widgets(accounts.editor.widget()) {
            for property in
                widget.list_properties().iter().filter(|property| property.value_type() == glib::Type::STRING)
            {
                let is_read = property.flags().contains(glib::ParamFlags::READABLE);
                let text = is_read.then(|| widget.property::<Option<String>>(property.name())).flatten();
                assert!(!text.unwrap_or_default().contains("0123456789abcdef"), "{}", property.name());
            }
        }
    };
    click("Copy URL");
    assert_eq!(accounts.calls(), after("url --name work"));
    assert_eq!(accounts.status().0, "URL copied.");
    only_on_the_clipboard(URL);
    // No public address: the status says so, and the clipboard keeps its text.
    accounts.replies.borrow_mut().url = Value::Null;
    click("Copy URL");
    assert_eq!(accounts.status().0, "Set a public address first.");
    only_on_the_clipboard(URL);
    accounts.calls();
    click("Test");
    assert_eq!(accounts.calls(), after("check --name work"));
    assert!(row.row.is_expanded());
    let steps = row.steps.borrow().clone();
    let titles: Vec<_> = steps.iter().map(|step| step.title()).collect();
    let expected =
        ["✓ The connector answers on 127.0.0.1:4631 with 4 tools.", "✗ TLS failed: certificate has expired."];
    assert_eq!(titles, expected);
    assert_eq!([0, 1].map(|number| steps[number].has_css_class("error")), [false, true]);
    assert!(steps.iter().all(|step| step.parent().is_some() && !step.uses_markup()));
    click("Test");
    let is_step = |row: &adw::ActionRow| row.title().starts_with(['✓', '✗']);
    assert_eq!(all::<adw::ActionRow>(&row.row).iter().filter(|row| is_step(row)).count(), 2);
    let other = URL.replace("0123", "4567");
    accounts.replies.borrow_mut().url = other.as_str().into();
    accounts.calls();
    click("Rotate URL");
    assert_eq!(accounts.calls(), after("rotate --name work"));
    assert_eq!(accounts.status().0, "New URL copied. Paste it in Work again. The old URL no longer works.");
    only_on_the_clipboard(&other);
    assert!(Rc::ptr_eq(&accounts.row("work"), &row));
    // A command that fails shows its stderr line in the status, with the error style.
    accounts.replies.borrow_mut().error = Some("asb connector: no such account");
    click("Remove");
    assert_eq!(accounts.status(), ("asb connector: no such account".into(), true));
    assert!(Rc::ptr_eq(&accounts.row("work"), &row));
    accounts.replies.borrow_mut().error = None;
    accounts.calls();
    click("Remove");
    assert_eq!(accounts.calls(), after("unpair --name work"));
    assert_eq!(accounts.status(), ("Work was removed. Its URL no longer works.".into(), false));
    assert!(accounts.rows().is_empty() && row.row.parent().is_none());
}

pub fn connector_add_account_pairs_copies_the_url_and_shows_the_setup_text_of_the_app() {
    let accounts = Accounts::new(json!([]), json!({}));
    let form = &accounts.add_account_row;
    assert_eq!(form.title(), "Add account");
    let (entry, apps, add) = (&accounts.new_account_title, accounts.choice(form), button(form, "Add"));
    assert_eq!((entry.title(), add.get_sensitive()), ("Title".into(), false));
    // Every AI account can send messages, so Add account has no switch.
    assert!(all::<adw::SwitchRow>(form).is_empty());
    let names = [name_of(entry), name_of(&apps), name_of(&add)];
    assert_eq!(names, ["Title (Add account)", "App (Add account)", "Add (Add account)"]);
    let model = apps.model().and_downcast::<gtk::StringList>().unwrap();
    let choices: Vec<_> = (0..model.n_items()).map(|place| model.string(place).unwrap()).collect();
    assert_eq!(choices, ["Claude Duet", "ChatGPT", "Other"]);
    // A title has 1 to 40 characters.
    for (text, is_valid) in [("", false), ("   ", false), ("A", true), (&"x".repeat(40), true), (&"x".repeat(50), true)]
    {
        entry.set_text(text);
        assert_eq!(add.get_sensitive(), is_valid);
    }
    assert_eq!(entry.text().len(), 40);
    let setup = [
        "URL copied. In Claude, open Settings > Connectors > Add custom connector, paste the URL, and use no sign-in.",
        "URL copied. In ChatGPT on the web, turn on Developer mode (Settings > Apps > Advanced settings), create a connector, paste the URL, and choose No authentication.",
        "URL copied. Add it as a remote MCP server (Streamable HTTP) with no sign-in.",
    ];
    accounts.calls();
    let mut copied = String::new();
    for (number, (key, text)) in ["claude-duet", "chatgpt", "other"].into_iter().zip(setup).enumerate() {
        copied = URL.replace("0123", &format!("{number}000"));
        accounts.replies.borrow_mut().url = copied.as_str().into();
        entry.set_text("  Personal  ");
        apps.set_selected(number as u32);
        form.set_expanded(true);
        accounts.click(&add);
        assert_eq!(accounts.calls(), after(&format!("pair --app {key} --title Personal")));
        assert_eq!(accounts.status().0, text);
        assert!(clipboard_text() == copied);
        // The form is ready for the next account.
        assert!(entry.text().is_empty() && !form.is_expanded() && !add.get_sensitive());
    }
    let enter = || {
        entry.emit_by_name::<()>("entry-activated", &[]);
        accounts.serve();
    };
    entry.set_text("Second");
    enter();
    assert_eq!(accounts.calls(), after("pair --app other --title Second"));
    // No public address: the status says what to do first, and the clipboard keeps its text.
    accounts.replies.borrow_mut().url = Value::Null;
    entry.set_text("Third");
    accounts.click(&add);
    assert_eq!(accounts.status().0, "Set a public address first, then use Copy URL.");
    assert!(clipboard_text() == copied);
    // An empty title sends nothing, also with the Enter key.
    accounts.calls();
    entry.set_text("");
    enter();
    assert_eq!(accounts.calls(), [""; 0]);
}

pub fn connector_rows_have_no_message_switch_the_hint_follows_phone_messages_and_rename_saves_the_title_and_app() {
    let accounts = Accounts::new(json!([account(json!({}))]), json!({}));
    assert!(all::<adw::SwitchRow>(&accounts.group).is_empty());
    let hint = &accounts.messages_row;
    let text = "AI accounts cannot send messages to sessions until \"Send messages from phones\" is on in Preferences > Phone.";
    assert_eq!(hint.title(), text);
    assert!(hint.has_css_class("warning") && !hint.uses_markup());
    // Before the phone status is read, the hint stays hidden.
    assert!(!hint.get_visible());
    for (number, can_send) in [true, false, true].into_iter().enumerate() {
        if number > 0 {
            accounts.editor.set_active(false).unwrap();
            accounts.editor.set_active(true).unwrap();
            accounts.serve();
        }
        accounts.page.engine.reply(PHONE, 200, &json!({ "devices": [], "addresses": [], "message": can_send }));
        assert_eq!(hint.get_visible(), !can_send);
    }
    let row = accounts.row("work").row.clone();
    let entry = all::<adw::EntryRow>(&row).remove(0);
    let (apps, save) = (accounts.choice(&row), button(&row, "Save"));
    assert_eq!((entry.title(), entry.text(), apps.selected()), ("Rename".into(), "Work".into(), 1));
    assert!(save.get_sensitive());
    let names = [name_of(&entry), name_of(&apps), name_of(&save)];
    assert_eq!(names, ["Rename (ChatGPT · Work)", "App (ChatGPT · Work)", "Save (ChatGPT · Work)"]);
    entry.set_text("New title");
    apps.set_selected(2);
    accounts.calls();
    accounts.click(&save);
    assert_eq!(accounts.calls(), after("rename --name work --title New title --app other"));
    assert_eq!(accounts.status().0, "Account saved.");
    entry.set_text("");
    assert!(!save.get_sensitive());
}

pub fn connector_tunnel_steps_browser_continue_and_stop() {
    let accounts = Accounts::new(json!([]), json!({}));
    assert_eq!(accounts.tunnel_row.title(), "Public address: off");
    assert!(accounts.setup_button.get_visible() && !accounts.stop_button.get_visible());
    let command = json!([["tailscale", "up", "--accept-dns=false"]]);
    accounts.set_tunnel("plan", json!({ "next": "sign-in", "text": "Join the network.", "commands": command }));
    accounts.calls();
    accounts.click(&accounts.setup_button);
    assert_eq!(accounts.calls(), after("tunnel plan"));
    assert!(accounts.plan_row.get_visible());
    assert_eq!(accounts.plan_text.label(), "Join the network.");
    assert_eq!(accounts.commands.label(), "tailscale up --accept-dns=false");
    assert!(accounts.commands.is_selectable() && accounts.commands.has_css_class("monospace"));
    accounts.click(&button(&accounts.plan_row, "Cancel"));
    assert!(!accounts.plan_row.get_visible());
    accounts.click(&accounts.setup_button);
    let url = "https://login.tailscale.com/private";
    accounts.set_tunnel("setup", json!({ "done": "sign-in", "url": url, "next": "sign-in" }));
    accounts.calls();
    accounts.page.owner.calls.take();
    accounts.click(&accounts.run_button);
    assert_eq!(accounts.calls(), after("tunnel setup"));
    let opened =
        accounts.page.owner.calls.take().into_iter().filter(|call| call.starts_with("open ")).collect::<Vec<_>>();
    assert_eq!(opened, [format!("open {url}")]);
    assert!(accounts.continue_button.get_visible());
    let text = "Finish this in the browser: Sign in to Tailscale. Then press Continue.";
    assert_eq!(accounts.plan_text.label(), text);
    assert!(all::<gtk::Label>(&accounts.group).iter().all(|label| !label.label().contains(url)));
    accounts.change_status(json!({ "next": "funnel" }));
    let command = json!([["tailscale", "funnel", "4631"]]);
    accounts.set_tunnel("plan", json!({ "next": "funnel", "text": "Start Funnel.", "commands": command }));
    accounts.click(&accounts.continue_button);
    assert_eq!(accounts.calls(), ["tunnel status", "tunnel plan", "list", "tunnel status"]);
    assert_eq!(accounts.commands.label(), "tailscale funnel 4631");
    let origin = "https://pc.example.net:8443";
    accounts.change_list(json!({ "publicUrl": origin, "publicUrlSource": "detected" }));
    accounts.set_tunnel("setup", json!({ "done": "funnel", "url": null, "next": "done", "publicUrl": origin }));
    accounts.change_status(json!({ "funnel": "on", "next": "done", "publicUrl": origin }));
    accounts.click(&accounts.run_button);
    assert_eq!(accounts.calls(), after("tunnel setup"));
    assert_eq!(accounts.status().0, format!("Public address is on: {origin}."));
    assert_eq!(accounts.public_address_row.subtitle().unwrap(), format!("{origin} (detected)"));
    assert!(!accounts.plan_row.get_visible() && !accounts.setup_button.get_visible());
    assert!(accounts.stop_button.get_visible());
    accounts.set_tunnel("stop", json!({ "stopped": true, "httpsPort": 8443 }));
    accounts.change_status(json!({ "funnel": "off", "next": "funnel" }));
    accounts.click(&accounts.stop_button);
    assert_eq!(accounts.calls(), after("tunnel stop"));
    let text = "Public address is off. The account URLs do not work from outside until you set it up again.";
    assert_eq!(accounts.status().0, text);
}

pub fn connector_tunnel_next_step_needs_a_new_click_and_stale_commands_go() {
    let accounts = Accounts::new(json!([]), json!({}));
    let plan = |next: &str, text: &str, command: &[&str]| json!({ "next": next, "text": text, "commands": [command] });
    accounts.change_status(json!({ "next": "install" }));
    accounts.set_tunnel("plan", plan("install", "Install Tailscale.", &["pkexec", "apt", "install", "tailscale"]));
    accounts.read();
    accounts.click(&accounts.setup_button);
    let cancel = button(&accounts.plan_row, "Cancel");
    for (button, name) in [
        (&accounts.setup_button, "AI accounts"),
        (&accounts.stop_button, "AI accounts"),
        (&accounts.removal_stop, "AI accounts"),
        (&accounts.run_button, "Public address"),
        (&accounts.continue_button, "Public address"),
        (&cancel, "Public address"),
    ] {
        assert_eq!(name_of(button), format!("{} ({name})", button.label().unwrap()));
        assert!(button.is_focusable());
    }
    accounts.set_tunnel("setup", json!({ "done": "install", "url": null, "next": "start" }));
    accounts.set_tunnel("plan", plan("start", "Start Tailscale.", &["pkexec", "systemctl", "start", "tailscaled"]));
    accounts.change_status(json!({ "next": "start" }));
    accounts.calls();
    accounts.click(&accounts.run_button);
    assert_eq!(accounts.calls(), ["tunnel setup", "tunnel plan", "list", "tunnel status"]);
    assert_eq!(accounts.commands.label(), "pkexec systemctl start tailscaled");
    assert!(accounts.plan_row.get_visible());
    accounts.change_status(json!({ "next": "sign-in" }));
    accounts.read();
    assert!(!accounts.plan_row.get_visible());
}

pub fn connector_tunnel_last_removal_errors_and_unsupported() {
    let accounts = Accounts::new(json!([account(json!({}))]), json!({ "port": 4645 }));
    accounts.change_status(json!({ "funnel": "on", "next": "done", "publicUrl": "https://pc.example.net" }));
    accounts.read();
    accounts.click(&button(&accounts.row("work").row, "Remove"));
    assert!(accounts.removal_stop.get_visible());
    let text = "Work was removed. Its URL no longer works. The public address is still on.";
    assert_eq!(accounts.status().0, text);
    accounts.set_tunnel("stop", "asb connector: cannot stop Funnel".into());
    accounts.click(&accounts.removal_stop);
    assert_eq!(accounts.status().0, "asb connector: cannot stop Funnel");
    accounts.set_tunnel("status", json!({ "platform": "unsupported", "next": "unsupported", "funnel": "off" }));
    accounts.read();
    let buttons = [&accounts.setup_button, &accounts.stop_button, &accounts.removal_stop];
    assert!(buttons.iter().all(|button| !button.get_visible()));
    let title = "Public address setup works on Linux only. Set up a tunnel to 4645 yourself.";
    assert_eq!(accounts.tunnel_row.title(), title);
}

pub fn connector_public_address_saves_and_clears_through_the_command() {
    let accounts = Accounts::new(json!([]), json!({ "publicUrl": null, "publicUrlSource": null }));
    let (entry, row) = (&accounts.public_address_entry, &accounts.public_address_row);
    let (save, clear) = (button(entry, "Save"), button(entry, "Clear"));
    assert_eq!((row.title(), row.subtitle().unwrap()), ("Public address".into(), "Not set".into()));
    assert!(!save.get_sensitive());
    let names = [name_of(entry), name_of(&save), name_of(&clear)];
    assert_eq!(names, ["New public address (AI accounts)", "Save (AI accounts)", "Clear (AI accounts)"]);
    entry.set_text("https://pc.example.net");
    assert!(save.get_sensitive());
    accounts.calls();
    accounts.click(&save);
    assert_eq!(accounts.calls(), after("public-url https://pc.example.net"));
    assert_eq!((accounts.status().0.as_str(), entry.text().as_str()), ("Public address saved.", ""));
    accounts.change_list(json!({ "publicUrl": "https://pc.example.net", "publicUrlSource": "detected" }));
    accounts.click(&clear);
    assert_eq!(accounts.calls(), after("public-url --clear"));
    assert_eq!(row.subtitle().unwrap(), "https://pc.example.net (detected)");
    entry.set_text("https://other.example.net");
    entry.emit_by_name::<()>("entry-activated", &[]);
    accounts.serve();
    assert_eq!(accounts.calls(), after("public-url https://other.example.net"));
}

pub fn connector_refresh_keeps_unchanged_rows_shows_list_errors_and_stops_when_hidden() {
    let _clock = FixedClock::new(NOW);
    let duet = json!({ "label": "duet-1", "title": "Duet 1", "lastRequestAtMs": NOW - 2 * MINUTE, "requestCount": 2 });
    let work = json!({ "deviceId": "000000000003" });
    let accounts = Accounts::new(json!([account(duet.clone()), account(work)]), json!({}));
    let rows = accounts.rows();
    let are_same = || accounts.rows().iter().zip(&rows).all(|(a, b)| Rc::ptr_eq(a, b));
    let work = &rows[1];
    work.row.set_expanded(true);
    accounts.read();
    // The same data keeps the same rows and the open expander.
    assert!(are_same() && work.row.is_expanded());
    // New numbers change the text and the style in place.
    let mut used = json!({ "deviceId": "000000000003", "lastRequestAtMs": NOW - MINUTE, "requestCount": 1, "lastClient": "chatgpt" });
    accounts.change_list(json!({ "accounts": [account(duet.clone()), account(used.clone())] }));
    accounts.read();
    assert!(are_same() && work.row.is_expanded());
    assert_eq!(work.row.subtitle(), "Label work · Last request 1m ago · 1 requests · chatgpt\nNo messages");
    assert!(!work.subtitle.has_css_class("warning"));
    // A new title makes new rows.
    used["title"] = "Work 2".into();
    accounts.change_list(json!({ "accounts": [account(duet), account(used)] }));
    accounts.read();
    assert!(accounts.rows().iter().zip(&rows).all(|(a, b)| !Rc::ptr_eq(a, b)));
    assert_eq!(accounts.titles(), ["ChatGPT · Duet 1", "ChatGPT · Work 2"]);
    // A list that fails shows its stderr line and takes the rows away.
    let error = "asb connector: cannot read the connector configuration";
    accounts.replies.borrow_mut().list_error = Some(error);
    accounts.read();
    assert_eq!((accounts.status(), accounts.rows().len()), ((error.into(), true), 0));
    // An action keeps its text after a list that works. The error text of a list goes.
    accounts.replies.borrow_mut().list_error = None;
    accounts.read();
    assert_eq!(accounts.status(), ("".into(), false));
    accounts.click(&button(&accounts.row("duet-1").row, "Copy URL"));
    accounts.read();
    assert_eq!(accounts.status().0, "URL copied.");
    // A reply that is not valid shows a fixed text and no rows.
    for list in
        [json!({ "accounts": "no", "running": true }), json!({ "accounts": [{ "label": "x" }], "running": true })]
    {
        accounts.replies.borrow_mut().list = list;
        accounts.read();
        assert_eq!((accounts.status().0.as_str(), accounts.rows().len()), ("The connector response is not valid.", 0));
    }
}

pub fn connector_refresh_runs_every_10_seconds_only_while_the_page_shows_and_one_command_runs_at_a_time() {
    let accounts = Accounts::new(json!([account(json!({}))]), json!({}));
    // Each open also reads the phone status, which has the switch "Send messages from phones".
    assert_eq!(accounts.page.requests(), ["GET /api/phone"]);
    accounts.calls();
    assert!(accounts.refresh_timer.is_set());
    let start = std::time::Instant::now();
    let commands = &accounts.page.owner.commands;
    wait_until(|| !commands.borrow().is_empty());
    // GLib puts the timers of whole seconds together.
    assert!((8.5..11.5).contains(&start.elapsed().as_secs_f64()));
    accounts.serve();
    assert_eq!(accounts.calls(), ["list", "tunnel status"]);
    // One command runs at a time: the others wait for their turn or never start.
    let row = accounts.row("work").row.clone();
    let waiting = || commands.borrow().iter().map(|(arguments, _)| arguments.join(" ")).collect::<Vec<_>>();
    button(&row, "Copy URL").emit_clicked();
    button(&row, "Remove").emit_clicked();
    accounts.refresh();
    assert_eq!(waiting(), ["url --name work"]);
    assert_eq!(accounts.status().0, "Working…");
    let finish = |reply: Value| {
        let (_, done) = commands.borrow_mut().remove(0);
        done(Ok(object(reply)));
    };
    finish(json!({ "url": null }));
    assert_eq!((accounts.status().0.as_str(), waiting()), ("Set a public address first.", vec!["list".into()]));
    // A reply after the page was hidden changes nothing, and the timer is gone.
    accounts.editor.set_active(false).unwrap();
    assert!(!accounts.refresh_timer.is_set());
    finish(json!({ "publicUrl": null, "publicUrlSource": null, "port": 1, "running": true, "accounts": [] }));
    assert_eq!((accounts.rows().len(), waiting().len()), (1, 0));
    accounts.editor.set_active(true).unwrap();
    accounts.serve();
    button(&row, "Copy URL").emit_clicked();
    accounts.editor.set_active(false).unwrap();
    finish(json!({ "url": null }));
    assert_eq!(accounts.status().0, "Working…");
}

/// The command runs in another thread, and its reply comes in the main loop.
#[cfg(unix)]
pub fn connector_runner_calls_the_command_in_a_worker_thread_and_replies_in_the_main_loop() {
    use std::os::unix::fs::PermissionsExt;

    use asb_board::prefs::connector::run_in_thread;

    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("asb");
    let script = "#!/bin/sh\n[ \"$2\" = bad ] && { echo 'asb connector: no such account' >&2; exit 1; }\necho \"{\\\"arguments\\\": \\\"$*\\\"}\"\n";
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let main = std::thread::current().id();
    let run = |program: Vec<String>, arguments: &[&str]| {
        let replies = Rc::new(RefCell::new(None));
        let reply = replies.clone();
        let arguments = arguments.iter().map(|argument| argument.to_string()).collect();
        run_in_thread(
            program,
            arguments,
            Box::new(move |result| {
                assert_eq!(std::thread::current().id(), main);
                reply.replace(Some(result));
            }),
        );
        assert!(replies.borrow().is_none());
        wait_until(|| replies.borrow().is_some());
        replies.take().unwrap()
    };
    let program = vec![program.to_str().unwrap().to_owned()];
    let reply = run(program.clone(), &["url", "--name", "work"]);
    assert_eq!(reply, Ok(object(json!({ "arguments": "connector url --name work --json" }))));
    assert_eq!(run(program, &["bad"]), Err("asb connector: no such account".into()));
    // A launcher without a Node path gives its error in the main loop and starts nothing.
    assert_eq!(run(Vec::new(), &["list"]), Err("ASB did not get the Node path from its launcher.".into()));
}

#[cfg(not(unix))]
pub fn connector_runner_calls_the_command_in_a_worker_thread_and_replies_in_the_main_loop() {}

pub fn ai_accounts_reads_the_phone_status_and_updates_the_message_hint() {
    let accounts = Accounts::new(json!([]), json!({}));
    let error = "The phone access response is not valid. Try again.";
    for (status, reply, is_hint_shown, text) in [
        (200, json!({ "devices": [], "addresses": [] }), true, ""),
        (200, json!({ "devices": [], "addresses": [], "message": true }), false, ""),
        (500, json!({ "error": "Cannot read." }), false, "Cannot read."),
        (200, json!({}), false, error),
    ] {
        assert!(accounts.editor.is_loading.get());
        assert_eq!(accounts.page.requests(), ["GET /api/phone"]);
        accounts.page.engine.reply(PHONE, status, &reply);
        assert!(!accounts.editor.is_loading.get());
        assert_eq!(accounts.messages_row.get_visible(), is_hint_shown);
        assert_eq!(accounts.status(), (text.into(), !text.is_empty()));
        // The status of the phone reads no list.
        assert!(accounts.page.owner.commands.borrow().is_empty());
        accounts.editor.set_active(false).unwrap();
        accounts.editor.set_active(true).unwrap();
        accounts.serve();
    }
}

// Phone

const FILES: &str = "/api/phone/files";
const SETTINGS: &str = "/api/phone/settings";
const PAIRING: &str = "/api/phone/pairing";

fn empty_status(changes: Value) -> Value {
    let status = json!({ "enabled": false, "port": 4630, "bindAddresses": [], "running": false, "devices": [], "addresses": [] });
    with(&status, changes)
}

fn running_status(changes: Value) -> Value {
    let status = json!({ "enabled": true, "bindAddresses": ["192.168.50.4"], "port": 4630,
        "addresses": [{ "address": "192.168.50.4", "interface": "enp0s1", "kind": "lan" }], "listening": [{ "kind": "lan", "address": "192.168.50.4" }],
        "running": true, "error": "", "warning": "", "fingerprint": "abcd".repeat(16), "devices": [], "pairing": { "expiresAtMs": 0 } });
    with(&status, changes)
}

pub struct Phone {
    pub page: Page,
    editor: Rc<PhoneEditor>,
}

impl std::ops::Deref for Phone {
    type Target = PhoneEditor;

    fn deref(&self) -> &PhoneEditor {
        &self.editor
    }
}

impl Phone {
    fn new() -> Self {
        let page = Page::new(900);
        let editor = PhoneEditor::new(page.owner.clone(), page.preferences.weak());
        page.preferences.show(editor.widget());
        editor.set_active(true).unwrap();
        Self { page, editor }
    }

    /// Phone access is on, and no text goes to the phones.
    pub fn with_text_off() -> Self {
        Self::open(running_status(json!({})))
    }

    fn open(status: Value) -> Self {
        let phone = Self::new();
        phone.reply(PHONE, status);
        phone.reply(FILES, json!({}));
        phone
    }

    #[track_caller]
    fn reply(&self, path: &str, reply: Value) -> String {
        self.page.engine.reply(path, 200, &reply)
    }

    #[track_caller]
    fn fail(&self, path: &str, text: &str) {
        self.page.engine.reply(path, 500, &json!({ "error": text }));
    }

    /// Another open of the page, which keeps the edits
    fn read(&self, status: Value) {
        self.set_active(false).unwrap();
        self.set_active(true).unwrap();
        self.reply(PHONE, status);
        self.reply(FILES, json!({}));
    }

    /// The body of a save, whose reply takes the place of the edits
    fn save(&self, status: Value) -> Value {
        self.apply.emit_clicked();
        let request = self.reply(SETTINGS, status);
        self.reply(FILES, json!({}));
        body(&request)
    }

    fn message(&self) -> String {
        self.message.label().into()
    }

    fn device_rows(&self) -> Vec<gtk::Widget> {
        let mut rows = Vec::new();
        let mut next = self.devices.first_child();
        while let Some(row) = next {
            next = row.next_sibling();
            rows.push(row);
        }
        rows
    }

    fn device_titles(&self) -> Vec<glib::GString> {
        let phones = self.device_rows().into_iter().filter(|row| !row.is::<adw::SwitchRow>());
        phones.map(|row| row.downcast::<adw::ActionRow>().unwrap().title()).collect()
    }
}

fn is_on(row: &adw::SwitchRow) -> (bool, bool) {
    (row.is_active(), row.get_sensitive())
}

pub fn the_phones_list_leaves_out_the_devices_named_like_connector_accounts_and_the_page_has_no_group() {
    let [long, longer] = [32, 33].map(|length| format!("Claude connector ({})", "x".repeat(length)));
    let accounts = ["Claude connector", "Claude connector (duet-1)", "Claude connector (a-b-9)", &long];
    let phones = [
        "Pixel",
        "ChatGPT · Work",
        "Claude connector (Work)",
        "Claude connector ()",
        &longer,
        "My Claude connector",
        "Claude connector 2",
        "Claude connector (work) ",
    ];
    let names = [&phones[..1], &accounts[..2], &phones[1..5], &accounts[2..], &phones[5..]].concat();
    let devices: Vec<_> =
        names.iter().enumerate().map(|(id, name)| json!({ "id": format!("{id:012x}"), "name": name })).collect();
    let phone = Phone::open(json!({ "devices": devices, "addresses": [] }));
    assert_eq!(phone.device_titles(), phones);
    // The page has no connector group, and it reads no connector list.
    assert!(phone.page.owner.commands.borrow().is_empty());
    assert!(all::<adw::PreferencesGroup>(phone.widget()).is_empty());
    // With no phone left, the phones list says so.
    phone.read(json!({ "devices": [{ "id": "000000000002", "name": "Claude connector (duet-1)" }], "addresses": [] }));
    assert!(phone.empty.get_visible() && !phone.devices.get_visible());
}

pub fn the_phones_list_leaves_out_connector_devices_and_rebuilds_its_rows_only_when_they_change() {
    let pixel = json!({ "id": "000000000001", "name": "Pixel" });
    let duet = json!({ "id": "000000000002", "name": "Claude connector (duet-1)" });
    let status = running_status(json!({ "devices": [pixel, duet] }));
    let phone = Phone::open(status.clone());
    assert_eq!(phone.device_titles(), ["Pixel"]);
    assert!(!phone.empty.get_visible() && phone.devices.get_visible());
    let rows = phone.device_rows();
    phone.read(status);
    assert_eq!(phone.device_rows(), rows);
    // A connector device is not a phone, so no phone is left.
    phone.read(running_status(json!({ "devices": [duet] })));
    assert!(phone.empty.get_visible() && !phone.devices.get_visible());
}

pub fn phone_device_switches_use_saved_global_flags_and_post_exact_permissions() {
    let device = json!({ "id": "012345abcdef", "name": "Pixel", "answer": true, "approve": true, "message": true });
    let status = json!({ "devices": [device], "addresses": [], "answer": true, "approve": false, "message": true });
    let phone = Phone::open(status.clone());
    let [answer, approve, message] = phone.switches("012345abcdef").unwrap();
    let rows = phone.device_rows();
    assert_eq!(phone.device_titles(), ["Pixel"]);
    for (number, (switch, title, is_sensitive)) in [
        (&answer, "Answer questions from phones", true),
        (&approve, "Approve requests from phones", false),
        (&message, "Send messages from phones", true),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(&rows[number + 1], switch.upcast_ref::<gtk::Widget>());
        assert_eq!(switch.title(), title);
        assert_eq!(is_on(switch), (true, is_sensitive));
    }
    let path = "/api/phone/devices/012345abcdef/permissions";
    phone.page.requests();
    answer.set_active(false);
    assert!(!message.get_sensitive());
    let request = phone.page.engine.reply(path, 500, &json!({ "error": "Cannot save." }));
    assert!(request.starts_with("POST "));
    assert_eq!(body(&request), json!({ "answer": false, "approve": true, "message": true }));
    assert!(answer.is_active());
    answer.set_active(false);
    let off = with(&device, json!({ "answer": false }));
    phone.reply(path, with(&status, json!({ "devices": [off] })));
    assert_eq!(phone.page.requests(), [format!("POST {path}"), format!("POST {path}")]);
    assert!(!answer.is_active());
    assert_eq!(phone.message(), "Saved.");
    phone.read(with(&status, json!({ "answer": false, "message": false, "devices": [off] })));
    assert!([answer, approve, message].iter().all(|switch| !switch.get_sensitive()));
}

pub fn phone_message_switch_is_independent_and_saves_with_the_form() {
    // An older engine without the message field: off and insensitive.
    let phone = Phone::open(empty_status(json!({})));
    assert_eq!(phone.send_text.next_sibling().as_ref(), Some(phone.message_row.upcast_ref()));
    assert_eq!(phone.message_row.title(), "Send messages from phones");
    let subtitle = "A paired phone can send a message into a supported session. Off by default.";
    assert_eq!(phone.message_row.subtitle().unwrap(), subtitle);
    assert_eq!(phone.message_row.subtitle_lines(), 0);
    assert_eq!(is_on(&phone.message_row), (false, false));
    // The field comes from the engine: sensitive with the text switch off.
    phone.save(empty_status(json!({ "sendText": false, "message": false })));
    assert_eq!(is_on(&phone.message_row), (false, true));
    phone.message_row.set_active(true);
    // The text switch does not change the message switch.
    phone.send_text.set_active(true);
    phone.send_text.set_active(false);
    assert_eq!(is_on(&phone.message_row), (true, true));
    // A saved message loads with the text switch off, and saves without it.
    let status = empty_status(json!({ "sendText": false, "message": true }));
    phone.save(status.clone());
    assert!(phone.message_row.is_active());
    let expected = json!({ "enabled": false, "bindAddresses": [], "port": 4630, "sendText": false, "message": true, "answer": false, "approve": false });
    assert_eq!(phone.save(status), expected);
}

pub fn phone_message_key_is_saved_only_to_an_engine_that_has_it() {
    let phone = Phone::open(empty_status(json!({})));
    let expected = json!({ "enabled": false, "bindAddresses": [], "port": 4630, "sendText": false, "answer": false, "approve": false });
    // An engine with the field gets the switch value.
    assert_eq!(phone.save(empty_status(json!({ "message": false }))), expected);
    assert_eq!(phone.save(empty_status(json!({ "message": false }))), with(&expected, json!({ "message": false })));
}

pub fn phone_files_row_shows_summary_and_confirms_delete() {
    let phone = Phone::new();
    assert_eq!(phone.approve.next_sibling().as_ref(), Some(phone.files_row.upcast_ref()));
    assert_eq!(phone.files_row.title(), "Phone files");
    let subtitle = "Files sent from the phone are kept on this PC for 7 days, then deleted.";
    assert_eq!(phone.files_row.subtitle().unwrap(), subtitle);
    assert_eq!(phone.files_delete.label().unwrap(), "Delete phone files now");
    assert!(!phone.files_row.get_sensitive() && !phone.files_delete.get_sensitive());
    phone.reply(PHONE, empty_status(json!({})));
    phone.reply(FILES, json!({ "count": 2, "bytes": 4096 }));
    assert!(phone.files_row.get_sensitive() && phone.files_delete.get_sensitive());
    assert_eq!(phone.files_summary.label(), "2 files (4 KB)");
    // Clicking the button opens a confirm dialog; Cancel does nothing, Delete posts /api/phone/files/delete.
    phone.page.requests();
    let answer = |response: &str| {
        phone.files_delete.emit_clicked();
        phone.page.settle();
        button(&phone.files_dialog().unwrap(), response).emit_clicked();
        phone.page.settle();
        assert!(phone.files_dialog().is_none());
    };
    answer("Cancel");
    assert_eq!(phone.page.requests(), [""; 0]);
    answer("Delete");
    let request = phone.reply("/api/phone/files/delete", json!({ "count": 0, "bytes": 0 }));
    assert!(request.starts_with("POST ") && body(&request) == json!({}));
    // After delete, the board reads GET /api/phone/files for the real status.
    phone.reply(FILES, json!({ "count": 1, "bytes": 512 }));
    assert_eq!(phone.files_summary.label(), "1 file (512 B)");
    assert_eq!(phone.message(), "Phone files deleted.");
    assert_eq!(phone.page.requests(), ["GET /api/phone/files", "POST /api/phone/files/delete"]);
    phone.set_active(false).unwrap();
    phone.set_active(true).unwrap();
    phone.reply(PHONE, empty_status(json!({})));
    phone.reply(FILES, json!({ "count": 0, "bytes": 0 }));
    assert_eq!(phone.files_summary.label(), "No files (0 B)");
    assert!(!phone.files_delete.get_sensitive());
}

pub fn phone_answer_switch_needs_the_text_switch_and_saves_with_the_form() {
    let phone = Phone::open(empty_status(json!({})));
    assert_eq!(phone.message_row.next_sibling().as_ref(), Some(phone.answer.upcast_ref()));
    assert!(phone.answer.subtitle().unwrap().contains("asb agent claude-hook install"));
    assert_eq!(is_on(&phone.answer), (false, false));
    phone.send_text.set_active(true);
    assert!(phone.answer.get_sensitive());
    phone.answer.set_active(true);
    // An unsaved edit stays; turning the text switch off clears it.
    phone.read(empty_status(json!({})));
    assert!(phone.answer.is_active());
    phone.send_text.set_active(false);
    assert_eq!(is_on(&phone.answer), (false, false));
    // The server values load after a save.
    let status = empty_status(json!({ "sendText": true, "answer": true }));
    phone.save(status.clone());
    assert_eq!(is_on(&phone.answer), (true, true));
    let expected = json!({ "enabled": false, "bindAddresses": [], "port": 4630, "sendText": true, "answer": true, "approve": false });
    assert_eq!(phone.save(status), expected);
}

pub fn phone_approve_switch_needs_the_answer_switch_and_saves_with_the_form() {
    let phone = Phone::open(empty_status(json!({})));
    assert_eq!(phone.answer.next_sibling().as_ref(), Some(phone.approve.upcast_ref()));
    assert_eq!(phone.approve.title(), "Approve requests from phones");
    assert_eq!(phone.approve.subtitle_lines(), 0);
    assert_eq!(is_on(&phone.approve), (false, false));
    phone.send_text.set_active(true);
    assert!(!phone.approve.get_sensitive());
    phone.answer.set_active(true);
    assert!(phone.approve.get_sensitive());
    phone.approve.set_active(true);
    // An unsaved edit stays; turning the answer switch off clears it, and so does the text switch.
    phone.read(empty_status(json!({})));
    assert!(phone.approve.is_active());
    phone.answer.set_active(false);
    assert_eq!(is_on(&phone.approve), (false, false));
    phone.answer.set_active(true);
    phone.approve.set_active(true);
    phone.send_text.set_active(false);
    assert!(!phone.answer.is_active());
    assert_eq!(is_on(&phone.approve), (false, false));
    // A new install: the two switches show as off until message text is on, then follow the saved values, and nothing counts as an edit.
    let fresh = empty_status(json!({ "sendText": false, "answer": true, "approve": true }));
    phone.save(fresh.clone());
    assert_eq!((phone.answer.is_active(), phone.approve.is_active()), (false, false));
    phone.read(with(&fresh, json!({ "port": 4700 })));
    assert_eq!(phone.port.value(), 4700.0);
    phone.send_text.set_active(true);
    assert_eq!((phone.answer.is_active(), phone.approve.is_active()), (true, true));
    // The server values load after a save; a saved approve without answer stays off.
    let status = |answer: bool| empty_status(json!({ "sendText": true, "answer": answer, "approve": true }));
    phone.save(status(false));
    assert!(!phone.approve.is_active());
    phone.save(status(true));
    assert_eq!(is_on(&phone.approve), (true, true));
    let expected = json!({ "enabled": false, "bindAddresses": [], "port": 4630, "sendText": true, "answer": true, "approve": true });
    assert_eq!(phone.save(status(true)), expected);
}

/// A made-up pairing link. It is no secret.
const LINK: &str = "asb://pair?v=1";

pub fn phone_requests_retry_errors_and_preserve_poll_form() {
    let _clock = FixedClock::new(NOW);
    let phone = Phone::new();
    assert!(phone.is_loading.get());
    phone.fail(PHONE, "ASB is not answering.");
    assert!(!phone.is_loading.get() && phone.retry.get_visible());
    phone.retry.emit_clicked();
    phone.reply(PHONE, running_status(json!({})));
    phone.reply(FILES, json!({}));
    phone.port.set_value(4700.0);
    let expires_at = NOW + 10 * MINUTE;
    phone.pair.emit_clicked();
    phone.reply(PAIRING, json!({ "uri": LINK, "expiresAtMs": expires_at }));
    phone.page.requests();
    let poll = || assert_eq!(phone.poll_pairing(), glib::ControlFlow::Continue);
    poll();
    assert!(!phone.is_loading.get() && phone.is_poll_loading.get());
    poll();
    assert_eq!(phone.page.requests(), ["GET /api/phone"]);
    phone.fail(PHONE, "ASB is not answering.");
    assert_eq!(phone.message(), "ASB is not answering.");
    poll();
    // A poll does not change the form.
    phone.reply(
        PHONE,
        running_status(json!({ "pairing": { "expiresAtMs": expires_at }, "port": 4999, "enabled": false })),
    );
    assert_eq!(phone.message(), "");
    assert!(!phone.is_poll_loading.get() && phone.enabled.is_active());
    assert_eq!(phone.port.value(), 4700.0);
    phone.save(running_status(json!({ "port": 4999, "enabled": false })));
    assert_eq!((phone.port.value(), phone.enabled.is_active()), (4999.0, false));
}

pub fn pairing_poll_stops_for_success_expiry_hide_and_stale_callbacks() {
    let mut clock = Some(FixedClock::new(NOW));
    let phone = Phone::open(running_status(json!({})));
    let pair = || {
        phone.pair.emit_clicked();
        phone.reply(PAIRING, json!({ "uri": LINK, "expiresAtMs": NOW + 10 * MINUTE }));
        assert!(phone.poll_timer.is_set() && phone.pairing.get_visible());
    };
    pair();
    assert!(phone.poll_pairing().is_continue());
    let device = json!({ "id": "new", "name": "New phone", "createdAtMs": NOW });
    phone.reply(PHONE, running_status(json!({ "devices": [device] })));
    assert!(!phone.poll_timer.is_set() && !phone.pairing.get_visible());
    assert_eq!(phone.message(), "Paired: New phone");
    pair();
    let _ = phone.poll_pairing();
    clock.take();
    clock = Some(FixedClock::new(NOW + 10 * MINUTE));
    assert!(phone.poll_pairing().is_break());
    let expired = "This pairing code has expired. Pair a phone to make a new one.";
    assert_eq!(phone.message(), expired);
    phone.reply(PHONE, running_status(json!({ "warning": "Late" })));
    assert_eq!((phone.message().as_str(), phone.device_titles().len()), (expired, 1));
    clock.take();
    clock = Some(FixedClock::new(NOW));
    pair();
    let _ = phone.poll_pairing();
    phone.set_active(false).unwrap();
    assert!(phone.poll_pairing().is_break() && !phone.poll_timer.is_set());
    phone.reply(PHONE, running_status(json!({})));
    assert_eq!(phone.device_titles().len(), 1);
    phone.set_active(true).unwrap();
    phone.reply(PHONE, running_status(json!({ "devices": [device] })));
    phone.reply(FILES, json!({}));
    phone.pair.emit_clicked();
    phone.close();
    phone.reply(PAIRING, json!({ "uri": LINK, "expiresAtMs": NOW + 10 * MINUTE }));
    assert!(!phone.poll_timer.is_set() && !phone.pairing.get_visible());
    drop(clock);
}

pub fn settings_revoke_pairing_and_qr_use_native_values() {
    let address = |address: &str, interface: &str, kind: &str| json!({ "address": address, "interface": interface, "kind": kind });
    let addresses = [
        address("192.168.50.4", "enp0s1", "lan"),
        address("10.147.17.4", "zt0", "zerotier"),
        address("100.101.102.103", "ts0", "tailscale"),
    ];
    let device = json!({ "id": "a/b", "name": "Pixel" });
    let status = running_status(
        json!({ "enabled": false, "port": 4631, "addresses": addresses, "sendText": true, "answer": true, "approve": true,
        "message": false, "bindAddresses": ["192.168.50.4", "100.101.102.103"], "devices": [device] }),
    );
    let phone = Phone::open(status.clone());
    let expected = json!({ "enabled": false, "bindAddresses": ["192.168.50.4", "100.101.102.103"], "port": 4631, "sendText": true, "message": false,
        "answer": true, "approve": true });
    assert_eq!(phone.save(status.clone()), expected);
    button(&phone.devices, "Remove").emit_clicked();
    let request = phone.reply("/api/phone/devices/a%2Fb/revoke", status);
    assert!(request.starts_with("POST ") && body(&request) == json!({}));
    assert_eq!(phone.message(), "Phone removed.");
    phone.pair.emit_clicked();
    let request = phone.reply(PAIRING, json!({}));
    assert!(request.starts_with("POST ") && body(&request) == json!({}));
    phone.set_active(false).unwrap();
    phone.page.requests();
    for button in [&phone.apply, &button(&phone.devices, "Remove"), &phone.pair] {
        button.emit_clicked();
    }
    assert_eq!(phone.page.requests(), [""; 0]);

    let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 241, 240).unwrap();
    let context = cairo::Context::new(&surface).unwrap();
    draw_qr(&context, Some(&[vec![true, false], vec![false, true]]), 241, 240);
    drop(context);
    let stride = surface.stride() as usize;
    let data = surface.data().unwrap();
    for (x, y) in (0..240).flat_map(|y| (0..241).map(move |x| (x, y))) {
        let is_dark = (x < 120 && y < 120) || ((120..240).contains(&x) && y >= 120);
        assert_eq!(data[y * stride + x * 4], if is_dark { 0 } else { 255 }, "{x}, {y}");
    }
}

pub fn copy_link_remains_available_with_qr_and_rejects_expired_codes() {
    let clock = FixedClock::new(NOW);
    let phone = Phone::open(running_status(json!({})));
    phone.pair.emit_clicked();
    phone.reply(PAIRING, json!({ "uri": LINK, "expiresAtMs": NOW + 10 * MINUTE }));
    assert!(phone.copy.get_visible() && phone.qr.get_visible() && !phone.link.get_visible());
    let clipboard = gdk::Display::default().unwrap().clipboard();
    clipboard.set_text("start");
    phone.copy.emit_clicked();
    assert_eq!(clipboard_text(), LINK);
    clipboard.set_text("start");
    drop(clock);
    let _clock = FixedClock::new(NOW + 10 * MINUTE);
    phone.copy.emit_clicked();
    assert_eq!(clipboard_text(), "start");
    assert!(!phone.pairing.get_visible() && !phone.poll_timer.is_set());
}

/// Each editor and each dialog goes away after `close()`, also with a request, a command, and a file chooser that still run.
pub fn the_editors_and_their_dialogs_are_freed() {
    let profiles = Profiles::open();
    let dialog = profiles.dialog();
    button(&dialog.data_dir, "Choose session folder").emit_clicked();
    let weak =
        [dialog.dialog.clone().upcast::<gtk::Widget>(), profiles.widget().clone().upcast()].map(|it| it.downgrade());
    profiles.close();
    let owner = profiles.page.owner.clone();
    drop(profiles);
    wait_until(|| weak.iter().all(|widget| widget.upgrade().is_none()));
    owner.choose(Err(glib::Error::new(gtk::DialogError::Dismissed, "Late")));

    let phone = Phone::new();
    phone.reply(PHONE, running_status(json!({ "devices": [{ "id": "1", "name": "Pixel" }] })));
    phone.reply(FILES, json!({ "count": 2, "bytes": 4096 }));
    phone.files_delete.emit_clicked();
    phone.page.settle();
    let dialog = phone.files_dialog().unwrap();
    let weak = [dialog.upcast::<gtk::Widget>(), phone.widget().clone().upcast()].map(|it| it.downgrade());
    phone.close();
    drop(phone);
    wait_until(|| weak.iter().all(|widget| widget.upgrade().is_none()));

    let accounts = Accounts::new(json!([account(json!({}))]), json!({}));
    // The row of an account that is gone goes too.
    let old = accounts.row("work").row.downgrade();
    accounts.change_list(json!({ "accounts": [] }));
    accounts.read();
    wait_until(|| old.upgrade().is_none());
    accounts.change_list(json!({ "accounts": [account(json!({}))] }));
    accounts.read();
    button(&accounts.row("work").row, "Copy URL").emit_clicked();
    let (weak, owner) = (accounts.editor.widget().downgrade(), accounts.page.owner.clone());
    accounts.editor.close();
    drop(accounts);
    wait_until(|| weak.upgrade().is_none());
    let (_, done) = owner.commands.borrow_mut().remove(0);
    done(Ok(object(json!({ "url": URL }))));
    assert!(clipboard_text() != URL);

    let backup = Backup::new();
    backup.reply(BACKUP, 200, &backup_status(json!({})));
    backup.export_button.emit_clicked();
    let (weak, owner) = (backup.editor.widget().downgrade(), backup.page.owner.clone());
    backup.close();
    drop(backup);
    wait_until(|| weak.upgrade().is_none());
    owner.choose(Err(glib::Error::new(gtk::DialogError::Dismissed, "Late")));

    let features = Features::new();
    let (weak, owner) = (features.editor.widget().downgrade(), features.page.owner.clone());
    features.close();
    drop(features);
    wait_until(|| weak.upgrade().is_none());
    let (_, done) = owner.commands.borrow_mut().remove(0);
    done(Ok(object(features_reply())));

    let machines = Machines::new();
    machines.reply_group(grouped_machines(json!({})));
    machines.leave_button.emit_clicked();
    machines.page.settle();
    let dialog = machines.dialog().unwrap();
    let weak = [dialog.upcast::<gtk::Widget>(), machines.editor.widget().clone().upcast()].map(|it| it.downgrade());
    machines.close();
    drop(machines);
    wait_until(|| weak.iter().all(|widget| widget.upgrade().is_none()));
}

// Usage backups

const BACKUP: &str = "/api/usage/backup";
const BACKUP_SETTINGS: &str = "/api/usage/backup/settings";
const BACKUP_NOW: &str = "/api/usage/backup/now";

fn backup_default_folder() -> String {
    format!("{}/.config/asb-test/usage/backups", home_folder())
}

fn backup_status(changes: Value) -> Value {
    let default = backup_default_folder();
    let old = NOW - 86_400_000;
    let files = json!([
        { "name": "asb-usage-atlas-5eed0c0d-2025-03-04.json", "date": "2025-03-04", "bytes": 1_234_567, "modifiedAtMs": old },
        { "name": "asb-usage-atlas-5eed0c0d-2025-03-03.json", "date": "2025-03-03", "bytes": 512, "modifiedAtMs": old - 86_400_000 }
    ]);
    let base = json!({
        "enabled": true,
        "time": "03:00",
        "keep": 5,
        "folder": "",
        "path": default,
        "defaultPath": default,
        "nextAtMs": NOW + 10 * 86_400_000,
        "running": false,
        "files": files,
        "lastError": { "atMs": old, "message": "Disk full." }
    });
    with(&base, changes)
}

struct Backup {
    page: Page,
    editor: Rc<UsageBackupEditor>,
}

impl std::ops::Deref for Backup {
    type Target = UsageBackupEditor;

    fn deref(&self) -> &UsageBackupEditor {
        &self.editor
    }
}

impl Backup {
    fn new() -> Self {
        let page = Page::new(900);
        let editor = UsageBackupEditor::new(page.owner.clone(), page.preferences.weak());
        page.preferences.show(editor.widget());
        editor.set_active(true).unwrap();
        page.settle();
        Self { page, editor }
    }

    #[track_caller]
    fn reply(&self, route: &str, status: u16, value: &Value) -> String {
        let line = self.page.engine.reply(route, status, value);
        self.page.settle();
        line
    }
}

fn list_rows(list: &gtk::ListBox) -> Vec<adw::ActionRow> {
    let mut rows = Vec::new();
    let mut index = 0;
    while let Some(row) = list.row_at_index(index) {
        if let Ok(action) = row.downcast::<adw::ActionRow>() {
            rows.push(action);
        }
        index += 1;
    }
    rows
}

fn direct_children(container: &gtk::Box) -> Vec<gtk::Widget> {
    let mut children = Vec::new();
    let mut current = container.first_child();
    while let Some(child) = current {
        current = child.next_sibling();
        children.push(child);
    }
    children
}

pub fn usage_backup_loads_applies_backs_up_handles_errors_and_runs_file_jobs() {
    let _clock = FixedClock::new(NOW);
    let backup = Backup::new();
    let default = backup_default_folder();

    // 1. Before first reply: full layout, insensitive form, 00:00, No backups yet.
    assert_eq!(backup.message.label(), "Loading usage backups…");
    assert!(!backup.settings.get_sensitive() && !backup.apply.get_sensitive() && !backup.backup_now.get_sensitive());
    assert_eq!(
        (backup.hour.text().as_str(), backup.minute.text().as_str(), backup.keep.value() as i32),
        ("00", "00", 1)
    );
    assert!(backup.empty.get_visible() && !backup.files.get_visible());

    // 2. First good reply fills form, files, next backup, and last error.
    let status = backup_status(json!({}));
    backup.reply(BACKUP, 200, &status);
    assert!(backup.enabled.is_active());
    assert_eq!(
        (backup.hour.text().as_str(), backup.minute.text().as_str(), backup.keep.value() as i32),
        ("03", "00", 5)
    );
    assert_eq!(backup.folder_row.subtitle().as_deref(), Some("~/.config/asb-test/usage/backups"));
    assert_eq!(backup.folder_row.tooltip_text().as_deref(), Some(default.as_str()));
    assert!(!backup.default_row.get_visible());
    let old = (NOW - 86_400_000) as f64;
    let file_rows: Vec<_> = list_rows(&backup.files)
        .into_iter()
        .map(|row| (row.title().to_string(), row.subtitle().unwrap_or_default().to_string()))
        .collect();
    assert_eq!(
        file_rows,
        vec![
            (
                "asb-usage-atlas-5eed0c0d-2025-03-04.json".into(),
                format!("{} · 1.2 MB", backup_when(old, NOW as f64).unwrap())
            ),
            (
                "asb-usage-atlas-5eed0c0d-2025-03-03.json".into(),
                format!("{} · 512 bytes", backup_when(old - 86_400_000.0, NOW as f64).unwrap())
            ),
        ]
    );
    assert!(backup.files.get_visible() && !backup.empty.get_visible());
    let parsed = asb_board::logic::backup::BackupStatus::read(&status).unwrap();
    assert_eq!(backup.next_label.label(), backup_next_text(&parsed, NOW as f64).unwrap());
    assert_eq!(
        (backup.last_error.label().as_str(), backup.last_error.get_visible()),
        ("Last backup failed: Disk full.", true)
    );
    assert_eq!(backup.message.label(), "");
    assert!(backup.settings.get_sensitive() && backup.apply.get_sensitive() && backup.backup_now.get_sensitive());
    assert!(backup.refresh_timer.is_set());

    // Widget order and accessible labels
    let order = direct_children(backup.widget());
    assert_eq!(order.len(), 10);
    assert_eq!(order[0], backup.settings.clone().upcast::<gtk::Widget>());
    assert_eq!(order[3].downcast_ref::<gtk::Label>().unwrap().label(), "Backups");
    assert_eq!(name_of(&backup.hour), "Backup hour");
    assert_eq!(name_of(&backup.minute), "Backup minute");
    assert_eq!(name_of(&backup.open_folder), "Open the backup folder");
    assert_eq!(name_of(&backup.use_default), "Use the default folder");
    assert_eq!(backup.choose_folder.label().as_deref(), Some("Change…"));

    // 3. Apply sends edited form and refreshes.
    backup.enabled.set_active(false);
    backup.hour.set_value(4.0);
    backup.minute.set_value(30.0);
    backup.keep.set_value(3.0);
    backup.apply.emit_clicked();
    assert_eq!(backup.message.label(), "Saving…");
    assert!(!backup.apply.get_sensitive() && !backup.settings.get_sensitive() && !backup.import_button.get_sensitive());
    let line = backup.reply(
        BACKUP_SETTINGS,
        200,
        &backup_status(json!({ "enabled": false, "time": "04:30", "keep": 3, "nextAtMs": null })),
    );
    assert_eq!(body(&line), json!({ "enabled": false, "time": "04:30", "keep": 3, "folder": "" }));
    assert_eq!(backup.message.label(), "Saved.");
    assert_eq!(backup.next_label.label(), "Daily backup is off.");
    assert_eq!((backup.hour.text().as_str(), backup.minute.text().as_str()), ("04", "30"));
    assert!(!backup.refresh_timer.is_set());

    // 4. Custom folder shows Default folder row; Use returns to default.
    backup.set_active(false).unwrap();
    backup.set_active(true).unwrap();
    backup.reply(
        BACKUP,
        200,
        &backup_status(json!({ "folder": "/srv/asb-test/backups", "path": "/srv/asb-test/backups", "lastError": null, "files": [] })),
    );
    assert_eq!(backup.folder_row.subtitle().as_deref(), Some("/srv/asb-test/backups"));
    assert!(backup.default_row.get_visible());
    assert_eq!(backup.default_row.subtitle().as_deref(), Some("~/.config/asb-test/usage/backups"));
    assert!(!backup.last_error.get_visible() && !backup.files.get_visible() && backup.empty.get_visible());
    backup.use_default.emit_clicked();
    assert!(!backup.default_row.get_visible());
    assert_eq!(backup.folder_row.subtitle().as_deref(), Some("~/.config/asb-test/usage/backups"));

    // 5. Back up now keeps unsaved edits.
    backup.keep.set_value(7.0);
    backup.backup_now.emit_clicked();
    assert_eq!(backup.message.label(), "Backing up…");
    let made = json!({ "name": "asb-usage-atlas-5eed0c0d-2026-10-27.json", "path": format!("{default}/x.json"), "machines": 3, "hours": 3071 });
    let line = backup.reply(BACKUP_NOW, 200, &backup_status(json!({ "lastError": null, "made": made })));
    assert_eq!(body(&line), json!({}));
    assert_eq!(
        backup.message.label(),
        "Saved the usage of 3 machines (3,071 hours) to asb-usage-atlas-5eed0c0d-2026-10-27.json."
    );
    assert_eq!(backup.keep.value() as i32, 7);

    // A status that keeps the form still sets the folder rows: the engine can have another default folder.
    backup.backup_now.emit_clicked();
    let made = json!({ "name": "x.json", "path": "/srv/asb-test/new/x.json", "machines": 1, "hours": 1 });
    let status =
        json!({ "defaultPath": "/srv/asb-test/new", "path": "/srv/asb-test/new", "lastError": null, "made": made });
    backup.reply(BACKUP_NOW, 200, &backup_status(status));
    assert_eq!(backup.folder_row.subtitle().as_deref(), Some("/srv/asb-test/new"));
    assert_eq!(backup.folder_row.tooltip_text().as_deref(), Some("/srv/asb-test/new"));
    assert!(!backup.default_row.get_visible());
    assert_eq!(backup.keep.value() as i32, 7);

    // 6. Errors, missing made, failed first load with Retry, late reply after hide.
    backup.apply.emit_clicked();
    backup.reply(BACKUP_SETTINGS, 400, &json!({ "error": "This folder does not exist." }));
    assert_eq!(backup.message.label(), "This folder does not exist.");
    assert_eq!(backup.keep.value() as i32, 7);
    assert!(!backup.retry.get_visible());

    backup.backup_now.emit_clicked();
    backup.reply(BACKUP_NOW, 200, &backup_status(json!({})));
    assert_eq!(backup.message.label(), "The usage backup response is not valid. Try again.");

    backup.set_active(false).unwrap();
    backup.set_active(true).unwrap();
    backup.reply(BACKUP, 500, &json!({}));
    assert!(backup.retry.get_visible() && backup.retry.get_sensitive() && !backup.settings.get_sensitive());
    assert!(backup.export_button.get_sensitive() && backup.import_button.get_sensitive());
    backup.export_button.emit_clicked();
    backup.page.owner.choose(Ok(gio::File::for_path("/srv/asb-test/usage.json")));
    backup.page.owner.finish_file_job(Ok("Exported.".into()));
    assert!(backup.retry.get_visible() && backup.retry.get_sensitive());
    backup.retry.emit_clicked();
    assert!(!backup.retry.get_visible());
    backup.set_active(false).unwrap();
    backup.reply(BACKUP, 200, &backup_status(json!({ "keep": 9 })));
    assert_ne!(backup.keep.value() as i32, 9);

    // 7. Folder chooser, Open folder, Export, Import, and cancel on hide.
    backup.set_active(true).unwrap();
    backup.reply(BACKUP, 200, &backup_status(json!({})));
    let temporary = tempfile::tempdir().unwrap();
    let temp_str = temporary.path().to_string_lossy().to_string();
    backup.choose_folder.emit_clicked();
    backup.page.owner.choose(Ok(gio::File::for_path(temporary.path())));
    assert!(backup.default_row.get_visible());
    assert_eq!(backup.folder_row.subtitle().as_deref(), Some(short_home_path(&temp_str, &home_folder()).as_str()));

    backup.choose_folder.emit_clicked();
    backup.page.owner.choose(Ok(gio::File::for_uri("https://example.invalid/b")));
    assert_eq!(backup.message.label(), "Choose a local folder.");
    backup.message.set_label("");
    backup.choose_folder.emit_clicked();
    backup.page.owner.choose(Err(glib::Error::new(gtk::DialogError::Dismissed, "Dismissed")));
    assert_eq!(backup.message.label(), "");
    assert!(!backup.is_loading.get());

    backup.open_folder.emit_clicked();
    assert_eq!(backup.page.owner.launches.borrow()[0].0.as_deref(), Some(temporary.path()));
    backup.page.owner.finish_launch(Err(glib::Error::new(gio::IOErrorEnum::NotSupported, "No handler")));
    assert_eq!(backup.message.label(), "Cannot open the folder.");
    backup.use_default.emit_clicked();
    backup.open_folder.emit_clicked();
    assert_eq!(backup.page.owner.launches.borrow()[0].0.as_deref(), Some(PathBuf::from(&default).as_path()));
    backup.page.owner.finish_launch(Ok(()));

    let target = temporary.path().join("asb-usage-2026-10-27.json");
    backup.export_button.emit_clicked();
    assert_eq!(
        backup.page.owner.initial_names.borrow().last().unwrap().as_deref(),
        Some(usage_export_name(NOW as f64).as_str())
    );
    backup.page.owner.choose(Ok(gio::File::for_path(&target)));
    assert_eq!((backup.message.label().as_str(), backup.is_loading.get()), ("Exporting…", true));
    backup
        .page
        .owner
        .finish_file_job(Ok("Saved the usage of 2 machines (4 hours) to asb-usage-2026-10-27.json.".into()));
    assert_eq!(backup.message.label(), "Saved the usage of 2 machines (4 hours) to asb-usage-2026-10-27.json.");
    assert!(!backup.is_loading.get());

    backup.import_button.emit_clicked();
    let (filters, default_filter) = backup.page.owner.chooser_filters.borrow().last().unwrap().clone();
    assert_eq!(
        (filters, default_filter),
        (vec!["ASB usage files".into(), "All files".into()], Some("ASB usage files".into()))
    );
    backup.page.owner.choose(Ok(gio::File::for_path(&target)));
    assert_eq!(backup.message.label(), "Importing…");
    // BPM-311: refresh timer firing during a file job does nothing.
    let waiting_before = backup.page.engine.waiting();
    backup.refresh_now().unwrap();
    assert_eq!(backup.page.engine.waiting(), waiting_before);
    backup.page.owner.finish_file_job(Err("This file is not an ASB usage export.".into()));
    assert_eq!(backup.message.label(), "This file is not an ASB usage export.");

    // Hide cancels open dialog.
    backup.export_button.emit_clicked();
    let cancellable = backup.page.owner.cancellables.borrow().last().unwrap().clone();
    assert!(!cancellable.is_cancelled());
    backup.set_active(false).unwrap();
    assert!(cancellable.is_cancelled() && !backup.is_loading.get());
}

// Features

fn features_reply() -> Value {
    json!({
        "features": [
            { "id": "phone-answers", "name": "Phone answers", "detail": "Claude hook is on.", "state": "on", "page": "phone", "switch": true },
            { "id": "bridge", "name": "ASB Bridge", "detail": "Install from Profiles.", "state": "off", "page": "profiles", "switch": false },
            { "id": "pi-sessions", "name": "Pi sessions", "detail": "Some installs need update.", "state": "partial", "page": null, "switch": true },
            { "id": "agy-sessions", "name": "Antigravity sessions", "detail": "Install agy first.", "state": "unavailable", "page": null, "switch": true },
            { "id": "phone", "name": "Phone access", "detail": "Running on port 4630.", "state": "on", "page": "phone", "switch": false },
            { "id": "panel", "name": "Top-bar panel", "detail": "Off.", "state": "off", "page": null, "switch": true },
            { "id": "group", "name": "Machine group", "detail": "Not in a group.", "state": "off", "page": "machines", "switch": false },
            { "id": "connector", "name": "AI accounts", "detail": "1 paired.", "state": "on", "page": "ai-accounts", "switch": false }
        ]
    })
}

struct Features {
    page: Page,
    editor: Rc<FeaturesEditor>,
}

impl std::ops::Deref for Features {
    type Target = FeaturesEditor;

    fn deref(&self) -> &FeaturesEditor {
        &self.editor
    }
}

impl Features {
    fn new() -> Self {
        let page = Page::new(900);
        let editor = FeaturesEditor::new(page.owner.clone(), page.preferences.weak());
        page.preferences.show(editor.widget());
        editor.set_active(true);
        page.settle();
        Self { page, editor }
    }

    fn commands(&self) -> Vec<Vec<String>> {
        self.page.owner.commands.borrow().iter().map(|(args, _)| args.clone()).collect()
    }

    fn answer(&self, reply: Result<Value, &str>) {
        let (_, done) = self.page.owner.commands.borrow_mut().remove(0);
        done(reply.map(object).map_err(str::to_owned));
        self.page.settle();
    }
}

pub fn features_lists_runs_add_and_remove_and_handles_errors() {
    let features = Features::new();
    assert_eq!(features.commands(), vec![vec!["list"]]);
    assert_eq!(list_rows(&features.list).len(), 1);
    assert_eq!(list_rows(&features.list)[0].title(), "Checking features…");
    assert_eq!(features.status_label.label(), "");

    // First list failure updates placeholder.
    features.answer(Err("Cannot load features."));
    assert_eq!(list_rows(&features.list)[0].title(), "Cannot check features.");
    assert!(features.status_label.has_css_class("warning"));

    // Show again retries list.
    features.set_active(false);
    features.set_active(true);
    assert_eq!(list_rows(&features.list)[0].title(), "Checking features…");
    features.answer(Ok(features_reply()));

    let rows = list_rows(&features.list);
    assert_eq!(rows.len(), 8);
    assert!(rows.iter().all(|row| !row.uses_markup() && row.subtitle_lines() == 0));
    let switches = all::<gtk::Switch>(&features.list);
    assert_eq!(switches.len(), 4);
    assert_eq!(
        switches.iter().map(|s| (s.is_active(), s.get_sensitive())).collect::<Vec<_>>(),
        vec![(true, true), (true, true), (false, false), (false, true)]
    );
    assert_eq!(name_of(&switches[0]), "Phone answers");
    assert_eq!(name_of(&switches[3]), "Top-bar panel");
    let open_buttons = all::<gtk::Button>(&features.list);
    assert_eq!(open_buttons.len(), 4);
    assert_eq!(name_of(&open_buttons[0]), "Open ASB Bridge");
    assert_eq!(name_of(&open_buttons[3]), "Open AI accounts");
    assert!(features.commands().is_empty());

    // Turn panel on: switches become insensitive, subtitle is "Turning on…".
    let panel_row = rows[5].clone();
    switches[3].set_active(true);
    assert_eq!(features.commands(), vec![vec!["add", "panel"]]);
    assert_eq!(panel_row.subtitle().as_deref(), Some("Turning on…"));
    assert!(switches.iter().all(|s| !s.get_sensitive()));
    features.answer(Ok(json!({ "results": [{ "id": "panel", "result": "done", "detail": "The extension is on." }] })));
    assert_eq!(features.commands(), vec![vec!["list"]]);
    assert_eq!(features.status_label.label(), "The extension is on.");
    assert!(!features.status_label.has_css_class("warning"));
    assert!(switches.iter().all(|s| !s.get_sensitive()));

    let mut updated = features_reply();
    updated["features"][5]["state"] = json!("on");
    updated["features"][5]["detail"] = json!("On now.");
    features.answer(Ok(updated.clone()));
    // Row reused because keys did not change (BPM-294).
    assert_eq!(list_rows(&features.list)[5], panel_row);
    assert_eq!(panel_row.subtitle().as_deref(), Some("On now."));
    assert_eq!(features.status_label.label(), "The extension is on.");

    // Turn phone-answers off -> failed -> warning & switch reverts after list.
    switches[0].set_active(false);
    assert_eq!(features.commands(), vec![vec!["remove", "phone-answers"]]);
    assert_eq!(rows[0].subtitle().as_deref(), Some("Turning off…"));
    features.answer(Ok(
        json!({ "results": [{ "id": "phone-answers", "result": "failed", "detail": "Cannot write hooks.json." }] }),
    ));
    assert_eq!(features.status_label.label(), "Cannot write hooks.json.");
    assert!(features.status_label.has_css_class("warning"));
    features.answer(Ok(updated));
    assert!(switches[0].is_active());

    // BPM-313: list failure after switch command restores last good list and sensitivity.
    switches[0].set_active(false);
    features.answer(Ok(json!({ "results": [{ "id": "phone-answers", "result": "done", "detail": "Removed." }] })));
    features.answer(Err("List failed."));
    assert!(switches[0].is_active() && switches[0].get_sensitive());
    assert_eq!(rows[0].subtitle().as_deref(), Some("Claude hook is on."));

    // Open button opens section.
    open_buttons[3].emit_clicked();
    assert_eq!(features.page.preferences.shown_sections.borrow().as_slice(), ["ai-accounts"]);

    // Empty list removes placeholder (BPM-295).
    features.set_active(false);
    features.set_active(true);
    features.answer(Ok(json!({ "features": [] })));
    assert!(list_rows(&features.list).is_empty());
}

// Machines

const GROUP: &str = "/api/group";
const GROUP_SETTINGS: &str = "/api/group/settings";
const GROUP_INVITE: &str = "/api/group/invite";
const GROUP_JOIN: &str = "/api/group/join";
const GROUP_REMOVE: &str = "/api/group/remove";
const GROUP_LEAVE: &str = "/api/group/leave";
const GROUP_UPDATE: &str = "/api/group/update";

const JOIN_FP: &str = "3f9a2c71e0b4d58a6c13f7e29b0d4a8851c6e3f70a9b2d4e8c1f5a7b3e6d9c20";

fn join_link() -> String {
    format!(
        "asb://join?v=1&g=7d2e91c4b06fa358&a=lan:192.168.1.10,zerotier:10.147.20.12&p=4630&f={JOIN_FP}&c=Q3vX9kR2mT7wLp4sN8bYc1HfDj6Ga0Ze5Uo&n=atlas"
    )
}

fn alone_machines(changes: Value) -> Value {
    let base = json!({
        "groupId": "",
        "self": { "machineId": "3f9a2c71e0b4d58a", "name": "atlas" },
        "networkEnabled": true,
        "members": [],
        "phones": []
    });
    with(&base, changes)
}

fn grouped_machines(changes: Value) -> Value {
    let base = json!({
        "groupId": "7d2e91c4b06fa358",
        "self": { "machineId": "3f9a2c71e0b4d58a", "name": "atlas" },
        "networkEnabled": true,
        "phones": [{ "name": "Pixel 8" }],
        "members": [
            { "machineId": "3f9a2c71e0b4d58a", "name": "atlas", "isSelf": true, "online": true, "lastOkAtMs": NOW, "addresses": [] },
            { "machineId": "8c41e9d27b3a05f6", "name": "laptop", "online": true, "lastOkAtMs": NOW, "isSelf": false,
              "addresses": [{ "kind": "lan", "address": "192.168.1.24" }, { "kind": "zerotier", "address": "10.147.20.31" }] },
            { "machineId": "51b7f0aa3c8e2d9b", "name": "studio", "online": false, "lastOkAtMs": 0, "isSelf": false,
              "addresses": [{ "kind": "zerotier", "address": "10.147.20.77" }] }
        ]
    });
    with(&base, changes)
}

struct Machines {
    page: Page,
    editor: Rc<MachinesEditor>,
}

impl std::ops::Deref for Machines {
    type Target = MachinesEditor;

    fn deref(&self) -> &MachinesEditor {
        &self.editor
    }
}

impl Machines {
    fn new() -> Self {
        let page = Page::new(900);
        let editor = MachinesEditor::new(page.owner.clone(), page.preferences.weak());
        page.preferences.show(editor.widget());
        editor.set_active(true).unwrap();
        page.settle();
        Self { page, editor }
    }

    #[track_caller]
    fn reply_group(&self, value: Value) {
        self.page.engine.reply(GROUP, 200, &value);
        if self.page.engine.has_request(BRIDGE) {
            self.page.engine.reply(BRIDGE, 200, &json!({ "api": 1, "machines": [] }));
        }
        self.page.settle();
    }

    #[track_caller]
    fn reply(&self, route: &str, status: u16, value: &Value) -> String {
        let line = self.page.engine.reply(route, status, value);
        self.page.settle();
        line
    }

    fn message_text(&self) -> String {
        if self.message.get_visible() { self.message.label().into() } else { String::new() }
    }
}

pub fn machines_flows_dialogs_timer_and_invite_join() {
    let clock = FixedClock::new(NOW);
    let machines = Machines::new();
    let link = join_link();

    assert!(!machines.body.get_visible());
    assert_eq!(machines.message.label(), "Loading the machine group…");
    machines.reply(GROUP, 500, &json!({}));
    machines.reply(BRIDGE, 200, &json!({ "api": 1, "machines": [] }));
    assert!(machines.retry.get_visible());
    machines.retry.emit_clicked();
    machines.reply(GROUP, 200, &alone_machines(json!({})));
    assert!(machines.body.get_visible() && !machines.retry.get_visible() && !machines.message.get_visible());
    assert_eq!(machines.self_row.title(), "atlas");
    assert_eq!(machines.self_row.subtitle().as_deref(), Some("ID 3f9a2c71\nASB: not known yet"));
    assert!(
        machines.alone.get_visible()
            && !machines.off.get_visible()
            && machines.join_open.get_visible()
            && !machines.leave_button.get_visible()
    );
    assert!(machines.poll_timer.is_set());

    // Hide stops poll timer.
    machines.set_active(false).unwrap();
    assert!(!machines.poll_timer.is_set());
    machines.set_active(true).unwrap();
    machines.reply_group(grouped_machines(json!({})));
    let rows = list_rows(&machines.others);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].title(), "laptop");
    assert!(!rows[0].has_css_class("dim-label") && rows[1].has_css_class("dim-label"));
    assert_eq!(
        machines.phones.label(),
        "Phones in the group: Pixel 8. A phone paired on one machine works with all of them."
    );
    assert!(
        !machines.auto_update.get_visible() && machines.board_sync_box.get_visible() && machines.board_sync.is_active()
    );

    // Poll with same rows keeps them and focus.
    let remove_studio =
        all::<gtk::Button>(&rows[1]).into_iter().find(|b| b.label().as_deref() == Some("Remove")).unwrap();
    assert_eq!(name_of(&remove_studio), "Remove studio");
    assert!(remove_studio.grab_focus());
    machines.poll();
    machines.reply_group(grouped_machines(json!({})));
    assert_eq!(list_rows(&machines.others)[1], rows[1]);
    assert_eq!(
        gtk::prelude::GtkWindowExt::focus(machines.page.window()).as_ref(),
        Some(remove_studio.upcast_ref::<gtk::Widget>())
    );

    // boardSync toggle posts only boardSync.
    machines.board_sync.set_active(false);
    let line = machines.reply(GROUP_SETTINGS, 200, &grouped_machines(json!({ "boardSync": false })));
    assert_eq!(body(&line), json!({ "boardSync": false }));
    machines.reply(GROUP, 200, &grouped_machines(json!({ "boardSync": false })));
    assert_eq!(machines.message_text(), "Pins and marks stay on this machine.");

    // Network off disables Add/Join and Open Phone settings calls show_section("phone").
    machines.set_active(false).unwrap();
    machines.set_active(true).unwrap();
    machines.reply_group(alone_machines(json!({ "networkEnabled": false })));
    assert!(machines.off.get_visible() && !machines.add_button.get_sensitive() && !machines.join_open.get_sensitive());
    machines.phone_button.emit_clicked();
    assert_eq!(machines.page.preferences.shown_sections.borrow().as_slice(), ["phone"]);

    // Invite flow: QR, link, fingerprint, poll join, expiry.
    machines.set_active(false).unwrap();
    machines.set_active(true).unwrap();
    machines.reply_group(alone_machines(json!({})));
    let expires = NOW + 600_000;
    machines.add_button.emit_clicked();
    machines.reply(GROUP_INVITE, 200, &json!({ "link": link, "fingerprint": JOIN_FP, "expiresAtMs": expires }));
    assert!(machines.invite_box.get_visible() && !machines.actions.get_visible());
    assert_eq!(machines.link.label(), link);
    assert_eq!(machines.own_fingerprint.label(), group_fingerprint(JOIN_FP));
    assert_eq!(name_of(&machines.own_fingerprint), "Certificate fingerprint");
    assert_eq!(name_of(&machines.qr), "Machine join QR code");
    assert_eq!(machines.invite_help.label(), machine_invite_text(expires as f64).unwrap());
    assert_eq!(
        (machines.qr.get_visible(), machines.qr_help.get_visible()),
        (qr_matrix(&link).is_some(), qr_matrix(&link).is_none())
    );
    machines.poll();
    let one_member = grouped_machines(json!({ "members": [grouped_machines(json!({}))["members"][0].clone()] }));
    machines.reply_group(one_member);
    assert!(machines.invite_box.get_visible());
    machines.poll();
    let two_members = grouped_machines(json!({
        "members": [grouped_machines(json!({}))["members"][0].clone(), grouped_machines(json!({}))["members"][1].clone()]
    }));
    machines.reply_group(two_members);
    assert!(!machines.invite_box.get_visible() && machines.actions.get_visible());
    assert_eq!(machines.message_text(), "Joined: laptop");

    // Invite expiry
    machines.set_active(false).unwrap();
    machines.set_active(true).unwrap();
    machines.reply_group(alone_machines(json!({})));
    machines.add_button.emit_clicked();
    machines.reply(GROUP_INVITE, 200, &json!({ "link": link, "fingerprint": JOIN_FP, "expiresAtMs": expires }));
    drop(clock);
    let _clock2 = FixedClock::new(expires);
    machines.poll();
    machines.reply(BRIDGE, 200, &json!({ "api": 1, "machines": [] }));
    assert!(!machines.invite_box.get_visible());
    assert_eq!(machines.message_text(), "This join link has expired. Select Add a machine to make a new one.");

    // Join flow: invalid link, valid link, checkbox reset, error keeps panel, success joins.
    machines.join_open.emit_clicked();
    assert!(machines.join_box.get_visible() && !machines.actions.get_visible());
    assert_eq!(machines.join_name.text(), "atlas");
    machines.join_link.set_text("https://example.com/not-a-link");
    assert!(
        machines.not_link.get_visible() && !machines.compare.get_visible() && !machines.join_button.get_sensitive()
    );
    machines.join_link.set_text(&format!("{link}\n"));
    assert!(!machines.not_link.get_visible() && machines.compare.get_visible());
    assert_eq!(machines.compare_heading.label(), "Does atlas show this fingerprint?");
    assert_eq!(machines.inviter_fingerprint.label(), group_fingerprint(JOIN_FP));
    assert!(!machines.same.is_active() && !machines.join_button.get_sensitive());
    machines.same.set_active(true);
    assert!(machines.join_button.get_sensitive());
    machines.join_name.set_text("bad name");
    assert!(!machines.join_button.get_sensitive());
    machines.join_name.set_text(" laptop ");
    assert!(machines.join_button.get_sensitive());
    machines.join_button.emit_clicked();
    let line = machines.reply(GROUP_JOIN, 400, &json!({ "error": "This name is taken. Try the name laptop-2." }));
    assert_eq!(body(&line), json!({ "link": link, "name": "laptop" }));
    assert!(machines.join_box.get_visible() && machines.join_button.get_sensitive());
    assert_eq!(machines.message_text(), "This name is taken. Try the name laptop-2.");
    machines.join_link.set_text(&link);
    assert!(!machines.same.is_active());
    machines.same.set_active(true);
    machines.join_button.emit_clicked();
    machines.reply(GROUP_JOIN, 200, &json!({ "joined": true }));
    assert!(!machines.join_box.get_visible());
    machines.reply(GROUP, 200, &grouped_machines(json!({})));
    assert_eq!(machines.message_text(), "Joined the group of atlas.");

    // Remove and Leave confirmation dialogs.
    let studio_remove = all::<gtk::Button>(&list_rows(&machines.others)[1])
        .into_iter()
        .find(|b| b.label().as_deref() == Some("Remove"))
        .unwrap();
    studio_remove.emit_clicked();
    machines.page.settle();
    let dialog = machines.dialog().unwrap();
    assert_eq!(dialog.heading().as_deref(), Some("Remove studio?"));
    assert_eq!(dialog.body(), machine_confirm_body(&["laptop".into()], "studio"));
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    assert_eq!(dialog.response_appearance("remove"), adw::ResponseAppearance::Destructive);
    dialog.emit_by_name::<()>("response", &[&"cancel"]);
    dialog.force_close();
    machines.page.settle();
    assert!(machines.dialog().is_none());

    studio_remove.emit_clicked();
    machines.page.settle();
    let dialog = machines.dialog().unwrap();
    dialog.emit_by_name::<()>("response", &[&"remove"]);
    dialog.force_close();
    let line = machines.reply(GROUP_REMOVE, 200, &json!({}));
    assert_eq!(body(&line), json!({ "machineId": "51b7f0aa3c8e2d9b" }));
    machines.reply(GROUP, 200, &grouped_machines(json!({})));
    assert_eq!(machines.message_text(), "studio was removed from the group.");

    machines.leave_button.emit_clicked();
    machines.page.settle();
    let dialog = machines.dialog().unwrap();
    assert_eq!(dialog.heading().as_deref(), Some("Leave the group?"));
    dialog.emit_by_name::<()>("response", &[&"leave"]);
    dialog.force_close();
    machines.reply(GROUP_LEAVE, 200, &json!({}));
    machines.reply(GROUP, 200, &grouped_machines(json!({})));
    assert_eq!(machines.message_text(), "This machine left the group.");

    // Hiding closes an open dialog.
    machines.leave_button.emit_clicked();
    machines.page.settle();
    assert!(machines.dialog().is_some());
    machines.set_active(false).unwrap();
    machines.page.settle();
    assert!(machines.dialog().is_none());
}

pub fn machines_updates_machines_and_sets_automatic_updates() {
    let _clock = FixedClock::new(NOW);
    let machines = Machines::new();
    let idle = json!({ "state": "idle", "error": "" });
    let running = json!({ "state": "running", "error": "" });
    let build_a = "a".repeat(40);
    let build_b = "b".repeat(40);
    let make_group = |own_change: Value, laptop_change: Value, extra: Value| {
        let own = json!({ "machineId": "3f9a2c71e0b4d58a", "name": "atlas", "canUpdate": true, "update": idle,
            "asbVersion": "1.26.0", "asbBuild": build_a, "asbBuildAtMs": 2000 });
        let atlas = with(&own, json!({ "isSelf": true, "online": true, "lastOkAtMs": NOW, "addresses": [] }));
        let laptop = with(
            &atlas,
            json!({ "machineId": "8c41e9d27b3a05f6", "name": "laptop", "isSelf": false, "asbBuild": build_b, "asbBuildAtMs": 1000 }),
        );
        let studio = with(
            &laptop,
            json!({ "machineId": "51b7f0aa3c8e2d9b", "name": "studio", "online": false, "canUpdate": false, "lastOkAtMs": 0 }),
        );
        with(
            &json!({
                "groupId": "7d2e91c4b06fa358",
                "self": own,
                "networkEnabled": true,
                "phones": [],
                "boardSync": true,
                "autoUpdate": false,
                "members": [with(&atlas, own_change), with(&laptop, laptop_change), studio]
            }),
            extra,
        )
    };

    machines.reply_group(make_group(json!({}), json!({}), json!({})));
    let rows = list_rows(&machines.others);
    let update = all::<gtk::Button>(&rows[0]).into_iter().find(|b| b.label().as_deref() == Some("Update")).unwrap();
    assert_eq!(name_of(&update), "Update laptop");

    // Update other machine: no dialog, message clears when finished.
    update.emit_clicked();
    assert!(machines.dialog().is_none() && !update.get_sensitive());
    let line = machines.reply(GROUP_UPDATE, 200, &make_group(json!({}), json!({ "update": running }), json!({})));
    assert_eq!(body(&line), json!({ "machineId": "8c41e9d27b3a05f6" }));
    machines.reply(GROUP, 200, &make_group(json!({}), json!({ "update": running }), json!({})));
    assert_eq!(machines.message_text(), "Updating laptop…");
    machines.poll();
    machines.reply_group(make_group(json!({}), json!({ "asbBuild": build_a, "asbBuildAtMs": 2000 }), json!({})));
    assert_eq!(machines.message_text(), "");

    // Own machine update: lost connection hidden for 600s, error after expiry.
    let newer = json!({ "asbVersion": "1.27.0" });
    machines.poll();
    machines.reply_group(make_group(json!({}), newer.clone(), json!({})));
    assert!(machines.self_update.get_visible());
    assert_eq!(name_of(&machines.self_update), "Update atlas");
    machines.self_update.emit_clicked();
    machines.reply(GROUP_UPDATE, 500, &json!({}));
    assert_eq!(machines.message_text(), "Updating atlas…");
    assert!(!machines.retry.get_visible());
    machines.poll();
    machines.reply_group(make_group(json!({ "update": running }), newer.clone(), json!({})));
    machines.poll();
    machines.reply(GROUP, 500, &json!({}));
    machines.reply(BRIDGE, 200, &json!({ "api": 1, "machines": [] }));
    assert_eq!(machines.message_text(), "Updating atlas…");

    // After 600s grace expires, lost connection is an error again.
    machines.own_update_ends.set(Some(Instant::now() - Duration::from_secs(1)));
    machines.poll();
    machines.reply(GROUP, 500, &json!({}));
    machines.reply(BRIDGE, 200, &json!({ "api": 1, "machines": [] }));
    assert_eq!(machines.message_text(), MACHINE_GROUP_LOST);

    // Good read with finished update clears message.
    machines.poll();
    machines.reply_group(make_group(newer.clone(), newer.clone(), json!({})));
    assert!(!machines.self_update.get_visible());

    // autoUpdate switch posts only autoUpdate.
    assert!(machines.auto_update.get_visible() && !machines.auto_update.is_active());
    machines.auto_update.set_active(true);
    let line = machines.reply(GROUP_SETTINGS, 200, &make_group(json!({}), json!({}), json!({ "autoUpdate": true })));
    assert_eq!(body(&line), json!({ "autoUpdate": true }));
    machines.reply(GROUP, 200, &make_group(json!({}), json!({}), json!({ "autoUpdate": true })));
    assert_eq!(machines.message_text(), "This machine updates ASB automatically.");
}

// PreferencesWindow

pub fn preferences_window_sections_navigation_escape_and_lazy_editors() {
    let _settings = Settings::new();
    let board = Board::shown();
    board.engine.say(SOURCES, &json!({ "revision": revision("a"), "sources": [main_source(json!({}))] }));
    board.engine.say(BRIDGE, &json!({ "api": 1, "machines": [] }));
    board.engine.say(PHONE, &running_status(json!({})));
    board.engine.say(FILES, &json!({ "count": 0, "bytes": 0 }));
    board.engine.say(GROUP, &alone_machines(json!({})));
    board.engine.say(BACKUP, &backup_status(json!({})));

    board.window.open_preferences();
    let preferences = board.window.preferences().unwrap();
    settle(preferences.window());
    assert!(preferences.is_open());

    // 8 sections in the exact order in both section_list and stack.
    let expected = ["Sessions", "Appearance", "Profiles", "Phone", "AI accounts", "Machines", "Usage", "Features"];
    let list_titles: Vec<String> = list_rows(&preferences.section_list).into_iter().map(|r| r.title().into()).collect();
    let pages = preferences.stack.pages();
    let stack_titles: Vec<String> = (0..pages.n_items())
        .filter_map(|i| pages.item(i)?.downcast::<gtk::StackPage>().ok()?.title().map(Into::into))
        .collect();
    assert_eq!(list_titles, expected);
    assert_eq!(stack_titles, expected);
    assert_eq!(name_of(&preferences.section_list), "Preferences sections");
    assert_eq!(name_of(&preferences.stack), "Preferences sections");
    assert_eq!(name_of(&preferences.back), "Back");

    // Lazy creation: none created yet.
    assert!(preferences.profiles_editor().is_none());
    assert!(preferences.phone_editor().is_none());
    assert!(preferences.ai_accounts_editor().is_none());
    assert!(preferences.machines_editor().is_none());
    assert!(preferences.usage_editor().is_none());
    assert!(preferences.features_editor().is_none());

    // Selecting Profiles creates Profiles editor, sets shows_profiles, and populates profiles_report.
    preferences.stack.set_visible_child_name("profiles");
    settle(preferences.window());
    assert!(preferences.shows_profiles());
    assert!(preferences.profiles_editor().is_some());
    wait_until(|| preferences.profiles_report().is_some_and(|r| r.revision.as_deref() == Some(revision("a").as_str())));
    let profiles_editor = preferences.profiles_editor().unwrap();
    profiles_editor.open_source(&object(main_source(json!({})))).unwrap();
    settle(preferences.window());
    // Escape while profile dialog is mapped returns Proceed (leaves Preferences open).
    assert_eq!(preferences.window_key(gdk::Key::Escape, gdk::ModifierType::empty()), glib::Propagation::Proceed);
    assert!(preferences.is_open());
    profiles_editor.dialog().unwrap().dialog.force_close();
    settle(preferences.window());

    // Switch through remaining lazy editors.
    for section in ["phone", "ai-accounts", "machines", "usage", "features"] {
        preferences.stack.set_visible_child_name(section);
        settle(preferences.window());
    }
    assert!(preferences.phone_editor().is_some());
    assert!(preferences.ai_accounts_editor().is_some());
    assert!(preferences.machines_editor().is_some());
    assert!(preferences.usage_editor().is_some());
    assert!(preferences.features_editor().is_some());

    // Narrow layout (420x560): shows section list, activating a row shows section + Back button, Escape goes back, Escape again hides.
    preferences.window().set_default_size(420, 560);
    wait_until(|| preferences.is_narrow() && preferences.pages.visible_child_name().as_deref() == Some("list"));
    assert!(!preferences.back.get_visible());
    assert_eq!(preferences.title.title(), "Preferences");
    preferences.show_section("machines");
    settle(preferences.window());
    assert_eq!(preferences.pages.visible_child_name().as_deref(), Some("section"));
    assert_eq!(preferences.title.title(), "Machines");
    assert!(preferences.back.get_visible());
    assert_eq!(
        gtk::prelude::GtkWindowExt::focus(preferences.window()).as_ref(),
        Some(preferences.back.upcast_ref::<gtk::Widget>())
    );
    // Ctrl+Escape does nothing.
    assert_eq!(preferences.window_key(gdk::Key::Escape, gdk::ModifierType::CONTROL_MASK), glib::Propagation::Proceed);
    assert_eq!(preferences.pages.visible_child_name().as_deref(), Some("section"));
    // Plain Escape in narrow section goes back to list.
    assert_eq!(preferences.window_key(gdk::Key::Escape, gdk::ModifierType::empty()), glib::Propagation::Stop);
    settle(preferences.window());
    assert_eq!(preferences.pages.visible_child_name().as_deref(), Some("list"));
    assert!(!preferences.back.get_visible());
    assert_eq!(preferences.title.title(), "Preferences");
    // Plain Escape in narrow list hides Preferences.
    assert_eq!(preferences.window_key(gdk::Key::Escape, gdk::ModifierType::empty()), glib::Propagation::Stop);
    wait_until(|| !preferences.is_open());

    // Reopen and resize wide: back hides, section shows.
    board.window.open_preferences();
    settle(preferences.window());
    assert!(preferences.is_open());
    preferences.window().set_default_size(780, 560);
    wait_until(|| !preferences.is_narrow() && preferences.pages.visible_child_name().as_deref() == Some("section"));
    assert!(!preferences.back.get_visible());
    assert_eq!(preferences.title.title(), "Preferences");

    // Closing the board disposes Preferences and frees the window and all editors.
    let weak_widgets: Vec<glib::WeakRef<gtk::Widget>> = vec![
        preferences.window().clone().upcast::<gtk::Widget>().downgrade(),
        preferences.profiles_editor().unwrap().widget().clone().upcast::<gtk::Widget>().downgrade(),
        preferences.phone_editor().unwrap().widget().clone().upcast::<gtk::Widget>().downgrade(),
        preferences.ai_accounts_editor().unwrap().widget().clone().upcast::<gtk::Widget>().downgrade(),
        preferences.machines_editor().unwrap().widget().clone().upcast::<gtk::Widget>().downgrade(),
        preferences.usage_editor().unwrap().widget().clone().upcast::<gtk::Widget>().downgrade(),
        preferences.features_editor().unwrap().widget().clone().upcast::<gtk::Widget>().downgrade(),
    ];
    drop(profiles_editor);
    drop(preferences);
    board.window.close();
    drop(board);
    wait_until(|| weak_widgets.iter().all(|w| w.upgrade().is_none()));
}

pub fn preferences_window_reconnect_and_inbox_update_editors() {
    let _settings = Settings::new();
    let board = Board::shown();
    board.engine.say(SOURCES, &json!({ "revision": revision("a"), "sources": [main_source(json!({}))] }));
    board.engine.say(BRIDGE, &json!({ "api": 1, "machines": [] }));
    board.engine.say(PHONE, &running_status(json!({})));

    board.window.open_preferences();
    let preferences = board.window.preferences().unwrap();
    settle(preferences.window());
    preferences.stack.set_visible_child_name("profiles");
    settle(preferences.window());
    wait_until(|| preferences.profiles_report().is_some_and(|r| r.revision.as_deref() == Some(revision("a").as_str())));

    // UI report carries profilesRevision and profilesDirty.
    board.window.report_ui();
    wait_until(|| board.engine.requests().iter().any(|line| line.contains(&revision("a"))));

    // Reconnect updates base on editors and observe_revision triggers refresh on the new engine.
    let second = Engine::new();
    second.say("/api/dashboard", &dashboard(json!({ "sourcesRevision": revision("b") })));
    second.say(SOURCES, &json!({ "revision": revision("b"), "sources": [main_source(json!({}))] }));
    second.say(BRIDGE, &json!({ "api": 1, "machines": [] }));
    board.window.reconnect(&second.base);
    wait_until(|| preferences.profiles_report().is_some_and(|r| r.revision.as_deref() == Some(revision("b").as_str())));

    // Inbox update reaches ai_accounts_editor without panicking.
    preferences.stack.set_visible_child_name("ai-accounts");
    settle(preferences.window());
    board.window.show_inbox(&[json!({
        "label": "work",
        "app": "chatgpt",
        "appName": "ChatGPT",
        "title": "Work",
        "waiting": 2,
        "oldestAtMs": NOW,
        "from": ["one"]
    })]);
    settle(preferences.window());
    board.window.close();
}

/// The real Preferences window of a board, with all replies of its sections
fn board_with_preferences() -> (Board, Rc<asb_board::prefs::window::PreferencesWindow>) {
    let board = Board::shown();
    let long = json!({ "id": "other", "label": "A profile with a long name", "dataDir": "/example/folder/with/a/long/path/of/a/profile" });
    let sources = [main_source(json!({})), other_source(long)];
    board.engine.say(SOURCES, &json!({ "revision": revision("a"), "sources": sources }));
    board.engine.say(BRIDGE, &json!({ "api": 1, "machines": [] }));
    board.engine.say(PHONE, &running_status(json!({})));
    board.engine.say(FILES, &json!({ "count": 0, "bytes": 0 }));
    board.engine.say(GROUP, &grouped_machines(json!({})));
    board.engine.say(BACKUP, &backup_status(json!({})));
    board.window.open_preferences();
    let preferences = board.window.preferences().unwrap();
    settle(preferences.window());
    (board, preferences)
}

/// The window parts of `test_ai_accounts_and_phone_in_both_orders_and_narrow_navigation`,
/// `test_preferences_sections_reuse_lazy_profiles_theme_and_narrow_layout`, and
/// `test_preferences_machines_page_flows_dialogs_timer_and_narrow_section`
pub fn only_the_shown_page_of_preferences_is_active() {
    let _settings = Settings::new();
    let (board, preferences) = board_with_preferences();
    let show = |section: &str| {
        preferences.stack.set_visible_child_name(section);
        settle(preferences.window());
    };
    let count = |path: &str| board.engine.count(path);

    // A reply that comes after the change is dropped, and the page reads again.
    board.engine.hold(true);
    show("machines");
    wait_until(|| count(GROUP) == 1);
    show("ai-accounts");
    wait_until(|| count(PHONE) == 1);
    show("sessions");
    let machines = preferences.machines_editor().unwrap();
    let accounts = preferences.ai_accounts_editor().unwrap().connectors.clone();
    let hint = || accounts.messages_row.get_visible();
    let is_running = || (machines.poll_timer.is_set(), accounts.refresh_timer.is_set());
    let before = hint();
    board.engine.hold(false);
    run_for(200);
    assert!(!machines.body.get_visible());
    assert_eq!((hint(), is_running()), (before, (false, false)));

    show("machines");
    wait_until(|| machines.body.get_visible());
    assert_eq!(is_running(), (true, false));
    let reads = count(GROUP);
    advance_clock(Duration::from_secs(5));
    wait_until(|| count(GROUP) == reads + 1);
    show("ai-accounts");
    wait_until(|| hint() != before);
    assert_eq!(is_running(), (false, true));
    advance_clock(Duration::from_secs(11));
    run_for(200);
    assert_eq!(count(GROUP), reads + 1);
    show("sessions");
    assert_eq!(is_running(), (false, false));

    // The narrow section list covers the section, and a closed window shows none.
    for (section, wanted) in [("machines", (true, false)), ("ai-accounts", (false, true))] {
        preferences.window().set_default_size(780, 560);
        wait_until(|| !preferences.is_narrow());
        show(section);
        assert_eq!(is_running(), wanted, "{section}");
        preferences.window().set_default_size(420, 560);
        wait_until(|| preferences.is_narrow());
        settle(preferences.window());
        assert_eq!(preferences.pages.visible_child_name().as_deref(), Some("list"));
        assert_eq!(is_running(), (false, false), "{section} under the list");
        preferences.show_section(section);
        settle(preferences.window());
        assert_eq!(is_running(), wanted, "{section} after the list");
        preferences.close();
        assert_eq!(is_running(), (false, false), "{section} in a closed window");
        board.window.open_preferences();
        settle(preferences.window());
        preferences.show_section(section);
        settle(preferences.window());
        assert_eq!(is_running(), wanted, "{section} after the next open");
    }

    // A draft stays after another section, and after a close and an open.
    preferences.window().set_default_size(780, 560);
    wait_until(|| !preferences.is_narrow());
    show("profiles");
    let profiles = preferences.profiles_editor().unwrap();
    wait_until(|| !profiles.rows().is_empty());
    profiles.open_source(&object(main_source(json!({})))).unwrap();
    settle(preferences.window());
    let name = profiles.dialog().unwrap().name.clone();
    name.set_text("Draft");
    show("machines");
    show("profiles");
    assert_eq!((name.text().as_str(), profiles.is_dirty()), ("Draft", true));
    preferences.close();
    assert!(!preferences.is_open());
    board.window.open_preferences();
    settle(preferences.window());
    run_for(200);
    assert_eq!((name.text().as_str(), profiles.is_dirty()), ("Draft", true));
    assert_eq!(profiles.dialog().unwrap().name, name);
}

/// As in test/preferences-check.py: the smallest width of each section is not larger than the smallest window, and nothing scrolls to the side.
pub fn each_section_of_preferences_fits_the_smallest_window() {
    let _settings = Settings::new();
    let (_board, preferences) = board_with_preferences();
    preferences.window().set_default_size(420, 700);
    wait_until(|| preferences.is_narrow());
    let content = preferences.window().content().unwrap();
    let sections = ["sessions", "appearance", "profiles", "phone", "ai-accounts", "machines", "usage", "features"];
    for section in sections {
        preferences.show_section(section);
        run_for(200);
        settle(preferences.window());
        assert_eq!(preferences.stack.visible_child_name().as_deref(), Some(section));
        let least = content.measure(gtk::Orientation::Horizontal, -1).0;
        assert!(least <= content.width() && content.width() <= 420, "{section}: {least} of {}", content.width());
        let page = preferences.stack.visible_child().unwrap();
        let scrolls = all::<gtk::ScrolledWindow>(&page).into_iter().chain(page.downcast::<gtk::ScrolledWindow>().ok());
        let scrolls: Vec<_> = scrolls.filter(|scroll| scroll.is_mapped()).collect();
        assert!(!scrolls.is_empty(), "{section}");
        for scroll in scrolls {
            let adjustment = scroll.hadjustment();
            assert!(adjustment.upper() <= adjustment.page_size() + 1.0, "{section} scrolls to the side");
            for row in all::<gtk::ListBoxRow>(&scroll).iter().filter(|row| row.is_mapped()) {
                let place = row.compute_bounds(&scroll).unwrap();
                let end = place.x() + place.width();
                assert!(
                    place.x() >= -1.0 && end <= scroll.width() as f32 + 1.0,
                    "{section}: a row from {} to {end}",
                    place.x()
                );
            }
        }
        preferences.go_back();
    }
}
