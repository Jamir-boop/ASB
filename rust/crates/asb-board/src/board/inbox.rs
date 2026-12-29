//! The messages that wait for the AI accounts: the button in the toolbar and its popover.

use std::cell::{Cell, RefCell};
use std::ops::Add;

use gtk::prelude::*;
use gtk::{gdk, glib, pango};
use serde_json::Value;

use super::window::SwitchboardWindow;
use crate::logic::cards::provider_icon;
use crate::logic::cards::times::{now_ms, short_age};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::net::request::{Method, Reply};
use crate::ui::helpers::{c_text, copy_prompt_button, label, remove_children, set_accessible_label};
use crate::ui::icons::set_icon;
use crate::ui::popover::non_autohide_popover;

/// The accounts with waiting messages
#[derive(Debug, Default)]
pub struct Inbox {
    pub accounts: RefCell<Vec<Row>>,
    /// The line with the count and the age of each account
    pub ages: RefCell<Vec<gtk::Label>>,
    /// Counts the requests: only the newest answer counts.
    pub generation: Cell<u64>,
}

pub struct InboxWidgets {
    pub button: gtk::MenuButton,
    pub count: gtk::Label,
    pub rows: gtk::Box,
}

impl InboxWidgets {
    pub fn new(window: &SwitchboardWindow) -> Self {
        let button = gtk::MenuButton::builder().visible(false).tooltip_text("Waiting for AI accounts").build();
        button.add_css_class("asb-toolbar-button");
        let face = gtk::Box::builder().spacing(6).margin_start(6).margin_end(6).build();
        let icon = gtk::Image::builder().pixel_size(14).build();
        set_icon(&icon, Some("asb-inbox-symbolic"));
        face.append(&icon);
        let count = label("", Some("asb-inbox-gold"));
        face.append(&count);
        button.set_child(Some(&face));
        let panel = gtk::Popover::builder().has_arrow(false).position(gtk::PositionType::Bottom).build();
        panel.add_css_class("asb-inbox");
        let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).width_request(380).build();
        content.append(&label("Waiting for AI accounts", Some("dim-label")));
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&rows)
            .propagate_natural_height(true)
            .max_content_height(320)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        content.append(&scroll);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let hint = label(
            "Paste the prompt in the account's chat. The count drops when the account reads its inbox.",
            Some("caption"),
        );
        hint.add_css_class("dim-label");
        hint.set_wrap(true);
        hint.set_max_width_chars(56);
        content.append(&hint);
        panel.set_child(Some(&content));
        button.set_popover(Some(&panel));
        non_autohide_popover(window, &panel, &button);
        let shown = window.call(SwitchboardWindow::update_inbox_ages);
        panel.connect_show(move |_| shown());
        let keys = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let pressed = window.with(glib::Propagation::Proceed, |window, key| window.inbox_key(key));
        keys.connect_key_pressed(move |_, key, _, _| pressed(key));
        panel.add_controller(keys);
        Self { button, count, rows }
    }
}

impl SwitchboardWindow {
    pub fn inbox_key(&self, key: gdk::Key) -> glib::Propagation {
        if key != gdk::Key::Escape {
            return glib::Propagation::Proceed;
        }
        let button = &self.widgets().inbox.button;
        button.popdown();
        button.grab_focus();
        glib::Propagation::Stop
    }

    /// Asks for the waiting messages. Only the newest answer of the newest engine counts.
    pub fn refresh_inbox(&self) {
        let state = self.state();
        if state.is_closed.get() {
            return;
        }
        let (generation, engine) = (state.inbox.generation.get() + 1, state.engine_generation.get());
        state.inbox.generation.set(generation);
        self.request("/api/connector/inbox".into(), Method::GET, None, None, move |window, reply, _| {
            let state = window.state();
            let is_newest = engine == state.engine_generation.get() && generation == state.inbox.generation.get();
            if let Ok(Reply::Data(reply)) = reply
                && let Some(accounts) = reply.get("accounts").and_then(Value::as_array)
                && is_newest
                && !state.is_closed.get()
            {
                window.show_inbox(accounts);
            }
        });
    }

    pub fn show_inbox(&self, accounts: &[Value]) {
        let (inbox, widgets) = (&self.state().inbox, &self.widgets().inbox);
        let mut waiting: Vec<Row> = Vec::new();
        for account in accounts.iter().filter_map(Value::as_object).filter(|account| account.truthy("waiting")) {
            // Two accounts with one label: the last one is at the place of the first one.
            match waiting.iter_mut().find(|known| known.get("label") == account.get("label")) {
                Some(known) => *known = account.clone(),
                None => waiting.push(account.clone()),
            }
        }
        if is_same_inbox(&waiting, &inbox.accounts.borrow()) {
            return;
        }
        let total: f64 = waiting.iter().filter_map(|account| account.millis("waiting")).fold(0.0, Add::add);
        inbox.accounts.replace(waiting.clone());
        widgets.count.set_label(&total.to_string());
        set_accessible_label(&widgets.button, &format!("{total} messages wait for AI accounts"));
        if total == 0.0 {
            widgets.button.popdown();
        }
        widgets.button.set_visible(total != 0.0);
        remove_children(&widgets.rows);
        inbox.ages.replace(waiting.iter().map(|account| self.add_inbox_row(account)).collect());
        self.update_inbox_ages();
        if total != 0.0 && !self.state().actions.clock_timer.is_set() {
            self.update_clock();
        }
        if let Some(preferences) = self.preferences() {
            preferences.update_inbox();
        }
    }

    /// The line of an account. The result is its label for the count and the age.
    fn add_inbox_row(&self, account: &Row) -> gtk::Label {
        let row = gtk::Box::builder().spacing(10).height_request(46).build();
        let mark = gtk::Image::builder().pixel_size(14).build();
        let icon = match account.text("app") {
            "claude-duet" => provider_icon("claude"),
            "chatgpt" => provider_icon("codex"),
            _ => "asb-agent-symbolic",
        };
        set_icon(&mark, Some(icon));
        mark.add_css_class("dim-label");
        row.append(&mark);
        let who = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        let title = label(&format!("{} · {}", account.text("appName"), account.text("title")), None);
        let from = account.get("from").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let from: Vec<_> = from.iter().filter_map(Value::as_str).collect();
        let senders = label(&format!("from {}", from.join(", ")), Some("caption"));
        senders.add_css_class("dim-label");
        for line in [title, senders] {
            line.set_ellipsize(pango::EllipsizeMode::End);
            line.set_max_width_chars(24);
            line.set_tooltip_text(Some(&line.text()));
            who.append(&line);
        }
        row.append(&who);
        let age = label("", Some("asb-inbox-gold"));
        row.append(&age);
        row.append(&copy_prompt_button());
        self.widgets().inbox.rows.append(&row);
        age
    }

    pub fn update_inbox_ages(&self) {
        let inbox = &self.state().inbox;
        for (account, age) in inbox.accounts.borrow().iter().zip(&*inbox.ages.borrow()) {
            let waiting = account.get("waiting").map_or("0".into(), py::str_of);
            let oldest = short_age(account.millis("oldestAtMs").unwrap_or_default(), now_ms());
            age.set_label(c_text(&format!("{waiting} · {oldest}")));
        }
    }
}

/// The `==` of two dicts by label: the order does not count.
fn is_same_inbox(waiting: &[Row], known: &[Row]) -> bool {
    waiting.len() == known.len()
        && waiting.iter().all(|account| {
            known.iter().any(|known| {
                known.get("label") == account.get("label")
                    && known.len() == account.len()
                    && account.iter().all(|(key, value)| known.get(key).is_some_and(|known| py::equals(known, value)))
            })
        })
}
