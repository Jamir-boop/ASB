//! The copy of the reference of a session, and the check marks on a card after a copy, a mute, or a Read.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib};

use super::state::Source;
use super::window::SwitchboardWindow;
use crate::logic::cards::copy::{COPY_KINDS, CopyKind, WheelState, card_copy};
use crate::logic::cards::times::now_ms;
use crate::logic::layout_file::BoardView;
use crate::logic::row::RowRead;
use crate::ui::helpers::c_text;
use crate::ui::host::Card;

/// Puts a text on the clipboard.
pub type SetClipboard = fn(&gdk::Clipboard, &str) -> Result<(), String>;

/// The tags of the corner buttons, and the copy
pub struct Copy {
    pub wheel: Cell<WheelState>,
    pub hovered: RefCell<Option<gtk::Button>>,
    pub focused: RefCell<Option<gtk::Button>>,
    pub rest_timer: Source,
    /// The time in s when the pointer came on the hovered button (`asb_rest_at`)
    pub rested_at: Cell<Option<f64>>,
    /// The button that asked last for its tag (`choice_tag_button`)
    pub choice_button: RefCell<Option<gtk::Button>>,
    /// The tag of `choice_button` shows (`asb_tag_shown`).
    pub is_tag_shown: Cell<bool>,
    /// The time of the check after a copy or a mute. Only tests change it.
    pub feedback_ms: Cell<u64>,
    /// Only tests change it: GTK gives no error here.
    pub set_clipboard: Cell<SetClipboard>,
}

impl Default for Copy {
    fn default() -> Self {
        Self {
            wheel: Cell::default(),
            hovered: RefCell::default(),
            focused: RefCell::default(),
            rest_timer: Source::default(),
            rested_at: Cell::default(),
            choice_button: RefCell::default(),
            is_tag_shown: Cell::default(),
            feedback_ms: Cell::new(1600),
            set_clipboard: Cell::new(|clipboard, text| {
                clipboard.set_text(c_text(text));
                Ok(())
            }),
        }
    }
}

impl fmt::Debug for Copy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Copy").field("wheel", &self.wheel).finish_non_exhaustive()
    }
}

fn copy_error(object: &str) -> String {
    format!("Cannot copy the {object}: ")
}

impl SwitchboardWindow {
    /// Copies a text of a session. The error is the whole line for the user.
    pub(super) fn copy_text(&self, kind: &CopyKind, text: &str) -> Result<(), String> {
        let result = self.state().copy.set_clipboard.get()(&WidgetExt::clipboard(self), text);
        result.map_err(|error| copy_error(kind.object) + &error)
    }

    /// The action `win.copy-reference`
    pub fn copy_reference(&self, identity: &str) {
        self.copy_session(identity, None);
    }

    /// Copies the reference or the name of a session, as the choice says. The check shows on its card, and in its open panel.
    pub(super) fn copy_session(&self, identity: &str, panel: Option<&gtk::Popover>) {
        let state = self.state();
        let widget = state.cards.focus_widgets.borrow().get(identity).cloned();
        let Some((widget, card)) = widget.and_then(|widget| Some((widget.clone(), Card::of(&widget)?))) else { return };
        let choice = state.layout.borrow().copy_kind;
        let kind = COPY_KINDS.iter().find(|kind| kind.name == choice).unwrap_or(&COPY_KINDS[0]);
        let Ok(value) = card_copy(&card.row.borrow(), kind.name) else { return };
        if state.is_closed.get() {
            return;
        }
        self.ensure_card_controls(&widget);
        // The check of an earlier copy must not stay on after this one fails.
        let has_muted_feedback = card.mute_done.borrow().is_some();
        self.cancel_card_copy(&widget);
        if has_muted_feedback {
            self.update_open_state(&widget, now_ms());
        }
        let errors = &state.actions.errors;
        if let Err(error) = self.copy_text(kind, &value) {
            errors.borrow_mut().insert(identity.into(), error);
            self.update_card_actions(&widget, false);
            self.update_open_state(&widget, now_ms());
            return;
        }
        let is_copy_error = |error: &String| COPY_KINDS.iter().any(|kind| error.starts_with(&copy_error(kind.object)));
        let has_copy_error = errors.borrow().get(identity).is_some_and(is_copy_error);
        if has_copy_error {
            errors.borrow_mut().remove(identity);
            self.update_open_state(&widget, now_ms());
        }
        self.confirm_card_feedback(&widget, None);
        if let Some(panel) = panel {
            self.confirm_panel_copy(panel, kind.name);
        }
    }

    /// Ends the check mark of a copy or of a mute on a card.
    pub(crate) fn cancel_card_copy(&self, widget: &gtk::Widget) {
        if let Some(card) = Card::of(widget) {
            card.copy_timer.stop();
            card.mute_done.take();
        }
    }

    /// Shows the check on the copy button, or with `done` this text on the card.
    pub(super) fn confirm_card_feedback(&self, widget: &gtk::Widget, done: Option<String>) {
        let Some(card) = Card::of(widget) else { return };
        self.cancel_card_copy(widget);
        let has_text = done.is_some();
        card.mute_done.replace(done);
        let weak = widget.downgrade();
        let ended = self.call(move |window| {
            let Some(widget) = weak.upgrade() else { return };
            let Some(card) = Card::of(&widget) else { return };
            card.copy_timer.end();
            card.mute_done.take();
            if window.is_shown_comfortable(&widget, &card) {
                window.update_card_actions(&widget, false);
                if has_text {
                    window.update_open_state(&widget, now_ms());
                }
            }
        });
        let time = Duration::from_millis(self.state().copy.feedback_ms.get());
        card.copy_timer.set(glib::timeout_add_local_once(time, ended));
        self.update_card_actions(widget, false);
        if has_text {
            self.update_open_state(widget, now_ms());
        }
    }

    /// Shows the check on the Read button.
    pub(super) fn confirm_read(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        self.clear_read_feedback(widget);
        let (generation, weak) = (card.read_generation.get(), widget.downgrade());
        let ended = self.call(move |window| {
            let Some(widget) = weak.upgrade() else { return };
            let Some(card) = Card::of(&widget) else { return };
            card.read_timer.end();
            if card.read_generation.get() == generation && window.is_shown_comfortable(&widget, &card) {
                window.update_card_actions(&widget, false);
            }
        });
        card.read_timer.set(glib::timeout_add_local_once(Duration::from_millis(1600), ended));
        self.update_card_actions(widget, false);
    }

    /// The board is open, and the card is the Comfortable one that shows its session now.
    fn is_shown_comfortable(&self, widget: &gtk::Widget, card: &Card) -> bool {
        let state = self.state();
        let is_shown =
            state.cards.focus_widgets.borrow().get(card.row.borrow().text("id")).is_some_and(|shown| shown == widget);
        !state.is_closed.get() && is_shown && card.view.get() == Some(BoardView::Comfortable)
    }
}
