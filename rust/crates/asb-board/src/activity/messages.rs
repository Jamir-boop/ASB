//! The Messages window: the round table of the machine group, and the ledger or a thread.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gdk, glib, graphene};
use serde_json::json;

use super::layouts::{CapLayout, LedgerStack};
use super::ledger::Ledger;
use super::strip::StripHost;
use super::table::{RoundTable, TableHost};
use super::thread_list::ThreadPage;
use super::window::{ActivitySpec, ActivityStart, ActivityWindow, ActivityWindowImpl, EscapeCursor};
use crate::logic::activity_text::{ActivityPalette, MESSAGE_PERIODS};
use crate::logic::messages::round_table::ProxyKey;
use crate::logic::messages::strip::StripState;
use crate::logic::messages::thread_list::{page_step, pin_goal};
use crate::logic::messages::threads::Thread;
use crate::logic::messages::window::{
    Navigation, OpenThread, breakpoints, no_reply, palette_css, px, selected_ids, step_text, thread_head, time_steps,
    time_thread,
};
use crate::logic::messages::{
    MESSAGE_SEATS, Message, MessagesReply, MessagesView, PairKey, Status, message_arrivals, message_reply_key,
    messages_view,
};
use crate::logic::row::{BadReply, Row, RowRead};
use crate::logic::{messages::status_colors::status_text_on, py};
use crate::net::NO_THREAD;
use crate::net::request::{Method, Reply, RequestError};
use crate::ui::callback::{guard, print_error};
use crate::ui::helpers::{c_text, set_accessible_label, set_css_class};
use crate::ui::requests::request_async;

pub const MESSAGES_SPEC: ActivitySpec = ActivitySpec {
    kind: "messages",
    title: "Messages",
    route: "/api/activity/messages",
    periods: &MESSAGE_PERIODS,
    default_period: "24h",
    default_size: (968, 760),
    poll_seconds: 15,
};

/// What a stacked page scrolls to
enum PageTarget {
    ThreadHead,
    Pins(Vec<String>),
}

/// A handler that runs on each layout of a frame clock, after the one of GTK
#[derive(Default)]
pub(super) struct LayoutWatch(RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>);

impl LayoutWatch {
    pub(super) fn is_set(&self) -> bool {
        self.0.borrow().is_some()
    }

    /// The handler of the crate for this signal runs before GTK, so the signal is connected by its name.
    pub(super) fn start(&self, clock: &gdk::FrameClock, work: impl Fn(&gdk::FrameClock) + 'static) {
        self.stop();
        let weak = clock.downgrade();
        let handler = clock.connect_local("layout", true, move |_| {
            guard((), || {
                if let Some(clock) = weak.upgrade() {
                    work(&clock);
                }
            });
            None
        });
        self.0.replace(Some((clock.clone(), handler)));
        clock.request_phase(gdk::FrameClockPhase::LAYOUT);
    }

    pub(super) fn stop(&self) {
        if let Some((clock, handler)) = self.0.take() {
            clock.disconnect(handler);
        }
    }
}

/// The boxes of the three layouts
pub struct Layout {
    pub left: gtk::Box,
    pub wide: gtk::Box,
    pub ledger: LedgerStack,
    pub stats_scroll: gtk::ScrolledWindow,
    pub narrow_box: gtk::Box,
    pub narrow_scroll: gtk::ScrolledWindow,
    pub head_box: gtk::Box,
    pub head_messages: gtk::Box,
    cap: CapLayout,
    narrow: adw::Breakpoint,
    small: adw::Breakpoint,
}

pub struct MessagesWindow {
    this: Weak<Self>,
    base: Rc<ActivityWindow>,
    pub table: RoundTable,
    pub reader: gtk::Box,
    pub layout: Layout,
    pub stats: Ledger,
    pub page: ThreadPage,
    page_watch: LayoutWatch,
    outer_watch: LayoutWatch,
    /// The scroll that the stacked page was too short for, until the reply of the thread is there, with the generation of that thread
    outer_goal: Cell<Option<(u64, f64)>>,
    scale_applied: Cell<f64>,
    pub(crate) palette_failed: Cell<bool>,
    reply: RefCell<Option<Rc<MessagesReply>>>,
    /// Changes with each reply
    revision: Cell<u64>,
    /// The messages of the reply for the table, made on their first use
    messages: RefCell<Option<Rc<Vec<Message>>>>,
    /// The reply that the widgets show
    rendered: RefCell<Option<Rc<Row>>>,
    view: RefCell<Option<Rc<MessagesView>>>,
    pub(super) navigation: RefCell<Navigation>,
    /// The session and the title of a request that waits for the first reply
    pending_session: RefCell<Option<(String, String)>>,
}

fn build_layout(table: &RoundTable, stats: &Ledger, page: &ThreadPage, scale: f64) -> Layout {
    let left = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).build();
    left.append(table);
    let ledger = LedgerStack::new();
    let stack = ledger.upcast_ref::<gtk::Stack>();
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    stack.set_transition_duration(200);
    stack.set_vhomogeneous(false);
    stack.set_hhomogeneous(true);
    stack.set_interpolate_size(false);
    ledger.add_css_class("asb-msg-ledger");
    ledger.set_size_request(px(scale, 340), -1);
    set_accessible_label(&ledger, "Message statistics");
    let scrolled = |child: &gtk::Box| {
        gtk::ScrolledWindow::builder().child(child).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build()
    };
    let stats_scroll = scrolled(&stats.root);
    stack.add_named(&stats_scroll, Some("stats"));
    stack.add_named(&page.root, Some("thread"));
    let wide = gtk::Box::builder().vexpand(true).build();
    wide.append(&left);
    wide.append(&ledger);
    let narrow_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    // The stacked Messages head: at most 340 px times the text scale wide, at the left edge.
    let head_box = gtk::Box::new(gtk::Orientation::Horizontal, 32);
    let head_messages = gtk::Box::builder().hexpand(true).build();
    let cap = CapLayout::new(Some(px(scale, 340)));
    head_messages.set_layout_manager(Some(cap.clone()));
    head_box.append(&head_messages);
    narrow_box.append(&head_box);
    let narrow_scroll = scrolled(&narrow_box);
    narrow_scroll.set_visible(false);
    let [narrow, small] = conditions(scale).map(adw::Breakpoint::new);
    Layout { left, wide, ledger, stats_scroll, narrow_box, narrow_scroll, head_box, head_messages, cap, narrow, small }
}

fn conditions(scale: f64) -> [adw::BreakpointCondition; 2] {
    breakpoints(scale).map(|text| adw::BreakpointCondition::parse(&text).expect("a width in px is a condition"))
}

impl MessagesWindow {
    pub fn new(start: ActivityStart) -> Rc<Self> {
        let base = ActivityWindow::new(MESSAGES_SPEC, start);
        let scale = base.text_scale();
        base.window().set_size_request(480, 420);
        let window = Rc::new_cyclic(|this: &Weak<Self>| {
            let table = RoundTable::new(this.clone());
            // The reader under a small table stands in the table, directly under the drawn table and above the key line.
            let reader = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(3).visible(false).build();
            reader.add_css_class("asb-msg-reader");
            table.add_overlay(&reader);
            let stats = Ledger::new(this, scale);
            let page = ThreadPage::new(this, scale);
            let layout = build_layout(&table, &stats, &page, scale);
            Self {
                this: this.clone(),
                base,
                table,
                reader,
                layout,
                stats,
                page,
                page_watch: LayoutWatch::default(),
                outer_watch: LayoutWatch::default(),
                outer_goal: Cell::default(),
                scale_applied: Cell::new(scale),
                palette_failed: Cell::new(false),
                reply: RefCell::default(),
                revision: Cell::default(),
                messages: RefCell::default(),
                rendered: RefCell::default(),
                view: RefCell::default(),
                navigation: RefCell::default(),
                pending_session: RefCell::default(),
            }
        });
        window.connect();
        window
    }

    fn connect(&self) {
        let (base, layout) = (&self.base, &self.layout);
        base.data_page().append(&layout.wide);
        base.data_page().append(&layout.narrow_scroll);
        for breakpoint in [&layout.narrow, &layout.small] {
            base.window().add_breakpoint(breakpoint.clone());
        }
        let changed = self.call(Self::breakpoint_changed);
        base.window().connect_current_breakpoint_notify(move |_| changed());
        // The strips can ask for the text scale only now.
        self.stats.count_strip.set_scale();
        self.page.strip.set_scale();
        self.set_narrow(false);
        self.set_columns(false);

        let keys = gtk::EventControllerKey::new();
        let this = self.this.clone();
        keys.connect_key_pressed(move |_, key, _, state| {
            guard(false, || this.upgrade().is_some_and(|window| window.window_key(key, state))).into()
        });
        base.window().add_controller(keys);
        for (trigger, is_up) in [("<Alt>Up", true), ("<Alt>Down", false)] {
            let step = self.call(move |window| window.step_time(is_up, None));
            let this = self.this.clone();
            let is_open = move || {
                let window = this.upgrade();
                window.is_some_and(|window| matches!(window.open_thread_kind(), Some(Thread::Time(..))))
            };
            base.add_window_shortcut(trigger, step, Some(Box::new(is_open)));
        }
        let mouse_back = gtk::GestureClick::builder().button(8).build();
        let back = self.call(Self::back_thread);
        mouse_back.connect_pressed(move |_, _, _, _| back());
        base.window().add_controller(mouse_back);

        // A page that is too short stands at its end, also after GTK cuts the value again. Another place is a scroll of the user, which wins.
        let scrolled = self.call(|window| {
            let adjustment = window.layout.narrow_scroll.vadjustment();
            if adjustment.value() + adjustment.page_size() < adjustment.upper() {
                window.outer_goal.take();
            }
        });
        layout.narrow_scroll.vadjustment().connect_value_changed(move |_| scrolled());

        let delegate: Weak<dyn ActivityWindowImpl> = self.this.clone();
        base.set_delegate(delegate);
        base.apply_current_palette();
    }

    /// The work for a callback of a widget, while this window is there
    pub(super) fn call(&self, work: impl Fn(&Self) + 'static) -> impl Fn() + 'static {
        call(&self.this, work)
    }

    pub(super) fn weak(&self) -> Weak<Self> {
        self.this.clone()
    }

    pub fn base(&self) -> &Rc<ActivityWindow> {
        &self.base
    }

    /// The reply of the period now. `None` until its first one.
    pub(super) fn reply(&self) -> Option<Rc<MessagesReply>> {
        self.reply.borrow().clone().filter(|_| self.base.data().is_some())
    }

    pub(super) fn loaded_reply(&self) -> Result<Rc<MessagesReply>, BadReply> {
        self.reply().ok_or_else(no_reply)
    }

    pub fn view(&self) -> Option<Rc<MessagesView>> {
        self.view.borrow().clone()
    }

    pub fn thread(&self) -> Option<OpenThread> {
        self.navigation.borrow().current.clone()
    }

    /// The threads below the open one, for Back
    pub fn stack(&self) -> Vec<OpenThread> {
        self.navigation.borrow().stack.iter().map(|history| history.open.clone()).collect()
    }

    /// A handler waits for the next layout.
    pub fn is_watching_layout(&self) -> bool {
        self.page_watch.is_set() || self.outer_watch.is_set() || self.page.is_watching_layout()
    }

    pub(super) fn open_thread_kind(&self) -> Option<Thread> {
        self.navigation.borrow().current.as_ref().map(|open| open.thread.clone())
    }

    /// The time of the reply, or of this PC
    pub(super) fn now_ms(&self) -> Result<f64, BadReply> {
        let time = self.loaded_reply()?.now_ms.filter(|time| *time != 0.0);
        Ok(time.unwrap_or_else(|| self.base.now_ms() as f64))
    }

    // Layout.
    fn table_cap(&self) -> Option<i32> {
        (!self.is_small()).then(|| px(self.base.text_scale(), 340))
    }

    fn is_small(&self) -> bool {
        self.base.window().current_breakpoint().as_ref() == Some(&self.layout.small)
    }

    /// A new text scale: the breakpoints, the ledger width, the table, and the ledger follow it at once.
    fn apply_text_scale(&self) -> Result<(), BadReply> {
        let scale = self.base.text_scale();
        self.scale_applied.set(scale);
        let [narrow, small] = conditions(scale);
        self.layout.narrow.set_condition(Some(&narrow));
        self.layout.small.set_condition(Some(&small));
        if !self.table.narrow() {
            self.layout.ledger.set_size_request(px(scale, 340), -1);
        }
        self.layout.cap.set_cap(self.table_cap());
        self.layout.head_messages.queue_resize();
        if let Some(view) = self.view() {
            self.render_ledger(&[], false)?;
            self.table.update(view, false, Vec::new(), false);
            self.render_center()?;
        }
        Ok(())
    }

    fn breakpoint_changed(&self) {
        let current = self.base.window().current_breakpoint();
        let is_narrow = current.as_ref() == Some(&self.layout.narrow);
        let is_stacked = is_narrow || self.is_small();
        // Below 640 px the Messages section fills the width less its margins; the 340 px cap stays only from 640 px.
        self.layout.cap.set_cap(self.table_cap());
        self.layout.head_messages.queue_resize();
        if !is_stacked {
            self.set_top(false);
        }
        self.set_narrow(is_stacked);
        self.set_columns(is_narrow);
        if is_stacked {
            self.set_top(true);
        }
    }

    /// In each stacked layout the Messages section (the total, the status bar, and the legend) stands above the table.
    fn set_top(&self, is_top: bool) {
        let (section, head) = (&self.stats.messages_section, &self.layout.head_messages);
        let parent = section.parent().and_downcast::<gtk::Box>();
        if is_top == (parent.as_ref() == Some(head)) {
            return;
        }
        if let Some(parent) = parent {
            parent.remove(section);
        }
        if is_top {
            head.append(section);
        } else {
            self.stats.first_column.prepend(section);
        }
        set_css_class(section, "asb-msg-top", is_top);
        // Recent is then the first section of the ledger: no rule over it.
        set_css_class(&self.stats.recent_section, "asb-msg-section-rule", !is_top);
    }

    /// Below 900 px: one vertical scroll with the table, the reader, and the ledger.
    fn set_narrow(&self, is_narrow: bool) {
        let layout = &self.layout;
        self.table.set_narrow(is_narrow);
        let boxes = [&layout.wide, &layout.narrow_box];
        let (target, source) = if is_narrow { (boxes[1], boxes[0]) } else { (boxes[0], boxes[1]) };
        self.table.set_reader_extra(0);
        for widget in [layout.left.upcast_ref::<gtk::Widget>(), layout.ledger.upcast_ref()] {
            if widget.parent().as_ref() == Some(source.upcast_ref()) {
                source.remove(widget);
            }
            if widget.parent().is_none() {
                target.append(widget);
            }
        }
        layout.left.set_vexpand(!is_narrow);
        layout.ledger.set_hexpand(is_narrow);
        layout.ledger.set_size_request(if is_narrow { -1 } else { px(self.base.text_scale(), 340) }, -1);
        set_css_class(&layout.ledger, "asb-msg-edge", !is_narrow);
        for scroll in [&layout.stats_scroll, &self.page.scroll] {
            let vertical = if is_narrow { gtk::PolicyType::Never } else { gtk::PolicyType::Automatic };
            scroll.set_policy(gtk::PolicyType::Never, vertical);
            scroll.set_propagate_natural_height(is_narrow);
        }
        layout.wide.set_visible(!is_narrow);
        layout.narrow_scroll.set_visible(is_narrow);
        if self.base.window().is_mapped() && self.base.stack().visible_child_name().as_deref() == Some("data") {
            // The reader breaks a route by the width of the table, so it waits for the first layout in the new place. 1.26.0 only waits for an idle, and
            // is so slow there that the layout comes first.
            self.table.report_next_size();
        } else {
            self.table.canvas().queue_resize();
            glib::idle_add_local_once(self.call(TableHost::table_size_changed));
        }
    }

    /// From 640 to 899 px the ledger shows two columns; the right column starts without a rule.
    fn set_columns(&self, has_two: bool) {
        let (stats, head) = (&self.stats, &self.layout.head_box);
        let recent = &stats.recent_section;
        let target = if has_two { head } else { &stats.first_column };
        let parent = recent.parent().and_downcast::<gtk::Box>();
        if parent.as_ref() != Some(target) {
            if let Some(parent) = parent {
                parent.remove(recent);
            }
            recent.set_hexpand(has_two);
            set_css_class(recent, "asb-msg-top", has_two);
            if has_two {
                recent.set_valign(gtk::Align::Start);
                recent.remove_css_class("asb-msg-section-rule");
                head.append(recent);
            } else {
                recent.insert_before(&stats.first_column, Some(&stats.busiest_section));
                set_css_class(recent, "asb-msg-section-rule", !self.table.narrow());
            }
        }
        head.set_homogeneous(has_two);
        let across = if has_two { gtk::Orientation::Horizontal } else { gtk::Orientation::Vertical };
        stats.root.set_orientation(across);
        stats.root.set_homogeneous(has_two);
        stats.root.set_spacing(if has_two { 32 } else { 0 });
        set_css_class(&stats.machines_section, "asb-msg-section-rule", !has_two);
        set_css_class(&stats.busiest_section, "asb-msg-section-rule", !has_two);
    }

    // Data.
    fn take_reply(&self, reply: MessagesReply) -> Option<Rc<MessagesReply>> {
        self.revision.set(self.revision.get() + 1);
        self.messages.take();
        self.reply.replace(Some(Rc::new(reply)))
    }

    /// A new selection: seat it, and redraw the table and the center.
    fn update_view(&self) -> Result<(), BadReply> {
        let Some(reply) = self.reply() else { return Ok(()) };
        let view = self.make_view(&reply);
        self.table.update(view, true, Vec::new(), true);
        self.render_center()
    }

    fn make_view(&self, reply: &MessagesReply) -> Rc<MessagesView> {
        let selected = selected_ids(self.open_thread_kind().as_ref());
        let view = Rc::new(messages_view(reply, &selected, MESSAGE_SEATS));
        self.view.replace(Some(view.clone()));
        view
    }

    fn read(&self, route: String, done: impl FnOnce(&Self, Result<Row, String>) + 'static) {
        if let Some(fetch) = self.base.sync_fetch() {
            return done(self, fetch(&route));
        }
        let this = self.this.clone();
        let finish = move |outcome: Result<Reply, RequestError>, _| {
            if let Some(window) = this.upgrade() {
                let outcome = match outcome {
                    Ok(Reply::Data(data)) => Ok(data),
                    Ok(Reply::NotModified) => Err(String::new()),
                    Err(error) => Err(error.text),
                };
                done(&window, outcome);
            }
        };
        // The default priority, as the reply of the window.
        if request_async(self.base.base(), route, Method::GET, None, None, glib::Priority::DEFAULT, finish).is_err() {
            print_error(format!("RuntimeError: {NO_THREAD}"));
        }
    }

    // The thread.
    pub(super) fn is_missing(&self, open: &OpenThread) -> bool {
        self.view().is_some_and(|view| open.is_missing(&view))
    }

    /// Opens a thread. With `toggle`, the thread that is already open closes.
    pub fn open(&self, next: OpenThread, toggle: bool, replace: bool) -> Result<(), BadReply> {
        if self.reply().is_none() {
            return Ok(());
        }
        let current = self.open_thread_kind();
        if toggle && current.as_ref() == Some(&next.thread) {
            return self.close();
        }
        let outer = self.layout.narrow_scroll.vadjustment().value();
        let place = self.page.view_place();
        self.navigation.borrow_mut().open(next, replace, place, outer);
        self.page.forget_shown();
        // The ledger page with the Busiest pairs rows goes away: their light ends.
        self.table.set_hover_row(None);
        self.page.reply.take();
        self.update_view()?;
        self.render_thread()?;
        self.page.is_at_bottom.set(true);
        self.fetch_thread()?;
        if current.is_none() {
            self.layout.ledger.upcast_ref::<gtk::Stack>().set_visible_child_name("thread");
        }
        self.scroll_page(PageTarget::ThreadHead);
        Ok(())
    }

    pub fn open_kind(&self, thread: Thread, toggle: bool) {
        print_failure(self.open(OpenThread::new(thread, String::new(), None), toggle, false));
    }

    pub(super) fn open_message(&self, pair: PairKey, id: String) {
        print_failure(self.open(OpenThread::new(Thread::Pair(pair), String::new(), Some(id)), true, false));
    }

    fn close(&self) -> Result<(), BadReply> {
        let Some(open) = self.thread() else { return Ok(()) };
        self.navigation.borrow_mut().stack.clear();
        self.page.stop_steps();
        self.navigation.borrow_mut().close();
        self.page.reply.take();
        self.update_view()?;
        self.layout.ledger.upcast_ref::<gtk::Stack>().set_visible_child_name("stats");
        self.scroll_page(PageTarget::Pins(selected_ids(Some(&open.thread))));
        Ok(())
    }

    /// A count strip bucket opens its hour or day as a time thread, stacked like the other threads; from the strip or the step buttons of a time
    /// thread (`replace`) it shows in place of that thread. The open bucket and a bucket with no message do nothing.
    pub fn open_bucket(&self, index: usize, replace: bool) -> Result<(), BadReply> {
        let Some(reply) = self.reply() else { return Ok(()) };
        let Some(thread) = time_thread(&reply, index)? else { return Ok(()) };
        let current = self.open_thread_kind();
        if current.as_ref() == Some(&thread) {
            return Ok(());
        }
        let replace = replace && matches!(current, Some(Thread::Time(..)));
        self.open(OpenThread::new(thread, String::new(), None), false, replace)
    }

    /// Alt+Up, Alt+Down, and the step buttons: the previous or the next bucket with messages, in place.
    pub fn step_time(&self, is_up: bool, button: Option<&gtk::Button>) {
        if !matches!(self.open_thread_kind(), Some(Thread::Time(..))) {
            return;
        }
        let steps = time_steps(&self.page.strip.state());
        let Some(index) = steps[usize::from(!is_up)] else { return };
        if let Err(error) = self.open_bucket(index, true) {
            return print_error(error);
        }
        if button.is_some_and(|button| !button.get_sensitive()) {
            // The focus stays on the pressed button; at an end it moves to the other one.
            let other = if is_up { &self.page.down } else { &self.page.up };
            other.grab_focus();
        }
    }

    /// The strip and the step buttons of a time thread head; the other threads have none.
    fn render_steps(&self, thread: &Thread, reply: &MessagesReply) -> Result<(), BadReply> {
        let page = &self.page;
        let time = if let Thread::Time(start, _) = thread { Some(*start) } else { None };
        page.strip.set_visible(time.is_some());
        page.steps.set_visible(time.is_some());
        let Some(start) = time else {
            page.strip.set_open(None);
            return Ok(());
        };
        page.strip.set_scale();
        page.strip.update(reply)?;
        page.strip.set_open(page.strip.state().buckets.iter().position(|bucket| bucket.start_ms == start));
        if page.strip.has_focus() && page.strip.state().open.is_some() {
            // After a step from the strip the keyboard cursor stays on the open bucket.
            page.strip.focus_entered();
        }
        let state: StripState = page.strip.state();
        let [previous, next] = time_steps(&state);
        for (button, index, is_up) in [(&page.up, previous, true), (&page.down, next, false)] {
            button.set_sensitive(index.is_some());
            let (tooltip, spoken) = step_text(&state, index, is_up)?;
            button.set_tooltip_text(Some(c_text(&tooltip)));
            set_accessible_label(button, &spoken);
        }
        Ok(())
    }

    pub fn back_thread(&self) {
        // Escape closes the window only 400 ms or more after an Escape or Back that closed a thread.
        self.base.set_thread_closed_now();
        print_failure(self.go_back());
    }

    fn go_back(&self) -> Result<(), BadReply> {
        if self.navigation.borrow().stack.is_empty() {
            return self.close();
        }
        self.page.stop_steps();
        let Some(outer) = self.navigation.borrow_mut().back() else { return Ok(()) };
        self.page.reply.take();
        self.page.forget_shown();
        self.page.is_at_bottom.set(self.navigation.borrow().restore.is_none());
        self.update_view()?;
        self.render_thread()?;
        self.fetch_thread()?;
        if self.table.narrow() {
            self.restore_outer_scroll(outer);
        }
        Ok(())
    }

    /// Scrolls the stacked page after its next layout, when it has its new height, and before its paint. 1.26.0 waits for an idle. When its redraw is
    /// slow, it paints one frame at the old place. A page that is too short with no reply yet gets its place again with the reply.
    fn restore_outer_scroll(&self, outer: f64) {
        let generation = self.navigation.borrow().generation;
        let restore = move |window: &Self| {
            let adjustment = window.layout.narrow_scroll.vadjustment();
            adjustment.set_value(outer);
            let is_cut = adjustment.value() < outer && window.page.reply.borrow().is_none();
            window.outer_goal.set(is_cut.then_some((generation, outer)));
        };
        let Some(clock) = self.base.window().frame_clock() else {
            glib::idle_add_local_once(self.call(restore));
            return;
        };
        let this = self.this.clone();
        self.outer_watch.start(&clock, move |_| {
            if let Some(window) = this.upgrade() {
                window.outer_watch.stop();
                restore(&window);
            }
        });
    }

    /// In stacked layouts, after the next layout: the thread head at the top of the view, or the chosen pins in view.
    fn scroll_page(&self, target: PageTarget) {
        let Some(clock) = self.base.window().frame_clock().filter(|_| self.table.narrow()) else { return };
        let (frame, this) = (Cell::new(0), self.this.clone());
        self.page_watch.start(&clock, move |clock| {
            let Some(window) = this.upgrade() else { return };
            frame.set(frame.get() + 1);
            if !window.page_step(&target, frame.get()) {
                return window.page_watch.stop();
            }
            // The next frame: a layout requested in its own layout phase would run again in this frame.
            let clock = clock.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(clock) = clock.upgrade() {
                    clock.request_phase(gdk::FrameClockPhase::LAYOUT);
                }
            });
        });
    }

    fn page_goal(&self, target: &PageTarget) -> Option<f64> {
        let (origin, content) = (graphene::Point::zero(), &self.layout.narrow_box);
        let PageTarget::Pins(pins) = target else {
            return self.page.head.compute_point(content, &origin).map(|point| point.y().into());
        };
        let (geometry, point) = (self.table.geometry()?, self.table.compute_point(content, &origin)?);
        let places = pins.iter().filter_map(|id| {
            let seat = geometry.ids.iter().position(|seat| seat == id)?;
            Some(geometry.point(geometry.seat_radius, *geometry.angles.get(seat)?).1)
        });
        let adjustment = self.layout.narrow_scroll.vadjustment();
        pin_goal(&places.collect::<Vec<_>>(), point.y().into(), adjustment.value(), adjustment.page_size())
    }

    /// The new thread builds its blocks and the reader can change the page height over a few frames: this follows them until the goal is reached
    /// and stays. `false` at the end.
    fn page_step(&self, target: &PageTarget, frame: usize) -> bool {
        let Some(goal) = self.page_goal(target) else { return false };
        let adjustment = self.layout.narrow_scroll.vadjustment();
        let (is_moved, goes_on) =
            page_step(frame, goal, adjustment.value(), adjustment.upper() - adjustment.page_size());
        if is_moved {
            adjustment.set_value(goal);
        }
        goes_on
    }

    /// Show messages of a Board card: the session thread of that seat; before the first reply, after it.
    pub fn show_session(&self, session: &str, title: &str) -> Result<(), BadReply> {
        if self.reply().is_none() {
            self.pending_session.replace(Some((session.into(), title.into())));
            return Ok(());
        }
        self.open(OpenThread::new(Thread::Session(session.into()), title.into(), None), false, false)?;
        if let Some(proxy) = self.table.proxy(&ProxyKey::Pin(session.into())) {
            proxy.grab_focus();
        }
        Ok(())
    }

    /// Escape in steps; Alt+Left goes back from a thread.
    pub fn window_key(&self, key: gdk::Key, state: gdk::ModifierType) -> bool {
        if key == gdk::Key::Escape {
            return self.base.escape_pressed();
        }
        let is_back = matches!(key, gdk::Key::Left | gdk::Key::KP_Left) && state.contains(gdk::ModifierType::ALT_MASK);
        if is_back && self.open_thread_kind().is_some() {
            self.back_thread();
            return true;
        }
        false
    }

    fn render_thread(&self) -> Result<(), BadReply> {
        let (Some(open), Some(view)) = (self.thread(), self.view()) else { return Ok(()) };
        let reply = self.loaded_reply()?;
        let previous = self.navigation.borrow().stack.last().map(|item| item.open.thread.clone());
        let palette = self.base.palette();
        let color = status_text_on(&palette, Status::NotSent, &palette.win);
        let head = thread_head(&open, previous.as_ref(), &reply, &view, &self.base.period(), &color)?;
        let page = &self.page;
        page.route.set_label(c_text(&head.route));
        page.route.set_tooltip_text(Some(c_text(&head.tooltip)));
        page.tip.set_label(&head.tip);
        page.tip.set_visible(matches!(open.thread, Thread::Status(_)));
        self.render_steps(&open.thread, &reply)?;
        page.back.set_tooltip_text(Some(c_text(&format!("{} (Esc)", head.back))));
        set_accessible_label(&page.back, &head.back);
        page.counts.set_markup(&head.markup);
        self.render_thread_list()
    }

    fn fetch_thread(&self) -> Result<(), BadReply> {
        let Some(open) = self.thread() else { return Ok(()) };
        if self.is_missing(&open) {
            let empty = json!({"total": 0, "messages": []}).as_object().cloned();
            self.page.reply.replace(empty.map(Rc::new));
            return self.render_thread_list();
        }
        self.page.error.take();
        let (generation, period) = (self.navigation.borrow().generation, self.base.period());
        let route = open.route(&period);
        self.read(route, move |window, outcome| {
            let is_current = {
                let navigation = window.navigation.borrow();
                let limit = navigation.current.as_ref().map(|current| current.limit);
                navigation.generation == generation && limit == Some(open.limit)
            };
            if window.base.is_closed() || !is_current || period != window.base.period() {
                return;
            }
            let shown = window.page.reply.borrow().clone();
            match outcome {
                Err(_) if shown.is_some() => return,
                Err(error) => {
                    let error = if error.is_empty() { "Cannot load the messages.".into() } else { error };
                    window.page.error.replace(Some(error));
                }
                Ok(data) if shown.is_some_and(|shown| py::equal_maps(&data, &shown)) => return,
                Ok(data) => {
                    window.page.reply.replace(Some(Rc::new(data)));
                }
            }
            print_failure(window.render_thread_list());
            if let Some((_, outer)) = window.outer_goal.take().filter(|(wanted, _)| *wanted == generation) {
                window.restore_outer_scroll(outer);
            }
        });
        Ok(())
    }

    pub fn show_older(&self) {
        self.page.is_at_bottom.set(false);
        if let Some(open) = &mut self.navigation.borrow_mut().current {
            open.ask_for_older();
        }
        print_failure(self.fetch_thread());
    }

    fn time_changed_now(&self) {
        let now = self.base.data().and_then(|data| data.millis("nowMs"));
        if let Some(reply) = self.reply.borrow_mut().as_mut() {
            Rc::make_mut(reply).now_ms = now;
        }
    }
}

/// The work for a callback of a widget, while the window is there
pub(super) fn call(this: &Weak<MessagesWindow>, work: impl Fn(&MessagesWindow) + 'static) -> impl Fn() + 'static {
    let this = this.clone();
    move || {
        guard((), || {
            if let Some(window) = this.upgrade() {
                work(&window);
            }
        });
    }
}

pub(super) fn print_failure(result: Result<(), BadReply>) {
    if let Err(error) = result {
        print_error(error);
    }
}

impl ActivityWindowImpl for MessagesWindow {
    fn render(&self, data: &Rc<Row>, previous: Option<&Rc<Row>>) -> Result<(), BadReply> {
        let before = self.take_reply(MessagesReply::read(data)?);
        let is_shown = match (&*self.rendered.borrow(), &*self.view.borrow()) {
            (Some(rendered), Some(_)) => message_reply_key(rendered)? == message_reply_key(data)?,
            _ => {
                message_reply_key(data)?;
                false
            }
        };
        if is_shown && self.pending_session.borrow().is_none() {
            // The same view: no widget changes and no draw.
            return Ok(());
        }
        self.rendered.replace(Some(data.clone()));
        let Some(reply) = self.reply() else { return Ok(()) };
        let is_live = previous.is_some();
        let before = before.filter(|_| is_live);
        let arrivals: Vec<Message> = message_arrivals(before.as_deref(), &reply).into_iter().cloned().collect();
        let view = self.make_view(&reply);
        self.render_ledger(&arrivals, is_live)?;
        let mut after: Vec<Box<dyn FnOnce()>> = Vec::new();
        if !arrivals.is_empty() {
            let table = self.table.downgrade();
            after.push(Box::new(move || {
                if let Some(table) = table.upgrade() {
                    table.fly(&arrivals);
                }
            }));
        }
        self.table.update(view, is_live, after, false);
        let pending = self.pending_session.take();
        if let Some((session, title)) = pending {
            self.show_session(&session, &title)?;
        } else if self.open_thread_kind().is_some() {
            self.render_thread()?;
            self.fetch_thread()?;
        }
        self.render_center()
    }

    fn time_changed(&self) -> Result<(), BadReply> {
        self.time_changed_now();
        Ok(())
    }

    fn palette_css(&self, palette: &ActivityPalette) -> String {
        palette_css(self.base.css_scope(), self.base.text_scale(), palette)
    }

    fn on_palette_changed(&self, _palette: &Rc<ActivityPalette>, _has_custom_colors: bool) {
        let result = if self.base.text_scale() != self.scale_applied.get() {
            self.apply_text_scale()
        } else if let Some(view) = self.view() {
            self.table.update(view, false, Vec::new(), false);
            MessagesWindow::render_center(self)
        } else {
            Ok(())
        };
        self.palette_failed.set(result.is_err());
        if let Err(error) = result {
            print_error(error);
            return;
        }
        self.table.canvas().queue_draw();
        self.stats.share.queue_draw();
    }

    fn escape_cursors(&self) -> Vec<Box<dyn EscapeCursor>> {
        vec![Box::new(self.stats.count_strip.clone()), Box::new(self.page.strip.clone())]
    }

    fn escape_back(&self) -> bool {
        let is_open = self.open_thread_kind().is_some();
        if is_open {
            self.back_thread();
        }
        is_open
    }

    /// The thread list scrolls under the pinned day line, which has its own rule, not under the toolbar.
    fn watch_scroll_window(&self, scroll: &gtk::ScrolledWindow) -> bool {
        *scroll != self.page.scroll
    }

    fn on_period_changing(&self, _key: &str) {
        // A time thread belongs to one period.
        let has_time = {
            let navigation = self.navigation.borrow();
            navigation.current.is_some() && navigation.has_time()
        };
        if has_time {
            print_failure(self.close());
        }
        self.navigation.borrow_mut().stack.clear();
        // The steps end with part of the list: the next reply builds the whole list again, also with the same look.
        self.page.stop_steps();
        self.page.shown.take();
    }

    fn on_close_to_hidden(&self) {
        // The next open shows the totals with the same period; Show messages opens a thread again.
        self.pending_session.take();
        print_failure(self.close());
        self.table.stop_motion();
        self.outer_watch.stop();
    }

    fn on_finish(&self) {
        self.table.stop_motion();
        self.page.stop_steps();
        self.page_watch.stop();
        self.outer_watch.stop();
    }

    fn is_status_compact(&self) -> bool {
        self.is_small()
    }
}

impl TableHost for MessagesWindow {
    fn palette(&self) -> Rc<ActivityPalette> {
        self.base.palette()
    }

    fn text_scale(&self) -> f64 {
        self.base.text_scale()
    }

    fn machine_hue(&self, index: usize) -> String {
        self.base.machine_hue(index)
    }

    fn thread(&self) -> Option<Thread> {
        self.open_thread_kind()
    }

    fn messages(&self) -> (u64, Rc<Vec<Message>>) {
        let reply = self.reply();
        let mut messages = self.messages.borrow_mut();
        let known =
            messages.get_or_insert_with(|| Rc::new(reply.map_or_else(Vec::new, |reply| reply.messages.clone())));
        (self.revision.get(), known.clone())
    }

    fn reader(&self) -> Option<gtk::Widget> {
        Some(self.reader.clone().upcast())
    }

    fn open_thread(&self, thread: Thread) {
        self.open_kind(thread, false);
    }

    fn back_thread(&self) {
        MessagesWindow::back_thread(self);
    }

    fn close_thread(&self) {
        print_failure(self.close());
    }

    fn render_center(&self) {
        print_failure(MessagesWindow::render_center(self));
    }

    fn table_size_changed(&self) {
        if !self.base.is_closed() {
            print_failure(MessagesWindow::render_center(self));
        }
    }
}

impl StripHost for MessagesWindow {
    fn text_scale(&self) -> f64 {
        self.base.text_scale()
    }

    fn palette(&self) -> Rc<ActivityPalette> {
        self.base.palette()
    }

    fn chord_gray(&self) -> String {
        self.table.chord_gray(&self.base.palette())
    }

    fn open_time(&self, index: usize, in_thread: bool) {
        print_failure(self.open_bucket(index, in_thread));
    }
}
