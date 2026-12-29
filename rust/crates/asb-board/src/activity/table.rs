//! The Messages round table: `MessageProxy`, `TableCanvas`, and `RoundTable`.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib};

use super::layouts::CenterLayout;
use super::shapes::animations_enabled;
use super::table_draw::{DrawContext, MovePrevious, draw_table};
use super::table_labels::{
    KeyVisual, MachineLabelVisual, PinVisual, build_key_visual, build_pin_visual, layout_geometry_and_machine_labels,
};
use crate::logic::activity_text::ActivityPalette;
use crate::logic::curve::{CurveTable, curve_distance, hypot};
use crate::logic::messages::labels::{Emphasis, LabelTable, PinTexts, SeatLabel, place_labels};
use crate::logic::messages::round_table::{
    ArrivalRing, Flight, HighlightState, PlateCrossings, ProxyKey, TableHover, TableStep, chord_accessible_name,
    chord_focus_label, chord_proxy_bounds, chord_tooltip, chosen_seats, enqueue_flights, highlight_state, hit_test,
    open_lit, pin_tooltip, plate_crossings, reader_layout, seat_accessible_label, seat_chords, seated_chord_keys,
    step_focus, thread_counts, tick_flights_and_rings,
};
use crate::logic::messages::table::{Chord, Rect, TableGeometry, table_chords};
use crate::logic::messages::threads::Thread;
use crate::logic::messages::{Message, MessagesView, PairKey};
use crate::logic::py;
use crate::ui::callback::{guard, print_error, when_idle};
use crate::ui::helpers::c_text;

/// Callback run once a seat move finishes (or immediately when no move animates).
pub type AfterMove = Box<dyn FnOnce()>;

/// Host interface that `MessagesWindow` (P13) implements for `RoundTable`.
pub trait TableHost {
    fn palette(&self) -> Rc<ActivityPalette>;
    fn text_scale(&self) -> f64;
    fn machine_hue(&self, index: usize) -> String;
    fn thread(&self) -> Option<Thread>;
    /// Messages of the current reply together with a revision number that bumps when the reply changes.
    fn messages(&self) -> (u64, Rc<Vec<Message>>);
    /// The reader box overlaid under a small narrow table, if any.
    fn reader(&self) -> Option<gtk::Widget>;
    fn open_thread(&self, thread: Thread);
    fn back_thread(&self);
    fn close_thread(&self);
    fn render_center(&self);
    fn table_size_changed(&self);
}

fn key_to_step(keyval: gdk::Key) -> Option<TableStep> {
    match keyval {
        gdk::Key::Right | gdk::Key::KP_Right => Some(TableStep::Next),
        gdk::Key::Left | gdk::Key::KP_Left => Some(TableStep::Previous),
        gdk::Key::Home | gdk::Key::KP_Home => Some(TableStep::First),
        gdk::Key::End | gdk::Key::KP_End => Some(TableStep::Last),
        gdk::Key::Down | gdk::Key::KP_Down => Some(TableStep::Down),
        gdk::Key::Up | gdk::Key::KP_Up => Some(TableStep::Up),
        _ => None,
    }
}

fn is_activate_key(keyval: gdk::Key) -> bool {
    matches!(keyval, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space | gdk::Key::KP_Space)
}

// ---------------------------------------------------------------------------
// MessageProxy (`AsbMessageProxy`)
// ---------------------------------------------------------------------------

mod proxy_imp {
    use super::*;

    #[derive(Default)]
    pub struct MessageProxyImp {
        pub table: RefCell<Option<glib::WeakRef<RoundTable>>>,
        pub key: RefCell<Option<ProxyKey>>,
        pub name: RefCell<String>,
        pub curve: RefCell<Option<CurveTable>>,
        pub origin: Cell<(i32, i32)>,
        pub bounds: Cell<Option<(i32, i32, i32, i32)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageProxyImp {
        const NAME: &'static str = "AsbMessageProxy";
        type Type = super::MessageProxy;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("asb-message-proxy");
        }
    }

    impl ObjectImpl for MessageProxyImp {}

    impl WidgetImpl for MessageProxyImp {
        fn contains(&self, x: f64, y: f64) -> bool {
            guard(false, || match self.curve.borrow().as_ref() {
                None => self.parent_contains(x, y),
                Some(table) => {
                    let (ox, oy) = self.origin.get();
                    curve_distance(table, x + f64::from(ox), y + f64::from(oy)) <= 7.0
                }
            })
        }
    }
}

glib::wrapper! {
    /// Invisible focusable stand-in for a pin or chord.
    pub struct MessageProxy(ObjectSubclass<proxy_imp::MessageProxyImp>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl MessageProxy {
    pub fn new(table: &RoundTable, key: ProxyKey) -> Self {
        let proxy: Self = glib::Object::builder()
            .property("accessible-role", gtk::AccessibleRole::Button)
            .property("focusable", true)
            .build();
        let weak_table = table.downgrade();
        proxy.imp().table.replace(Some(weak_table.clone()));
        proxy.imp().key.replace(Some(key.clone()));

        let keys = gtk::EventControllerKey::new();
        {
            let weak_table = weak_table.clone();
            let key = key.clone();
            keys.connect_key_pressed(move |_, keyval, _, _| {
                guard(glib::Propagation::Proceed, || {
                    let Some(table) = weak_table.upgrade() else { return glib::Propagation::Proceed };
                    if is_activate_key(keyval) {
                        table.activate_item(&key);
                        return glib::Propagation::Stop;
                    }
                    if let Some(step) = key_to_step(keyval) {
                        table.step_focus(&key, step);
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                })
            });
        }
        proxy.add_controller(keys);

        let focus = gtk::EventControllerFocus::new();
        let connect_focus = |entered: bool| {
            let weak_table = weak_table.clone();
            let weak_proxy = proxy.downgrade();
            move |_: &gtk::EventControllerFocus| {
                guard((), || {
                    if let (Some(table), Some(proxy)) = (weak_table.upgrade(), weak_proxy.upgrade()) {
                        table.proxy_focus(&proxy, entered);
                    }
                });
            }
        };
        focus.connect_enter(connect_focus(true));
        focus.connect_leave(connect_focus(false));
        proxy.add_controller(focus);
        proxy
    }

    pub fn key(&self) -> Option<ProxyKey> {
        self.imp().key.borrow().clone()
    }

    pub fn accessible_name(&self) -> String {
        self.imp().name.borrow().clone()
    }

    pub fn set_accessible_name(&self, name: &str) {
        self.imp().name.replace(name.into());
        self.update_property(&[gtk::accessible::Property::Label(c_text(name))]);
    }

    pub fn set_accessible_label_only(&self, label: &str) {
        self.update_property(&[gtk::accessible::Property::Label(c_text(label))]);
    }

    pub fn set_chord_geometry(&self, curve: Option<CurveTable>, bounds: Option<(i32, i32, i32, i32)>) {
        self.imp().curve.replace(curve);
        if let Some((ox, oy, _, _)) = bounds {
            self.imp().origin.set((ox, oy));
        } else {
            self.imp().origin.set((0, 0));
        }
        self.imp().bounds.set(bounds);
    }

    pub fn bounds(&self) -> Option<(i32, i32, i32, i32)> {
        self.imp().bounds.get()
    }
}

// ---------------------------------------------------------------------------
// TableCanvas (`AsbTableCanvas`)
// ---------------------------------------------------------------------------

mod canvas_imp {
    use super::*;

    #[derive(Default)]
    pub struct TableCanvasImp {
        pub table: RefCell<Option<glib::WeakRef<RoundTable>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TableCanvasImp {
        const NAME: &'static str = "AsbTableCanvas";
        type Type = super::TableCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for TableCanvasImp {}

    impl TableCanvasImp {
        fn table(&self) -> Option<RoundTable> {
            self.table.borrow().as_ref().and_then(glib::WeakRef::upgrade)
        }
    }

    impl WidgetImpl for TableCanvasImp {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            guard(gtk::SizeRequestMode::ConstantSize, || {
                let is_narrow = self.table().is_some_and(|table| table.narrow());
                if is_narrow { gtk::SizeRequestMode::HeightForWidth } else { gtk::SizeRequestMode::ConstantSize }
            })
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            guard((0, 0, -1, -1), || {
                if orientation == gtk::Orientation::Vertical
                    && for_size > 0
                    && let Some(table) = self.table()
                    && table.narrow()
                {
                    let cap = py::round_half_even(432.0 * table.host_text_scale() + 128.0) as i32;
                    let height = for_size.min(cap) + table.reader_extra();
                    return (height, height, -1, -1);
                }
                (0, 0, -1, -1)
            })
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            guard((), || {
                if let Some(table) = self.table() {
                    table.allocated(width, height);
                }
            });
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || {
                if let Some(table) = self.table() {
                    table.draw(snapshot);
                }
            });
        }
    }
}

glib::wrapper! {
    /// Drawn layer of the round table.
    pub struct TableCanvas(ObjectSubclass<canvas_imp::TableCanvasImp>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl TableCanvas {
    fn new(table: &RoundTable) -> Self {
        let canvas: Self = glib::Object::builder()
            .property("hexpand", true)
            .property("vexpand", true)
            .property("has-tooltip", true)
            .build();
        let weak = table.downgrade();
        canvas.imp().table.replace(Some(weak.clone()));
        canvas.connect_query_tooltip(move |_, x, y, _, tooltip| {
            guard(false, || weak.upgrade().is_some_and(|table| table.disc_tooltip(x, y, tooltip)))
        });
        canvas
    }
}

// ---------------------------------------------------------------------------
// RoundTable (`AsbRoundTable`)
// ---------------------------------------------------------------------------

struct ActiveMove {
    start_us: i64,
    previous: MovePrevious,
    after: Vec<AfterMove>,
    rebuilt: bool,
    is_ending: bool,
}

struct ThreadCountsMemo {
    thread: Thread,
    messages_rev: u64,
    view_gen: u64,
    counts: Rc<HashMap<PairKey, usize>>,
}

struct CrossingsMemo {
    labels_gen: u64,
    hot_keys: HashSet<PairKey>,
    crossings: Rc<PlateCrossings>,
}

#[derive(Default)]
struct TableState {
    view: Option<Rc<MessagesView>>,
    view_gen: u64,
    geometry: Option<TableGeometry>,
    active_move: Option<ActiveMove>,
    narrow: bool,
    small: bool,
    size: (i32, i32),
    chords: Vec<Chord>,
    chord_keys: Vec<PairKey>,
    pins: Vec<PinVisual>,
    pin_index: HashMap<String, usize>,
    pin_texts: Vec<PinTexts>,
    labels: Vec<Option<SeatLabel>>,
    label_ids: Vec<String>,
    label_order: Vec<usize>,
    labels_gen: u64,
    machine_items: Vec<(String, [MachineLabelVisual; 2])>,
    machine_info: HashMap<String, (String, bool)>,
    key: Option<KeyVisual>,
    hover: TableHover,
    proxies: HashMap<ProxyKey, MessageProxy>,
    proxy_order: Vec<MessageProxy>,
    last_focus: Option<ProxyKey>,
    chord_from: Option<String>,
    flights: Vec<Flight>,
    rings: Vec<ArrivalRing>,
    send_until: HashMap<String, i64>,
    reader_top: i32,
    reader_extra: i32,
    disc_tip: Option<String>,
    fitted: Option<f64>,
}

mod table_imp {
    use super::*;

    pub struct RoundTableImp {
        pub host: RefCell<Option<Weak<dyn TableHost>>>,
        pub canvas: OnceCell<TableCanvas>,
        pub center: OnceCell<gtk::Box>,
        pub(super) state: RefCell<TableState>,
        pub icons: RefCell<HashMap<String, gtk::IconPaintable>>,
        pub(super) thread_memo: RefCell<Option<ThreadCountsMemo>>,
        pub(super) crossings_memo: RefCell<Option<CrossingsMemo>>,
        pub tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub test_clock_us: Cell<Option<i64>>,
        pub reports_next_size: Cell<bool>,
    }

    impl Default for RoundTableImp {
        fn default() -> Self {
            Self {
                host: RefCell::new(None),
                canvas: OnceCell::new(),
                center: OnceCell::new(),
                state: RefCell::new(TableState::default()),
                icons: RefCell::new(HashMap::new()),
                thread_memo: RefCell::new(None),
                crossings_memo: RefCell::new(None),
                tick_id: RefCell::new(None),
                test_clock_us: Cell::new(None),
                reports_next_size: Cell::new(false),
            }
        }
    }

    crate::private_parent!(gtk::Overlay, RoundTableImp);

    #[glib::object_subclass]
    impl ObjectSubclass for RoundTableImp {
        const NAME: &'static str = "AsbRoundTable";
        type Type = super::RoundTable;
        type ParentType = gtk::Overlay;
        type Instance = Instance;
        type Class = Class;
    }

    impl ObjectImpl for RoundTableImp {}

    impl WidgetImpl for RoundTableImp {
        /// The table is one Tab stop: Tab and Shift+Tab enter it at its last focused item (else the first seat in circle order) and leave it from any
        /// item; the arrow keys move inside it.
        fn focus(&self, direction: gtk::DirectionType) -> bool {
            guard(false, || {
                let mut order = self.state.borrow().proxy_order.clone();
                order.retain(|proxy| proxy.is_child_visible() && proxy.is_mapped());
                let Some(first) = order.first() else { return self.parent_focus(direction) };
                let child = self.obj().focus_child();
                if order.iter().any(|proxy| child.as_ref() == Some(proxy.upcast_ref())) {
                    return false;
                }
                let last = {
                    let mut state = self.state.borrow_mut();
                    state.chord_from = None;
                    state.last_focus.as_ref().and_then(|key| state.proxies.get(key)).cloned()
                };
                last.as_ref().filter(|last| order.contains(last)).unwrap_or(first).grab_focus();
                true
            })
        }
    }
}

glib::wrapper! {
    /// The Messages round table.
    pub struct RoundTable(ObjectSubclass<table_imp::RoundTableImp>)
        @extends gtk::Overlay, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl RoundTable {
    pub fn new(host: Weak<dyn TableHost>) -> Self {
        let table: Self = glib::Object::builder()
            .property("hexpand", true)
            .property("vexpand", true)
            .property("overflow", gtk::Overflow::Hidden)
            .build();
        let theme = gtk::IconTheme::for_display(&table.display());
        let icons = crate::ui::program_file("assets/icons");
        if !theme.search_path().iter().any(|p| p == &icons) {
            theme.add_search_path(icons);
        }
        table.imp().host.replace(Some(host));
        table.update_property(&[gtk::accessible::Property::Label("Machines, sessions and messages")]);

        let canvas = TableCanvas::new(&table);
        let overlay = table.upcast_ref::<gtk::Overlay>();
        overlay.set_child(Some(&canvas));
        let _ = table.imp().canvas.set(canvas);

        let center = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .can_target(false)
            .visible(false)
            .layout_manager(&CenterLayout::new())
            .build();
        center.add_css_class("asb-msg-center");
        overlay.add_overlay(&center);
        let _ = table.imp().center.set(center);

        let weak = table.downgrade();
        overlay.connect_get_child_position(move |_, widget| {
            guard(None, || weak.upgrade().map(|table| table.child_position(widget)))
        });

        let motion = gtk::EventControllerMotion::new();
        {
            let weak = table.downgrade();
            motion.connect_motion(move |_, x, y| {
                guard((), || {
                    if let Some(table) = weak.upgrade() {
                        table.pointer_moved(x, y);
                    }
                });
            });
        }
        {
            let weak = table.downgrade();
            motion.connect_leave(move |_| {
                guard((), || {
                    if let Some(table) = weak.upgrade() {
                        table.pointer_left();
                    }
                });
            });
        }
        table.add_controller(motion);

        let click = gtk::GestureClick::new();
        {
            let weak = table.downgrade();
            click.connect_released(move |_, n_press, x, y| {
                guard((), || {
                    if let Some(table) = weak.upgrade() {
                        table.clicked(n_press, x, y);
                    }
                });
            });
        }
        table.add_controller(click);

        {
            let weak = table.downgrade();
            table.connect_unmap(move |_| {
                guard((), || {
                    if let Some(table) = weak.upgrade() {
                        table.stop_motion();
                    }
                });
            });
        }

        table
    }

    fn host(&self) -> Option<Rc<dyn TableHost>> {
        self.imp().host.borrow().as_ref().and_then(Weak::upgrade)
    }

    fn now_us(&self) -> i64 {
        self.imp().test_clock_us.get().unwrap_or_else(glib::monotonic_time)
    }

    /// Sets a fixed monotonic clock in microseconds for deterministic motion scenes, or `None` for real time.
    pub fn set_test_clock(&self, now_us: Option<i64>) {
        self.imp().test_clock_us.set(now_us);
    }

    /// Detaches any scheduled GTK frame-clock tick without clearing active move or flights (for deterministic fixed-clock scene tests).
    pub fn detach_tick_for_test(&self) {
        let tick = self.imp().tick_id.take();
        if let Some(tick) = tick {
            tick.remove();
        }
    }

    /// Returns a chord's sampled points (for tests that click or hover a chord midpoint).
    pub fn chord_midpoint(&self, key: &PairKey) -> Option<(f64, f64)> {
        let state = self.imp().state.borrow();
        let pos = state.chord_keys.iter().position(|k| k == key)?;
        let pts = &state.chords.get(pos)?.table.points;
        pts.get(32).or_else(|| pts.get(pts.len() / 2)).copied()
    }

    /// The gray of the chords on this table, for the bars of the count strips
    pub fn chord_gray(&self, palette: &ActivityPalette) -> String {
        let state = self.imp().state.borrow();
        match &state.geometry {
            Some(g) => super::table_draw::table_chord_gray(g, &state.machine_info, palette),
            None => crate::logic::messages::status_colors::chord_gray(&palette.win, &palette.text, &[]),
        }
    }

    pub fn canvas(&self) -> TableCanvas {
        self.imp().canvas.get().expect("the table is constructed").clone()
    }

    pub fn center(&self) -> gtk::Box {
        self.imp().center.get().expect("the table is constructed").clone()
    }

    pub fn add_overlay(&self, child: &impl IsA<gtk::Widget>) {
        self.upcast_ref::<gtk::Overlay>().add_overlay(child);
    }

    pub fn remove_overlay(&self, child: &impl IsA<gtk::Widget>) {
        self.upcast_ref::<gtk::Overlay>().remove_overlay(child);
    }

    pub fn narrow(&self) -> bool {
        self.imp().state.borrow().narrow
    }

    pub fn set_narrow(&self, narrow: bool) {
        self.imp().state.borrow_mut().narrow = narrow;
    }

    pub fn small(&self) -> bool {
        self.imp().state.borrow().small
    }

    pub fn reader_extra(&self) -> i32 {
        self.imp().state.borrow().reader_extra
    }

    pub fn set_reader_extra(&self, extra: i32) {
        self.imp().state.borrow_mut().reader_extra = extra;
    }

    pub fn reader_top(&self) -> i32 {
        self.imp().state.borrow().reader_top
    }

    pub fn disc_tip(&self) -> Option<String> {
        self.imp().state.borrow().disc_tip.clone()
    }

    pub fn set_disc_tip(&self, tip: Option<String>) {
        self.imp().state.borrow_mut().disc_tip = tip;
    }

    pub fn geometry(&self) -> Option<TableGeometry> {
        self.imp().state.borrow().geometry.clone()
    }

    pub fn chord_keys(&self) -> Vec<PairKey> {
        self.imp().state.borrow().chord_keys.clone()
    }

    pub fn proxy(&self, key: &ProxyKey) -> Option<MessageProxy> {
        self.imp().state.borrow().proxies.get(key).cloned()
    }

    pub fn proxy_order(&self) -> Vec<MessageProxy> {
        self.imp().state.borrow().proxy_order.clone()
    }

    pub fn hover(&self) -> TableHover {
        self.imp().state.borrow().hover.clone()
    }

    pub fn set_hover_row(&self, row: Option<PairKey>) {
        self.imp().state.borrow_mut().hover.row = row;
    }

    /// Sets the pointer hover directly (useful for deterministic scene tests without synthetic pointer events).
    pub fn set_hover_for_test(&self, seat: Option<String>, chord: Option<PairKey>, row: Option<PairKey>) {
        {
            let mut state = self.imp().state.borrow_mut();
            state.hover.seat = seat;
            state.hover.chord = chord;
            state.hover.row = row;
        }
        self.changed();
    }

    /// Reads the current highlight state.
    pub fn state(&self) -> HighlightState {
        let thread = self.host().and_then(|h| h.thread());
        let state = self.imp().state.borrow();
        highlight_state(&state.hover, thread.as_ref(), &state.flights, self.now_us())
    }

    pub fn labels_snapshot(&self) -> Vec<(String, Option<SeatLabel>)> {
        let state = self.imp().state.borrow();
        let Some(geometry) = &state.geometry else { return Vec::new() };
        geometry.ids.iter().cloned().zip(state.labels.iter().copied()).collect()
    }

    pub fn key_shown(&self) -> bool {
        self.imp().state.borrow().key.as_ref().is_some_and(|k| k.plan.shown)
    }

    pub fn has_active_move(&self) -> bool {
        self.imp().state.borrow().active_move.is_some()
    }

    pub fn has_tick_callback(&self) -> bool {
        self.imp().tick_id.borrow().is_some()
    }

    pub fn flights_len(&self) -> usize {
        self.imp().state.borrow().flights.len()
    }

    pub fn rings_len(&self) -> usize {
        self.imp().state.borrow().rings.len()
    }

    pub(crate) fn host_text_scale(&self) -> f64 {
        self.host().map_or(1.0, |h| h.text_scale())
    }

    /// Shows a new view; with `animate`, seats that change move along the circle first.
    pub fn update(&self, view: Rc<MessagesView>, animate: bool, after: Vec<AfterMove>, preserve_labels: bool) {
        let Some(host) = self.host() else { return };
        let previous = if animate {
            let state = self.imp().state.borrow();
            state.geometry.as_ref().map(|geometry| MovePrevious {
                geometry: geometry.clone(),
                pins: state.pins.clone(),
                chords: state.chords.clone(),
                chord_keys: state.chord_keys.clone(),
                labels: state.labels.clone(),
            })
        } else {
            None
        };
        let mut all_after = self.finish_move();
        all_after.extend(after);

        let scale = host.text_scale();
        let pins: Vec<PinVisual> = view
            .seated
            .iter()
            .map(|seat_id| build_pin_visual(self, &view, seat_id, scale, |index| host.machine_hue(index)))
            .collect();
        let pin_index: HashMap<String, usize> =
            view.seated.iter().enumerate().map(|(idx, id)| (id.clone(), idx)).collect();
        let pin_texts: Vec<PinTexts> = pins.iter().map(PinVisual::pin_texts).collect();
        let chord_keys = seated_chord_keys(&view, &view.seated);

        {
            let mut state = self.imp().state.borrow_mut();
            state.view = Some(view);
            state.view_gen = state.view_gen.wrapping_add(1);
            state.pins = pins;
            state.pin_index = pin_index;
            state.pin_texts = pin_texts;
            state.chord_keys = chord_keys;
            if state.hover.seat.as_deref().is_some_and(|s| !state.pin_index.contains_key(s)) {
                state.hover.seat = None;
            }
            if state.hover.chord.as_ref().is_some_and(|k| !state.chord_keys.contains(k)) {
                state.hover.chord = None;
            }
            if state.hover.row.as_ref().is_some_and(|k| !state.chord_keys.contains(k)) {
                state.hover.row = None;
            }
        }
        self.sync_proxies();
        self.layout_table(preserve_labels);

        let moving = {
            let state = self.imp().state.borrow();
            match (&previous, &state.geometry) {
                (Some(prev), Some(curr)) => {
                    prev.geometry.ids != curr.ids
                        && (prev.geometry.width, prev.geometry.height) == (curr.width, curr.height)
                        && animations_enabled(self)
                        && self.is_mapped()
                }
                _ => false,
            }
        };
        if moving && let Some(prev) = previous {
            let start_us = self.now_us();
            self.imp().state.borrow_mut().active_move =
                Some(ActiveMove { start_us, previous: prev, after: all_after, rebuilt: false, is_ending: false });
            self.ensure_tick();
        } else {
            for callback in all_after {
                callback();
            }
        }
        self.queue_allocate();
        self.canvas().queue_draw();
    }

    /// The counts of the open status or time thread. One count for each change: the memo holds for this thread, reply, and view only.
    fn thread_counts_cached(&self) -> Option<Rc<HashMap<PairKey, usize>>> {
        let host = self.host()?;
        let thread = host.thread().filter(|thread| matches!(thread, Thread::Status(_) | Thread::Time(..)))?;
        let (messages_rev, messages) = host.messages();
        let state = self.imp().state.borrow();
        let view = state.view.as_ref()?;
        if let Some(memo) = self.imp().thread_memo.borrow().as_ref()
            && memo.thread == thread
            && memo.messages_rev == messages_rev
            && memo.view_gen == state.view_gen
        {
            return Some(memo.counts.clone());
        }
        let counts = Rc::new(thread_counts(Some(&thread), view, &messages, &state.chord_keys)?);
        let memo = ThreadCountsMemo { thread, messages_rev, view_gen: state.view_gen, counts: counts.clone() };
        self.imp().thread_memo.replace(Some(memo));
        Some(counts)
    }

    pub fn sync_proxies(&self) {
        let thread = self.host().and_then(|h| h.thread());
        let lit = self.thread_counts_cached();

        let (removed, added, updates) = {
            let mut state = self.imp().state.borrow_mut();
            let Some(view) = state.view.clone() else { return };
            let mut wanted: Vec<ProxyKey> = Vec::with_capacity(view.seated.len() + state.chord_keys.len());
            for seat_id in &view.seated {
                wanted.push(ProxyKey::Pin(seat_id.clone()));
            }
            for key in &state.chord_keys {
                wanted.push(ProxyKey::Chord(key.clone()));
            }
            let wanted_set: HashSet<ProxyKey> = wanted.iter().cloned().collect();
            let stale: Vec<ProxyKey> = state.proxies.keys().filter(|k| !wanted_set.contains(*k)).cloned().collect();
            let mut removed = Vec::with_capacity(stale.len());
            for key in stale {
                if let Some(proxy) = state.proxies.remove(&key) {
                    removed.push(proxy);
                }
            }
            let mut added = Vec::new();
            let mut updates: Vec<(MessageProxy, String, Option<String>)> = Vec::with_capacity(wanted.len());
            let pin_count = view.seated.len();
            for key in &wanted {
                let proxy = if let Some(existing) = state.proxies.get(key) {
                    existing.clone()
                } else {
                    let created = MessageProxy::new(self, key.clone());
                    state.proxies.insert(key.clone(), created.clone());
                    added.push(created.clone());
                    created
                };
                match key {
                    ProxyKey::Pin(seat_id) => {
                        if let Some(&idx) = state.pin_index.get(seat_id)
                            && let Some(pin) = state.pins.get(idx)
                        {
                            let text = seat_accessible_label(&pin.base_label, idx, pin_count);
                            updates.push((proxy, text, None));
                        }
                    }
                    ProxyKey::Chord(pair_key) => {
                        if let Some(pair) = view.pair(pair_key) {
                            let text = chord_accessible_name(&view, pair);
                            let lit_count = lit.as_ref().and_then(|m| m.get(pair_key).copied());
                            let tip = chord_tooltip(&view, pair, thread.as_ref(), lit_count).map_err(print_error).ok();
                            updates.push((proxy, text, tip));
                        }
                    }
                }
            }
            state.proxy_order = wanted.iter().filter_map(|k| state.proxies.get(k).cloned()).collect();
            (removed, added, updates)
        };

        for proxy in removed {
            self.remove_overlay(&proxy);
        }
        for proxy in added {
            self.add_overlay(&proxy);
        }
        for (proxy, text, tip) in updates {
            if let Some(tip) = tip {
                proxy.set_tooltip_text(Some(c_text(&tip)));
            }
            proxy.set_accessible_name(&text);
        }
    }

    /// Recomputes geometry, chords, machine labels, seat labels, key line, reader position, and proxy bounds.
    pub fn layout_table(&self, preserve_labels: bool) {
        let width = f64::from(self.canvas().width());
        let height = f64::from(self.canvas().height());
        let (view, narrow, reader_extra) = {
            let state = self.imp().state.borrow();
            (state.view.clone(), state.narrow, state.reader_extra)
        };
        let Some(view) = view else {
            let mut state = self.imp().state.borrow_mut();
            state.geometry = None;
            state.chords.clear();
            return;
        };
        if width <= 0.0 || height <= 0.0 {
            let mut state = self.imp().state.borrow_mut();
            state.geometry = None;
            state.chords.clear();
            return;
        }
        let Some(host) = self.host() else { return };
        let scale = host.text_scale();
        let machine_info: HashMap<String, (String, bool)> = view
            .machines
            .iter()
            .enumerate()
            .map(|(idx, m)| (m.id.clone(), (host.machine_hue(idx), m.is_offline())))
            .collect();
        let (geometry, machine_items) = layout_geometry_and_machine_labels(
            self,
            width,
            height,
            narrow,
            f64::from(reader_extra),
            &view.seated,
            &view,
            scale,
        );
        let small = !geometry.has_disc();
        let notify_size = {
            let mut state = self.imp().state.borrow_mut();
            let changed = small != state.small || (!small && state.fitted != Some(geometry.disc_radius));
            if changed {
                state.small = small;
                state.fitted = if small { None } else { Some(geometry.disc_radius) };
            }
            changed
        };
        if notify_size {
            self.report_size();
        }

        let chords = {
            let state = self.imp().state.borrow();
            let pairs: Vec<_> = state.chord_keys.iter().filter_map(|key| view.pair(key).cloned()).collect();
            table_chords(&geometry, &view.seats, &pairs, scale)
        };
        type ProxyGeom = (MessageProxy, Option<CurveTable>, Option<(i32, i32, i32, i32)>);
        let proxy_geometries: Vec<ProxyGeom> = {
            let mut state = self.imp().state.borrow_mut();
            state.machine_info = machine_info;
            state.geometry = Some(geometry);
            state.chords = chords;
            state.machine_items = machine_items;
            state
                .proxies
                .iter()
                .map(|(key, proxy)| match key {
                    ProxyKey::Pin(_) => (proxy.clone(), None, None),
                    ProxyKey::Chord(pair_key) => {
                        if let Some(pos) = state.chord_keys.iter().position(|k| k == pair_key)
                            && let Some(chord) = state.chords.get(pos)
                        {
                            (proxy.clone(), Some(chord.table.clone()), Some(chord_proxy_bounds(chord)))
                        } else {
                            (proxy.clone(), None, None)
                        }
                    }
                })
                .collect()
        };
        for (proxy, curve, bounds) in proxy_geometries {
            proxy.set_chord_geometry(curve, bounds);
        }
        self.place_labels(preserve_labels);
        self.place_reader();
    }

    /// Places seat labels and the key line.
    pub fn place_labels(&self, preserve: bool) {
        let thread = self.host().and_then(|h| h.thread());
        let lit_counts = self.thread_counts_cached();
        let scale = self.host_text_scale();

        let key_description = {
            let mut state = self.imp().state.borrow_mut();
            let (Some(geometry), Some(view)) = (state.geometry.as_ref(), state.view.as_ref()) else {
                return;
            };
            let machine_offline: HashMap<String, bool> =
                state.machine_info.iter().map(|(id, (_, off))| (id.clone(), *off)).collect();
            let mut key_visual = build_key_visual(
                self,
                geometry,
                view,
                &state.chords,
                &state.chord_keys,
                thread.as_ref(),
                lit_counts.as_deref(),
                &machine_offline,
                &state.machine_items,
                scale,
            );

            let mut obstacles: Vec<Rect> = state
                .machine_items
                .iter()
                .flat_map(|(_, entries)| entries.iter())
                .map(|m| Rect {
                    left: m.item.x - 1.0,
                    top: m.item.y,
                    right: m.item.x + m.item.w + 1.0,
                    bottom: m.item.y + m.item.h,
                })
                .collect();
            if let Some(key) = &key_visual
                && key.plan.shown
            {
                obstacles.push(key.plan.bounds);
            }

            let messages: Vec<(usize, f64)> = geometry
                .ids
                .iter()
                .map(|id| {
                    let count = view.counts.get(id).map_or(0, |c| c.sent + c.received);
                    let act = view.activity.get(id).copied().unwrap_or(0.0);
                    (count, act)
                })
                .collect();

            let open = open_lit(thread.as_ref(), &state.chord_keys, lit_counts.as_deref());
            let chosen_ids = chosen_seats(&state.hover, thread.as_ref(), &geometry.ids);
            let chosen: Vec<usize> = chosen_ids.iter().filter_map(|id| state.pin_index.get(id).copied()).collect();
            let open_chords: HashSet<usize> =
                state.chord_keys.iter().enumerate().filter(|(_, k)| open.0.contains(*k)).map(|(i, _)| i).collect();
            let open_seats: HashSet<usize> = open.1.iter().filter_map(|id| state.pin_index.get(id).copied()).collect();
            let focus = state.hover.focus.as_deref().and_then(|id| state.pin_index.get(id).copied());
            let chord_focus =
                state.hover.chord_focus.as_ref().and_then(|k| state.chord_keys.iter().position(|ck| ck == k));

            let previous: Vec<Option<(usize, usize)>> = if preserve {
                let mut by_id: HashMap<&str, (usize, usize)> = HashMap::with_capacity(state.label_ids.len());
                for (id, label) in state.label_ids.iter().zip(&state.labels) {
                    if let Some(label) = label {
                        by_id.insert(id.as_str(), (label.text, label.place));
                    }
                }
                geometry.ids.iter().map(|id| by_id.get(id.as_str()).copied()).collect()
            } else {
                vec![None; geometry.ids.len()]
            };

            let label_table = LabelTable {
                geometry,
                scale,
                pins: &state.pin_texts,
                chords: &state.chords,
                obstacles: &obstacles,
                messages: &messages,
            };
            let emphasis = Emphasis { chosen, open_chords, open_seats, focus, chord_focus };
            let places = place_labels(&label_table, &emphasis, &previous);
            if let Some(key) = &mut key_visual
                && key.plan.shown
                && places.covers(&key.plan.bounds)
            {
                key.plan.shown = false;
                key.plan.description = None;
            }
            let label_ids = geometry.ids.clone();
            state.labels = places.labels;
            state.label_ids = label_ids;
            state.label_order = places.order;
            state.labels_gen = state.labels_gen.wrapping_add(1);
            state.key = key_visual;
            state.key.as_ref().and_then(|key| key.plan.description.clone())
        };

        match key_description {
            Some(text) => self.update_property(&[gtk::accessible::Property::Description(c_text(&text))]),
            None => self.reset_property(gtk::AccessibleProperty::Description),
        }
        self.label_tips();
    }

    fn label_tips(&self) {
        let has_thread = self.host().and_then(|h| h.thread()).is_some();
        let updates: Vec<(MessageProxy, Option<String>)> = {
            let state = self.imp().state.borrow();
            let Some(geometry) = &state.geometry else { return };
            geometry
                .ids
                .iter()
                .enumerate()
                .filter_map(|(idx, seat_id)| {
                    let proxy = state.proxies.get(&ProxyKey::Pin(seat_id.clone()))?.clone();
                    let pin = state.pins.get(idx)?;
                    let label = state.labels.get(idx).copied().flatten();
                    let (shown, text_idx) = label.map_or((false, 0), |l| (true, l.text));
                    let tip = pin_tooltip(shown, text_idx, has_thread, &pin.title, &pin.tip).map(str::to_owned);
                    Some((proxy, tip))
                })
                .collect()
        };
        for (proxy, tip) in updates {
            proxy.set_tooltip_text(tip.as_deref().map(c_text));
        }
    }

    /// Places the reader under a small narrow table and grows the table if needed.
    pub fn place_reader(&self) {
        let reader = self.host().and_then(|h| h.reader());
        let reader_visible = reader.as_ref().is_some_and(WidgetExt::get_visible);
        let scale = self.host_text_scale();

        let (geometry_width, narrow, small) = {
            let state = self.imp().state.borrow();
            let Some(geometry) = &state.geometry else { return };
            (geometry.width, state.narrow, state.small)
        };
        let reader_height = if narrow && small && reader_visible {
            reader.as_ref().map_or(0.0, |r| f64::from(r.measure(gtk::Orientation::Vertical, geometry_width as i32).1))
        } else {
            0.0
        };
        let resize = {
            let mut state = self.imp().state.borrow_mut();
            let Some(geometry) = &state.geometry else { return };
            let pure_machine_items: Vec<(String, [crate::logic::messages::round_table::MachineLabelItem; 2])> =
                state.machine_items.iter().map(|(id, [a, b])| (id.clone(), [a.item.clone(), b.item.clone()])).collect();
            let (new_top, new_extra) = reader_layout(
                geometry,
                narrow,
                small,
                reader_visible,
                &pure_machine_items,
                &state.labels,
                state.key.as_ref().map(|k| &k.plan),
                reader_height,
                state.reader_top,
                state.reader_extra,
                scale,
            );
            state.reader_top = new_top;
            let changed = new_extra != state.reader_extra;
            if changed {
                state.reader_extra = new_extra;
            }
            changed
        };
        if resize {
            let weak_canvas = self.canvas().downgrade();
            glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
                guard((), || {
                    if let Some(canvas) = weak_canvas.upgrade() {
                        canvas.queue_resize();
                    }
                });
                glib::ControlFlow::Break
            });
        }
    }

    fn child_position(&self, widget: &gtk::Widget) -> gdk::Rectangle {
        let center = self.center();
        let reader = self.host().and_then(|h| h.reader());
        let state = self.imp().state.borrow();
        let geometry = state.geometry.as_ref();

        if widget == center.upcast_ref::<gtk::Widget>() {
            let width = widget.measure(gtk::Orientation::Horizontal, -1).1;
            let height = widget.measure(gtk::Orientation::Vertical, width).1;
            let (x, y) = match geometry {
                Some(g) => (
                    py::round_half_even(g.cx - f64::from(width) / 2.0) as i32,
                    py::round_half_even(g.cy - f64::from(height) / 2.0) as i32,
                ),
                None => (0, 0),
            };
            return gdk::Rectangle::new(x, y, width, height);
        }
        if reader.as_ref().is_some_and(|r| r == widget) {
            if let Some(g) = geometry {
                let width = py::round_half_even(g.width) as i32;
                let height = widget.measure(gtk::Orientation::Vertical, width).1;
                return gdk::Rectangle::new(0, state.reader_top, width, height);
            }
            return gdk::Rectangle::new(0, 0, 0, 0);
        }
        let Some(g) = geometry else {
            return gdk::Rectangle::new(0, 0, 0, 0);
        };
        if let Some(proxy) = widget.downcast_ref::<MessageProxy>()
            && let Some(key) = proxy.key()
        {
            match key {
                ProxyKey::Pin(seat_id) => {
                    if let Some(&idx) = state.pin_index.get(&seat_id)
                        && let Some(&angle) = g.angles.get(idx)
                    {
                        let (x, y) = g.point(g.seat_radius, angle);
                        return gdk::Rectangle::new(
                            py::round_half_even(x - 20.0) as i32,
                            py::round_half_even(y - 20.0) as i32,
                            40,
                            40,
                        );
                    }
                }
                ProxyKey::Chord(_) => {
                    if let Some((x, y, w, h)) = proxy.bounds() {
                        return gdk::Rectangle::new(x, y, w, h);
                    }
                }
            }
        }
        gdk::Rectangle::new(0, 0, 0, 0)
    }

    /// The host draws the center again after this layout.
    fn report_size(&self) {
        when_idle(self, |table| {
            if let Some(host) = table.host() {
                host.table_size_changed();
            }
        });
    }

    /// Reports the size after the next layout, also when it is the same.
    pub fn report_next_size(&self) {
        self.imp().reports_next_size.set(true);
        self.canvas().queue_resize();
    }

    fn allocated(&self, width: i32, height: i32) {
        if self.imp().reports_next_size.take() {
            self.report_size();
        }
        let changed = {
            let mut state = self.imp().state.borrow_mut();
            if (width, height) == state.size {
                false
            } else {
                state.size = (width, height);
                true
            }
        };
        if changed {
            for callback in self.finish_move() {
                callback();
            }
            self.layout_table(false);
        }
    }

    /// The chords of a seat ordered for arrow keys.
    pub fn seat_chords(&self, seat_id: &str) -> Vec<PairKey> {
        let state = self.imp().state.borrow();
        let Some(geometry) = &state.geometry else { return Vec::new() };
        seat_chords(seat_id, &geometry.ids, &state.chords, &state.chord_keys)
    }

    /// Moves focus inside the table on arrow keys, Home, or End.
    pub fn step_focus(&self, key: &ProxyKey, step: TableStep) {
        let target_proxy = {
            let mut state = self.imp().state.borrow_mut();
            let seats: Vec<String> = state.view.as_ref().map_or_else(Vec::new, |v| v.seated.clone());
            let result = step_focus(key, step, &seats, &state.chords, &state.chord_keys, state.chord_from.as_deref());
            state.chord_from = result.chord_from;
            result.target.and_then(|k| state.proxies.get(&k).cloned())
        };
        if let Some(proxy) = target_proxy {
            proxy.grab_focus();
        }
    }

    /// Pointer hit test: pins, then shown labels, then chords within 7 px.
    pub fn hit(&self, x: f64, y: f64) -> (Option<String>, Option<PairKey>) {
        let state = self.imp().state.borrow();
        let Some(geometry) = &state.geometry else { return (None, None) };
        hit_test(geometry, &state.labels, &state.label_order, &state.chords, &state.chord_keys, x, y)
    }

    pub fn pointer_moved(&self, x: f64, y: f64) {
        let (seat, chord) = self.hit(x, y);
        let changed = {
            let mut state = self.imp().state.borrow_mut();
            if (seat.as_ref(), chord.as_ref()) != (state.hover.seat.as_ref(), state.hover.chord.as_ref()) {
                state.hover.seat = seat;
                state.hover.chord = chord;
                true
            } else {
                false
            }
        };
        if changed {
            self.changed();
        }
    }

    pub fn pointer_left(&self) {
        let changed = {
            let mut state = self.imp().state.borrow_mut();
            if state.hover.seat.is_some() || state.hover.chord.is_some() {
                state.hover.seat = None;
                state.hover.chord = None;
                true
            } else {
                false
            }
        };
        if changed {
            self.changed();
        }
    }

    pub fn clicked(&self, n_press: i32, x: f64, y: f64) {
        if n_press != 1 {
            return;
        }
        let (seat, chord) = self.hit(x, y);
        if let Some(seat) = seat {
            let proxy = self.proxy(&ProxyKey::Pin(seat.clone()));
            if let Some(proxy) = proxy {
                proxy.grab_focus();
            }
            self.activate_item(&ProxyKey::Pin(seat));
        } else if let Some(chord) = chord {
            self.activate_item(&ProxyKey::Chord(chord));
        } else if let Some(host) = self.host() {
            host.close_thread();
        }
    }

    /// Opens the thread of a pin or chord, or goes back when activating the already-open item.
    pub fn activate_item(&self, key: &ProxyKey) {
        let Some(host) = self.host() else { return };
        let wanted = match key {
            ProxyKey::Pin(seat_id) => Thread::Session(seat_id.clone()),
            ProxyKey::Chord(pair_key) => Thread::Pair(pair_key.clone()),
        };
        if host.thread().as_ref() == Some(&wanted) {
            host.back_thread();
        } else {
            host.open_thread(wanted);
        }
    }

    fn disc_tooltip(&self, x: i32, y: i32, tooltip: &gtk::Tooltip) -> bool {
        let state = self.imp().state.borrow();
        let (Some(tip), Some(g)) = (&state.disc_tip, &state.geometry) else {
            return false;
        };
        if !g.has_disc() || hypot(&[f64::from(x) - g.cx, f64::from(y) - g.cy]) > g.disc_radius {
            return false;
        }
        tooltip.set_text(Some(c_text(tip)));
        true
    }

    fn proxy_focus(&self, proxy: &MessageProxy, entered: bool) {
        let Some(key) = proxy.key() else { return };
        let (label_update, has_geometry) = {
            let mut state = self.imp().state.borrow_mut();
            let mut label_update = None;
            if entered {
                match &key {
                    ProxyKey::Pin(seat_id) => state.hover.focus = Some(seat_id.clone()),
                    ProxyKey::Chord(pair_key) => {
                        state.hover.chord_focus = Some(pair_key.clone());
                        let pending = state.chord_from.take();
                        let base_name = proxy.accessible_name();
                        if let Some(from) = pending
                            && (from == pair_key.0 || from == pair_key.1)
                        {
                            state.chord_from = Some(from.clone());
                            let seats = state.view.as_ref().map_or(&[][..], |v| v.seated.as_slice());
                            let chords = seat_chords(&from, seats, &state.chords, &state.chord_keys);
                            label_update = Some(chord_focus_label(&base_name, pair_key, Some(&from), &chords));
                        } else {
                            label_update = Some(base_name);
                        }
                    }
                }
                state.last_focus = Some(key.clone());
            } else {
                match &key {
                    ProxyKey::Pin(seat_id) if state.hover.focus.as_deref() == Some(seat_id.as_str()) => {
                        state.hover.focus = None;
                    }
                    ProxyKey::Chord(pair_key) if state.hover.chord_focus.as_ref() == Some(pair_key) => {
                        state.hover.chord_focus = None;
                    }
                    _ => {}
                }
            }
            (label_update, state.geometry.is_some())
        };
        if let Some(label) = label_update {
            proxy.set_accessible_label_only(&label);
        }
        if has_geometry {
            self.place_labels(true);
        }
        if self.proxy(&key).is_none() {
            // The reply took this seat or line away, and GTK is giving its focus to the next widget, which can be the button in the center. 1.26.0 draws
            // the center again now, which frees that button, and the program ends. The window draws it at the end of its update.
            return self.canvas().queue_draw();
        }
        self.changed();
    }

    pub fn changed(&self) {
        self.canvas().queue_draw();
        if let Some(host) = self.host() {
            host.render_center();
        }
    }

    // -----------------------------------------------------------------------
    // Motion
    // -----------------------------------------------------------------------

    fn ensure_tick(&self) {
        if self.imp().tick_id.borrow().is_some() {
            return;
        }
        let weak = self.downgrade();
        let id = self.add_tick_callback(move |_, _| {
            let Some(table) = weak.upgrade() else { return glib::ControlFlow::Break };
            if guard(false, || table.step_motion()) {
                glib::ControlFlow::Continue
            } else {
                table.imp().tick_id.replace(None);
                glib::ControlFlow::Break
            }
        });
        self.imp().tick_id.replace(Some(id));
    }

    /// One step of the seat move, the flights, and the arrival rings. False when nothing moves any more.
    pub fn step_motion(&self) -> bool {
        let now = self.now_us();
        let started = self.imp().state.borrow().active_move.as_ref().map(|active| active.start_us);
        if let Some(start_us) = started {
            let elapsed = (now - start_us) as f64 / 1000.0;
            let mut callbacks = Vec::new();
            if let Some(active) = &mut self.imp().state.borrow_mut().active_move {
                if elapsed >= 300.0 && !active.rebuilt {
                    active.rebuilt = true;
                    callbacks = std::mem::take(&mut active.after);
                }
                active.is_ending = elapsed >= 500.0;
            }
            for callback in callbacks {
                callback();
            }
            // A callback can start another move, which goes on.
            self.imp().state.borrow_mut().active_move.take_if(|active| active.is_ending);
        }
        let mut state = self.imp().state.borrow_mut();
        let TableState { flights, rings, send_until, .. } = &mut *state;
        let is_live = tick_flights_and_rings(flights, rings, send_until, now);
        let is_moving = state.active_move.is_some();
        drop(state);
        self.canvas().queue_draw();
        is_live || is_moving
    }

    fn finish_move(&self) -> Vec<AfterMove> {
        self.imp().state.borrow_mut().active_move.take().map_or_else(Vec::new, |m| m.after)
    }

    /// Stops all active motion and drops pending `after` callbacks without running them.
    pub fn stop_motion(&self) {
        let _ = self.finish_move();
        {
            let mut state = self.imp().state.borrow_mut();
            state.flights.clear();
            state.rings.clear();
            state.send_until.clear();
        }
        let tick = self.imp().tick_id.take();
        if let Some(tick) = tick {
            tick.remove();
        }
        self.canvas().queue_draw();
    }

    /// Starts one flight light per arrival along its chord, 150 ms apart.
    pub fn fly(&self, records: &[Message]) {
        if !animations_enabled(self) || !self.is_mapped() {
            return;
        }
        let now = self.now_us();
        {
            let mut state = self.imp().state.borrow_mut();
            let TableState { flights, send_until, chord_keys, .. } = &mut *state;
            enqueue_flights(flights, send_until, records, chord_keys, now);
        }
        self.ensure_tick();
        self.canvas().queue_draw();
    }

    // -----------------------------------------------------------------------
    // Drawing
    // -----------------------------------------------------------------------

    pub fn draw(&self, snapshot: &gtk::Snapshot) {
        let Some(host) = self.host() else { return };
        let palette = host.palette();
        let default_hue = host.machine_hue(0);
        let text_scale = host.text_scale();
        let thread = host.thread();
        let lit_counts = self.thread_counts_cached();
        let now_us = self.now_us();

        let state = self.imp().state.borrow();
        let (Some(geometry), Some(view)) = (&state.geometry, &state.view) else {
            return;
        };
        if geometry.machines.is_empty() {
            return;
        }
        let hl = highlight_state(&state.hover, thread.as_ref(), &state.flights, now_us);
        let labels_gen = state.labels_gen;
        let crossings_memo = &self.imp().crossings_memo;
        let crossings = |hot_keys: &HashSet<PairKey>| -> Rc<PlateCrossings> {
            if let Some(cached) = crossings_memo.borrow().as_ref()
                && cached.labels_gen == labels_gen
                && cached.hot_keys == *hot_keys
            {
                return Rc::clone(&cached.crossings);
            }
            let computed = Rc::new(plate_crossings(
                &geometry.ids,
                &state.labels,
                &state.pin_texts,
                &state.chords,
                &state.chord_keys,
                hot_keys,
                text_scale,
            ));
            crossings_memo.replace(Some(CrossingsMemo {
                labels_gen,
                hot_keys: hot_keys.clone(),
                crossings: Rc::clone(&computed),
            }));
            computed
        };
        let pin_focused = |seat_id: &str| -> bool {
            state.proxies.get(&ProxyKey::Pin(seat_id.into())).is_some_and(WidgetExt::has_focus)
        };
        let chord_focused = |pair_key: &PairKey| -> bool {
            state.proxies.get(&ProxyKey::Chord(pair_key.clone())).is_some_and(WidgetExt::has_focus)
        };
        let ctx = DrawContext {
            widget: self.upcast_ref(),
            geometry,
            machines: &view.machines,
            pins: &state.pins,
            chords: &state.chords,
            chord_keys: &state.chord_keys,
            labels: &state.labels,
            label_order: &state.label_order,
            machine_items: &state.machine_items,
            machine_info: &state.machine_info,
            key: state.key.as_ref(),
            hover: &state.hover,
            thread: thread.as_ref(),
            lit_counts: lit_counts.as_deref(),
            largest_lit: lit_counts.iter().flat_map(|counts| counts.values()).copied().max().unwrap_or(0),
            flights: &state.flights,
            rings: &state.rings,
            send_until: &state.send_until,
            move_start_us: state.active_move.as_ref().map(|m| m.start_us),
            move_previous: state.active_move.as_ref().map(|m| &m.previous),
            palette: &palette,
            default_hue: &default_hue,
            text_scale,
            now_us,
            icons: &self.imp().icons,
            pin_focused: &pin_focused,
            chord_focused: &chord_focused,
            crossings: &crossings,
        };
        draw_table(&ctx, snapshot, &hl);
    }
}
