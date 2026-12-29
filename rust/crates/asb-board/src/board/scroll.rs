//! The horizontal scroll of the cards, their glide to new places, the hover highlight, and the drag of a column divider.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::time::Instant;

use adw::prelude::*;
use gtk::{gdk, glib};

use super::keys::{CornerChoice, corner_choice};
use super::window::SwitchboardWindow;
use crate::logic::cards::copy::{copy_rest_ready, copy_wheel_captured, copy_wheel_step};
use crate::logic::cards::motion::{glide_epsilon, motion_offsets};
use crate::logic::cards::times::{mute_active, now_ms};
use crate::logic::py;
use crate::logic::zoom::{zoom_step, zoom_wheel_step};
use crate::ui::callback::when_idle;
use crate::ui::columns::SessionColumn;
use crate::ui::strip::SessionStrip;

/// The places of the cards before a change: x, y, and how much each one fades, by the ID of the session
pub type CardPlaces = HashMap<String, (f64, f64, f64)>;

/// The horizontal scroll and the motion of the cards
#[derive(Debug, Default)]
pub struct Scrolling {
    pub animation: OnceCell<adw::SpringAnimation>,
    pub target: Cell<Option<f64>>,
    pub direction: Cell<f64>,
    pub is_updating: Cell<bool>,
    pub is_hover_blocked: Cell<bool>,
    pub hover_pointer: Cell<Option<(f64, f64)>>,
    pub must_hover_after_layout: Cell<bool>,
    pub motion_animation: OnceCell<adw::SpringAnimation>,
    /// `Some(None)` is a change that shows no motion (`motion_from = False`).
    pub motion_from: RefCell<Option<Option<CardPlaces>>>,
    pub motion_columns: RefCell<Vec<SessionColumn>>,
    /// The left, right, top, and bottom end of the way of the moving cards of a column
    pub motion_bounds: RefCell<HashMap<SessionColumn, [f64; 4]>>,
}

/// What a wheel event does to the scroll position
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WheelScroll {
    /// There is nothing to scroll.
    Stop,
    /// The position changes at once.
    Jump(f64),
    /// The spring goes to this position.
    Glide(f64),
    /// The spring already goes there.
    Keep,
}

/// The place that a wheel event scrolls to. `running` is the target of the spring and the direction of its last wheel event. Without a spring,
/// each event is a jump.
pub fn wheel_scroll(
    [lower, upper, current]: [f64; 3],
    distance: f64,
    delta: f64,
    running: Option<(f64, f64)>,
    has_spring: bool,
) -> WheelScroll {
    let within = |place: f64| place.min(upper).max(lower);
    if upper == lower {
        return WheelScroll::Stop;
    }
    if !has_spring {
        return WheelScroll::Jump(within(current + delta * distance));
    }
    let start = running.filter(|(_, direction)| delta * direction > 0.0).map_or(current, |(target, _)| target);
    let target = within(start + delta * distance);
    if (target - current).abs() < 0.5 {
        // Less than half a pixel needs no spring; its stop fraction must stay under 1, or it never ends.
        WheelScroll::Jump(target)
    } else if running.map(|(target, _)| target) == Some(target) {
        WheelScroll::Keep
    } else {
        WheelScroll::Glide(target)
    }
}

/// The start speed of the spring and its stop fraction for this distance. The spring passes its target only when it starts faster than 20/s times
/// the distance. It stops at the fraction; the last step stays below half a pixel.
pub fn spring_start(velocity: f64, distance: f64) -> (f64, f64) {
    let limit = 20.0 * distance;
    (if limit > 0.0 { velocity.min(limit) } else { velocity.max(limit) }, 0.05 / distance.abs())
}

/// A clock in s that only goes forward, for the rest on a corner button and its wheel
pub(crate) fn monotonic_seconds() -> f64 {
    glib::monotonic_time() as f64 / 1e6
}

impl SwitchboardWindow {
    fn scroll_springs(&self) -> Option<[&adw::SpringAnimation; 2]> {
        let scrolling = &self.state().scrolling;
        Some([scrolling.animation.get()?, scrolling.motion_animation.get()?])
    }

    // The wheel

    /// A column divider is at this place of the strip.
    pub fn divider_at(&self, x: f64) -> bool {
        let geometry = &self.state().geometry;
        let step = geometry.column_pixel_width.get() + 12;
        (1..geometry.actual_columns.get()).any(|index| (x - f64::from(index as i32 * step - 6)).abs() <= 6.0)
    }

    /// The wheel over the cards
    pub fn scroll_horizontal(&self, controller: &gtk::EventControllerScroll, dx: f64, dy: f64) -> glib::Propagation {
        let (state, scrolling) = (self.state(), &self.state().scrolling);
        if state.hold.is_pointer_inside.get() {
            self.board_pointer_event();
        }
        self.hide_numbers();
        let delta = if dx == 0.0 { dy } else { dx };
        // Ctrl+wheel zooms the board and never scrolls it.
        if state.is_closed.get() || delta == 0.0 {
            return glib::Propagation::Stop;
        }
        let Some(is_zoomed) = self.zoom_wheel(controller, dy) else { return glib::Propagation::Proceed };
        if is_zoomed || self.turn_corner_choice(controller, delta) {
            return glib::Propagation::Stop;
        }
        self.dismiss_no_open_toast(None);
        let is_wheel = controller.unit() == gdk::ScrollUnit::Wheel;
        let adjustment = self.widgets().scroll.hadjustment();
        let distance = if is_wheel { adjustment.step_increment().max(32.0) } else { 1.0 };
        let (lower, current) = (adjustment.lower(), adjustment.value());
        let upper = (adjustment.upper() - adjustment.page_size()).max(lower);
        let running = scrolling.target.get().map(|target| (target, scrolling.direction.get()));
        let has_spring = is_wheel && self.settings().is_gtk_enable_animations();
        match wheel_scroll([lower, upper, current], distance, delta, running, has_spring) {
            WheelScroll::Stop => self.cancel_scroll(),
            WheelScroll::Jump(place) => {
                self.cancel_scroll();
                adjustment.set_value(place);
            }
            WheelScroll::Glide(target) => {
                let Some([spring, _]) = self.scroll_springs() else { return glib::Propagation::Stop };
                let velocity = if running.is_some() { spring.velocity() } else { 0.0 };
                let (velocity, epsilon) = spring_start(velocity, target - current);
                spring.pause();
                scrolling.target.set(Some(target));
                scrolling.direction.set(delta);
                spring.set_value_from(current);
                spring.set_value_to(target);
                spring.set_initial_velocity(velocity);
                spring.set_epsilon(epsilon);
                spring.reset();
                spring.play();
            }
            WheelScroll::Keep => {}
        }
        glib::Propagation::Stop
    }

    /// The choice of a corner button takes the wheel only after the pointer rests on the button, or while its tag shows. `false`: the wheel scrolls.
    fn turn_corner_choice(&self, controller: &gtk::EventControllerScroll, delta: f64) -> bool {
        let (hold, copy) = (&self.state().hold, &self.state().copy);
        let Some(button) = copy.hovered.borrow().clone() else { return false };
        let Some((choice, card)) = corner_choice(button.upcast_ref()) else { return false };
        let is_fixed = match choice {
            CornerChoice::Copy => false,
            CornerChoice::Mute => mute_active(&card.row.borrow(), now_ms()),
            CornerChoice::Drawer => self.corner_action(&button) != Some("win.drawer-in"),
        };
        let now = monotonic_seconds();
        let is_taken = !is_fixed
            && copy_wheel_captured(
                copy.rested_at.get(),
                now,
                self.is_copy_tag_shown(&button),
                self.copy_has_keyboard_focus(&button),
            );
        if !is_taken {
            return false;
        }
        let mut wheel = copy.wheel.get();
        let step = copy_wheel_step(&mut wheel, delta, now, controller.unit() != gdk::ScrollUnit::Wheel);
        copy.wheel.set(wheel);
        if step != 0 {
            // A wheel step on a corner button is real motion for the order hold.
            let now = Some(Instant::now());
            hold.motion_at.set(now);
            hold.pointer_at.set(now);
            match choice {
                CornerChoice::Copy => self.step_copy_kind(step),
                CornerChoice::Mute => self.step_mute_for(&card, step),
                CornerChoice::Drawer => self.step_drawer_for(&card, step),
            }
        }
        true
    }

    /// The tag of this corner button shows. Only the last button that asked for its tag can have one.
    pub fn is_copy_tag_shown(&self, button: &gtk::Button) -> bool {
        let copy = &self.state().copy;
        copy.is_tag_shown.get() && copy.choice_button.borrow().as_ref() == Some(button)
    }

    /// Ctrl+wheel zooms the board, also on a card button and in the row panel; true when it took the step. `None` when the zoom
    /// failed: the event then goes on.
    pub fn zoom_wheel(&self, controller: &gtk::EventControllerScroll, dy: f64) -> Option<bool> {
        if !controller.current_event_state().contains(gdk::ModifierType::CONTROL_MASK) {
            return Some(false);
        }
        let (state, sum) = (self.state(), &self.state().geometry.zoom_total);
        let (steps, total) = zoom_wheel_step(sum.get(), dy, controller.unit() != gdk::ScrollUnit::Wheel);
        sum.set(total);
        if steps != 0 && !state.is_closed.get() {
            self.set_board_zoom(zoom_step(state.board_zoom(), steps))?;
        }
        Some(true)
    }

    /// A frame of the scroll animation
    pub fn advance_scroll(&self, value: f64) {
        let scrolling = &self.state().scrolling;
        if scrolling.target.get().is_none() || self.state().is_closed.get() {
            return;
        }
        scrolling.is_updating.set(true);
        self.widgets().scroll.hadjustment().set_value(value);
        scrolling.is_updating.set(false);
        if scrolling.target.get() == Some(value) {
            scrolling.target.set(None);
            scrolling.direction.set(0.0);
        }
    }

    pub fn cancel_scroll(&self) {
        let scrolling = &self.state().scrolling;
        scrolling.target.set(None);
        scrolling.direction.set(0.0);
        if let Some([spring, _]) = self.scroll_springs() {
            spring.reset();
        }
    }

    pub fn scroll_position_changed(&self) {
        // The columns that come into view get their cards before the next frame paints them.
        self.fill_visible_columns();
        self.queue_number_keys(true);
        self.state().scrolling.is_hover_blocked.set(true);
        self.widgets().list_body.clear_hover(true);
        self.redraw_visible_columns();
        if !self.state().scrolling.is_updating.get() {
            self.cancel_scroll();
        }
    }

    pub fn redraw_visible_columns(&self) {
        let columns = self.state().cards.list_columns.borrow().clone();
        if columns.is_empty() || self.state().is_closed.get() {
            return;
        }
        // Scroll signals precede viewport allocation, so bounds still describe the previous position.
        let page = self.widgets().scroll.hadjustment().page_size();
        let (first, end) = self.column_range(None, Some(page), true);
        for (_, column) in (0..).zip(&columns).filter(|(number, _)| (first..end).contains(number)) {
            if column.is_snapshot_skipped() && column.parent().is_some() {
                column.set_snapshot_skipped(false);
                column.queue_draw();
            }
        }
    }

    // The motion of the cards

    /// Where each card shows now, during a glide too
    pub fn painted_places(&self) -> CardPlaces {
        let widgets = self.widgets();
        let (motion, progress) = (widgets.list_body.motion(), widgets.list_body.motion_progress());
        let cards = self.state().cards.focus_widgets.borrow();
        let place = |(identity, card): (&String, &gtk::Widget)| {
            let bounds = card.compute_bounds(&widgets.scroll)?;
            let (x, y, fade) = motion.get(identity).copied().unwrap_or_default();
            let (left, top) = (f64::from(bounds.x()), f64::from(bounds.y()));
            Some((identity.clone(), (left + x * progress, top + y * progress, fade * progress)))
        };
        cards.iter().filter_map(place).collect()
    }

    /// The cards have their new places, and the frame is not painted yet.
    pub fn after_layout(&self) {
        let copy = &self.state().copy;
        if self.state().scrolling.must_hover_after_layout.take() && !self.sync_row_hover() {
            return;
        }
        self.start_motion();
        let button = copy.choice_button.borrow().clone();
        let has_time = |button: &gtk::Button| {
            corner_choice(button.upcast_ref()).is_some_and(|(choice, _)| choice != CornerChoice::Copy)
        };
        if let Some(button) = button.filter(has_time) {
            let is_hovered = copy.hovered.borrow().as_ref() == Some(&button);
            let is_ready = self.copy_has_keyboard_focus(&button)
                || is_hovered && copy_rest_ready(copy.rested_at.get(), monotonic_seconds());
            let has_room = is_ready && self.mute_tag_fits(&button);
            if has_room != self.is_copy_tag_shown(&button) {
                self.show_copy_tag(&button, has_room);
                // A fit check may hide the tag, but the rest still owns its wheel.
                if is_ready {
                    copy.choice_button.replace(Some(button));
                }
            }
        }
        self.queue_number_keys(false);
    }

    /// Moves the cards from their places before the change of their order to their new ones.
    pub fn start_motion(&self) {
        self.redraw_visible_columns();
        let (state, scrolling) = (self.state(), &self.state().scrolling);
        let old = scrolling.motion_from.take();
        // GTK sends no enter or leave when a card moves under a still pointer, so check the copy button after the layout.
        let hovered = state.copy.hovered.borrow().clone();
        if let Some(button) = hovered.filter(|button| old.is_some() && !self.pointer_on(button.upcast_ref())) {
            self.hide_copy_tag(&button, true);
        }
        let (Some(Some(old)), false) = (old, state.is_closed.get()) else { return };
        let Some([_, spring]) = self.scroll_springs() else { return };
        let strip = &self.widgets().list_body;
        spring.reset();
        self.advance_motion(0.0);
        let places = self.painted_places();
        let mut motion = motion_offsets(&old, &places);
        // A card whose column filled after the render shows at its place at once.
        motion.retain(|identity, _| !state.cards.late_cards.borrow().contains(identity));
        strip.set_motion(motion.clone());
        if motion.is_empty() {
            return;
        }
        strip.clear_hover(false);
        let position = self.widgets().scroll.hadjustment().value();
        let mut ways: HashMap<SessionColumn, [f64; 4]> = HashMap::new();
        for identity in motion.keys() {
            let card = state.cards.focus_widgets.borrow().get(identity).cloned();
            let (Some(card), Some(after)) = (card, places.get(identity)) else { continue };
            let Some(column) = card.parent().and_downcast::<SessionColumn>() else { continue };
            let before = old.get(identity).unwrap_or(after);
            let way = [
                before.0.min(after.0) + position,
                before.0.max(after.0) + position + f64::from(card.width()),
                before.1.min(after.1),
                before.1.max(after.1) + f64::from(card.height()),
            ];
            let all = ways.entry(column).or_insert(way);
            *all = [all[0].min(way[0]), all[1].max(way[1]), all[2].min(way[2]), all[3].max(way[3])];
        }
        scrolling.motion_columns.replace(ways.keys().cloned().collect());
        scrolling.motion_bounds.replace(ways);
        self.advance_motion(1.0);
        let longest = motion.values().map(|(x, y, _)| x.abs().max(y.abs())).fold(0.0, f64::max);
        spring.set_epsilon(glide_epsilon(longest));
        spring.play();
    }

    /// A frame of the card motion: the part of the way that is left
    pub fn advance_motion(&self, value: f64) {
        let (state, scrolling, widgets) = (self.state(), &self.state().scrolling, self.widgets());
        widgets.list_body.set_motion_progress(value);
        let left = widgets.scroll.hadjustment().value();
        let (right, bottom) = (left + f64::from(widgets.scroll.width()), f64::from(widgets.scroll.height()));
        let is_in_view =
            |[start, end, top, low]: &[f64; 4]| *start < right && *end > left && *top < bottom && *low > 0.0;
        for column in scrolling.motion_columns.borrow().iter() {
            // The last draw also clears translated snapshots in columns that left the viewport.
            if value <= 0.0 || scrolling.motion_bounds.borrow().get(column).is_none_or(is_in_view) {
                column.queue_draw();
            }
        }
        if value <= 0.0 {
            widgets.list_body.set_motion(HashMap::new());
            scrolling.motion_columns.take();
            scrolling.motion_bounds.take();
            let pending = state.messages.pending.take();
            if !pending.is_empty() && !state.is_closed.get() {
                when_idle(self, move |window| window.start_messages(pending));
            }
        }
    }

    pub fn cancel_motion(&self) {
        self.state().scrolling.motion_from.take();
        if let Some([_, spring]) = self.scroll_springs() {
            spring.skip();
        }
    }

    // The pointer

    pub fn hover_motion(&self, controller: &gtk::EventControllerMotion, x: f64, y: f64) {
        let (scrolling, strip) = (&self.state().scrolling, &self.widgets().list_body);
        let pointer = controller.current_event().and_then(|event| event.position());
        if scrolling.target.get().is_some() || scrolling.is_updating.get() {
            strip.clear_hover(true);
            scrolling.is_hover_blocked.set(true);
            return;
        }
        // GTK also emits motion when scrolling changes the row under a stationary pointer.
        if scrolling.is_hover_blocked.get() {
            if pointer.is_none() || pointer == scrolling.hover_pointer.get() {
                return;
            }
            scrolling.is_hover_blocked.set(false);
        }
        scrolling.hover_pointer.set(pointer);
        let is_ready = !self.state().is_closed.get() && !self.state().geometry.is_dragging.get();
        let hovered = (is_ready && self.is_comfortable_view())
            .then(|| strip.pick(x, y, gtk::PickFlags::DEFAULT)?.ancestor(gtk::ListBoxRow::static_type()))
            .flatten()
            .filter(|row| row.ancestor(SessionStrip::static_type()).as_ref() == Some(strip.upcast_ref()))
            .and_then(|row| Some((row.compute_bounds(strip)?, row)));
        match hovered {
            Some((place, row)) => {
                let place = [place.x(), place.y(), place.width(), place.height()].map(f64::from);
                strip.show_hover(Some(place), Some(&row));
            }
            None => strip.show_hover(None, None),
        }
    }

    pub fn column_drag_begin(&self, gesture: &gtk::GestureDrag, x: f64, _y: f64) {
        if !self.divider_at(x) {
            gesture.set_state(gtk::EventSequenceState::Denied);
            return;
        }
        let state = self.state();
        state.geometry.is_dragging.set(true);
        state.geometry.drag_start_width.set(state.layout.borrow().column_width);
        gesture.set_state(gtk::EventSequenceState::Claimed);
    }

    pub fn column_drag_update(&self, offset_x: f64) {
        let state = self.state();
        if state.geometry.is_dragging.get() {
            // The pointer moves the zoomed column; the saved width is at 100%.
            let start = f64::from(state.geometry.drag_start_width.get());
            let width = py::round_half_even(start + offset_x * 100.0 / f64::from(state.board_zoom()));
            self.pages().width_control.set_value(width.clamp(160, 600) as f64);
        }
    }

    pub fn column_drag_end(&self) {
        if self.state().geometry.is_dragging.replace(false) {
            self.save_width();
            self.widgets().list_body.set_cursor_from_name(None);
        }
    }
}
