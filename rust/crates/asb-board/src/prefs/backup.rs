//! Preferences > Usage: daily usage backups, manual backups, and file export/import.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{Value, json};

use super::{Done, Editor, EditorOwner, EditorRequest, Preferences, Step, Stopped, boxed_list, call, clear_list, run};
use crate::logic::backup::{
    BackupStatus, backup_error_text, backup_made_text, backup_next_text, backup_refresh_delay, backup_settings_body,
    backup_size, backup_when, export_usage_file, import_usage_file, usage_export_name,
};
use crate::logic::cards::times::now_ms;
use crate::logic::phone_text::home_folder;
use crate::logic::row::Row;
use crate::logic::tooltip::short_home_path;
use crate::net::request::{Body, Method, Reply, Request};
use crate::ui::callback::{Source, guard, in_thread, print_error};
use crate::ui::helpers::{c_text, label, set_accessible_label};

const INVALID_BACKUP: &str = "The usage backup response is not valid. Try again.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackupRequest {
    Read,
    Apply,
    Now,
}

impl BackupRequest {
    fn route(self) -> &'static str {
        match self {
            Self::Read => "/api/usage/backup",
            Self::Apply => "/api/usage/backup/settings",
            Self::Now => "/api/usage/backup/now",
        }
    }

    fn method(self) -> Method {
        match self {
            Self::Read => Method::GET,
            Self::Apply | Self::Now => Method::POST,
        }
    }

    fn is_post(self) -> bool {
        self.method() == Method::POST
    }

    fn pending_text(self) -> &'static str {
        match self {
            Self::Read => "Loading usage backups…",
            Self::Apply => "Saving…",
            Self::Now => "Backing up…",
        }
    }
}

/// Runs `export_usage_file` or `import_usage_file` in a background thread.
pub fn run_file_job_in_thread(
    is_export: bool,
    base: String,
    path: PathBuf,
    done: Done<Result<String, String>>,
) -> Step {
    let work = move || {
        let to_value = |reply: Result<Reply, crate::net::request::RequestError>| match reply {
            Ok(Reply::Data(row)) => Ok(Value::Object(row)),
            Ok(Reply::NotModified) => Ok(Value::Object(Row::new())),
            Err(error) => Err(error.text),
        };
        if is_export {
            export_usage_file(
                |route| to_value(Request { is_lossless: true, ..Request::new(&base, route, Method::GET) }.send(None)),
                &path,
            )
        } else {
            import_usage_file(
                |route, body| {
                    to_value(
                        Request {
                            body: Body::Bytes(&body),
                            is_lossless: true,
                            ..Request::new(&base, route, Method::POST)
                        }
                        .send(None),
                    )
                },
                &path,
            )
        }
    };
    in_thread(glib::Priority::DEFAULT_IDLE, work, move |result| {
        done(result);
    })
    .map(drop)
    .map_err(|error| {
        print_error(error);
        Stopped
    })
}

fn is_dismissed(error: &glib::Error) -> bool {
    error.matches(gtk::DialogError::Dismissed) || error.matches(gio::IOErrorEnum::Cancelled)
}

fn two_digits(spin: &gtk::SpinButton) -> glib::Propagation {
    spin.set_text(&format!("{:02}", spin.value_as_int()));
    glib::Propagation::Stop
}

/// The Usage page. The Preferences window keeps it.
pub struct UsageBackupEditor {
    this: Weak<Self>,
    root: gtk::Box,
    owner: Rc<dyn EditorOwner>,
    preferences: Weak<dyn Preferences>,
    base: RefCell<String>,
    is_closed: Cell<bool>,
    is_active: Cell<bool>,
    is_loaded: Cell<bool>,
    pub is_loading: Cell<bool>,
    generation: Cell<u64>,
    status: RefCell<Option<BackupStatus>>,
    folder: RefCell<String>,
    pub refresh_timer: Source,
    cancellable: RefCell<Option<gio::Cancellable>>,

    pub settings: gtk::ListBox,
    pub enabled: adw::SwitchRow,
    pub time_row: adw::ActionRow,
    pub hour: gtk::SpinButton,
    pub minute: gtk::SpinButton,
    pub keep: adw::SpinRow,
    pub folder_row: adw::ActionRow,
    pub open_folder: gtk::Button,
    pub choose_folder: gtk::Button,
    pub default_row: adw::ActionRow,
    pub use_default: gtk::Button,
    pub apply: gtk::Button,
    pub retry: gtk::Button,
    pub message: gtk::Label,
    pub next_label: gtk::Label,
    pub last_error: gtk::Label,
    pub files: gtk::ListBox,
    pub empty: gtk::Label,
    pub backup_now: gtk::Button,
    pub export_button: gtk::Button,
    pub import_button: gtk::Button,
    pub note: gtk::Label,
}

impl UsageBackupEditor {
    pub fn new(owner: Rc<dyn EditorOwner>, preferences: Weak<dyn Preferences>) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let settings = boxed_list();

        let enabled = adw::SwitchRow::builder()
            .title("Daily backup")
            .subtitle("Saves the usage of every machine in the group to one file a day.")
            .build();
        enabled.set_subtitle_lines(0);

        let time_row = adw::ActionRow::builder().title("Time").build();
        let time_box =
            gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(4).valign(gtk::Align::Center).build();
        let make_spin = |upper: f64, accessible_name: &str| {
            let spin = gtk::SpinButton::with_range(0.0, upper, 1.0);
            spin.set_numeric(true);
            spin.set_wrap(true);
            spin.set_width_chars(2);
            spin.set_valign(gtk::Align::Center);
            spin.connect_output(|spin| guard(glib::Propagation::Proceed, || two_digits(spin)));
            set_accessible_label(&spin, accessible_name);
            spin
        };
        let hour = make_spin(23.0, "Backup hour");
        let colon = gtk::Label::new(Some(":"));
        let minute = make_spin(59.0, "Backup minute");
        time_box.append(&hour);
        time_box.append(&colon);
        time_box.append(&minute);
        time_row.add_suffix(&time_box);
        time_row.set_activatable_widget(Some(&hour));

        let keep = adw::SpinRow::with_range(1.0, 30.0, 1.0);
        keep.set_title("Files to keep");
        keep.set_subtitle("Older backup files of this machine are deleted.");
        keep.set_subtitle_lines(0);

        let folder_row = adw::ActionRow::builder().title("Folder").use_markup(false).build();
        let open_folder = gtk::Button::builder()
            .icon_name("folder-open-symbolic")
            .tooltip_text("Open the folder")
            .valign(gtk::Align::Center)
            .build();
        open_folder.add_css_class("flat");
        set_accessible_label(&open_folder, "Open the backup folder");
        let choose_folder = gtk::Button::builder().label("Change…").valign(gtk::Align::Center).build();
        folder_row.add_suffix(&open_folder);
        folder_row.add_suffix(&choose_folder);

        let default_row = adw::ActionRow::builder().title("Default folder").use_markup(false).visible(false).build();
        let use_default = gtk::Button::builder().label("Use").valign(gtk::Align::Center).build();
        set_accessible_label(&use_default, "Use the default folder");
        default_row.add_suffix(&use_default);

        for row in [
            enabled.upcast_ref::<gtk::Widget>(),
            time_row.upcast_ref(),
            keep.upcast_ref(),
            folder_row.upcast_ref(),
            default_row.upcast_ref(),
        ] {
            settings.append(row);
        }
        root.append(&settings);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let apply = gtk::Button::with_label("Apply");
        let retry = gtk::Button::builder().label("Retry").visible(false).build();
        actions.append(&apply);
        actions.append(&retry);
        root.append(&actions);

        let message = label("Loading usage backups…", Some("warning"));
        message.set_wrap(true);
        message.set_max_width_chars(64);
        message.set_selectable(true);
        root.append(&message);

        root.append(&label("Backups", Some("heading")));
        let next_label = label("", Some("caption"));
        next_label.set_wrap(true);
        root.append(&next_label);

        let last_error = label("", Some("warning"));
        last_error.set_wrap(true);
        last_error.set_selectable(true);
        last_error.set_visible(false);
        root.append(&last_error);

        let files = boxed_list();
        files.set_visible(false);
        root.append(&files);
        let empty = label("No backups yet.", Some("caption"));
        root.append(&empty);

        let file_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let backup_now = gtk::Button::with_label("Back up now");
        let export_button = gtk::Button::with_label("Export…");
        let import_button = gtk::Button::with_label("Import…");
        file_actions.append(&backup_now);
        file_actions.append(&export_button);
        file_actions.append(&import_button);
        root.append(&file_actions);

        let note = label(
            "Each file holds the usage of every machine in the group. Import it on any PC with ASB to see that usage there.",
            Some("caption"),
        );
        note.set_wrap(true);
        note.set_max_width_chars(64);
        root.append(&note);

        let editor = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            root,
            base: owner.base().into(),
            owner,
            preferences,
            is_closed: Cell::default(),
            is_active: Cell::default(),
            is_loaded: Cell::default(),
            is_loading: Cell::default(),
            generation: Cell::default(),
            status: RefCell::default(),
            folder: RefCell::default(),
            refresh_timer: Source::default(),
            cancellable: RefCell::default(),
            settings,
            enabled,
            time_row,
            hour,
            minute,
            keep,
            folder_row,
            open_folder,
            choose_folder,
            default_row,
            use_default,
            apply,
            retry,
            message,
            next_label,
            last_error,
            files,
            empty,
            backup_now,
            export_button,
            import_button,
            note,
        });

        let weak = &editor.this;
        editor.open_folder.connect_clicked({
            let action = call(weak, |editor| {
                editor.open_backup_folder();
                Ok(())
            });
            move |_| action()
        });
        editor.choose_folder.connect_clicked({
            let action = call(weak, |editor| {
                editor.choose_backup_folder();
                Ok(())
            });
            move |_| action()
        });
        editor.use_default.connect_clicked({
            let action = call(weak, |editor| {
                editor.set_folder("");
                Ok(())
            });
            move |_| action()
        });
        editor.apply.connect_clicked({
            let action = call(weak, |editor| editor.apply_settings());
            move |_| action()
        });
        editor.retry.connect_clicked({
            let action = call(weak, |editor| editor.request_backup(BackupRequest::Read, None));
            move |_| action()
        });
        editor.backup_now.connect_clicked({
            let action = call(weak, |editor| editor.request_backup(BackupRequest::Now, Some(json!({}))));
            move |_| action()
        });
        editor.export_button.connect_clicked({
            let action = call(weak, |editor| {
                editor.export_usage();
                Ok(())
            });
            move |_| action()
        });
        editor.import_button.connect_clicked({
            let action = call(weak, |editor| {
                editor.import_usage();
                Ok(())
            });
            move |_| action()
        });

        editor.update_controls();
        editor
    }

    fn is_done(&self) -> bool {
        self.is_closed.get() || self.owner.is_closed()
    }

    fn update_controls(&self) {
        let ready = self.is_loaded.get() && !self.is_loading.get();
        self.settings.set_sensitive(ready);
        self.apply.set_sensitive(ready);
        self.backup_now.set_sensitive(ready);
        let idle = !self.is_loading.get();
        self.retry.set_sensitive(idle);
        self.export_button.set_sensitive(idle);
        self.import_button.set_sensitive(idle);
    }

    fn form_path(&self) -> String {
        let folder = self.folder.borrow();
        if !folder.is_empty() {
            return folder.clone();
        }
        self.status.borrow().as_ref().map(|status| status.default_path.clone()).unwrap_or_default()
    }

    fn set_folder(&self, folder: &str) {
        self.folder.replace(folder.into());
        let shown = self.form_path();
        let home = home_folder();
        self.folder_row.set_subtitle(c_text(&short_home_path(&shown, &home)));
        self.folder_row.set_tooltip_text((!shown.is_empty()).then_some(c_text(&shown)));
        let default_path = self.status.borrow().as_ref().map(|status| status.default_path.clone()).unwrap_or_default();
        self.default_row.set_subtitle(c_text(&short_home_path(&default_path, &home)));
        self.default_row.set_tooltip_text((!default_path.is_empty()).then_some(c_text(&default_path)));
        self.default_row.set_visible(!folder.is_empty());
    }

    fn render_status(&self, status: BackupStatus, sync_form: bool) -> Step {
        self.status.replace(Some(status.clone()));
        if sync_form {
            let (hour, minute) = status
                .time
                .split_once(':')
                .and_then(|(hour, minute)| Some((hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?)))
                .unwrap_or((0, 0));
            self.enabled.set_active(status.enabled);
            self.hour.set_value(f64::from(hour));
            self.minute.set_value(f64::from(minute));
            self.keep.set_value(status.keep as f64);
            self.folder.replace(status.folder.clone());
        }
        let folder = self.folder.borrow().clone();
        self.set_folder(&folder);
        let now = now_ms();
        let next_text = backup_next_text(&status, now).map_err(|error| {
            print_error(error);
            Stopped
        })?;
        self.next_label.set_label(c_text(&next_text));
        let error_text = backup_error_text(&status);
        self.last_error.set_label(c_text(&error_text));
        self.last_error.set_visible(!error_text.is_empty());
        clear_list(&self.files);
        for file in &status.files {
            let when = backup_when(file.modified_at_ms, now).map_err(|error| {
                print_error(error);
                Stopped
            })?;
            let subtitle = format!("{when} · {}", backup_size(file.bytes));
            let row = adw::ActionRow::builder()
                .title(c_text(&file.name))
                .subtitle(c_text(&subtitle))
                .use_markup(false)
                .build();
            row.set_title_lines(0);
            self.files.append(&row);
        }
        self.files.set_visible(!status.files.is_empty());
        self.empty.set_visible(status.files.is_empty());
        self.schedule_refresh(&status, now)
    }

    fn schedule_refresh(&self, status: &BackupStatus, now: f64) -> Step {
        self.refresh_timer.stop();
        if !status.enabled || !self.is_active.get() || self.is_done() {
            return Ok(());
        }
        let Some(next_at_ms) = status.next_at_ms else { return Ok(()) };
        let delay = backup_refresh_delay(next_at_ms as f64, now).map_err(|error| {
            print_error(error);
            Stopped
        })?;
        let editor = self.this.clone();
        self.refresh_timer.set(glib::timeout_add_local_once(Duration::from_millis(delay.max(0) as u64), move || {
            if let Some(editor) = editor.upgrade() {
                run(|| editor.refresh_now());
            }
        }));
        Ok(())
    }

    pub fn refresh_now(&self) -> Step {
        self.refresh_timer.end();
        self.request_backup(BackupRequest::Read, None)
    }

    fn request_backup(&self, kind: BackupRequest, body: Option<Value>) -> Step {
        if self.is_done() || !self.is_active.get() || self.is_loading.get() || (kind.is_post() && !self.is_loaded.get())
        {
            return Ok(());
        }
        self.is_loading.set(true);
        self.retry.set_visible(false);
        self.message.set_label(kind.pending_text());
        self.update_controls();
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let request = EditorRequest {
            base: self.base.borrow().clone(),
            route: kind.route().into(),
            method: kind.method(),
            body,
            revision: None,
        };
        request.send(&self.this, move |editor, reply| {
            if editor.is_done() || !editor.is_active.get() || generation != editor.generation.get() {
                return Ok(());
            }
            editor.is_loading.set(false);
            match reply {
                Ok(reply) => {
                    let parsed = BackupStatus::read(&Value::Object(reply))
                        .filter(|status| kind != BackupRequest::Now || status.made.is_some());
                    if let Some(status) = parsed {
                        let feedback = match kind {
                            BackupRequest::Apply => "Saved.".into(),
                            BackupRequest::Now => {
                                let made = status.made.as_ref().expect("checked above");
                                backup_made_text(made.machines, made.hours, &made.name)
                            }
                            BackupRequest::Read => String::new(),
                        };
                        let sync_form = !editor.is_loaded.get() || kind == BackupRequest::Apply;
                        editor.is_loaded.set(true);
                        editor.render_status(status, sync_form)?;
                        editor.message.set_label(c_text(&feedback));
                        editor.retry.set_visible(false);
                    } else {
                        editor.message.set_label(INVALID_BACKUP);
                        editor.retry.set_visible(!editor.is_loaded.get());
                    }
                }
                Err(error) => {
                    editor.message.set_label(c_text(&error));
                    editor.retry.set_visible(!editor.is_loaded.get());
                }
            }
            editor.update_controls();
            Ok(())
        })
    }

    fn apply_settings(&self) -> Step {
        if !self.is_loaded.get() || self.is_loading.get() || !self.is_active.get() {
            return Ok(());
        }
        self.hour.update();
        self.minute.update();
        self.keep.update();
        let body = backup_settings_body(
            self.enabled.is_active(),
            self.hour.value_as_int().clamp(0, 23) as u32,
            self.minute.value_as_int().clamp(0, 59) as u32,
            (self.keep.value() as i32).clamp(1, 30) as u32,
            &self.folder.borrow(),
        );
        self.request_backup(BackupRequest::Apply, Some(body))
    }

    fn new_cancellable(&self) -> gio::Cancellable {
        let old = self.cancellable.borrow().clone();
        if let Some(cancellable) = old {
            cancellable.cancel();
        }
        let cancellable = gio::Cancellable::new();
        self.cancellable.replace(Some(cancellable.clone()));
        cancellable
    }

    fn parent_window(&self) -> Option<gtk::Window> {
        self.preferences.upgrade().map(|preferences| preferences.window())
    }

    fn choose(
        &self,
        is_folder: bool,
        is_save: bool,
        chooser: &gtk::FileDialog,
        local_error: &'static str,
        on_path: impl FnOnce(&Rc<Self>, PathBuf) -> Step + 'static,
    ) {
        if !self.is_active.get() || self.is_loading.get() || self.is_done() {
            return;
        }
        let Some(parent) = self.parent_window() else { return };
        self.is_loading.set(true);
        self.update_controls();
        let generation = self.generation.get();
        let cancellable = self.new_cancellable();
        let editor = self.this.clone();
        let done: Done<super::FileReply> = Box::new(move |result| {
            let Some(editor) = editor.upgrade() else { return };
            run(|| {
                if editor.is_done() || !editor.is_active.get() || generation != editor.generation.get() {
                    return Ok(());
                }
                editor.is_loading.set(false);
                editor.update_controls();
                match result {
                    Ok(file) => match file.path() {
                        Some(path) => return on_path(&editor, path),
                        None => editor.message.set_label(local_error),
                    },
                    Err(error) if !is_dismissed(&error) => {
                        editor.message.set_label("Cannot use this choice. Try again.");
                    }
                    Err(_) => {}
                }
                Ok(())
            });
        });
        if is_save {
            self.owner.save_path(chooser, &parent, &cancellable, done);
        } else {
            self.owner.choose_path(chooser, is_folder, &parent, &cancellable, done);
        }
    }

    fn choose_backup_folder(&self) {
        if !self.is_loaded.get() {
            return;
        }
        let chooser = gtk::FileDialog::builder().title("Choose the backup folder").modal(true).build();
        let current = self.form_path();
        if !current.is_empty() && Path::new(&current).is_dir() {
            chooser.set_initial_folder(Some(&gio::File::for_path(&current)));
        }
        self.choose(true, false, &chooser, "Choose a local folder.", |editor, path| {
            editor.set_folder(&path.to_string_lossy());
            Ok(())
        });
    }

    fn open_backup_folder(&self) {
        if self.is_done() || !self.is_active.get() || self.is_loading.get() || !self.is_loaded.get() {
            return;
        }
        let folder = self.folder.borrow().clone();
        let path = match self.status.borrow().as_ref() {
            Some(status) if folder == status.folder => status.path.clone(),
            _ => self.form_path(),
        };
        let Some(parent) = self.parent_window() else { return };
        self.is_loading.set(true);
        self.update_controls();
        let generation = self.generation.get();
        let cancellable = self.new_cancellable();
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        let editor = self.this.clone();
        self.owner.launch_folder(
            &launcher,
            &parent,
            &cancellable,
            Box::new(move |result| {
                let Some(editor) = editor.upgrade() else { return };
                run(|| {
                    if editor.is_done() || !editor.is_active.get() || generation != editor.generation.get() {
                        return Ok(());
                    }
                    editor.is_loading.set(false);
                    editor.update_controls();
                    if let Err(error) = result
                        && !is_dismissed(&error)
                    {
                        editor.message.set_label("Cannot open the folder.");
                    }
                    Ok(())
                });
            }),
        );
    }

    fn run_file_job(&self, is_export: bool, path: PathBuf, pending_text: &str) -> Step {
        if !self.is_active.get() || self.is_loading.get() || self.is_done() {
            return Ok(());
        }
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.is_loading.set(true);
        self.message.set_label(c_text(pending_text));
        self.update_controls();
        let editor = self.this.clone();
        let base = self.base.borrow().clone();
        self.owner.run_file_job(
            is_export,
            base,
            path,
            Box::new(move |result| {
                let Some(editor) = editor.upgrade() else { return };
                run(|| {
                    if editor.is_done() || !editor.is_active.get() || generation != editor.generation.get() {
                        return Ok(());
                    }
                    editor.is_loading.set(false);
                    let text = match result {
                        Ok(text) | Err(text) => text,
                    };
                    editor.message.set_label(c_text(&text));
                    editor.update_controls();
                    Ok(())
                });
            }),
        )
    }

    fn export_usage(&self) {
        let chooser = gtk::FileDialog::builder()
            .title("Export usage")
            .modal(true)
            .initial_name(usage_export_name(now_ms()))
            .build();
        self.choose(false, true, &chooser, "Choose a local file.", |editor, path| {
            editor.run_file_job(true, path, "Exporting…")
        });
    }

    fn import_usage(&self) {
        let chooser = gtk::FileDialog::builder().title("Import usage").modal(true).build();
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        let json_filter = gtk::FileFilter::new();
        json_filter.set_name(Some("ASB usage files"));
        json_filter.add_pattern("*.json");
        let all_filter = gtk::FileFilter::new();
        all_filter.set_name(Some("All files"));
        all_filter.add_pattern("*");
        filters.append(&json_filter);
        filters.append(&all_filter);
        chooser.set_filters(Some(&filters));
        chooser.set_default_filter(Some(&json_filter));
        self.choose(false, false, &chooser, "Choose a local file.", |editor, path| {
            editor.run_file_job(false, path, "Importing…")
        });
    }
}

impl Editor for UsageBackupEditor {
    fn widget(&self) -> &gtk::Box {
        &self.root
    }

    fn set_base(&self, base: &str) {
        self.base.replace(base.into());
    }

    fn set_active(&self, is_active: bool) {
        let is_window_closed = || self.preferences.upgrade().is_none_or(|preferences| preferences.is_closed());
        let is_active = is_active && !self.is_done() && !is_window_closed();
        if self.is_active.replace(is_active) == is_active {
            return;
        }
        if !is_active {
            self.is_loading.set(false);
            self.generation.set(self.generation.get() + 1);
            self.refresh_timer.stop();
            let cancellable = self.cancellable.borrow().clone();
            if let Some(cancellable) = cancellable {
                cancellable.cancel();
            }
            self.update_controls();
            return;
        }
        self.is_loaded.set(false);
        self.update_controls();
        let _ = self.request_backup(BackupRequest::Read, None);
    }

    fn close(&self) {
        self.set_active(false);
        self.is_closed.set(true);
    }
}
