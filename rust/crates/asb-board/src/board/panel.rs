//! The row panel of a card: its open and close, its place, its keys, and its presses.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gtk::accessible::Property;
use gtk::prelude::*;
use gtk::{gdk, glib, graphene};

use super::keys::{CornerChoice, corner_choice};
use super::panel_rows::{Forward, RowPanel};
use super::render::RenderOptions;
use super::scroll::monotonic_seconds;
use super::window::SwitchboardWindow;
use crate::logic::cards::copy::{CopyKind, card_copy, copy_wheel_step};
use crate::logic::cards::motion::panel_place;
use crate::logic::cards::panel::{DoubleClick, Press, time_end_text, time_end_wait_ms};
use crate::logic::cards::times::{DRAWER_CHOICES, MUTE_CHOICES, mute_active, now_ms};
use crate::logic::cards::{MORE_ID, row_panel_controls};
use crate::logic::py::round_half_even;
use crate::logic::row::RowRead;
use crate::logic::zoom::zoomed;
use crate::ui::callback::{guard, when_idle};
use crate::ui::helpers::{CARD_KEY_ALT, CARD_KEY_MASK, CARD_KEY_SLOTS, SHORTCUT_MASK, set_accessible_label};
use crate::ui::host::Card;
use crate::ui::popover::{event_point, non_autohide_popover};

/// The pointer can go this far from the panel, in px, before it closes.
const POINTER_MARGIN: f64 = 24.0;
const CLOSE_WAIT: Duration = Duration::from_millis(400);

/// What a key on a card does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKey {
    /// The next or the last choice of the corner button that has the focus
    Choice(isize),
    /// Clicks the corner button that has the focus.
    Press,
    /// Says why the card does not open.
    Refuse,
    Panel,
    /// The focus goes to another card.
    Move(CardMove),
    /// Another handler can take the key.
    Pass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardMove {
    First,
    Last,
    Rows(isize),
    Columns(isize),
}

/// Where the focus is for `row_key_action`
#[derive(Clone, Copy, Debug, Default)]
pub struct RowFocus {
    /// It is on a corner button with a choice.
    pub has_choice: bool,
    /// It is on a corner button or on a chip.
    pub is_on_action: bool,
    /// It is on a card that ASB cannot open.
    pub is_on_refused_card: bool,
    pub has_open_panel: bool,
}

/// A key on a card or on one of its buttons, after the card keys with Alt
pub fn row_key_action(key: gdk::Key, modifiers: gdk::ModifierType, focus: RowFocus) -> RowKey {
    use gdk::Key;
    let other = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK;
    // Alt+Up and Alt+Down switch the choice of a focused button. Ctrl shows the number keycaps.
    if focus.has_choice
        && matches!(key, Key::Up | Key::Down)
        && modifiers.contains(gdk::ModifierType::ALT_MASK)
        && !modifiers.intersects(other)
    {
        return RowKey::Choice(if key == Key::Down { 1 } else { -1 });
    }
    if modifiers.intersects(SHORTCUT_MASK) || focus.has_open_panel {
        return RowKey::Pass;
    }
    match key {
        Key::space | Key::Return | Key::KP_Enter if focus.is_on_action => RowKey::Press,
        // GTK activates only an activatable card; a card that ASB cannot open says why.
        Key::space | Key::Return | Key::KP_Enter if focus.is_on_refused_card => RowKey::Refuse,
        Key::Menu => RowKey::Panel,
        Key::F10 if modifiers.contains(gdk::ModifierType::SHIFT_MASK) => RowKey::Panel,
        Key::Up => RowKey::Move(CardMove::Rows(-1)),
        Key::Down => RowKey::Move(CardMove::Rows(1)),
        Key::Left => RowKey::Move(CardMove::Columns(-1)),
        Key::Right => RowKey::Move(CardMove::Columns(1)),
        Key::Home => RowKey::Move(CardMove::First),
        Key::End => RowKey::Move(CardMove::Last),
        _ => RowKey::Pass,
    }
}

/// What a key in the panel does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKey {
    /// The next or the last time of the Mute or drawer row that has the focus
    Time(isize),
    /// Back from the time list
    Back,
    /// The focus goes to the next (`true`) or the last row.
    Move(bool),
    Pass,
}

/// A key in the panel, after the card keys with Alt
pub fn panel_key_action(
    key: gdk::Key,
    modifiers: gdk::ModifierType,
    is_on_time_row: bool,
    shows_times: bool,
) -> PanelKey {
    use gdk::Key;
    if modifiers.intersects(SHORTCUT_MASK) {
        return PanelKey::Pass;
    }
    match key {
        Key::Left | Key::Right if is_on_time_row => PanelKey::Time(if key == Key::Right { 1 } else { -1 }),
        Key::Escape if shows_times => PanelKey::Back,
        Key::Tab => PanelKey::Move(!modifiers.contains(gdk::ModifierType::SHIFT_MASK)),
        Key::Down => PanelKey::Move(true),
        Key::Up | Key::ISO_Left_Tab => PanelKey::Move(false),
        _ => PanelKey::Pass,
    }
}

/// The slot of a card key: Alt with one of the letters of `CARD_KEY_SLOTS`, and no other modifier
pub fn card_key_slot(key: gdk::Key, modifiers: gdk::ModifierType) -> Option<&'static str> {
    let is_alone = modifiers & CARD_KEY_MASK == CARD_KEY_ALT;
    CARD_KEY_SLOTS.iter().find(|(known, _)| is_alone && *known == key.to_lower()).map(|(_, slot)| *slot)
}

/// The limits of a double click in the GTK settings
pub(super) fn double_click(widget: &impl IsA<gtk::Widget>) -> DoubleClick {
    let settings = widget.settings();
    DoubleClick { time_ms: settings.gtk_double_click_time(), distance: settings.gtk_double_click_distance() }
}

fn point(x: f64, y: f64) -> graphene::Point {
    graphene::Point::new(x as f32, y as f32)
}

/// The visible body of the panel: the parent of its child
fn panel_content(popover: &gtk::Popover) -> Option<gtk::Widget> {
    popover.child()?.parent()
}

fn popover_of(controller: &impl IsA<gtk::EventController>) -> Option<(gtk::Popover, Rc<RowPanel>)> {
    let widget = controller.widget()?;
    match widget.downcast::<gtk::Popover>() {
        Ok(popover) => RowPanel::of(&popover).map(|panel| (popover, panel)),
        Err(widget) => RowPanel::around(&widget),
    }
}

impl SwitchboardWindow {
    fn panel_focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(self)
    }

    fn panel_card(&self, panel: &RowPanel) -> Option<Rc<Card>> {
        let widget = self.state().cards.focus_widgets.borrow().get(&panel.identity).cloned()?;
        Card::of(&widget)
    }

    fn is_action_running(&self, identity: &str) -> bool {
        self.state().actions.running.borrow().contains(identity)
    }

    fn start_row_action(&self, action: &str, identity: &str) {
        let _ = WidgetExt::activate_action(self, &format!("win.{action}"), Some(&identity.to_variant()));
    }

    /// The session of the row panel (`asb_identity`)
    pub(crate) fn panel_session(&self, popover: &gtk::Popover) -> Option<String> {
        RowPanel::of(popover).map(|panel| panel.identity.clone())
    }

    // The keys of a card

    /// The card keys with Alt, also from its corner buttons or its open panel. `true` also for a key that is not available now.
    pub fn card_key(&self, key: gdk::Key, modifiers: gdk::ModifierType, identity: Option<&str>) -> bool {
        let (Some(slot), Some(identity)) = (card_key_slot(key, modifiers), identity) else { return false };
        let state = self.state();
        let widget = state.cards.focus_widgets.borrow().get(identity).cloned();
        let Some(card) = widget.and_then(|widget| Card::of(&widget)).filter(|_| identity != MORE_ID) else {
            return false;
        };
        self.set_focus_visible(true);
        if state.is_closed.get() || self.is_action_running(identity) {
            return true;
        }
        let popover = self.open_panel();
        let panel = popover.as_ref().and_then(RowPanel::of);
        if panel.as_ref().is_some_and(|panel| panel.identity != identity) {
            return false;
        }
        let row = card.row.borrow().clone();
        if slot == "copy" {
            let kind = state.layout.borrow().copy_kind;
            if card_copy(&row, kind).is_ok() {
                self.copy_session(identity, popover.as_ref());
            }
            return true;
        }
        let action = row_panel_controls(&row, now_ms()).get(slot).map(|control| control.name);
        if let Some(action) = action.filter(|_| panel.as_ref().is_none_or(|panel| panel.offers(slot))) {
            if let Some(popover) = popover.filter(|_| slot == "mute") {
                popover.popdown();
            }
            self.start_row_action(action, identity);
        }
        true
    }

    /// A key on a card or on one of its buttons. `true` when it is taken.
    pub fn row_key(&self, key: gdk::Key, modifiers: gdk::ModifierType, identity: &str) -> bool {
        if self.card_key(key, modifiers, Some(identity)) {
            return true;
        }
        let focus = self.panel_focus();
        let choice = focus.as_ref().and_then(corner_choice);
        let is_refused =
            |widget: &gtk::Widget| widget.downcast_ref::<gtk::ListBoxRow>().is_some_and(|row| !row.is_activatable());
        let row_focus = RowFocus {
            has_choice: choice.is_some(),
            is_on_action: focus.as_ref().is_some_and(|focus| self.card_action_name(focus).is_some()),
            is_on_refused_card: focus.as_ref().is_some_and(is_refused) && self.card_for(identity) == focus,
            has_open_panel: self.open_panel().is_some(),
        };
        match row_key_action(key, modifiers, row_focus) {
            RowKey::Choice(step) => match choice {
                Some((CornerChoice::Drawer, card)) => self.step_drawer_for(&card, step),
                Some((CornerChoice::Mute, card)) => self.step_mute_for(&card, step),
                _ => self.step_copy_kind(step),
            },
            RowKey::Press => {
                let button = focus.and_downcast::<gtk::Button>();
                if let Some(button) =
                    button.filter(|button| button.get_sensitive() && self.corner_action(button).is_some())
                {
                    button.activate();
                }
            }
            RowKey::Refuse => {
                if let Some(card) = focus {
                    self.open_row(&card, None);
                }
            }
            RowKey::Panel => {
                if let Some(card) = self.card_for(identity) {
                    self.show_context(&card, None, None);
                }
            }
            RowKey::Move(step) => self.focus_card_at(identity, step),
            RowKey::Pass => return false,
        }
        true
    }

    fn focus_card_at(&self, identity: &str, step: CardMove) {
        let cards = &self.state().cards;
        let target = {
            let order = cards.row_order.borrow();
            let Some(place) = order.iter().position(|known| known == identity) else { return };
            let last = order.len() - 1;
            let target = match step {
                CardMove::First => 0,
                CardMove::Last => last,
                CardMove::Rows(rows) => place.saturating_add_signed(rows).min(last),
                CardMove::Columns(columns) => {
                    place.saturating_add_signed(columns * cards.capacity.get() as isize).min(last)
                }
            };
            order[target].clone()
        };
        if let Some(card) = self.card_for(&target) {
            card.grab_focus();
        }
        self.reveal_row(&target);
    }

    // The open and the close

    /// Opens the row panel of a card. `place` and `gesture` are the ones of the pointer; without them, the panel opens for a key.
    pub fn show_context(&self, widget: &gtk::Widget, place: Option<(f64, f64)>, gesture: Option<&gtk::Gesture>) {
        let Some(card) = Card::of(widget) else { return };
        let row = card.row.borrow().clone();
        if row.text("id") == MORE_ID {
            return;
        }
        self.hide_numbers();
        let context_menu = &self.state().actions.context_menu;
        let old = context_menu.borrow().clone();
        if let Some(old) = old {
            old.popdown();
        }
        widget.grab_focus();
        let (popover, panel) = self.make_row_panel(row.text("id"), gesture.is_some());
        self.add_panel_controllers(&popover, &panel);
        popover.set_parent(widget);
        non_autohide_popover(self, &popover, widget);
        let closed = self.on(|window, popover: gtk::Popover| window.panel_closed(&popover));
        popover.connect_closed(move |popover| closed(popover.clone()));
        context_menu.replace(Some(popover.clone()));
        self.update_row_panel(&popover, &row);
        Self::fit_row_panel(&popover, zoomed(260.0, self.state().board_zoom()));
        self.place_row_panel(&popover, widget, place);
        popover.popup();
        if let Some(gesture) = gesture {
            gesture.set_state(gtk::EventSequenceState::Claimed);
        }
    }

    fn add_panel_controllers(&self, popover: &gtk::Popover, panel: &RowPanel) {
        let capture = gtk::PropagationPhase::Capture;
        // The panel takes Ctrl+wheel before either time row.
        let zoom = gtk::EventControllerScroll::builder()
            .flags(gtk::EventControllerScrollFlags::BOTH_AXES)
            .propagation_phase(capture)
            .build();
        let scrolled = self.with(false, |window, (controller, dy): (gtk::EventControllerScroll, f64)| {
            window.zoom_wheel(&controller, dy).unwrap_or(false)
        });
        zoom.connect_scroll(move |controller, _, dy| scrolled((controller.clone(), dy)).into());
        popover.add_controller(zoom);
        // The main page claims presses on time tags before the row buttons.
        let tag_click = gtk::GestureClick::builder().propagation_phase(capture).build();
        let pressed_tag = Rc::new(Cell::new(None));
        let pressed = pressed_tag.clone();
        tag_click.connect_pressed(move |gesture, _, x, y| {
            let tag = popover_of(gesture)
                .zip(gesture.widget())
                .and_then(|((_, panel), page)| panel_on_tag(&panel, &page, x, y));
            pressed.set(tag);
            gesture.set_state(claimed_if(tag.is_some()));
        });
        let shown = self.on(|window, (popover, is_drawer): (gtk::Popover, bool)| {
            window.show_mute_times(&popover, Some(is_drawer));
        });
        tag_click.connect_released(move |gesture, _, _, _| {
            if let (Some((popover, _)), Some(is_drawer)) = (popover_of(gesture), pressed_tag.get()) {
                shown((popover, is_drawer));
            }
        });
        if let Some(main) = panel.pages.child_by_name("main") {
            main.add_controller(tag_click);
        }
        let clicks = gtk::GestureClick::builder().button(0).propagation_phase(capture).build();
        clicks.connect_pressed(|gesture, _, x, y| {
            guard((), || panel_page_pressed(gesture, x, y));
        });
        let released = self.on(|window, (popover, x, y): (gtk::Popover, f64, f64)| {
            window.panel_forward_release(&popover, x, y);
        });
        clicks.connect_released(move |gesture, _, x, y| {
            if let Some((popover, _)) = popover_of(gesture).filter(|(_, panel)| panel.forward.borrow().is_some()) {
                released((popover, x, y));
            }
        });
        popover.add_controller(clicks);
        let keys = gtk::EventControllerKey::builder().propagation_phase(capture).build();
        let pressed = self.with(false, |window, (popover, key, modifiers): (gtk::Popover, _, _)| {
            window.panel_key(&popover, key, modifiers)
        });
        keys.connect_key_pressed(move |controller, key, _, modifiers| {
            popover_of(controller).is_some_and(|(popover, _)| pressed((popover, key, modifiers))).into()
        });
        popover.add_controller(keys);
        let motion = gtk::EventControllerMotion::new();
        motion.connect_leave(|controller| {
            if let Some((popover, panel)) = popover_of(controller) {
                guard((), || panel_pointer_left(&popover, &panel));
            }
        });
        motion.connect_enter(|controller, _, _| {
            if let Some((_, panel)) = popover_of(controller) {
                panel.close_timer.stop();
            }
        });
        // Only real pointer motion picks the target in the panel again; a crossing that GTK makes for a still pointer does not.
        motion.connect_motion(|controller, _, _| {
            if let Some((_, panel)) = popover_of(controller) {
                panel.is_misrouted.set(false);
            }
        });
        // The content edge ignores motion between controls inside the panel.
        if let Some(content) = panel_content(popover) {
            content.add_controller(motion);
        }
        if panel.is_from_pointer {
            let motion = gtk::EventControllerMotion::new();
            motion.connect_motion(|controller, x, y| {
                if let Some((popover, panel)) = popover_of(controller) {
                    guard((), || panel_pointer_moved(&popover, &panel, x, y));
                }
            });
            popover.add_controller(motion);
            self.watch_panel_pointer();
        }
    }

    /// The pointer on the window closes a panel that a pointer opened. The window keeps this controller.
    fn watch_panel_pointer(&self) {
        if self.state().actions.is_panel_pointer_watched.replace(true) {
            return;
        }
        let motion = gtk::EventControllerMotion::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let moved = self.on(|window, (x, y)| {
            let popover = window.state().actions.context_menu.borrow().clone();
            let Some(popover) = popover else { return };
            let Some(panel) = RowPanel::of(&popover).filter(|panel| panel.is_from_pointer) else { return };
            if let Some(place) = window.compute_point(&popover, &point(x, y)) {
                panel_pointer_moved(&popover, &panel, place.x().into(), place.y().into());
            }
        });
        motion.connect_motion(move |_, x, y| moved((x, y)));
        self.add_controller(motion);
    }

    fn panel_closed(&self, popover: &gtk::Popover) {
        let (state, Some(panel)) = (self.state(), RowPanel::of(popover)) else { return };
        let is_closed = state.is_closed.get();
        // A repack moves the row, which unmaps its panel; GTK maps the panel again with the row.
        if popover.get_visible() && !is_closed {
            return;
        }
        panel.close_timer.stop();
        self.clear_copy_feedback(popover);
        panel.end_timer.stop();
        // A render sees no unmap while it moves the cards, so the window would keep the panel of a card that left the board.
        state.keys.open_popovers.borrow_mut().remove(popover);
        let gone = popover.clone();
        glib::idle_add_local_once(move || guard((), || gone.unparent()));
        let context_menu = &state.actions.context_menu;
        if context_menu.borrow().as_ref() != Some(popover) {
            return;
        }
        context_menu.take();
        let card = state.cards.focus_widgets.borrow().get(&panel.identity).cloned();
        let has_free_focus = self.panel_focus().is_none_or(|focus| focus.is_ancestor(popover));
        if let Some(card) = card.filter(|card| !is_closed && card.is_mapped() && has_free_focus) {
            card.grab_focus();
        }
        if state.hold.is_pending.get() && !is_closed {
            when_idle(self, |window| window.render(RenderOptions::default()));
        }
    }

    /// The pointer is on the panel content, from the device position, not from GTK's pointer target.
    pub fn pointer_on_panel(popover: &gtk::Popover) -> bool {
        let bounds = panel_content(popover).and_then(|content| content.compute_bounds(popover));
        let pointer = popover.display().default_seat().and_then(|seat| seat.pointer());
        let (Some(bounds), Some(surface), Some(pointer)) = (bounds, popover.surface(), pointer) else { return false };
        let (left, top) = popover.surface_transform();
        surface.device_position(&pointer).is_some_and(|(x, y, _)| bounds.contains_point(&point(x - left, y - top)))
    }

    /// GTK keeps a popover inside the monitor only; this keeps the centered panel inside the window.
    fn place_row_panel(&self, popover: &gtk::Popover, widget: &gtk::Widget, place: Option<(f64, f64)>) {
        let (x, y) = place.unwrap_or((f64::from(widget.width()) / 2.0, f64::from(widget.height()) / 2.0));
        let (Some(anchor), Some(child), Some(panel)) =
            (widget.compute_point(self, &point(x, y)), popover.child(), RowPanel::of(popover))
        else {
            return;
        };
        // A popover measures 0 before it maps; its child plus the zoomed 8px padding and the 1px ring on each side is the size.
        let frame = 2 * zoomed(8.0, self.state().board_zoom()) + 2;
        let width = child.measure(gtk::Orientation::Horizontal, -1).1;
        let height = child.measure(gtk::Orientation::Vertical, width).1 + frame;
        let place = panel_place(
            anchor.x().into(),
            anchor.y().into(),
            f64::from(width + frame),
            height.into(),
            self.width().into(),
            self.height().into(),
        );
        let Some(local) = self.compute_point(widget, &point(place.x.into(), place.y.into())) else { return };
        let round = |value: f32| round_half_even(value.into()) as i32;
        let (x, y) = (round(local.x()), round(local.y()));
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
        popover.set_position(if place.is_below { gtk::PositionType::Bottom } else { gtk::PositionType::Top });
        panel.point.set((x, y));
        panel.is_above.set(!place.is_below);
    }

    /// Shows the current data in the open row panel.
    pub fn sync_row_panel(&self) {
        let popover = self.state().actions.context_menu.borrow().clone();
        let Some(popover) = popover.filter(|_| !self.state().is_closed.get()) else { return };
        let Some(panel) = RowPanel::of(&popover) else { return };
        let widget = self.card_for(&panel.identity).filter(|widget| popover.parent().as_ref() == Some(widget));
        match widget.and_then(|widget| Card::of(&widget)) {
            Some(card) => {
                let row = card.row.borrow().clone();
                self.update_row_panel(&popover, &row);
            }
            None => popover.popdown(),
        }
    }

    // The rows

    pub(super) fn panel_action(&self, button: &gtk::Button, slot: &str) {
        let Some((popover, panel)) = RowPanel::around(button) else { return };
        let Some(card) = self.panel_card(&panel).filter(|_| !self.is_action_running(&panel.identity)) else { return };
        let action = row_panel_controls(&card.row.borrow(), now_ms()).get(slot).map(|control| control.name);
        if let Some(action) = action {
            if slot == "mute" {
                // The panel covers the card, so Mute and Unmute close it: the card shows its mute icon at once.
                popover.popdown();
            }
            self.start_row_action(action, &panel.identity);
        }
    }

    pub(super) fn panel_copy(&self, button: &gtk::Button, kind: &CopyKind) {
        let Some((popover, panel)) = RowPanel::around(button) else { return };
        let value = panel.data.borrow().as_ref().and_then(|data| data.copy_value(kind.name).ok().map(str::to_owned));
        // An unavailable row is focusable but has no action.
        let (Some(value), Some(card)) = (value, self.panel_card(&panel)) else { return };
        if self.state().is_closed.get() || self.is_action_running(&panel.identity) {
            return;
        }
        // A copy ends the check on all rows first.
        self.clear_copy_feedback(&popover);
        match self.copy_text(kind, &value) {
            Ok(()) => self.confirm_panel_copy(&popover, kind.name),
            Err(error) => {
                panel.copy_error.replace(error);
            }
        }
        let row = card.row.borrow().clone();
        self.update_row_panel(&popover, &row);
    }

    /// Shows the check on a copy row.
    pub(super) fn confirm_panel_copy(&self, popover: &gtk::Popover, kind: &'static str) {
        let Some(panel) = RowPanel::of(popover) else { return };
        self.clear_copy_feedback(popover);
        panel.copy_error.take();
        panel.copied.set(Some(kind));
        self.show_copy_rows(&panel);
        let weak = popover.downgrade();
        let ended = self.call(move |window| {
            let Some(popover) = weak.upgrade() else { return };
            if let Some(panel) = RowPanel::of(&popover) {
                panel.copy_timer.end();
                window.clear_copy_feedback(&popover);
            }
        });
        let time = Duration::from_millis(self.state().copy.feedback_ms.get());
        panel.copy_timer.set(glib::timeout_add_local_once(time, ended));
    }

    /// Ends the check mark of a copy in the row panel.
    pub fn clear_copy_feedback(&self, popover: &gtk::Popover) {
        let Some(panel) = RowPanel::of(popover) else { return };
        panel.copy_timer.stop();
        panel.copied.set(None);
        self.show_copy_rows(&panel);
    }

    /// `slot` is `pin-up` or `pin-down`.
    pub(super) fn panel_move_pin(&self, button: &gtk::Button, slot: &str) {
        let Some((_, panel)) = RowPanel::around(button) else { return };
        let is_offered = panel.data.borrow().as_ref().is_some_and(|data| data.controls.get(slot).is_some());
        if is_offered && !self.is_action_running(&panel.identity) {
            self.start_row_action(slot, &panel.identity);
        }
    }

    pub(super) fn panel_open(&self, button: &gtk::Button, via: Option<&'static str>) {
        let Some((popover, panel)) = RowPanel::around(button) else { return };
        if self.is_action_running(&panel.identity) {
            return;
        }
        let card = self.card_for(&panel.identity);
        popover.popdown();
        if let Some(card) = card {
            self.open_row(&card, via);
        }
    }

    pub(super) fn panel_show_messages(&self, button: &gtk::Button) {
        let Some((popover, panel)) = RowPanel::around(button) else { return };
        let title = panel.title.label();
        popover.popdown();
        self.fixed().activity.show_activity("messages", Some(&panel.identity), Some(&title));
    }

    // The time list

    /// Shows the time list of Mute, or with `Some(true)` of the drawer. `None` goes back to the main page.
    pub fn show_mute_times(&self, popover: &gtk::Popover, times: Option<bool>) {
        let Some(panel) = RowPanel::of(popover) else { return };
        if let Some(is_drawer) = times {
            let Some(card) = self.panel_card(&panel) else { return };
            let row = card.row.borrow().clone();
            let (slot, title, group) =
                if is_drawer { ("drawer", "Put in drawer", "Drawer time") } else { ("mute", "Mute", "Mute time") };
            let control = row_panel_controls(&row, now_ms()).get(slot).map(|control| control.name);
            if !matches!(control, Some("drawer-in" | "mute")) {
                return;
            }
            panel.is_drawer_times.set(is_drawer);
            panel.times_back.set_label(title);
            set_accessible_label(&panel.times_back.button, &format!("Back to {title}"));
            set_accessible_label(&panel.time_group, group);
            panel.time("30m").button.set_visible(!is_drawer);
            self.update_row_panel(popover, &row);
        }
        let target = if times.is_some() { "times" } else { "main" };
        if panel.pages.visible_child_name().as_deref() != Some(target) {
            let mut presses = panel.presses.get();
            presses.page = presses.last.or(presses.page);
            panel.presses.set(presses);
            // The widget under a still pointer hides: GTK keeps a stale pointer target until the pointer moves.
            panel.is_misrouted.set(true);
            if panel.is_above.get() {
                let width = panel.pages.width();
                let height = |name: &str| {
                    let page = panel.pages.child_by_name(name);
                    page.map_or(0, |page| page.measure(gtk::Orientation::Vertical, width).1)
                };
                let (x, y) = panel.point.get();
                let y = y + if times.is_some() { height("times") - height("main") } else { 0 };
                popover.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
            }
            panel.pages.set_visible_child_name(target);
        }
        let is_drawer = panel.is_drawer_times.get();
        if times.is_some() {
            self.update_mute_ends(popover, &panel);
            let layout = self.state().layout.borrow().clone();
            panel.time(if is_drawer { layout.drawer_for } else { layout.mute_for }).button.grab_focus();
        } else {
            panel.end_timer.stop();
            panel.action(if is_drawer { "drawer" } else { "mute" }).button.grab_focus();
        }
    }

    /// Updates the end times when the list opens and at each new minute.
    pub(super) fn update_mute_ends(&self, popover: &gtk::Popover, panel: &RowPanel) {
        panel.end_timer.stop();
        let now_ms = now_ms();
        for (row, choice) in panel.times.iter().zip(&MUTE_CHOICES) {
            let text = time_end_text(panel.is_drawer_times.get(), choice.name, now_ms);
            if let Some(end) = row.end.as_ref().filter(|end| end.label() != text) {
                end.set_label(&text);
                row.button.update_property(&[Property::Description(&text)]);
            }
        }
        if !panel.shows_times() {
            return;
        }
        let weak = popover.downgrade();
        let due = self.call(move |window| {
            let Some(popover) = weak.upgrade() else { return };
            let Some(panel) = RowPanel::of(&popover) else { return };
            panel.end_timer.end();
            if popover.get_visible() && !window.state().is_closed.get() {
                window.update_mute_ends(&popover, &panel);
            }
        });
        panel.end_timer.set(glib::timeout_add_local_once(Duration::from_millis(time_end_wait_ms(now_ms)), due));
    }

    /// Saves the time, closes the panel, and applies the selected action.
    pub(super) fn panel_mute_pick(&self, button: &gtk::Button, choice: &'static str) {
        let Some((popover, panel)) = RowPanel::around(button) else { return };
        if self.is_action_running(&panel.identity) {
            return;
        }
        let is_drawer = panel.is_drawer_times.get();
        let has_offer = || panel.data.borrow().as_ref().is_some_and(|data| data.has_drawer_offer());
        if is_drawer && !(DRAWER_CHOICES.iter().any(|known| known.name == choice) && has_offer()) {
            return;
        }
        self.change_mute_for(choice, is_drawer);
        let layout = self.state().layout.borrow().clone();
        if choice != (if is_drawer { layout.drawer_for } else { layout.mute_for }) {
            return;
        }
        // The second press of a double click must not reach the board under the closed panel.
        self.state().actions.pick_press.set(self.panel_press_in_window(&popover, &panel));
        popover.popdown();
        self.start_row_action(if is_drawer { "drawer-in" } else { "mute" }, &panel.identity);
    }

    pub(super) fn panel_mute_scroll(&self, controller: &gtk::EventControllerScroll, dx: f64, dy: f64) {
        let Some((_, panel)) = popover_of(controller) else { return };
        let Some(card) = self.panel_card(&panel) else { return };
        let button = controller.widget();
        let is_drawer = button.as_ref() == Some(panel.action("drawer").button.upcast_ref());
        if !is_drawer && mute_active(&card.row.borrow(), now_ms()) {
            return;
        }
        let wheel = &panel.action(if is_drawer { "drawer" } else { "mute" }).wheel;
        let (mut wheel_state, delta) = (wheel.get(), if dy == 0.0 { dx } else { dy });
        let is_surface = controller.unit() != gdk::ScrollUnit::Wheel;
        let step = copy_wheel_step(&mut wheel_state, delta, monotonic_seconds(), is_surface);
        wheel.set(wheel_state);
        match (step, is_drawer) {
            (0, _) => {}
            (step, true) => self.step_drawer_for(&card, step),
            (step, false) => self.step_mute_for(&card, step),
        }
    }

    // The keys and the presses of the panel

    /// A key in the panel. `true` when it is taken.
    pub fn panel_key(&self, popover: &gtk::Popover, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        let Some(panel) = RowPanel::of(popover) else { return false };
        let mut presses = panel.presses.get();
        presses.last = None;
        panel.presses.set(presses);
        if self.card_key(key, modifiers, Some(&panel.identity)) {
            return true;
        }
        let focus = self.panel_focus();
        let is_on = |slot: &str| focus.as_ref() == Some(panel.action(slot).button.upcast_ref());
        let (is_on_drawer, shows_times) = (is_on("drawer"), panel.shows_times());
        match panel_key_action(key, modifiers, is_on_drawer || is_on("mute"), shows_times) {
            PanelKey::Time(step) => {
                if let Some(card) = self.panel_card(&panel) {
                    if is_on_drawer { self.step_drawer_for(&card, step) } else { self.step_mute_for(&card, step) }
                }
            }
            PanelKey::Back => self.show_mute_times(popover, None),
            PanelKey::Move(is_forward) => {
                let rows: Vec<_> = if shows_times {
                    std::iter::once(&panel.times_back).chain(&panel.times).collect()
                } else {
                    let first = [&panel.open, &panel.cli, &panel.messages];
                    first.into_iter().chain(&panel.actions).chain(&panel.copies).collect()
                };
                let buttons = rows.into_iter().map(|row| &row.button);
                let buttons: Vec<_> = buttons.filter(|button| button.get_visible() && button.get_sensitive()).collect();
                let place = buttons.iter().position(|button| focus.as_ref() == Some(button.upcast_ref()));
                let count = buttons.len();
                let next = match (place, is_forward) {
                    (Some(place), true) => (place + 1) % count,
                    (None, true) => 0,
                    (place, false) => (place.unwrap_or(0) + count - 1) % count,
                };
                buttons[next].grab_focus();
            }
            PanelKey::Pass => return false,
        }
        true
    }

    /// The last pointer press on the panel, in board window coordinates; `None` after a key.
    fn panel_press_in_window(&self, popover: &gtk::Popover, panel: &RowPanel) -> Option<Press> {
        let (press, popup) = (panel.presses.get().last?, popover.surface()?.downcast::<gdk::Popup>().ok()?);
        let ((panel_left, panel_top), (left, top)) = (popover.surface_transform(), self.surface_transform());
        Some(Press {
            at: press.at,
            x: press.x + panel_left + f64::from(popup.position_x()) - left,
            y: press.y + panel_top + f64::from(popup.position_y()) - top,
        })
    }

    /// The popover is the row panel, and GTK sends its presses to the board (`asb_misrouted`).
    pub fn is_panel_misrouted(&self, popover: &gtk::Popover) -> bool {
        RowPanel::of(popover).is_some_and(|panel| panel.is_misrouted.get())
    }

    /// The row panel has a forwarded press that waits for its release (`asb_forward`).
    pub fn has_panel_forward(&self, popover: &gtk::Popover) -> bool {
        RowPanel::of(popover).is_some_and(|panel| panel.forward.borrow().is_some())
    }

    pub fn panel_press(&self, popover: &gtk::Popover, event: &gdk::Event) {
        let (x, y) = event_point(popover, Some(event));
        panel_forward_press(popover, x, y);
    }

    pub fn panel_release(&self, popover: &gtk::Popover, event: Option<&gdk::Event>) {
        let (x, y) = event_point(popover, event);
        self.panel_forward_release(popover, x, y);
    }

    /// The release of a forwarded press (panel coordinates)
    pub fn panel_forward_release(&self, popover: &gtk::Popover, x: f64, y: f64) {
        let Some(panel) = RowPanel::of(popover) else { return };
        let target = panel.forward.take();
        if !popover.get_visible() {
            return;
        }
        match target {
            Some(Forward::Tag(is_drawer)) => {
                if panel_on_tag(&panel, popover.upcast_ref(), x, y) == Some(is_drawer) {
                    self.show_mute_times(popover, Some(is_drawer));
                }
            }
            // A normal click: the release is on the pressed row, which is still shown and sensitive.
            Some(Forward::Row(button)) => {
                let is_inside =
                    button.compute_bounds(popover).is_some_and(|bounds| bounds.contains_point(&point(x, y)));
                if is_inside && button.is_mapped() && button.is_sensitive() {
                    button.emit_clicked();
                }
            }
            None => {}
        }
    }
}

fn claimed_if(is_claimed: bool) -> gtk::EventSequenceState {
    if is_claimed { gtk::EventSequenceState::Claimed } else { gtk::EventSequenceState::Denied }
}

fn queue_panel_close(popover: &gtk::Popover, panel: &RowPanel) {
    if panel.close_timer.is_set() {
        return;
    }
    let weak = popover.downgrade();
    panel.close_timer.set(glib::timeout_add_local_once(CLOSE_WAIT, move || {
        guard((), || {
            let Some(popover) = weak.upgrade() else { return };
            if let Some(panel) = RowPanel::of(&popover) {
                panel.close_timer.end();
            }
            popover.popdown();
        });
    }));
}

fn panel_pointer_left(popover: &gtk::Popover, panel: &RowPanel) {
    // A page change can send leave under a still pointer; test the content bounds first.
    if SwitchboardWindow::pointer_on_panel(popover) {
        // GTK moved the pointer target to the board under a still pointer; popover_outside_press takes its presses.
        panel.is_misrouted.set(true);
        return;
    }
    queue_panel_close(popover, panel);
}

/// The pointer is at a point of the panel or around it.
fn panel_pointer_moved(popover: &gtk::Popover, panel: &RowPanel, x: f64, y: f64) {
    let Some(bounds) = panel_content(popover).and_then(|content| content.compute_bounds(popover)) else { return };
    let (left, top) = (f64::from(bounds.x()), f64::from(bounds.y()));
    let (right, bottom) = (left + f64::from(bounds.width()), top + f64::from(bounds.height()));
    if bounds.contains_point(&point(x, y)) {
        panel.close_timer.stop();
    } else if x < left - POINTER_MARGIN
        || x > right + POINTER_MARGIN
        || y < top - POINTER_MARGIN
        || y > bottom + POINTER_MARGIN
    {
        queue_panel_close(popover, panel);
    }
}

fn panel_page_pressed(gesture: &gtk::GestureClick, x: f64, y: f64) {
    let Some((popover, panel)) = popover_of(gesture) else { return };
    if panel.is_misrouted.get() {
        // The stale target can be a container that no row button sees; the panel clicks the row under the pointer.
        gesture.set_state(gtk::EventSequenceState::Claimed);
        panel_forward_press(&popover, x, y);
        return;
    }
    gesture.set_state(claimed_if(is_press_dropped(&popover, &panel, x, y)));
}

/// Keeps a press on the panel (panel coordinates). `true` for the second press of a double click after a page change.
pub fn is_press_dropped(popover: &gtk::Popover, panel: &RowPanel, x: f64, y: f64) -> bool {
    let mut presses = panel.presses.get();
    let is_dropped = presses.is_dropped(Press { at: monotonic_seconds(), x, y }, double_click(popover));
    panel.presses.set(presses);
    is_dropped
}

/// The time tag at a point of `widget`: `true` for the one of the drawer. The hit area is 4 px larger on each side, over the full row height.
pub fn panel_on_tag(panel: &RowPanel, widget: &gtk::Widget, x: f64, y: f64) -> Option<bool> {
    let is_on = |tag: &gtk::Widget, slot: &str| {
        let row = &panel.action(slot).button;
        tag.is_mapped()
            && tag.compute_bounds(widget).zip(row.compute_bounds(widget)).is_some_and(|(tag, row)| {
                let (left, top) = (f64::from(tag.x()), f64::from(row.y()));
                (left - 4.0..=left + f64::from(tag.width()) + 4.0).contains(&x)
                    && (top..=top + f64::from(row.height())).contains(&y)
            })
    };
    let tags = [(false, &panel.mute_tag.root, "mute"), (true, &panel.drawer_tag.root, "drawer")];
    tags.into_iter().find(|(_, tag, slot)| is_on(tag, slot)).map(|(is_drawer, ..)| is_drawer)
}

/// A press with a stale pointer target (panel coordinates): the guard first, then the row under it on release.
pub fn panel_forward_press(popover: &gtk::Popover, x: f64, y: f64) {
    let Some(panel) = RowPanel::of(popover) else { return };
    panel.forward.take();
    if is_press_dropped(popover, &panel, x, y) {
        return;
    }
    let forward = match panel_on_tag(&panel, popover.upcast_ref(), x, y) {
        Some(is_drawer) => Some(Forward::Tag(is_drawer)),
        None => popover.pick(x, y, gtk::PickFlags::DEFAULT).and_then(|target| {
            let button = target.downcast::<gtk::Button>().or_else(|target| {
                target.ancestor(gtk::Button::static_type()).and_downcast::<gtk::Button>().ok_or(target)
            });
            button.ok().map(Forward::Row)
        }),
    };
    panel.forward.replace(forward);
}
