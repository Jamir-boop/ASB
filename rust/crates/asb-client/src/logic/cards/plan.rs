//! The plan of a render: the columns that get their cards first and later, and if a new order moves the cards or lays the board out again.

use std::collections::{BTreeSet, HashSet};

use serde_json::Value;

use super::bridge::objects;
use crate::logic::layout_file::BoardView;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};

/// The space between two columns
pub const COLUMN_GAP: i32 = 12;

/// The width of a column when `columns` of them share the width of the board
pub fn column_pixel_width(width: i32, columns: usize) -> i32 {
    let columns = columns.max(1) as i32;
    (width - 8 - COLUMN_GAP * (columns - 1)).div_euclid(columns).max(1)
}

/// The columns in the strip
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnPlaces {
    /// The width of a column
    pub width: i32,
    /// The place of the first column
    pub start: i32,
    /// The space between two columns
    pub gap: i32,
}

impl ColumnPlaces {
    fn step(&self) -> f64 {
        f64::from(self.width + COLUMN_GAP)
    }

    /// The first and the end number of the columns that touch a view of `page` px at `value`, with one column on each side for `has_sides`. The
    /// start can be past the end, and the end past the last column.
    pub fn range(&self, value: f64, page: f64, has_sides: bool) -> (i64, i64) {
        let start = f64::from(self.start);
        let first = ((value - start + f64::from(self.gap)) / self.step()).floor() as i64;
        let last = ((value + page - start) / self.step()).ceil() as i64;
        let sides = i64::from(has_sides);
        (first.saturating_sub(sides).max(0), last.saturating_add(sides))
    }

    /// The scroll place after a render: `position`, but not past the last column
    pub fn restored(&self, position: f64, page: f64, columns: usize) -> f64 {
        position.min((columns as f64 * self.step() - 4.0 - page).max(0.0))
    }
}

/// The columns that a render fills at once: the first ones of the view, and the ones that must keep their cards.
/// The rest of the view and its side columns follow one per painted frame.
/// A Compact column holds about three Comfortable columns of cards, and a view change replaces card content: both start with one.
pub fn first_columns(
    (first, end): (i64, i64),
    has_two: bool,
    kept: impl IntoIterator<Item = usize>,
    count: usize,
) -> BTreeSet<usize> {
    let end = end.min(first.saturating_add(if has_two { 2 } else { 1 }));
    let shown = (first..end).filter_map(|number| usize::try_from(number).ok());
    kept.into_iter().chain(shown).filter(|number| *number < count).collect()
}

/// The other columns of a wide view, the nearest to the view first
pub fn side_columns(
    (first, last): (i64, i64),
    (start, end): (i64, i64),
    filled: &BTreeSet<usize>,
    count: usize,
) -> Vec<usize> {
    let distance = |number: &usize| (first - *number as i64).max(*number as i64 - last + 1).max(0);
    let numbers = start.max(0)..end.min(count as i64);
    let mut numbers: Vec<_> = numbers.map(|number| number as usize).filter(|number| !filled.contains(number)).collect();
    numbers.sort_by_key(distance);
    numbers
}

/// The shape of the board: a change of it lays the cards out again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardShape {
    pub columns: usize,
    pub capacity: usize,
    pub column_width: i32,
    pub view: BoardView,
}

/// What decides the places of the cards
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutSignature {
    pub shape: BoardShape,
    pub empty_text: &'static str,
    /// The ID of each card with the number of empty places above it
    pub parts: Vec<Vec<(String, i64)>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutChange {
    /// Other cards, or another shape: the columns fill again.
    Repack,
    /// The same cards in another order: the filled columns and the scroll stay.
    Reorder,
    Nothing,
}

impl LayoutSignature {
    fn ids(&self) -> HashSet<&str> {
        self.parts.iter().flatten().map(|(id, _)| id.as_str()).collect()
    }

    pub fn change_from(&self, old: Option<&Self>) -> LayoutChange {
        match old {
            Some(old) if old == self => LayoutChange::Nothing,
            Some(old) if (old.shape, old.empty_text) == (self.shape, self.empty_text) && old.ids() == self.ids() => {
                LayoutChange::Reorder
            }
            _ => LayoutChange::Repack,
        }
    }
}

fn sessions(dashboard: &Row) -> impl Iterator<Item = &Row> {
    objects(dashboard.get("threads"))
}

/// The IDs of the pinned sessions in their order
pub fn pin_order(dashboard: &Row) -> Vec<String> {
    let mut pins: Vec<_> = sessions(dashboard)
        .filter(|row| row.truthy("pinned"))
        .map(|row| (row.millis("pinIndex").unwrap_or(0.0), row.text("id")))
        .collect();
    pins.sort_by(|(index, id), (other_index, other_id)| index.total_cmp(other_index).then(id.cmp(other_id)));
    pins.into_iter().map(|(_, id)| id.to_owned()).collect()
}

/// The sessions in the drawer; the archived ones count only while they show.
pub fn drawer_count(dashboard: &Row, shows_archived: bool) -> usize {
    sessions(dashboard).filter(|row| row.truthy("drawer") && (!row.truthy("archived") || shows_archived)).count()
}

/// The text of a board with no card
pub fn empty_text(dashboard: &Row, is_drawer_view: bool, drawer_count: usize) -> &'static str {
    if is_drawer_view && drawer_count == 0 {
        "The drawer is empty. Put an unread session in it to get it out of the way."
    } else if dashboard.get("threads").is_some_and(py::truthy) {
        "No matching sessions. Change the search or filters."
    } else {
        "No desktop sessions found. Create a session, then refresh."
    }
}

/// The key of a row with the number of deleted cards above it: they leave empty space.
pub const ORDER_GAP: &str = "asbOrderGap";

pub fn order_gap(row: &Row) -> i64 {
    row.get(ORDER_GAP).and_then(Value::as_i64).unwrap_or(0)
}
