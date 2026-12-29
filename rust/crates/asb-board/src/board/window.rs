//! The main window of the board: its state, its widgets, and what the widgets of the cards read from it.

use std::cell::{Cell, OnceCell, RefCell};
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use adw::subclass::prelude::*;
use asb_core::memory_trim::system_trim;
use asb_core::platform::Platform;
use gtk::{gdk, gio, glib};

use super::actions::Actions;
use super::copy::Copy;
use super::events::FirstReply;
use super::filters::Filters;
use super::geometry::Geometry;
use super::hold::OrderHold;
use super::inbox::{Inbox, InboxWidgets};
use super::keys::Keys;
use super::open::Opening;
use super::palette::{Palette, Style};
use super::preferences_pages::Pages;
use super::render::Cards;
use super::scroll::Scrolling;
use super::state::{Messages, Notice, Refresh, Report};
use crate::activity::ActivityWindows;
use crate::chat::view::RemoteChat;
use crate::logic::cards::motion::{ColumnMoves, column_moves};
use crate::logic::cards::start::play_board_sound;
use crate::logic::chat_pane::ChatMemory;
use crate::logic::colors::ThemeColors;
use crate::logic::layout_file::BoardLayout;
use crate::logic::pets::{PETS, Pets};
use crate::logic::row::Row;
use crate::net::events::{EventStream, EventTimes};
use crate::net::launcher::LauncherStart;
use crate::prefs::window::PreferencesWindow;
use crate::ui::callback::{guard, print_error};
use crate::ui::columns::{ColumnScroll, SessionColumn};
use crate::ui::host::{BoardHost, Owner};
use crate::ui::icons::set_windows_icon;
use crate::ui::pets::PetStage;
use crate::ui::strip::SessionStrip;
use crate::ui::{on_any_popover, program_file};

/// The start that a launcher gives: it has the address of the engine, asks for the first list, and follows an engine that moves.
pub type Launcher = Arc<LauncherStart<FirstReply>>;

/// What the application gives to a new window.
pub struct BoardStart {
    /// The address of the engine
    pub base: String,
    pub theme_path: PathBuf,
    pub layout_path: PathBuf,
    /// A list that is there already
    pub dashboard: Option<Row>,
    /// The launcher whose first list this window takes. `None` after a reconnect.
    pub first_load: Option<Launcher>,
    /// The launcher that hears of a lost and of a found engine.
    pub launcher: Option<Launcher>,
    pub activity: Rc<dyn ActivityWindows>,
    pub hooks: BoardHooks,
}

/// The times and the calls of the system. Only tests change them.
pub struct BoardHooks {
    /// The begin of the program, for the time of the first cards
    pub program_start: Instant,
    /// The time that a notice of the providers shows
    pub notice: Duration,
    /// The wait from a list to the trim of the memory
    pub heap_trim: Duration,
    pub events: EventTimes,
    /// Gives free memory back to the system. `None` on a system that cannot.
    pub trim_heap: Option<Rc<dyn Fn()>>,
    /// Plays a sound file of the engine.
    pub play_sound: Rc<dyn Fn(&str)>,
    /// Gives the window its icon when it has a surface. `None` on a system other than Windows.
    pub windows_icon: Option<SetIcon>,
    /// `ASB_SNAPSHOT`: the file for the image of the window
    pub snapshot: Option<PathBuf>,
    /// The changes that give a column its cards
    pub column_moves: fn(&[gtk::Widget], &[gtk::Widget]) -> ColumnMoves<gtk::Widget>,
}

impl Default for BoardHooks {
    fn default() -> Self {
        let trim_heap = system_trim().map(|trim| Rc::new(trim) as Rc<dyn Fn()>);
        let snapshot = std::env::var_os("ASB_SNAPSHOT").filter(|path| !path.is_empty()).map(PathBuf::from);
        Self {
            program_start: Instant::now(),
            notice: Duration::from_secs(5),
            heap_trim: Duration::from_secs(60),
            events: EventTimes::default(),
            trim_heap,
            play_sound: Rc::new(play_sound),
            windows_icon: windows_icon(Platform::CURRENT),
            snapshot,
            column_moves,
        }
    }
}

pub type SetIcon = Rc<dyn Fn(Option<&gdk::Surface>)>;

/// Only Windows needs the call: the other systems take the icon from the icon theme.
pub fn windows_icon(platform: Platform) -> Option<SetIcon> {
    (platform == Platform::Windows).then(|| Rc::new(set_windows_icon) as SetIcon)
}

fn play_sound(file: &str) {
    #[cfg(windows)]
    use crate::logic::cards::start::play_windows_sound;
    #[cfg(not(windows))]
    let play_windows_sound = |_: &std::path::Path, _: u32| Ok(());
    play_board_sound(file, &program_file(""), Platform::CURRENT, play_windows_sound, &mut std::io::stderr());
}

/// The state of the window. The files of the methods have the types of the groups.
pub struct BoardState {
    pub is_closed: Cell<bool>,
    pub base: RefCell<String>,
    /// Counts the changes of the engine address: an answer from an older engine does not count.
    pub engine_generation: Cell<u64>,
    /// The saved options
    pub layout: RefCell<BoardLayout>,
    pub(super) events: RefCell<Option<EventStream>>,
    pub refresh: Refresh,
    pub report: Report,
    pub palette: Palette,
    pub notice: Notice,
    pub messages: Messages,
    pub inbox: Inbox,
    pub filters: Filters,
    pub geometry: Geometry,
    pub scrolling: Scrolling,
    pub hold: OrderHold,
    pub keys: Keys,
    pub cards: Cards,
    pub copy: Copy,
    pub actions: Actions,
    pub opening: Opening,
    pub chat: RefCell<Option<Rc<RemoteChat>>>,
    /// The drafts and the sent messages of the closed chats
    pub chat_memory: ChatMemory,
    pub is_snapshot_pending: Cell<bool>,
}

impl BoardState {
    fn new() -> Self {
        Self {
            is_closed: Cell::default(),
            base: RefCell::default(),
            engine_generation: Cell::default(),
            layout: RefCell::default(),
            events: RefCell::default(),
            refresh: Refresh::default(),
            report: Report::default(),
            palette: Palette::default(),
            notice: Notice::default(),
            messages: Messages::default(),
            inbox: Inbox::default(),
            filters: Filters::default(),
            geometry: Geometry::default(),
            scrolling: Scrolling::default(),
            hold: OrderHold::default(),
            keys: Keys::default(),
            cards: Cards::default(),
            copy: Copy::default(),
            actions: Actions::default(),
            opening: Opening::default(),
            chat: RefCell::default(),
            chat_memory: ChatMemory::default(),
            is_snapshot_pending: Cell::default(),
        }
    }

    pub fn board_zoom(&self) -> i32 {
        self.layout.borrow().zoom
    }

    /// Ends the event stream.
    pub fn stop_events(&self) {
        if let Some(events) = &*self.events.borrow() {
            events.stop();
        }
    }
}

impl fmt::Debug for BoardState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("BoardState").field("base", &self.base).finish_non_exhaustive()
    }
}

/// What does not change after the start of the window
pub struct Fixed {
    pub theme_path: PathBuf,
    pub layout_path: PathBuf,
    /// The name of this window in the engine
    pub ui_client_id: String,
    pub launcher: Option<Launcher>,
    pub activity: Rc<dyn ActivityWindows>,
    pub hooks: BoardHooks,
}

/// The widgets that the methods change
pub struct Widgets {
    pub content_overlay: gtk::Overlay,
    pub tools: gtk::Box,
    pub app_mark: gtk::Image,
    pub toolbar_center: gtk::Box,
    pub toolbar_strip: gtk::Box,
    pub toolbar_scroll: gtk::ScrolledWindow,
    pub toolbar_end: gtk::Box,
    pub window_controls: gtk::WindowControls,
    pub window_handle: gtk::WindowHandle,
    pub search: gtk::SearchEntry,
    pub search_row: gtk::Revealer,
    pub search_focus: gtk::EventControllerFocus,
    pub search_button: gtk::Button,
    pub menu_button: gtk::MenuButton,
    pub zoom_badge: gtk::Button,
    pub inbox: InboxWidgets,
    pub chip_box: gtk::Box,
    pub drawer_only: gtk::ToggleButton,
    pub drawer_dot: gtk::Box,
    pub filters_pill: gtk::Button,
    pub notice: gtk::Label,
    pub loading_line: gtk::Label,
    pub list_body: SessionStrip,
    pub scroll: ColumnScroll,
    pub toast_overlay: adw::ToastOverlay,
    pub chat_overlay: gtk::Overlay,
}

glib::wrapper! {
    pub struct SwitchboardWindow(ObjectSubclass<imp::SwitchboardWindow>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native, gtk::Root,
            gtk::ShortcutManager;
}

mod imp {
    use super::*;

    pub struct SwitchboardWindow {
        pub state: BoardState,
        pub host: OnceCell<Rc<WindowHost>>,
        pub fixed: OnceCell<Fixed>,
        pub style: OnceCell<Style>,
        pub pages: OnceCell<Pages>,
        pub widgets: OnceCell<Widgets>,
        pub preferences: RefCell<Option<Rc<PreferencesWindow>>>,
    }

    impl Default for SwitchboardWindow {
        fn default() -> Self {
            Self {
                state: BoardState::new(),
                host: OnceCell::new(),
                fixed: OnceCell::new(),
                style: OnceCell::new(),
                pages: OnceCell::new(),
                widgets: OnceCell::new(),
                preferences: RefCell::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SwitchboardWindow {
        const NAME: &'static str = "AsbSwitchboardWindow";
        type Type = super::SwitchboardWindow;
        type ParentType = adw::ApplicationWindow;
    }

    impl ObjectImpl for SwitchboardWindow {}
    impl WidgetImpl for SwitchboardWindow {}
    impl WindowImpl for SwitchboardWindow {}
    impl ApplicationWindowImpl for SwitchboardWindow {}
    impl AdwApplicationWindowImpl for SwitchboardWindow {}
}

/// The parts of the window that exist only after a step of its construction
fn built<T>(part: &OnceCell<T>) -> &T {
    part.get().expect("the window is constructed")
}

impl SwitchboardWindow {
    /// `None` when the system gives no thread for a request of the start: its line is printed, and no window stays. Without the request the board
    /// would show no session until its end.
    pub fn new(application: &impl IsA<gtk::Application>, start: BoardStart) -> Option<Self> {
        let window: Self = glib::Object::builder()
            .property("application", application)
            .property("title", "ASB · Agent Switch Board")
            .property("default-width", 420)
            .property("default-height", 900)
            .build();
        if window.construct(start) {
            return Some(window);
        }
        window.state().is_closed.set(true);
        window.end_work();
        window.destroy();
        None
    }

    pub fn state(&self) -> &BoardState {
        &self.imp().state
    }

    pub fn widgets(&self) -> &Widgets {
        built(&self.imp().widgets)
    }

    pub fn pages(&self) -> &Pages {
        built(&self.imp().pages)
    }

    pub fn fixed(&self) -> &Fixed {
        built(&self.imp().fixed)
    }

    pub fn style(&self) -> &Style {
        built(&self.imp().style)
    }

    /// The Preferences window, after its first use
    pub fn preferences(&self) -> Option<Rc<PreferencesWindow>> {
        self.imp().preferences.borrow().clone()
    }

    pub(super) fn take_preferences(&self) -> Option<Rc<PreferencesWindow>> {
        self.imp().preferences.take()
    }

    /// This board for a widget that can live longer
    pub fn owner(&self) -> Owner {
        let host: Rc<dyn BoardHost> = built(&self.imp().host).clone();
        Rc::downgrade(&host)
    }

    /// A callback of a widget or of a timer: it holds the window only as a weak reference, and gives the default after the window is gone.
    pub fn with<A: 'static, T: Clone + 'static>(
        &self,
        default: T,
        work: impl Fn(&Self, A) -> T + 'static,
    ) -> impl Fn(A) -> T + 'static {
        let window = self.downgrade();
        move |argument| {
            let Some(window) = window.upgrade() else { return default.clone() };
            guard(default.clone(), || work(&window, argument))
        }
    }

    /// [`Self::with`] for a callback with no result
    pub fn on<A: 'static>(&self, work: impl Fn(&Self, A) + 'static) -> impl Fn(A) + 'static {
        self.with((), work)
    }

    /// [`Self::on`] for a callback with no argument
    pub fn call(&self, work: impl Fn(&Self) + 'static) -> impl Fn() + 'static {
        let call = self.on(move |window, ()| work(window));
        move || call(())
    }

    /// The hook for all popovers. `render` takes it away while it moves the cards.
    pub fn watch_popovers(&self) {
        let window = self.downgrade();
        let hook = on_any_popover(move |popover, change| {
            if let Some(window) = window.upgrade() {
                window.popover_visibility(popover, change);
            }
        });
        self.state().keys.popover_hook.replace(Some(hook));
    }

    /// The board makes the Preferences window on its first use, so that the first rows do not wait for it.
    pub fn make_preferences(&self) -> Rc<PreferencesWindow> {
        if let Some(preferences) = self.preferences() {
            return preferences;
        }
        let pages = self.pages();
        let preferences = PreferencesWindow::new(self, &pages.sessions, &pages.appearance);
        if self.hover_colors().is_some() {
            preferences.set_custom(true);
        }
        self.imp().preferences.replace(Some(preferences.clone()));
        preferences
    }

    pub fn open_preferences(&self) {
        if !self.state().is_closed.get() {
            self.make_preferences().window().present();
        }
    }

    pub fn hover_colors(&self) -> Option<Rc<ThemeColors>> {
        self.state().palette.hover_colors.borrow().clone()
    }

    /// Prints the line of an error that the baseline does not catch. The caller goes on where the baseline ends its callback.
    pub(super) fn print_failure<T, E: fmt::Display>(result: Result<T, E>) -> Option<T> {
        result.map_err(print_error).ok()
    }
}

/// The board for its widgets, which must not keep it alive.
#[derive(Debug)]
pub struct WindowHost {
    pub(super) window: glib::WeakRef<SwitchboardWindow>,
}

impl WindowHost {
    fn read<T>(&self, default: T, read: impl FnOnce(&SwitchboardWindow) -> T) -> T {
        self.window.upgrade().map_or(default, |window| read(&window))
    }
}

impl BoardHost for WindowHost {
    fn board_zoom(&self) -> i32 {
        self.read(100, |window| window.state().board_zoom())
    }

    fn hover_colors(&self) -> Option<Rc<ThemeColors>> {
        self.read(None, SwitchboardWindow::hover_colors)
    }

    fn scroll(&self) -> ColumnScroll {
        let window = self.window.upgrade();
        window.map_or_else(ColumnScroll::new, |window| window.widgets().scroll.clone())
    }

    fn list_columns(&self) -> Vec<SessionColumn> {
        self.read(Vec::new(), |window| window.state().cards.list_columns.borrow().clone())
    }

    fn fill_columns(&self, numbers: &[usize]) {
        self.read(false, |window| window.fill_columns(numbers));
    }

    fn motion_bounds(&self, column: &SessionColumn) -> Option<(f64, f64)> {
        self.read(None, |window| {
            window.state().scrolling.motion_bounds.borrow().get(column).map(|[left, right, ..]| (*left, *right))
        })
    }

    fn shown_card(&self, focus_key: &str) -> Option<gtk::Widget> {
        self.read(None, |window| window.state().cards.focus_widgets.borrow().get(focus_key).cloned())
    }

    fn hide_copy_tag(&self, button: &gtk::Button, keep_focused: bool) {
        self.read((), |window| window.hide_copy_tag(button, keep_focused));
    }

    fn light_row(&self, card: &gtk::Widget, milliseconds: u32) {
        self.read((), |window| window.light_row(card, milliseconds));
    }

    fn clear_message_light(&self, card: &gtk::Widget) {
        self.read((), |window| window.clear_message_light(card));
    }

    fn message_color(&self) -> gdk::RGBA {
        self.read(gdk::RGBA::TRANSPARENT, SwitchboardWindow::message_color)
    }

    fn pet(&self) -> &'static str {
        self.read(PETS[0], |window| window.state().layout.borrow().pet)
    }

    fn change_pet(&self, pet: &'static str) -> bool {
        self.read(false, |window| window.change_pet(pet))
    }

    fn pet_sprites(&self) -> Option<Arc<Pets>> {
        self.read(None, SwitchboardWindow::pet_sprites)
    }

    fn pet_stage(&self) -> Option<Rc<PetStage>> {
        self.read(None, |window| Some(window.imp().pages.get()?.pet_stage.clone()))
    }

    fn profile_surfaces(&self) -> [String; 2] {
        self.read(<[String; 2]>::default(), |window| window.state().palette.profile_surfaces.borrow().clone())
    }

    fn badge_class(&self, color: &str) -> String {
        self.read(String::new(), |window| window.badge_class(color))
    }

    fn is_panel_misrouted(&self, popover: &gtk::Popover) -> bool {
        self.read(false, |window| window.is_panel_misrouted(popover))
    }

    fn has_panel_forward(&self, popover: &gtk::Popover) -> bool {
        self.read(false, |window| window.has_panel_forward(popover))
    }

    fn panel_press(&self, popover: &gtk::Popover, event: &gdk::Event) {
        self.read((), |window| window.panel_press(popover, event));
    }

    fn panel_release(&self, popover: &gtk::Popover, event: Option<&gdk::Event>) {
        self.read((), |window| window.panel_release(popover, event));
    }
}
