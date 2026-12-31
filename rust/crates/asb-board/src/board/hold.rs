//! The hold of the card order: a new list does not move a card away from the pointer that aims at it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;
use serde_json::Value;

use super::keys::card_row;
use super::panel::double_click;
use super::render::RenderOptions;
use super::state::Source;
use super::window::SwitchboardWindow;
use crate::logic::cards::MORE_ID;
pub use crate::logic::cards::plan::ORDER_GAP;
use crate::logic::cards::plan::order_gap;
use crate::logic::filters::BoardFilter;
use crate::logic::layout_file::BoardView;
use crate::logic::row::{Row, RowRead};
use crate::ui::host::Card;

/// The filters and the sizes of an order: a change of one applies at once.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OrderInputs {
    pub filter: BoardFilter,
    pub view: BoardView,
    pub card_limit: usize,
    pub shows_all_cards: bool,
    /// The space of the cards
    pub size: (i32, i32),
    /// The width of a column at the zoom
    pub column_width: i32,
    pub row_height: i32,
}

/// An order with the pinned sessions in their order
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardOrder {
    pub inputs: OrderInputs,
    pub pins: Vec<String>,
}

impl BoardOrder {
    /// A search, filter, view, size, Show all, or pin move applies at once; a pin or an unpin is a normal change.
    pub fn is_applied_at_once(&self, last: Option<&Self>) -> bool {
        let set = |order: &Self| order.pins.iter().cloned().collect::<HashSet<_>>();
        last.is_none_or(|last| last.inputs != self.inputs || last.pins != self.pins && set(last) == set(self))
    }
}

fn session_ids(parts: &[Vec<Rc<Row>>]) -> impl Iterator<Item = Vec<&str>> {
    parts.iter().map(|part| part.iter().map(|row| row.text("id")).collect())
}

/// The new columns have another order than the shown ones, or a deleted card still has its empty space.
pub fn is_order_changed(shown: &[Vec<Rc<Row>>], parts: &[Vec<Rc<Row>>]) -> bool {
    !session_ids(shown).eq(session_ids(parts)) || shown.iter().flatten().any(|row| row.truthy(ORDER_GAP))
}

/// The shown columns with current data. A deleted session leaves empty space, not a shift of the cards below it or across columns.
pub fn held_columns(shown: &[Vec<Rc<Row>>], threads: &[Value], rows: &[Rc<Row>]) -> Vec<Vec<Rc<Row>>> {
    let mut latest: HashMap<&str, &Row> = HashMap::new();
    for row in threads.iter().filter_map(Value::as_object) {
        latest.entry(row.text("id")).or_insert(row);
    }
    latest.extend(rows.iter().filter(|row| row.text("id") == MORE_ID).map(|row| (MORE_ID, &**row)));
    let held = |part: &Vec<Rc<Row>>| {
        let (mut column, mut gap) = (Vec::new(), 0);
        for row in part {
            gap += order_gap(row);
            match latest.get(row.text("id")) {
                Some(row) => {
                    let mut row = (*row).clone();
                    row.insert(ORDER_GAP.into(), std::mem::take(&mut gap).into());
                    column.push(Rc::new(row));
                }
                None => gap += 1,
            }
        }
        column
    };
    shown.iter().map(held).collect()
}

/// The ms until a hold of this length ends. `None` when it is over.
pub fn hold_wait_ms(hold_seconds: f64, elapsed_seconds: f64) -> Option<u64> {
    let remaining = hold_seconds - elapsed_seconds;
    (remaining > 0.0).then(|| ((remaining * 1000.0).ceil() as u64).max(1))
}

/// The order of the cards waits while the pointer aims at one.
#[derive(Debug)]
pub struct OrderHold {
    /// The length of a hold in s. Only tests change it.
    pub seconds: Cell<f64>,
    pub started: Cell<Option<Instant>>,
    pub timer: Source,
    /// The pointer on the surface, and on the strip
    pub pointer: Cell<Option<(f64, f64)>>,
    pub point: Cell<Option<(f64, f64)>>,
    /// The time of a held change, and the card that was under the still pointer; an empty text is no card.
    pub press_guard: RefCell<Option<(Instant, String)>>,
    pub is_pointer_inside: Cell<bool>,
    pub is_pending: Cell<bool>,
    pub pointer_at: Cell<Option<Instant>>,
    pub motion_at: Cell<Option<Instant>>,
    pub key_at: Cell<Option<Instant>>,
    pub last_order: RefCell<Option<BoardOrder>>,
}

impl Default for OrderHold {
    fn default() -> Self {
        Self {
            seconds: Cell::new(1.0),
            started: Cell::default(),
            timer: Source::default(),
            pointer: Cell::default(),
            point: Cell::default(),
            press_guard: RefCell::default(),
            is_pointer_inside: Cell::default(),
            is_pending: Cell::default(),
            pointer_at: Cell::default(),
            motion_at: Cell::default(),
            key_at: Cell::default(),
            last_order: RefCell::default(),
        }
    }
}

impl SwitchboardWindow {
    /// A press on the cards
    pub fn board_pointer_event(&self) {
        let hold = &self.state().hold;
        hold.is_pointer_inside.set(true);
        hold.pointer_at.set(Some(Instant::now()));
    }

    /// The pointer enters the cards, or it moves on them.
    pub fn board_pointer_motion(&self, controller: &gtk::EventControllerMotion, x: f64, y: f64) {
        let hold = &self.state().hold;
        let pointer = controller.current_event().and_then(|event| event.position()).unwrap_or((x, y));
        hold.is_pointer_inside.set(true);
        // GTK sends motion when the cards move under a still pointer. Only a new position extends a hold.
        if hold.pointer.replace(Some(pointer)) != Some(pointer) {
            hold.point.set(Some((x, y)));
            hold.press_guard.take();
            let now = Some(Instant::now());
            hold.motion_at.set(now);
            hold.pointer_at.set(now);
        }
    }

    pub fn board_pointer_leave(&self) {
        let hold = &self.state().hold;
        hold.is_pointer_inside.set(false);
        hold.pointer.set(None);
        hold.point.set(None);
        hold.press_guard.take();
        self.release_order_hold();
    }

    /// The ID of the card at a point of the strip
    pub fn card_at(&self, (x, y): (f64, f64)) -> Option<String> {
        let picked = self.widgets().list_body.pick(x, y, gtk::PickFlags::DEFAULT)?;
        Some(Card::of(&card_row(&picked)?)?.focus_key.clone())
    }

    /// Comes after `board_pointer_event` for the same press. After a held change, a card that glided under the still pointer takes no press (open,
    /// corner button, Read) for the time of a double click, or until the pointer has real motion: the user did not aim at it.
    pub fn order_press_guarded(&self, gesture: &gtk::GestureClick, x: f64, y: f64) {
        if self.is_press_guarded(x, y) {
            gesture.set_state(gtk::EventSequenceState::Claimed);
        }
    }

    pub fn is_press_guarded(&self, x: f64, y: f64) -> bool {
        let limit = Duration::from_millis(double_click(self).time_ms as u64);
        self.state().hold.press_guard.borrow().as_ref().is_some_and(|(changed_at, guarded)| {
            changed_at.elapsed() < limit && self.card_at((x, y)).is_some_and(|identity| identity != *guarded)
        })
    }

    pub fn cancel_order_hold(&self) {
        let hold = &self.state().hold;
        hold.timer.stop();
        hold.started.set(None);
        hold.is_pending.set(false);
    }

    /// Ends the hold, and shows the order that waited.
    pub fn release_order_hold(&self) {
        let hold = &self.state().hold;
        let is_pending = hold.is_pending.get();
        self.cancel_order_hold();
        if !is_pending || self.state().is_closed.get() {
            return;
        }
        if let Some(point) = hold.point.get().filter(|_| hold.is_pointer_inside.get()) {
            // The card that the still pointer aims at now; "" when it is on no card.
            hold.press_guard.replace(Some((Instant::now(), self.card_at(point).unwrap_or_default())));
        }
        self.render(RenderOptions { order_now: true, ..RenderOptions::default() });
    }

    fn start_hold_timer(&self, wait_ms: u64) {
        let expired = self.call(Self::order_hold_expired);
        self.state().hold.timer.set(glib::timeout_add_local_once(Duration::from_millis(wait_ms), expired));
    }

    fn order_hold_expired(&self) {
        let hold = &self.state().hold;
        hold.timer.end();
        let start = hold.motion_at.get().max(hold.started.get());
        let elapsed = start.map_or(0.0, |start| start.elapsed().as_secs_f64());
        match hold_wait_ms(hold.seconds.get(), elapsed) {
            Some(wait) => self.start_hold_timer(wait),
            None => self.release_order_hold(),
        }
    }

    /// The columns to show: the target columns, or the shown columns with current data while the order holds.
    pub fn hold_board_parts(
        &self,
        rows: &[Rc<Row>],
        parts: Vec<Vec<Rc<Row>>>,
        order: BoardOrder,
        order_now: bool,
    ) -> Vec<Vec<Rc<Row>>> {
        let (state, hold) = (self.state(), &self.state().hold);
        let is_applied_at_once = order.is_applied_at_once(hold.last_order.borrow().as_ref());
        hold.last_order.replace(Some(order));
        let has_panel = self.open_panel().is_some();
        let is_aiming = hold.is_pointer_inside.get() && hold.pointer_at.get() > hold.key_at.get();
        let shown = state.cards.column_parts.borrow().clone();
        if is_applied_at_once || !is_order_changed(&shown, &parts) || !(has_panel || is_aiming && !order_now) {
            self.cancel_order_hold();
            return parts;
        }
        hold.is_pending.set(true);
        if has_panel {
            hold.timer.stop();
            hold.started.set(None);
        } else if hold.started.get().is_none() {
            hold.started.set(Some(Instant::now()));
            self.start_hold_timer(hold_wait_ms(hold.seconds.get(), 0.0).unwrap_or(1));
        }
        let dashboard = state.refresh.dashboard.borrow().clone();
        let threads = dashboard.as_ref().and_then(|dashboard| dashboard.get("threads")).and_then(Value::as_array);
        held_columns(&shown, threads.map_or(&[], Vec::as_slice), rows)
    }
}
