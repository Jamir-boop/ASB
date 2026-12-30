//! The keys of the window, its focus, the numbers on the cards, and the popovers that stop them.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fmt;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib::translate::IntoGlib;
use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::Value;

use super::state::Source;
use super::window::SwitchboardWindow;
use crate::logic::cards::motion::{number_key, number_key_rows};
use crate::logic::cards::{MORE_ID, NUMBER_HOLD_MS};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::logic::zoom::{DEFAULT_ZOOM, zoom_step};
use crate::ui::callback::print_error;
use crate::ui::columns::SessionColumn;
use crate::ui::helpers::{CARD_KEY_ALT, CARD_KEY_MASK, CARD_KEY_SLOTS, SHORTCUT_MASK};
use crate::ui::host::Card;
use crate::ui::popover::InactiveTimer;
use crate::ui::{EmissionHook, PopoverChange};

/// The keys, the focus, and the open popovers of the window
#[derive(Default)]
pub struct Keys {
    /// The wait before the numbers show
    pub number_hold: Source,
    pub number_idle: Source,
    pub number_scroll: Source,
    pub pressed_number: RefCell<Option<gtk::Widget>>,
    pub are_numbers_shown: Cell<bool>,
    /// The sessions of Ctrl+1 to Ctrl+9
    pub number_keys: RefCell<Vec<String>>,
    pub open_popovers: RefCell<HashSet<gtk::Popover>>,
    /// `render` takes it away while it moves the cards.
    pub popover_hook: RefCell<Option<EmissionHook>>,
    pub inactive_timer: InactiveTimer,
    pub focused_id: RefCell<Option<String>>,
    pub focus_generation: Cell<u64>,
    pub key_focus_row: RefCell<Option<gtk::Widget>>,
    /// The cards whose corner buttons Escape hid
    pub dismissed_cards: RefCell<Vec<gtk::Widget>>,
}

impl fmt::Debug for Keys {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Keys").field("number_keys", &self.number_keys).finish_non_exhaustive()
    }
}

/// What a key does with the numbers and the zoom
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberKey {
    /// A Control key. `true`: no other modifier is down, so the numbers can show after the hold.
    Hold(bool),
    Open(u32),
    /// The steps, or 0 for 100%
    Zoom(i32),
    /// Another key. `true`: Control is down, so the numbers hide.
    Other(bool),
}

/// The X keysyms: 0 and keypad 0 reset the zoom (and open no card); plus, equal, and keypad plus zoom in; minus and keypad minus zoom out. Shift is
/// free with plus, as many layouts send Ctrl+Shift+equal as plus.
pub fn number_key_action(key: gdk::Key, modifiers: gdk::ModifierType) -> NumberKey {
    let (control, shift) = (gdk::ModifierType::CONTROL_MASK, gdk::ModifierType::SHIFT_MASK);
    let held = modifiers & (SHORTCUT_MASK | shift | gdk::ModifierType::HYPER_MASK);
    if matches!(key, gdk::Key::Control_L | gdk::Key::Control_R) {
        // The state is from before the press: key repeat and a hold that a popup interrupted already have Control.
        return NumberKey::Hold(held.is_empty());
    }
    match (number_key(key.into_glib()), key.into_glib()) {
        (number @ 1.., _) if held == control => NumberKey::Open(number),
        (_, 0x2b | 0xffab) if held == control || held == control | shift => NumberKey::Zoom(1),
        (_, 0x3d) if held == control => NumberKey::Zoom(1),
        (_, 0x2d | 0xffad) if held == control => NumberKey::Zoom(-1),
        (_, 0x30 | 0xffb0) if held == control => NumberKey::Zoom(0),
        _ => NumberKey::Other(held.contains(control)),
    }
}

fn number_label(card: &gtk::Widget) -> Option<gtk::Label> {
    Card::of(card)?.parts.borrow().number.clone()
}

/// Only a Comfortable card has a box of corner buttons.
pub(crate) fn is_comfortable(card: &gtk::Widget) -> bool {
    Card::of(card).is_some_and(|card| card.parts.borrow().actions.is_some())
}

/// The card that a widget is in, or itself
pub(crate) fn card_row(widget: &gtk::Widget) -> Option<gtk::Widget> {
    widget.ancestor(gtk::ListBoxRow::static_type())
}

/// A corner button with a choice, which its tag shows
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CornerChoice {
    Copy,
    Mute,
    Drawer,
}

/// The choice of a corner button, with its card
pub(crate) fn corner_choice(button: &gtk::Widget) -> Option<(CornerChoice, Rc<Card>)> {
    let card = Card::of(&card_row(button)?)?;
    let choice = {
        let parts = card.parts.borrow();
        let is =
            |part: &Option<gtk::Button>| part.as_ref().is_some_and(|part| part.upcast_ref::<gtk::Widget>() == button);
        [
            (CornerChoice::Copy, &parts.copy_button),
            (CornerChoice::Mute, &parts.mute_button),
            (CornerChoice::Drawer, &parts.drawer_button),
        ]
        .into_iter()
        .find_map(|(choice, part)| is(part).then_some(choice))
    }?;
    Some((choice, card))
}

fn is_text_field(focus: Option<&gtk::Widget>) -> bool {
    focus.is_some_and(|focus| focus.is::<gtk::Editable>() || focus.is::<gtk::TextView>())
}

impl SwitchboardWindow {
    // The cards

    /// The cards that show now, in the order of the board
    pub(crate) fn shown_cards(&self) -> Vec<gtk::Widget> {
        let cards = &self.state().cards;
        let shown = cards.focus_widgets.borrow();
        cards.row_order.borrow().iter().filter_map(|identity| shown.get(identity).cloned()).collect()
    }

    pub(super) fn cached_card(&self, identity: &str) -> Option<gtk::Widget> {
        self.state().cards.row_cache.borrow().get(identity).cloned()
    }

    /// The row panel, while it shows
    pub(super) fn open_panel(&self) -> Option<gtk::Popover> {
        self.state().actions.context_menu.borrow().clone().filter(|panel| panel.get_visible())
    }

    // The focus

    fn focused(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(self)
    }

    /// The session of the card that has the focus, also in one of its buttons or in its panel
    pub fn focus_key(&self) -> Option<String> {
        let mut widget = self.focused();
        while let Some(shown) = widget {
            if let Some(card) = Card::of(&shown).filter(|card| !card.focus_key.is_empty()) {
                return Some(card.focus_key.clone());
            }
            widget = shown.parent();
        }
        None
    }

    /// The focus is on another widget.
    pub fn focus_changed(&self) {
        let (state, keys) = (self.state(), &self.state().keys);
        let has_toast = state.opening.no_open_toast.borrow().is_some();
        if let Some(identity) = has_toast.then(|| self.focus_key()).flatten() {
            self.dismiss_no_open_toast(Some(&identity));
        }
        // A repack makes GTK move focus to a column or to nothing; only a user focus change cancels a queued restore.
        let columns = [gtk::ListBox::static_type(), SessionColumn::static_type()];
        if self.focused().is_some_and(|focus| !columns.contains(&focus.type_())) {
            keys.focus_generation.set(keys.focus_generation.get() + 1);
        }
        if (keys.are_numbers_shown.get() || keys.number_hold.is_set()) && self.numbers_blocked() {
            self.hide_numbers();
        }
    }

    /// The focus is on another widget, or it shows or hides. Focus from a mouse click must not change the row, so the row has a class only while the
    /// focus in it is visible.
    pub fn key_focus_changed(&self) {
        let (keys, copy) = (&self.state().keys, &self.state().copy);
        let focus = self.focused().filter(|_| self.gets_focus_visible());
        let row = focus.as_ref().and_then(card_row);
        let previous = keys.key_focus_row.borrow().clone();
        if row != previous {
            if row.as_ref().is_some_and(|row| !self.card_dismissed(row)) && !self.restore_card_controls(None) {
                return;
            }
            keys.key_focus_row.replace(row.clone());
            if let Some(previous) = previous {
                previous.remove_css_class("asb-key-focus");
                self.draw_pocket_text(&previous);
                self.update_card_actions(&previous, false);
            }
            if let Some(row) = &row {
                row.add_css_class("asb-key-focus");
                self.draw_pocket_text(row);
                self.update_card_actions(row, false);
            }
        }
        // The tag of the copy button under the pointer stays until the pointer leaves.
        let old = copy.focused.borrow().clone();
        let is_left = |old: &gtk::Button| copy.hovered.borrow().as_ref() != Some(old);
        if focus
            .as_ref()
            .is_some_and(|focus| focus.has_css_class("asb-card-action") || focus.has_css_class("asb-open-chip"))
            && !self.restore_card_controls(row.as_ref())
        {
            return;
        }
        let choice = focus.filter(|focus| corner_choice(focus).is_some()).and_downcast::<gtk::Button>();
        if let Some(old) = old.filter(|old| choice.as_ref() != Some(old) && is_left(old)) {
            self.show_copy_tag(&old, false);
        }
        copy.focused.replace(choice.clone());
        if let Some(choice) = choice {
            self.show_copy_tag(&choice, true);
        }
    }

    // The corner buttons that Escape hides

    /// Escape with nothing to clear hides the corner buttons, the pocket, and the tags of the hovered or focused card (WCAG 1.4.13). `false` when
    /// there is no such card.
    pub fn dismiss_card_controls(&self) -> bool {
        let state = self.state();
        let mut cards: Vec<gtk::Widget> = Vec::new();
        for card in [&state.cards.hovered_card, &state.keys.key_focus_row]
            .map(|card| card.borrow().clone())
            .into_iter()
            .flatten()
        {
            if is_comfortable(&card) && !card.has_css_class("asb-dismissed") && !cards.contains(&card) {
                cards.push(card);
            }
        }
        for card in &cards {
            card.add_css_class("asb-dismissed");
            self.set_controls_reachable(card, false);
            let parts = Card::of(card).map(|card| card.parts.borrow().clone()).unwrap_or_default();
            for button in [parts.copy_button, parts.mute_button, parts.drawer_button].iter().flatten() {
                self.hide_copy_tag(button, false);
            }
            if self.focused().is_some_and(|focus| focus != *card && focus.is_ancestor(card)) {
                card.grab_focus();
            }
        }
        let has_cards = !cards.is_empty();
        cards.retain(|card| !self.card_dismissed(card));
        state.keys.dismissed_cards.borrow_mut().extend(cards);
        has_cards
    }

    /// `false` when the card has no pin button: it was dismissed and is Compact now. 1.26.0 raises AttributeError there.
    fn set_controls_reachable(&self, card: &gtk::Widget, is_reachable: bool) -> bool {
        let parts = Card::of(card).map(|card| card.parts.borrow().clone()).unwrap_or_default();
        if parts.open_chips.is_some() {
            self.update_card_actions(card, false);
        }
        self.draw_pocket_text(card);
        let Some(pin) = parts.pin_button else {
            print_error("AttributeError: 'ListBoxRow' object has no attribute 'asb_pin_button'");
            return false;
        };
        for button in [parts.drawer_button, parts.mute_button, parts.copy_button].iter().flatten() {
            button.set_can_target(is_reachable);
        }
        pin.set_can_target(is_reachable);
        true
    }

    /// Returning to the card that Escape dismissed keeps its controls hidden; another card shows them again.
    pub fn card_dismissed(&self, card: &gtk::Widget) -> bool {
        self.state().keys.dismissed_cards.borrow().contains(card)
    }

    /// A new hover, a new key focus row, or Tab into a corner button shows the controls again: of this card, or of each one. `false` for a card that is
    /// Compact now: it stays in the list, and the caller ends at this line, as with the exception of 1.26.0.
    #[must_use]
    pub fn restore_card_controls(&self, card: Option<&gtk::Widget>) -> bool {
        let dismissed = &self.state().keys.dismissed_cards;
        let mut restored = dismissed.borrow().clone();
        restored.retain(|known| card.is_none_or(|card| known == card));
        for card in restored {
            card.remove_css_class("asb-dismissed");
            if !self.set_controls_reachable(&card, true) {
                return false;
            }
            dismissed.borrow_mut().retain(|known| *known != card);
        }
        true
    }

    // The popovers

    /// A popover of any window mapped or unmapped. Only the popovers of this window count.
    pub fn popover_visibility(&self, popover: &gtk::Popover, change: PopoverChange) {
        if popover.root().as_ref() != Some(self.upcast_ref()) {
            return;
        }
        let open = &self.state().keys.open_popovers;
        match change {
            PopoverChange::Map => {
                open.borrow_mut().insert(popover.clone());
                self.hide_numbers();
            }
            PopoverChange::Unmap => {
                open.borrow_mut().remove(popover);
            }
        }
    }

    /// Another popup than this one shows, or has the focus.
    fn has_other_popup(&self, panel: Option<&gtk::Popover>) -> bool {
        let open = self.state().keys.open_popovers.borrow();
        let focused = self.focused().and_then(|focus| focus.ancestor(gtk::Popover::static_type()));
        open.iter().any(|popover| popover.is_mapped() && Some(popover) != panel)
            || focused.is_some_and(|popover| Some(&popover) != panel.map(|panel| panel.upcast_ref()))
    }

    /// The row panel and every other popup block the numbers.
    pub fn numbers_blocked(&self) -> bool {
        !self.is_active() || self.open_panel().is_some() || self.has_other_popup(None)
    }

    /// The zoom keys act where Ctrl+wheel does: on the board, a card, a card button, and the open row panel; every other popup blocks them.
    pub fn zoom_keys_blocked(&self) -> bool {
        !self.is_active() || self.has_other_popup(self.open_panel().as_ref())
    }

    pub fn close_window_popovers(&self) {
        let panel = self.state().actions.context_menu.borrow().clone();
        if let Some(panel) = panel {
            panel.popdown();
        }
        self.widgets().menu_button.popdown();
        let open: Vec<_> = self.state().keys.open_popovers.borrow().iter().cloned().collect();
        open.iter().for_each(PopoverExt::popdown);
    }

    /// `is-active` changed.
    pub fn active_changed(&self) {
        if self.is_active() {
            return;
        }
        self.hide_numbers();
        let close = self.call(|window| {
            if !window.state().is_closed.get() {
                window.close_window_popovers();
            }
        });
        self.state().keys.inactive_timer.close_popovers_when_inactive(self, close);
    }

    // The numbers

    /// Hold Ctrl alone to show the numbers; Ctrl+1 to Ctrl+9 open a card. Ctrl+0 resets the board zoom to 100%, and Ctrl+plus (also Ctrl+equal) and
    /// Ctrl+minus step it as one Ctrl+wheel notch. `None` keeps the usual key handling.
    fn number_key_pressed(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> Option<bool> {
        let hold = &self.state().keys.number_hold;
        let has_control = match number_key_action(key, modifiers) {
            NumberKey::Hold(is_alone) => {
                if is_alone && !hold.is_set() && !self.numbers_blocked() {
                    let time = Duration::from_millis(NUMBER_HOLD_MS.into());
                    hold.set(glib::timeout_add_local_once(time, self.call(Self::show_numbers)));
                }
                return Some(false);
            }
            NumberKey::Open(number) if !self.numbers_blocked() => {
                self.open_number(number as usize);
                return Some(true);
            }
            NumberKey::Zoom(steps) if !self.zoom_keys_blocked() => {
                self.hide_numbers();
                let zoom = if steps == 0 { DEFAULT_ZOOM } else { zoom_step(self.state().board_zoom(), steps) };
                // After a zoom that failed, the key goes on to the focus.
                return Some(self.set_board_zoom(zoom).is_some());
            }
            NumberKey::Open(_) | NumberKey::Zoom(_) => true,
            NumberKey::Other(has_control) => has_control,
        };
        if has_control {
            self.hide_numbers();
        }
        None
    }

    fn show_numbers(&self) {
        let keys = &self.state().keys;
        keys.number_hold.end();
        if self.state().is_closed.get() || self.numbers_blocked() {
            return;
        }
        self.update_number_keys();
        keys.are_numbers_shown.set(true);
        // The class goes on the numbered keycaps only, so showing them restyles nine labels, not all cards.
        for label in self.numbered_labels() {
            label.add_css_class("asb-number-shown");
        }
    }

    fn numbered_labels(&self) -> Vec<gtk::Label> {
        let numbered = self.state().keys.number_keys.borrow().clone();
        numbered.iter().filter_map(|identity| number_label(&self.cached_card(identity)?)).collect()
    }

    pub fn hide_numbers(&self) {
        let keys = &self.state().keys;
        keys.number_hold.stop();
        if keys.are_numbers_shown.replace(false) {
            for label in self.numbered_labels() {
                label.remove_css_class("asb-number-shown");
            }
        }
        if let Some(pressed) = keys.pressed_number.take() {
            pressed.remove_css_class("asb-number-pressed");
        }
    }

    /// The current geometry decides, and the shown numbers follow it, so the key opens the card that shows its number.
    fn open_number(&self, number: usize) {
        self.update_number_keys();
        let keys = &self.state().keys;
        let identity = keys.number_keys.borrow().get(number - 1).cloned();
        let Some(card) = identity.and_then(|identity| self.cached_card(&identity)) else { return };
        let label = number_label(&card).map(|label| label.upcast::<gtk::Widget>());
        if let Some(pressed) = keys.pressed_number.replace(label.clone()) {
            pressed.remove_css_class("asb-number-pressed");
        }
        if let Some(label) = label {
            label.add_css_class("asb-number-pressed");
        }
        self.open_row(&card, None);
    }

    pub fn queue_number_keys(&self, is_scrolled: bool) {
        let keys = &self.state().keys;
        if self.state().is_closed.get() {
            return;
        }
        if is_scrolled {
            // A wheel spring changes the position on each frame; number the cards once it settles.
            let due = self.call(|window| {
                window.state().keys.number_scroll.end();
                window.update_number_keys();
            });
            keys.number_scroll.set(glib::timeout_add_local_once(Duration::from_millis(100), due));
        } else if !keys.number_idle.is_set() {
            keys.number_idle.set(glib::idle_add_local_once(self.call(|window| {
                window.state().keys.number_idle.end();
                window.update_number_keys();
            })));
        }
    }

    /// Gives the first nine openable cards that are completely in view their numbers.
    pub fn update_number_keys(&self) {
        let state = self.state();
        let Some(viewport) = self.widgets().scroll.child().filter(|_| !state.is_closed.get()) else { return };
        let cards: Vec<_> = self.shown_cards().into_iter().filter_map(|card| Some((Card::of(&card)?, card))).collect();
        let bounds = cards.iter().filter_map(|(card, widget)| {
            let place = widget.compute_bounds(&viewport)?;
            let place = [place.x(), place.y(), place.width(), place.height()].map(f64::from);
            Some((card.focus_key.clone(), place.into()))
        });
        let rows: Vec<Rc<Row>> = cards.iter().map(|(card, _)| card.row.borrow().clone()).collect();
        let view = (viewport.width().into(), viewport.height().into());
        let numbered = number_key_rows(rows.iter().map(|row| &**row), &bounds.collect(), view);
        let old = state.keys.number_keys.replace(numbered.clone());
        for card in old.iter().filter(|old| !numbered.contains(old)).filter_map(|identity| self.cached_card(identity)) {
            self.set_row_number(&card, 0);
        }
        for (index, identity) in numbered.iter().enumerate() {
            let number = (index + 1).to_string();
            if let Some(card) = self.cached_card(identity)
                && number_label(&card).is_none_or(|label| label.label() != number)
            {
                self.set_row_number(&card, index + 1);
            }
        }
    }

    /// Shows a number on a card, or takes it away with 0.
    pub fn set_row_number(&self, card: &gtk::Widget, number: usize) {
        if let Some(label) = number_label(card) {
            label.set_label(&if number == 0 { String::new() } else { number.to_string() });
            label.set_visible(number != 0);
            if number != 0 && self.state().keys.are_numbers_shown.get() {
                label.add_css_class("asb-number-shown");
            } else {
                label.remove_css_class("asb-number-shown");
            }
        }
        if number == 0 {
            card.reset_property(gtk::AccessibleProperty::KeyShortcuts);
        } else {
            card.update_property(&[gtk::accessible::Property::KeyShortcuts(&format!("Control+{number}"))]);
        }
    }

    // The keys

    /// A key comes here before GTK mnemonics or accelerators; only a card or its panel supplies an identity.
    pub fn window_key(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> glib::Propagation {
        if self.takes_key(key, modifiers) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
    }

    fn takes_key(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        let state = self.state();
        if state.chat.borrow().is_some() {
            let is_escape = key == gdk::Key::Escape;
            if is_escape {
                self.close_chat();
            }
            return is_escape;
        }
        state.hold.key_at.set(Some(Instant::now()));
        self.release_order_hold();
        if modifiers & CARD_KEY_MASK == CARD_KEY_ALT {
            let lower = key.to_lower();
            if lower == gdk::Key::n {
                self.focus_next_pending();
                return true;
            }
            if CARD_KEY_SLOTS.iter().any(|(slot, _)| *slot == lower)
                && self.card_key(key, modifiers, self.focus_key().as_deref())
            {
                return true;
            }
        }
        if let Some(is_taken) = self.number_key_pressed(key, modifiers) {
            return is_taken;
        }
        if modifiers.intersects(SHORTCUT_MASK) || self.open_panel().is_some() {
            return false;
        }
        let focus = self.focused();
        if focus.as_ref().is_some_and(|focus| focus.ancestor(gtk::Popover::static_type()).is_some()) {
            return false;
        }
        let is_text = is_text_field(focus.as_ref());
        if key == gdk::Key::Escape {
            if state.keys.open_popovers.borrow().iter().any(WidgetExt::is_mapped) {
                return false;
            }
            return !is_text && self.dismiss_no_open_toast(None) || self.clear_search() || self.dismiss_card_controls();
        }
        if is_text || matches!(key, gdk::Key::space | gdk::Key::Return | gdk::Key::KP_Enter) {
            return false;
        }
        let Some(typed) = key.to_unicode().filter(|typed| py::is_printable(*typed)) else { return false };
        self.open_search();
        let search = &self.widgets().search;
        search.set_text(&format!("{}{typed}", search.text()));
        search.set_position(-1);
        true
    }

    pub fn window_key_released(&self, key: gdk::Key) {
        if matches!(key, gdk::Key::Control_L | gdk::Key::Control_R) {
            self.hide_numbers();
        }
    }

    /// Alt+N: focus and reveal the next Pending card in the board order, after the focused card, and wrap once.
    fn focus_next_pending(&self) {
        let state = self.state();
        let mut identity = self.focus_key();
        if let Some(panel) = self.open_panel() {
            identity = self.panel_session(&panel);
            panel.popdown();
        }
        let order: Vec<_> = state.cards.row_order.borrow().iter().filter(|key| *key != MORE_ID).cloned().collect();
        let dashboard = state.refresh.dashboard.borrow().clone();
        let place = order.iter().position(|key| Some(key) == identity.as_ref());
        // A card that left its place at once after Read: the card that took that place comes first.
        let read_place = state.actions.read_place.borrow().clone().filter(|(key, _)| Some(key) == identity.as_ref());
        let start = place.map_or(0, |place| match read_place {
            Some((_, old_place)) if old_place != place => old_place,
            _ => place + 1,
        });
        let is_pending = |key: &str| {
            let rows = dashboard.as_ref().and_then(|dashboard| dashboard.get("threads")).and_then(Value::as_array);
            let mut rows = rows.into_iter().flatten().filter_map(Value::as_object);
            rows.rfind(|row| row.text("id") == key).is_some_and(|row| row.truthy("pending"))
        };
        self.set_focus_visible(true);
        let mut next = (0..order.len()).map(|step| &order[(start + step) % order.len()]);
        let Some(next) = next.find(|key| Some(*key) != identity.as_ref() && is_pending(key)) else { return };
        if let Some(card) = self.card_for(next) {
            card.grab_focus();
            self.reveal_row(next);
        }
    }
}
