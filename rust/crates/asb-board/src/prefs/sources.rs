//! Preferences > Profiles: the list of the app profiles, their ASB Bridge state, and the dialog that adds, changes, and removes one.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use asb_core::platform::Platform;
use asb_core::process::error_code;
use gtk::accessible::{Property, State};
use gtk::{gdk, gio, glib, pango};
use serde_json::{Value, json};

use super::window::ProfilesReport;
use super::{Editor, EditorOwner, EditorRequest, FileReply, Preferences, Step, call, run, set_row_label};
use crate::logic::cards::bridge::{
    BRIDGE_INSTALL_FAILED, bridge_action, bridge_detail, bridge_self_apps, bridge_state, bridge_state_line,
    bridge_valid, profile_subtitle,
};
use crate::logic::cards::source_form::{
    PROFILE_CONFLICT, REMOTE_CLAUDE, SOURCE_COLOR_PRESETS, SourceForm, source_edit_values, source_form_body,
    source_revision, user_home,
};
use crate::logic::cards::{SOURCE_PROVIDERS, app_name};
use crate::logic::colors::validate_source_color;
use crate::logic::layout_file::LayoutError;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::net::request::Method;
use crate::ui::callback::{guard, print_error};
use crate::ui::helpers::{
    SHORTCUT_MASK, c_text, hex_color, label, remove_children, rgba, set_accessible_label, set_css_class,
};
use crate::ui::marker::SourceMarker;
use crate::ui::popover::non_autohide_choice;

/// `SOURCE_PROVIDERS.index("claude-desktop-code")`
const CLAUDE: u32 = 1;
const INVALID_BRIDGE: &str = "The ASB Bridge response is not valid. Try again.";

/// A caption that a person can select. An empty one does not show.
fn caption(text: &str) -> gtk::Label {
    let caption = label(text, Some("caption"));
    caption.set_wrap(true);
    caption.set_selectable(true);
    caption.set_visible(!text.is_empty());
    caption
}

fn show_text(label: &gtk::Label, text: &str) {
    label.set_label(c_text(text));
    label.set_visible(!text.is_empty());
}

fn describe(widget: &impl IsA<gtk::Widget>, text: &str) {
    widget.upcast_ref::<gtk::Widget>().update_property(&[Property::Description(c_text(text))]);
}

/// `source["id"] == identity`
fn has_id(source: &Row, identity: &str) -> bool {
    source.text("id") == identity
}

fn is_builtin(source: Option<&Row>) -> bool {
    source.is_some_and(|source| source.truthy("builtin"))
}

/// `source.get(key, True)`
fn is_on(source: &Row, key: &str) -> bool {
    source.get(key).is_none_or(py::truthy)
}

/// `str.splitlines()`
fn split_lines(text: &str) -> Vec<String> {
    let is_end = |char| matches!(char, '\n'..='\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}');
    text.replace("\r\n", "\n").split_terminator(is_end).map(str::to_owned).collect()
}

/// The text of the status line in the dialog
fn source_status(source: &Row) -> String {
    let mut status = py::capitalize(source.text("status"));
    if source.truthy("message") {
        status += &format!(": {}", source.text("message"));
    }
    let builtin = "Default profile: you can edit or turn it off. You cannot remove it.";
    let parts = [status.as_str(), if is_builtin(Some(source)) { builtin } else { "" }];
    let parts = parts.map(|part| part.trim_end_matches(['.', ' ']));
    parts.iter().filter(|part| !part.is_empty()).map(|part| format!("{part}.")).collect::<Vec<_>>().join(" ")
}

/// The home folder of the user with this name, or of this user for an empty name, without the slashes at its end. `home` is the value of `HOME`.
#[cfg(unix)]
fn home_of(name: &str, home: Option<OsString>) -> Option<OsString> {
    use std::os::unix::ffi::OsStringExt;

    let home = match name {
        // `home_dir` of `asb_core` changes a folder name that is not UTF-8. This one reads the account only because there is no `HOME`.
        "" => home.or_else(|| std::env::home_dir().map(Into::into)),
        name => asb_core::platform::home_of_user(name).ok(),
    };
    let mut home = home?.into_vec();
    home.truncate(home.iter().rposition(|byte| *byte != b'/').map_or(0, |last| last + 1));
    Some(OsString::from_vec(home))
}

#[cfg(windows)]
fn home_of(name: &str, _home: Option<OsString>) -> Option<OsString> {
    user_home(name).map(Into::into)
}

/// `os.path.expanduser(text)`
fn expand_user(text: &str, home: Option<OsString>) -> OsString {
    let Some(rest) = text.strip_prefix('~') else { return text.into() };
    let (name, rest) = rest.split_at(rest.find(std::path::is_separator).unwrap_or(rest.len()));
    let Some(mut path) = home_of(name, home) else { return text.into() };
    path.push(rest);
    if path.is_empty() { "/".into() } else { path }
}

/// The folder where the file chooser starts: the folder of the entry, or the folder of its file. `None` when it does not exist, and the line of an
/// error that the baseline does not catch. `home` is the value of `HOME`, also an empty one.
pub fn start_folder(text: &str, is_folder: bool, home: Option<OsString>) -> Result<Option<PathBuf>, String> {
    let text = py::strip(text);
    let path = expand_user(if text.is_empty() { "~" } else { text }, home);
    let bytes = path.as_encoded_bytes();
    if text.is_empty() && bytes.starts_with(b"~") {
        return Err("RuntimeError: Could not determine home directory.".into());
    }
    // `str(Path(path))`: it keeps two slashes at the start, but not three.
    let has_two_slashes = cfg!(unix) && bytes.starts_with(b"//") && !bytes.starts_with(b"///");
    let mut parts: Vec<_> = Path::new(&path).components().filter(|part| *part != Component::CurDir).collect();
    if !is_folder && matches!(parts.last(), Some(Component::Normal(_) | Component::ParentDir)) {
        parts.pop();
    }
    let mut folder = OsString::from(if has_two_slashes { "/" } else { "" });
    folder.push(parts.iter().collect::<PathBuf>());
    let folder = PathBuf::from(if folder.is_empty() { ".".into() } else { folder });
    match folder.metadata() {
        Ok(found) => Ok(found.is_dir().then_some(folder)),
        // The codes for which Python says that there is no such folder, as in `layout_file::exists`
        Err(error) if matches!(error_code(&error).as_str(), "ENOENT" | "ENOTDIR" | "EBADF" | "ELOOP") => Ok(None),
        Err(error) if cfg!(windows) && matches!(error.raw_os_error(), Some(21 | 123 | 1921)) => Ok(None),
        Err(error) => {
            let class = match error.kind() {
                ErrorKind::PermissionDenied => "PermissionError",
                ErrorKind::TimedOut => "TimeoutError",
                _ => "OSError",
            };
            Err(format!("{class}: {}", LayoutError::of_file(&error, &folder)))
        }
    }
}

/// The text of a path for an entry. A name that is not UTF-8 has none: then the error of Python, in which each such byte is a lone surrogate.
pub fn entry_text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| {
        let (mut place, mut bytes) = (0, Vec::<u8>::new());
        for chunk in path.as_os_str().as_encoded_bytes().utf8_chunks() {
            if !bytes.is_empty() && !chunk.valid().is_empty() {
                break;
            }
            place += py::char_len(chunk.valid());
            bytes.extend(chunk.invalid());
        }
        let what = match bytes[..] {
            [byte] => format!("character '\\udc{byte:02x}' in position {place}"),
            _ => format!("characters in position {place}-{}", place + bytes.len() - 1),
        };
        format!("'utf-8' codec can't encode {what}: surrogates not allowed")
    })
}

/// A path in the dialog
struct PathField {
    title: &'static str,
    icon: &'static str,
    chooser_title: &'static str,
    is_folder: bool,
    entry: fn(&ProfileDialog) -> &adw::EntryRow,
}

const PATH_FIELDS: [PathField; 3] = [
    PathField {
        title: "Session folder",
        icon: "folder-open-symbolic",
        chooser_title: "Choose session folder",
        is_folder: true,
        entry: |dialog| &dialog.data_dir,
    },
    PathField {
        title: "Open with",
        icon: "document-open-symbolic",
        chooser_title: "Choose app launcher",
        is_folder: false,
        entry: |dialog| &dialog.launcher,
    },
    PathField {
        title: "Transcript folder",
        icon: "folder-open-symbolic",
        chooser_title: "Choose transcript folder",
        is_folder: true,
        entry: |dialog| &dialog.projects_dir,
    },
];

/// The values of the form, to see if it has changes
#[derive(Clone, Debug, PartialEq, Eq)]
struct FormValues {
    provider: u32,
    name: String,
    data_dir: String,
    launcher: String,
    projects_dir: String,
    is_enabled: bool,
    color: String,
    shows_marker: bool,
    remote_claude: u32,
}

/// The dialog of one profile. The editor makes it on its first use and keeps it.
pub struct ProfileDialog {
    pub dialog: adw::Dialog,
    pub cancel_button: gtk::Button,
    pub save_button: gtk::Button,
    pub title: adw::WindowTitle,
    pub form: adw::PreferencesPage,
    pub message: gtk::Label,
    pub name: adw::EntryRow,
    pub provider: adw::ComboRow,
    pub provider_fixed: adw::ActionRow,
    pub provider_fixed_name: gtk::Label,
    pub enabled: adw::SwitchRow,
    pub bridge_group: adw::PreferencesGroup,
    pub bridge_row: adw::ActionRow,
    pub bridge_icon: gtk::Image,
    pub install_button: gtk::Button,
    pub remote_claude: adw::ComboRow,
    pub remote_claude_note: gtk::Label,
    pub install_result: gtk::Label,
    pub files_group: adw::PreferencesGroup,
    pub data_dir: adw::EntryRow,
    pub launcher: adw::EntryRow,
    pub projects_dir: adw::EntryRow,
    /// The buttons of the session folder and of the launcher
    choose_buttons: [gtk::Button; 2],
    pub launcher_fixed: adw::ActionRow,
    pub color_row: adw::ActionRow,
    pub preset_markers: Vec<SourceMarker>,
    pub source_color: gtk::ColorDialogButton,
    pub show_marker: adw::SwitchRow,
    pub source_id: gtk::Label,
    pub source_status: gtk::Label,
    pub remove_button: gtk::Button,
}

impl ProfileDialog {
    fn new(editor: &Weak<AppSourcesEditor>, owner: &dyn EditorOwner, window: &gtk::Window) -> Self {
        let dialog = adw::Dialog::builder().content_width(560).build();
        let closed = call(editor, AppSourcesEditor::dialog_closed);
        dialog.connect_closed(move |_| closed());
        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.set_show_start_title_buttons(false);
        header.set_show_end_title_buttons(false);
        let button = |text: &str, work: fn(&Rc<AppSourcesEditor>) -> Step| {
            let button = gtk::Button::with_label(text);
            let work = call(editor, work);
            button.connect_clicked(move |_| work());
            button
        };
        let cancel_button = button("Cancel", |editor| editor.cancel_form());
        let save_button = button("Save", |editor| editor.save_source());
        save_button.add_css_class("suggested-action");
        header.pack_start(&cancel_button);
        header.pack_end(&save_button);
        let title = adw::WindowTitle::new("", "");
        header.set_title_widget(Some(&title));
        toolbar.add_top_bar(&header);
        let form = adw::PreferencesPage::new();
        let group = |title: &str| {
            let group = adw::PreferencesGroup::builder().title(title).build();
            form.add(&group);
            group
        };
        let message = caption("");
        message.add_css_class("warning");
        group("").add(&message);

        let fields = group("");
        let name = adw::EntryRow::builder().title("Name").build();
        if let Some(text) = name.delegate().and_downcast::<gtk::Text>() {
            text.set_max_length(80);
        }
        let apps = gtk::StringList::new(&["Codex", "Claude Desktop Code"]);
        let provider = adw::ComboRow::builder().title("App").model(&apps).build();
        let changed = call(editor, |editor| editor.provider_changed());
        provider.connect_selected_notify(move |_| changed());
        let provider_fixed = adw::ActionRow::builder().title("App").build();
        let provider_fixed_name = label("OpenCode", None);
        provider_fixed.add_suffix(&provider_fixed_name);
        let enabled =
            adw::SwitchRow::builder().title("Enabled").subtitle("Show the chats of this profile on the board.").build();
        let rows: [&gtk::Widget; 4] =
            [name.upcast_ref(), provider.upcast_ref(), provider_fixed.upcast_ref(), enabled.upcast_ref()];
        rows.into_iter().for_each(|row| fields.add(row));

        let bridge_group = group("ASB Bridge");
        let bridge_row = adw::ActionRow::builder().use_markup(false).build();
        bridge_row.set_subtitle_lines(0);
        let bridge_icon = gtk::Image::new();
        bridge_row.add_prefix(&bridge_icon);
        let install_button = gtk::Button::builder().valign(gtk::Align::Center).build();
        let install = call(editor, |editor| editor.install_bridge());
        install_button.connect_clicked(move |_| install());
        bridge_row.add_suffix(&install_button);
        bridge_group.add(&bridge_row);
        let remote_claude = adw::ComboRow::builder().title("Remote Claude sessions").use_subtitle(true).build();
        remote_claude.set_model(Some(&gtk::StringList::new(&REMOTE_CLAUDE.map(|choice| choice.title))));
        remote_claude.set_title_lines(0);
        remote_claude.set_subtitle_lines(0);
        set_row_label(&remote_claude, "Remote Claude sessions");
        bridge_group.add(&remote_claude);
        let remote_claude_note = caption(REMOTE_CLAUDE[0].note);
        remote_claude_note.add_css_class("dim-label");
        remote_claude_note.set_wrap_mode(pango::WrapMode::Word);
        remote_claude_note.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
        remote_claude_note.set_xalign(0.0);
        bridge_group.add(&remote_claude_note);
        // The install result is the last item, so the note stays right under its row.
        let install_result = caption("");
        bridge_group.add(&install_result);
        let changed = call(editor, |editor| editor.remote_claude_changed());
        remote_claude.connect_selected_notify(move |_| changed());

        let files_group = group("Files");
        let paths = PATH_FIELDS.each_ref().map(|field| Self::path_row(editor, field));
        let launcher_fixed = adw::ActionRow::builder()
            .title("Open with")
            .subtitle("Not used: an OpenCode session opens in the OpenCode app when it is installed.")
            .build();
        launcher_fixed.set_subtitle_lines(0);
        let [(data_dir, choose_data_dir), (launcher, choose_launcher), (projects_dir, _)] = paths;
        files_group.add(&data_dir);
        files_group.add(&launcher);
        files_group.add(&launcher_fixed);
        files_group.add(&projects_dir);

        let colors = group("Color and dot");
        let color_row = adw::ActionRow::builder().title("Profile color").build();
        let presets = gtk::Box::builder().spacing(4).valign(gtk::Align::Center).build();
        let mut preset_markers = Vec::new();
        for (name, color) in SOURCE_COLOR_PRESETS {
            let marker = SourceMarker::new(owner.host(), &color.into());
            marker.set_valign(gtk::Align::Center);
            marker.add_css_class("asb-preset-swatch");
            let tooltip = format!("{name}: {color}");
            let button = gtk::Button::builder().child(&marker).valign(gtk::Align::Center).tooltip_text(tooltip).build();
            button.add_css_class("flat");
            button.add_css_class("circular");
            set_accessible_label(&button, &format!("Use {name} profile color"));
            let choose = call(editor, move |editor| {
                if let Some(dialog) = editor.dialog() {
                    dialog.source_color.set_rgba(&rgba(color));
                }
                Ok(())
            });
            button.connect_clicked(move |_| choose());
            presets.append(&button);
            preset_markers.push(marker);
        }
        let color_dialog = gtk::ColorDialog::builder().title("Profile color").with_alpha(false).build();
        let source_color = gtk::ColorDialogButton::new(Some(color_dialog));
        source_color.set_valign(gtk::Align::Center);
        let changed = call(editor, |editor| editor.color_changed());
        source_color.connect_rgba_notify(move |_| changed());
        presets.append(&source_color);
        color_row.add_suffix(&presets);
        colors.add(&color_row);
        let show_marker = adw::SwitchRow::builder().title("Show profile dot").build();
        colors.add(&show_marker);

        let identity = group("");
        let source_id = caption("");
        source_id.add_css_class("dim-label");
        let source_status = caption("");
        let remove_button = button("Remove profile", |editor| editor.remove_source());
        remove_button.set_halign(gtk::Align::Start);
        remove_button.add_css_class("destructive-action");
        identity.add(&source_id);
        identity.add(&source_status);
        identity.add(&remove_button);

        for entry in [&name, &data_dir, &launcher, &projects_dir] {
            let changed = call(editor, |editor| editor.form_changed());
            entry.connect_changed(move |_| changed());
        }
        for switch in [&enabled, &show_marker] {
            let changed = call(editor, |editor| editor.form_changed());
            switch.connect_active_notify(move |_| changed());
        }
        toolbar.set_content(Some(&form));
        dialog.set_child(Some(&toolbar));
        if let Some(scroll) = form.first_child().and_downcast::<gtk::ScrolledWindow>() {
            scroll.set_propagate_natural_height(true);
        }
        let keys = gtk::EventControllerKey::new();
        let weak_editor = editor.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(editor) = weak_editor.upgrade() else { return glib::Propagation::Proceed };
            guard(glib::Propagation::Proceed, || editor.dialog_key(key, modifiers))
        });
        dialog.add_controller(keys);
        non_autohide_choice(window, &provider);
        non_autohide_choice(window, &remote_claude);
        Self {
            dialog,
            cancel_button,
            save_button,
            title,
            form,
            message,
            name,
            provider,
            provider_fixed,
            provider_fixed_name,
            enabled,
            bridge_group,
            bridge_row,
            bridge_icon,
            install_button,
            remote_claude,
            remote_claude_note,
            install_result,
            files_group,
            data_dir,
            launcher,
            projects_dir,
            choose_buttons: [choose_data_dir, choose_launcher],
            launcher_fixed,
            color_row,
            preset_markers,
            source_color,
            show_marker,
            source_id,
            source_status,
            remove_button,
        }
    }

    fn path_row(editor: &Weak<AppSourcesEditor>, field: &'static PathField) -> (adw::EntryRow, gtk::Button) {
        let entry = adw::EntryRow::builder().title(field.title).build();
        let button = gtk::Button::builder()
            .icon_name(field.icon)
            .tooltip_text(field.chooser_title)
            .valign(gtk::Align::Center)
            .build();
        button.add_css_class("flat");
        set_accessible_label(&button, field.chooser_title);
        let choose = call(editor, move |editor| {
            editor.choose_path(field);
            Ok(())
        });
        button.connect_clicked(move |_| choose());
        entry.add_suffix(&button);
        (entry, button)
    }

    fn values(&self) -> FormValues {
        FormValues {
            provider: self.provider.selected(),
            name: self.name.text().into(),
            data_dir: self.data_dir.text().into(),
            launcher: self.launcher.text().into(),
            projects_dir: self.projects_dir.text().into(),
            is_enabled: self.enabled.is_active(),
            color: hex_color(&self.source_color.rgba()),
            shows_marker: self.show_marker.is_active(),
            remote_claude: self.remote_claude.selected(),
        }
    }

    fn set_source_status(&self, source: &Row) {
        show_text(&self.source_status, &source_status(source));
    }
}

/// A row of the list
pub struct ProfileRow {
    pub row: adw::ActionRow,
    pub marker: SourceMarker,
    /// The row keeps this box; an update changes only its children: the icon and the word of the Bridge state.
    state: gtk::Box,
    pub state_label: RefCell<Option<gtk::Label>>,
    /// The profile, its Bridge app, and if the Bridge state is known
    shown: RefCell<Option<(Row, Option<Row>, bool)>>,
}

impl ProfileRow {
    fn new(owner: &dyn EditorOwner) -> Rc<Self> {
        let row = adw::ActionRow::builder().activatable(true).use_markup(false).build();
        row.set_title_lines(0);
        row.set_subtitle_lines(0);
        let marker = SourceMarker::new(owner.host(), &"".into());
        marker.set_valign(gtk::Align::Center);
        row.add_prefix(&marker);
        let state = gtk::Box::builder().spacing(6).valign(gtk::Align::Center).build();
        row.add_suffix(&state);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        Rc::new(Self { row, marker, state, state_label: RefCell::default(), shown: RefCell::default() })
    }

    /// The profile that the row shows
    pub fn source(&self) -> Row {
        self.shown.borrow().as_ref().map(|(source, ..)| source.clone()).unwrap_or_default()
    }

    fn is_shown(&self, source: &Row, app: Option<&Row>, is_bridge_known: bool) -> bool {
        self.shown.borrow().as_ref().is_some_and(|(shown_source, shown_app, was_known)| {
            let is_same_app = match (shown_app, app) {
                (Some(shown), Some(app)) => py::equal_maps(shown, app),
                (shown, app) => shown.is_none() && app.is_none(),
            };
            is_same_app && *was_known == is_bridge_known && py::equal_maps(shown_source, source)
        })
    }

    fn update(&self, source: &Row, app: Option<&Row>, is_bridge_known: bool) {
        let row = &self.row;
        row.set_title(c_text(source.text("label")));
        row.set_subtitle(c_text(&profile_subtitle(source)));
        self.marker.set_color(source.get("color").unwrap_or(&"".into()));
        remove_children(&self.state);
        self.state_label.take();
        let is_enabled = source.truthy("enabled");
        let mut state_text = "";
        if is_bridge_known && !is_enabled {
            state_text = "Off";
        } else if let Some(app) = app {
            let state = bridge_state(app.text("state"));
            state_text = state.text;
            let icon = gtk::Image::from_icon_name(state.icon);
            icon.add_css_class(state.css_class);
            self.state.append(&icon);
        }
        if !state_text.is_empty() {
            let state_label = label(state_text, Some("dim-label"));
            state_label.set_wrap(true);
            state_label.set_wrap_mode(pango::WrapMode::Word);
            state_label.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
            state_label.set_xalign(1.0);
            state_label.set_justify(gtk::Justification::Right);
            self.state.append(&state_label);
            self.state_label.replace(Some(state_label));
        }
        self.state.set_visible(!state_text.is_empty());
        set_css_class(row, "dim-label", !is_enabled);
        let bridge = if state_text.is_empty() { String::new() } else { format!("ASB Bridge: {state_text}. ") };
        describe(row, &format!("{bridge}Profile color: {}", self.marker.configured_color()));
        self.shown.replace(Some((source.clone(), app.cloned(), is_bridge_known)));
    }
}

/// A request for the profiles
enum SourceRequest {
    Read,
    /// The body of `source_form_body`
    Save(Value),
    /// The ID of the profile
    Remove(String),
}

/// The Profiles page. The Preferences window keeps it.
pub struct AppSourcesEditor {
    this: Weak<Self>,
    root: gtk::Box,
    owner: Rc<dyn EditorOwner>,
    preferences: Weak<dyn Preferences>,
    base: RefCell<String>,
    is_closed: Cell<bool>,
    is_active: Cell<bool>,
    pub is_loading: Cell<bool>,
    is_loaded: Cell<bool>,
    is_saving: Cell<bool>,
    /// A file chooser is open.
    is_choosing: Cell<bool>,
    /// A read that waits for the end of a request or of a file chooser
    is_refresh_queued: Cell<bool>,
    revision: RefCell<Option<String>>,
    /// The revision that the form started from
    edit_revision: RefCell<Option<String>>,
    /// The newest revision that the engine named
    observed_revision: RefCell<Option<String>>,
    sources: RefCell<Vec<Row>>,
    max_sources: Cell<u64>,

    pub is_editing: Cell<bool>,
    /// The ID of the profile in the dialog. Empty for a new one.
    editing_id: RefCell<String>,
    is_setting_form: Cell<bool>,
    /// The profile changed outside the dialog, and the form has edits.
    has_conflict: Cell<bool>,
    form_baseline: RefCell<Option<FormValues>>,
    baseline_source: RefCell<Option<Row>>,
    /// The app of a profile that keeps its app, folder, and launcher, or an empty text
    fixed_provider: RefCell<String>,
    dialog: OnceCell<ProfileDialog>,
    cancellable: RefCell<gio::Cancellable>,
    /// The place of a removed profile, for the focus after the dialog closes
    focus_after_close: Cell<Option<usize>>,

    /// The Bridge apps by profile ID, as soon as the state is known
    bridge_apps: RefCell<Option<HashMap<String, Row>>>,
    pub is_bridge_loading: Cell<bool>,
    bridge_generation: Cell<u64>,
    /// The next read of the profiles also asks for a new check of ASB Bridge.
    is_bridge_refresh: Cell<bool>,
    /// A Bridge read while one runs waits here (`true` when one of them asked for a new check).
    bridge_queued: Cell<Option<bool>>,
    /// The ID of the profile whose install runs, or an empty text
    installing: RefCell<String>,

    pub message: gtk::Label,
    /// The message is the result of an action, so it stays after a later read.
    is_feedback: Cell<bool>,
    pub bridge_header: gtk::Label,
    is_aligning: Cell<bool>,
    pub table: gtk::ListBox,
    rows: RefCell<Vec<Rc<ProfileRow>>>,
    pub add_button: gtk::Button,
    pub reload_button: gtk::Button,
    pub count: gtk::Label,
}

impl AppSourcesEditor {
    pub fn new(owner: Rc<dyn EditorOwner>, preferences: Weak<dyn Preferences>) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let message = caption("Loading profiles…");
        root.append(&message);
        let bridge_header = label("ASB Bridge", Some("caption"));
        bridge_header.add_css_class("dim-label");
        bridge_header.set_halign(gtk::Align::End);
        bridge_header.set_margin_end(36);
        bridge_header.set_visible(false);
        root.append(&bridge_header);
        let table = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        table.add_css_class("boxed-list");
        root.append(&table);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let add = adw::ButtonContent::builder().icon_name("list-add-symbolic").label("Add a profile").build();
        let add_button = gtk::Button::builder().child(&add).build();
        footer.append(&add_button);
        let reload_button = gtk::Button::builder().icon_name("view-refresh-symbolic").tooltip_text("Refresh").build();
        reload_button.add_css_class("flat");
        set_accessible_label(&reload_button, "Refresh");
        footer.append(&reload_button);
        let count = label("", Some("caption"));
        count.add_css_class("dim-label");
        count.set_hexpand(true);
        count.set_xalign(1.0);
        footer.append(&count);
        root.append(&footer);
        let editor = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            root,
            base: owner.base().into(),
            owner,
            preferences,
            is_closed: Cell::default(),
            is_active: Cell::default(),
            is_loading: Cell::default(),
            is_loaded: Cell::default(),
            is_saving: Cell::default(),
            is_choosing: Cell::default(),
            is_refresh_queued: Cell::default(),
            revision: RefCell::default(),
            edit_revision: RefCell::default(),
            observed_revision: RefCell::default(),
            sources: RefCell::default(),
            max_sources: Cell::new(8),
            is_editing: Cell::default(),
            editing_id: RefCell::default(),
            is_setting_form: Cell::default(),
            has_conflict: Cell::default(),
            form_baseline: RefCell::default(),
            baseline_source: RefCell::default(),
            fixed_provider: RefCell::default(),
            dialog: OnceCell::new(),
            cancellable: RefCell::default(),
            focus_after_close: Cell::default(),
            bridge_apps: RefCell::default(),
            is_bridge_loading: Cell::default(),
            bridge_generation: Cell::default(),
            is_bridge_refresh: Cell::default(),
            bridge_queued: Cell::default(),
            installing: RefCell::default(),
            message,
            is_feedback: Cell::default(),
            bridge_header,
            is_aligning: Cell::default(),
            table,
            rows: RefCell::default(),
            add_button,
            reload_button,
            count,
        });
        editor.connect_signals();
        editor.update_controls();
        editor
    }

    fn connect_signals(&self) {
        let mapped = call(&self.this, |editor| {
            editor.queue_align();
            Ok(())
        });
        self.bridge_header.connect_map(move |_| mapped());
        let editor = self.this.clone();
        self.table.connect_row_activated(move |_, row| {
            if let Some(editor) = editor.upgrade() {
                guard((), || {
                    let known =
                        editor.rows().into_iter().find(|known| known.row.upcast_ref::<gtk::ListBoxRow>() == row);
                    if let Some(known) = known {
                        let _ = editor.open_source(&known.source());
                    }
                });
            }
        });
        let add = call(&self.this, |editor| editor.add_source());
        self.add_button.connect_clicked(move |_| add());
        let refresh = call(&self.this, |editor| editor.refresh_sources());
        self.reload_button.connect_clicked(move |_| refresh());
    }

    /// The dialog, after its first use
    pub fn dialog(&self) -> Option<&ProfileDialog> {
        self.dialog.get()
    }

    /// The rows of the list, in their order
    pub fn rows(&self) -> Vec<Rc<ProfileRow>> {
        self.rows.borrow().clone()
    }

    pub fn report(&self) -> ProfilesReport {
        let revision = if self.is_loaded.get() { self.revision.borrow().clone() } else { None };
        ProfilesReport { revision, is_dirty: self.is_dirty() }
    }

    fn is_done(&self) -> bool {
        self.is_closed.get() || self.owner.is_closed()
    }

    /// The profile of the list that the dialog shows
    fn current(&self) -> Option<Row> {
        self.source(&self.editing_id.borrow())
    }

    fn source(&self, identity: &str) -> Option<Row> {
        self.sources.borrow().iter().find(|source| has_id(source, identity)).cloned()
    }

    fn bridge_app(&self, identity: &str) -> Option<Row> {
        self.bridge_apps.borrow().as_ref()?.get(identity).cloned()
    }

    fn is_bridge_known(&self) -> bool {
        self.bridge_apps.borrow().is_some()
    }

    fn show_message(&self, text: &str) {
        show_text(&self.message, text);
        self.is_feedback.set(false);
    }

    fn show_dialog_message(&self, text: &str) {
        if let Some(dialog) = self.dialog() {
            show_text(&dialog.message, text);
        }
    }

    /// Saved., Removed., and install results stay after later reads.
    fn show_feedback(&self, text: &str) {
        self.show_message(text);
        self.is_feedback.set(!text.is_empty());
    }

    // The dialog

    fn ensure_dialog(&self) -> Option<&ProfileDialog> {
        if self.dialog().is_none() {
            let window = self.preferences.upgrade()?.window();
            let _ = self.dialog.set(ProfileDialog::new(&self.this, &*self.owner, &window));
        }
        self.dialog()
    }

    fn present_dialog(&self) {
        if let (Some(dialog), Some(preferences)) = (self.dialog(), self.preferences.upgrade()) {
            // A narrow Preferences gets a full-height dialog, so the dialog top is the same for each profile.
            dialog.dialog.set_content_height(if preferences.is_narrow() { preferences.height() } else { -1 });
            dialog.dialog.present(Some(&preferences.window()));
        }
    }

    pub fn dialog_key(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> glib::Propagation {
        if key != gdk::Key::Escape || modifiers.intersects(SHORTCUT_MASK) {
            return glib::Propagation::Proceed;
        }
        // A running save or remove keeps the dialog open for its reply.
        if !self.is_saving.get() {
            let _ = self.cancel_form();
        }
        glib::Propagation::Stop
    }

    fn end_edit(&self) -> Step {
        if !self.is_editing.get() {
            return Ok(());
        }
        self.is_editing.set(false);
        self.editing_id.take();
        self.form_baseline.take();
        self.baseline_source.take();
        self.edit_revision.take();
        self.has_conflict.set(false);
        self.cancel_dialogs()?;
        self.update_controls();
        self.form_changed()
    }

    fn color_changed(&self) -> Step {
        if let Some(dialog) = self.dialog() {
            dialog.color_row.set_subtitle(&hex_color(&dialog.source_color.rgba()));
        }
        self.form_changed()
    }

    fn remote_claude_changed(&self) -> Step {
        if let Some(dialog) = self.dialog()
            && let Some(choice) = REMOTE_CLAUDE.get(dialog.remote_claude.selected() as usize)
        {
            dialog.remote_claude_note.set_label(choice.note);
            describe(&dialog.remote_claude, choice.note);
        }
        self.form_changed()
    }

    pub fn is_dirty(&self) -> bool {
        let baseline = self.form_baseline.borrow();
        let values = self.dialog().map(ProfileDialog::values);
        self.is_editing.get() && baseline.is_some() && *baseline != values
    }

    fn form_changed(&self) -> Step {
        if self.is_setting_form.get() { Ok(()) } else { self.owner.report_ui() }
    }

    /// The engine has profiles with this revision.
    pub fn observe_revision(&self, revision: Option<&str>) -> Step {
        let Some(revision) = revision.filter(|revision| !revision.is_empty()) else { return Ok(()) };
        if self.observed_revision.borrow().as_deref() == Some(revision) {
            return Ok(());
        }
        self.observed_revision.replace(Some(revision.into()));
        self.is_refresh_queued.set(true);
        self.flush_refresh()
    }

    fn flush_refresh(&self) -> Step {
        let is_busy = self.is_loading.get() || self.is_choosing.get();
        if self.is_refresh_queued.get() && self.is_active.get() && !is_busy {
            self.is_refresh_queued.set(false);
            return self.request_sources(SourceRequest::Read);
        }
        Ok(())
    }

    pub fn update_marker_colors(&self) {
        let presets = self.dialog().map_or(&[][..], |dialog| &dialog.preset_markers);
        for marker in presets.iter().chain(self.rows().iter().map(|row| &row.marker)) {
            marker.set_color(&marker.configured_color().into());
        }
    }

    fn update_controls(&self) {
        let is_loaded = self.is_loaded.get();
        let is_busy = self.is_loading.get() || self.is_choosing.get() || self.is_saving.get();
        let is_form_busy = self.is_choosing.get() || self.is_saving.get() || self.is_loading.get() && !is_loaded;
        self.table.set_sensitive(is_loaded && !is_form_busy);
        self.add_button.set_sensitive(is_loaded && !is_busy && self.has_room());
        self.reload_button.set_sensitive(!is_busy);
        self.table.update_state(&[State::Busy(is_busy)]);
        let Some(dialog) = self.dialog() else { return };
        let current = self.current();
        let is_builtin = is_builtin(current.as_ref());
        let is_editing = self.is_editing.get();
        dialog.form.set_sensitive(is_editing && !is_form_busy);
        dialog.provider.set_sensitive(!is_builtin);
        let is_fixed = !self.fixed_provider.borrow().is_empty();
        for button in &dialog.choose_buttons {
            button.set_sensitive(!is_fixed);
        }
        dialog.save_button.set_sensitive(is_loaded && is_editing && !is_busy);
        dialog.cancel_button.set_sensitive(is_loaded && is_editing && !is_busy);
        dialog.remove_button.set_sensitive(is_loaded && !is_busy && current.is_some() && !is_builtin);
        dialog.install_button.set_sensitive(self.installing.borrow().is_empty());
        dialog.dialog.set_can_close(!self.is_saving.get());
    }

    fn has_room(&self) -> bool {
        (self.sources.borrow().len() as u64) < self.max_sources.get()
    }

    fn provider_changed(&self) -> Step {
        let Some(dialog) = self.dialog() else { return Ok(()) };
        let is_fixed = !self.fixed_provider.borrow().is_empty();
        let is_claude = dialog.provider.selected() == CLAUDE && !is_fixed;
        dialog.projects_dir.set_visible(is_claude);
        dialog.remote_claude.set_visible(is_claude);
        dialog.remote_claude_note.set_visible(is_claude);
        let description = (!is_fixed).then(|| {
            let folder = if is_claude {
                "Choose the app profile folder with claude-code-sessions or Cache."
            } else {
                "Choose CODEX_HOME, such as ~/.codex-personal."
            };
            let launcher = if is_builtin(self.current().as_ref()) {
                "Leave Open with empty to use the default app."
            } else {
                "Added profiles need an installed app launcher."
            };
            let transcripts = if is_claude { " An empty Transcript folder uses ~/.claude/projects." } else { "" };
            format!("{folder} {launcher}{transcripts}")
        });
        dialog.files_group.set_description(description.as_deref());
        self.update_bridge_row();
        self.form_changed()
    }

    /// Fills the dialog. An empty profile is a new one.
    fn set_form(&self, source: &Row) -> Step {
        let Some(dialog) = self.ensure_dialog() else { return Ok(()) };
        self.is_setting_form.set(true);
        self.is_editing.set(true);
        let identity = source.text("id").to_owned();
        let is_new = identity.is_empty();
        self.editing_id.replace(identity.clone());
        let name = source.text("label");
        dialog.title.set_title(c_text(if name.is_empty() { "New profile" } else { name }));
        dialog.title.set_subtitle(c_text(&if is_new { String::new() } else { profile_subtitle(source) }));
        dialog.save_button.set_label(if is_new { "Add" } else { "Save" });
        dialog.remove_button.set_visible(!is_new && !is_builtin(Some(source)));
        self.show_dialog_message("");
        show_text(&dialog.install_result, "");
        dialog.install_result.remove_css_class("monospace");
        let shown_id = if is_new { "Assigned when saved" } else { &identity };
        dialog.source_id.set_label(c_text(&format!("ID: {shown_id}")));
        dialog.source_id.set_visible(true);
        let provider = source.get("provider").and_then(Value::as_str).unwrap_or("codex");
        // The default OpenCode, Antigravity CLI, Pi, and MiniMax Code sources keep their app, folder, and empty launcher.
        let index = SOURCE_PROVIDERS.iter().position(|known| *known == provider);
        let is_fixed = index.is_none();
        self.fixed_provider.replace(if is_fixed { provider.into() } else { String::new() });
        if is_fixed {
            dialog.provider_fixed_name.set_label(c_text(app_name(provider).unwrap_or(provider)));
            dialog.launcher_fixed.set_subtitle(match provider {
                "pi" => "Not used: ASB opens Pi sessions in kitty or Windows Terminal.",
                "mcode" => "Not used: ASB opens MiniMax Code sessions in kitty.",
                "antigravity" => "Not used: ASB does not open CLI sessions.",
                _ => "Not used: an OpenCode session opens in the OpenCode app when it is installed.",
            });
        }
        dialog.provider.set_visible(!is_fixed);
        dialog.provider_fixed.set_visible(is_fixed);
        dialog.launcher_fixed.set_visible(is_fixed);
        dialog.launcher.set_visible(!is_fixed);
        dialog.provider.set_selected(index.unwrap_or(0) as u32);
        dialog.data_dir.set_editable(!is_fixed);
        dialog.launcher.set_editable(!is_fixed);
        let entries = [
            (&dialog.name, "label"),
            (&dialog.data_dir, "dataDir"),
            (&dialog.launcher, "launcher"),
            (&dialog.projects_dir, "projectsDir"),
        ];
        for (entry, key) in entries {
            entry.set_text(c_text(source.text(key)));
        }
        dialog.enabled.set_active(is_on(source, "enabled"));
        dialog.show_marker.set_active(is_on(source, "showMarker"));
        let remote_claude = source.get("remoteClaude").and_then(Value::as_str).unwrap_or("auto");
        let choice = REMOTE_CLAUDE.iter().position(|choice| choice.name == remote_claude);
        dialog.remote_claude.set_selected(choice.unwrap_or(0) as u32);
        let preset = SOURCE_COLOR_PRESETS[0].1;
        let color = source.get("color").and_then(|color| validate_source_color(color).ok());
        dialog.source_color.set_rgba(&rgba(color.as_deref().unwrap_or(preset)));
        let accessible = format!("Profile color for {}", source.get("label").map_or("new profile".into(), py::str_of));
        set_accessible_label(&dialog.source_color, &accessible);
        if let Some(button) = dialog.source_color.first_child() {
            set_accessible_label(&button, &accessible);
        }
        self.color_changed()?;
        dialog.set_source_status(source);
        self.provider_changed()?;
        self.form_baseline.replace(Some(dialog.values()));
        self.baseline_source.replace((!is_new).then(|| source.clone()));
        self.edit_revision.replace(self.revision.borrow().clone());
        self.has_conflict.set(false);
        self.is_setting_form.set(false);
        self.update_controls();
        self.form_changed()
    }

    pub fn open_source(&self, source: &Row) -> Step {
        let is_first_load = self.is_loading.get() && !self.is_loaded.get();
        if self.is_closed.get() || self.is_saving.get() || self.is_choosing.get() || is_first_load {
            return Ok(());
        }
        self.show_feedback("");
        self.set_form(source)?;
        self.present_dialog();
        Ok(())
    }

    // The list

    /// Shows the profiles. `keep_open` keeps the form of the profile in the dialog, when it has edits or the profile did not change.
    fn render_sources(&self, keep_open: bool) -> Step {
        let Some(preferences) = self.preferences.upgrade() else { return Ok(()) };
        let focus = preferences.focus();
        let current = self.current();
        let is_new = self.editing_id.borrow().is_empty();
        let is_kept = keep_open && self.is_editing.get();
        let mut keeps_form = false;
        if is_kept {
            let is_unchanged = is_same_profile(current.as_ref(), self.baseline_source.borrow().as_ref());
            keeps_form = is_new || is_unchanged || self.is_dirty() || self.is_choosing.get();
            if is_new || is_unchanged {
                self.edit_revision.replace(self.revision.borrow().clone());
                self.has_conflict.set(false);
            } else if keeps_form {
                self.has_conflict.set(true);
                self.show_dialog_message(PROFILE_CONFLICT);
            }
        }
        self.place_rows();
        let had_focus = |focus: &gtk::Widget| focus.parent().as_ref() == Some(self.table.upcast_ref());
        if let Some(focus) = focus.filter(had_focus)
            && preferences.focus().as_ref() != Some(&focus)
        {
            focus.grab_focus();
        }
        self.bridge_header.set_visible(self.is_bridge_known());
        self.queue_align();
        let count = format!("{} of {} profiles", self.sources.borrow().len(), self.max_sources.get());
        self.count.set_label(if self.is_loaded.get() { &count } else { "" });
        if !(keep_open && self.is_editing.get()) {
            return Ok(());
        }
        match current {
            current if keeps_form => {
                if let (Some(current), Some(dialog)) = (current, self.dialog()) {
                    dialog.title.set_subtitle(c_text(&profile_subtitle(&current)));
                    dialog.set_source_status(&current);
                }
                self.update_bridge_row();
                Ok(())
            }
            Some(current) => self.set_form(&current),
            None => self.cancel_form(),
        }
    }

    /// Gives each profile its row. One row object for each profile ID keeps the keyboard focus and the focus that a closed dialog gives back.
    fn place_rows(&self) {
        let mut existing = self.rows();
        let is_bridge_known = self.is_bridge_known();
        let sources = self.sources.borrow().clone();
        let mut rows = Vec::with_capacity(sources.len());
        for (index, source) in sources.iter().enumerate() {
            let identity = source.text("id");
            let known = existing.iter().position(|row| has_id(&row.source(), identity));
            let row = known.map_or_else(|| ProfileRow::new(&*self.owner), |known| existing.remove(known));
            let app = self.bridge_app(identity);
            if !row.is_shown(source, app.as_ref(), is_bridge_known) {
                row.update(source, app.as_ref(), is_bridge_known);
            }
            if self.table.row_at_index(index as i32).as_ref() != Some(row.row.upcast_ref()) {
                if row.row.parent().is_some() {
                    self.table.remove(&row.row);
                }
                self.table.insert(&row.row, index as i32);
            }
            rows.push(row);
        }
        for row in existing {
            self.table.remove(&row.row);
        }
        self.rows.replace(rows);
    }

    /// Only a shown header measures; its map signal starts the measure again after a hidden render.
    fn queue_align(&self) {
        if !self.is_bridge_known() || self.is_aligning.get() || !self.bridge_header.is_mapped() {
            return;
        }
        self.is_aligning.set(true);
        let editor = self.this.clone();
        self.bridge_header.add_tick_callback(move |_, _| {
            let Some(editor) = editor.upgrade() else { return glib::ControlFlow::Break };
            guard(glib::ControlFlow::Break, || editor.align_header())
        });
    }

    /// Theme fonts change the row padding; the header ends where the first state text ends.
    fn align_header(&self) -> glib::ControlFlow {
        let labels: Vec<_> = self.rows().iter().filter_map(|row| row.state_label.borrow().clone()).collect();
        let Some(state) = labels.iter().find(|state| state.is_mapped() && state.width() > 0) else {
            if self.bridge_header.is_mapped() && !labels.is_empty() {
                return glib::ControlFlow::Continue;
            }
            self.is_aligning.set(false);
            return glib::ControlFlow::Break;
        };
        if let Some(bounds) = state.compute_bounds(&self.root) {
            let end = f64::from(self.root.width()) - f64::from(bounds.x()) - f64::from(bounds.width());
            self.bridge_header.set_margin_end(py::round_half_even(end).max(0) as i32);
        }
        self.is_aligning.set(false);
        glib::ControlFlow::Break
    }

    fn dialog_closed(self: &Rc<Self>) -> Step {
        if self.is_saving.get() {
            return Ok(());
        }
        self.end_edit()?;
        if let Some(index) = self.focus_after_close.take() {
            let last = self.sources.borrow().len().checked_sub(1);
            match last.and_then(|last| self.table.row_at_index(index.min(last) as i32)) {
                Some(row) => row.grab_focus(),
                None => self.add_button.grab_focus(),
            };
        }
        Ok(())
    }

    // ASB Bridge

    fn update_bridge_row(&self) {
        let Some(dialog) = self.dialog() else { return };
        let identity = self.editing_id.borrow().clone();
        let app = self.bridge_app(&identity);
        let is_off = self.is_bridge_known() && self.current().is_some_and(|source| !source.truthy("enabled"));
        let is_shown = !identity.is_empty() && (is_off || app.is_some());
        dialog.bridge_row.set_visible(is_shown);
        dialog.bridge_icon.set_visible(is_shown && !is_off);
        let mut action = None;
        if is_off {
            dialog.bridge_row.set_title("Not checked");
            dialog.bridge_row.set_subtitle("ASB checks ASB Bridge only for enabled profiles.");
        } else if let Some(app) = &app {
            dialog.bridge_row.set_title(c_text(&bridge_state_line(app)));
            dialog.bridge_row.set_subtitle(bridge_detail(app).unwrap_or_default());
            let state = bridge_state(app.text("state"));
            dialog.bridge_icon.set_icon_name(Some(state.icon));
            for class in ["success", "warning", "error", "dim-label"] {
                dialog.bridge_icon.remove_css_class(class);
            }
            dialog.bridge_icon.add_css_class(state.css_class);
            action = bridge_action(app);
        }
        let installing = self.installing.borrow().clone();
        dialog.install_button.set_visible(action.is_some() && is_shown);
        let is_installing = installing == identity;
        dialog.install_button.set_label(if is_installing { "Installing…" } else { action.unwrap_or("Install") });
        dialog.install_button.set_sensitive(installing.is_empty());
        let has_other = dialog.remote_claude.get_visible() || dialog.install_result.get_visible();
        dialog.bridge_group.set_visible(is_shown || has_other);
    }

    /// Reads the Bridge states. One request runs at a time.
    fn request_bridge(&self, is_refresh: bool) -> Step {
        if !self.is_active.get() || self.is_done() {
            return Ok(());
        }
        if self.is_bridge_loading.get() {
            self.bridge_queued.set(Some(self.bridge_queued.get() == Some(true) || is_refresh));
            return Ok(());
        }
        self.is_bridge_loading.set(true);
        let generation = self.bridge_generation.get();
        let route = if is_refresh { "/api/bridge?refresh=1" } else { "/api/bridge" };
        EditorRequest::read(self.base.borrow().clone(), route).send(&self.this, move |editor, reply| {
            if editor.is_done() || !editor.is_active.get() || generation != editor.bridge_generation.get() {
                return Ok(());
            }
            editor.is_bridge_loading.set(false);
            let reply = reply.map(Value::Object);
            match reply.and_then(|reply| if bridge_valid(&reply) { Ok(reply) } else { Err(INVALID_BRIDGE.into()) }) {
                Ok(reply) => {
                    let apps = bridge_self_apps(&reply);
                    let apps = apps.into_iter().map(|(identity, app)| (identity.into(), app.clone())).collect();
                    editor.bridge_apps.replace(Some(apps));
                    editor.render_sources(true)?;
                }
                Err(error) if is_refresh => editor.show_message(&error),
                Err(_) => {}
            }
            match editor.bridge_queued.take() {
                Some(is_refresh) => editor.request_bridge(is_refresh),
                None => Ok(()),
            }
        })
    }

    fn install_bridge(&self) -> Step {
        let identity = self.editing_id.borrow().clone();
        let action = self.bridge_app(&identity).as_ref().and_then(bridge_action);
        let (Some(action), Some(dialog)) = (action, self.dialog()) else { return Ok(()) };
        if self.is_closed.get() || !self.installing.borrow().is_empty() || !self.is_editing.get() {
            return Ok(());
        }
        self.installing.replace(identity.clone());
        dialog.install_result.set_visible(false);
        dialog.install_result.remove_css_class("monospace");
        self.update_bridge_row();
        let request = EditorRequest {
            method: Method::POST,
            body: Some(json!({ "sourceId": identity })),
            ..EditorRequest::read(self.base.borrow().clone(), "/api/bridge/install")
        };
        request.send(&self.this, move |editor, reply| editor.installed(&identity, action, reply))
    }

    fn installed(&self, identity: &str, action: &str, reply: Result<Row, String>) -> Step {
        if self.is_done() {
            return Ok(());
        }
        self.installing.take();
        let is_ok = reply.as_ref().ok().and_then(|reply| reply.get("ok")?.as_bool());
        let text = match (reply, is_ok) {
            (Err(error), _) => error,
            (Ok(reply), Some(false)) => {
                let lines = split_lines(&reply.get("output").map_or("".into(), py::str_of));
                format!("{BRIDGE_INSTALL_FAILED}\n{}", lines[lines.len().saturating_sub(12)..].join("\n"))
            }
            (Ok(_), Some(true)) => if action == "Install" { "Installed." } else { "Updated." }.into(),
            (Ok(_), None) => INVALID_BRIDGE.into(),
        };
        match self.dialog() {
            Some(dialog) if self.is_editing.get() && *self.editing_id.borrow() == identity => {
                dialog.install_result.set_label(c_text(&text));
                dialog.install_result.set_visible(true);
                set_css_class(&dialog.install_result, "monospace", is_ok == Some(false));
                self.update_bridge_row();
            }
            _ => self.show_feedback(&text),
        }
        self.request_bridge(false)
    }

    // The requests

    fn request_sources(&self, request: SourceRequest) -> Step {
        if self.is_done() {
            return Ok(());
        }
        let is_read = matches!(request, SourceRequest::Read);
        if self.is_loading.get() || self.is_choosing.get() {
            if is_read {
                self.is_refresh_queued.set(true);
            }
            return Ok(());
        }
        self.is_refresh_queued.set(false);
        self.is_loading.set(true);
        self.is_saving.set(!is_read);
        let refresh_bridge = self.is_bridge_refresh.replace(false);
        match request {
            SourceRequest::Save(_) => self.show_dialog_message("Saving…"),
            SourceRequest::Remove(_) => self.show_dialog_message("Removing…"),
            SourceRequest::Read if !self.is_loaded.get() => self.show_message("Loading profiles…"),
            SourceRequest::Read => {}
        }
        self.update_controls();
        let base = self.base.borrow().clone();
        let revision = || self.edit_revision.borrow().clone().or_else(|| self.revision.borrow().clone());
        let (request, is_save) = match request {
            SourceRequest::Read => (EditorRequest::read(base, "/api/sources"), false),
            SourceRequest::Save(body) => {
                let (route, method, body) = ("/api/sources".into(), Method::POST, Some(body));
                (EditorRequest { base, route, method, body, revision: revision() }, true)
            }
            SourceRequest::Remove(identity) => {
                let route = format!("/api/sources/{}/remove", glib::Uri::escape_string(&identity, None, false));
                (
                    EditorRequest { base, route, method: Method::POST, body: Some(json!({})), revision: revision() },
                    false,
                )
            }
        };
        request.send(&self.this, move |editor, reply| {
            if editor.is_done() {
                return Ok(());
            }
            editor.is_loading.set(false);
            editor.is_saving.set(false);
            // The dialog may close again before the render below.
            editor.update_controls();
            let reply = reply.and_then(|mut reply| match reply.remove("sources") {
                Some(Value::Array(sources)) => Ok((sources, reply)),
                _ => Err("The profile list is not valid. Refresh the list, then try again.".into()),
            });
            match reply {
                Err(error) if is_read => {
                    editor.observed_revision.take();
                    editor.is_refresh_queued.set(false);
                    editor.show_message(&error);
                }
                Err(error) => editor.show_dialog_message(&error),
                Ok((sources, reply)) => {
                    if !is_read && !is_save {
                        let place = |source: &Row| has_id(source, &editor.editing_id.borrow());
                        editor.focus_after_close.set(editor.sources.borrow().iter().position(place));
                    }
                    let sources = sources.into_iter().filter_map(|source| match source {
                        Value::Object(source) => Some(source),
                        _ => None,
                    });
                    editor.sources.replace(sources.collect());
                    editor.is_loaded.set(true);
                    editor.revision.replace(reply.get("revision").and_then(source_revision).map(str::to_owned));
                    if let Some(max_sources) = reply.get("maxSources").and_then(Value::as_u64) {
                        editor.max_sources.set(max_sources);
                    }
                    if is_read {
                        editor.render_sources(true)?;
                        if !editor.is_feedback.get() {
                            editor.show_message("");
                        }
                        editor.request_bridge(refresh_bridge)?;
                    } else {
                        // The same row object gets the focus back when the dialog closes.
                        editor.render_sources(false)?;
                        editor.cancel_form()?;
                        editor.show_feedback(if is_save { "Saved." } else { "Removed." });
                        editor.owner.refresh()?;
                    }
                }
            }
            editor.update_controls();
            editor.form_changed()?;
            editor.flush_refresh()
        })
    }

    fn refresh_sources(&self) -> Step {
        self.show_feedback("");
        self.is_bridge_refresh.set(true);
        self.request_sources(SourceRequest::Read)
    }

    pub fn add_source(&self) -> Step {
        if self.is_loading.get() || self.is_choosing.get() || !self.is_loaded.get() || !self.has_room() {
            return Ok(());
        }
        self.show_feedback("");
        self.set_form(&Row::new())?;
        self.present_dialog();
        if let Some(dialog) = self.dialog() {
            dialog.name.grab_focus();
        }
        Ok(())
    }

    fn cancel_form(&self) -> Step {
        if self.is_saving.get() {
            return Ok(());
        }
        self.end_edit()?;
        if let Some(dialog) = self.dialog() {
            dialog.dialog.close();
        }
        Ok(())
    }

    fn save_source(&self) -> Step {
        let is_busy = self.is_loading.get() || self.is_choosing.get();
        let Some(dialog) = self.dialog() else { return Ok(()) };
        if self.is_closed.get() || is_busy || !self.is_loaded.get() || !self.is_editing.get() {
            return Ok(());
        }
        if self.has_conflict.get() {
            self.show_dialog_message(PROFILE_CONFLICT);
            return Ok(());
        }
        let values = dialog.values();
        let fixed_provider = self.fixed_provider.borrow().clone();
        let provider = SOURCE_PROVIDERS.get(values.provider as usize).copied().unwrap_or_default();
        let form = SourceForm {
            provider: if fixed_provider.is_empty() { provider } else { &fixed_provider },
            name: &values.name,
            data_dir: &values.data_dir,
            launcher: &values.launcher,
            enabled: values.is_enabled,
            identity: &self.editing_id.borrow().clone(),
            projects_dir: &values.projects_dir,
            color: Some(&values.color),
            show_marker: Some(values.shows_marker),
            remote_claude: REMOTE_CLAUDE.get(values.remote_claude as usize).map(|choice| choice.name),
        };
        match source_form_body(&form, Platform::CURRENT, user_home) {
            Ok(body) => self.request_sources(SourceRequest::Save(body)),
            Err(error) => {
                self.show_dialog_message(&error);
                Ok(())
            }
        }
    }

    fn remove_source(&self) -> Step {
        if self.has_conflict.get() {
            self.show_dialog_message(
                "This profile changed outside this dialog. Select Cancel and open the profile again before you remove it.",
            );
            return Ok(());
        }
        match self.current() {
            Some(current) if !is_builtin(Some(&current)) => {
                self.request_sources(SourceRequest::Remove(current.text("id").into()))
            }
            _ => Ok(()),
        }
    }

    // The file choosers

    fn choose_path(&self, field: &'static PathField) {
        let (Some(dialog), Some(preferences)) = (self.dialog(), self.preferences.upgrade()) else { return };
        if self.is_closed.get() || self.is_loading.get() || self.is_choosing.get() {
            return;
        }
        self.is_choosing.set(true);
        self.update_controls();
        let chooser = gtk::FileDialog::builder().title(field.chooser_title).build();
        match start_folder(&(field.entry)(dialog).text(), field.is_folder, std::env::var_os("HOME")) {
            Ok(Some(folder)) => chooser.set_initial_folder(Some(&gio::File::for_path(folder))),
            Ok(None) => {}
            // As in the baseline, the form then waits for a chooser that does not come, until the dialog closes.
            Err(error) => return print_error(error),
        }
        if self.cancellable.borrow().is_cancelled() {
            self.cancellable.replace(gio::Cancellable::new());
        }
        let cancellable = self.cancellable.borrow().clone();
        let (editor, known) = (self.this.clone(), cancellable.clone());
        let done = move |reply| {
            if let Some(editor) = editor.upgrade()
                && !known.is_cancelled()
            {
                run(|| editor.path_chosen(field, reply));
            }
        };
        self.owner.choose_path(&chooser, field.is_folder, &preferences.window(), &cancellable, Box::new(done));
    }

    fn path_chosen(&self, field: &PathField, reply: FileReply) -> Step {
        if self.is_done() {
            return Ok(());
        }
        self.is_choosing.set(false);
        match reply.map(|file| file.path()) {
            Ok(Some(path)) => match entry_text(&path) {
                Ok(text) => {
                    if let Some(dialog) = self.dialog() {
                        (field.entry)(dialog).set_text(c_text(text));
                    }
                }
                Err(error) => self.show_dialog_message(&error),
            },
            Ok(None) => self.show_dialog_message("Choose a local file or folder."),
            Err(error) if error.matches(gtk::DialogError::Dismissed) || error.matches(gio::IOErrorEnum::Cancelled) => {}
            Err(_) => self.show_dialog_message("Cannot select this path. Enter its local path, then try again."),
        }
        self.update_controls();
        self.form_changed()?;
        self.flush_refresh()
    }

    /// Closes the file chooser. Its reply does nothing.
    pub fn cancel_dialogs(&self) -> Step {
        let cancellable = self.cancellable.borrow().clone();
        cancellable.cancel();
        self.is_choosing.set(false);
        self.update_controls();
        self.flush_refresh()
    }
}

impl Editor for AppSourcesEditor {
    fn widget(&self) -> &gtk::Box {
        &self.root
    }

    fn set_base(&self, base: &str) {
        self.base.replace(base.into());
    }

    fn set_active(&self, is_active: bool) {
        let is_active = is_active && !self.is_done();
        let was_active = self.is_active.replace(is_active);
        if was_active && !is_active {
            self.bridge_generation.set(self.bridge_generation.get() + 1);
            self.is_bridge_loading.set(false);
            self.bridge_queued.set(None);
        }
        if is_active && !was_active {
            let _ = self.request_sources(SourceRequest::Read);
        }
    }

    fn close(&self) {
        self.is_closed.set(true);
        // A closed editor sends no request, so this cannot fail.
        let _ = self.cancel_dialogs();
        if let Some(dialog) = self.dialog() {
            dialog.dialog.force_close();
        }
    }
}

/// The values that the dialog can edit are equal. Two missing profiles are equal too.
fn is_same_profile(a: Option<&Row>, b: Option<&Row>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => source_edit_values(a).iter().zip(&source_edit_values(b)).all(|(a, b)| py::equals(a, b)),
        (a, b) => a.is_none() && b.is_none(),
    }
}
