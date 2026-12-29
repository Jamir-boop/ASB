//! The Messages window without widgets: the numbers of a messages reply, the round table, the threads, the count strip, and the colors.

pub mod buckets;
pub mod center;
pub mod labels;
pub mod ledger;
pub mod round_table;
pub mod status_colors;
pub mod strip;
pub mod table;
pub mod thread_list;
pub mod threads;
pub mod window;

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::activity_text::{ACTIVITY_APPS, ACTIVITY_STATUS_LABELS, ACTIVITY_STATUSES};
use super::py;
use super::py::time::local_day;
use super::row::{BadReply, Row, RowRead};

pub const MESSAGE_SEATS: usize = 12;
const MESSAGE_ARRIVAL_MS: f64 = 120_000.0;
pub const MESSAGE_THREAD_LIMIT: usize = 60;
/// The start of the ID of the seat for the sessions of a machine that are not cards. The machine ID follows.
pub const UNKNOWN_SEAT: &str = "unknown:";

pub(super) fn needed<'a, T>(row: &'a Row, key: &str, read: impl FnOnce(&'a Value) -> Option<T>) -> Result<T, BadReply> {
    let value = row.get(key).ok_or_else(|| BadReply(format!("KeyError: {}", py::repr_text(key))))?;
    read(value).ok_or_else(|| BadReply(format!("TypeError: {}", py::repr_text(key))))
}

pub(super) fn needed_text(row: &Row, key: &str) -> Result<String, BadReply> {
    needed(row, key, Value::as_str).map(str::to_owned)
}

pub(super) fn needed_number(row: &Row, key: &str) -> Result<f64, BadReply> {
    needed(row, key, py::float_of)
}

/// The objects of a list. A missing or empty value is an empty list.
pub(super) fn objects(value: Option<&Value>) -> Result<impl Iterator<Item = &Row>, BadReply> {
    let items = match value {
        Some(Value::Array(items)) => items.as_slice(),
        Some(value) if py::truthy(value) => return Err(BadReply("TypeError: not a list".into())),
        _ => &[],
    };
    let objects: Option<Vec<&Row>> = items.iter().map(Value::as_object).collect();
    objects.map(Vec::into_iter).ok_or_else(|| BadReply("TypeError: not an object".into()))
}

/// The numbers of a list, for example the starts of the buckets.
pub(super) fn numbers(value: Option<&Value>) -> Result<Vec<f64>, BadReply> {
    let items = value.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let numbers: Option<Vec<f64>> = items.iter().map(py::float_of).collect();
    numbers.ok_or_else(|| BadReply("TypeError: not a number".into()))
}

/// The group of a message in the reply. The number of a variant is its index in the lists of the states.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Status {
    Accepted,
    /// The receiver sent no receipt.
    Written,
    Held,
    NotSent,
    #[default]
    Unknown,
}

impl Status {
    pub const ALL: [Self; 5] = [Self::Accepted, Self::Written, Self::Held, Self::NotSent, Self::Unknown];

    pub fn of(id: &str) -> Self {
        Self::ALL.into_iter().find(|status| status.id() == id).unwrap_or_default()
    }

    pub fn id(self) -> &'static str {
        ACTIVITY_STATUSES[self as usize]
    }

    pub fn label(self) -> &'static str {
        ACTIVITY_STATUS_LABELS[self as usize].1
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    pub id: String,
    pub name: String,
    pub state: String,
}

impl Machine {
    fn read(row: &Row) -> Result<Self, BadReply> {
        Ok(Self { id: needed_text(row, "machineId")?, name: row.text("name").into(), state: row.text("state").into() })
    }

    pub fn is_offline(&self) -> bool {
        self.state == "offline"
    }
}

/// A session, or all sessions of a machine that are not cards (`unknown:<machine>`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seat {
    pub id: String,
    pub title: String,
    pub app: String,
    pub machine_id: Option<String>,
    pub order: f64,
    /// The names of the sessions that are not cards, in the order of their messages
    pub labels: Vec<String>,
}

impl Seat {
    fn read(row: &Row) -> Result<Self, BadReply> {
        Ok(Self {
            id: needed_text(row, "id")?,
            title: row.text("title").into(),
            app: row.text("app").into(),
            machine_id: row.get("machineId").and_then(Value::as_str).map(str::to_owned),
            order: if row.contains_key("order") { needed_number(row, "order")? } else { 0.0 },
            labels: Vec::new(),
        })
    }
}

pub type Seats = HashMap<String, Seat>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub id: String,
    pub from: String,
    pub to: String,
    pub at_ms: f64,
    /// Python counts exactly with this time, also above 2^53.
    pub is_int_time: bool,
    pub status: Status,
    pub reason: String,
    pub from_label: String,
    pub to_label: String,
    /// Only a thread has the texts, and ASB does not have each one.
    pub text: Option<String>,
}

impl Message {
    fn read(row: &Row) -> Result<Self, BadReply> {
        Ok(Self {
            id: needed_text(row, "id")?,
            from: needed_text(row, "from")?,
            to: needed_text(row, "to")?,
            at_ms: needed_number(row, "atMs")?,
            is_int_time: row.get("atMs").is_some_and(py::is_int),
            status: Status::of(row.text("status")),
            reason: row.text("reason").into(),
            from_label: row.text("fromLabel").into(),
            to_label: row.text("toLabel").into(),
            text: row.get("text").and_then(Value::as_str).map(str::to_owned),
        })
    }

    /// The messages of a reply of a report or a thread
    pub fn read_all(reply: &Row) -> Result<Vec<Self>, BadReply> {
        objects(reply.get("messages"))?.map(Self::read).collect()
    }

    pub fn is_between(&self, a: &str, b: &str) -> bool {
        self.from == a && self.to == b || self.from == b && self.to == a
    }
}

/// `GET /api/activity/messages` (activity contract 2.1).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MessagesReply {
    pub now_ms: Option<f64>,
    pub machines: Vec<Machine>,
    pub seats: Vec<Seat>,
    pub messages: Vec<Message>,
    /// The bucket unit: `hour` or `day`
    pub unit: String,
    /// The start of each bucket
    pub starts: Vec<f64>,
}

impl MessagesReply {
    pub fn read(reply: &Row) -> Result<Self, BadReply> {
        let empty = Row::new();
        let buckets = reply.get("buckets").and_then(Value::as_object).unwrap_or(&empty);
        Ok(Self {
            now_ms: reply.millis("nowMs"),
            machines: objects(reply.get("machines"))?.map(Machine::read).collect::<Result<_, _>>()?,
            seats: objects(reply.get("seats"))?.map(Seat::read).collect::<Result<_, _>>()?,
            messages: Message::read_all(reply)?,
            unit: buckets.get("unit").and_then(Value::as_str).unwrap_or("hour").into(),
            starts: numbers(buckets.get("startsMs"))?,
        })
    }
}

/// The app of a seat, or an empty text for a seat of another app and for a missing seat.
pub fn message_app(seat: Option<&Seat>) -> &'static str {
    ACTIVITY_APPS.into_iter().find(|app| seat.is_some_and(|seat| seat.app == *app)).unwrap_or("")
}

/// Two sessions; the first one comes first on the circle.
pub type PairKey = (String, String);

/// The messages between two sessions, or of a session to itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Pair {
    pub key: PairKey,
    pub total: usize,
    /// From the first session to the second one, and back
    pub forward: usize,
    pub back: usize,
    pub not_sent: usize,
    pub not_sent_forward: usize,
    pub not_sent_back: usize,
    /// The count of each `Status`
    pub by_status: [usize; 5],
    pub last_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SeatCounts {
    pub sent: usize,
    pub received: usize,
}

/// The messages of one machine, or between two.
#[derive(Clone, Debug, PartialEq)]
pub struct MachineRow {
    pub ids: Vec<String>,
    pub label: String,
    pub count: usize,
}

/// The numbers of the window over a messages reply (activity contract 2.1 and 5).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MessagesView {
    pub busiest: Vec<Pair>,
    pub total: usize,
    /// The count of each `Status`
    pub by_status: [usize; 5],
    pub seats: Seats,
    pub machines: Vec<Machine>,
    /// The IDs of all seats in the order of the circle
    pub circle: Vec<String>,
    pub counts: HashMap<String, SeatCounts>,
    /// In the order of the first message
    pub pairs: Vec<Pair>,
    pub apps: Vec<&'static str>,
    /// The messages from an app (row) to an app (column)
    pub matrix: Vec<Vec<usize>>,
    pub app_pairs: usize,
    pub machine_rows: Vec<MachineRow>,
    /// The time of the newest message of each session
    pub activity: HashMap<String, f64>,
    /// The seats at the table, in the order of the circle
    pub seated: Vec<String>,
    /// The number of seats with a message
    pub active: usize,
    /// The six newest messages, the newest one first
    pub recent: Vec<Message>,
}

impl MessagesView {
    pub fn pair(&self, key: &PairKey) -> Option<&Pair> {
        self.pairs.iter().find(|pair| pair.key == *key)
    }

    /// The place on the circle; a session without a seat comes last.
    fn position(&self, id: &str) -> usize {
        self.circle.iter().position(|seat| seat == id).unwrap_or(self.circle.len())
    }

    /// The key of the pair of a message
    pub fn pair_key(&self, message: &Message) -> PairKey {
        let place = |id: &String| (self.position(id), id.clone());
        let (from, to) = (place(&message.from), place(&message.to));
        if from <= to { (from.1, to.1) } else { (to.1, from.1) }
    }
}

/// The index in a list of IDs, and the length of the list for another ID.
fn index_of<'a>(ids: impl Iterator<Item = &'a String>) -> impl Fn(&str) -> usize {
    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut count = 0;
    for id in ids {
        index.insert(id, count);
        count += 1;
    }
    move |id| index.get(id).copied().unwrap_or(count)
}

pub fn messages_view(reply: &MessagesReply, selected: &[String], limit: usize) -> MessagesView {
    let (records, machines) = (&reply.messages, &reply.machines);
    let machine_index = index_of(machines.iter().map(|machine| &machine.id));
    let mut seats = unique_seats(&reply.seats);
    seats.sort_by(|a, b| {
        let machine = |seat: &Seat| seat.machine_id.as_deref().map_or(machines.len(), &machine_index);
        machine(a).cmp(&machine(b)).then(a.order.total_cmp(&b.order))
    });
    let circle: Vec<String> = seats.iter().map(|seat| seat.id.clone()).collect();
    let position = index_of(circle.iter());
    for seat in seats.iter_mut().filter(|seat| seat.id.starts_with(UNKNOWN_SEAT)) {
        seat.labels = unlisted_labels(records, &seat.id);
        seat.title = unlisted_name(&seat.labels);
    }
    let seats: Seats = seats.into_iter().map(|seat| (seat.id.clone(), seat)).collect();

    let app = |id: &str| message_app(seats.get(id));
    let mut apps = ACTIVITY_APPS.to_vec();
    if records.iter().any(|record| app(&record.from).is_empty() || app(&record.to).is_empty()) {
        apps.push("");
    }
    let app_index = |id: &str| {
        let app = app(id);
        apps.iter().position(|item| *item == app).unwrap_or(0)
    };
    let mut matrix = vec![vec![0; apps.len()]; apps.len()];
    let mut by_status = [0; 5];
    let mut counts: HashMap<String, SeatCounts> = circle.iter().map(|id| (id.clone(), SeatCounts::default())).collect();
    let mut activity: HashMap<String, f64> = HashMap::new();
    let mut pairs: Vec<Pair> = Vec::new();
    let mut pair_index: HashMap<(&str, &str), usize> = HashMap::new();
    let mut machine_counts: Vec<(Vec<String>, usize)> = Vec::new();
    for record in records {
        let (source, target) = (record.from.as_str(), record.to.as_str());
        by_status[record.status as usize] += 1;
        counts.entry(source.into()).or_default().sent += 1;
        counts.entry(target.into()).or_default().received += 1;
        let forward = (position(source), source) <= (position(target), target);
        let key = if forward { (source, target) } else { (target, source) };
        let index = *pair_index.entry(key).or_insert(pairs.len());
        if index == pairs.len() {
            pairs.push(Pair::new(key, record.at_ms));
        }
        pairs[index].add(record, forward);
        matrix[app_index(source)][app_index(target)] += 1;
        let machine = |id: &str| seats.get(id)?.machine_id.clone();
        if let (Some(from), Some(to)) = (machine(source), machine(target)) {
            let mut ids = vec![from, to];
            ids.sort_by(|a, b| (machine_index(a), a).cmp(&(machine_index(b), b)));
            ids.dedup();
            match machine_counts.iter_mut().find(|(known, _)| *known == ids) {
                Some((_, count)) => *count += 1,
                None => machine_counts.push((ids, 1)),
            }
        }
        for id in [source, target] {
            // The session has no activity at a time so far away that a float has no place for 1 ms less.
            let is_newer = match activity.get(id) {
                Some(newest) => *newest < record.at_ms,
                None => record.is_int_time || record.at_ms - 1.0 < record.at_ms,
            };
            if is_newer {
                activity.insert(id.into(), record.at_ms);
            }
        }
    }
    // The rows between two machines come first.
    machine_counts
        .sort_by_cached_key(|(ids, _)| (ids.len() != 2, ids.iter().map(|id| machine_index(id)).collect::<Vec<_>>()));
    let machine_name = |id: &String| {
        machines.iter().rfind(|machine| machine.id == *id).map_or_else(|| id.clone(), |machine| machine.name.clone())
    };
    let machine_rows = machine_counts
        .into_iter()
        .map(|(ids, count)| {
            let label = ids.iter().map(machine_name).collect::<Vec<_>>().join(" ⇄ ");
            MachineRow { ids, label, count }
        })
        .collect();

    let mut busiest: Vec<Pair> = pairs.iter().filter(|pair| pair.key.0 != pair.key.1).cloned().collect();
    // Then the pair with the newer newest message, then the order of the circle.
    busiest.sort_by(|left, right| {
        let place = |pair: &Pair| (position(&pair.key.0), position(&pair.key.1));
        (right.total.cmp(&left.total))
            .then(right.last_ms.total_cmp(&left.last_ms))
            .then_with(|| place(left).cmp(&place(right)))
    });
    busiest.truncate(5);
    let mut recent: Vec<&Message> = records.iter().collect();
    recent.sort_by(|a, b| a.at_ms.total_cmp(&b.at_ms));
    MessagesView {
        busiest,
        total: records.len(),
        by_status,
        machines: machines.clone(),
        pairs,
        app_pairs: matrix.iter().flatten().filter(|count| **count > 0).count(),
        apps,
        matrix,
        machine_rows,
        seated: seated(&circle, &activity, selected, limit),
        active: circle.iter().filter(|id| activity.contains_key(*id)).count(),
        recent: recent.into_iter().rev().take(6).cloned().collect(),
        seats,
        circle: circle.clone(),
        counts,
        activity,
    }
}

impl Pair {
    fn new((a, b): (&str, &str), last_ms: f64) -> Self {
        Self {
            key: (a.into(), b.into()),
            total: 0,
            forward: 0,
            back: 0,
            not_sent: 0,
            not_sent_forward: 0,
            not_sent_back: 0,
            by_status: [0; 5],
            last_ms,
        }
    }

    fn add(&mut self, record: &Message, forward: bool) {
        self.total += 1;
        self.by_status[record.status as usize] += 1;
        self.last_ms = self.last_ms.max(record.at_ms);
        *(if forward { &mut self.forward } else { &mut self.back }) += 1;
        if record.status == Status::NotSent {
            self.not_sent += 1;
            *(if forward { &mut self.not_sent_forward } else { &mut self.not_sent_back }) += 1;
        }
    }
}

/// One seat for each ID: the place of the first one, and the data of the last one.
fn unique_seats(seats: &[Seat]) -> Vec<Seat> {
    let mut places: HashMap<&str, usize> = HashMap::new();
    let mut unique: Vec<Seat> = Vec::with_capacity(seats.len());
    for seat in seats {
        let place = *places.entry(&seat.id).or_insert(unique.len());
        if place == unique.len() {
            unique.push(seat.clone());
        } else {
            unique[place] = seat.clone();
        }
    }
    unique
}

/// The different names of an unlisted seat in its messages
fn unlisted_labels(records: &[Message], id: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let ends = records.iter().flat_map(|record| [(&record.from, &record.from_label), (&record.to, &record.to_label)]);
    let labels = ends.filter(|(end, label)| *end == id && !label.is_empty()).map(|(_, label)| label);
    labels.filter(|label| seen.insert(*label)).cloned().collect()
}

/// The selected sessions plus the most recent others, up to the limit, in the order of the circle; ties go by that order too.
fn seated(circle: &[String], activity: &HashMap<String, f64>, selected: &[String], limit: usize) -> Vec<String> {
    let active: Vec<&String> = circle.iter().filter(|id| activity.contains_key(*id)).collect();
    let (keep, mut others): (Vec<&String>, Vec<&String>) = active.iter().partition(|id| selected.contains(id));
    others.sort_by(|a, b| activity[*b].total_cmp(&activity[*a]));
    others.truncate(limit.saturating_sub(keep.len()));
    active.into_iter().filter(|id| keep.contains(id) || others.contains(id)).cloned().collect()
}

/// The name of a seat of sessions that are not cards: its one label, the count of its labels, or Unlisted sessions.
pub fn unlisted_name(labels: &[String]) -> String {
    match labels {
        [] => "Unlisted sessions".into(),
        [label] => label.clone(),
        _ => format!("{} unlisted sessions", labels.len()),
    }
}

/// The labels of a seat of several unlisted sessions: at most 5, then ….
pub fn unlisted_tip(labels: &[String]) -> String {
    let more = (labels.len() > 5).then_some("…");
    labels.iter().take(5).map(String::as_str).chain(more).collect::<Vec<_>>().join(", ")
}

/// What the window shows of a messages reply: a refresh with the same key changes nothing. The day of `nowMs` names the day lines; the report
/// time of a machine shows nowhere in this window.
#[derive(Debug, PartialEq)]
pub struct ReplyKey<'a> {
    period: Option<&'a Value>,
    day: i64,
    machines: Vec<[Option<&'a Value>; 3]>,
    rest: [Option<&'a Value>; 3],
}

/// An error for an impossible `nowMs`.
pub fn message_reply_key(reply: &Row) -> Result<ReplyKey<'_>, BadReply> {
    let machines = reply.get("machines").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    Ok(ReplyKey {
        period: reply.get("period"),
        day: local_day(reply.millis("nowMs").unwrap_or(0.0))?,
        machines: machines
            .iter()
            .map(|machine| ["machineId", "name", "state"].map(|key| machine.get(key).filter(|value| !value.is_null())))
            .collect(),
        rest: ["seats", "messages", "truncated"].map(|key| reply.get(key)),
    })
}

/// The messages of `reply` that `previous` did not have and that are at most 120 s old; none for the first reply.
pub fn message_arrivals<'a>(previous: Option<&MessagesReply>, reply: &'a MessagesReply) -> Vec<&'a Message> {
    let Some(previous) = previous else { return Vec::new() };
    let seen: HashSet<&str> = previous.messages.iter().map(|record| record.id.as_str()).collect();
    let since = reply.now_ms.unwrap_or(0.0) - MESSAGE_ARRIVAL_MS;
    reply.messages.iter().filter(|record| !seen.contains(record.id.as_str()) && record.at_ms >= since).collect()
}
