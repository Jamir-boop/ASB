//! The cards of an open question and of an open approval in the chat pane.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{glib, pango};

use super::view::RemoteChat;
use crate::logic::chat_cards::{
    CardStatus, Decision, QuestionState, RequestKind, always_label, approval_details, decision_body,
};
use crate::logic::chat_rules::{AnswerOutcome, NEXT_STEP_HELP, NEXT_STEP_UNAVAILABLE, NOTE_LIMIT, approval_labels};
use crate::logic::row::{Row, RowRead};
use crate::ui::callback::{Source, guard};
use crate::ui::helpers::{c_text, set_accessible_label, set_css_class};

const ARM_TIME: Duration = Duration::from_secs(1);

fn request_label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(c_text(text))
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .width_chars(1)
        .build();
    label.add_css_class(class);
    label
}

fn card_box() -> gtk::Box {
    let root = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).margin_bottom(12).build();
    root.add_css_class("chat-request");
    root
}

fn entry(placeholder: &str, limit: usize) -> gtk::Entry {
    let entry = gtk::Entry::builder().placeholder_text(c_text(placeholder)).max_length(limit as i32).build();
    entry.add_css_class("chat-other");
    set_accessible_label(&entry, placeholder);
    entry
}

/// A callback of a card: it holds the card only as a weak reference.
fn on<C: 'static>(card: &Rc<C>, work: impl Fn(&Rc<C>) + 'static) -> impl Fn() + 'static {
    let card = Rc::downgrade(card);
    move || {
        guard((), || {
            if let Some(card) = card.upgrade() {
                work(&card);
            }
        });
    }
}

/// The widgets of a question that the PC can take
#[derive(Debug)]
pub struct QuestionParts {
    /// The label and the button of each choice of each question
    pub buttons: Vec<Vec<(String, gtk::CheckButton)>>,
    /// The Other text of each question that takes one
    pub entries: Vec<Option<gtk::Entry>>,
    pub note: gtk::Label,
    pub send_button: gtk::Button,
}

/// Android `QuestionCardPanel` in the chat: the choices of each question, the Other text, and Send. The choices live in this card only.
#[derive(Debug)]
pub struct QuestionCard {
    chat: Weak<RemoteChat>,
    root: gtk::Box,
    pub state: RefCell<QuestionState>,
    /// `None` for a question that the PC cannot take now
    pub parts: OnceCell<QuestionParts>,
    is_syncing: Cell<bool>,
}

impl QuestionCard {
    pub fn new(chat: Weak<RemoteChat>, question: Row) -> Rc<Self> {
        let state = QuestionState::new(question);
        let card = Rc::new(Self {
            chat,
            root: card_box(),
            state: state.clone().into(),
            parts: OnceCell::new(),
            is_syncing: false.into(),
        });
        let (mut buttons, mut entries) = (Vec::new(), Vec::new());
        for (index, item) in state.items().into_iter().enumerate() {
            let head = gtk::Box::new(gtk::Orientation::Vertical, 2);
            if !item.text("header").is_empty() {
                head.append(&request_label(item.text("header"), "chat-request-caption"));
            }
            head.append(&request_label(item.text("question"), "chat-request-title"));
            card.root.append(&head);
            // A question that the PC cannot take now shows only its words and why: no control that can only fail.
            if !state.is_blocked() {
                buttons.push(card.choices(index, item));
                entries.push(card.other(index, item, state.other_limit()));
            }
        }
        let caption = |text: &str| card.root.append(&request_label(text, "chat-request-caption"));
        if state.is_blocked() {
            let reason = state.value.text("unavailable");
            caption(if reason.is_empty() { NEXT_STEP_UNAVAILABLE } else { reason });
            return card;
        }
        // The steps that the agent can do itself on the PC, as plain lines: they are not choices.
        for action in state.app_actions() {
            caption(&format!("On the PC: {action}"));
        }
        if state.is_next_step() {
            caption(NEXT_STEP_HELP);
        }
        let note = request_label("", "chat-request-caption");
        set_accessible_label(&note, "");
        card.root.append(&note);
        let send_button = gtk::Button::with_label("Send");
        send_button.add_css_class("suggested-action");
        send_button.add_css_class("chat-request-send");
        let send = on(&card, Self::send);
        send_button.connect_clicked(move |_| send());
        card.root.append(&send_button);
        let _ = card.parts.set(QuestionParts { buttons, entries, note, send_button });
        card.sync();
        card
    }

    fn choices(self: &Rc<Self>, index: usize, item: &Row) -> Vec<(String, gtk::CheckButton)> {
        let options = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let choices = QuestionState::choices(item);
        let (count, is_multiple) = (choices.len(), item.truthy("multiSelect"));
        let mut row: Vec<(String, gtk::CheckButton)> = Vec::new();
        for (number, choice) in choices.into_iter().enumerate() {
            let button = gtk::CheckButton::new();
            if let Some((_, first)) = row.first().filter(|_| !is_multiple) {
                button.set_group(Some(first));
            }
            let text = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .valign(gtk::Align::Center)
                .margin_start(8)
                .hexpand(true)
                .build();
            text.append(&request_label(choice.label, "chat-option-label"));
            if !choice.description.is_empty() {
                text.append(&request_label(choice.description, "chat-request-caption"));
            }
            button.set_child(Some(&text));
            button.add_css_class("chat-option");
            if number == 0 {
                button.add_css_class("chat-option-first");
            }
            if number + 1 == count {
                button.add_css_class("chat-option-last");
            }
            let (card, label) = (Rc::downgrade(self), choice.label.to_owned());
            button.connect_toggled(move |button| {
                guard((), || {
                    if let Some(card) = card.upgrade() {
                        card.toggled(index, &label, button.is_active());
                    }
                });
            });
            options.append(&button);
            row.push((choice.label.into(), button));
        }
        if !row.is_empty() {
            self.root.append(&options);
        }
        row
    }

    fn other(self: &Rc<Self>, index: usize, item: &Row, limit: usize) -> Option<gtk::Entry> {
        let other = QuestionState::takes_other(item).then(|| entry("Other", limit))?;
        let card = Rc::downgrade(self);
        other.connect_changed(move |entry| {
            guard((), || {
                if let Some(card) = card.upgrade() {
                    card.typed(index, &entry.text());
                }
            });
        });
        let send = on(self, Self::send);
        other.connect_activate(move |_| send());
        self.root.append(&other);
        Some(other)
    }

    fn toggled(&self, index: usize, label: &str, is_active: bool) {
        if self.is_syncing.get() {
            return;
        }
        let has_changed = self.state.borrow_mut().toggled(index, label, is_active);
        if has_changed {
            self.sync();
        }
    }

    fn typed(&self, index: usize, text: &str) {
        if !self.is_syncing.get() {
            self.state.borrow_mut().typed(index, text);
            self.sync();
        }
    }

    /// Shows the choices, the state line, and the state of Send. In the chat a card takes input only while it is ready.
    pub fn sync(&self) {
        let Some(parts) = self.parts.get() else { return };
        let state = self.state.borrow().clone();
        let is_ready = state.status == CardStatus::Ready;
        self.is_syncing.set(true);
        for (index, (row, entry)) in parts.buttons.iter().zip(&parts.entries).enumerate() {
            for (label, button) in row {
                let is_selected = state.is_selected(index, label);
                button.set_active(is_selected);
                set_css_class(button, "chat-option-selected", is_selected);
                button.set_sensitive(is_ready);
            }
            if let Some(entry) = entry {
                if entry.text() != *state.other[index] {
                    entry.set_text(c_text(&state.other[index]));
                }
                entry.set_sensitive(is_ready);
            }
        }
        self.is_syncing.set(false);
        let note = state.status.line(RequestKind::Question);
        parts.note.set_text(c_text(note));
        parts.note.set_visible(!note.is_empty());
        set_accessible_label(&parts.note, note);
        parts.send_button.set_sensitive(is_ready && state.answers().is_some());
        parts.send_button.update_property(&[gtk::accessible::Property::Description(state.send_description())]);
    }

    pub fn send(self: &Rc<Self>) {
        let Some(body) = self.state.borrow().body() else { return };
        let is_next_step = self.state.borrow().is_next_step();
        self.set_status(CardStatus::Sending);
        let Some(chat) = self.chat.upgrade() else { return };
        let card = Rc::downgrade(self);
        chat.answer(body, is_next_step, move |outcome| {
            if let Some(card) = card.upgrade() {
                card.set_status(CardStatus::of_question(outcome));
            }
        });
    }

    fn set_status(&self, status: CardStatus) {
        self.state.borrow_mut().status = status;
        self.sync();
    }
}

/// Android `ApprovalCardPanel` in the chat: the request, its details, an optional deny note, and Deny and Allow.
#[derive(Debug)]
pub struct ApprovalCard {
    chat: Weak<RemoteChat>,
    root: gtk::Box,
    value: Row,
    pub status: RefCell<CardStatus>,
    /// The note for the agent
    pub entry: Option<gtk::Entry>,
    pub line: gtk::Label,
    /// Deny, Allow, and Always allow for a request with its label
    pub buttons: Vec<gtk::Button>,
    /// The buttons work.
    pub is_armed: Cell<bool>,
    arm_timer: Source,
}

impl ApprovalCard {
    pub fn new(chat: Weak<RemoteChat>, approval: Row) -> Rc<Self> {
        let root = card_box();
        let (deny, allow) = approval_labels(&approval);
        let title = request_label(approval.text("title"), "chat-request-title");
        set_accessible_label(&title, &format!("Approval request: {}", approval.text("title")));
        root.append(&title);
        for detail in approval_details(&approval) {
            let block = gtk::Box::new(gtk::Orientation::Vertical, 2);
            block.append(&request_label(detail.label, "chat-request-caption"));
            let text = request_label(detail.text, "chat-request-item");
            if detail.is_mono {
                text.add_css_class("chat-request-mono");
            }
            block.append(&text);
            root.append(&block);
        }
        let takes_note = approval.get("note") == Some(&true.into());
        let note = takes_note.then(|| entry(&format!("Note for the agent (sent with {deny})"), NOTE_LIMIT));
        if let Some(note) = &note {
            root.append(note);
        }
        let line = request_label("", "chat-request-caption");
        root.append(&line);
        let row = gtk::Box::builder().spacing(8).homogeneous(true).build();
        root.append(&row);
        let choices =
            [(Decision::Deny, Some(deny), "chat-request-outline"), (Decision::Allow, Some(allow), "suggested-action")];
        let always = (Decision::AllowAlways, always_label(&approval), "suggested-action");
        let mut buttons = Vec::new();
        for (decision, label, class) in choices.into_iter().chain([always]) {
            let Some(label) = label else { continue };
            let button = gtk::Button::with_label(c_text(label));
            button.add_css_class(class);
            button.add_css_class("chat-request-send");
            row.append(&button);
            buttons.push((decision, button));
        }
        let card = Rc::new(Self {
            chat,
            root,
            status: RefCell::default(),
            entry: note,
            line,
            buttons: buttons.iter().map(|(_, button)| button.clone()).collect(),
            is_armed: Cell::default(),
            arm_timer: Source::default(),
            value: approval,
        });
        for (decision, button) in buttons {
            let decide = on(&card, move |card: &Rc<Self>| card.decide(decision));
            button.connect_clicked(move |_| decide());
        }
        card.arm();
        card
    }

    /// Does not enable a button at a new place under the pointer: the buttons work 1 s after the card shows or moves.
    pub fn arm(self: &Rc<Self>) {
        self.is_armed.set(false);
        let armed = on(self, |card: &Rc<Self>| {
            card.arm_timer.end();
            card.is_armed.set(true);
            card.sync();
        });
        self.arm_timer.set(glib::timeout_add_local_once(ARM_TIME, armed));
        self.sync();
    }

    pub fn stop(&self) {
        self.arm_timer.stop();
    }

    pub fn sync(&self) {
        let status = self.status.borrow().clone();
        let is_ready = status == CardStatus::Ready;
        if let Some(entry) = &self.entry {
            entry.set_sensitive(is_ready);
        }
        for button in &self.buttons {
            button.set_sensitive(is_ready && self.is_armed.get());
        }
        let text = status.line(RequestKind::Approval);
        self.line.set_text(c_text(text));
        self.line.set_visible(!text.is_empty());
    }

    pub fn decide(self: &Rc<Self>, decision: Decision) {
        if *self.status.borrow() != CardStatus::Ready || !self.is_armed.get() {
            return;
        }
        let note = self.entry.as_ref().map(|entry| entry.text()).unwrap_or_default();
        let body = decision_body(&self.value, decision, &note);
        self.set_status(CardStatus::Sending);
        let Some(chat) = self.chat.upgrade() else { return };
        let card = Rc::downgrade(self);
        chat.answer(body, false, move |outcome| {
            if let Some(card) = card.upgrade() {
                card.finished(outcome);
            }
        });
    }

    fn finished(&self, outcome: AnswerOutcome) {
        let is_over = matches!(outcome, AnswerOutcome::Sent | AnswerOutcome::Closed | AnswerOutcome::Replaced);
        self.status.replace(CardStatus::of_approval(outcome));
        if let Some(entry) = self.entry.as_ref().filter(|_| is_over) {
            entry.set_text("");
        }
        self.sync();
    }

    fn set_status(&self, status: CardStatus) {
        self.status.replace(status);
        self.sync();
    }
}

impl Drop for ApprovalCard {
    fn drop(&mut self) {
        self.arm_timer.stop();
    }
}

/// The card of an open request
#[derive(Clone, Debug)]
pub enum RequestCard {
    Approval(Rc<ApprovalCard>),
    Question(Rc<QuestionCard>),
}

impl RequestCard {
    pub fn new(kind: RequestKind, chat: Weak<RemoteChat>, value: Row) -> Self {
        match kind {
            RequestKind::Approval => Self::Approval(ApprovalCard::new(chat, value)),
            RequestKind::Question => Self::Question(QuestionCard::new(chat, value)),
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        match self {
            Self::Approval(card) => &card.root,
            Self::Question(card) => &card.root,
        }
    }

    /// The same request with other data. A card whose answer is on its way or out stays as it is.
    pub fn is_outdated(&self, value: &Row) -> bool {
        match self {
            Self::Approval(card) => card.value != *value && *card.status.borrow() == CardStatus::Ready,
            Self::Question(card) => {
                let state = card.state.borrow();
                state.value != *value && state.status == CardStatus::Ready
            }
        }
    }

    pub fn arm(&self) {
        if let Self::Approval(card) = self {
            card.arm();
        }
    }

    pub fn stop(&self) {
        if let Self::Approval(card) = self {
            card.stop();
        }
    }
}
