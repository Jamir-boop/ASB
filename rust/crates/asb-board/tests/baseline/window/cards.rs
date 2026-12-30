//! The marks of the cards, and the plan of a render.

use asb_board::logic::cards::RowMark;
use asb_board::logic::cards::corner::{card_mark, shows_discard_ring};
use asb_board::logic::cards::plan::{ColumnPlaces, drawer_count, empty_text, first_columns, pin_order, side_columns};
use asb_board::logic::row::Row;
use serde_json::{Value, json};

fn row(value: Value) -> Row {
    value.as_object().unwrap().clone()
}

#[test]
fn a_card_shows_the_mark_of_its_session() {
    let mark = |value: Value| card_mark(&row(value), false);
    let dot = mark(json!({ "state": "idle", "unread": true }));
    assert_eq!((dot.mark, dot.is_unread, dot.is_passive, dot.glyph()), (Some(RowMark::Dot), true, false, None));
    let question = mark(json!({ "state": "waiting", "questionAttention": true }));
    assert_eq!((question.glyph(), question.is_unread, question.is_passive), (Some("?"), false, false));
    // A permission wait that is read keeps a quiet "?".
    assert!(mark(json!({ "state": "waiting", "actionRequired": true })).is_passive);
    let stored = json!({ "state": "waiting", "actionRequired": true, "drawer": true });
    let [quiet, lit] = [false, true].map(|is_lit| card_mark(&row(stored.clone()), is_lit));
    assert!(quiet.is_stored && quiet.is_stored_wait && quiet.is_passive);
    assert_eq!((lit.is_stored_wait, lit.mark), (true, Some(RowMark::Question)));
    assert_eq!(mark(json!({ "state": "idle" })).mark, None);
}

#[test]
fn a_card_offers_the_discard_ring_when_it_has_no_mark() {
    let has_ring = |value: Value| shows_discard_ring(&row(value), 1000.0);
    assert!(has_ring(json!({ "state": "working" })) && has_ring(json!({ "state": "idle" })));
    for other in [
        json!({ "state": "waiting" }),
        json!({ "state": "idle", "unread": true }),
        json!({ "state": "idle", "remote": true }),
        json!({ "state": "idle", "muted": true, "mutedUntilMs": 1001 }),
    ] {
        assert!(!has_ring(other.clone()), "{other}");
    }
    assert!(has_ring(json!({ "state": "idle", "muted": true, "mutedUntilMs": 1000 })));
}

#[test]
fn a_view_shows_the_columns_that_it_touches() {
    // The columns start at 4 px, and each has 240 px and a gap of 12 px.
    let places = ColumnPlaces { width: 240, start: 4, gap: 12 };
    assert_eq!(places.range(0.0, 256.0, false), (0, 1));
    assert_eq!(places.range(0.0, 257.0, false), (0, 2));
    assert_eq!(places.range(300.0, 504.0, false), (1, 4));
    assert_eq!(places.range(300.0, 504.0, true), (0, 5));
    // The first columns fill at once, with the ones that keep their cards. The others follow from the view to its sides.
    let filled = first_columns((1, 4), true, [6], 8);
    assert_eq!(filled, [1, 2, 6].into());
    assert_eq!(side_columns((1, 4), (0, 8), &filled, 8), [3, 0, 4, 5, 7]);
    // A render keeps the scroll place, but not past the last column.
    assert_eq!((places.restored(300.0, 500.0, 8), places.restored(300.0, 500.0, 2)), (300.0, 0.0));
}

#[test]
fn an_empty_board_says_why_and_the_pins_keep_their_order() {
    let list = row(json!({ "threads": [
        { "id": "late", "pinned": true, "pinIndex": 2 },
        { "id": "b", "pinned": true, "pinIndex": 1 },
        { "id": "a", "pinned": true, "pinIndex": 1 },
        { "id": "stored", "drawer": true },
        { "id": "old", "drawer": true, "archived": true },
    ] }));
    assert_eq!(pin_order(&list), ["a", "b", "late"]);
    assert_eq!([false, true].map(|shows_archived| drawer_count(&list, shows_archived)), [1, 2]);
    assert!(empty_text(&list, true, 0).starts_with("The drawer is empty."));
    assert!(empty_text(&list, true, 1).starts_with("No matching sessions."));
    assert!(empty_text(&row(json!({ "threads": [] })), false, 0).starts_with("No desktop sessions found."));
}
