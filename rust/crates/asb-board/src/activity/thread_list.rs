//! The thread page of the Messages window: its head, and the list that builds its blocks a few at a time.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib, graphene, pango};

use super::layouts::{ThreadBlockLayout, ThreadHeadLayout};
use super::ledger::{chevron, keep_hyphens, ledger_button, status_icon};
use super::messages::{LayoutWatch, MessagesWindow, call, print_failure};
use super::strip::{CountStrip, StripHost};
use crate::logic::activity_text::{MACHINE_HUES, format_clock};
use crate::logic::messages::thread_list::{
    Entry, FirstFrame, Look, More, View, entries, idle_step, more, route_link, thread_look,
};
use crate::logic::messages::threads::{
    MESSAGE_NO_TEXT, MESSAGE_NO_TEXT_TIP, Thread, message_reason_tip, message_status_word,
};
use crate::logic::messages::window::{OpenThread, Place, period_name, px};
use crate::logic::messages::{Message, Status};
use crate::logic::py;
use crate::logic::row::{BadReply, Row};
use crate::logic::thread_blocks::BuiltBlocks;
use crate::ui::callback::{Source, guard, print_error, when_idle};
use crate::ui::helpers::{c_text, label, set_accessible_label};

/// The widgets of a message
#[derive(Clone)]
pub struct ThreadBlock {
    pub id: String,
    pub root: gtk::Box,
    pub day: Option<gtk::Label>,
}

/// The place that the list scrolls to after its next layout
#[derive(Clone)]
enum ScrollTarget {
    Bottom,
    /// A block, and its y in the view. With no y it is in the middle.
    Block(gtk::Box, Option<f64>),
}

/// The messages of the list with their rows. Each one has its rows from the start, so a block that is built later goes in at its place: an empty
/// grid row has no height.
#[derive(Default)]
pub(super) struct Content {
    look: Look,
    messages: Vec<Message>,
    entries: Vec<Entry>,
}

pub struct ThreadPage {
    pub root: gtk::Box,
    pub head: gtk::Box,
    pub back: gtk::Button,
    pub route: gtk::Label,
    pub steps: gtk::Box,
    pub up: gtk::Button,
    pub down: gtk::Button,
    pub counts: gtk::Label,
    pub tip: gtk::Label,
    pub strip: CountStrip,
    pub list: gtk::Grid,
    pub scroll: gtk::ScrolledWindow,
    overlay: gtk::Overlay,
    pub sticky_day: gtk::Label,
    sticky_y: Rc<Cell<f64>>,

    pub(super) reply: RefCell<Option<Rc<Row>>>,
    pub(super) error: RefCell<Option<String>>,
    /// The view stays at the end of the list.
    pub(super) is_at_bottom: Cell<bool>,
    /// What the list shows. `None`: the next reply builds it again.
    pub(super) shown: RefCell<Option<Rc<Content>>>,
    content: RefCell<Rc<Content>>,
    built: BuiltBlocks,
    /// The blocks by the number of their message
    blocks: RefCell<BTreeMap<usize, ThreadBlock>>,
    /// The removed row that had the focus. GTK reads the old focus widget while it moves the focus to a label of the new list, and holds no reference.
    removed_focus_row: RefCell<Option<gtk::Widget>>,
    /// The first row, over the messages
    top: RefCell<Option<gtk::Widget>>,
    pub older: RefCell<Option<gtk::Button>>,
    idle: Source,
    anchor: RefCell<Option<gtk::Box>>,
    anchor_y: Cell<Option<f64>>,
    target: RefCell<Option<ScrollTarget>>,
    watch: LayoutWatch,
}

fn head_button(icon: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.add_css_class("asb-msg-back");
    button
}

fn dim_line(text: &str, class: &str) -> gtk::Label {
    let line = gtk::Label::builder().label(c_text(text)).justify(gtk::Justification::Center).wrap(true).build();
    line.add_css_class(class);
    line.add_css_class("asb-dim");
    line
}

fn top_in(widget: &impl IsA<gtk::Widget>, list: &gtk::Grid) -> Option<f64> {
    widget.compute_point(list, &graphene::Point::zero()).map(|point| point.y().into())
}

impl ThreadPage {
    pub(super) fn new(window: &Weak<MessagesWindow>, scale: f64) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // The back button and the titles, and under both the count strip of a time thread.
        let head = gtk::Box::new(gtk::Orientation::Vertical, 0);
        head.add_css_class("asb-msg-thead");
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        head.append(&line);
        let back = head_button("go-previous-symbolic");
        back.set_tooltip_text(Some("Back to the overview (Esc)"));
        back.set_valign(gtk::Align::Start);
        set_accessible_label(&back, "Back to the overview");
        let go_back = call(window, MessagesWindow::back_thread);
        back.connect_clicked(move |_| go_back());
        line.append(&back);
        let titles = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).build();
        let route = gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).hexpand(true).build();
        route.add_css_class("asb-msg-route");
        keep_hyphens(&route);
        let title_line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        title_line.append(&route);
        // A time thread: two buttons with the Back button look to the previous and the next bucket with messages, 4 px apart.
        let steps = gtk::Box::builder().spacing(px(scale, 4)).valign(gtk::Align::Center).visible(false).build();
        let step_button = |icon, is_up| {
            let (button, window) = (head_button(icon), window.clone());
            button.connect_clicked(move |button| {
                guard((), || {
                    if let Some(window) = window.upgrade() {
                        window.step_time(is_up, Some(button));
                    }
                });
            });
            steps.append(&button);
            button
        };
        let (up, down) = (step_button("go-up-symbolic", true), step_button("go-down-symbolic", false));
        title_line.append(&steps);
        titles.append(&title_line);
        let counts = label("", Some("asb-msg-small"));
        // Wrapped, with its natural width the widest group, so the counts never make the column wider.
        counts.set_wrap(true);
        counts.set_max_width_chars(1);
        counts.add_css_class("asb-mono");
        counts.add_css_class("asb-dim");
        titles.append(&counts);
        // A status thread head shows the status sentence 4 px under the count: at most three lines, then ….
        let tip = label("", Some("asb-msg-head-tip"));
        tip.set_margin_top(4);
        tip.add_css_class("asb-dim");
        tip.set_wrap(true);
        tip.set_wrap_mode(pango::WrapMode::Word);
        tip.set_max_width_chars(1);
        tip.set_lines(3);
        tip.set_ellipsize(pango::EllipsizeMode::End);
        tip.set_visible(false);
        titles.append(&tip);
        line.append(&titles);
        // A time thread: the count strip of the period with its bucket marked, at the insets of the head.
        let host: Weak<dyn StripHost> = window.clone();
        let strip = CountStrip::new(host, true);
        strip.set_visible(false);
        strip.set_margin_top(10);
        strip.set_margin_bottom(6);
        head.append(&strip);
        root.append(&head);
        let list = gtk::Grid::builder().column_homogeneous(true).build();
        list.add_css_class("asb-msg-tlist");
        let scroll =
            gtk::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build();
        let scrolled = call(window, |window| window.page.scrolled());
        scroll.vadjustment().connect_value_changed(move |_| scrolled());
        let overlay = gtk::Overlay::builder().child(&scroll).build();
        let sticky_day = gtk::Label::builder().halign(gtk::Align::Fill).valign(gtk::Align::Start).build();
        sticky_day.set_can_target(false);
        sticky_day.set_visible(false);
        sticky_day.add_css_class("asb-msg-sticky-day");
        overlay.add_overlay(&sticky_day);
        let sticky_y = Rc::new(Cell::new(0.0));
        let (day, y, view) = (sticky_day.downgrade(), sticky_y.clone(), scroll.downgrade());
        overlay.connect_get_child_position(move |_, widget| {
            guard(None, || {
                let view = view.upgrade()?;
                day.upgrade().filter(|day| widget == day)?;
                let height = widget.measure(gtk::Orientation::Vertical, view.width()).1;
                Some(gdk::Rectangle::new(0, py::round_half_even(y.get()) as i32, view.width(), height))
            })
        });
        root.append(&overlay);
        Self {
            root,
            head,
            back,
            route,
            steps,
            up,
            down,
            counts,
            tip,
            strip,
            list,
            scroll,
            overlay,
            sticky_day,
            sticky_y,
            reply: RefCell::default(),
            error: RefCell::default(),
            is_at_bottom: Cell::new(true),
            shown: RefCell::default(),
            content: RefCell::default(),
            built: BuiltBlocks::default(),
            blocks: RefCell::default(),
            removed_focus_row: RefCell::default(),
            top: RefCell::default(),
            older: RefCell::default(),
            idle: Source::default(),
            anchor: RefCell::default(),
            anchor_y: Cell::default(),
            target: RefCell::default(),
            watch: LayoutWatch::default(),
        }
    }

    /// The blocks that are built, in the order of the messages
    pub fn blocks(&self) -> Vec<ThreadBlock> {
        self.blocks.borrow().values().cloned().collect()
    }

    /// The list follows its end.
    pub fn is_at_bottom(&self) -> bool {
        self.is_at_bottom.get()
    }

    pub(super) fn is_watching_layout(&self) -> bool {
        self.watch.is_set()
    }

    /// The next list is a new one: it keeps no look and no reading place.
    pub(super) fn forget_shown(&self) {
        self.shown.take();
        self.blocks.take();
    }

    /// Blocks wait for an idle step.
    pub fn has_steps_left(&self) -> bool {
        let (start, end) = self.built.get();
        start > 0 || end < self.content.borrow().messages.len()
    }

    /// The first block whose bottom is below the view top, with the messages after it, and its y in the view
    pub(super) fn view_place(&self) -> Option<Place> {
        let value = self.scroll.vadjustment().value();
        let blocks = self.blocks();
        let (number, y) = blocks.iter().enumerate().find_map(|(number, block)| {
            let y = top_in(&block.root, &self.list)?;
            (y + f64::from(block.root.height()) > value).then_some((number, y))
        })?;
        Some(Place { ids: blocks[number..].iter().map(|block| block.id.clone()).collect(), y: y - value })
    }

    fn scrolled(&self) {
        let adjustment = self.scroll.vadjustment();
        self.is_at_bottom.set(adjustment.value() + adjustment.page_size() >= adjustment.upper() - 4.0);
        self.update_sticky_day();
    }

    fn sticky_height(&self) -> i32 {
        self.sticky_day.measure(gtk::Orientation::Vertical, self.scroll.width().max(1)).1
    }

    pub(super) fn update_sticky_day(&self) {
        let value = self.scroll.vadjustment().value();
        let days: Vec<gtk::Label> = self.blocks.borrow().values().filter_map(|block| block.day.clone()).collect();
        let mut lines: Vec<_> = days.iter().filter_map(|day| Some((top_in(day, &self.list)?, day.label()))).collect();
        lines.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        // The day of the topmost visible block is the last day line at or above the view top.
        let current = lines.iter().rev().find(|(y, _)| *y <= value).map(|(_, day)| day);
        let following = lines.iter().find(|(y, _)| *y > value).map(|(y, _)| y - value);
        self.sticky_day.set_visible(current.is_some() && value > 0.0);
        if let Some(day) = current {
            self.sticky_day.set_label(day);
        }
        let height = f64::from(self.sticky_height());
        self.sticky_y.set(following.map_or(0.0, |following| (following - height).min(0.0)));
        self.overlay.queue_allocate();
    }

    /// A focused route link and its focus ring (4 px outside it) in view, below the pinned day line
    fn reveal_link(&self, link: &gtk::Button) {
        let Some(bounds) = link.parent().and_then(|_| link.compute_bounds(&self.list)) else { return };
        let adjustment = self.scroll.vadjustment();
        let (value, page) = (adjustment.value(), adjustment.page_size());
        let has_days = self.blocks.borrow().values().any(|block| block.day.is_some());
        let band = if has_days { f64::from(self.sticky_height()) } else { 0.0 };
        let (y, height) = (f64::from(bounds.y()), f64::from(bounds.height()));
        let (top, bottom) = (y - 4.0, y + height + 4.0);
        if top < value + band {
            adjustment.set_value((top - band).max(0.0));
        } else if bottom > value + page {
            adjustment.set_value(bottom - page);
        }
    }

    pub(super) fn stop_steps(&self) {
        self.idle.stop();
        self.watch.stop();
        self.target.take();
        self.anchor.take();
        self.anchor_y.take();
        self.content.take();
        self.built.take();
    }

    /// The first row of the list, over the messages. It has the whole width.
    fn add_line(&self, line: &impl IsA<gtk::Widget>) {
        self.list.attach(line, 0, 0, 50, 1);
    }

    /// Scrolls the list to its target, or keeps the view when blocks went in above the anchor. `false` when the target has no height yet.
    fn scroll_to_target(&self) -> bool {
        let adjustment = self.scroll.vadjustment();
        let target = self.target.borrow().clone();
        let is_waiting =
            |widget: Option<gtk::Widget>| widget.is_some_and(|widget| widget.height() <= 0) && self.list.is_mapped();
        match target {
            Some(ScrollTarget::Bottom) => {
                if is_waiting(self.list.last_child()) {
                    return false;
                }
                adjustment.set_value(adjustment.upper() - adjustment.page_size());
            }
            // A later list replaced the block: nothing to scroll to.
            Some(ScrollTarget::Block(block, _)) if block.parent().is_none() => {}
            Some(ScrollTarget::Block(block, top)) => {
                if is_waiting(Some(block.clone().upcast())) {
                    return false;
                }
                if let Some(y) = top_in(&block, &self.list) {
                    adjustment.set_value((y - top.unwrap_or(adjustment.page_size() / 2.0)).max(0.0));
                }
            }
            None => {
                let anchor = self.anchor.borrow().clone();
                if let Some(before) = self.anchor_y.take()
                    && let Some(y) = anchor.and_then(|anchor| top_in(&anchor, &self.list))
                {
                    adjustment.set_value(adjustment.value() + y - before);
                }
            }
        }
        self.target.take();
        true
    }
}

impl MessagesWindow {
    /// The thread list of the reply. A refresh with the same look keeps every widget and the reading place.
    pub(super) fn render_thread_list(&self) -> Result<(), BadReply> {
        let (Some(open), Some(view)) = (self.thread(), self.view()) else { return Ok(()) };
        let (page, reply) = (&self.page, self.page.reply.borrow().clone());
        let is_missing = self.is_missing(&open);
        let content = match reply.filter(|_| !is_missing) {
            Some(reply) => {
                let (look, messages) = thread_look(&open.thread, &reply, &view, self.now_ms()?)?;
                let entries = entries(&open.thread, &look, &messages);
                Some(Rc::new(Content { look, messages, entries }))
            }
            None => None,
        };
        let is_same = match (&content, &*page.shown.borrow()) {
            (Some(content), Some(shown)) => content.look == shown.look,
            _ => false,
        };
        if is_same && open.target.is_none() {
            return Ok(());
        }
        page.shown.replace(content.clone());
        let keeps_place = !page.is_at_bottom.get() && open.target.is_none() && page.list.is_mapped();
        let place = if keeps_place { page.view_place() } else { None };
        page.stop_steps();
        let window = self.base().window();
        let mut focus = gtk::prelude::GtkWindowExt::focus(window);
        if content.is_none() && !is_missing && focus.as_ref().is_some_and(|focus| focus.is_ancestor(&page.list)) {
            // GTK moves the focus of a removed row after the next frame. With a fast reply it would go to the first new row, and the list would
            // scroll to it.
            gtk::prelude::GtkWindowExt::set_focus(window, gtk::Widget::NONE);
            focus = None;
        }
        while let Some(child) = page.list.first_child() {
            if focus.as_ref().is_some_and(|focus| focus.is_ancestor(&child)) {
                page.removed_focus_row.replace(Some(child.clone()));
            }
            page.list.remove(&child);
        }
        page.blocks.take();
        page.top.take();
        page.sticky_day.set_visible(false);
        if is_missing {
            let text = format!("No messages in {}.", period_name(&self.base().period()));
            page.add_line(&dim_line(&text, "asb-msg-tday"));
            return Ok(());
        }
        let Some(content) = content else {
            if let Some(error) = &*page.error.borrow() {
                page.add_line(&dim_line(error, "asb-msg-tday"));
            }
            return Ok(());
        };
        self.add_more_row(&open.thread, &content)?;
        page.content.replace(content.clone());
        self.build_first_frame(&open, &content, place.as_ref())
    }

    /// The row over the messages when the thread has more of them
    fn add_more_row(&self, thread: &Thread, content: &Content) -> Result<(), BadReply> {
        let reply = self.loaded_reply()?;
        let row: gtk::Widget = match more(thread, &content.look, &content.messages, &reply, self.now_ms()?)? {
            None => return Ok(()),
            Some(More::Bucket { index, text, tip }) => {
                // The engine sends at most 600 messages: a row in the Recent row style opens the hour or day of the oldest block shown.
                let scale = self.base().text_scale();
                let row = ledger_button(&["asb-msg-recent", "asb-msg-ledger-row"]);
                row.set_tooltip_text(Some(&tip));
                row.set_margin_top(10);
                let line = gtk::Box::new(gtk::Orientation::Horizontal, px(scale, 8));
                line.append(&gtk::Label::builder().label(text).xalign(0.0).hexpand(true).build());
                line.append(&chevron(scale));
                row.set_child(Some(&line));
                let open = self.call(move |window| print_failure(window.open_bucket(index, false)));
                row.connect_clicked(move |_| open());
                row.upcast()
            }
            Some(More::Caption { text, has_older }) => {
                let row = gtk::Box::builder().spacing(8).halign(gtk::Align::Center).build();
                row.add_css_class("asb-msg-tmore");
                row.append(&label(&text, Some("asb-dim")));
                let older = ledger_button(&["asb-msg-older", "asb-msg-ledger-row"]);
                older.set_label("Show older");
                older.set_visible(has_older);
                let show = self.call(Self::show_older);
                older.connect_clicked(move |_| show());
                row.append(&older);
                self.page.older.replace(Some(older));
                row.upcast()
            }
        };
        self.page.add_line(&row);
        self.page.top.replace(Some(row));
        Ok(())
    }

    /// The first frame gets only the blocks that fill the view (at the bottom, or around the target), plus one block. The others go in at idle, a few
    /// at a time, and the blocks that show stay in place.
    fn build_first_frame(&self, open: &OpenThread, content: &Content, place: Option<&Place>) -> Result<(), BadReply> {
        let page = &self.page;
        let Some(plan) = FirstFrame::plan(&content.messages, open.target.as_deref(), place) else { return Ok(()) };
        // Before the first thread shows, the thread page has no size: the ledger less the list padding and the head.
        let ledger = &self.layout.ledger;
        let or_else = |size: i32, other: &dyn Fn() -> i32| if size != 0 { size } else { other() };
        let width = or_else(page.list.width(), &|| ledger.width() - 36);
        let head = || ledger.height() - page.head.measure(gtk::Orientation::Vertical, -1).1;
        let height = or_else(page.scroll.height(), &head);
        // No frames to wait for, no size yet, or a place to go back to: build the whole list.
        let is_whole = self.base().window().frame_clock().is_none() || self.navigation.borrow().restore.is_some();
        let mut failure = None;
        let shown = (!is_whole && width > 0).then(|| View { width, height: height.into() });
        plan.build(&page.built, content.messages.len(), shown, |index, is_front, width| {
            match self.add_block(index, is_front, width) {
                Ok(height) => height.into(),
                Err(error) => {
                    failure.get_or_insert(error);
                    0.0
                }
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        let middle = page.blocks.borrow().get(&plan.middle).map(|block| block.root.clone());
        page.anchor.replace(middle.clone());
        let Some(middle) = middle else { return Ok(()) };
        if plan.is_target {
            let restore = {
                let mut navigation = self.navigation.borrow_mut();
                if let Some(open) = &mut navigation.current {
                    open.target = None;
                }
                navigation.restore.take()
            };
            if restore.is_none() {
                middle.add_css_class("asb-msg-hl");
                // Only the timed highlight keeps a removed block alive during stack focus restoration.
                let block = middle.clone();
                glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                    block.remove_css_class("asb-msg-hl");
                });
            }
            self.scroll_thread(ScrollTarget::Block(middle, restore.map(|place| place.y)));
        } else if let Some(y) = plan.kept {
            self.scroll_thread(ScrollTarget::Block(middle, Some(y)));
        } else if page.is_at_bottom.get() {
            self.scroll_thread(ScrollTarget::Bottom);
        } else if page.has_steps_left() {
            self.watch_thread_layout();
        }
        Ok(())
    }

    /// Builds the block of one message with its day line. With a width, the result is their height at that list width.
    fn add_block(&self, index: usize, is_front: bool, width: i32) -> Result<i32, BadReply> {
        let page = &self.page;
        let content = page.content.borrow().clone();
        let (Some(record), Some(entry)) = (content.messages.get(index), content.entries.get(index)) else {
            return Ok(0);
        };
        let is_left = content.look.blocks[index].is_left;
        let block = self.make_block(&content, index)?;
        // Grid columns of 2%: a block spans 86% at the left or the right.
        page.list.attach(&block, if is_left { 0 } else { 7 }, entry.row, 43, 1);
        let day = entry.day.as_ref().map(|day| {
            let line = dim_line(day, "asb-msg-tday");
            page.list.attach(&line, 0, entry.row - 1, 50, 1);
            line
        });
        // The children stay in the order of the rows, for Tab and the screen reader.
        let top = page.top.borrow().clone();
        if is_front {
            block.insert_after(&page.list, top.as_ref());
            if let Some(day) = &day {
                day.insert_after(&page.list, top.as_ref());
            }
        } else {
            if let Some(day) = &day {
                day.insert_before(&page.list, None::<&gtk::Widget>);
            }
            block.insert_before(&page.list, None::<&gtk::Widget>);
        }
        let height = |widget: &gtk::Widget, width| widget.measure(gtk::Orientation::Vertical, width).0;
        let total = if width == 0 {
            0
        } else {
            let block_width = (f64::from(width * 43) / 50.0) as i32;
            height(block.upcast_ref(), block_width) + day.as_ref().map_or(0, |day| height(day.upcast_ref(), width))
        };
        page.blocks.borrow_mut().insert(index, ThreadBlock { id: record.id.clone(), root: block, day });
        Ok(total)
    }

    fn make_block(&self, content: &Content, index: usize) -> Result<gtk::Box, BadReply> {
        let (Some(thread), Some(view)) = (self.open_thread_kind(), self.view()) else { return Ok(gtk::Box::default()) };
        let scale = self.base().text_scale();
        let (record, entry, shown) = (&content.messages[index], &content.entries[index], &content.look.blocks[index]);
        let side = if shown.is_left { gtk::Align::Start } else { gtk::Align::End };
        let block = gtk::Box::builder().orientation(gtk::Orientation::Vertical).halign(side).build();
        block.set_layout_manager(Some(ThreadBlockLayout::new()));
        block.add_css_class("asb-msg-block");
        if entry.day.is_some() {
            block.add_css_class("asb-msg-first");
        } else if entry.is_run {
            block.add_css_class("asb-msg-run");
        }
        let is_status_thread = matches!(thread, Thread::Status(_));
        if record.status == Status::NotSent && !is_status_thread {
            block.add_css_class("asb-msg-failed");
        }
        block.add_css_class(&format!("asb-msg-bg-{}", shown.machine % MACHINE_HUES.len()));
        let line = gtk::Box::new(gtk::Orientation::Horizontal, px(scale, 6));
        if !entry.is_run {
            let name = gtk::Label::builder().label(c_text(&shown.who)).xalign(0.0).wrap(true).build();
            name.set_wrap_mode(pango::WrapMode::WordChar);
            keep_hyphens(&name);
            name.add_css_class("asb-msg-who");
            if matches!(thread, Thread::Pair(_)) {
                line.append(&name);
            } else {
                let (pair, tooltip) = route_link(&view, record);
                line.append(&self.route_button(&name, pair, &tooltip, scale));
            }
        }
        let when = label(&format_clock(record.at_ms)?, Some("asb-msg-tiny"));
        when.add_css_class("asb-mono");
        when.add_css_class("asb-dim");
        line.append(&when);
        if let Some(word) = message_status_word(&thread, record, &view.seats, &view.machines) {
            // In its own status thread a not-sent block keeps only its reason, with no icon.
            let has_icon = thread != Thread::Status(record.status);
            let gap = px(scale, 6);
            let head = gtk::Box::new(gtk::Orientation::Horizontal, gap);
            head.set_layout_manager(Some(ThreadHeadLayout::new(gap)));
            head.append(&line);
            head.append(&status_mark(record, &word, has_icon, scale));
            block.append(&head);
        } else {
            block.append(&line);
        }
        block.append(&body_label(record.text.as_deref()));
        Ok(block)
    }

    /// A route in All messages or a status thread, and the To or From name in a session thread, opens its pair thread over this one: a link with a
    /// dim chevron, underlined on hover and focus.
    fn route_button(&self, name: &gtk::Label, pair: (String, String), tooltip: &str, scale: f64) -> gtk::Button {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, px(scale, 2));
        content.append(name);
        let chevron = gtk::Image::builder().icon_name("go-next-symbolic").pixel_size(px(scale, 12)).build();
        chevron.set_valign(gtk::Align::Center);
        chevron.add_css_class("asb-dim");
        content.append(&chevron);
        let link = ledger_button(&["asb-msg-route-link"]);
        link.set_child(Some(&content));
        link.set_tooltip_text(Some(c_text(tooltip)));
        link.set_cursor_from_name(Some("pointer"));
        set_accessible_label(&link, tooltip);
        let open = self.call(move |window| window.open_kind(Thread::Pair(pair.clone()), false));
        link.connect_clicked(move |_| open());
        // The focus scrolls the whole link and its ring into view, after the scroll to the focus.
        let focus = gtk::EventControllerFocus::new();
        let (weak, this) = (link.downgrade(), self.weak());
        focus.connect_enter(move |_| {
            let Some(link) = weak.upgrade() else { return };
            let this = this.clone();
            when_idle(&link, move |link| {
                if let Some(window) = this.upgrade().filter(|window| window.open_thread_kind().is_some()) {
                    window.page.reveal_link(link);
                }
            });
        });
        link.add_controller(focus);
        link
    }

    /// One idle step: the next newer blocks, then the older ones, up to about 2,000 characters of text. A text of 2,000 characters takes about 3 ms to
    /// lay out, so one step and its frame stay short.
    fn thread_step(&self) {
        let page = &self.page;
        page.idle.end();
        let anchor = page.anchor.borrow().clone();
        page.anchor_y.set(anchor.and_then(|anchor| top_in(&anchor, &page.list)));
        let content = page.content.borrow().clone();
        let mut failure = None;
        idle_step(&page.built, &content.messages, |index, is_front| {
            if let Err(error) = self.add_block(index, is_front, 0) {
                failure.get_or_insert(error);
            }
        });
        if let Some(error) = failure {
            return print_error(error);
        }
        self.watch_thread_layout();
    }

    /// Scrolls once the new list has its layout.
    fn scroll_thread(&self, target: ScrollTarget) {
        self.page.target.replace(Some(target));
        self.watch_thread_layout();
    }

    /// Runs `scroll_step` after the next layout and before its paint, so that no frame shows the list at a wrong place.
    fn watch_thread_layout(&self) {
        // A window with no frame clock has the whole list and nothing to scroll.
        let Some(clock) = self.base().window().frame_clock().filter(|_| !self.page.watch.is_set()) else { return };
        let step = self.call(Self::scroll_step);
        self.page.watch.start(&clock, move |_| step());
    }

    fn scroll_step(&self) {
        let page = &self.page;
        if !page.scroll_to_target() {
            return;
        }
        page.watch.stop();
        page.update_sticky_day();
        if page.anchor.borrow().is_some() && page.has_steps_left() && !page.idle.is_set() {
            page.idle.set(glib::idle_add_local_once(self.call(Self::thread_step)));
        }
    }
}

/// The status of a message at the end of its first line
fn status_mark(record: &Message, word: &str, has_icon: bool, scale: f64) -> gtk::Box {
    let (id, mark) = (record.status.id(), gtk::Box::new(gtk::Orientation::Horizontal, px(scale, 3)));
    mark.add_css_class(&format!("asb-msg-stt-{id}"));
    if has_icon {
        // The icon has the color of its status word on this block.
        let icon = status_icon(record.status, px(scale, 12));
        icon.add_css_class(&format!("asb-msg-stw-{id}"));
        mark.append(&icon);
    }
    let reason = label(word, Some("asb-msg-tiny"));
    reason.add_css_class(&format!("asb-msg-stw-{id}"));
    reason.set_wrap(true);
    if record.status == Status::NotSent {
        reason.set_tooltip_text(Some(message_reason_tip(&record.reason)));
    }
    mark.append(&reason);
    mark
}

fn body_label(text: Option<&str>) -> gtk::Label {
    // A small width_chars gives GTK a cheap minimum width; without it GTK lays out each long text at its narrowest.
    let body = gtk::Label::builder()
        .label(c_text(text.unwrap_or(MESSAGE_NO_TEXT)))
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .width_chars(20)
        .selectable(true)
        .build();
    body.add_css_class("asb-msg-body");
    if text.is_none() {
        body.add_css_class("asb-dim");
        body.add_css_class("asb-msg-notext");
        body.set_tooltip_text(Some(MESSAGE_NO_TEXT_TIP));
    }
    body
}
