//! The count strip without widgets: the cursor, its texts, and the name row.

use asb_board::logic::messages::MessagesReply;
use asb_board::logic::messages::strip::{RowText, StripAction, StripKey, StripSize, StripState};
use serde_json::{Value, json};

const DAY: i64 = 86_400_000;
/// Noon in UTC, so that most time zones have the same day
const FIRST_DAY: i64 = 1_792_670_400_000;
const SIZE: StripSize = StripSize { width: 106, text_scale: 1.0, factor: 1 };

/// Three days with 2 messages (1 not sent), no message, and 1 message
fn strip() -> StripState {
    let message = |day: i64, status: &str| json!({ "id": "m", "from": "a", "to": "b", "atMs": FIRST_DAY + day * DAY, "status": status });
    let messages: Vec<Value> = vec![message(0, "accepted"), message(0, "not-sent"), message(2, "accepted")];
    let starts = [0, 1, 2].map(|day| FIRST_DAY + day * DAY);
    let buckets = json!({ "unit": "day", "startsMs": starts });
    let reply = json!({ "nowMs": FIRST_DAY + 4 * DAY, "messages": messages, "buckets": buckets });
    let mut state = StripState::default();
    state.set_scale(SIZE.text_scale);
    state.update(&MessagesReply::read(reply.as_object().unwrap()).unwrap()).unwrap();
    state
}

#[test]
fn the_keys_move_the_cursor_and_open_a_day_with_messages() {
    let mut state = strip();
    assert_eq!(StripState::default().key(StripKey::Next), StripAction::Unused);
    assert_eq!(state.key(StripKey::Open), StripAction::Unused);
    assert_eq!(state.key(StripKey::Previous), StripAction::Move(2));
    for (hover, key, action) in [
        (0, StripKey::Previous, StripAction::Move(0)),
        (0, StripKey::Next, StripAction::Move(1)),
        (1, StripKey::Last, StripAction::Move(2)),
        (2, StripKey::Next, StripAction::Move(2)),
        (2, StripKey::First, StripAction::Move(0)),
        (0, StripKey::Open, StripAction::Open(0)),
        (1, StripKey::Open, StripAction::Nothing),
    ] {
        state.hover = Some(hover);
        assert_eq!(state.key(key), action, "{hover} {key:?}");
    }
    // The open day opens nothing again.
    (state.open, state.hover) = (Some(0), Some(0));
    assert_eq!(state.key(StripKey::Open), StripAction::Nothing);
}

#[test]
fn the_cursor_says_its_day_and_how_to_read_its_messages() {
    let mut state = strip();
    // The days stand at 3, 53, and 103 px.
    assert_eq!([0.0, 28.0, 28.1, 106.0].map(|x| state.bucket_at(x, SIZE)), [Some(0), Some(0), Some(1), Some(2)]);
    assert_eq!(state.tooltip().unwrap(), None);
    state.hover = Some(0);
    let tip = "Oct 22: 2 messages, 1 not sent";
    assert_eq!(state.tooltip().unwrap().unwrap(), format!("{tip}\nClick to read these messages"));
    state.is_keyboard = true;
    assert_eq!(state.tooltip().unwrap().unwrap(), format!("{tip}\nPress Enter to read these messages"));
    assert_eq!(state.description(0).unwrap(), format!("{tip}. Press Enter to read these messages"));
    assert_eq!(state.description(1).unwrap(), "Oct 23: 0 messages");
}

#[derive(Clone, Debug)]
struct Text(String);

impl RowText for Text {
    fn width(&self) -> i32 {
        self.0.chars().count() as i32 * 5
    }

    fn height(&self) -> i32 {
        0
    }

    fn cut(&self, _: i32) {}
}

#[test]
fn the_name_row_has_the_first_and_the_last_day_and_a_caption_when_it_fits() {
    let (state, make) = (strip(), |text: &str| Text(text.into()));
    let wide = StripSize { width: 400, ..SIZE };
    let row = state.names(wide, make).unwrap();
    let ends: Vec<_> = row.ends.iter().map(|(text, x)| (text.0.as_str(), *x)).collect();
    assert_eq!(ends, [("Oct 22", 0.0), ("Oct 24", 370.0)]);
    assert_eq!((row.caption[0].0.0.as_str(), row.caption.len(), row.dot_x.is_some()), ("per day", 3, true));
    // The part with the not-sent dot goes first, and then the caption.
    let row = state.names(StripSize { width: 140, ..SIZE }, make).unwrap();
    assert_eq!((row.caption.len(), row.dot_x), (1, None));
    assert!(state.names(SIZE, make).unwrap().caption.is_empty());
    // The text of the cursor takes the place of the names when it needs it.
    assert_eq!(state.hover_names(0, wide, make).unwrap().ends.len(), 2);
    assert!(state.hover_names(0, SIZE, make).unwrap().ends.is_empty());
}
