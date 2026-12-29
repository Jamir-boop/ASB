//! Preferences > AI accounts: the accounts that use this PC through `asb connector`, and the public address.
//!
//! The URL of an account holds a secret: it goes only to the clipboard, and no widget, log, or error text shows it.

use std::cell::{Cell, RefCell};
use std::ops::ControlFlow;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{glib, pango};
use serde_json::Value;

use super::{ConnectorReply, Done, EditorOwner, EditorRequest, Preferences, Step, call, set_row_label};
use crate::logic::cards::times::{now_ms, short_age};
use crate::logic::phone_text::{connector_address, connector_subtitle};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::net::NO_THREAD;
use crate::net::cli::connector_command;
use crate::ui::callback::{Source, guard, in_thread};
use crate::ui::helpers::{c_text, copy_prompt_button, label, set_accessible_label, set_css_class, theme_color};
use crate::ui::popover::non_autohide_choice;

/// The key, the name, and the text after the first URL of each app
const APPS: [(&str, &str, &str); 3] = [
    (
        "claude-duet",
        "Claude Duet",
        "URL copied. In Claude, open Settings > Connectors > Add custom connector, paste the URL, and use no sign-in.",
    ),
    (
        "chatgpt",
        "ChatGPT",
        "URL copied. In ChatGPT on the web, turn on Developer mode (Settings > Apps > Advanced settings), create a connector, paste the URL, and choose No authentication.",
    ),
    ("other", "Other", "URL copied. Add it as a remote MCP server (Streamable HTTP) with no sign-in."),
];
const INVALID_RESPONSE: &str = "The connector response is not valid.";
/// The seconds between two reads of the list
const REFRESH: u32 = 10;
const MAX_TITLE: usize = 40;

// The replies of `asb connector`

/// A reply without a key that the page reads, or with another type there. What the page wrote before stays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidReply;
type Checked<T> = Result<T, InvalidReply>;

fn key<'a>(reply: &'a Row, name: &str) -> Checked<&'a Value> {
    reply.get(name).ok_or(InvalidReply)
}

fn key_text<'a>(reply: &'a Row, name: &str) -> Checked<&'a str> {
    key(reply, name)?.as_str().ok_or(InvalidReply)
}

fn key_list<'a>(reply: &'a Row, name: &str) -> Checked<&'a [Value]> {
    key(reply, name)?.as_array().map(Vec::as_slice).ok_or(InvalidReply)
}

fn is_text(reply: &Row, name: &str, text: &str) -> Checked<bool> {
    Ok(key(reply, name)? == text)
}

/// The public address without a path: `https`, a name with ASCII letters, digits, `.`, and `-`, and a port if there is one.
pub fn tunnel_origin(reply: &Row) -> Checked<&str> {
    let origin = key_text(reply, "publicUrl")?;
    let place = origin.strip_prefix("https://").ok_or(InvalidReply)?;
    let (name, port) = place.split_once(':').map_or((place, None), |(name, port)| (name, Some(port)));
    let is_name = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte));
    let is_port = |port: &str| !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit());
    if is_name && port.is_none_or(is_port) { Ok(origin) } else { Err(InvalidReply) }
}

/// The title of the first row
pub fn tunnel_state(reply: &Row, port: &Value) -> Checked<String> {
    if is_text(reply, "platform", "unsupported")? {
        let port = py::str_of(port);
        return Ok(format!("Public address setup works on Linux only. Set up a tunnel to {port} yourself."));
    }
    if is_text(reply, "funnel", "on")? {
        return Ok(format!("Public address: on ({})", tunnel_origin(reply)?));
    }
    Ok("Public address: off".into())
}

/// The text of a step, and its commands
pub fn tunnel_plan(reply: &Row) -> Checked<(String, String)> {
    let text = key_text(reply, "text")?;
    let command = |command: &Value| {
        let words = command.as_array().ok_or(InvalidReply)?.iter().map(|word| word.as_str().ok_or(InvalidReply));
        Ok(words.collect::<Checked<Vec<_>>>()?.join(" "))
    };
    let commands = key_list(reply, "commands")?.iter().map(command).collect::<Checked<Vec<_>>>()?;
    Ok((text.into(), commands.join("\n")))
}

/// What comes after a step of the setup
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterStep<'a> {
    /// The person finishes this at the address in the browser.
    Browser {
        url: &'a str,
        step: &'static str,
    },
    Done,
    /// The next step
    Plan,
}

fn after_step(reply: &Row) -> Checked<AfterStep<'_>> {
    if py::truthy(key(reply, "url")?) {
        let step = match key(reply, "done")?.as_str() {
            Some("sign-in") => "Sign in to Tailscale",
            Some("funnel") => "Allow Tailscale Funnel",
            _ => return Err(InvalidReply),
        };
        let url = key_text(reply, "url")?;
        return if is_https(url) { Ok(AfterStep::Browser { url, step }) } else { Err(InvalidReply) };
    }
    Ok(if is_text(reply, "next", "done")? { AfterStep::Done } else { AfterStep::Plan })
}

/// `urlsplit(url).scheme == "https"`
fn is_https(url: &str) -> bool {
    let url = url.trim_start_matches(|char| char <= ' ').replace(['\t', '\r', '\n'], "");
    url.split_once(':').is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
}

/// The accounts, when each one has what its row reads.
fn checked_accounts(accounts: &Value) -> Checked<Vec<Row>> {
    let accounts = match accounts {
        Value::Array(accounts) => accounts.as_slice(),
        // Python goes through an empty object or text as through an empty list.
        accounts if accounts == "" || accounts.as_object().is_some_and(Row::is_empty) => &[],
        _ => return Err(InvalidReply),
    };
    accounts.iter().map(|account| checked_account(account.as_object().ok_or(InvalidReply)?)).collect()
}

fn checked_account(account: &Row) -> Checked<Row> {
    for name in ["label", "appName", "title"] {
        key_text(account, name)?;
    }
    key(account, "app")?;
    key(account, "deviceId")?;
    if !py::truthy(key(account, "deviceMissing")?) && py::truthy(key(account, "lastRequestAtMs")?) {
        account.millis("lastRequestAtMs").ok_or(InvalidReply)?;
        key(account, "requestCount")?;
        key(account, "clientMismatch")?;
        if account.truthy("lastClient") {
            key_text(account, "lastClient")?;
        }
    }
    Ok(account.clone())
}

// The page

/// Runs the command in a thread. Without a thread, `done` gets the text of that error.
pub fn run_in_thread(program: Vec<String>, arguments: Vec<String>, done: Done<ConnectorReply>) {
    // `done` runs one time: from the thread, or from here when there is no thread.
    let done = Rc::new(Cell::new(Some(done)));
    let finish = done.clone();
    let work = move || {
        let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
        connector_command(&program, &arguments)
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

/// What an action does with its reply: the text of the status line, or `Continue` when the next action runs.
type Handled = Checked<ControlFlow<String>>;

fn status(text: &str) -> Handled {
    Ok(ControlFlow::Break(text.into()))
}

/// The row of an account
pub struct AccountRow {
    /// The label, app, app name, title, and device ID. The row stays while they stay.
    keys: [Value; 5],
    pub row: adw::ExpanderRow,
    pub prompt: gtk::Button,
    /// A style class on this label colors the subtitle and not the buttons.
    pub subtitle: gtk::Widget,
    pub steps: RefCell<Vec<adw::ActionRow>>,
}

impl AccountRow {
    fn keys(account: &Row) -> [Value; 5] {
        ["label", "app", "appName", "title", "deviceId"].map(|key| account.get(key).cloned().unwrap_or_default())
    }

    pub fn label(&self) -> &str {
        self.keys[0].as_str().unwrap_or_default()
    }
}

/// The label of the subtitle in the header of an expander row
fn find_subtitle(row: &adw::ExpanderRow) -> gtk::Widget {
    let mut pending = std::collections::VecDeque::from([row.clone().upcast::<gtk::Widget>()]);
    while let Some(widget) = pending.pop_front() {
        if widget.is::<gtk::Label>() && widget.has_css_class("subtitle") {
            return widget;
        }
        let mut next = widget.first_child();
        while let Some(child) = next {
            next = child.next_sibling();
            pending.push_back(child);
        }
    }
    row.clone().upcast()
}

/// A button with the account in its accessible label. An icon button is flat and its tooltip says the action.
fn make_button(text: &str, name: &str, icon: Option<&str>) -> gtk::Button {
    let button = gtk::Button::builder().valign(gtk::Align::Center).build();
    if let Some(icon) = icon {
        button.set_icon_name(icon);
        button.set_tooltip_text(Some(text));
        button.add_css_class("flat");
    } else {
        button.set_label(text);
    }
    set_accessible_label(&button, &format!("{text} ({name})"));
    button
}

fn stripped_text(entry: &adw::EntryRow) -> String {
    py::strip(&entry.text()).into()
}

fn is_title(title: &str) -> bool {
    (1..=MAX_TITLE).contains(&py::char_len(title))
}

/// The group of the page. It runs one command at a time.
pub struct ConnectorAccounts {
    this: Weak<Self>,
    pub group: adw::PreferencesGroup,
    owner: Rc<dyn EditorOwner>,
    preferences: Weak<dyn Preferences>,
    is_active: Cell<bool>,
    pub refresh_timer: Source,
    /// Counts the reads, the actions, and the times that the page went away: only the reply of the newest one counts.
    generation: Cell<u64>,
    is_action_running: Cell<bool>,
    is_list_error_shown: Cell<bool>,
    accounts: RefCell<Vec<Row>>,
    rows: RefCell<Vec<Rc<AccountRow>>>,
    /// The port of the connector, or null before the first list
    port: RefCell<Value>,
    /// The step whose commands show
    planned_step: RefCell<Value>,
    /// The text after the removal of an account, until the next action
    removal_text: RefCell<Option<String>>,

    pub tunnel_row: adw::ActionRow,
    pub setup_button: gtk::Button,
    pub stop_button: gtk::Button,
    pub plan_row: gtk::ListBoxRow,
    pub plan_text: gtk::Label,
    pub commands: gtk::Label,
    pub run_button: gtk::Button,
    pub continue_button: gtk::Button,
    pub public_address_row: adw::ActionRow,
    pub public_address_entry: adw::EntryRow,
    pub service_row: adw::ActionRow,
    pub messages_row: adw::ActionRow,
    pub add_account_row: adw::ExpanderRow,
    pub new_account_title: adw::EntryRow,
    pub status_label: gtk::Label,
    pub removal_stop: gtk::Button,
}

impl ConnectorAccounts {
    fn new(owner: Rc<dyn EditorOwner>, preferences: Weak<dyn Preferences>) -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<Self>| {
            let group = adw::PreferencesGroup::builder()
                .description("Claude Duet, ChatGPT, and other AI accounts that use this PC through asb connector. Each account has its own URL.")
                .build();
            let button = |text: &str, name: &str, work: fn(&Self)| {
                let button = make_button(text, name, None);
                let work = call(this, move |accounts| {
                    work(accounts);
                    Ok(())
                });
                button.connect_clicked(move |_| work());
                button
            };
            let warning = |title: &str| {
                let row = adw::ActionRow::builder().visible(false).use_markup(false).title(title).build();
                row.add_css_class("warning");
                row
            };

            let tunnel_row = adw::ActionRow::builder().title("Public address: …").use_markup(false).build();
            let setup_button = button("Set up public address", "AI accounts", Self::plan_tunnel);
            let stop_button = button("Stop public address", "AI accounts", Self::stop_tunnel);
            for button in [&setup_button, &stop_button] {
                button.set_visible(false);
                tunnel_row.add_suffix(button);
            }
            group.add(&tunnel_row);
            let plan_row = gtk::ListBoxRow::builder().visible(false).activatable(false).selectable(false).build();
            let plan = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(8)
                .margin_top(12)
                .margin_bottom(12)
                .margin_start(12)
                .margin_end(12)
                .build();
            plan_row.set_child(Some(&plan));
            let (plan_text, commands) = (label("", None), label("", Some("monospace")));
            commands.set_selectable(true);
            for line in [&plan_text, &commands] {
                line.set_wrap(true);
                line.set_wrap_mode(pango::WrapMode::WordChar);
                line.set_max_width_chars(64);
                plan.append(line);
            }
            let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let run_button = button("Run step", "Public address", Self::run_step);
            let continue_button = button("Continue", "Public address", Self::continue_setup);
            buttons.append(&run_button);
            buttons.append(&continue_button);
            buttons.append(&button("Cancel", "Public address", |accounts| accounts.plan_row.set_visible(false)));
            plan.append(&buttons);
            group.add(&plan_row);

            let public_address_row =
                adw::ActionRow::builder().title("Public address").subtitle("Not set").use_markup(false).build();
            group.add(&public_address_row);
            let public_address_entry = adw::EntryRow::builder().title("New public address (https)").build();
            set_row_label(&public_address_entry, "New public address (AI accounts)");
            let save = button("Save", "AI accounts", Self::save_public_address);
            save.set_sensitive(false);
            public_address_entry.add_suffix(&save);
            public_address_entry.add_suffix(&button("Clear", "AI accounts", |accounts| {
                accounts.action(&["public-url", "--clear"], |_, _| status("Saved public address cleared."));
            }));
            let weak_save = save.downgrade();
            public_address_entry.connect_changed(move |entry| {
                if let Some(save) = weak_save.upgrade() {
                    save.set_sensitive(!stripped_text(entry).is_empty());
                }
            });
            let weak_save = save.downgrade();
            let activated = call(this, move |accounts| {
                if weak_save.upgrade().is_some_and(|save| save.get_sensitive()) {
                    accounts.save_public_address();
                }
                Ok(())
            });
            public_address_entry.connect_entry_activated(move |_| activated());
            group.add(&public_address_entry);
            let service_row =
                warning("The connector service does not run. Start it: systemctl --user start asb-connector");
            group.add(&service_row);
            let messages_row = warning(
                "AI accounts cannot send messages to sessions until \"Send messages from phones\" is on in Preferences > Phone.",
            );
            group.add(&messages_row);

            let add_account_row = adw::ExpanderRow::builder().title("Add account").use_markup(false).build();
            let form = TitleForm { entry_title: "Title", name: "Add account", button_text: "Add" };
            let window = preferences.upgrade().map(|preferences| preferences.window());
            let (new_account_title, _) = form.add_to(&add_account_row, this, window.as_ref(), Self::add_account);
            group.add(&add_account_row);

            let status_label = label("", Some("caption"));
            status_label.set_wrap(true);
            status_label.set_max_width_chars(64);
            status_label.set_margin_top(6);
            status_label.set_hexpand(true);
            let status = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            status.append(&status_label);
            let removal_stop = button("Stop public address", "AI accounts", Self::stop_tunnel);
            removal_stop.set_visible(false);
            status.append(&removal_stop);
            group.add(&status);
            Self {
                this: this.clone(),
                group,
                owner,
                preferences,
                is_active: Cell::default(),
                refresh_timer: Source::default(),
                generation: Cell::default(),
                is_action_running: Cell::default(),
                is_list_error_shown: Cell::default(),
                accounts: RefCell::default(),
                rows: RefCell::default(),
                port: RefCell::default(),
                planned_step: RefCell::default(),
                removal_text: RefCell::default(),
                tunnel_row,
                setup_button,
                stop_button,
                plan_row,
                plan_text,
                commands,
                run_button,
                continue_button,
                public_address_row,
                public_address_entry,
                service_row,
                messages_row,
                add_account_row,
                new_account_title,
                status_label,
                removal_stop,
            }
        })
    }

    pub fn rows(&self) -> Vec<Rc<AccountRow>> {
        self.rows.borrow().clone()
    }

    fn row(&self, label_name: &str) -> Option<Rc<AccountRow>> {
        self.rows.borrow().iter().find(|row| row.label() == label_name).cloned()
    }

    // The public address

    fn show_tunnel(&self, reply: &Row) -> Checked<()> {
        self.tunnel_row.set_title(c_text(&tunnel_state(reply, &self.port.borrow())?));
        let has_setup = is_text(reply, "platform", "linux")? && !is_text(reply, "next", "done")?;
        self.setup_button.set_visible(has_setup);
        self.stop_button.set_visible(is_text(reply, "funnel", "on")?);
        if self.plan_row.get_visible() && is_text(reply, "next", "done")? {
            let text = self.setup_done(reply)?;
            self.show_status(&text, false);
        } else if self.run_button.get_visible() && *key(reply, "next")? != *self.planned_step.borrow() {
            // Do not offer a different step under the previous commands.
            self.plan_row.set_visible(false);
        }
        let removal_text = self.removal_text.borrow().clone();
        if let Some(text) = removal_text.filter(|_| !self.is_list_error_shown.get()) {
            let has_offer = self.accounts.borrow().is_empty() && self.stop_button.get_visible();
            self.removal_stop.set_visible(has_offer);
            let offer = if has_offer { " The public address is still on." } else { "" };
            self.show_status(&format!("{text}{offer}"), false);
        }
        Ok(())
    }

    fn plan_tunnel(&self) {
        self.action(&["tunnel", "plan"], |accounts, reply| {
            if is_text(reply, "next", "done")? || is_text(reply, "next", "unsupported")? {
                return status("");
            }
            accounts.planned_step.replace(key(reply, "next")?.clone());
            let (text, commands) = tunnel_plan(reply)?;
            accounts.plan_text.set_label(c_text(&text));
            accounts.commands.set_label(c_text(&commands));
            accounts.commands.set_visible(true);
            accounts.run_button.set_visible(true);
            accounts.continue_button.set_visible(false);
            accounts.plan_row.set_visible(true);
            status("")
        });
    }

    fn run_step(&self) {
        self.action(&["tunnel", "setup"], |accounts, reply| match after_step(reply)? {
            AfterStep::Browser { url, step } => {
                if let Some(preferences) = accounts.preferences.upgrade() {
                    accounts.owner.open_uri(&preferences.window(), url);
                }
                accounts.plan_text.set_label(&format!("Finish this in the browser: {step}. Then press Continue."));
                accounts.commands.set_visible(false);
                accounts.run_button.set_visible(false);
                accounts.continue_button.set_visible(true);
                status("")
            }
            AfterStep::Done => status(&accounts.setup_done(reply)?),
            AfterStep::Plan => {
                accounts.plan_tunnel();
                Ok(ControlFlow::Continue(()))
            }
        });
    }

    fn setup_done(&self, reply: &Row) -> Checked<String> {
        self.plan_row.set_visible(false);
        Ok(format!("Public address is on: {}.", tunnel_origin(reply)?))
    }

    fn continue_setup(&self) {
        self.action(&["tunnel", "status"], |accounts, reply| {
            accounts.show_tunnel(reply)?;
            if is_text(reply, "next", "done")? {
                return status(&accounts.setup_done(reply)?);
            }
            accounts.plan_tunnel();
            Ok(ControlFlow::Continue(()))
        });
    }

    fn stop_tunnel(&self) {
        self.action(&["tunnel", "stop"], |_, _| {
            status("Public address is off. The account URLs do not work from outside until you set it up again.")
        });
    }

    fn save_public_address(&self) {
        self.action(&["public-url", &stripped_text(&self.public_address_entry)], |accounts, _| {
            accounts.public_address_entry.set_text("");
            status("Public address saved.")
        });
    }

    // The commands

    /// On while the page shows: the list is read now and every 10 s.
    fn set_active(&self, is_active: bool) {
        self.is_active.set(is_active);
        if is_active {
            let accounts = self.this.clone();
            self.refresh_timer.set(glib::timeout_add_seconds_local(REFRESH, move || {
                let Some(accounts) = accounts.upgrade() else { return glib::ControlFlow::Break };
                let is_ok = guard(false, || {
                    accounts.refresh();
                    true
                });
                if is_ok {
                    return glib::ControlFlow::Continue;
                }
                accounts.refresh_timer.end();
                glib::ControlFlow::Break
            }));
            self.refresh();
        } else {
            self.refresh_timer.stop();
            // A reply that comes after the page was hidden is dropped.
            self.next_generation();
            self.is_action_running.set(false);
            self.plan_row.set_visible(false);
        }
    }

    fn next_generation(&self) -> u64 {
        self.generation.set(self.generation.get() + 1);
        self.generation.get()
    }

    fn show_status(&self, text: &str, is_problem: bool) {
        self.status_label.set_label(c_text(text));
        set_css_class(&self.status_label, "error", is_problem);
    }

    /// Runs a command. `done` gets its reply, unless another one is newer by then or the page went away.
    fn run(&self, arguments: &[&str], generation: u64, done: impl FnOnce(&Self, ConnectorReply) + 'static) {
        let accounts = self.this.clone();
        let done = move |reply| {
            if let Some(accounts) = accounts.upgrade()
                && generation == accounts.generation.get()
                && accounts.is_active.get()
            {
                done(&accounts, reply);
            }
        };
        self.owner.run_connector(arguments.iter().map(|text| (*text).into()).collect(), Box::new(done));
    }

    /// Reads the list and then the state of the public address.
    pub fn refresh(&self) {
        if self.is_action_running.get() {
            return;
        }
        let generation = self.next_generation();
        self.run(&["list"], generation, move |accounts, reply| {
            let shown = reply.and_then(|reply| accounts.show_list(&reply).map_err(|_| INVALID_RESPONSE.into()));
            match shown {
                // The list works again: its error text goes, and the text of an action stays.
                Ok(()) if accounts.is_list_error_shown.replace(false) => accounts.show_status("", false),
                Ok(()) => {}
                Err(error) => {
                    accounts.is_list_error_shown.set(true);
                    accounts.show_status(&error, true);
                    // Without the list, the group shows no accounts.
                    accounts.render_accounts(Vec::new());
                }
            }
            accounts.run(&["tunnel", "status"], generation, Self::show_tunnel_reply);
        });
    }

    fn show_list(&self, reply: &Row) -> Checked<()> {
        self.port.replace(key(reply, "port")?.clone());
        if reply.truthy("publicUrl") {
            key_text(reply, "publicUrl")?;
        }
        self.public_address_row.set_subtitle(c_text(&connector_address(reply)));
        self.service_row.set_visible(!py::truthy(key(reply, "running")?));
        self.render_accounts(checked_accounts(key(reply, "accounts")?)?);
        Ok(())
    }

    fn show_tunnel_reply(&self, reply: ConnectorReply) {
        let shown = reply.and_then(|reply| {
            let has_no_port = is_text(&reply, "platform", "unsupported").map(|is| is && self.port.borrow().is_null());
            let shown = has_no_port
                .and_then(|has_no_port| if has_no_port { Err(InvalidReply) } else { self.show_tunnel(&reply) });
            shown.map_err(|_| INVALID_RESPONSE.to_owned())
        });
        if let Err(error) = shown {
            self.tunnel_row.set_title(c_text(&error));
            self.setup_button.set_visible(false);
            self.stop_button.set_visible(false);
            self.plan_row.set_visible(false);
            self.removal_stop.set_visible(false);
        }
    }

    /// Runs one command at a time. `handle` gives the text of the status line. The list is read again after it.
    pub fn action(&self, arguments: &[&str], handle: impl FnOnce(&Self, &Row) -> Handled + 'static) {
        if self.is_action_running.get() {
            return;
        }
        self.removal_text.take();
        self.removal_stop.set_visible(false);
        self.plan_row.set_sensitive(false);
        self.is_action_running.set(true);
        self.is_list_error_shown.set(false);
        let generation = self.next_generation();
        self.show_status("Working…", false);
        self.run(arguments, generation, |accounts, reply| {
            accounts.is_action_running.set(false);
            let (text, is_problem) = match reply.map(|reply| handle(accounts, &reply)) {
                Ok(Ok(ControlFlow::Break(text))) => (text, false),
                // The next step already started.
                Ok(Ok(ControlFlow::Continue(()))) => return,
                Ok(Err(InvalidReply)) => (INVALID_RESPONSE.into(), true),
                Err(error) => (error, true),
            };
            accounts.plan_row.set_sensitive(true);
            accounts.show_status(&text, is_problem);
            accounts.refresh();
        });
    }

    /// Puts the URL of the reply on the clipboard. No URL gives the other text.
    fn copy_url(&self, reply: &Row, copied_text: &str, missing_text: &str) -> Handled {
        if !py::truthy(key(reply, "url")?) {
            return status(missing_text);
        }
        self.group.clipboard().set_text(c_text(key_text(reply, "url")?));
        status(copied_text)
    }

    // The accounts

    fn add_account(&self, title: &str, app: usize) {
        let (key, _, setup_text) = APPS[app];
        self.action(&["pair", "--app", key, "--title", title], move |accounts, reply| {
            accounts.new_account_title.set_text("");
            accounts.add_account_row.set_expanded(false);
            accounts.copy_url(reply, setup_text, "Set a public address first, then use Copy URL.")
        });
    }

    /// Shows the steps of a test below the account.
    fn show_steps(&self, label_name: &str, reply: &Row) -> Handled {
        let accounts = key_list(reply, "accounts")?.iter().map(|item| item.as_object().ok_or(InvalidReply));
        let mut found = None;
        for account in accounts {
            let account = account?;
            if is_text(account, "label", label_name)? {
                found = Some(account);
                break;
            }
        }
        let (Some(found), Some(row)) = (found, self.row(label_name)) else { return Err(InvalidReply) };
        for old in row.steps.take() {
            row.row.remove(&old);
        }
        let step = |step: &Value| {
            let step = step.as_object().ok_or(InvalidReply)?;
            let is_ok = py::truthy(key(step, "ok")?);
            let title = format!("{} {}", if is_ok { "✓" } else { "✗" }, key_text(step, "detail")?);
            let line = adw::ActionRow::builder().title(c_text(&title)).use_markup(false).build();
            set_css_class(&line, "error", !is_ok);
            Ok(line)
        };
        let steps = key_list(found, "steps")?.iter().map(step).collect::<Checked<Vec<_>>>()?;
        steps.iter().for_each(|line| row.row.add_row(line));
        row.steps.replace(steps);
        row.row.set_expanded(true);
        status("")
    }

    /// Adds a button to the box of an account. Its command gets the label of the account.
    fn add_account_button(
        &self,
        buttons: &gtk::Box,
        (text, icon, command): (&str, &str, &'static str),
        account: &Row,
        handle: impl Fn(&Self, &Row) -> Handled + 'static,
    ) {
        let name = format!("{} · {}", account.text("appName"), account.text("title"));
        let button = make_button(text, &name, Some(icon));
        let (label_name, handle) = (account.text("label").to_owned(), Rc::new(handle));
        let work = call(&self.this, move |accounts| {
            let handle = handle.clone();
            accounts.action(&[command, "--name", &label_name], move |accounts, reply| handle(accounts, reply));
            Ok(())
        });
        button.connect_clicked(move |_| work());
        buttons.append(&button);
    }

    fn account_row(&self, account: &Row) -> Rc<AccountRow> {
        let (label_name, title) = (account.text("label").to_owned(), account.text("title").to_owned());
        let name = format!("{} · {title}", account.text("appName"));
        let row = adw::ExpanderRow::builder().title(c_text(&name)).use_markup(false).build();
        let prompt = copy_prompt_button();
        row.add_suffix(&prompt);
        let subtitle = find_subtitle(&row);
        // One box keeps the order of the buttons: a libadwaita version can add a suffix of an expander row before the others.
        let buttons = gtk::Box::builder().valign(gtk::Align::Center).build();
        self.add_account_button(&buttons, ("Copy URL", "edit-copy-symbolic", "url"), account, |accounts, reply| {
            accounts.copy_url(reply, "URL copied.", "Set a public address first.")
        });
        let tested = label_name.clone();
        let test = ("Test", "network-transmit-receive-symbolic", "check");
        self.add_account_button(&buttons, test, account, move |accounts, reply| accounts.show_steps(&tested, reply));
        let rotated = format!("New URL copied. Paste it in {title} again. The old URL no longer works.");
        let rotate = ("Rotate URL", "view-refresh-symbolic", "rotate");
        self.add_account_button(&buttons, rotate, account, move |accounts, reply| {
            let missing = "The old URL no longer works. Set a public address first, then use Copy URL.";
            accounts.copy_url(reply, &rotated, missing)
        });
        let removed = format!("{title} was removed. Its URL no longer works.");
        self.add_account_button(&buttons, ("Remove", "user-trash-symbolic", "unpair"), account, move |accounts, _| {
            accounts.removal_text.replace(Some(removed.clone()));
            status(&removed)
        });
        row.add_suffix(&buttons);
        let form = TitleForm { entry_title: "Rename", name: &name, button_text: "Save" };
        let window = self.preferences.upgrade().map(|preferences| preferences.window());
        let (rename, apps) = form.add_to(&row, &self.this, window.as_ref(), move |accounts, title, app| {
            let arguments = ["rename", "--name", &label_name, "--title", title, "--app", APPS[app].0];
            accounts.action(&arguments, |_, _| status("Account saved."));
        });
        rename.set_text(c_text(&title));
        let app = APPS.iter().position(|(key, ..)| *key == account.text("app"));
        apps.set_selected(app.unwrap_or(APPS.len() - 1) as u32);
        Rc::new(AccountRow { keys: AccountRow::keys(account), row, prompt, subtitle, steps: RefCell::default() })
    }

    fn update_message_hint(&self, phone_status: Option<&Row>) {
        self.messages_row.set_visible(phone_status.is_some_and(|status| !status.truthy("message")));
    }

    fn render_accounts(&self, accounts: Vec<Row>) {
        let old = self.rows();
        // The rows stay while the accounts stay, so that the focus and the open expanders stay when only the numbers change.
        // shortcut: an account that is added, removed, or renamed makes all rows again and closes the expanders; keep rows by label if that bothers.
        let is_same = |(row, account): (&Rc<AccountRow>, &Row)| row.keys == AccountRow::keys(account);
        if old.len() != accounts.len() || !old.iter().zip(&accounts).all(is_same) {
            let rows: Vec<_> = accounts.iter().map(|account| self.account_row(account)).collect();
            self.group.remove(&self.add_account_row);
            old.iter().for_each(|row| self.group.remove(&row.row));
            rows.iter().for_each(|row| self.group.add(&row.row));
            self.group.add(&self.add_account_row);
            self.rows.replace(rows);
        }
        self.accounts.replace(accounts);
        self.update_inbox();
    }

    /// The board has other waiting messages for the accounts.
    pub fn update_inbox(&self) {
        let (waiting, accounts) = (self.owner.inbox_accounts(), self.accounts.borrow().clone());
        for (row, account) in self.rows().iter().zip(&accounts) {
            let inbox = waiting.iter().find(|inbox| inbox.text("label") == row.label());
            row.prompt.set_visible(inbox.is_some());
            let status = connector_subtitle(account, now_ms());
            let line = inbox.map_or("No messages".into(), |inbox| {
                let count = inbox.get("waiting").map_or("0".into(), py::str_of);
                let oldest = short_age(inbox.millis("oldestAtMs").unwrap_or_default(), now_ms());
                format!("{count} waiting · oldest {oldest}")
            });
            row.row.set_subtitle(c_text(&format!("{status}\n{line}")));
            if let Some(subtitle) = row.subtitle.downcast_ref::<gtk::Label>() {
                let attributes = pango::AttrList::new();
                if let Some(accent) = theme_color(subtitle, "accent_color").filter(|_| inbox.is_some()) {
                    // GTK can give out-of-gamut channels. Pango accepts only unsigned 16-bit values.
                    let channel = |value: f32| py::round_half_even(f64::from(value).clamp(0.0, 1.0) * 65535.0) as u16;
                    let [red, green, blue] = [accent.red(), accent.green(), accent.blue()].map(channel);
                    let mut color = pango::AttrColor::new_foreground(red, green, blue);
                    color.set_start_index(status.len() as u32 + 1);
                    attributes.insert(color);
                }
                subtitle.set_attributes(Some(&attributes));
            }
            let is_missing = account.truthy("deviceMissing");
            let is_unused = !account.truthy("lastRequestAtMs") || account.truthy("clientMismatch");
            set_css_class(&row.subtitle, "error", is_missing);
            set_css_class(&row.subtitle, "warning", !is_missing && is_unused);
        }
    }
}

/// An app list, a title entry (1 to 40 characters), and one button, as one row of an expander
struct TitleForm<'a> {
    entry_title: &'a str,
    name: &'a str,
    button_text: &'a str,
}

impl TitleForm<'_> {
    /// `submit` gets a valid title and the number of the app in `APPS`. Gives the title entry and the app list.
    fn add_to(
        &self,
        parent: &adw::ExpanderRow,
        accounts: &Weak<ConnectorAccounts>,
        window: Option<&gtk::Window>,
        submit: impl Fn(&ConnectorAccounts, &str, usize) + 'static,
    ) -> (adw::EntryRow, gtk::DropDown) {
        let Self { entry_title, name, button_text } = self;
        let entry = adw::EntryRow::builder().title(*entry_title).build();
        if let Some(text) = entry.delegate().and_downcast::<gtk::Text>() {
            text.set_max_length(MAX_TITLE as i32);
        }
        set_row_label(&entry, &format!("{entry_title} ({name})"));
        let apps = gtk::DropDown::from_strings(&APPS.map(|(_, app_name, _)| app_name));
        apps.set_valign(gtk::Align::Center);
        set_accessible_label(&apps, &format!("App ({name})"));
        if let Some(window) = window {
            non_autohide_choice(window, &apps);
        }
        entry.add_prefix(&apps);
        let (weak_entry, weak_apps) = (entry.downgrade(), apps.downgrade());
        let send = Rc::new(call(accounts, move |accounts| {
            if let (Some(entry), Some(apps)) = (weak_entry.upgrade(), weak_apps.upgrade()) {
                let title = stripped_text(&entry);
                if is_title(&title) {
                    submit(accounts, &title, (apps.selected() as usize).min(APPS.len() - 1));
                }
            }
            Ok(())
        }));
        let button = make_button(button_text, name, None);
        let clicked = send.clone();
        button.connect_clicked(move |_| clicked());
        button.set_sensitive(false);
        entry.add_suffix(&button);
        let weak_button = button.downgrade();
        entry.connect_changed(move |entry| {
            if let Some(button) = weak_button.upgrade() {
                button.set_sensitive(is_title(&stripped_text(entry)));
            }
        });
        entry.connect_entry_activated(move |_| send());
        parent.add_row(&entry);
        (entry, apps)
    }
}

/// The AI accounts page. A connector account is a paired device of phone access, and it can send messages only while "Send messages from phones"
/// is on, so the page also reads the phone status for that switch.
pub struct AIAccountsEditor {
    this: Weak<Self>,
    root: gtk::Box,
    owner: Rc<dyn EditorOwner>,
    preferences: Weak<dyn Preferences>,
    base: RefCell<String>,
    is_closed: Cell<bool>,
    is_active: Cell<bool>,
    pub is_loading: Cell<bool>,
    generation: Cell<u64>,
    /// The phone status
    status: RefCell<Row>,
    is_loaded: Cell<bool>,
    pub connectors: Rc<ConnectorAccounts>,
}

impl AIAccountsEditor {
    pub fn new(owner: Rc<dyn EditorOwner>, preferences: Weak<dyn Preferences>) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let connectors = ConnectorAccounts::new(owner.clone(), preferences.clone());
        root.append(&connectors.group);
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            root,
            base: owner.base().into(),
            owner,
            preferences,
            is_closed: Cell::default(),
            is_active: Cell::default(),
            is_loading: Cell::default(),
            generation: Cell::default(),
            status: RefCell::default(),
            is_loaded: Cell::default(),
            connectors,
        })
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn set_base(&self, base: &str) {
        self.base.replace(base.into());
    }

    pub fn update_inbox(&self) {
        self.connectors.update_inbox();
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
        self.connectors.set_active(is_active);
        if is_active {
            // The switch can change while the page is hidden, so each open reads it again.
            self.is_loaded.set(false);
            return self.request_phone();
        }
        // A reply that comes after the page was hidden is dropped.
        self.is_loading.set(false);
        self.generation.set(self.generation.get() + 1);
        Ok(())
    }

    fn request_phone(&self) -> Step {
        if self.is_done() || !self.is_active.get() || self.is_loading.get() {
            return Ok(());
        }
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.is_loading.set(true);
        EditorRequest::read(self.base.borrow().clone(), "/api/phone").send(&self.this, move |editor, reply| {
            if editor.is_done() || !editor.is_active.get() || generation != editor.generation.get() {
                return Ok(());
            }
            editor.is_loading.set(false);
            let has_devices = |reply: &Row| reply.get("devices").is_some_and(Value::is_array);
            match reply {
                Ok(reply) if has_devices(&reply) => {
                    editor.status.replace(reply);
                    editor.is_loaded.set(true);
                }
                Ok(_) => editor.connectors.show_status("The phone access response is not valid. Try again.", true),
                Err(error) => editor.connectors.show_status(&error, true),
            }
            let status = editor.status.borrow().clone();
            editor.connectors.update_message_hint(editor.is_loaded.get().then_some(&status));
            Ok(())
        })
    }

    pub fn close(&self) {
        // A page that goes away sends no request, so this cannot fail.
        let _ = self.set_active(false);
        self.is_closed.set(true);
    }
}
