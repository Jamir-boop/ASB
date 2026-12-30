//! Preferences > Features: lists optional ASB features and turns switchable ones on or off.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::glib;
use serde_json::Value;

use super::{ConnectorReply, Done, Editor, EditorOwner, Preferences, boxed_list, clear_list, run};
use crate::logic::row::RowRead;
use crate::net::NO_THREAD;
use crate::net::cli::{FEATURE_STATES, features_command, features_valid};
use crate::ui::callback::{guard, in_thread};
use crate::ui::helpers::{c_text, label, set_accessible_label, set_css_class};

const INVALID_RESPONSE: &str = "The features response is not valid.";

#[derive(Clone, Debug, PartialEq, Eq)]
struct FeatureItem {
    id: String,
    name: String,
    detail: String,
    state: String,
    page: Option<String>,
    switch: bool,
}

type FeatureKey = (String, String, Option<String>, bool);

struct FeatureRow {
    id: String,
    row: adw::ActionRow,
    state_label: gtk::Label,
    switch: Option<gtk::Switch>,
}

/// Runs `asb features <arguments> --json` in a background thread.
pub fn run_in_thread(program: Vec<String>, arguments: Vec<String>, done: Done<ConnectorReply>) {
    let done = Rc::new(Cell::new(Some(done)));
    let finish = done.clone();
    let work = move || {
        let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
        features_command(&program, &arguments)
    };
    let started = in_thread(glib::Priority::DEFAULT_IDLE, work, move |reply| {
        let reply = reply.and_then(|reply| match reply {
            Value::Object(reply) => Ok(reply),
            _ => Err(INVALID_RESPONSE.into()),
        });
        if let Some(done) = finish.take() {
            done(reply);
        }
    });
    if started.is_err() {
        glib::idle_add_local_once(move || {
            if let Some(done) = done.take() {
                guard((), || done(Err(NO_THREAD.into())));
            }
        });
    }
}

/// The Features page. The Preferences window keeps it.
pub struct FeaturesEditor {
    this: Weak<Self>,
    root: gtk::Box,
    owner: Rc<dyn EditorOwner>,
    preferences: Weak<dyn Preferences>,
    is_closed: Cell<bool>,
    is_active: Cell<bool>,
    pub is_working: Cell<bool>,
    generation: Cell<u64>,
    is_filling: Cell<bool>,
    items: RefCell<Option<Vec<FeatureItem>>>,
    rows: RefCell<Vec<FeatureRow>>,
    row_keys: RefCell<Vec<FeatureKey>>,

    pub note: gtk::Label,
    pub list: gtk::ListBox,
    pub placeholder: adw::ActionRow,
    pub status_label: gtk::Label,
}

impl FeaturesEditor {
    pub fn new(owner: Rc<dyn EditorOwner>, preferences: Weak<dyn Preferences>) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let note = label("Each feature is off until you turn it on. Turning one off keeps your data.", Some("caption"));
        note.set_wrap(true);
        note.set_max_width_chars(64);
        root.append(&note);

        let list = boxed_list();
        let placeholder = adw::ActionRow::builder().title("Checking features…").use_markup(false).build();
        list.append(&placeholder);
        root.append(&list);

        let status_label = label("", Some("caption"));
        status_label.set_wrap(true);
        status_label.set_max_width_chars(64);
        root.append(&status_label);

        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            root,
            owner,
            preferences,
            is_closed: Cell::default(),
            is_active: Cell::default(),
            is_working: Cell::default(),
            generation: Cell::default(),
            is_filling: Cell::default(),
            items: RefCell::default(),
            rows: RefCell::default(),
            row_keys: RefCell::default(),
            note,
            list,
            placeholder,
            status_label,
        })
    }

    fn is_done(&self) -> bool {
        self.is_closed.get() || self.owner.is_closed()
    }

    fn show_status(&self, text: &str, is_warning: bool) {
        self.status_label.set_label(c_text(text));
        set_css_class(&self.status_label, "warning", is_warning);
    }

    fn request_list(&self) {
        if self.is_done() {
            return;
        }
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        if self.items.borrow().is_none() {
            self.placeholder.set_title("Checking features…");
        }
        let editor = self.this.clone();
        self.owner.run_features(
            vec!["list".into()],
            Box::new(move |reply| {
                let Some(editor) = editor.upgrade() else { return };
                run(|| {
                    if editor.is_done() || generation != editor.generation.get() {
                        return Ok(());
                    }
                    editor.is_working.set(false);
                    match reply {
                        Ok(reply) if features_valid(&Value::Object(reply.clone())) => {
                            let items = reply["features"]
                                .as_array()
                                .expect("checked by features_valid")
                                .iter()
                                .map(|item| {
                                    let object = item.as_object().expect("checked by features_valid");
                                    FeatureItem {
                                        id: object.text("id").into(),
                                        name: object.text("name").into(),
                                        detail: object.text("detail").into(),
                                        state: object.text("state").into(),
                                        page: object.get("page").and_then(Value::as_str).map(str::to_owned),
                                        switch: object.get("switch").and_then(Value::as_bool).unwrap_or(false),
                                    }
                                })
                                .collect();
                            editor.items.replace(Some(items));
                            editor.render_items();
                        }
                        Ok(_) => editor.list_failed(INVALID_RESPONSE),
                        Err(error) => editor.list_failed(&error),
                    }
                    Ok(())
                });
            }),
        );
    }

    fn list_failed(&self, error: &str) {
        self.show_status(error, true);
        if self.items.borrow().is_none() {
            self.placeholder.set_title("Cannot check features.");
        } else {
            self.render_items();
        }
    }

    fn build_rows(&self, items: &[FeatureItem]) {
        let keys: Vec<FeatureKey> =
            items.iter().map(|item| (item.id.clone(), item.name.clone(), item.page.clone(), item.switch)).collect();
        let has_rows = !self.rows.borrow().is_empty();
        if keys == *self.row_keys.borrow() && (has_rows || (items.is_empty() && self.placeholder.parent().is_none())) {
            return;
        }
        clear_list(&self.list);
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let row = adw::ActionRow::builder().title(c_text(&item.name)).use_markup(false).build();
            row.set_subtitle_lines(0);
            let state_label = gtk::Label::builder().valign(gtk::Align::Center).build();
            state_label.add_css_class("dim-label");
            state_label.add_css_class("caption");
            row.add_suffix(&state_label);
            let switch = if item.switch {
                let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
                set_accessible_label(&switch, &item.name);
                let editor = self.this.clone();
                let id = item.id.clone();
                switch.connect_active_notify(move |switch| {
                    if let Some(editor) = editor.upgrade() {
                        run(|| {
                            editor.toggle_feature(&id, switch);
                            Ok(())
                        });
                    }
                });
                row.add_suffix(&switch);
                Some(switch)
            } else {
                if let Some(page) = &item.page {
                    let open = gtk::Button::builder().label("Open").valign(gtk::Align::Center).build();
                    open.add_css_class("flat");
                    set_accessible_label(&open, &format!("Open {}", item.name));
                    let preferences = self.preferences.clone();
                    let page = page.clone();
                    open.connect_clicked(move |_| {
                        run(|| {
                            if let Some(preferences) = preferences.upgrade() {
                                preferences.show_section(&page);
                            }
                            Ok(())
                        });
                    });
                    row.add_suffix(&open);
                }
                None
            };
            self.list.append(&row);
            rows.push(FeatureRow { id: item.id.clone(), row, state_label, switch });
        }
        self.rows.replace(rows);
        self.row_keys.replace(keys);
    }

    fn render_items(&self) {
        let Some(items) = self.items.borrow().clone() else { return };
        self.build_rows(&items);
        self.is_filling.set(true);
        let working = self.is_working.get();
        let rows: Vec<_> = self
            .rows
            .borrow()
            .iter()
            .map(|row| (row.row.clone(), row.state_label.clone(), row.switch.clone()))
            .collect();
        for (item, (row, state_label, switch)) in items.iter().zip(rows) {
            let state_text =
                FEATURE_STATES.iter().find(|(state, _)| *state == item.state).map_or("", |(_, label)| *label);
            state_label.set_label(state_text);
            row.set_subtitle(c_text(&item.detail));
            if let Some(switch) = switch {
                switch.set_active(matches!(item.state.as_str(), "on" | "partial"));
                switch.set_sensitive(!working && item.state != "unavailable");
            }
        }
        self.is_filling.set(false);
    }

    fn toggle_feature(&self, feature_id: &str, switch: &gtk::Switch) {
        if self.is_filling.get() || !self.is_active.get() || self.is_working.get() || !switch.get_sensitive() {
            return;
        }
        let active = switch.is_active();
        self.is_working.set(true);
        self.show_status("", false);
        let subtitle = if active { "Turning on…" } else { "Turning off…" };
        let updates: Vec<_> =
            self.rows.borrow().iter().map(|row| (row.id == feature_id, row.row.clone(), row.switch.clone())).collect();
        for (is_target, row, switch) in updates {
            if is_target {
                row.set_subtitle(subtitle);
            }
            if let Some(switch) = switch {
                switch.set_sensitive(false);
            }
        }
        let action = if active { "add" } else { "remove" };
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let editor = self.this.clone();
        let target_id = feature_id.to_owned();
        self.owner.run_features(
            vec![action.into(), target_id.clone()],
            Box::new(move |reply| {
                let Some(editor) = editor.upgrade() else { return };
                run(|| {
                    if editor.is_done() || generation != editor.generation.get() {
                        return Ok(());
                    }
                    match reply {
                        Err(error) => editor.show_status(&error, true),
                        Ok(reply) => {
                            let valid = reply
                                .get("results")
                                .and_then(Value::as_array)
                                .filter(|results| results.len() == 1)
                                .and_then(|results| results[0].as_object())
                                .filter(|entry| entry.get("id").and_then(Value::as_str) == Some(target_id.as_str()))
                                .and_then(|entry| {
                                    let detail = entry.get("detail")?.as_str()?;
                                    let result = entry.get("result")?.as_str()?;
                                    Some((detail, result))
                                });
                            if let Some((detail, result)) = valid {
                                editor.show_status(detail, matches!(result, "failed" | "unavailable"));
                            } else {
                                editor.show_status(INVALID_RESPONSE, true);
                            }
                        }
                    }
                    editor.request_list();
                    Ok(())
                });
            }),
        );
    }
}

impl Editor for FeaturesEditor {
    fn widget(&self) -> &gtk::Box {
        &self.root
    }

    fn set_active(&self, is_active: bool) {
        let is_window_closed = || self.preferences.upgrade().is_none_or(|preferences| preferences.is_closed());
        let is_active = is_active && !self.is_done() && !is_window_closed();
        if self.is_active.replace(is_active) == is_active {
            return;
        }
        if is_active && !self.is_working.get() {
            self.show_status("", false);
            self.request_list();
        }
    }

    fn close(&self) {
        self.is_closed.set(true);
        self.is_active.set(false);
        self.generation.set(self.generation.get() + 1);
    }
}
