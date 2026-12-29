//! The application of the board: its windows, its actions, and its keys.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use asb_core::memory_trim::system_trim;
use gtk::{gio, glib};

use crate::activity::ActivityWindows;
use crate::activity::messages::MessagesWindow;
use crate::activity::window::{ActivityApp, ActivityStart, ActivityWindow};
use crate::board::window::{BoardHooks, BoardStart, Launcher, SwitchboardWindow};
use crate::logic::cards::APP_ID;
use crate::logic::colors::ThemeColors;
use crate::net::launcher::LauncherEvent;
use crate::net::request::set_source_token;
use crate::ui::callback::{Source, guard, print_error, to_main_thread};
use crate::usage::window::UsageWindow;

/// The seconds from the close of an activity window to the trim of the memory
const HEAP_TRIM_SECONDS: u32 = 10;

/// An activity window of the application. It lives until the application forgets it.
pub trait Activity {
    fn base(&self) -> &Rc<ActivityWindow>;
    /// The last `set_palette` ended with an error.
    fn palette_failed(&self) -> bool {
        false
    }
    /// Shows the messages of a session. Only the Messages window has them.
    fn show_session(&self, _session: &str, _title: &str) {}
}

impl Activity for MessagesWindow {
    fn base(&self) -> &Rc<ActivityWindow> {
        MessagesWindow::base(self)
    }

    fn palette_failed(&self) -> bool {
        self.palette_failed.get()
    }

    fn show_session(&self, session: &str, title: &str) {
        if let Err(error) = MessagesWindow::show_session(self, session, title) {
            print_error(error);
        }
    }
}

impl Activity for UsageWindow {
    fn base(&self) -> &Rc<ActivityWindow> {
        UsageWindow::base(self)
    }

    fn palette_failed(&self) -> bool {
        self.palette_failed.get()
    }
}

/// Makes the window of a kind.
pub type MakeActivity = fn(ActivityStart) -> Rc<dyn Activity>;

/// The activity windows by their kind
pub const ACTIVITY_WINDOWS: &[(&str, MakeActivity)] =
    &[("messages", |start| MessagesWindow::new(start)), ("usage", |start| UsageWindow::new(start))];

/// What the start of the program gives to the application
pub struct ApplicationStart {
    /// The address of the engine
    pub base: String,
    pub theme_path: PathBuf,
    pub layout_path: PathBuf,
    pub launcher: Option<Launcher>,
    /// The value of `ASB_OPEN_WINDOW`. `main` takes it out of the environment before its first thread, so that no started program gets it.
    pub open_window: String,
    pub activity_windows: Vec<(&'static str, MakeActivity)>,
    /// Gives free memory back to the system. `None` on a system that cannot.
    pub trim_heap: Option<fn()>,
    /// Changes the start of a window. Only tests use them.
    pub board_hooks: fn() -> BoardHooks,
    pub change_activity: fn(&mut ActivityStart),
}

impl ApplicationStart {
    pub fn new(base: String, theme_path: PathBuf, layout_path: PathBuf) -> Self {
        Self {
            base,
            theme_path,
            layout_path,
            launcher: None,
            open_window: String::new(),
            activity_windows: ACTIVITY_WINDOWS.to_vec(),
            trim_heap: system_trim(),
            board_hooks: BoardHooks::default,
            change_activity: |_| (),
        }
    }
}

/// The caller holds it until the end of the program; each callback has it as a weak reference.
pub struct SwitchboardApplication {
    this: Weak<Self>,
    application: adw::Application,
    start: ApplicationStart,
    base: RefCell<String>,
    /// The launcher whose first list the first board takes. `None` after a reconnect.
    first_load: RefCell<Option<Launcher>>,
    open_window: Cell<String>,
    windows: RefCell<Vec<(&'static str, Rc<dyn Activity>)>>,
    heap_trim: Source,
    no_window: Cell<Option<gio::ApplicationHoldGuard>>,
}

impl SwitchboardApplication {
    pub fn new(mut start: ApplicationStart) -> Rc<Self> {
        glib::set_prgname(Some(APP_ID));
        let application = adw::Application::new(Some(APP_ID), gio::ApplicationFlags::NON_UNIQUE);
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            application,
            base: RefCell::new(start.base.clone()),
            first_load: RefCell::new(start.launcher.clone()),
            open_window: Cell::new(std::mem::take(&mut start.open_window)),
            windows: RefCell::default(),
            heap_trim: Source::default(),
            no_window: Cell::default(),
            start,
        });
        this.connect();
        this
    }

    pub fn application(&self) -> &adw::Application {
        &self.application
    }

    fn call(&self, work: impl Fn(&Self) + 'static) -> impl Fn() + 'static {
        let this = self.this.clone();
        move || {
            guard((), || {
                if let Some(application) = this.upgrade() {
                    work(&application);
                }
            });
        }
    }

    fn connect(&self) {
        let application = &self.application;
        application.style_manager().set_color_scheme(adw::ColorScheme::ForceDark);
        // No heap trim runs after the board closed.
        let cancel = self.call(|application| application.heap_trim.stop());
        application.connect_shutdown(move |_| cancel());
        // A window destroyed without a close request still stops its stream and is forgotten.
        let this = self.this.clone();
        application.connect_window_removed(move |_, window| {
            guard((), || {
                let found = this.upgrade().and_then(|application| {
                    let windows = application.windows.borrow();
                    windows.iter().map(|(_, known)| known.clone()).find(|known| known.base().window() == window)
                });
                if let Some(found) = found {
                    found.base().finish();
                }
            });
        });
        let activate = self.call(Self::activate);
        application.connect_activate(move |_| activate());
        for kind in ["messages", "usage"] {
            let action = gio::SimpleAction::new(kind, None);
            let show = self.call(move |application| application.show_activity(kind, None, None));
            action.connect_activate(move |_, _| show());
            application.add_action(&action);
        }
        // Application accelerators work in every ASB window, also in a focused text field. Ctrl+Shift+U stays the GTK Unicode input.
        for (action, key) in
            [("app.messages", "<Control>m"), ("app.usage", "<Control>u"), ("win.preferences", "<Control>comma")]
        {
            application.set_accels_for_action(action, &[key]);
        }
        if let Some(launcher) = &self.start.launcher {
            let this = self.this.clone();
            // The launcher holds its lock during this call, so the work waits for the main loop.
            launcher.reconnect(to_main_thread(glib::Priority::DEFAULT_IDLE, move |event| {
                let Some(application) = this.upgrade() else { return };
                match event {
                    LauncherEvent::Moved { base, token } => application.reconnect(&base, &token),
                    LauncherEvent::Quit => application.close_windows(),
                }
            }));
        }
    }

    fn link(&self) -> Rc<ApplicationLink> {
        Rc::new(ApplicationLink(self.this.clone()))
    }

    pub fn reconnect(&self, base: &str, token: &str) {
        set_source_token(token);
        self.base.replace(base.into());
        self.first_load.take();
        for window in self.application.windows() {
            if let Some(board) = window.downcast_ref::<SwitchboardWindow>() {
                board.reconnect(base);
            }
        }
        for window in self.activity_windows() {
            window.base().reconnect(base);
        }
    }

    /// The Messages and Usage windows, shown and hidden, in the order of their first show
    pub fn activity_windows(&self) -> Vec<Rc<dyn Activity>> {
        self.windows.borrow().iter().map(|(_, window)| window.clone()).collect()
    }

    pub fn activity_window(&self, kind: &str) -> Option<Rc<dyn Activity>> {
        self.windows.borrow().iter().find(|(known, _)| *known == kind).map(|(_, window)| window.clone())
    }

    pub fn show_activity(&self, kind: &str, session: Option<&str>, title: Option<&str>) {
        let Some(&(kind, make)) = self.start.activity_windows.iter().find(|(known, _)| *known == kind) else {
            return print_error(format!("ValueError: Unknown activity window: {kind}"));
        };
        let window = self.activity_window(kind).unwrap_or_else(|| {
            let application = self.application.clone().upcast();
            let (base, theme_path) = (self.base.borrow().clone(), self.start.theme_path.clone());
            let mut start = ActivityStart::new(Some(application), self.link(), base, theme_path);
            (self.start.change_activity)(&mut start);
            let window = make(start);
            self.windows.borrow_mut().push((kind, window.clone()));
            window
        });
        window.base().window().present();
        if let Some(session) = session {
            window.show_session(session, title.unwrap_or_default());
        }
    }

    pub fn activate(&self) {
        let opened = self.open_window.take();
        let active = self.application.active_window();
        let is_new_board = active.is_none();
        let window = match active {
            Some(window) => window,
            None => {
                let start = BoardStart {
                    base: self.base.borrow().clone(),
                    theme_path: self.start.theme_path.clone(),
                    layout_path: self.start.layout_path.clone(),
                    dashboard: None,
                    first_load: self.first_load.borrow().clone(),
                    launcher: self.start.launcher.clone(),
                    activity: self.link(),
                    hooks: (self.start.board_hooks)(),
                };
                let Some(window) = SwitchboardWindow::new(&self.application, start) else {
                    // As in 1.26.0, the program stays without a window until a signal or the engine ends it.
                    self.no_window.set(Some(self.application.hold()));
                    return;
                };
                window.upcast()
            }
        };
        window.present();
        if opened == "search" {
            match window.downcast_ref::<SwitchboardWindow>() {
                Some(board) => board.open_search(),
                None => print_error("AttributeError: the active window has no attribute 'open_search'"),
            }
        } else if is_new_board {
            // GTK focuses the search field on show; its cursor blink repaints the window.
            gtk::prelude::GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
        }
        if opened == "messages" || opened == "usage" {
            glib::idle_add_local_once(self.call(move |application| application.show_activity(&opened, None, None)));
        }
    }

    pub fn close_windows(&self) {
        for window in self.application.windows() {
            // The board close destroys the hidden Messages and Usage windows.
            if self.application.windows().contains(&window) {
                window.close();
            }
        }
        self.application.quit();
    }

    /// glibc keeps the memory of a closed Messages or Usage window until a trim; a new close moves the trim.
    fn trim_heap_later(&self) {
        let Some(trim) = self.start.trim_heap else { return };
        let run = self.call(move |application| {
            application.heap_trim.end();
            trim();
        });
        self.heap_trim.stop();
        self.heap_trim.set(glib::timeout_add_seconds_local_once(HEAP_TRIM_SECONDS, run));
    }

    pub fn has_heap_trim(&self) -> bool {
        self.heap_trim.is_set()
    }
}

/// The application for its windows, which must not keep it
struct ApplicationLink(Weak<SwitchboardApplication>);

impl ActivityWindows for ApplicationLink {
    fn show_activity(&self, kind: &str, session: Option<&str>, title: Option<&str>) {
        if let Some(application) = self.0.upgrade() {
            application.show_activity(kind, session, title);
        }
    }

    fn set_palette(&self, colors: Option<&ThemeColors>) -> bool {
        self.0.upgrade().iter().flat_map(|application| application.activity_windows()).all(|window| {
            window.base().set_palette(colors.cloned());
            !window.palette_failed()
        })
    }

    fn destroy_hidden(&self) {
        for window in self.0.upgrade().iter().flat_map(|application| application.activity_windows()) {
            if !window.base().window().get_visible() {
                window.base().window().destroy();
            }
        }
    }
}

impl ActivityApp for ApplicationLink {
    fn has_open_board(&self) -> bool {
        let windows = self.0.upgrade().map_or_else(Vec::new, |application| application.application.windows());
        let mut boards = windows.iter().filter_map(|window| window.downcast_ref::<SwitchboardWindow>());
        boards.any(|board| !board.state().is_closed.get())
    }

    fn trim_heap_later(&self) {
        if let Some(application) = self.0.upgrade() {
            application.trim_heap_later();
        }
    }

    fn forget(&self, kind: &str, window: &adw::Window) {
        if let Some(application) = self.0.upgrade() {
            // The window ends after the borrow.
            let gone = {
                let mut windows = application.windows.borrow_mut();
                let place = windows.iter().position(|(known, item)| *known == kind && item.base().window() == window);
                place.map(|place| windows.remove(place))
            };
            drop(gone);
        }
    }
}
