//! The Preferences window and its editors.

pub mod backup;
pub mod connector;
pub mod features;
pub mod machines;
pub mod phone;
pub mod sources;
pub mod window;

use std::any::Any;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gio, glib};
use serde_json::Value;

use crate::board::window::SwitchboardWindow;
use crate::logic::row::Row;
use crate::net::request::{Body, Method, Reply, Request};
use crate::ui::callback::{guard, in_thread, print_error};
use crate::ui::helpers;
use crate::ui::host::Owner;

/// The callback ends here, as after an error that the baseline does not catch. Its line is printed already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopped;
pub type Step = Result<(), Stopped>;

pub type ConnectorReply = Result<Row, String>;
pub type FileReply = Result<gio::File, glib::Error>;
/// Gets the reply one time in the main loop.
pub type Done<T> = Box<dyn FnOnce(T)>;

/// The board for the editors. It must not keep the board alive. The tests stand in for it, also for the calls that leave the program.
pub trait EditorOwner {
    fn is_closed(&self) -> bool;
    /// The address of the engine
    fn base(&self) -> String;
    /// The board for the widgets
    fn host(&self) -> Owner;
    /// Reads the sessions again, also with no change.
    fn refresh(&self) -> Step;
    /// Tells the engine what the Profiles editor has.
    fn report_ui(&self) -> Step;
    /// The AI accounts with waiting messages
    fn inbox_accounts(&self) -> Vec<Row>;
    /// The program for `asb connector`, with its first arguments. Empty for a board without a launcher.
    fn program(&self) -> Vec<String>;

    /// Runs `asb connector <arguments> --json`, so that the main loop never waits. `done` runs in the main loop.
    fn run_connector(&self, arguments: Vec<String>, done: Done<ConnectorReply>) {
        connector::run_in_thread(self.program(), arguments, done);
    }

    /// Runs `asb features <arguments> --json`, so that the main loop never waits. `done` runs in the main loop.
    fn run_features(&self, arguments: Vec<String>, done: Done<ConnectorReply>) {
        features::run_in_thread(self.program(), arguments, done);
    }

    fn open_uri(&self, parent: &gtk::Window, url: &str) {
        helpers::open_uri(parent, url);
    }

    fn choose_path(
        &self,
        chooser: &gtk::FileDialog,
        is_folder: bool,
        parent: &gtk::Window,
        cancellable: &gio::Cancellable,
        done: Done<FileReply>,
    ) {
        if is_folder {
            chooser.select_folder(Some(parent), Some(cancellable), done);
        } else {
            chooser.open(Some(parent), Some(cancellable), done);
        }
    }

    fn save_path(
        &self,
        chooser: &gtk::FileDialog,
        parent: &gtk::Window,
        cancellable: &gio::Cancellable,
        done: Done<FileReply>,
    ) {
        chooser.save(Some(parent), Some(cancellable), done);
    }

    fn launch_folder(
        &self,
        launcher: &gtk::FileLauncher,
        parent: &gtk::Window,
        cancellable: &gio::Cancellable,
        done: Done<Result<(), glib::Error>>,
    ) {
        launcher.launch(Some(parent), Some(cancellable), done);
    }

    /// Exports or imports a usage file in a background thread. `done` runs in the main loop.
    fn run_file_job(&self, is_export: bool, base: String, path: PathBuf, done: Done<Result<String, String>>) -> Step {
        backup::run_file_job_in_thread(is_export, base, path, done)
    }
}

impl EditorOwner for glib::WeakRef<SwitchboardWindow> {
    fn is_closed(&self) -> bool {
        self.upgrade().is_none_or(|window| window.state().is_closed.get())
    }

    fn base(&self) -> String {
        self.upgrade().map_or_else(String::new, |window| window.state().base.borrow().clone())
    }

    fn host(&self) -> Owner {
        // A board that is gone gives no colors, like a host that is gone.
        self.upgrade().map_or_else(|| Weak::<crate::board::window::WindowHost>::new() as Owner, |window| window.owner())
    }

    fn refresh(&self) -> Step {
        self.upgrade().is_none_or(|window| window.refresh(true, false)).then_some(()).ok_or(Stopped)
    }

    fn report_ui(&self) -> Step {
        self.upgrade().is_none_or(|window| window.report_ui()).then_some(()).ok_or(Stopped)
    }

    fn inbox_accounts(&self) -> Vec<Row> {
        self.upgrade().map_or_else(Vec::new, |window| window.state().inbox.accounts.borrow().clone())
    }

    fn program(&self) -> Vec<String> {
        let launcher = self.upgrade().and_then(|window| window.fixed().launcher.clone());
        launcher.and_then(|launcher| launcher.program()).into_iter().collect()
    }
}

/// The editor of a section of Preferences
pub trait Editor: Any {
    fn widget(&self) -> &gtk::Box;
    /// The engine is at another address.
    fn set_base(&self, _base: &str) {}
    /// The section shows, or it hides.
    fn set_active(&self, is_active: bool);
    /// The board closes.
    fn close(&self);
}

/// The Preferences window for its editors, which it owns.
pub trait Preferences {
    fn window(&self) -> gtk::Window;
    fn is_closed(&self) -> bool;
    /// The window shows the list of sections in place of the sidebar.
    fn is_narrow(&self) -> bool;
    fn show_section(&self, name: &str);

    fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(&self.window())
    }

    fn height(&self) -> i32 {
        self.window().height()
    }

    /// The board has the colors of an ASB theme.
    fn is_custom(&self) -> bool {
        self.window().has_css_class("asb-custom")
    }
}

/// `helpers::set_accessible_label` for a row of Libadwaita, whose Rust class does not name its interface.
fn set_row_label(row: &impl IsA<gtk::Widget>, text: &str) {
    helpers::set_accessible_label(row.upcast_ref::<gtk::Widget>(), text);
}

fn boxed_list() -> gtk::ListBox {
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");
    list
}

fn clear_list(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

/// A callback of a widget or a timer. It holds the editor only as a weak reference.
fn call<E: 'static>(editor: &Weak<E>, work: impl Fn(&Rc<E>) -> Step + 'static) -> impl Fn() + 'static {
    let editor = editor.clone();
    move || {
        if let Some(editor) = editor.upgrade() {
            run(|| work(&editor));
        }
    }
}

/// Runs the work of a callback. The line of its error is printed already.
fn run(work: impl FnOnce() -> Step) {
    guard((), || {
        let _ = work();
    });
}

/// A request of an editor
struct EditorRequest {
    base: String,
    route: String,
    method: Method,
    body: Option<Value>,
    /// The value of `If-Match`
    revision: Option<String>,
}

impl EditorRequest {
    fn read(base: String, route: &str) -> Self {
        Self { base, route: route.into(), method: Method::GET, body: None, revision: None }
    }

    /// `done` gets the reply or the text of the error, unless the editor is gone by then.
    fn send<E: 'static>(
        self,
        editor: &Weak<E>,
        done: impl FnOnce(&Rc<E>, Result<Row, String>) -> Step + 'static,
    ) -> Step {
        let Self { base, route, method, body, revision } = self;
        let work = move || {
            let tag = revision.map(|revision| format!("\"{revision}\""));
            let headers: Vec<_> = tag.iter().map(|tag| ("If-Match", tag.as_str())).collect();
            let request =
                Request { body: Body::Json(body.as_ref()), headers: &headers, ..Request::new(&base, &route, method) };
            request.send(None)
        };
        let editor = editor.clone();
        let started = in_thread(glib::Priority::DEFAULT_IDLE, work, move |reply| {
            let reply = match reply {
                Ok(Reply::Data(reply)) => Ok(reply),
                // Only a request with a tag gets this.
                Ok(Reply::NotModified) => Ok(Row::new()),
                Err(error) => Err(error.text),
            };
            if let Some(editor) = editor.upgrade() {
                let _ = done(&editor, reply);
            }
        });
        started.map(drop).map_err(|error| {
            print_error(error);
            Stopped
        })
    }
}
