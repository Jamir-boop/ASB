//! Preferences > Phone: phone access and its switches, the phone files, the pairing with its QR code, and the paired phones.
//!
//! The pairing link is a secret of 10 minutes: it shows only without a QR code, and no log has it.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{cairo, glib, pango};
use serde_json::{Value, json};

use super::{EditorOwner, EditorRequest, Preferences, Step, boxed_list, call, clear_list, run, set_row_label};
use crate::logic::cards::QR_HELP;
use crate::logic::cards::times::{age_text, now_ms};
use crate::logic::phone_text::{
    PHONE_FILES_SUBTITLE, PhoneForm, claude_hook_text, codex_hook_text, group_fingerprint, home_folder, paired_phones,
    phone_address_note, phone_address_rows, phone_files_text, phone_form_values, phone_status_text, qr_matrix,
};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::net::request::Method;
use crate::ui::callback::{Source, guard};
use crate::ui::helpers::{c_text, label, set_accessible_label};

/// The switches of each paired phone
const DEVICE_SWITCHES: [(&str, &str); 3] = [
    ("answer", "Answer questions from phones"),
    ("approve", "Approve requests from phones"),
    ("message", "Send messages from phones"),
];
const DEFAULT_PORT: f64 = 4630.0;
const PHONE: &str = "/api/phone";
const SETTINGS: &str = "/api/phone/settings";
const PAIRING: &str = "/api/phone/pairing";
/// The seconds between two reads while a pairing code shows
const POLL: u32 = 3;
const INVALID_RESPONSE: &str = "The phone access response is not valid. Try again.";

/// Draws a QR code in whole modules, centered on white.
pub fn draw_qr(context: &cairo::Context, matrix: Option<&[Vec<bool>]>, width: i32, height: i32) {
    context.set_source_rgb(1.0, 1.0, 1.0);
    let _ = context.paint();
    let Some(matrix) = matrix.filter(|matrix| !matrix.is_empty()) else { return };
    let size = matrix.len() as i32;
    let module = (width.min(height) / size).max(1);
    let start = |length: i32| f64::from((length - module * size).div_euclid(2));
    let (left, top, module) = (start(width), start(height), f64::from(module));
    context.set_source_rgb(0.0, 0.0, 0.0);
    for (y, row) in matrix.iter().enumerate() {
        for (x, _) in row.iter().enumerate().filter(|(_, is_dark)| **is_dark) {
            context.rectangle(left + x as f64 * module, top + y as f64 * module, module, module);
        }
    }
    let _ = context.fill();
}

/// The link and the end time of a pairing reply. `None` for a bad one, also when it has ended already.
fn pairing_of(reply: &Row, now_ms: f64) -> Option<(&str, f64)> {
    let uri = reply.get("uri")?.as_str().filter(|uri| uri.starts_with("asb://pair?"))?;
    let expires_at = reply.get("expiresAtMs").filter(|time| py::is_int(time)).and_then(py::float_of)?;
    (expires_at > now_ms).then_some((uri, expires_at))
}

fn is_status(reply: &Row) -> bool {
    ["devices", "addresses"].iter().all(|key| reply.get(*key).is_some_and(Value::is_array))
}

/// The list below a key of the phone status
fn list<'a>(status: &'a Row, key: &str) -> &'a [Value] {
    status.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// `device.get(key, True)`
fn is_allowed(device: &Row, key: &str) -> bool {
    device.get(key).is_none_or(py::truthy)
}

fn date_text(ms: f64) -> Option<String> {
    let time = py::time::localtime((ms / 1000.0).floor()).ok()?;
    Some(py::strftime("%Y-%m-%d", &time))
}

/// The values that a row of the phones shows
type ShownDevice = [Option<Value>; 4];

struct DeviceRow {
    identity: String,
    remove: gtk::Button,
    /// In the order of `DEVICE_SWITCHES`
    switches: [adw::SwitchRow; 3],
}

/// A pairing code that shows
#[derive(Default)]
struct Pairing {
    uri: String,
    /// 0 for no code
    expires_at: f64,
    /// The phones from before the pairing
    device_ids: Vec<String>,
    matrix: Option<Vec<Vec<bool>>>,
}

/// What a request of the page is for
#[derive(Clone, Debug, PartialEq, Eq)]
enum PhoneRequest {
    Read,
    /// The read of each 3 s while a pairing code shows
    Poll,
    Settings,
    Pairing,
    Permissions(String),
    Revoke(String),
}

/// The Phone page. The Preferences window keeps it.
pub struct PhoneEditor {
    this: Weak<Self>,
    root: gtk::Box,
    owner: Rc<dyn EditorOwner>,
    preferences: Weak<dyn Preferences>,
    base: RefCell<String>,
    is_closed: Cell<bool>,
    is_active: Cell<bool>,
    is_loaded: Cell<bool>,
    pub is_loading: Cell<bool>,
    pub is_poll_loading: Cell<bool>,
    /// Counts the requests, and the ends of a pairing: a poll does not count itself, so each other request drops its reply.
    generation: Cell<u64>,
    pub poll_timer: Source,
    status: RefCell<Row>,
    /// The values that the form got last from the engine
    form_loaded: RefCell<Option<PhoneForm>>,
    /// The engine has the switch for messages.
    has_message: Cell<bool>,
    address_checks: RefCell<Vec<(String, gtk::CheckButton)>>,
    shown_devices: RefCell<Option<Vec<ShownDevice>>>,
    device_rows: RefCell<Vec<DeviceRow>>,
    pairing_code: RefCell<Pairing>,
    has_files: Cell<bool>,
    files_count: Cell<f64>,
    pub is_files_loading: Cell<bool>,
    files_generation: Cell<u64>,
    files_dialog: RefCell<Option<adw::AlertDialog>>,

    settings: gtk::ListBox,
    pub enabled: adw::SwitchRow,
    pub port: adw::SpinRow,
    pub send_text: adw::SwitchRow,
    pub message_row: adw::SwitchRow,
    pub answer: adw::SwitchRow,
    pub approve: adw::SwitchRow,
    pub files_row: adw::ActionRow,
    pub files_summary: gtk::Label,
    pub files_delete: gtk::Button,
    pub hook_status: gtk::Label,
    pub address_list: gtk::ListBox,
    pub address_note: gtk::Label,
    pub apply: gtk::Button,
    pub retry: gtk::Button,
    pub message: gtk::Label,
    pub status_label: gtk::Label,
    pub fingerprint: gtk::Label,
    pub pair: gtk::Button,
    pub pairing: gtk::Box,
    pub qr: gtk::DrawingArea,
    pub link: gtk::Label,
    pub copy: gtk::Button,
    pub qr_help: gtk::Label,
    pub devices: gtk::ListBox,
    pub empty: gtk::Label,
}

impl PhoneEditor {
    pub fn new(owner: Rc<dyn EditorOwner>, preferences: Weak<dyn Preferences>) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let settings = boxed_list();
        let switch = |title: &str, subtitle: &str, is_sensitive: bool| {
            let row = adw::SwitchRow::builder().title(title).subtitle(subtitle).sensitive(is_sensitive).build();
            row.set_subtitle_lines(0);
            row
        };
        let enabled = switch(
            "Allow phone access",
            "Phones on your network can see your sessions and use ASB actions after pairing.",
            true,
        );
        let port = adw::SpinRow::with_range(1024.0, 65535.0, 1.0);
        port.set_title("Port");
        port.set_value(DEFAULT_PORT);
        let send_text = switch(
            "Send message text to phones",
            "Paired phones can read what your agents say to each other, also on the other machines of the group, and the question of a waiting session. Off by default.",
            true,
        );
        let answer = switch(
            "Answer questions from phones",
            "Questions of Claude Code sessions wait for an answer from a paired phone. Needs the Claude Code hook (asb agent claude-hook install). It also sends your reply as a message into a Claude Desktop Code session that ended its turn with a question.",
            false,
        );
        let approve = switch(
            "Approve requests from phones",
            "A paired phone can allow or deny the tool requests and approve the plans of Claude Code sessions. The request on the PC stays. Claude Code asks only in the Manual and accept-edits modes. Needs question answers on.",
            false,
        );
        let message_row = switch(
            "Send messages from phones",
            "A paired phone can send a message into a supported session. Off by default.",
            false,
        );
        let files_row =
            adw::ActionRow::builder().title("Phone files").subtitle(PHONE_FILES_SUBTITLE).use_markup(false).build();
        files_row.set_subtitle_lines(0);
        let files_summary = label("", Some("caption"));
        files_summary.set_valign(gtk::Align::Center);
        let files_delete = gtk::Button::builder().label("Delete phone files now").valign(gtk::Align::Center).build();
        files_delete.add_css_class("destructive-action");
        files_row.add_suffix(&files_summary);
        files_row.add_suffix(&files_delete);
        files_row.set_sensitive(false);
        settings.append(&enabled);
        settings.append(&port);
        for row in [&send_text, &message_row, &answer, &approve] {
            settings.append(row);
        }
        settings.append(&files_row);
        root.append(&settings);

        let wrapped = |text: &str, css_class: &str| {
            let line = label(text, Some(css_class));
            line.set_wrap(true);
            line.set_max_width_chars(64);
            line
        };
        let hook_status = wrapped("", "caption");
        hook_status.set_visible(false);
        root.append(&hook_status);
        root.append(&label("Addresses", Some("heading")));
        let address_list = boxed_list();
        root.append(&address_list);
        let address_note = wrapped("", "caption");
        root.append(&address_note);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let apply = gtk::Button::with_label("Apply");
        actions.append(&apply);
        let retry = gtk::Button::builder().label("Retry").visible(false).build();
        actions.append(&retry);
        root.append(&actions);
        let message = wrapped("Loading phone access…", "warning");
        let status_label = wrapped("", "caption");
        let fingerprint = wrapped("", "monospace");
        fingerprint.set_tooltip_text(Some("Compare this certificate fingerprint with the ASB app."));
        set_accessible_label(&fingerprint, "Certificate fingerprint");
        for line in [&message, &status_label, &fingerprint] {
            line.set_selectable(true);
            root.append(line);
        }

        let pair = gtk::Button::builder().label("Pair a phone").halign(gtk::Align::Start).build();
        root.append(&pair);
        let pairing = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).visible(false).build();
        let qr = gtk::DrawingArea::builder().content_width(240).content_height(240).halign(gtk::Align::Center).build();
        set_accessible_label(&qr, "Phone pairing QR code");
        pairing.append(&qr);
        let instruction = label(
            "Scan the code with ASB on the phone or with the phone camera. Or copy the link and paste it in ASB. The code works once and ends in 10 minutes.",
            Some("caption"),
        );
        instruction.set_wrap(true);
        pairing.append(&instruction);
        let link = label("", Some("monospace"));
        link.set_wrap(true);
        link.set_wrap_mode(pango::WrapMode::Char);
        link.set_max_width_chars(48);
        link.set_selectable(true);
        pairing.append(&link);
        let copy = gtk::Button::builder().label("Copy link").halign(gtk::Align::Start).build();
        pairing.append(&copy);
        let qr_help = label(QR_HELP, Some("caption"));
        qr_help.set_wrap(true);
        pairing.append(&qr_help);
        root.append(&pairing);
        root.append(&label("Paired phones", Some("heading")));
        let devices = boxed_list();
        root.append(&devices);
        let empty = label("No paired phones.", Some("caption"));
        root.append(&empty);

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
            is_poll_loading: Cell::default(),
            generation: Cell::default(),
            poll_timer: Source::default(),
            status: RefCell::default(),
            form_loaded: RefCell::default(),
            has_message: Cell::default(),
            address_checks: RefCell::default(),
            shown_devices: RefCell::default(),
            device_rows: RefCell::default(),
            pairing_code: RefCell::default(),
            has_files: Cell::default(),
            files_count: Cell::default(),
            is_files_loading: Cell::default(),
            files_generation: Cell::default(),
            files_dialog: RefCell::default(),
            settings,
            enabled,
            port,
            send_text,
            message_row,
            answer,
            approve,
            files_row,
            files_summary,
            files_delete,
            hook_status,
            address_list,
            address_note,
            apply,
            retry,
            message,
            status_label,
            fingerprint,
            pair,
            pairing,
            qr,
            link,
            copy,
            qr_help,
            devices,
            empty,
        });
        editor.connect_signals();
        editor.update_controls();
        editor
    }

    fn connect_signals(&self) {
        let on = |work: fn(&Rc<Self>) -> Step| call(&self.this, work);
        let clicked = on(|editor| {
            editor.confirm_delete_files();
            Ok(())
        });
        self.files_delete.connect_clicked(move |_| clicked());
        let changed = on(|editor| {
            editor.send_text_changed();
            Ok(())
        });
        self.send_text.connect_active_notify(move |_| changed());
        let changed = on(|editor| {
            editor.update_hook_status();
            editor.answer_changed();
            Ok(())
        });
        self.answer.connect_active_notify(move |_| changed());
        let clicked = on(|editor| editor.apply_settings());
        self.apply.connect_clicked(move |_| clicked());
        let clicked = on(|editor| editor.request_phone(&PhoneRequest::Read, None));
        self.retry.connect_clicked(move |_| clicked());
        let clicked = on(|editor| editor.pair_phone());
        self.pair.connect_clicked(move |_| clicked());
        let clicked = on(|editor| {
            editor.copy_pairing();
            Ok(())
        });
        self.copy.connect_clicked(move |_| clicked());
        let editor = self.this.clone();
        self.qr.set_draw_func(move |_, context, width, height| {
            if let Some(editor) = editor.upgrade() {
                guard((), || draw_qr(context, editor.pairing_code.borrow().matrix.as_deref(), width, height));
            }
        });
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn set_base(&self, base: &str) {
        self.base.replace(base.into());
    }

    /// The files dialog, while it shows
    pub fn files_dialog(&self) -> Option<adw::AlertDialog> {
        self.files_dialog.borrow().clone()
    }

    fn is_done(&self) -> bool {
        self.is_closed.get() || self.owner.is_closed()
    }

    pub fn set_active(&self, is_active: bool) -> Step {
        let is_window_closed = || self.preferences.upgrade().is_none_or(|preferences| preferences.is_closed());
        let is_active = is_active && !self.is_done() && !is_window_closed();
        if self.is_active.replace(is_active) == is_active {
            return Ok(());
        }
        if is_active {
            // The addresses can change while the pane is hidden, so each open reads them again; `render_status` keeps form edits.
            self.is_loaded.set(false);
            return self.request_phone(&PhoneRequest::Read, None);
        }
        self.is_loading.set(false);
        self.is_poll_loading.set(false);
        self.is_files_loading.set(false);
        self.files_generation.set(self.files_generation.get() + 1);
        if let Some(dialog) = self.files_dialog.take() {
            dialog.force_close();
        }
        self.stop_pairing();
        Ok(())
    }

    /// The hook lines matter only while the answer switch is on.
    fn update_hook_status(&self) {
        self.hook_status.set_visible(!self.hook_status.label().is_empty() && self.answer.is_active());
    }

    /// The answer switch needs the message text switch.
    fn send_text_changed(&self) {
        let is_on = self.send_text.is_active();
        let is_saved = self.status.borrow().truthy("answer");
        self.answer.set_active(is_on && is_saved);
        self.answer.set_sensitive(is_on);
    }

    /// The approve switch works only with the answer switch on.
    fn answer_changed(&self) {
        let is_on = self.answer.is_active();
        let is_saved = self.status.borrow().truthy("approve");
        self.approve.set_active(is_on && is_saved);
        self.approve.set_sensitive(is_on);
    }

    fn update_controls(&self) {
        let is_open = !self.is_loading.get() && !self.is_closed.get();
        let is_ready = self.is_loaded.get() && is_open;
        let status = self.status.borrow().clone();
        self.settings.set_sensitive(is_ready);
        self.address_list.set_sensitive(is_ready);
        self.apply.set_sensitive(is_ready);
        self.pair.set_sensitive(is_ready && status.truthy("running"));
        self.retry.set_sensitive(is_open);
        for row in &*self.device_rows.borrow() {
            row.remove.set_sensitive(is_ready);
        }
        for device in list(&status, "devices").iter().filter_map(Value::as_object) {
            let switches = self.switches(device.text("id"));
            for ((key, _), switch) in DEVICE_SWITCHES.iter().zip(switches.iter().flatten()) {
                switch.set_sensitive(is_ready && device.contains_key(*key) && status.truthy(key));
                if is_ready {
                    switch.set_active(is_allowed(device, key));
                }
            }
        }
        let has_files = is_ready && self.has_files.get();
        self.files_row.set_sensitive(has_files);
        self.files_delete.set_sensitive(has_files && self.files_count.get() > 0.0 && !self.is_files_loading.get());
    }

    /// The switches of a paired phone
    pub fn switches(&self, identity: &str) -> Option<[adw::SwitchRow; 3]> {
        self.device_rows.borrow().iter().find(|row| row.identity == identity).map(|row| row.switches.clone())
    }

    // The phone files

    fn render_files(&self, summary: &Value) {
        let text = phone_files_text(summary);
        self.has_files.set(!text.is_empty());
        let count = summary.get("count").and_then(py::float_of).filter(|_| !text.is_empty());
        self.files_count.set(count.unwrap_or_default());
        self.files_summary.set_label(&text);
        self.update_controls();
    }

    /// Reads the count and the size of the phone files, or deletes them all.
    fn request_phone_files(&self, is_delete: bool) -> Step {
        if self.is_done() || !self.is_active.get() || self.is_files_loading.get() {
            return Ok(());
        }
        let generation = self.files_generation.get() + 1;
        self.files_generation.set(generation);
        self.is_files_loading.set(true);
        self.update_controls();
        let base = self.base.borrow().clone();
        let request = if is_delete {
            let read = EditorRequest::read(base, "/api/phone/files/delete");
            EditorRequest { method: Method::POST, body: Some(json!({})), ..read }
        } else {
            EditorRequest::read(base, "/api/phone/files")
        };
        request.send(&self.this, move |editor, reply| {
            if editor.is_done() || !editor.is_active.get() || generation != editor.files_generation.get() {
                return Ok(());
            }
            editor.is_files_loading.set(false);
            match reply {
                Ok(_) if is_delete => {
                    editor.message.set_label("Phone files deleted.");
                    // The reply of a delete has the count 0, so read the real status after it.
                    return editor.request_phone_files(false);
                }
                Err(error) if is_delete => editor.message.set_label(c_text(&error)),
                reply => editor.render_files(&reply.map_or(Value::Null, Value::Object)),
            }
            editor.update_controls();
            Ok(())
        })
    }

    fn can_delete_files(&self) -> bool {
        self.is_active.get() && self.is_loaded.get() && !self.is_loading.get() && !self.is_files_loading.get()
    }

    pub fn confirm_delete_files(&self) {
        let has_files = self.has_files.get() && self.files_count.get() > 0.0;
        let Some(preferences) = self.preferences.upgrade().filter(|_| has_files && self.can_delete_files()) else {
            return;
        };
        let body = "This deletes every file sent from the phone in ASB's phone-files folder. Sessions will no longer be able to read them.";
        let dialog = adw::AlertDialog::new(Some("Delete phone files now?"), Some(body));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("delete", "Delete");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let delete =
            call(
                &self.this,
                |editor| {
                    if editor.can_delete_files() { editor.request_phone_files(true) } else { Ok(()) }
                },
            );
        dialog.connect_response(Some("delete"), move |_, _| delete());
        let editor = self.this.clone();
        dialog.connect_closed(move |closed| {
            if let Some(editor) = editor.upgrade()
                && editor.files_dialog().as_ref() == Some(closed)
            {
                editor.files_dialog.take();
            }
        });
        self.files_dialog.replace(Some(dialog.clone()));
        dialog.present(Some(&preferences.window()));
    }

    // The status

    /// The values that the form shows now
    fn form(&self) -> PhoneForm {
        PhoneForm {
            enabled: self.enabled.is_active(),
            port: self.port.value() as i64,
            addresses: self.checked_addresses(),
            send_text: self.send_text.is_active(),
            answer: self.answer.is_active(),
            approve: self.approve.is_active(),
            message: self.message_row.is_active(),
        }
    }

    fn checked_addresses(&self) -> Vec<String> {
        let checks = self.address_checks.borrow();
        checks.iter().filter(|(_, check)| check.is_active()).map(|(address, _)| address.clone()).collect()
    }

    /// Shows a status. `sync_form` also writes the form, unless it has edits that are not saved.
    fn render_status(&self, status: Row, sync_form: bool) -> Step {
        self.status.replace(status.clone());
        self.is_loaded.set(true);
        self.has_message.set(status.contains_key("message"));
        self.status_label.set_label(c_text(&phone_status_text(&status)));
        self.fingerprint.set_label(c_text(&group_fingerprint(status.text("fingerprint"))));
        let home = home_folder();
        let hooks =
            [claude_hook_text(status.get("claudeHook"), &home), codex_hook_text(status.get("codexHook"), &home)];
        let hooks: Vec<_> = hooks.into_iter().filter(|text| !text.is_empty()).collect();
        self.hook_status.set_label(c_text(&hooks.join("\n")));
        self.update_hook_status();
        if sync_form {
            self.render_form(&status);
        }
        self.update_devices();
        if sync_form && self.is_active.get() { self.request_phone_files(false) } else { Ok(()) }
    }

    fn render_form(&self, status: &Row) {
        let form = self.form();
        let shown = phone_form_values(self.form_loaded.borrow().as_ref(), Some(&form), status);
        let saved = phone_form_values(None, None, status);
        // The form shows a dependent switch as off while its parent is off, so the loaded values do the same.
        let answer = saved.send_text && saved.answer;
        self.form_loaded.replace(Some(PhoneForm { answer, approve: answer && saved.approve, ..saved }));
        self.enabled.set_active(shown.enabled);
        self.send_text.set_active(shown.send_text);
        self.message_row.set_active(shown.message);
        self.message_row.set_sensitive(self.has_message.get());
        self.answer.set_active(shown.answer && shown.send_text);
        self.approve.set_active(shown.approve && shown.answer && shown.send_text);
        clear_list(&self.address_list);
        let addresses = list(status, "addresses");
        // A checked address that is absent now stays as "Not on this PC now"; a new address is unchecked.
        let rows = phone_address_rows(addresses, &shown.addresses);
        let mut checks: Vec<(String, gtk::CheckButton)> = Vec::new();
        for item in &rows {
            let check = gtk::CheckButton::builder()
                .active(shown.addresses.contains(&item.address))
                .valign(gtk::Align::Center)
                .build();
            let row = adw::ActionRow::builder()
                .title(item.title)
                .subtitle(c_text(&item.subtitle))
                .use_markup(false)
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            self.address_list.append(&row);
            // The last one counts when an address is there twice.
            match checks.iter_mut().find(|(address, _)| *address == item.address) {
                Some(known) => known.1 = check,
                None => checks.push((item.address.clone(), check)),
            }
        }
        self.address_checks.replace(checks);
        self.address_list.set_visible(!rows.is_empty());
        let note = phone_address_note(addresses);
        self.address_note.set_label(&note);
        self.address_note.set_visible(!note.is_empty());
        self.port.set_value(shown.port as f64);
    }

    fn update_devices(&self) {
        let status = self.status.borrow().clone();
        let devices = paired_phones(list(&status, "devices"));
        // The pairing poll every 3 s must not make the same rows again: that drops the keyboard focus of a Remove button.
        let shown = |device: &&Row| ["id", "name", "createdAtMs", "lastSeenAtMs"].map(|key| device.get(key).cloned());
        let shown: Vec<_> = devices.iter().map(shown).collect();
        if self.shown_devices.borrow().as_ref() != Some(&shown) {
            self.shown_devices.replace(Some(shown));
            self.render_devices(&devices);
        }
        self.empty.set_visible(devices.is_empty());
        self.devices.set_visible(!devices.is_empty());
    }

    fn render_devices(&self, devices: &[&Row]) {
        clear_list(&self.devices);
        self.device_rows.replace(Vec::new());
        for device in devices {
            let row = self.add_device(device);
            self.device_rows.borrow_mut().push(row);
        }
    }

    fn add_device(&self, device: &Row) -> DeviceRow {
        let (identity, name) = (device.text("id").to_owned(), device.text("name"));
        let created = device.millis("createdAtMs").filter(|created| *created != 0.0);
        let date = created.map_or(Some("Unknown".into()), date_text).unwrap_or_default();
        let last_seen = age_text(device.millis("lastSeenAtMs"), now_ms());
        let row = adw::ActionRow::builder()
            .title(c_text(name))
            .subtitle(format!("Paired {date}\nLast seen {last_seen}"))
            .use_markup(false)
            .build();
        row.set_title_lines(0);
        let remove = gtk::Button::builder().label("Remove").valign(gtk::Align::Center).build();
        set_accessible_label(&remove, &format!("Remove {name}"));
        let removed = identity.clone();
        let revoke = call(&self.this, move |editor| editor.revoke_device(&removed));
        remove.connect_clicked(move |_| revoke());
        row.add_suffix(&remove);
        self.devices.append(&row);
        let switches = DEVICE_SWITCHES.map(|(key, title)| {
            let switch =
                adw::SwitchRow::builder().title(title).active(is_allowed(device, key)).margin_start(16).build();
            set_row_label(&switch, &format!("{title} ({name})"));
            let (editor, identity) = (self.this.clone(), identity.clone());
            switch.connect_active_notify(move |switch| {
                if let Some(editor) = editor.upgrade() {
                    run(|| editor.device_permission_changed(switch, &identity, key));
                }
            });
            self.devices.append(&switch);
            switch
        });
        DeviceRow { identity, remove, switches }
    }

    fn device_permission_changed(&self, switch: &adw::SwitchRow, identity: &str, key: &str) -> Step {
        if !self.is_loaded.get() || self.is_loading.get() || !self.is_active.get() || !switch.get_sensitive() {
            return Ok(());
        }
        let status = self.status.borrow().clone();
        let mut devices = list(&status, "devices").iter().filter_map(Value::as_object);
        let Some(device) = devices.find(|device| device.text("id") == identity) else { return Ok(()) };
        if switch.is_active() == is_allowed(device, key) {
            return Ok(());
        }
        let flag = |(name, _): (&str, &str)| {
            let is_on = if name == key { switch.is_active() } else { is_allowed(device, name) };
            (name.to_owned(), is_on.into())
        };
        let flags = DEVICE_SWITCHES.map(flag).into_iter().collect();
        self.request_phone(&PhoneRequest::Permissions(identity.into()), Some(Value::Object(flags)))
    }

    // The requests

    fn request_phone(&self, request: &PhoneRequest, body: Option<Value>) -> Step {
        let is_poll = *request == PhoneRequest::Poll;
        let is_busy = self.is_loading.get() || is_poll && self.is_poll_loading.get();
        if self.is_done() || !self.is_active.get() || is_busy {
            return Ok(());
        }
        if is_poll {
            self.is_poll_loading.set(true);
        } else {
            self.generation.set(self.generation.get() + 1);
            self.is_poll_loading.set(false);
            self.is_loading.set(true);
            let is_read = *request == PhoneRequest::Read;
            self.message.set_label(if is_read { "Loading phone access…" } else { "Saving phone access…" });
            self.retry.set_visible(false);
            self.update_controls();
        }
        let generation = self.generation.get();
        let sync_form = !is_poll && (!self.is_loaded.get() || *request == PhoneRequest::Settings);
        let of_device = |identity: &str, action: &str| {
            format!("/api/phone/devices/{}/{action}", glib::Uri::escape_string(identity, None, false))
        };
        let (route, method) = match request {
            PhoneRequest::Read | PhoneRequest::Poll => (PHONE.into(), Method::GET),
            PhoneRequest::Settings => (SETTINGS.into(), Method::POST),
            PhoneRequest::Pairing => (PAIRING.into(), Method::POST),
            PhoneRequest::Permissions(identity) => (of_device(identity, "permissions"), Method::POST),
            PhoneRequest::Revoke(identity) => (of_device(identity, "revoke"), Method::POST),
        };
        let request = request.clone();
        let base = self.base.borrow().clone();
        EditorRequest { base, route, method, body, revision: None }.send(&self.this, move |editor, reply| {
            if editor.is_done() || !editor.is_active.get() || generation != editor.generation.get() {
                return Ok(());
            }
            if is_poll {
                editor.is_poll_loading.set(false);
                if editor.expire_pairing() {
                    return Ok(());
                }
            } else {
                editor.is_loading.set(false);
            }
            editor.take_reply(&request, reply, sync_form)?;
            editor.update_controls();
            Ok(())
        })
    }

    fn take_reply(&self, request: &PhoneRequest, reply: Result<Row, String>, sync_form: bool) -> Step {
        let is_pairing = *request == PhoneRequest::Pairing;
        let is_valid = |reply: &Row| if is_pairing { pairing_of(reply, now_ms()).is_some() } else { is_status(reply) };
        let reply =
            match reply.and_then(|reply| if is_valid(&reply) { Ok(reply) } else { Err(INVALID_RESPONSE.into()) }) {
                Ok(reply) => reply,
                Err(error) => {
                    self.message.set_label(c_text(&error));
                    self.retry.set_visible(!self.is_loaded.get());
                    return Ok(());
                }
            };
        if is_pairing {
            self.show_pairing(&reply);
            self.message.set_label("");
            return Ok(());
        }
        if *request == PhoneRequest::Settings {
            // The saved values replace the edits.
            self.form_loaded.take();
        }
        let warning = reply.text("warning").to_owned();
        self.render_status(reply, sync_form)?;
        let feedback = match request {
            PhoneRequest::Read | PhoneRequest::Poll | PhoneRequest::Pairing => "",
            PhoneRequest::Settings | PhoneRequest::Permissions(_) => "Saved.",
            PhoneRequest::Revoke(_) => "Phone removed.",
        };
        let space = if feedback.is_empty() || warning.is_empty() { "" } else { " " };
        self.message.set_label(c_text(&format!("{feedback}{space}{warning}")));
        if *request == PhoneRequest::Poll {
            self.check_pairing();
        }
        Ok(())
    }

    /// Ends the pairing when a new phone is there, or when the engine has no such code any more.
    fn check_pairing(&self) {
        let status = self.status.borrow().clone();
        let devices: Vec<_> = list(&status, "devices").iter().filter_map(Value::as_object).collect();
        let (newest, is_more, expires_at) = {
            let pairing = self.pairing_code.borrow();
            let is_new = |device: &&&Row| !pairing.device_ids.iter().any(|known| known == device.text("id"));
            let created = |device: &Row| device.millis("createdAtMs").unwrap_or_default();
            let new = devices.iter().filter(is_new).copied();
            let newest = new.reduce(|newest, device| if created(device) > created(newest) { device } else { newest });
            (newest, devices.len() > pairing.device_ids.len(), pairing.expires_at)
        };
        let code = status.get("pairing").and_then(|pairing| pairing.get("expiresAtMs")).and_then(py::float_of);
        if let Some(newest) = newest.filter(|_| is_more) {
            self.stop_pairing();
            self.message.set_label(c_text(&format!("Paired: {}", newest.text("name"))));
        } else if !status.truthy("running") || code != Some(expires_at) {
            self.stop_pairing();
            self.message.set_label("This pairing code is no longer valid. Pair a phone to make a new one.");
        }
    }

    /// The page can send a request that changes something.
    fn is_ready(&self) -> bool {
        self.is_loaded.get() && !self.is_loading.get() && self.is_active.get()
    }

    fn apply_settings(&self) -> Step {
        if !self.is_ready() {
            return Ok(());
        }
        let form = self.form();
        let mut body = json!({
            "enabled": form.enabled,
            "bindAddresses": form.addresses,
            "port": form.port,
            "sendText": form.send_text,
            "answer": form.answer,
            "approve": form.approve,
        });
        if self.has_message.get() {
            body["message"] = form.message.into();
        }
        self.stop_pairing();
        self.request_phone(&PhoneRequest::Settings, Some(body))
    }

    fn pair_phone(&self) -> Step {
        if !self.is_ready() || !self.status.borrow().truthy("running") {
            return Ok(());
        }
        self.stop_pairing();
        self.request_phone(&PhoneRequest::Pairing, Some(json!({})))
    }

    fn revoke_device(&self, identity: &str) -> Step {
        if !self.is_ready() {
            return Ok(());
        }
        self.stop_pairing();
        self.request_phone(&PhoneRequest::Revoke(identity.into()), Some(json!({})))
    }

    // The pairing

    fn show_pairing(&self, reply: &Row) {
        let Some((uri, expires_at)) = pairing_of(reply, f64::MIN) else { return };
        let matrix = qr_matrix(uri);
        let has_code = matrix.is_some();
        let status = self.status.borrow().clone();
        let devices = list(&status, "devices").iter().filter_map(Value::as_object);
        let device_ids = devices.map(|device| device.text("id").to_owned()).collect();
        self.link.set_label(if has_code { "" } else { c_text(uri) });
        self.pairing_code.replace(Pairing { uri: uri.into(), expires_at, device_ids, matrix });
        self.qr.set_visible(has_code);
        self.qr.queue_draw();
        self.link.set_visible(!has_code);
        self.qr_help.set_visible(!has_code);
        self.copy.set_visible(true);
        self.pairing.set_visible(true);
        let editor = self.this.clone();
        self.poll_timer.set(glib::timeout_add_seconds_local(POLL, move || {
            let Some(editor) = editor.upgrade() else { return glib::ControlFlow::Break };
            guard(None, || Some(editor.poll_pairing())).unwrap_or_else(|| {
                editor.poll_timer.end();
                glib::ControlFlow::Break
            })
        }));
    }

    fn copy_pairing(&self) {
        let uri = self.pairing_code.borrow().uri.clone();
        if self.is_active.get() && !uri.is_empty() && !self.expire_pairing() {
            self.root.clipboard().set_text(&uri);
        }
    }

    fn expire_pairing(&self) -> bool {
        let expires_at = self.pairing_code.borrow().expires_at;
        if expires_at == 0.0 || now_ms() < expires_at {
            return false;
        }
        self.stop_pairing();
        self.message.set_label("This pairing code has expired. Pair a phone to make a new one.");
        true
    }

    pub fn poll_pairing(&self) -> glib::ControlFlow {
        if !self.is_active.get() || self.is_done() || self.pairing_code.borrow().uri.is_empty() {
            self.stop_pairing();
            return glib::ControlFlow::Break;
        }
        if self.expire_pairing() {
            return glib::ControlFlow::Break;
        }
        if self.request_phone(&PhoneRequest::Poll, None).is_err() {
            // An error ends the timer, as in Python.
            self.poll_timer.end();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    }

    fn stop_pairing(&self) {
        self.generation.set(self.generation.get() + 1);
        self.is_poll_loading.set(false);
        self.poll_timer.stop();
        self.pairing_code.take();
        self.pairing.set_visible(false);
        self.link.set_label("");
    }

    pub fn close(&self) {
        // A page that goes away sends no request, so this cannot fail.
        let _ = self.set_active(false);
        self.is_closed.set(true);
    }
}
