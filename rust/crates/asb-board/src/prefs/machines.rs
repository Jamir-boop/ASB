//! Preferences > Machines: machine group members, invite/join panels, settings, and updates.
//!
//! A join link holds a secret: it goes only to the join panel and clipboard, never to logs or errors.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{glib, pango};
use serde_json::{Value, json};

use super::phone::draw_qr;
use super::{EditorOwner, EditorRequest, Preferences, Step, Stopped, boxed_list, call, clear_list};
use crate::logic::cards::QR_HELP;
use crate::logic::cards::bridge::{bridge_valid, machine_bridge_line};
use crate::logic::cards::times::now_ms;
use crate::logic::machine_text::{
    JoinLink, MACHINE_ALONE, MACHINE_GROUP_LOST, MACHINE_INTRO, MACHINE_OFF, MachinesView, is_machine_name,
    join_link_summary, machine_asb_line, machine_can_update, machine_confirm_body, machine_invite_text,
    machine_member_subtitle, machine_outdated, machine_phones_text, machine_updating, machines_view,
};
use crate::logic::phone_text::{group_fingerprint, qr_matrix};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::net::request::Method;
use crate::ui::callback::{Source, guard, print_error};
use crate::ui::helpers::{c_text, label, set_accessible_label};

const INVALID_GROUP: &str = "The machine group response is not valid. Try again.";
const POLL_SECONDS: u32 = 5;
const OWN_UPDATE_GRACE: Duration = Duration::from_secs(600);

fn list<'a>(row: &'a Row, key: &str) -> &'a [Value] {
    row.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn objects(items: &[Value]) -> impl Iterator<Item = &Row> {
    items.iter().filter_map(Value::as_object)
}

type ShownMember = (String, String, String, bool, bool, bool);

#[derive(Default)]
struct InviteState {
    link: String,
    expires_at_ms: f64,
    member_ids: HashSet<String>,
    matrix: Option<Vec<Vec<bool>>>,
}

fn text_label(value: &str, css: Option<&str>, width: i32, selectable: bool) -> gtk::Label {
    let widget = label(value, css);
    widget.set_wrap(true);
    widget.set_max_width_chars(width);
    widget.set_selectable(selectable);
    widget
}

fn boxed_with(rows: &[&gtk::Widget]) -> gtk::ListBox {
    let list = boxed_list();
    for row in rows {
        list.append(*row);
    }
    list
}

fn action_button(title: &str, css: Option<&str>) -> gtk::Button {
    let button =
        gtk::Button::builder().label(c_text(title)).halign(gtk::Align::Start).valign(gtk::Align::Center).build();
    if let Some(css) = css {
        button.add_css_class(css);
    }
    button
}

fn outdated_label() -> gtk::Label {
    let widget = gtk::Label::builder().label("Outdated").valign(gtk::Align::Center).build();
    widget.add_css_class("warning");
    widget.add_css_class("caption-heading");
    widget
}

fn show_fingerprint(widget: &gtk::Label, value: &str) {
    widget.set_label(c_text(&group_fingerprint(value)));
    // Setting a new label text resets the accessible label on GtkLabel.
    set_accessible_label(widget, "Certificate fingerprint");
}

/// The Machines page. The Preferences window keeps it.
pub struct MachinesEditor {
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
    pub is_bridge_loading: Cell<bool>,
    generation: Cell<u64>,
    pub poll_timer: Source,
    dialog: RefCell<Option<adw::AlertDialog>>,
    bridge: RefCell<Option<Row>>,
    group: RefCell<Row>,
    view: RefCell<MachinesView>,
    summary: RefCell<Option<JoinLink>>,
    invite_state: RefCell<InviteState>,
    remove_buttons: RefCell<Vec<gtk::Button>>,
    update_buttons: RefCell<Vec<gtk::Button>>,
    rows_shown: RefCell<Option<Vec<ShownMember>>>,
    own: RefCell<Row>,
    updating: RefCell<(String, String)>,
    pub own_update_ends: Cell<Option<Instant>>,
    syncing_settings: Cell<bool>,

    pub body: gtk::Box,
    pub off: gtk::Box,
    pub phone_button: gtk::Button,
    pub self_row: adw::ActionRow,
    pub self_outdated: gtk::Label,
    pub self_update: gtk::Button,
    pub others_heading: gtk::Label,
    pub others: gtk::ListBox,
    pub empty: gtk::Label,
    pub phones: gtk::Label,
    pub alone: gtk::Label,
    pub board_sync: adw::SwitchRow,
    pub auto_update: adw::SwitchRow,
    pub board_sync_box: gtk::ListBox,
    pub actions: gtk::Box,
    pub add_button: gtk::Button,
    pub leave_button: gtk::Button,
    pub join_open: gtk::Button,
    pub invite_box: gtk::Box,
    pub invite_help: gtk::Label,
    pub qr: gtk::DrawingArea,
    pub link: gtk::Label,
    pub copy_button: gtk::Button,
    pub qr_help: gtk::Label,
    pub own_fingerprint: gtk::Label,
    pub spinner: gtk::Spinner,
    pub invite_cancel: gtk::Button,
    pub join_box: gtk::Box,
    pub join_link: adw::EntryRow,
    pub compare: gtk::Box,
    pub compare_heading: gtk::Label,
    pub inviter_fingerprint: gtk::Label,
    pub compare_help: gtk::Label,
    pub same: gtk::CheckButton,
    pub not_link: gtk::Label,
    pub join_name: adw::EntryRow,
    pub join_button: gtk::Button,
    pub join_cancel: gtk::Button,
    pub message: gtk::Label,
    pub retry: gtk::Button,
}

impl MachinesEditor {
    pub fn new(owner: Rc<dyn EditorOwner>, preferences: Weak<dyn Preferences>) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let body = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).visible(false).build();

        let off = gtk::Box::new(gtk::Orientation::Vertical, 8);
        off.append(&text_label(MACHINE_OFF, Some("warning"), 64, false));
        let phone_button = action_button("Open Phone settings", None);
        off.append(&phone_button);
        body.append(&off);
        body.append(&text_label(MACHINE_INTRO, Some("caption"), 64, false));
        body.append(&label("This machine", Some("heading")));

        let self_row = adw::ActionRow::builder().use_markup(false).build();
        self_row.set_subtitle_lines(0);
        let self_outdated = outdated_label();
        self_row.add_suffix(&self_outdated);
        let self_update = action_button("Update", None);
        self_row.add_suffix(&self_update);
        body.append(&boxed_with(&[self_row.upcast_ref()]));

        let others_heading = label("Other machines", Some("heading"));
        let others = boxed_list();
        let empty = text_label("No other machine is in the group.", Some("caption"), 64, false);
        let phones = text_label("", Some("caption"), 64, false);
        let alone = text_label(MACHINE_ALONE, Some("caption"), 64, false);
        for widget in [
            others_heading.upcast_ref::<gtk::Widget>(),
            others.upcast_ref(),
            empty.upcast_ref(),
            phones.upcast_ref(),
            alone.upcast_ref(),
        ] {
            body.append(widget);
        }

        let board_sync = adw::SwitchRow::builder()
            .title("Sync pins and marks")
            .subtitle("Pins, read marks, mutes, and the drawer are the same on all machines of the group.")
            .build();
        board_sync.set_subtitle_lines(0);
        let auto_update = adw::SwitchRow::builder()
            .title("Update ASB automatically")
            .subtitle("This machine installs a newer ASB from another machine in the group.")
            .build();
        auto_update.set_subtitle_lines(0);
        let board_sync_box = boxed_with(&[board_sync.upcast_ref(), auto_update.upcast_ref()]);
        body.append(&board_sync_box);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let add_button = action_button("Add a machine", None);
        let leave_button = action_button("Leave the group", Some("destructive-action"));
        let join_open = action_button("Join a group", None);
        actions.append(&add_button);
        actions.append(&leave_button);
        actions.append(&join_open);
        body.append(&actions);

        // Invite panel
        let invite_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(10).visible(false).build();
        invite_box.append(&label("Add a machine", Some("heading")));
        let invite_help = text_label("", Some("caption"), 64, false);
        invite_box.append(&invite_help);
        let share = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let qr = gtk::DrawingArea::builder()
            .content_width(156)
            .content_height(156)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .build();
        set_accessible_label(&qr, "Machine join QR code");
        share.append(&qr);
        let side = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let link = text_label("", Some("monospace"), 44, true);
        link.set_wrap_mode(pango::WrapMode::Char);
        side.append(&link);
        let copy_button = action_button("Copy link", None);
        side.append(&copy_button);
        let qr_help = text_label(QR_HELP, Some("caption"), 64, false);
        side.append(&qr_help);
        share.append(&side);
        invite_box.append(&share);
        invite_box.append(&label("Fingerprint of this machine", Some("heading")));
        let own_fingerprint = text_label("", Some("monospace"), 40, true);
        invite_box.append(&own_fingerprint);
        invite_box.append(&text_label(
            "The other machine shows this fingerprint before it joins. Check that both are the same.",
            Some("caption"),
            64,
            false,
        ));
        let waiting = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let spinner = gtk::Spinner::builder().spinning(true).build();
        waiting.append(&spinner);
        waiting.append(&text_label("Waiting for the other machine…", None, 64, false));
        let waiting_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        waiting_row.append(&waiting);
        let invite_cancel = action_button("Cancel", None);
        waiting_row.append(&invite_cancel);
        invite_box.append(&waiting_row);
        body.append(&invite_box);

        // Join panel
        let join_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(10).visible(false).build();
        join_box.append(&label("Join a group", Some("heading")));
        let join_link = adw::EntryRow::builder().title("Join link").build();
        join_box.append(&boxed_with(&[join_link.upcast_ref()]));
        let compare = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(10).visible(false).build();
        let compare_heading = label("", Some("heading"));
        compare_heading.set_wrap(true);
        let inviter_fingerprint = text_label("", Some("monospace"), 40, true);
        let compare_help = text_label("", Some("caption"), 64, false);
        let same = gtk::CheckButton::with_label("It is the same");
        for widget in [
            compare_heading.upcast_ref::<gtk::Widget>(),
            inviter_fingerprint.upcast_ref(),
            compare_help.upcast_ref(),
            same.upcast_ref(),
        ] {
            compare.append(widget);
        }
        join_box.append(&compare);
        let not_link = text_label("This is not an ASB join link.", Some("caption"), 64, false);
        not_link.set_visible(false);
        join_box.append(&not_link);
        let join_name = adw::EntryRow::builder().title("Name for this machine").build();
        join_box.append(&boxed_with(&[join_name.upcast_ref()]));
        let join_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let join_button = action_button("Join", Some("suggested-action"));
        let join_cancel = action_button("Cancel", None);
        join_row.append(&join_button);
        join_row.append(&join_cancel);
        join_box.append(&join_row);
        body.append(&join_box);

        root.append(&body);
        let message = text_label("Loading the machine group…", Some("warning"), 64, true);
        root.append(&message);
        let retry = action_button("Retry", None);
        retry.set_visible(false);
        root.append(&retry);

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
            is_bridge_loading: Cell::default(),
            generation: Cell::default(),
            poll_timer: Source::default(),
            dialog: RefCell::default(),
            bridge: RefCell::default(),
            group: RefCell::default(),
            view: RefCell::new(machines_view(&Row::new())),
            summary: RefCell::default(),
            invite_state: RefCell::default(),
            remove_buttons: RefCell::default(),
            update_buttons: RefCell::default(),
            rows_shown: RefCell::default(),
            own: RefCell::default(),
            updating: RefCell::default(),
            own_update_ends: Cell::default(),
            syncing_settings: Cell::default(),
            body,
            off,
            phone_button,
            self_row,
            self_outdated,
            self_update,
            others_heading,
            others,
            empty,
            phones,
            alone,
            board_sync,
            auto_update,
            board_sync_box,
            actions,
            add_button,
            leave_button,
            join_open,
            invite_box,
            invite_help,
            qr,
            link,
            copy_button,
            qr_help,
            own_fingerprint,
            spinner,
            invite_cancel,
            join_box,
            join_link,
            compare,
            compare_heading,
            inviter_fingerprint,
            compare_help,
            same,
            not_link,
            join_name,
            join_button,
            join_cancel,
            message,
            retry,
        });

        let weak = &editor.this;
        editor.phone_button.connect_clicked({
            let action = call(weak, |editor| {
                if let Some(preferences) = editor.preferences.upgrade() {
                    preferences.show_section("phone");
                }
                Ok(())
            });
            move |_| action()
        });
        editor.self_update.connect_clicked({
            let action = call(weak, |editor| {
                let own = editor.own.borrow().clone();
                editor.update_machine(&own)
            });
            move |_| action()
        });
        editor.board_sync.connect_active_notify({
            let action = call(weak, |editor| {
                editor.setting_changed(
                    editor.board_sync.is_active(),
                    "boardSync",
                    "Pins and marks are the same on all machines.",
                    "Pins and marks stay on this machine.",
                )
            });
            move |_| action()
        });
        editor.auto_update.connect_active_notify({
            let action = call(weak, |editor| {
                editor.setting_changed(
                    editor.auto_update.is_active(),
                    "autoUpdate",
                    "This machine updates ASB automatically.",
                    "Automatic updates are off on this machine.",
                )
            });
            move |_| action()
        });
        editor.add_button.connect_clicked({
            let action = call(weak, |editor| editor.invite());
            move |_| action()
        });
        editor.leave_button.connect_clicked({
            let action = call(weak, |editor| {
                editor.confirm_leave();
                Ok(())
            });
            move |_| action()
        });
        editor.join_open.connect_clicked({
            let action = call(weak, |editor| {
                editor.open_join();
                Ok(())
            });
            move |_| action()
        });
        editor.qr.set_draw_func({
            let weak = weak.clone();
            move |_, context, width, height| {
                if let Some(editor) = weak.upgrade() {
                    guard((), || draw_qr(context, editor.invite_state.borrow().matrix.as_deref(), width, height));
                }
            }
        });
        editor.copy_button.connect_clicked({
            let action = call(weak, |editor| {
                editor.copy_link();
                Ok(())
            });
            move |_| action()
        });
        editor.invite_cancel.connect_clicked({
            let action = call(weak, |editor| {
                editor.close_invite();
                Ok(())
            });
            move |_| action()
        });
        editor.join_link.connect_changed({
            let action = call(weak, |editor| {
                editor.join_link_changed();
                Ok(())
            });
            move |_| action()
        });
        editor.same.connect_toggled({
            let action = call(weak, |editor| {
                editor.update_controls();
                Ok(())
            });
            move |_| action()
        });
        editor.join_name.connect_changed({
            let action = call(weak, |editor| {
                editor.update_controls();
                Ok(())
            });
            move |_| action()
        });
        editor.join_button.connect_clicked({
            let action = call(weak, |editor| editor.join_group());
            move |_| action()
        });
        editor.join_cancel.connect_clicked({
            let action = call(weak, |editor| {
                editor.close_join();
                Ok(())
            });
            move |_| action()
        });
        editor.retry.connect_clicked({
            let action = call(weak, |editor| editor.request_group_read(false, String::new()));
            move |_| action()
        });

        editor.update_controls();
        editor
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn set_base(&self, base: &str) {
        self.base.replace(base.into());
    }

    /// The open confirmation dialog, if any
    pub fn dialog(&self) -> Option<adw::AlertDialog> {
        self.dialog.borrow().clone()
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
        if !is_active {
            let dialog = self.dialog.borrow().clone();
            if let Some(dialog) = dialog {
                dialog.force_close();
            }
            self.generation.set(self.generation.get() + 1);
            self.is_loading.set(false);
            self.is_poll_loading.set(false);
            self.is_bridge_loading.set(false);
            self.poll_timer.stop();
            self.close_invite();
            return Ok(());
        }
        self.request_group_read(false, String::new())?;
        self.request_bridge()?;
        let editor = self.this.clone();
        self.poll_timer.set(glib::timeout_add_seconds_local(POLL_SECONDS, move || {
            let Some(editor) = editor.upgrade() else { return glib::ControlFlow::Break };
            guard(None, || Some(editor.poll())).unwrap_or_else(|| {
                editor.poll_timer.end();
                glib::ControlFlow::Break
            })
        }));
        Ok(())
    }

    fn show_message(&self, text: &str) {
        self.message.set_label(c_text(text));
        self.message.set_visible(!text.is_empty());
    }

    fn update_controls(&self) {
        let busy = self.is_loading.get() || self.is_closed.get();
        let ready = self.is_loaded.get() && !busy;
        let (can_add, can_join) = {
            let view = self.view.borrow();
            (view.add, view.join)
        };
        self.add_button.set_sensitive(ready && can_add);
        self.join_open.set_sensitive(ready && can_join);
        self.leave_button.set_sensitive(ready);
        let remove_buttons = self.remove_buttons.borrow().clone();
        let update_buttons = self.update_buttons.borrow().clone();
        for button in remove_buttons.iter().chain(update_buttons.iter()) {
            button.set_sensitive(ready);
        }
        self.self_update.set_sensitive(ready);
        self.board_sync.set_sensitive(ready);
        self.auto_update.set_sensitive(ready);
        self.invite_cancel.set_sensitive(ready);
        self.join_cancel.set_sensitive(ready);
        let name = self.join_name.text();
        let name = py::strip(&name);
        let can_submit = ready && self.summary.borrow().is_some() && self.same.is_active() && is_machine_name(name);
        self.join_button.set_sensitive(can_submit);
        self.retry.set_sensitive(!busy);
    }

    fn bridge_machine(&self, identity: &str, is_self: bool) -> Option<Row> {
        let bridge = self.bridge.borrow();
        let bridge = bridge.as_ref()?;
        objects(list(bridge, "machines"))
            .find(|machine| if is_self { machine.truthy("isSelf") } else { machine.text("machineId") == identity })
            .cloned()
    }

    fn bridge_suffix(&self, identity: &str, is_self: bool) -> String {
        self.bridge_machine(identity, is_self)
            .map_or_else(String::new, |machine| format!("\n{}", machine_bridge_line(&machine)))
    }

    fn render_others(&self, others: &[Row], rows: Vec<ShownMember>) {
        self.rows_shown.replace(Some(rows.clone()));
        clear_list(&self.others);
        let mut remove_buttons = Vec::with_capacity(others.len());
        let mut update_buttons = Vec::new();
        for (member, (_, name, subtitle, is_online, is_outdated, can_update)) in others.iter().zip(rows) {
            let row =
                adw::ActionRow::builder().title(c_text(&name)).subtitle(c_text(&subtitle)).use_markup(false).build();
            row.set_subtitle_lines(0);
            if !is_online {
                row.add_css_class("dim-label");
            }
            if is_outdated {
                row.add_suffix(&outdated_label());
            }
            if can_update {
                let update = action_button("Update", None);
                set_accessible_label(&update, &format!("Update {name}"));
                let item = member.clone();
                let action = call(&self.this, move |editor| editor.update_machine(&item));
                update.connect_clicked(move |_| action());
                row.add_suffix(&update);
                update_buttons.push(update);
            }
            let remove = action_button("Remove", None);
            set_accessible_label(&remove, &format!("Remove {}", member.text("name")));
            let item = member.clone();
            let action = call(&self.this, move |editor| {
                editor.confirm_remove(&item);
                Ok(())
            });
            remove.connect_clicked(move |_| action());
            row.add_suffix(&remove);
            remove_buttons.push(remove);
            self.others.append(&row);
        }
        self.remove_buttons.replace(remove_buttons);
        self.update_buttons.replace(update_buttons);
    }

    fn render(&self, group: Row) {
        let view = machines_view(&group);
        let members = list(&group, "members").to_vec();
        let own = objects(&members).find(|member| member.truthy("isSelf")).cloned().unwrap_or_else(|| {
            let mut own = group.get("self").and_then(Value::as_object).cloned().unwrap_or_default();
            own.insert("isSelf".into(), Value::Bool(true));
            own
        });
        let has_auto_update = group.contains_key("autoUpdate");
        let board_sync_on = group.get("boardSync") != Some(&Value::Bool(false));
        let auto_update_on = group.get("autoUpdate") == Some(&Value::Bool(true));
        let phones_text = machine_phones_text(list(&group, "phones"));
        self.group.replace(group);
        self.view.replace(view.clone());
        self.own.replace(own.clone());
        self.is_loaded.set(true);

        let own_name = own.text("name");
        let own_id = py::first_chars(own.text("machineId"), 8);
        let self_subtitle = format!("ID {own_id}\n{}{}", machine_asb_line(&own, &own), self.bridge_suffix("", true));
        self.self_row.set_title(c_text(own_name));
        self.self_row.set_subtitle(c_text(&self_subtitle));
        self.self_outdated.set_visible(machine_outdated(&own, &own, &members, self.bridge_machine("", true).as_ref()));
        self.self_update.set_visible(machine_can_update(&own, &own, &members));
        set_accessible_label(&self.self_update, &format!("Update {own_name}"));
        self.off.set_visible(view.off);

        let now = now_ms();
        let rows: Vec<ShownMember> = view
            .others
            .iter()
            .map(|member| {
                let id = member.text("machineId").to_owned();
                let name = member.text("name").to_owned();
                let subtitle = format!(
                    "{}\n{}{}",
                    machine_member_subtitle(member, now),
                    machine_asb_line(member, &own),
                    self.bridge_suffix(&id, false)
                );
                let is_online = member.truthy("online");
                let is_outdated = machine_outdated(member, &own, &members, self.bridge_machine(&id, false).as_ref());
                let can_update = machine_can_update(member, &own, &members);
                (id, name, subtitle, is_online, is_outdated, can_update)
            })
            .collect();
        let rows_changed = self.rows_shown.borrow().as_ref() != Some(&rows);
        if rows_changed {
            self.render_others(&view.others, rows);
        }

        self.phones.set_label(c_text(&phones_text));
        self.syncing_settings.set(true);
        self.board_sync.set_active(board_sync_on);
        self.auto_update.set_active(auto_update_on);
        self.syncing_settings.set(false);
        self.auto_update.set_visible(has_auto_update);

        let grouped = view.grouped;
        let has_others = !view.others.is_empty();
        self.others_heading.set_visible(grouped);
        self.others.set_visible(grouped && has_others);
        self.board_sync_box.set_visible(grouped);
        self.empty.set_visible(grouped && !has_others);
        self.phones.set_visible(grouped && !phones_text.is_empty());
        self.alone.set_visible(!grouped);
        self.leave_button.set_visible(view.leave_visible);
        self.join_open.set_visible(view.join_visible);
        if self.join_box.get_visible() && grouped {
            self.close_join();
        }
        self.body.set_visible(true);
    }

    fn request_bridge(&self) -> Step {
        if !self.is_active.get() || self.is_done() || self.is_bridge_loading.get() {
            return Ok(());
        }
        self.is_bridge_loading.set(true);
        let generation = self.generation.get();
        EditorRequest::read(self.base.borrow().clone(), "/api/bridge").send(&self.this, move |editor, reply| {
            if editor.is_done() || !editor.is_active.get() || generation != editor.generation.get() {
                return Ok(());
            }
            editor.is_bridge_loading.set(false);
            if let Ok(reply) = reply
                && bridge_valid(&Value::Object(reply.clone()))
            {
                editor.bridge.replace(Some(reply));
                if editor.is_loaded.get() {
                    let group = editor.group.borrow().clone();
                    editor.render(group);
                }
            }
            Ok(())
        })
    }

    fn request_group_read(&self, is_poll: bool, feedback: String) -> Step {
        self.request_group("/api/group", Method::GET, None, is_poll, feedback, None)
    }

    fn request_group_post(
        &self,
        route: &str,
        body: Value,
        done: impl FnOnce(&Rc<Self>, Row) -> Step + 'static,
    ) -> Step {
        self.request_group(route, Method::POST, Some(body), false, String::new(), Some(Box::new(done)))
    }

    #[allow(clippy::type_complexity)]
    fn request_group(
        &self,
        route: &str,
        method: Method,
        body: Option<Value>,
        is_poll: bool,
        feedback: String,
        done: Option<Box<dyn FnOnce(&Rc<Self>, Row) -> Step>>,
    ) -> Step {
        if self.is_done() || !self.is_active.get() || self.is_loading.get() || (is_poll && self.is_poll_loading.get()) {
            return Ok(());
        }
        if is_poll {
            self.is_poll_loading.set(true);
        } else {
            self.generation.set(self.generation.get() + 1);
            self.is_bridge_loading.set(false);
            self.is_poll_loading.set(false);
            self.is_loading.set(true);
            if !self.is_loaded.get() {
                self.show_message("Loading the machine group…");
            }
            self.retry.set_visible(false);
            self.update_controls();
        }
        let generation = self.generation.get();
        let is_get = method == Method::GET;
        let is_invite = route == "/api/group/invite";
        let request =
            EditorRequest { base: self.base.borrow().clone(), route: route.into(), method, body, revision: None };
        request.send(&self.this, move |editor, reply| {
            if editor.is_done() || !editor.is_active.get() || generation != editor.generation.get() {
                return Ok(());
            }
            if is_poll {
                editor.is_poll_loading.set(false);
            } else {
                editor.is_loading.set(false);
            }
            let validated = match reply {
                Ok(reply) => {
                    let invite_ok = !is_invite
                        || (reply
                            .get("link")
                            .and_then(Value::as_str)
                            .is_some_and(|link| link.starts_with("asb://join?"))
                            && reply.get("fingerprint").is_some_and(Value::is_string)
                            && reply.get("expiresAtMs").is_some_and(py::is_int));
                    let get_ok = !is_get
                        || (reply.get("self").is_some_and(Value::is_object)
                            && reply.get("members").is_some_and(Value::is_array));
                    if invite_ok && get_ok { Ok(reply) } else { Err(INVALID_GROUP.to_owned()) }
                }
                Err(error) => Err(error),
            };
            match validated {
                Err(error)
                    if editor.own_update_ends.get().is_some_and(|ends| Instant::now() < ends)
                        && (is_get || error == MACHINE_GROUP_LOST) =>
                {
                    let own = editor.own.borrow().clone();
                    editor.show_updating(&own);
                }
                Err(error) => {
                    editor.show_message(&error);
                    editor.retry.set_visible(!editor.is_loaded.get());
                }
                Ok(reply) if is_get => {
                    let is_first = !editor.is_loaded.get();
                    editor.render(reply);
                    let own_id = editor.own.borrow().text("machineId").to_owned();
                    let updating: Vec<String> = std::iter::once(editor.own.borrow().clone())
                        .chain(editor.view.borrow().others.clone())
                        .filter(machine_updating)
                        .map(|member| member.text("machineId").to_owned())
                        .collect();
                    if updating.iter().any(|id| id == &own_id) {
                        if editor.own_update_ends.get().is_none() {
                            editor.own_update_ends.set(Some(Instant::now() + OWN_UPDATE_GRACE));
                        }
                    } else {
                        editor.own_update_ends.set(None);
                    }
                    let (has_invite, new_name) = {
                        let invite = editor.invite_state.borrow();
                        let new_name = editor
                            .view
                            .borrow()
                            .others
                            .iter()
                            .rfind(|member| !invite.member_ids.contains(member.text("machineId")))
                            .map(|member| member.text("name").to_owned());
                        (!invite.link.is_empty(), new_name)
                    };
                    if has_invite && let Some(name) = new_name {
                        editor.close_invite();
                        editor.show_message(&format!("Joined: {name}"));
                    } else if !is_poll || is_first {
                        editor.show_message(&feedback);
                    } else {
                        let (updating_id, updating_msg) = editor.updating.borrow().clone();
                        if editor.message.label().as_str() == updating_msg && !updating.contains(&updating_id) {
                            editor.show_message("");
                        }
                    }
                }
                Ok(reply) => {
                    if let Some(done) = done {
                        done(editor, reply)?;
                    }
                }
            }
            editor.update_controls();
            Ok(())
        })
    }

    fn setting_changed(&self, enabled: bool, key: &'static str, on: &'static str, off: &'static str) -> Step {
        if self.syncing_settings.get() || !self.is_loaded.get() || self.is_loading.get() || !self.is_active.get() {
            return Ok(());
        }
        let feedback = if enabled { on } else { off }.to_owned();
        self.request_group_post("/api/group/settings", json!({ key: enabled }), move |editor, _| {
            editor.request_group_read(false, feedback)
        })
    }

    fn show_updating(&self, member: &Row) {
        let message = format!("Updating {}…", member.text("name"));
        self.updating.replace((member.text("machineId").to_owned(), message.clone()));
        self.show_message(&message);
    }

    fn update_machine(&self, member: &Row) -> Step {
        if !self.is_loaded.get() || self.is_loading.get() || !self.is_active.get() {
            return Ok(());
        }
        let id = member.text("machineId").to_owned();
        if id == self.own.borrow().text("machineId") {
            self.own_update_ends.set(Some(Instant::now() + OWN_UPDATE_GRACE));
        }
        self.show_updating(member);
        self.request_group_post("/api/group/update", json!({ "machineId": id }), move |editor, _| {
            let message = editor.updating.borrow().1.clone();
            editor.request_group_read(false, message)
        })
    }

    pub fn poll(&self) -> glib::ControlFlow {
        if !self.is_active.get() || self.is_done() {
            self.poll_timer.end();
            return glib::ControlFlow::Break;
        }
        if !self.expire_invite() && self.request_group_read(true, String::new()).is_err() {
            self.poll_timer.end();
            return glib::ControlFlow::Break;
        }
        if self.request_bridge().is_err() {
            self.poll_timer.end();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    }

    fn invite(&self) -> Step {
        if !self.is_loaded.get() || self.is_loading.get() || !self.is_active.get() || !self.view.borrow().add {
            return Ok(());
        }
        self.close_join();
        self.request_group_post("/api/group/invite", json!({}), move |editor, reply| {
            let link = reply.text("link").to_owned();
            let expires_at_ms = reply.millis("expiresAtMs").unwrap_or_default();
            let fingerprint = reply.text("fingerprint").to_owned();
            let member_ids: HashSet<String> =
                editor.view.borrow().others.iter().map(|member| member.text("machineId").to_owned()).collect();
            let matrix = qr_matrix(&link);
            let has_qr = matrix.is_some();
            let help_text = machine_invite_text(expires_at_ms).map_err(|error| {
                print_error(error);
                Stopped
            })?;
            editor.invite_state.replace(InviteState { link: link.clone(), expires_at_ms, member_ids, matrix });
            editor.qr.set_visible(has_qr);
            editor.qr_help.set_visible(!has_qr);
            editor.qr.queue_draw();
            editor.link.set_label(c_text(&link));
            editor.invite_help.set_label(c_text(&help_text));
            show_fingerprint(&editor.own_fingerprint, &fingerprint);
            editor.actions.set_visible(false);
            editor.invite_box.set_visible(true);
            editor.show_message("");
            Ok(())
        })
    }

    fn copy_link(&self) {
        let link = self.invite_state.borrow().link.clone();
        if self.is_active.get() && !link.is_empty() && !self.expire_invite() {
            self.root.clipboard().set_text(&link);
        }
    }

    fn expire_invite(&self) -> bool {
        let expires = self.invite_state.borrow().expires_at_ms;
        if expires > 0.0 && now_ms() >= expires {
            self.close_invite();
            self.show_message("This join link has expired. Select Add a machine to make a new one.");
            return true;
        }
        false
    }

    fn close_invite(&self) {
        self.invite_state.take();
        self.invite_box.set_visible(false);
        self.link.set_label("");
        self.actions.set_visible(!self.join_box.get_visible());
    }

    fn open_join(&self) {
        let (can_join, grouped) = {
            let view = self.view.borrow();
            (view.join, view.grouped)
        };
        if !self.is_loaded.get() || self.is_loading.get() || !self.is_active.get() || !can_join || grouped {
            return;
        }
        self.close_invite();
        self.join_link.set_text("");
        let own_name = self
            .group
            .borrow()
            .get("self")
            .and_then(Value::as_object)
            .map(|own| own.text("name").to_owned())
            .unwrap_or_default();
        self.join_name.set_text(c_text(&own_name));
        self.show_message("");
        self.actions.set_visible(false);
        self.join_box.set_visible(true);
        self.join_link.grab_focus();
    }

    fn close_join(&self) {
        self.join_box.set_visible(false);
        let has_invite = !self.invite_state.borrow().link.is_empty();
        self.actions.set_visible(!has_invite);
    }

    fn join_link_changed(&self) {
        let text = self.join_link.text();
        let summary = join_link_summary(&text);
        self.summary.replace(summary.clone());
        self.same.set_active(false);
        if let Some(summary) = &summary {
            self.compare_heading.set_label(c_text(&format!("Does {} show this fingerprint?", summary.name)));
            show_fingerprint(&self.inviter_fingerprint, &summary.fingerprint);
            self.compare_help.set_label(c_text(&format!(
                "On {}, open Preferences > Machines. The fingerprint is under Add a machine.",
                summary.name
            )));
        }
        self.compare.set_visible(summary.is_some());
        self.not_link.set_visible(summary.is_none() && !py::strip(&text).is_empty());
        self.update_controls();
    }

    fn join_group(&self) -> Step {
        if !self.join_button.get_sensitive() || !self.is_active.get() {
            return Ok(());
        }
        let Some(inviter) = self.summary.borrow().as_ref().map(|summary| summary.name.clone()) else {
            return Ok(());
        };
        let link = py::strip(&self.join_link.text()).to_owned();
        let name = py::strip(&self.join_name.text()).to_owned();
        self.request_group_post("/api/group/join", json!({ "link": link, "name": name }), move |editor, _| {
            editor.close_join();
            editor.request_group_read(false, format!("Joined the group of {inviter}."))
        })
    }

    fn alert(
        &self,
        heading: &str,
        body: &str,
        response: &'static str,
        action_label: &str,
        on_confirm: impl Fn(&Rc<Self>) -> Step + 'static,
    ) {
        let Some(preferences) = self.preferences.upgrade() else { return };
        let dialog = adw::AlertDialog::new(Some(c_text(heading)), Some(c_text(body)));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response(response, action_label);
        dialog.set_response_appearance(response, adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let confirmed = call(&self.this, move |editor| {
            if editor.is_active.get() && editor.is_loaded.get() && !editor.is_loading.get() {
                on_confirm(editor)
            } else {
                Ok(())
            }
        });
        dialog.connect_response(None, move |_, choice| {
            if choice == response {
                confirmed();
            }
        });
        let editor = self.this.clone();
        dialog.connect_closed(move |closed| {
            if let Some(editor) = editor.upgrade() {
                guard((), || {
                    let is_same = editor.dialog.borrow().as_ref() == Some(closed);
                    if is_same {
                        editor.dialog.take();
                    }
                });
            }
        });
        self.dialog.replace(Some(dialog.clone()));
        dialog.present(Some(&preferences.window()));
    }

    fn confirm_remove(&self, member: &Row) {
        if !self.is_loaded.get() || self.is_loading.get() || !self.is_active.get() {
            return;
        }
        let id = member.text("machineId").to_owned();
        let name = member.text("name").to_owned();
        let others: Vec<String> = self
            .view
            .borrow()
            .others
            .iter()
            .filter(|item| item.text("machineId") != id)
            .map(|item| item.text("name").to_owned())
            .collect();
        let body = machine_confirm_body(&others, &name);
        let feedback_name = name.clone();
        self.alert(&format!("Remove {name}?"), &body, "remove", "Remove", move |editor| {
            let feedback = format!("{feedback_name} was removed from the group.");
            editor.request_group_post("/api/group/remove", json!({ "machineId": id }), move |editor, _| {
                editor.request_group_read(false, feedback)
            })
        });
    }

    fn confirm_leave(&self) {
        if !self.is_loaded.get() || self.is_loading.get() || !self.is_active.get() || !self.view.borrow().grouped {
            return;
        }
        let others: Vec<String> = self.view.borrow().others.iter().map(|item| item.text("name").to_owned()).collect();
        let body = machine_confirm_body(&others, "");
        self.alert("Leave the group?", &body, "leave", "Leave", move |editor| {
            editor.request_group_post("/api/group/leave", json!({}), move |editor, _| {
                editor.request_group_read(false, "This machine left the group.".into())
            })
        });
    }

    pub fn close(&self) {
        let _ = self.set_active(false);
        self.is_closed.set(true);
    }
}
