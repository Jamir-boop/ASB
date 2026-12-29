//! The menu of the icon: a root with one level of items.

use std::collections::BTreeMap;

use glib::Variant;
use glib::prelude::*;

/// The ID of an item, and its one property
pub type Item = (i32, &'static str, &'static str);

const ROOT: Item = (0, "children-display", "submenu");
const QUIT: Item = (3, "label", "Quit ASB");

/// The root and its items. Without the board (`ASB_BOARD=0`), the menu has only Quit ASB, which keeps its ID.
pub fn menu_items(has_board: bool) -> &'static [Item] {
    if has_board {
        &[
            ROOT,
            (1, "label", "Open ASB"),
            (4, "label", "Messages"),
            (5, "label", "Usage"),
            (2, "type", "separator"),
            QUIT,
        ]
    } else {
        &[ROOT, QUIT]
    }
}

/// `a{sv}`
pub fn properties(&(_, name, value): &Item) -> BTreeMap<&'static str, Variant> {
    BTreeMap::from([(name, value.to_variant())])
}

/// `(u(ia{sv}av))`: the revision and the complete menu
pub fn layout_reply(items: &[Item]) -> Variant {
    let children = |items: &[Item]| -> Vec<Variant> {
        items.iter().map(|item| (item.0, properties(item), Vec::<Variant>::new()).to_variant()).collect()
    };
    let (root, items) = items.split_first().unwrap_or((&ROOT, &[]));
    (1u32, (root.0, properties(root), children(items))).to_variant()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// `board`, `messages`, or `usage`
    Show(&'static str),
    Quit,
}

pub fn menu_action(item: i32, event: &str, has_board: bool) -> Option<Action> {
    let action = match item {
        1 => Action::Show("board"),
        4 => Action::Show("messages"),
        5 => Action::Show("usage"),
        3 => Action::Quit,
        _ => return None,
    };
    (event == "clicked" && (has_board || action == Action::Quit)).then_some(action)
}
