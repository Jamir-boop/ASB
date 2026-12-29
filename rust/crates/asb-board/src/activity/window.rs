//! Shared base of the Messages and Usage windows:
//! period menu, loading and error pages, live refresh, shortcuts, Escape, palette CSS, and size persistence.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adw::prelude::*;
use asb_core::platform::Platform;
use gtk::{gdk, glib};
use serde_json::Value;

use crate::board::window::{SetIcon, windows_icon};
use crate::logic::activity_css::{activity_window_style, guarded_machine_hue, window_palette};
use crate::logic::activity_text::{ActivityPalette, MACHINE_HUES};
use crate::logic::cards::{APP_ID, text_scale};
use crate::logic::colors::{ThemeColors, luminance};
use crate::logic::layout_file::{WINDOW_SIZES_FILE, WindowSize, read_theme, read_window_sizes, write_window_size};
use crate::logic::py;
use crate::logic::row::{BadReply, Row};
use crate::net::NO_THREAD;
use crate::net::events::{BoardEvent, EventStream, EventTimes};
use crate::net::request::{ACTIVITY_ENGINE_COMMAND, ACTIVITY_NO_ENGINE, Method, Reply, RequestError};
use crate::ui::callback::{Source, guard, print_error, to_main_thread};
use crate::ui::helpers::{c_text, native_colors, set_accessible_label, set_css_class};
use crate::ui::popover::{InactiveTimer, non_autohide_choice};
use crate::ui::requests::request_async;

pub use crate::ui::helpers::remove_children;

static ACTIVITY_SERIAL: AtomicU64 = AtomicU64::new(0);

/// Static window metadata passed to `ActivityWindow::new`.
#[derive(Clone, Copy, Debug)]
pub struct ActivitySpec {
    pub kind: &'static str,
    pub title: &'static str,
    pub route: &'static str,
    pub periods: &'static [(&'static str, &'static str)],
    pub default_period: &'static str,
    pub default_size: (i32, i32),
    pub poll_seconds: u32,
}

/// Application operations called by `ActivityWindow` (`app.rs` in P13 implements this).
pub trait ActivityApp {
    fn has_open_board(&self) -> bool;
    fn trim_heap_later(&self);
    /// Removes `kind` from open activity windows only when it still points to `window`.
    fn forget(&self, kind: &str, window: &adw::Window);
}

/// A widget whose hover cursor Escape clears first.
pub trait EscapeCursor {
    fn has_hover(&self) -> bool;
    fn is_mapped(&self) -> bool;
    fn clear_hover(&self);
}

/// Specialization hooks implemented by `MessagesWindow` (P13) and `UsageWindow` (P15).
pub trait ActivityWindowImpl {
    /// Renders a fresh reply (`data`) with the previous reply (`None` after a period change). An error prints and ends this refresh: a refresh that
    /// waits stays in the queue, as after an exception in 1.26.0.
    fn render(&self, data: &Rc<Row>, previous: Option<&Rc<Row>>) -> Result<(), BadReply>;
    /// Called on HTTP 304 after `nowMs` has moved to the PC clock. An error ends this refresh, as in `render`.
    fn time_changed(&self) -> Result<(), BadReply> {
        Ok(())
    }
    /// Extra CSS rules scoped with `window.css_scope()`, appended to the shared rules.
    fn palette_css(&self, _palette: &ActivityPalette) -> String {
        String::new()
    }
    /// Called at the end of `set_palette` so subclasses restyle child widgets and breakpoints.
    fn on_palette_changed(&self, _palette: &Rc<ActivityPalette>, _has_custom_colors: bool) {}
    /// Widgets whose hover cursor Escape clears before `escape_back` or close.
    fn escape_cursors(&self) -> Vec<Box<dyn EscapeCursor>> {
        Vec::new()
    }
    /// One step back on Escape; returns true if Escape was consumed.
    fn escape_back(&self) -> bool {
        false
    }
    /// Filter for `watch_scroll_edges`: return false to exclude a `ScrolledWindow` (Messages excludes `thread_scroll`).
    fn watch_scroll_window(&self, _scroll: &gtk::ScrolledWindow) -> bool {
        true
    }
    /// Optional icon scaled alongside `error_icon` in `size_status_pages` (Usage: `empty_icon`).
    fn empty_icon(&self) -> Option<gtk::Image> {
        None
    }
    /// Called during `set_period` before clearing data and refreshing.
    fn on_period_changing(&self, _key: &str) {}
    /// Called at the end of `close_to_hidden`, when the window is hidden.
    fn on_close_to_hidden(&self) {}
    /// Called during `finish` before base teardown.
    fn on_finish(&self) {}
    /// True when the current breakpoint is the `"small"` compact status layout.
    fn is_status_compact(&self) -> bool {
        false
    }
}

/// Synchronous fetch hook used only by tests.
pub type SyncFetch = Rc<dyn Fn(&str) -> Result<Row, String>>;

/// Clock returning whole milliseconds since UNIX epoch.
pub type ClockFn = Rc<dyn Fn() -> i64>;

/// Startup parameters for `ActivityWindow::new`.
pub struct ActivityStart {
    pub application: Option<gtk::Application>,
    pub app: Rc<dyn ActivityApp>,
    pub base: String,
    pub theme_path: PathBuf,
    pub fetch: Option<SyncFetch>,
    pub clock: Option<ClockFn>,
    pub event_times: EventTimes,
    pub windows_icon: Option<SetIcon>,
}

impl ActivityStart {
    pub fn new(
        application: Option<gtk::Application>,
        app: Rc<dyn ActivityApp>,
        base: String,
        theme_path: PathBuf,
    ) -> Self {
        Self {
            application,
            app,
            base,
            theme_path,
            fetch: None,
            clock: None,
            event_times: EventTimes::default(),
            windows_icon: windows_icon(Platform::CURRENT),
        }
    }
}

fn system_clock_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// The shared activity window base (`adw::Window` owner + state + controllers).
pub struct ActivityWindow {
    spec: ActivitySpec,
    window: adw::Window,
    app: Rc<dyn ActivityApp>,
    theme_path: PathBuf,
    sizes_path: PathBuf,
    fetch: Option<SyncFetch>,
    clock: ClockFn,
    event_times: EventTimes,
    delegate: RefCell<Weak<dyn ActivityWindowImpl>>,

    scope_class: String,
    css_scope: String,
    css: gtk::CssProvider,
    last_css: RefCell<String>,

    toolbar_view: adw::ToolbarView,
    toolbar: gtk::Box,
    app_mark: gtk::Image,
    period_menu: gtk::DropDown,
    toolbar_start: gtk::Box,
    toolbar_end: gtk::Box,
    stack: gtk::Stack,
    data_page: gtk::Box,
    error_icon: gtk::Image,
    error_title: gtk::Label,
    error_label: gtk::Label,
    error_command: gtk::Label,
    error_command_row: gtk::Box,
    error_reason: gtk::Label,
    error_reason_clamp: adw::Clamp,
    copy_command: gtk::Button,
    retry_button: gtk::Button,
    shortcuts: gtk::ShortcutController,

    base: RefCell<String>,
    period: RefCell<String>,
    data: RefCell<Option<Rc<Row>>>,
    etags: RefCell<HashMap<String, Option<String>>>,
    closed: Cell<bool>,
    loading: Cell<bool>,
    refresh_queued: Cell<bool>,
    poll_seconds: Cell<u32>,

    events: RefCell<Option<EventStream>>,
    poll_timer: Source,
    event_timer: Source,
    copy_command_timer: Source,
    inactive_timer: InactiveTimer,

    escape_released: Cell<bool>,
    thread_closed_at_us: Cell<i64>,

    text_scale: Cell<f64>,
    text_scale_signal: RefCell<Option<glib::SignalHandlerId>>,
    colors: RefCell<Option<ThemeColors>>,
    palette: RefCell<Rc<ActivityPalette>>,

    edge_scrolls: RefCell<Vec<glib::WeakRef<gtk::ScrolledWindow>>>,
    watched_scrolls: RefCell<Vec<glib::WeakRef<gtk::ScrolledWindow>>>,
}

impl ActivityWindow {
    pub fn new(spec: ActivitySpec, start: ActivityStart) -> Rc<Self> {
        let window = adw::Window::builder()
            .title(spec.title)
            .default_width(spec.default_size.0)
            .default_height(spec.default_size.1)
            .build();
        let sizes_path = start.theme_path.with_file_name(WINDOW_SIZES_FILE);
        if let Some((_, saved)) = read_window_sizes(&sizes_path).into_iter().find(|(k, _)| *k == spec.kind) {
            window.set_default_size(saved.width, saved.height);
            if saved.is_maximized {
                window.maximize();
            }
        }
        if let Some(application) = &start.application {
            window.set_application(Some(application));
        }
        window.set_icon_name(Some(APP_ID));
        if let Some(set_icon_fn) = start.windows_icon {
            window.connect_realize(move |win| {
                guard((), || set_icon_fn(win.surface().as_ref()));
            });
        }

        let serial = ACTIVITY_SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
        let scope_class = format!("asb-activity-{serial}");
        let css_scope = format!(".{scope_class}");
        window.add_css_class("asb-activity");
        window.add_css_class(&scope_class);
        let display = WidgetExt::display(&window);
        let theme = gtk::IconTheme::for_display(&display);
        let icons = crate::ui::program_file("assets/icons");
        if !theme.search_path().iter().any(|p| p == &icons) {
            theme.add_search_path(icons);
        }
        let css = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);

        let toolbar_view = adw::ToolbarView::new();
        let toolbar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .margin_start(4)
            .margin_end(4)
            .margin_top(2)
            .margin_bottom(2)
            .build();
        toolbar.add_css_class("asb-activity-toolbar");
        let app_mark = gtk::Image::builder()
            .icon_name(APP_ID)
            .pixel_size(16)
            .valign(gtk::Align::Center)
            .tooltip_text("ASB")
            .build();
        app_mark.set_size_request(20, -1);
        set_accessible_label(&app_mark, "ASB app icon");
        toolbar.append(&app_mark);

        let period_labels: Vec<&str> = spec.periods.iter().map(|(_, text)| *text).collect();
        let default_index = spec.periods.iter().position(|(key, _)| *key == spec.default_period).unwrap_or(0) as u32;
        let period_menu = gtk::DropDown::from_strings(&period_labels);
        period_menu.set_selected(default_index);
        period_menu.set_valign(gtk::Align::Center);
        period_menu.add_css_class("flat");
        period_menu.add_css_class("asb-period-menu");
        period_menu.set_tooltip_text(Some("Period"));
        set_accessible_label(&period_menu, "Period");

        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_factory, obj| {
            guard((), || {
                let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                row.add_css_class("asb-period-item");
                let label = gtk::Label::builder().xalign(0.0).hexpand(true).build();
                let shortcut = gtk::Label::builder().xalign(1.0).build();
                shortcut.add_css_class("asb-dim");
                shortcut.add_css_class("asb-period-shortcut");
                let check =
                    gtk::Image::builder().icon_name("object-select-symbolic").pixel_size(16).width_request(16).build();
                row.append(&label);
                row.append(&shortcut);
                row.append(&check);
                item.set_child(Some(&row));
                let weak_check = check.downgrade();
                item.connect_selected_notify(move |item| {
                    guard((), || {
                        if let Some(check) = weak_check.upgrade() {
                            check.set_opacity(if item.is_selected() { 1.0 } else { 0.0 });
                        }
                    });
                });
            });
        });
        let weak_menu = period_menu.downgrade();
        factory.connect_bind(move |_factory, obj| {
            guard((), || {
                let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
                let Some(row) = item.child().and_downcast::<gtk::Box>() else { return };
                let Some(label) = row.first_child().and_downcast::<gtk::Label>() else { return };
                let Some(shortcut) = label.next_sibling().and_downcast::<gtk::Label>() else { return };
                let Some(check) = shortcut.next_sibling().and_downcast::<gtk::Image>() else { return };
                if let Some(text) = item.item().and_downcast::<gtk::StringObject>() {
                    label.set_label(&text.string());
                }
                let pos = item.position();
                shortcut.set_label(&format!("Ctrl+{}", pos + 1));
                let selected = weak_menu.upgrade().is_some_and(|menu| menu.selected() == pos);
                check.set_opacity(if selected { 1.0 } else { 0.0 });
            });
        });
        period_menu.set_list_factory(Some(&factory));
        non_autohide_choice(&window, &period_menu);
        // The menu popover has no padding over its contents and opens 6 px lower in its place.
        let mut child = period_menu.first_child();
        while let Some(widget) = child {
            if let Some(popover) = widget.downcast_ref::<gtk::Popover>() {
                popover.set_offset(0, 6);
                break;
            }
            child = widget.next_sibling();
        }
        toolbar.append(&period_menu);

        let toolbar_start = gtk::Box::builder().spacing(4).valign(gtk::Align::Center).build();
        toolbar.append(&toolbar_start);
        toolbar.append(&gtk::Box::builder().hexpand(true).build());
        let toolbar_end = gtk::Box::builder().spacing(4).valign(gtk::Align::Center).build();
        toolbar.append(&toolbar_end);
        let window_controls =
            gtk::WindowControls::builder().side(gtk::PackType::End).decoration_layout(":close").build();
        toolbar.append(&window_controls);
        let window_handle = gtk::WindowHandle::builder().child(&toolbar).build();
        toolbar_view.add_top_bar(&window_handle);

        let stack =
            gtk::Stack::builder().transition_type(gtk::StackTransitionType::None).hexpand(true).vexpand(true).build();
        let spinner =
            gtk::Spinner::builder().spinning(true).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
        stack.add_named(&spinner, Some("loading"));

        let error_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let error_icon = gtk::Image::builder().icon_name("computer-fail-symbolic").pixel_size(128).build();
        error_icon.add_css_class("asb-dim");
        error_box.append(&error_icon);
        let error_title = gtk::Label::builder()
            .label(format!("Cannot load {}", spec.title.to_lowercase()))
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        error_title.add_css_class("asb-error-title");
        error_box.append(&error_title);
        let error_label = gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).build();
        error_label.add_css_class("asb-dim");
        error_label.add_css_class("asb-error-text");
        error_box.append(&adw::Clamp::builder().maximum_size(360).child(&error_label).build());

        let error_command = gtk::Label::builder()
            .label(ACTIVITY_ENGINE_COMMAND)
            .selectable(true)
            .halign(gtk::Align::Center)
            .visible(false)
            .build();
        error_command.add_css_class("asb-error-command");
        let error_command_row = gtk::Box::builder().spacing(4).halign(gtk::Align::Center).visible(false).build();
        error_command_row.append(&error_command);
        let copy_command = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text("Copy command")
            .valign(gtk::Align::Center)
            .build();
        copy_command.add_css_class("flat");
        set_accessible_label(&copy_command, "Copy command");
        error_command_row.append(&copy_command);
        error_box.append(&error_command_row);

        let error_reason = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .selectable(true)
            .visible(false)
            .build();
        error_reason.add_css_class("asb-dim");
        error_reason.add_css_class("asb-error-reason");
        let error_reason_clamp = adw::Clamp::builder().maximum_size(360).child(&error_reason).visible(false).build();
        error_box.append(&error_reason_clamp);

        let retry_button = gtk::Button::builder().label("Try again").halign(gtk::Align::Center).build();
        retry_button.add_css_class("suggested-action");
        retry_button.add_css_class("pill");
        error_box.append(&retry_button);
        stack.add_named(&error_box, Some("error"));

        let data_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        stack.add_named(&data_page, Some("data"));
        stack.set_visible_child_name("loading");
        toolbar_view.set_content(Some(&stack));
        window.set_content(Some(&toolbar_view));

        let shortcuts = gtk::ShortcutController::new();
        let initial_scale = text_scale(window.settings().gtk_xft_dpi());
        let initial_palette = Rc::new(window_palette(&native_colors(&window), false));
        let clock = start.clock.unwrap_or_else(|| Rc::new(system_clock_ms));
        let has_fetch = start.fetch.is_some();

        let this = Rc::new(Self {
            spec,
            window,
            app: start.app,
            theme_path: start.theme_path,
            sizes_path,
            fetch: start.fetch,
            clock,
            event_times: start.event_times,
            delegate: RefCell::new(Weak::<NoDelegate>::new()),
            scope_class,
            css_scope,
            css,
            last_css: RefCell::new(String::new()),
            toolbar_view,
            toolbar,
            app_mark,
            period_menu,
            toolbar_start,
            toolbar_end,
            stack,
            data_page,
            error_icon,
            error_title,
            error_label,
            error_command,
            error_command_row,
            error_reason,
            error_reason_clamp,
            copy_command,
            retry_button,
            shortcuts,
            base: RefCell::new(start.base),
            period: RefCell::new(spec.default_period.into()),
            data: RefCell::new(None),
            etags: RefCell::new(HashMap::new()),
            closed: Cell::new(false),
            loading: Cell::new(false),
            refresh_queued: Cell::new(false),
            poll_seconds: Cell::new(spec.poll_seconds),
            events: RefCell::new(None),
            poll_timer: Source::default(),
            event_timer: Source::default(),
            copy_command_timer: Source::default(),
            inactive_timer: InactiveTimer::default(),
            escape_released: Cell::new(true),
            thread_closed_at_us: Cell::new(i64::MIN / 2),
            text_scale: Cell::new(initial_scale),
            text_scale_signal: RefCell::new(None),
            colors: RefCell::new(None),
            palette: RefCell::new(initial_palette),
            edge_scrolls: RefCell::new(Vec::new()),
            watched_scrolls: RefCell::new(Vec::new()),
        });

        this.connect_signals(has_fetch);
        let saved = read_theme(&this.theme_path).ok().flatten();
        this.set_palette(saved);
        this
    }

    fn connect_signals(self: &Rc<Self>, has_fetch: bool) {
        let weak = Rc::downgrade(self);
        self.period_menu.connect_selected_notify(move |menu| {
            guard((), || {
                let Some(this) = weak.upgrade() else { return };
                let Some((key, _)) = this.spec.periods.get(menu.selected() as usize) else { return };
                if *key != *this.period.borrow()
                    && let Err(error) = this.set_period(key)
                {
                    print_error(error);
                }
            });
        });

        let weak = Rc::downgrade(self);
        self.copy_command.connect_clicked(move |_| {
            guard((), || {
                if let Some(this) = weak.upgrade() {
                    this.copy_engine_command();
                }
            });
        });

        let weak = Rc::downgrade(self);
        self.retry_button.connect_clicked(move |_| {
            guard((), || {
                if let Some(this) = weak.upgrade() {
                    this.refresh();
                }
            });
        });

        // Ctrl+W always closes the window, even while an entry has focus.
        let weak = Rc::downgrade(self);
        let close_action = gtk::CallbackAction::new(move |_widget, _| {
            guard(glib::Propagation::Stop, || {
                if let Some(this) = weak.upgrade() {
                    this.window.close();
                }
                glib::Propagation::Stop
            })
        });
        if let Some(trigger) = gtk::ShortcutTrigger::parse_string("<Control>w") {
            self.shortcuts.add_shortcut(gtk::Shortcut::new(Some(trigger), Some(close_action)));
        }

        // Ctrl+1..Ctrl+N choose the periods in menu order.
        for (index, &(key, _)) in self.spec.periods.iter().enumerate() {
            let weak = Rc::downgrade(self);
            self.add_window_shortcut(
                &format!("<Control>{}", index + 1),
                move || {
                    if let Some(this) = weak.upgrade()
                        && key != *this.period.borrow()
                        && let Err(error) = this.set_period(key)
                    {
                        print_error(error);
                    }
                },
                None,
            );
        }
        self.window.add_controller(self.shortcuts.clone());

        let weak = Rc::downgrade(self);
        self.window.connect_current_breakpoint_notify(move |_| {
            guard((), || {
                if let Some(this) = weak.upgrade() {
                    this.size_status_pages();
                }
            });
        });

        let releases = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let weak = Rc::downgrade(self);
        releases.connect_key_released(move |_ctrl, keyval, _code, _state| {
            guard((), || {
                if let Some(this) = weak.upgrade() {
                    this.escape_key_released(keyval);
                }
            });
        });
        self.window.add_controller(releases);

        // map handlers run in exact order: on_map (when no sync fetch), then watch_scroll_edges.
        if !has_fetch {
            let weak = Rc::downgrade(self);
            self.window.connect_map(move |_| {
                guard((), || {
                    if let Some(this) = weak.upgrade() {
                        this.on_map();
                    }
                });
            });
        }

        let weak = Rc::downgrade(self);
        self.window.connect_unmap(move |_| {
            guard((), || {
                if let Some(this) = weak.upgrade() {
                    this.stop_live();
                }
            });
        });

        let weak = Rc::downgrade(self);
        self.window.connect_close_request(move |_| {
            guard(glib::Propagation::Proceed, || match weak.upgrade() {
                Some(this) => this.on_close(),
                None => glib::Propagation::Proceed,
            })
        });

        let weak = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |_| {
            guard((), || {
                if let Some(this) = weak.upgrade() {
                    this.active_changed();
                }
            });
        });

        let weak = Rc::downgrade(self);
        self.window.connect_map(move |_| {
            guard((), || {
                if let Some(this) = weak.upgrade() {
                    this.watch_scroll_edges();
                }
            });
        });

        let weak = Rc::downgrade(self);
        let sig = self.window.settings().connect_gtk_xft_dpi_notify(move |_| {
            guard((), || {
                if let Some(this) = weak.upgrade() {
                    this.text_scale_changed();
                }
            });
        });
        self.text_scale_signal.replace(Some(sig));
    }

    pub fn set_delegate(&self, delegate: Weak<dyn ActivityWindowImpl>) {
        self.delegate.replace(delegate);
    }

    fn delegate(&self) -> Option<Rc<dyn ActivityWindowImpl>> {
        self.delegate.borrow().upgrade()
    }

    /// Re-applies the current palette after a subclass attaches its delegate and builds its widgets.
    pub fn apply_current_palette(&self) {
        let colors = self.colors.borrow().clone();
        self.set_palette(colors);
    }

    pub fn add_window_shortcut(
        &self,
        trigger: &str,
        callback: impl Fn() + 'static,
        sensitive: Option<Box<dyn Fn() -> bool>>,
    ) {
        let weak_win = self.window.downgrade();
        let action = gtk::CallbackAction::new(move |_widget, _| {
            guard(glib::Propagation::Proceed, || {
                let Some(win) = weak_win.upgrade() else { return glib::Propagation::Proceed };
                let focused = gtk::prelude::GtkWindowExt::focus(&win);
                if focused.is_some_and(|w| w.is::<gtk::Editable>()) || sensitive.as_ref().is_some_and(|f| !f()) {
                    return glib::Propagation::Proceed;
                }
                callback();
                glib::Propagation::Stop
            })
        });
        if let Some(trigger) = gtk::ShortcutTrigger::parse_string(trigger) {
            self.shortcuts.add_shortcut(gtk::Shortcut::new(Some(trigger), Some(action)));
        }
    }

    pub fn window(&self) -> &adw::Window {
        &self.window
    }

    pub fn toolbar_view(&self) -> &adw::ToolbarView {
        &self.toolbar_view
    }

    pub fn toolbar(&self) -> &gtk::Box {
        &self.toolbar
    }

    pub fn toolbar_start(&self) -> &gtk::Box {
        &self.toolbar_start
    }

    pub fn toolbar_end(&self) -> &gtk::Box {
        &self.toolbar_end
    }

    pub fn app_mark(&self) -> &gtk::Image {
        &self.app_mark
    }

    pub fn period_menu(&self) -> &gtk::DropDown {
        &self.period_menu
    }

    pub fn stack(&self) -> &gtk::Stack {
        &self.stack
    }

    pub fn data_page(&self) -> &gtk::Box {
        &self.data_page
    }

    pub fn error_icon(&self) -> &gtk::Image {
        &self.error_icon
    }

    pub fn error_title(&self) -> &gtk::Label {
        &self.error_title
    }

    pub fn error_label(&self) -> &gtk::Label {
        &self.error_label
    }

    pub fn error_command(&self) -> &gtk::Label {
        &self.error_command
    }

    pub fn error_command_row(&self) -> &gtk::Box {
        &self.error_command_row
    }

    pub fn error_reason(&self) -> &gtk::Label {
        &self.error_reason
    }

    pub fn error_reason_clamp(&self) -> &adw::Clamp {
        &self.error_reason_clamp
    }

    pub fn copy_command(&self) -> &gtk::Button {
        &self.copy_command
    }

    pub fn retry_button(&self) -> &gtk::Button {
        &self.retry_button
    }

    pub fn shortcuts(&self) -> &gtk::ShortcutController {
        &self.shortcuts
    }

    pub fn kind(&self) -> &'static str {
        self.spec.kind
    }

    pub fn periods(&self) -> &'static [(&'static str, &'static str)] {
        self.spec.periods
    }

    pub fn base(&self) -> String {
        self.base.borrow().clone()
    }

    pub fn period(&self) -> String {
        self.period.borrow().clone()
    }

    pub fn data(&self) -> Option<Rc<Row>> {
        self.data.borrow().clone()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.get()
    }

    pub fn has_events(&self) -> bool {
        self.events.borrow().is_some()
    }

    pub fn has_poll_timer(&self) -> bool {
        self.poll_timer.is_set()
    }

    pub fn text_scale(&self) -> f64 {
        self.text_scale.get()
    }

    pub fn palette(&self) -> Rc<ActivityPalette> {
        self.palette.borrow().clone()
    }

    pub fn colors(&self) -> Option<ThemeColors> {
        self.colors.borrow().clone()
    }

    pub fn has_custom_colors(&self) -> bool {
        self.colors.borrow().is_some()
    }

    pub fn scope_class(&self) -> &str {
        &self.scope_class
    }

    pub fn css_scope(&self) -> &str {
        &self.css_scope
    }

    pub fn css_text(&self) -> String {
        self.last_css.borrow().clone()
    }

    pub fn css_provider(&self) -> &gtk::CssProvider {
        &self.css
    }

    pub fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    pub fn sync_fetch(&self) -> Option<SyncFetch> {
        self.fetch.clone()
    }

    pub fn set_thread_closed_now(&self) {
        self.thread_closed_at_us.set(glib::monotonic_time());
    }

    pub fn set_thread_closed_at_us(&self, us: i64) {
        self.thread_closed_at_us.set(us);
    }

    pub fn thread_closed_at_us(&self) -> i64 {
        self.thread_closed_at_us.get()
    }

    pub fn status_compact(&self) -> bool {
        self.delegate().is_some_and(|d| d.is_status_compact())
    }

    pub fn size_status_pages(&self) {
        let compact = self.status_compact();
        set_css_class(&self.window, "asb-status-compact", compact);
        let px = py::round_half_even((if compact { 96.0 } else { 128.0 }) * self.text_scale.get()) as i32;
        self.error_icon.set_pixel_size(px);
        if let Some(icon) = self.delegate().and_then(|d| d.empty_icon()) {
            icon.set_pixel_size(px);
        }
    }

    pub fn escape_key_released(&self, keyval: gdk::Key) {
        if keyval == gdk::Key::Escape {
            self.escape_released.set(true);
        }
    }

    pub fn escape_pressed(&self) -> bool {
        let fresh = self.escape_released.replace(false);
        if let Some(delegate) = self.delegate() {
            for cursor in delegate.escape_cursors() {
                if cursor.has_hover() && cursor.is_mapped() {
                    cursor.clear_hover();
                    return true;
                }
            }
            if delegate.escape_back() {
                return true;
            }
        }
        if fresh && glib::monotonic_time().saturating_sub(self.thread_closed_at_us.get()) >= 400_000 {
            self.window.close();
        }
        true
    }

    pub fn copy_engine_command(self: &Rc<Self>) {
        self.window.clipboard().set_text(ACTIVITY_ENGINE_COMMAND);
        self.copy_command.set_tooltip_text(Some("Copied"));
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(2000), move || {
            guard((), || {
                if let Some(this) = weak.upgrade() {
                    this.copy_command_timer.end();
                    this.copy_command.set_tooltip_text(Some("Copy command"));
                }
            });
        });
        self.copy_command_timer.set(id);
    }

    pub fn watch_scroll_edges(self: &Rc<Self>) {
        let mut found: Vec<glib::WeakRef<gtk::ScrolledWindow>> = Vec::new();
        let delegate = self.delegate();
        fn visit(
            widget: &gtk::Widget,
            delegate: Option<&Rc<dyn ActivityWindowImpl>>,
            found: &mut Vec<glib::WeakRef<gtk::ScrolledWindow>>,
            this: &Rc<ActivityWindow>,
        ) {
            if let Some(scroll) = widget.downcast_ref::<gtk::ScrolledWindow>()
                && delegate.is_none_or(|d| d.watch_scroll_window(scroll))
            {
                found.push(scroll.downgrade());
                this.watch_one_scroll(scroll);
            }
            let mut child = widget.first_child();
            while let Some(next) = child {
                visit(&next, delegate, found, this);
                child = next.next_sibling();
            }
        }
        visit(self.stack.upcast_ref(), delegate.as_ref(), &mut found, self);
        self.edge_scrolls.replace(found);
        self.update_scroll_edge();
    }

    fn watch_one_scroll(self: &Rc<Self>, scroll: &gtk::ScrolledWindow) {
        let mut watched = self.watched_scrolls.borrow_mut();
        watched.retain(|w| w.upgrade().is_some());
        if watched.iter().any(|w| w.upgrade().as_ref() == Some(scroll)) {
            return;
        }
        watched.push(scroll.downgrade());
        drop(watched);

        let weak1 = Rc::downgrade(self);
        scroll.vadjustment().connect_value_changed(move |_| {
            guard((), || {
                if let Some(this) = weak1.upgrade() {
                    this.update_scroll_edge();
                }
            });
        });
        let weak2 = Rc::downgrade(self);
        scroll.connect_map(move |_| {
            guard((), || {
                if let Some(this) = weak2.upgrade() {
                    this.update_scroll_edge();
                }
            });
        });
        let weak3 = Rc::downgrade(self);
        scroll.connect_unmap(move |_| {
            guard((), || {
                if let Some(this) = weak3.upgrade() {
                    this.update_scroll_edge();
                }
            });
        });
    }

    pub fn update_scroll_edge(&self) {
        let dark = luminance(&self.palette.borrow().win) < 0.01;
        let scrolled = self
            .edge_scrolls
            .borrow()
            .iter()
            .filter_map(glib::WeakRef::upgrade)
            .any(|scroll| scroll.is_mapped() && scroll.vadjustment().value() > 0.0);
        set_css_class(&self.window, "asb-scroll-edge", dark && scrolled);
    }

    fn active_changed(self: &Rc<Self>) {
        if !self.window.is_active() {
            let weak = Rc::downgrade(self);
            self.inactive_timer.close_popovers_when_inactive(&self.window, move || {
                if let Some(this) = weak.upgrade()
                    && !this.closed.get()
                {
                    for popover in mapped_popovers(&this.window) {
                        popover.popdown();
                    }
                }
            });
        }
    }

    pub fn set_period(self: &Rc<Self>, key: &str) -> Result<(), String> {
        let Some(index) = self.spec.periods.iter().position(|(k, _)| *k == key) else {
            return Err(format!("Unknown period: {key}"));
        };
        if let Some(delegate) = self.delegate() {
            delegate.on_period_changing(key);
        }
        self.period.replace(key.into());
        self.period_menu.set_selected(index as u32);
        self.data.replace(None);
        self.stack.set_visible_child_name("loading");
        self.refresh();
        Ok(())
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.closed.get() {
            return;
        }
        if self.loading.get() {
            self.refresh_queued.set(true);
            return;
        }
        self.loading.set(true);
        let period = self.period.borrow().clone();
        let base = self.base.borrow().clone();
        let route = format!("{}?period={period}", self.spec.route);
        let etag = if self.data.borrow().is_some() { self.etags.borrow().get(&route).cloned().flatten() } else { None };

        if let Some(fetch) = self.fetch.clone() {
            let outcome = match fetch(&route) {
                Ok(data) => Ok(Reply::Data(data)),
                Err(text) => Err(RequestError { text }),
            };
            self.finish_refresh(&period, &base, &route, outcome, None, true);
            return;
        }

        let weak = Rc::downgrade(self);
        let period_done = period.clone();
        let base_done = base.clone();
        let route_done = route.clone();
        let started =
            request_async(base, route, Method::GET, None, etag, glib::Priority::DEFAULT, move |outcome, new_etag| {
                if let Some(this) = weak.upgrade() {
                    this.finish_refresh(&period_done, &base_done, &route_done, outcome, new_etag, false);
                }
            });
        if started.is_err() {
            self.loading.set(false);
            print_error(format!("RuntimeError: {NO_THREAD}"));
        }
    }

    fn finish_refresh(
        self: &Rc<Self>,
        period: &str,
        base: &str,
        route: &str,
        outcome: Result<Reply, RequestError>,
        new_etag: Option<String>,
        is_sync_fetch: bool,
    ) {
        self.loading.set(false);
        if self.closed.get() {
            return;
        }
        if period != *self.period.borrow() || base != *self.base.borrow() {
            // The period or the engine changed while the read ran: read again.
            self.refresh_queued.set(false);
            self.refresh();
            return;
        }
        match outcome {
            Err(failure) => {
                self.etags.borrow_mut().remove(route);
                if self.data.borrow().is_none() {
                    let prefix = format!("{ACTIVITY_NO_ENGINE}\n");
                    let (text, reason) = match failure.text.strip_prefix(&prefix) {
                        Some(rest) => (ACTIVITY_NO_ENGINE, rest),
                        None => (failure.text.as_str(), ""),
                    };
                    self.error_label.set_label(c_text(text));
                    let is_no_engine = text == ACTIVITY_NO_ENGINE;
                    self.error_command.set_visible(is_no_engine);
                    self.error_command_row.set_visible(is_no_engine);
                    self.error_reason.set_label(c_text(reason));
                    self.error_reason.set_visible(!reason.is_empty());
                    self.error_reason_clamp.set_visible(!reason.is_empty());
                    self.stack.set_visible_child_name("error");
                }
            }
            Ok(Reply::NotModified) if !is_sync_fetch => {
                let now = (self.clock)();
                let has_data = self.data.borrow_mut().as_mut().map(|data| {
                    Rc::make_mut(data).insert("nowMs".into(), Value::from(now));
                });
                if has_data.is_none() {
                    // The period changed and changed back during this read. As in 1.26.0, the queued refresh waits for the next poll or event.
                    print_error("TypeError: 'NoneType' object does not support item assignment");
                    return;
                }
                if let Some(delegate) = self.delegate()
                    && let Err(error) = delegate.time_changed()
                {
                    print_error(error);
                    return;
                }
            }
            Ok(Reply::Data(data)) => {
                self.etags.borrow_mut().insert(route.into(), new_etag);
                let data = Rc::new(data);
                let previous = self.data.replace(Some(data.clone()));
                self.stack.set_visible_child_name("data");
                if let Some(delegate) = self.delegate()
                    && let Err(error) = delegate.render(&data, previous.as_ref())
                {
                    print_error(error);
                    return;
                }
            }
            Ok(Reply::NotModified) => {}
        }
        if self.refresh_queued.replace(false) {
            self.refresh();
        }
    }

    fn on_map(self: &Rc<Self>) {
        self.start_live();
        self.refresh();
    }

    pub fn start_live(self: &Rc<Self>) {
        if self.closed.get() {
            return;
        }
        if self.events.borrow().is_none() {
            self.start_event_stream();
        }
        if !self.poll_timer.is_set() {
            self.start_poll_timer();
        }
    }

    fn start_event_stream(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let deliver = to_main_thread(glib::Priority::DEFAULT_IDLE, move |event: BoardEvent| {
            if event == BoardEvent::Dashboard
                && let Some(this) = weak.upgrade()
            {
                this.on_dashboard_event();
            }
        });
        let base = self.base.borrow().clone();
        match EventStream::start_with(&base, None, self.event_times, deliver) {
            Ok(stream) => {
                self.events.replace(Some(stream));
            }
            Err(_) => print_error(format!("RuntimeError: {NO_THREAD}")),
        }
    }

    fn start_poll_timer(self: &Rc<Self>) {
        let seconds = self.poll_seconds.get();
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_seconds_local(seconds, move || {
            let outcome = guard(None, || {
                let Some(this) = weak.upgrade() else { return Some(glib::ControlFlow::Break) };
                if this.closed.get() {
                    this.poll_timer.end();
                    return Some(glib::ControlFlow::Break);
                }
                this.refresh();
                Some(glib::ControlFlow::Continue)
            });
            match outcome {
                Some(flow) => flow,
                None => {
                    if let Some(this) = weak.upgrade() {
                        this.poll_timer.end();
                    }
                    glib::ControlFlow::Break
                }
            }
        });
        self.poll_timer.set(id);
    }

    /// Changes the poll interval (used by `UsageWindow` for 2 s fast polling while scanning).
    pub fn set_poll_seconds(self: &Rc<Self>, seconds: u32) {
        if seconds == self.poll_seconds.get() {
            return;
        }
        self.poll_seconds.set(seconds);
        if self.poll_timer.is_set() {
            self.poll_timer.stop();
            self.start_poll_timer();
        }
    }

    pub fn stop_live(&self) {
        if let Some(stream) = self.events.take() {
            stream.stop();
        }
        self.poll_timer.stop();
        self.event_timer.stop();
    }

    pub fn on_dashboard_event(self: &Rc<Self>) {
        if !self.event_timer.is_set() && !self.closed.get() {
            let weak = Rc::downgrade(self);
            let id = glib::timeout_add_local_once(Duration::from_millis(1000), move || {
                guard((), || {
                    if let Some(this) = weak.upgrade() {
                        this.event_timer.end();
                        this.refresh();
                    }
                });
            });
            self.event_timer.set(id);
        }
    }

    pub fn reconnect(self: &Rc<Self>, base: &str) {
        if self.closed.get() {
            return;
        }
        let streaming = self.events.borrow().is_some();
        if let Some(stream) = self.events.take() {
            stream.stop();
        }
        self.base.replace(base.into());
        self.etags.borrow_mut().clear();
        if streaming && self.window.is_mapped() {
            self.start_event_stream();
        }
        self.refresh();
    }

    pub fn set_palette(&self, colors: Option<ThemeColors>) {
        let is_custom = colors.is_some();
        let source = colors.clone().unwrap_or_else(|| native_colors(&self.window));
        self.colors.replace(colors);
        set_css_class(&self.window, "asb-custom", is_custom);
        let palette = Rc::new(window_palette(&source, is_custom));
        self.palette.replace(palette.clone());
        self.size_status_pages();

        let extra_css = self.delegate().map_or_else(String::new, |d| d.palette_css(&palette));
        let style = activity_window_style(&source, is_custom, &self.css_scope, self.text_scale.get(), &extra_css);
        self.app_mark.set_pixel_size(style.icon_px);
        self.app_mark.set_size_request(style.icon_px + 4, -1);
        self.toolbar.set_spacing(style.toolbar_spacing);
        self.css.load_from_string(&style.css);
        self.last_css.replace(style.css);
        self.update_scroll_edge();
        self.window.queue_draw();

        if let Some(delegate) = self.delegate() {
            delegate.on_palette_changed(&palette, is_custom);
        }
    }

    fn text_scale_changed(&self) {
        self.text_scale.set(text_scale(self.window.settings().gtk_xft_dpi()));
        self.apply_current_palette();
    }

    pub fn machine_hue(&self, index: usize) -> String {
        guarded_machine_hue(&self.palette.borrow(), index)
    }

    /// The 7 px machine dot: filled in the machine hue, or a 1.5 px ring when offline.
    pub fn hue_dot(index: usize, offline: bool) -> gtk::Box {
        let dot = gtk::Box::builder()
            .width_request(7)
            .height_request(7)
            .valign(gtk::Align::Center)
            .halign(gtk::Align::Center)
            .build();
        dot.add_css_class("asb-activity-dot");
        dot.add_css_class(&format!("asb-activity-hue-{}", index % MACHINE_HUES.len()));
        if offline {
            dot.add_css_class("asb-activity-hollow");
        }
        dot
    }

    fn on_close(&self) -> glib::Propagation {
        if self.closed.get() {
            return glib::Propagation::Proceed;
        }
        if !self.app.has_open_board() {
            self.finish();
            return glib::Propagation::Proceed;
        }
        self.save_size();
        self.close_to_hidden();
        glib::Propagation::Stop
    }

    pub fn close_to_hidden(&self) {
        self.stop_live();
        // A hidden window gets no key release: the first Escape after the next open is a new press.
        self.escape_released.set(true);
        self.window.set_visible(false);
        self.app.trim_heap_later();
        if let Some(delegate) = self.delegate() {
            delegate.on_close_to_hidden();
        }
    }

    pub fn save_size(&self) {
        let (width, height) = self.window.default_size();
        let size = WindowSize { width, height, is_maximized: self.window.is_maximized() };
        let _ = write_window_size(&self.sizes_path, self.spec.kind, size);
    }

    pub fn finish(&self) -> bool {
        if self.closed.replace(true) {
            return false;
        }
        if let Some(delegate) = self.delegate() {
            delegate.on_finish();
        }
        self.copy_command_timer.stop();
        self.stop_live();
        self.save_size();
        self.app.forget(self.spec.kind, &self.window);
        if let Some(sig) = self.text_scale_signal.take() {
            self.window.settings().disconnect(sig);
        }
        gtk::style_context_remove_provider_for_display(&WidgetExt::display(&self.window), &self.css);
        false
    }
}

struct NoDelegate;
impl ActivityWindowImpl for NoDelegate {
    fn render(&self, _data: &Rc<Row>, _previous: Option<&Rc<Row>>) -> Result<(), BadReply> {
        Ok(())
    }
}

/// The mapped popovers under `widget`, at every depth.
pub fn mapped_popovers(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Popover> {
    fn collect(widget: &gtk::Widget, out: &mut Vec<gtk::Popover>) {
        let mut child = widget.first_child();
        while let Some(next) = child {
            if let Some(popover) = next.downcast_ref::<gtk::Popover>()
                && popover.is_mapped()
            {
                out.push(popover.clone());
            }
            collect(&next, out);
            child = next.next_sibling();
        }
    }
    let mut out = Vec::new();
    collect(widget.upcast_ref(), &mut out);
    out
}
