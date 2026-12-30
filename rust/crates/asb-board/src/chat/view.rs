//! The chat over the whole board window: the turns of a session on another machine, its open requests, and the text field.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use asb_core::process::random_uuid;
use gtk::prelude::*;
use gtk::{gdk, glib, graphene, pango};
use serde_json::Value;

use super::blocks::{BlockBuilder, note, show_note};
use super::cards::RequestCard;
use crate::board::filters::chip_dot;
use crate::board::window::SwitchboardWindow;
use crate::logic::activity_text::machine_hue;
use crate::logic::cards::actions::{quote, thread_route};
use crate::logic::cards::times::now_ms;
use crate::logic::chat_cards::open_requests;
use crate::logic::chat_pane::{
    Composer, Delivery, Outbox, Page, PaneEntry, SentItem, Turns, add_sent, delivery_text, field, head_texts,
    is_send_only, settle_sent,
};
use crate::logic::chat_rules::{
    AnswerOutcome, CHAT_NONE, CHAT_OLDER, CHAT_POLL_FAST_MS, CHAT_POLL_MS, CHAT_REFRESH_FAILED, DRAFT_CUT_NOTICE,
    DRAFT_LIMIT, JUMP_TO_LATEST, JUMP_TO_LATEST_NEW_REPLY, ROUTE_NOT_AVAILABLE, answer_outcome,
};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::logic::thread_blocks::{BuiltBlocks, fill_thread, kept_blocks};
use crate::net::request::{Method, Reply};
use crate::ui::callback::{Source, guard, print_error};
use crate::ui::helpers::{c_text, label, set_accessible_label};

const OLDER_LABEL: &str = "Show older turns";

/// The widgets that the methods change
#[derive(Debug)]
pub struct Parts {
    pub dot: gtk::Box,
    pub title: gtk::Label,
    pub subtitle: gtk::Label,
    /// Why the chat does not show, or that it is old
    pub error: gtk::Label,
    pub older: gtk::Button,
    pub history_note: gtk::Label,
    /// One box for each entry of the chat that is built
    pub blocks: gtk::Box,
    pub requests: gtk::Box,
    pub scroll: gtk::ScrolledWindow,
    pub jump: gtk::Overlay,
    pub jump_button: gtk::Button,
    pub jump_dot: gtk::Box,
    pub cut_note: gtk::Label,
    pub counter: gtk::Label,
    pub limit_note: gtk::Label,
    /// The state line of the last sent message, and its buttons
    pub delivery: gtk::Box,
    pub status: gtk::Label,
    pub actions: gtk::Box,
    pub retry_button: gtk::Button,
    pub edit_button: gtk::Button,
    pub dismiss_button: gtk::Button,
    pub footer_note: gtk::Label,
    pub composer: gtk::Box,
    pub entry: gtk::TextView,
    pub placeholder: gtk::Label,
    pub send_button: gtk::Button,
}

/// What the pane shows apart from its entries
#[derive(Clone, Debug, PartialEq)]
struct RenderState {
    has_cursor: bool,
    note: &'static str,
    delivery: Option<Delivery>,
    is_send_only: bool,
    session_state: Option<Value>,
}

/// The chat pane of the board (`RemoteChat`)
#[derive(Debug)]
pub struct RemoteChat {
    /// The session of the pane
    pub row: RefCell<Row>,
    window: glib::WeakRef<SwitchboardWindow>,
    weak: Weak<Self>,
    root: gtk::Box,
    pub parts: Parts,
    pub turns: RefCell<Turns>,
    /// The messages of the user that the transcript does not have
    pub outbox: Outbox,
    pub is_send_only: Cell<bool>,
    /// The board shows, so the pane asks for the turns.
    pub is_active: Cell<bool>,
    surface_handler: RefCell<Option<(gdk::Surface, glib::SignalHandlerId)>>,
    pub is_loading: Cell<bool>,
    /// A read that waits for the one that runs
    pub is_queued: Cell<bool>,
    poll: Source,
    /// The time of the next poll in ms
    pub poll_period: Cell<Option<u32>>,
    pub after_send: Source,

    pub entries: RefCell<Rc<Vec<PaneEntry>>>,
    pub built: BuiltBlocks,
    builder: BlockBuilder,
    /// The turns are of the last poll that worked.
    pub is_stale: Cell<bool>,
    render_state: RefCell<Option<RenderState>>,
    pub fill_idle: Source,

    /// The list stays at its end.
    pub is_pinned: Cell<bool>,
    last_value: Cell<f64>,
    pub has_new_reply: Cell<bool>,
    /// The distance from the end that the list keeps while older turns come in
    pub anchor: Cell<Option<f64>>,
    /// The key and the card of each open request
    pub request_cards: RefCell<Vec<(String, RequestCard)>>,
    /// The request that the jump button goes to
    pub jump_request: RefCell<Option<String>>,
    /// The input method has text that is not in the field.
    pub has_preedit: Cell<bool>,
}

fn vertical(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

/// The head, which also drags the window: Back, the color of the profile, the title, and the close button of the window
fn build_head(root: &gtk::Box) -> (gtk::Box, gtk::Label, gtk::Label, gtk::Button) {
    let head = gtk::Box::builder()
        .spacing(4)
        .height_request(32)
        .margin_start(4)
        .margin_end(4)
        .margin_top(2)
        .margin_bottom(2)
        .build();
    head.add_css_class("asb-toolbar");
    let back = gtk::Button::builder()
        .icon_name("go-previous-symbolic")
        .tooltip_text("Back (Esc)")
        .valign(gtk::Align::Center)
        .build();
    set_accessible_label(&back, "Back");
    for class in ["flat", "circular", "chat-back"] {
        back.add_css_class(class);
    }
    head.append(&back);
    let dot = chip_dot();
    head.append(&dot);
    let titles =
        gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).valign(gtk::Align::Center).build();
    let title = label("", Some("chat-title"));
    title.set_wrap(true);
    title.set_lines(2);
    let subtitle = label("", Some("chat-subtitle"));
    for item in [&title, &subtitle] {
        item.set_ellipsize(pango::EllipsizeMode::End);
        titles.append(item);
    }
    head.append(&titles);
    let controls = gtk::WindowControls::builder()
        .side(gtk::PackType::End)
        .decoration_layout(":close")
        .valign(gtk::Align::Center)
        .build();
    head.append(&controls);
    root.append(&gtk::WindowHandle::builder().child(&head).build());
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    (dot, title, subtitle, back)
}

/// Android `JumpToLatestArrow`: a round arrow at the bottom end while the list is not at its end, with a dot for a new reply.
fn build_jump() -> (gtk::Overlay, gtk::Button, gtk::Box) {
    let arrow = gtk::Image::builder().icon_name("go-down-symbolic").pixel_size(24).build();
    let button = gtk::Button::builder().child(&arrow).tooltip_text(JUMP_TO_LATEST).build();
    button.add_css_class("chat-jump");
    let dot = gtk::Box::builder()
        .width_request(10)
        .height_request(10)
        .halign(gtk::Align::End)
        .valign(gtk::Align::Start)
        .visible(false)
        .can_target(false)
        .build();
    dot.add_css_class("chat-jump-dot");
    let jump = gtk::Overlay::builder()
        .child(&button)
        .visible(false)
        .valign(gtk::Align::End)
        .halign(gtk::Align::End)
        .margin_end(12)
        .margin_bottom(4)
        .build();
    jump.add_overlay(&dot);
    (jump, button, dot)
}

fn build_composer(footer: &gtk::Box, text_scale: f64) -> (gtk::Box, gtk::TextView, gtk::Label, gtk::Button) {
    let composer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let entry = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(8)
        .bottom_margin(8)
        .left_margin(12)
        .right_margin(12)
        .build();
    let height = |lines: f64| py::round_half_even(16.0 + lines * text_scale) as i32;
    let editor = gtk::ScrolledWindow::builder()
        .child(&entry)
        .hexpand(true)
        .min_content_height(height(18.0))
        .max_content_height(height(114.0))
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    editor.add_css_class("chat-field");
    let overlay = gtk::Overlay::builder().child(&editor).build();
    // The margins of the text with the 1 px border of the field
    let placeholder = gtk::Label::builder()
        .xalign(0.0)
        .valign(gtk::Align::Start)
        .margin_top(9)
        .margin_start(13)
        .margin_end(13)
        .can_target(false)
        .wrap(true)
        .ellipsize(pango::EllipsizeMode::End)
        .lines(2)
        .build();
    placeholder.add_css_class("chat-placeholder");
    overlay.add_overlay(&placeholder);
    composer.append(&overlay);
    let send_button = gtk::Button::builder()
        .icon_name("mail-send-symbolic")
        .valign(gtk::Align::End)
        .width_request(36)
        .height_request(36)
        .build();
    set_accessible_label(&send_button, "Send");
    for class in ["circular", "suggested-action", "chat-send"] {
        send_button.add_css_class(class);
    }
    composer.append(&send_button);
    footer.append(&composer);
    (composer, entry, placeholder, send_button)
}

/// Builds the widgets in the root. The second value is the button that closes the chat.
fn build(root: &gtk::Box, text_scale: f64) -> (Parts, gtk::Button) {
    let (dot, title, subtitle, back) = build_head(root);
    let error = note(root);
    error.set_margin_start(16);
    error.set_margin_end(16);
    error.set_margin_top(16);
    let older = gtk::Button::builder().label(OLDER_LABEL).visible(false).build();
    older.add_css_class("flat");
    older.add_css_class("chat-older");
    let blocks = vertical(8);
    let feed = vertical(10);
    feed.set_margin_top(10);
    feed.set_margin_bottom(10);
    feed.append(&older);
    let history_note = note(&feed);
    history_note.set_xalign(0.5);
    feed.append(&blocks);
    // Android ChatScreen: the open approval, then the open question, below the turns at the transcript inset.
    let requests = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_start(12)
        .margin_end(12)
        .visible(false)
        .build();
    feed.append(&requests);
    let scroll =
        gtk::ScrolledWindow::builder().child(&feed).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();
    let viewport = gtk::Overlay::builder().child(&scroll).vexpand(true).build();
    let (jump, jump_button, jump_dot) = build_jump();
    viewport.add_overlay(&jump);
    root.append(&viewport);
    let footer = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .margin_start(10)
        .margin_end(10)
        .margin_top(6)
        .margin_bottom(6)
        .build();
    root.append(&footer);
    let cut_note = note(&footer);
    let counter = note(&footer);
    counter.set_xalign(1.0);
    let limit_note = note(&footer);
    // The send state line sits above the field, as in Android Composer.kt.
    let delivery = vertical(4);
    footer.append(&delivery);
    let status = note(&delivery);
    status.add_css_class("chat-status");
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    delivery.append(&actions);
    let retry_button = gtk::Button::new();
    let edit_button = gtk::Button::with_label("Edit");
    let dismiss_button = gtk::Button::with_label("Dismiss");
    for button in [&retry_button, &edit_button, &dismiss_button] {
        actions.append(button);
    }
    let footer_note = note(&footer);
    let (composer, entry, placeholder, send_button) = build_composer(&footer, text_scale);
    let parts = Parts {
        dot,
        title,
        subtitle,
        error,
        older,
        history_note,
        blocks,
        requests,
        scroll,
        jump,
        jump_button,
        jump_dot,
        cut_note,
        counter,
        limit_note,
        delivery,
        status,
        actions,
        retry_button,
        edit_button,
        dismiss_button,
        footer_note,
        composer,
        entry,
        placeholder,
        send_button,
    };
    (parts, back)
}

impl RemoteChat {
    /// The pane keeps the window only as a weak reference.
    pub fn new(window: &SwitchboardWindow, row: Row) -> Rc<Self> {
        let (state, identity) = (window.state(), row.text("id").to_owned());
        let root = vertical(0);
        root.add_css_class("asb-chat");
        let (parts, back) = build(&root, state.geometry.text_scale.get());
        let chat = Rc::new_cyclic(|weak| Self {
            row: row.clone().into(),
            window: window.downgrade(),
            weak: weak.clone(),
            root,
            parts,
            turns: RefCell::default(),
            outbox: state.chat_memory.outbox(&identity),
            is_send_only: Cell::default(),
            is_active: Cell::default(),
            surface_handler: RefCell::default(),
            is_loading: Cell::default(),
            is_queued: Cell::default(),
            poll: Source::default(),
            poll_period: Cell::default(),
            after_send: Source::default(),
            entries: RefCell::default(),
            built: BuiltBlocks::default(),
            builder: BlockBuilder::default(),
            is_stale: Cell::default(),
            render_state: RefCell::default(),
            fill_idle: Source::default(),
            is_pinned: Cell::new(true),
            last_value: Cell::default(),
            has_new_reply: Cell::default(),
            anchor: Cell::default(),
            request_cards: RefCell::default(),
            jump_request: RefCell::default(),
            has_preedit: Cell::default(),
        });
        chat.connect(&back);
        chat.update_row(row);
        let draft = state.chat_memory.drafts.borrow_mut().remove(&identity).unwrap_or_default();
        chat.buffer().set_text(c_text(&draft));
        if !chat.outbox.borrow().is_empty() {
            chat.render(false);
        }
        chat
    }

    /// A callback of a widget or of a timer: it holds the pane only as a weak reference.
    fn on<A: 'static>(&self, work: impl Fn(&Self, A) + 'static) -> impl Fn(A) + 'static {
        let weak = self.weak.clone();
        move |argument| {
            guard((), || {
                if let Some(chat) = weak.upgrade() {
                    work(&chat, argument);
                }
            });
        }
    }

    fn call(&self, work: impl Fn(&Self) + 'static) -> impl Fn() + 'static {
        let call = self.on(move |chat, ()| work(chat));
        move || call(())
    }

    fn connect(&self, back: &gtk::Button) {
        let parts = &self.parts;
        type Work = fn(&RemoteChat);
        let clicks: [(&gtk::Button, Work); 7] = [
            (back, |chat| {
                if let Some(window) = chat.window.upgrade() {
                    window.close_chat();
                }
            }),
            (&parts.older, |chat| {
                let cursor = chat.turns.borrow().cursor.clone();
                chat.fetch(cursor);
            }),
            (&parts.jump_button, Self::to_bottom),
            (&parts.retry_button, Self::retry),
            (&parts.edit_button, |chat| chat.dismiss(true)),
            (&parts.dismiss_button, |chat| chat.dismiss(false)),
            (&parts.send_button, Self::send),
        ];
        for (button, work) in clicks {
            let clicked = self.call(work);
            button.connect_clicked(move |_| clicked());
        }
        let mapped = self.call(Self::mapped);
        self.root.connect_map(move |_| mapped());
        let unmapped = self.call(Self::unmapped);
        self.root.connect_unmap(move |_| unmapped());
        let adjustment = self.adjustment();
        let scrolled = self.call(Self::scrolled);
        adjustment.connect_value_changed(move |_| scrolled());
        let resized = self.call(Self::resized);
        adjustment.connect_changed(move |_| resized());
        let keys = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let weak = self.weak.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            guard(false, || weak.upgrade().is_some_and(|chat| chat.entry_key(key, modifiers))).into()
        });
        parts.entry.add_controller(keys);
        let preedit = self.on(|chat, text: String| chat.preedit_changed(&text));
        parts.entry.connect_preedit_changed(move |_, text| preedit(text.into()));
        let weak = self.weak.clone();
        self.buffer().connect_insert_text(move |buffer, position, text| {
            guard((), || {
                if let Some(chat) = weak.upgrade() {
                    chat.limit_insert(buffer, position, text);
                }
            });
        });
        let edited = self.call(|chat| {
            show_note(&chat.parts.cut_note, "", false);
            chat.sync_entry();
        });
        self.buffer().connect_changed(move |_| edited());
    }

    /// The widget that covers the whole window
    pub fn widget(&self) -> gtk::Widget {
        self.root.clone().upcast()
    }

    pub fn buffer(&self) -> gtk::TextBuffer {
        self.parts.entry.buffer()
    }

    /// The draft in the text field
    pub fn draft(&self) -> String {
        self.buffer().property("text")
    }

    pub fn adjustment(&self) -> gtk::Adjustment {
        self.parts.scroll.vadjustment()
    }

    fn route(&self, action: &str) -> String {
        thread_route(self.row.borrow().text("id"), action)
    }

    /// The board, while it shows this pane
    fn board(&self) -> Option<SwitchboardWindow> {
        let window = self.window.upgrade()?;
        let is_shown = window.state().chat.borrow().as_ref().is_some_and(|chat| std::ptr::eq(&**chat, self));
        is_shown.then_some(window)
    }

    /// The text field gets the focus.
    pub fn focus_entry(&self) {
        self.parts.entry.grab_focus();
    }

    // The visibility

    fn mapped(&self) {
        let Some(window) = self.window.upgrade() else { return };
        if let Some(surface) = window.surface() {
            let changed = self.call(Self::visibility_changed);
            let handler = surface.connect_notify_local(Some("state"), move |_, _| changed());
            self.surface_handler.replace(Some((surface, handler)));
        }
        self.visibility_changed();
    }

    fn unmapped(&self) {
        if let Some((surface, handler)) = self.surface_handler.take() {
            surface.disconnect(handler);
        }
        self.is_active.set(false);
        self.pause();
    }

    fn visibility_changed(&self) {
        let is_shown = self.window.upgrade().is_some_and(|window| window.is_board_shown() && window.get_visible());
        if is_shown == self.is_active.replace(is_shown) {
            return;
        }
        if is_shown {
            self.fetch(None);
        } else {
            self.pause();
        }
    }

    fn pause(&self) {
        self.cancel_poll();
        self.after_send.stop();
    }

    /// Ends the timers and keeps the draft.
    pub fn stop(&self) {
        let draft = self.draft();
        if let Some(window) = self.window.upgrade().filter(|_| !draft.is_empty()) {
            let identity = self.row.borrow().text("id").to_owned();
            window.state().chat_memory.drafts.borrow_mut().insert(identity, draft);
        }
        self.pause();
        self.fill_idle.stop();
        for (_, card) in self.request_cards.borrow().iter() {
            card.stop();
        }
    }

    // The session

    /// The session has new data.
    pub fn update_row(&self, row: Row) {
        let previous = self.row.replace(row.clone());
        let (title, subtitle) = head_texts(&row);
        if let Some(window) = self.window.upgrade() {
            let color = Some(row.text("sourceColor")).filter(|color| !color.is_empty());
            window.paint_dot(&self.parts.dot, color.unwrap_or(machine_hue(0)));
        }
        self.parts.title.set_text(c_text(&title));
        self.parts.subtitle.set_text(c_text(&subtitle));
        let is_only = is_send_only(&row);
        let was_send_only = self.is_send_only.replace(is_only);
        self.sync_entry();
        self.sync_requests();
        let is_same = |key: &str| field(&row, key) == field(&previous, key);
        if is_only {
            self.cancel_poll();
            self.turns.take();
            self.render(false);
        } else if !is_same("updatedAtMs") {
            self.fetch(None);
        } else if !is_same("state") || was_send_only {
            self.schedule();
        }
    }

    /// Shows the open approval and the open question of the session as cards. A card goes when the session no longer has its request.
    fn sync_requests(&self) {
        let old = self.request_cards.borrow().clone();
        let mut cards: Vec<(String, RequestCard)> = Vec::new();
        for (key, kind, value) in open_requests(&self.row.borrow()) {
            let known = old.iter().find(|(known, _)| *known == key).map(|(_, card)| card.clone());
            // A changed request of the same ID (for example the PC can take it now) builds again while nothing was sent.
            let known = known.filter(|card| !card.is_outdated(&value));
            let card = known.unwrap_or_else(|| RequestCard::new(kind, self.weak.clone(), value));
            cards.push((key, card));
        }
        let requests = &self.parts.requests;
        for (_, card) in &old {
            if !cards.iter().any(|(_, kept)| kept.widget() == card.widget()) {
                card.stop();
                requests.remove(card.widget());
            }
        }
        let mut previous: Option<gtk::Box> = None;
        for (_, card) in &cards {
            if card.widget().parent().is_none() {
                requests.insert_child_after(card.widget(), previous.as_ref());
            }
            previous = Some(card.widget().clone());
        }
        let has_key = |cards: &[(String, RequestCard)], key: &str| cards.iter().any(|(known, _)| known == key);
        let arrived = cards.iter().map(|(key, _)| key).find(|key| !has_key(&old, key)).cloned();
        requests.set_visible(!cards.is_empty());
        self.request_cards.replace(cards);
        let is_gone = |key: &String| !has_key(&self.request_cards.borrow(), key);
        if self.jump_request.borrow().as_ref().is_some_and(is_gone) {
            self.jump_request.take();
        }
        if let Some(arrived) = arrived {
            // Android: a reader at the end goes to the new request; a reader higher up gets the dot and the jump goes there.
            if self.is_pinned.get() {
                self.after_layout(move |chat| chat.show_request(Some(&arrived)));
            } else {
                self.jump_request.replace(Some(arrived));
                self.has_new_reply.set(true);
            }
        }
        self.render(false);
        self.sync_jump();
    }

    /// Runs the work after the next layout.
    fn after_layout(&self, work: impl Fn(&Self) + 'static) {
        let work = Cell::new(Some(self.call(work)));
        self.parts.scroll.add_tick_callback(move |_, _| {
            if let Some(work) = work.take() {
                glib::idle_add_local_once(work);
            }
            glib::ControlFlow::Break
        });
    }

    /// Scrolls the top of an open request card into view (Android `scrollToLatest` with a request key).
    fn show_request(&self, key: Option<&str>) {
        let cards = self.request_cards.borrow().clone();
        let wanted = cards.iter().find(|(known, _)| Some(&**known) == key).or(cards.first());
        let Some((_, card)) = wanted.filter(|(_, card)| card.widget().parent().is_some()) else { return };
        let Some(feed) = self.parts.requests.parent() else { return };
        let Some(point) = card.widget().compute_point(&feed, &graphene::Point::zero()) else { return };
        let adjustment = self.adjustment();
        adjustment.set_value(f64::from(point.y()).min(adjustment.upper() - adjustment.page_size()));
        self.is_pinned.set(self.is_at_end());
        self.has_new_reply.set(false);
        for (_, card) in &cards {
            card.arm();
        }
        self.sync_jump();
    }

    /// Sends an answer of a card with the body that the phone sends. The card shows the result.
    pub fn answer(&self, body: Value, is_next_step: bool, done: impl FnOnce(AnswerOutcome) + 'static) {
        let Some(window) = self.window.upgrade() else { return };
        let chat = self.weak.clone();
        window.request(self.route("answer"), Method::POST, Some(body), None, move |window, reply, _| {
            let error = reply.err().map(|error| error.text);
            done(answer_outcome(error.as_deref(), is_next_step));
            if chat.upgrade().is_some_and(|chat| chat.board().is_some()) {
                window.refresh(false, true);
            }
        });
    }

    // The text field

    fn limit_insert(&self, buffer: &gtk::TextBuffer, position: &mut gtk::TextIter, text: &str) {
        let room = DRAFT_LIMIT.saturating_sub(buffer.char_count() as usize);
        if py::char_len(text) > room {
            buffer.stop_signal_emission_by_name("insert-text");
            if room > 0 {
                buffer.insert(position, py::first_chars(text, room));
            }
            show_note(&self.parts.cut_note, DRAFT_CUT_NOTICE, true);
        }
    }

    pub fn preedit_changed(&self, text: &str) {
        self.has_preedit.set(!text.is_empty());
        self.parts.placeholder.set_visible(text.is_empty() && self.buffer().char_count() == 0);
    }

    fn sync_entry(&self) {
        let (parts, count, draft) = (&self.parts, self.buffer().char_count() as usize, self.draft());
        let composer = Composer::new(&self.row.borrow(), count, &self.outbox.borrow());
        show_note(&parts.footer_note, &composer.note, false);
        parts.composer.set_visible(composer.is_enabled);
        show_note(&parts.counter, &composer.counter, composer.is_at_limit);
        set_accessible_label(&parts.counter, &composer.counter_label);
        show_note(&parts.limit_note, &composer.warning, true);
        parts.placeholder.set_text("Write a message");
        parts.placeholder.set_visible(count == 0 && !self.has_preedit.get());
        set_accessible_label(&parts.entry, &composer.entry_label);
        parts.entry.set_sensitive(composer.is_enabled);
        let tooltip = if py::strip(&draft).is_empty() { "Write a message first" } else { "Send" };
        parts.send_button.set_tooltip_text(Some(tooltip));
        parts.send_button.set_sensitive(composer.can_send);
        parts.retry_button.set_sensitive(composer.is_enabled);
        parts.edit_button.set_sensitive(count == 0);
        parts.edit_button.set_tooltip_text((count > 0).then_some("Clear the current draft first"));
    }

    /// Enter sends the message, and Shift+Enter gives a new line. `true` when the pane takes the key.
    pub fn entry_key(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        let is_enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
        if self.has_preedit.get() || !is_enter || modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
            return false;
        }
        self.send();
        true
    }

    fn last_sent(&self) -> Option<Rc<SentItem>> {
        self.outbox.borrow().last().cloned()
    }

    fn last_failed(&self) -> Option<Rc<SentItem>> {
        self.last_sent().filter(|item| item.delivery.get().has_failed())
    }

    /// Takes the failed message away, or back into the text field.
    fn dismiss(&self, is_edit: bool) {
        let Some(item) = self.last_failed().filter(|_| !is_edit || self.buffer().char_count() == 0) else { return };
        self.outbox.borrow_mut().pop();
        if is_edit {
            self.buffer().set_text(&item.text);
            self.focus_entry();
        }
        self.sync_entry();
        self.render(false);
    }

    fn retry(&self) {
        let is_ready = !self.has_preedit.get() && self.parts.retry_button.get_sensitive();
        if let Some(item) = self.last_failed().filter(|_| is_ready) {
            self.post(item);
        }
    }

    /// Sends the draft.
    pub fn send(&self) {
        let text = self.draft();
        if self.has_preedit.get() || !self.parts.send_button.get_sensitive() || py::strip(&text).is_empty() {
            return;
        }
        let item = {
            let turns = self.turns.borrow();
            Rc::new(SentItem::new(
                text,
                random_uuid().replace('-', ""),
                now_ms(),
                turns.latest.as_deref().unwrap_or_default(),
            ))
        };
        self.buffer().set_text("");
        add_sent(&self.outbox, item.clone());
        self.post(item);
    }

    fn post(&self, item: Rc<SentItem>) {
        item.delivery.set(Delivery::Sending);
        self.sync_entry();
        self.render(false);
        let Some(window) = self.window.upgrade() else { return };
        let (body, outbox) = (item.body(), self.outbox.clone());
        // The message can have its result after the pane closed, and the next pane of the session shows it.
        window.request(self.route("message"), Method::POST, Some(body), None, move |window, reply, _| {
            let error = reply.err().map(|error| error.text);
            item.take_result(error.as_deref());
            let chat = window.state().chat.borrow().clone();
            if let Some(chat) = chat.filter(|chat| Rc::ptr_eq(&chat.outbox, &outbox)) {
                chat.message_done(item.delivery.get());
            }
        });
    }

    fn message_done(&self, delivery: Delivery) {
        self.sync_entry();
        self.render(false);
        if self.is_active.get() && !self.is_send_only.get() && delivery != Delivery::Failed {
            let refresh = self.call(Self::refresh_sent);
            let period = Duration::from_millis(CHAT_POLL_FAST_MS.into());
            self.after_send.set(glib::timeout_add_local_once(period, refresh));
            self.fetch(None);
        }
    }

    // The polls

    fn schedule(&self) {
        self.cancel_poll();
        if !self.is_active.get() || self.is_send_only.get() || self.after_send.is_set() {
            return;
        }
        let is_sending =
            self.last_sent().is_some_and(|item| matches!(item.delivery.get(), Delivery::Sending | Delivery::Sent));
        let is_fast = is_sending || self.row.borrow().text("state") == "working";
        let period = if is_fast { CHAT_POLL_FAST_MS } else { CHAT_POLL_MS };
        self.poll_period.set(Some(period));
        let tick = self.call(Self::tick);
        self.poll.set(glib::timeout_add_local_once(Duration::from_millis(period.into()), tick));
    }

    fn cancel_poll(&self) {
        self.poll.stop();
        self.poll_period.set(None);
    }

    fn refresh_sent(&self) {
        self.after_send.end();
        self.fetch(None);
    }

    fn tick(&self) {
        self.poll.end();
        self.poll_period.set(None);
        self.fetch(None);
    }

    /// Asks for the turns, or for the page before the oldest one.
    pub fn fetch(&self, before: Option<String>) {
        let Some(window) = self.board().filter(|_| self.is_active.get() && !self.is_send_only.get()) else { return };
        if self.is_loading.replace(true) {
            self.is_queued.set(true);
            return;
        }
        self.cancel_poll();
        let is_older = before.is_some();
        if is_older {
            self.parts.older.set_sensitive(false);
            self.parts.older.set_label("Loading...");
            self.parts.older.remove_css_class("chat-error");
        }
        let before = before.map(|before| format!("&before={}", quote(&before))).unwrap_or_default();
        let route = self.route("chat?tools=1") + &before;
        let chat = self.weak.clone();
        window.request(route, Method::GET, None, None, move |_, reply, _| {
            let Some(chat) = chat.upgrade().filter(|chat| chat.board().is_some()) else { return };
            let reply = reply.map_err(|error| error.text).map(|reply| match reply {
                Reply::Data(data) => data.into(),
                _ => Value::Null,
            });
            chat.fetched(reply, is_older);
        });
    }

    fn fetched(&self, reply: Result<Value, String>, is_older: bool) {
        self.is_loading.set(false);
        if self.is_send_only.get() {
            return;
        }
        let parts = &self.parts;
        if is_older {
            parts.older.set_sensitive(true);
            parts.older.set_label(if reply.is_err() { "Cannot load older turns. Tap to retry." } else { OLDER_LABEL });
            if reply.is_err() {
                parts.older.add_css_class("chat-error");
            }
        }
        match reply {
            Ok(reply) => {
                if parts.error.get_visible() {
                    show_note(&parts.error, "", false);
                }
                // No poll goes on after an error.
                if let Err(error) = Page::of(reply).and_then(|page| self.apply_page(page, is_older)) {
                    return print_error(error);
                }
            }
            Err(error) if !is_older => {
                let is_none = matches!(&*error, CHAT_NONE | ROUTE_NOT_AVAILABLE);
                if is_none {
                    self.turns.take();
                }
                let is_old = self.turns.borrow().latest.is_some();
                show_note(&parts.error, if is_old { CHAT_REFRESH_FAILED } else { &error }, error != CHAT_NONE);
                self.render(false);
            }
            Err(_) => {}
        }
        if self.is_queued.take() {
            self.fetch(None);
        } else {
            self.schedule();
        }
    }

    fn apply_page(&self, page: Page, is_older: bool) -> Result<(), String> {
        if is_older {
            self.turns.borrow_mut().take_older(page)?;
        } else {
            let has_settled = settle_sent(&self.outbox, &page.turns);
            let has_new_reply = self.turns.borrow_mut().take_latest(page);
            if has_new_reply && !self.is_pinned.get() {
                self.has_new_reply.set(true);
            }
            if has_settled {
                self.sync_entry();
            }
        }
        self.render(is_older);
        self.sync_jump();
        Ok(())
    }

    // The scroll position

    pub fn is_at_end(&self) -> bool {
        let adjustment = self.adjustment();
        adjustment.value() + adjustment.page_size() >= adjustment.upper() - 24.0
    }

    fn to_bottom(&self) {
        // Android JumpToLatestArrow: an open request first.
        if !self.request_cards.borrow().is_empty() {
            let wanted = self.jump_request.borrow().clone();
            self.show_request(wanted.as_deref());
            self.jump_request.take();
            return;
        }
        self.is_pinned.set(true);
        self.adjustment().set_value(self.adjustment().upper());
        self.sync_jump();
    }

    fn sync_jump(&self) {
        let has_content = !self.entries.borrow().is_empty() || !self.request_cards.borrow().is_empty();
        let is_shown = has_content && !self.is_at_end();
        let has_new_reply = self.has_new_reply.get() && is_shown;
        self.has_new_reply.set(has_new_reply);
        self.parts.jump.set_visible(is_shown);
        self.parts.jump_dot.set_visible(has_new_reply);
        let text = if has_new_reply { JUMP_TO_LATEST_NEW_REPLY } else { JUMP_TO_LATEST };
        set_accessible_label(&self.parts.jump_button, text);
    }

    fn scrolled(&self) {
        let value = self.adjustment().value();
        if self.anchor.get().is_none() {
            if self.is_at_end() {
                self.is_pinned.set(true);
            } else if value < self.last_value.get() {
                self.is_pinned.set(false);
            }
        }
        self.last_value.set(value);
        self.sync_jump();
    }

    fn resized(&self) {
        let adjustment = self.adjustment();
        let value = adjustment.value();
        if let Some(anchor) = self.anchor.get() {
            adjustment.set_value(adjustment.upper() - anchor);
        } else if self.is_pinned.get() {
            adjustment.set_value(adjustment.upper());
        }
        if adjustment.value() != value {
            // GTK emits "changed" inside the scroll's allocation, where the viewport misses the new value: allocate it again.
            glib::idle_add_local_once(self.call(|chat| {
                if let Some(viewport) = chat.parts.scroll.child() {
                    viewport.queue_allocate();
                }
            }));
        }
        self.sync_jump();
    }

    // The turns

    fn sync_delivery(&self) {
        let (parts, item) = (&self.parts, self.last_sent());
        let delivery = item.as_ref().map(|item| item.delivery.get());
        let has_failed = delivery.is_some_and(Delivery::has_failed);
        parts.actions.set_visible(has_failed);
        parts.retry_button.set_label(if delivery == Some(Delivery::Unknown) { "Send again" } else { "Retry" });
        let text = delivery_text(item.as_deref(), &self.row.borrow());
        show_note(&parts.status, &text, has_failed);
    }

    /// Shows the entries. Equal entries at the start keep their blocks. `is_older`: the user asked for older turns, and the list stays at its
    /// place.
    fn render(&self, is_older: bool) {
        let parts = &self.parts;
        let entries = self.turns.borrow().entries(&self.outbox.borrow());
        let has_cards = !self.request_cards.borrow().is_empty();
        let is_stale = parts.error.get_visible();
        let state = {
            let turns = self.turns.borrow();
            RenderState {
                has_cursor: turns.cursor.is_some(),
                note: turns.note(!entries.is_empty(), has_cards),
                delivery: self.last_sent().map(|item| item.delivery.get()),
                is_send_only: self.is_send_only.get(),
                session_state: field(&self.row.borrow(), "state").cloned(),
            }
        };
        let old = self.entries.borrow().clone();
        let has_other_staleness = self.is_stale.get() != is_stale;
        if entries == *old && !has_other_staleness && self.render_state.borrow().as_ref() == Some(&state) {
            return;
        }
        let (has_cursor, note) = (state.has_cursor, state.note);
        self.render_state.replace(Some(state));
        if is_older {
            let adjustment = self.adjustment();
            self.anchor.set(Some(adjustment.upper() - adjustment.value()));
            self.is_pinned.set(false);
        }
        parts.older.set_visible(has_cursor);
        // Android: CHAT_OLDER centered at the transcript inset, CHAT_EMPTY at the start with 16 px.
        let is_centered = note == CHAT_OLDER;
        let margin = if is_centered { 12 } else { 16 };
        parts.history_note.set_xalign(if is_centered { 0.5 } else { 0.0 });
        parts.history_note.set_margin_start(margin);
        parts.history_note.set_margin_end(margin);
        show_note(&parts.history_note, note, false);
        self.sync_delivery();
        self.fill_idle.stop();
        let is_equal = |index: &usize| {
            // After `restyle` there are no old entries.
            old.get(*index)
                .is_some_and(|entry| *entry == entries[*index] && !(has_other_staleness && entry.tools().is_some()))
        };
        let (start, mut end) = self.built.get();
        let kept = kept_blocks(start..end, entries.len(), is_equal);
        while end > kept.max(start) {
            if let Some(last) = parts.blocks.last_child() {
                parts.blocks.remove(&last);
            }
            end -= 1;
        }
        let entries = Rc::new(entries);
        self.entries.replace(entries.clone());
        self.is_stale.set(is_stale);
        self.built.set(if kept > 0 { (0, kept) } else { (entries.len(), entries.len()) });
        // Before its first layout, the chat has the width of the window.
        let width = match parts.scroll.width() {
            0 => self.window.upgrade().map_or(0, |window| window.width()),
            width => width,
        };
        self.fill(&entries, kept == 0, parts.scroll.height(), width);
        let weak = self.weak.clone();
        self.fill_idle.set(glib::idle_add_local(move || {
            let Some(chat) = weak.upgrade() else { return glib::ControlFlow::Break };
            let goes_on = guard(None, || Some(chat.fill_one(&entries)));
            if goes_on.is_none() {
                // A failed step does not run again.
                chat.fill_idle.end();
            }
            if goes_on == Some(true) { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        }));
    }

    /// Builds the next block while the program is idle. `false` at the end.
    fn fill_one(&self, entries: &Rc<Vec<PaneEntry>>) -> bool {
        let (start, end) = self.built.get();
        if start > 0 || end < entries.len() {
            self.fill(entries, start > 0, 0, 0);
            return true;
        }
        self.fill_idle.end();
        if self.anchor.get().is_some() {
            let entries = entries.clone();
            self.after_layout(move |chat| {
                if Rc::ptr_eq(&chat.entries.borrow().clone(), &entries) {
                    chat.resized();
                    chat.anchor.set(None);
                }
            });
        }
        false
    }

    fn fill(&self, entries: &[PaneEntry], is_up: bool, height: i32, width: i32) {
        fill_thread(&self.built, entries.len(), is_up, height.into(), |index| {
            self.add_block(entries, index, is_up, width).into()
        });
    }

    /// Adds the block of an entry and gives its height in this width. A width of 0 needs no height.
    fn add_block(&self, entries: &[PaneEntry], index: usize, is_first: bool, width: i32) -> i32 {
        let entry = &entries[index];
        let is_after_assistant = entry.tools().is_some() && index > 0 && entries[index - 1].is_assistant();
        let block = vertical(0);
        if index > 0 && (entry.is_mine() || entries[index - 1].is_mine()) {
            // Your band has its own lines.
            block.set_margin_top(2);
        } else if index > 0 && !is_after_assistant {
            let divider =
                gtk::Separator::builder().margin_start(12).margin_end(12).margin_top(2).margin_bottom(2).build();
            block.append(&divider);
        }
        if let Some(run) = entry.tools() {
            let inset = if is_after_assistant { 20 } else { 12 };
            block.append(&self.builder.tool_run(run, inset, self.is_stale.get()));
        } else if let Some(turn) = entry.turn(self.row.borrow().text("provider")) {
            let window = self.window.upgrade();
            let backgrounds = window.map(|window| window.state().palette.chat_code_backgrounds.borrow().clone());
            let backgrounds = backgrounds.unwrap_or_default();
            block.append(&self.builder.turn(&turn, &backgrounds[usize::from(turn.is_mine)]));
        }
        if is_first {
            self.parts.blocks.prepend(&block);
        } else {
            self.parts.blocks.append(&block);
        }
        if width == 0 {
            return 0;
        }
        let minimum = block.measure(gtk::Orientation::Horizontal, -1).0;
        block.measure(gtk::Orientation::Vertical, width.max(minimum)).1
    }

    /// Builds the turns again: the inline code background of their markup is a palette color.
    pub fn restyle(&self) {
        self.entries.take();
        self.render_state.take();
        self.render(false);
    }
}

impl Drop for RemoteChat {
    fn drop(&mut self) {
        self.pause();
        self.fill_idle.stop();
    }
}
