//! The message list of a thread without widgets: what it shows, which blocks it builds first, and where it scrolls.

use super::buckets::message_bucket_name;
use super::threads::{End, Thread, message_block, message_end_title, message_status_label};
use super::window::{MESSAGE_THREAD_MAX, Place};
use super::{Message, MessagesReply, MessagesView, PairKey, Status, UNKNOWN_SEAT};
use crate::logic::activity_text::{day_line, format_count};
use crate::logic::py;
use crate::logic::row::{BadReply, Row};
use crate::logic::thread_blocks::{BuiltBlocks, fill_thread};

/// All that a list shows. A reply with the same look changes no widget.
#[derive(Debug, Default, PartialEq)]
pub struct Look {
    /// The messages of the thread, also the ones that the reply leaves out
    pub total: i64,
    pub blocks: Vec<Block>,
}

#[derive(Debug, PartialEq)]
pub struct Block {
    pub id: String,
    pub is_left: bool,
    /// The names over the text
    pub who: String,
    /// The index of the machine of the sender, for the background
    pub machine: usize,
    /// `Yesterday`
    pub day: String,
    pub status: Status,
    pub label: String,
    pub text: Option<String>,
}

pub fn thread_look(
    thread: &Thread,
    reply: &Row,
    view: &MessagesView,
    now_ms: f64,
) -> Result<(Look, Vec<Message>), BadReply> {
    let messages = Message::read_all(reply)?;
    let blocks = messages.iter().map(|message| {
        let (is_left, who) = message_block(thread, message, &view.seats);
        let sender = view.seats.get(&message.from).and_then(|seat| seat.machine_id.as_ref());
        Ok(Block {
            id: message.id.clone(),
            is_left,
            who,
            machine: view.machines.iter().rposition(|machine| Some(&machine.id) == sender).unwrap_or(0),
            day: day_line(message.at_ms, now_ms)?,
            status: message.status,
            label: message_status_label(message, &view.seats, &view.machines),
            text: message.text.clone(),
        })
    });
    let blocks = blocks.collect::<Result<_, BadReply>>()?;
    let total = reply.get("total").and_then(py::float_of).unwrap_or_default() as i64;
    Ok((Look { total, blocks }, messages))
}

/// The place of a message in the grid of the list
pub struct Entry {
    pub row: i32,
    /// The day line over it
    pub day: Option<String>,
    /// The message before it has the same two ends: it gets no names, and stands nearer.
    pub is_run: bool,
}

pub fn entries(thread: &Thread, look: &Look, messages: &[Message]) -> Vec<Entry> {
    // The head of a day thread has the day already.
    let has_days = !matches!(thread, Thread::Time(start, end) if end - start != 3_600_000.0);
    // The first row holds the button or the caption for the older messages.
    let mut row = i32::from(look.total > messages.len() as i64);
    let mut previous: Option<(&Block, &Message)> = None;
    let mut entries = Vec::with_capacity(messages.len());
    for (block, message) in look.blocks.iter().zip(messages) {
        let is_new_day = has_days && previous.is_none_or(|(block_before, _)| block_before.day != block.day);
        let has_same_ends = previous.is_some_and(|(_, before)| before.from == message.from && before.to == message.to);
        row += i32::from(is_new_day);
        entries.push(Entry { row, day: is_new_day.then(|| block.day.clone()), is_run: has_same_ends && !is_new_day });
        row += 1;
        previous = Some((block, message));
    }
    entries
}

/// The first row of a list that is not whole
pub enum More {
    /// At the limit of the engine: a button that opens the hour or the day of the first message
    Bucket { index: usize, text: String, tip: String },
    /// `Newest 60 of 1,200`, and if `Show older` can ask for more
    Caption { text: String, has_older: bool },
}

pub fn more(
    thread: &Thread,
    look: &Look,
    messages: &[Message],
    reply: &MessagesReply,
    now_ms: f64,
) -> Result<Option<More>, BadReply> {
    let shown = messages.len();
    if look.total <= shown as i64 {
        return Ok(None);
    }
    if let (Thread::All, Some(first), true) = (thread, messages.first(), shown >= MESSAGE_THREAD_MAX) {
        let index = reply.starts.partition_point(|start| *start <= first.at_ms).saturating_sub(1);
        let start = reply.starts.get(index).copied().unwrap_or(first.at_ms);
        let name = message_bucket_name(start, &reply.unit, now_ms)?;
        let (text, tip) = (format!("Older messages: {name}"), format!("Read the messages of {name}"));
        return Ok(Some(More::Bucket { index, text, tip }));
    }
    let text = format!("Newest {shown} of {}", format_count(look.total));
    Ok(Some(More::Caption { text, has_older: shown < MESSAGE_THREAD_MAX }))
}

/// The pair of a message in a list of many pairs, and the tooltip of its link
pub fn route_link(view: &MessagesView, message: &Message) -> (PairKey, String) {
    let pair = view.pair_key(message);
    let name = |id: &str| {
        let end = if id == message.from { End::From } else { End::To };
        let title = message_end_title(message, end, &view.seats);
        let seat_machine = view.seats.get(id).and_then(|seat| seat.machine_id.as_deref());
        // The ID of an unlisted session has its machine.
        let machine_id = seat_machine.filter(|id| !id.is_empty()).or_else(|| id.strip_prefix(UNKNOWN_SEAT));
        let machine = view.machines.iter().find(|machine| Some(machine.id.as_str()) == machine_id);
        match machine.map(|machine| machine.name.as_str()).filter(|name| !name.is_empty()) {
            Some(machine) => format!("{title} ({machine})"),
            None => title,
        }
    };
    let tip = format!("Open {} ⇄ {}", name(&pair.0), name(&pair.1));
    (pair, tip)
}

/// The view of the list, in px
#[derive(Clone, Copy)]
pub struct View {
    pub width: i32,
    pub height: f64,
}

/// The blocks that the first frame builds: only what fills the view, so a long thread opens at once.
#[derive(Debug, PartialEq)]
pub struct FirstFrame {
    /// The block that the others go around
    pub middle: usize,
    /// The list scrolls to the middle block.
    pub is_target: bool,
    /// The top of the middle block in the view of the reader
    pub kept: Option<f64>,
}

impl FirstFrame {
    /// `None` for a list with no message
    pub fn plan(messages: &[Message], target: Option<&str>, place: Option<&Place>) -> Option<Self> {
        let last = messages.len().checked_sub(1)?;
        if let Some(middle) = messages.iter().position(|message| Some(&*message.id) == target) {
            return Some(Self { middle, is_target: true, kept: None });
        }
        let last_with = |id: &String| messages.iter().rposition(|message| message.id == *id);
        if let Some(place) = place
            && let Some(middle) = place.ids.iter().find_map(last_with)
        {
            return Some(Self { middle, is_target: false, kept: Some(place.y) });
        }
        Some(Self { middle: last, is_target: false, kept: None })
    }

    /// `add` builds a block at an index, over or under the ones that are there, and gives its height for a width. With the width 0 it does not
    /// measure. Without `view`, all blocks come now.
    pub fn build(
        &self,
        built: &BuiltBlocks,
        count: usize,
        view: Option<View>,
        mut add: impl FnMut(usize, bool, i32) -> f64,
    ) {
        let middle = self.middle;
        built.set((middle, middle + 1));
        let width = view.map_or(0, |view| view.width);
        let filled = add(middle, true, width);
        let mut fill = |is_up, height| fill_thread(built, count, is_up, height, |index| add(index, is_up, width));
        let Some(View { height, .. }) = view else {
            fill(true, f64::INFINITY);
            fill(false, f64::INFINITY);
            return;
        };
        if let Some(y) = self.kept {
            fill(false, height - y - filled);
            fill(true, y);
        } else if self.is_target {
            // Near the end the list cannot scroll the target to the middle: it needs all blocks under it for its place.
            fill(false, if count - middle <= 12 { f64::INFINITY } else { height / 2.0 });
            fill(true, height / 2.0);
        } else {
            fill(true, height - filled);
        }
    }
}

/// Builds the next blocks of about 2,000 characters: first the newer ones, then the older ones.
pub fn idle_step(built: &BuiltBlocks, messages: &[Message], mut add: impl FnMut(usize, bool)) {
    let mut size = 0;
    while size < 2000 {
        let (start, end) = built.get();
        let (index, is_up) = if end < messages.len() {
            built.set((start, end + 1));
            (end, false)
        } else if start > 0 {
            built.set((start - 1, end));
            (start - 1, true)
        } else {
            break;
        };
        add(index, is_up);
        size += 300 + messages[index].text.as_deref().map_or(0, py::char_len);
    }
}

/// The scroll that shows the chosen pins with 26 px around them. `offset` is the top of the table in the page.
pub fn pin_goal(places: &[f64], offset: f64, value: f64, page: f64) -> Option<f64> {
    let top = offset + places.iter().copied().reduce(f64::min)? - 26.0;
    let bottom = offset + places.iter().copied().reduce(f64::max)? + 26.0;
    Some(if top < value {
        top
    } else if bottom > value + page {
        top.min(bottom - page)
    } else {
        value
    })
}

/// If the stacked page must move to its goal in this frame, and if it must look again in the next one. `limit` is the largest scroll.
pub fn page_step(frame: usize, goal: f64, value: f64, limit: f64) -> (bool, bool) {
    let is_away = (value - goal.min(limit)).abs() > 0.5;
    let can_change = is_away || goal > limit + 0.5 || frame < 3;
    (is_away, can_change && frame < 30)
}
