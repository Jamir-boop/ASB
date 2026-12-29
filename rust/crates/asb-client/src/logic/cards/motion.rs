//! Where cards, popovers, and the row panel go: the moves of a new order, the glide, the places in the window, and the number keys.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use super::can_open_row;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};

/// The cards to take out of a column, and the (index, card) inserts in index order.
pub type ColumnMoves<T> = (Vec<T>, Vec<(usize, T)>);

/// The changes that turn current into target.
/// The longest run of cards that already has the target order stays in place.
pub fn column_moves<T: Clone + Eq + Hash>(current: &[T], target: &[T]) -> ColumnMoves<T> {
    let place: HashMap<&T, usize> = target.iter().enumerate().map(|(index, card)| (card, index)).collect();
    let kept: Vec<usize> = current.iter().filter_map(|card| place.get(card).copied()).collect();
    // `tails` has the position of the last card of the best run of each length, and `previous` the card before a card in its run.
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![None; kept.len()];
    for (position, index) in kept.iter().enumerate() {
        let length = tails.partition_point(|tail| kept[*tail] < *index);
        previous[position] = length.checked_sub(1).map(|before| tails[before]);
        if length < tails.len() {
            tails[length] = position;
        } else {
            tails.push(position);
        }
    }
    let run = std::iter::successors(tails.last().copied(), |position| previous[*position]);
    let stay: HashSet<&T> = run.map(|position| &target[kept[position]]).collect();
    let removed = current.iter().filter(|card| !stay.contains(card)).cloned().collect();
    let inserts = target.iter().enumerate().filter(|(_, card)| !stay.contains(card));
    (removed, inserts.map(|(index, card)| (index, card.clone())).collect())
}

/// The number of columns, the cards of a column, the column width, and the view decide if a new order glides.
/// The first render and a change of one of these show the result at once.
pub fn motion_allowed<T: PartialEq>(previous: Option<&T>, current: &T, animations: bool, is_mapped: bool) -> bool {
    animations && is_mapped && previous == Some(current)
}

/// x, y, and the missing opacity of a card
pub type CardMotion = (f64, f64, f64);

/// Paint offsets (x, y, missing opacity) from the old painted places; a card with no old place fades in.
pub fn motion_offsets(
    old: &HashMap<String, CardMotion>,
    new: &HashMap<String, CardMotion>,
) -> HashMap<String, CardMotion> {
    let offset = |(identity, place): (&String, &CardMotion)| {
        let before = old.get(identity);
        let offset = before.map_or((0.0, 0.0, 1.0), |before| (before.0 - place.0, before.1 - place.1, before.2));
        (offset != (0.0, 0.0, 0.0)).then(|| (identity.clone(), offset))
    };
    new.iter().filter_map(offset).collect()
}

/// The largest spring epsilon from .0001 to .001 for which a card that moves DISTANCE px jumps at most half a pixel
/// when the glide ends. libadwaita ends this critically damped spring (stiffness 400) at -ln(epsilon) / 20 s, where
/// epsilon * (1 - ln epsilon) of the move is left. The jump grows with epsilon, so a bisection finds the bound.
pub fn glide_epsilon(distance: f64) -> f64 {
    let is_small = |epsilon: f64| distance * epsilon * (1.0 - epsilon.ln()) <= 0.5;
    let (mut low, mut high) = (0.0001, 0.001);
    if is_small(high) {
        return high;
    }
    if !is_small(low) {
        return low;
    }
    for _ in 0..40 {
        let middle = (low + high) / 2.0;
        *(if is_small(middle) { &mut low } else { &mut high }) = middle;
    }
    low
}

const POPOVER_MARGIN: f64 = 8.0;

/// How far a popover under the middle of its button moves sideways to stay inside the window.
pub fn popover_shift(anchor_x: f64, anchor_width: f64, popover_width: f64, window_width: f64) -> i32 {
    let left = anchor_x + (anchor_width - popover_width) / 2.0;
    let place = if popover_width > window_width - 2.0 * POPOVER_MARGIN {
        POPOVER_MARGIN
    } else {
        left.max(POPOVER_MARGIN).min(window_width - POPOVER_MARGIN - popover_width)
    };
    py::round_half_even(place - left) as i32
}

const PANEL_MARGIN: f64 = 6.0;

/// Where the row panel points, and if it opens below that point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelPlace {
    pub x: i32,
    pub y: i32,
    pub is_below: bool,
}

/// Where a panel of this size, centered on x, points and opens to stay inside the window.
pub fn panel_place(x: f64, y: f64, width: f64, height: f64, window_width: f64, window_height: f64) -> PanelPlace {
    let half = width / 2.0;
    let x = if window_width >= width + 2.0 * PANEL_MARGIN {
        x.max(PANEL_MARGIN + half).min(window_width - PANEL_MARGIN - half)
    } else {
        window_width / 2.0
    };
    let is_below = window_height - PANEL_MARGIN - y >= height || window_height - y >= y;
    let y = if is_below {
        y.min(window_height - PANEL_MARGIN - height).max(PANEL_MARGIN)
    } else {
        y.max(PANEL_MARGIN + height).min(window_height - PANEL_MARGIN)
    };
    PanelPlace { x: py::round_half_even(x) as i32, y: py::round_half_even(y) as i32, is_below }
}

/// The place of a card in the view: x, y, width, height.
pub type CardBounds = (f64, f64, f64, f64);

/// The IDs that Ctrl+1 to Ctrl+9 open: openable rows fully in the viewport, in board order.
pub fn number_key_rows<'a>(
    rows: impl IntoIterator<Item = &'a Row>,
    bounds: &HashMap<String, CardBounds>,
    (width, height): (f64, f64),
) -> Vec<String> {
    let is_in_view = |(x, y, card_width, card_height): &CardBounds| {
        [card_width, card_height, &width, &height].iter().all(|size| **size > 0.0)
            && *x >= -0.5
            && *y >= -0.5
            && x + card_width <= width + 0.5
            && y + card_height <= height + 0.5
    };
    let is_shown = |row: &&Row| can_open_row(row) && bounds.get(row.text("id")).is_some_and(is_in_view);
    rows.into_iter().filter(is_shown).map(|row| row.text("id").to_owned()).take(9).collect()
}

/// 1 to 9 for the digit and keypad digit keys (X keysyms), else 0.
pub fn number_key(keyval: u32) -> u32 {
    match keyval {
        0x31..=0x39 => keyval - 0x30,
        0xffb1..=0xffb9 => keyval - 0xffb0,
        _ => 0,
    }
}
