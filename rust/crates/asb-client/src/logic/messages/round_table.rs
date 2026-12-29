//! Pure rules of the Messages round table without widgets.

use std::collections::{HashMap, HashSet};

use super::buckets::message_time_name;
use super::labels::{PinTexts, SeatLabel, pin_circles, seat_label_text};
use super::table::{
    Chord, Circle, MachineArc, PIN_RADIUS, Rect, TableGeometry, segment_inside, status_chord_width, table_geometry,
};
use super::threads::Thread;
use super::{Machine, Message, MessagesView, Pair, PairKey, SeatCounts, Seats, Status, unlisted_tip};
use crate::logic::activity_text::{activity_app_label, format_count, machine_state_text};
use crate::logic::curve::{Point, curve_distance, curve_point, ease_bars, hypot, sum};
use crate::logic::py;
use crate::logic::row::BadReply;

pub const MESSAGE_FLIGHT_LIMIT: usize = 6;
pub const UNLISTED_TITLE: &str = "Unlisted sessions";

/// The candidate texts of a seat pin: whole name (one line, optional two lines), usual cuts, and late cuts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeatTexts {
    pub names: Vec<String>,
    pub whole: usize,
    pub late: usize,
}

/// Builds the ordered unique label text candidates of a seat title.
pub fn seat_label_texts(title: &str) -> SeatTexts {
    let chars: Vec<char> = title.chars().collect();
    let len = chars.len();
    let mut names = vec![seat_label_text(title)];
    let split = chars
        .iter()
        .enumerate()
        .filter(|&(index, ch)| index + 1 < len && matches!(ch, '-' | '_' | '.' | ' '))
        .map(|(index, _)| index + 1)
        .next_back()
        .unwrap_or(0);
    if split > 0 {
        let head: String = chars[..split].iter().collect();
        let tail: String = chars[split..].iter().collect();
        let has_non_sep = !head.trim_matches(['-', '_', '.', ' ']).is_empty();
        if has_non_sep && (4..=24).contains(&split) && (4..=24).contains(&(len - split)) {
            names.push(format!("{head}\n{tail}"));
        }
    }
    let whole = names.len();
    let mut cuts = Vec::new();
    for length in [10usize, 7] {
        if len > length {
            let prefix: String = chars[..length].iter().collect();
            let trimmed = prefix.trim_end_matches(['-', '_', '.', ' ']);
            let cut = format!("{trimmed}…");
            if py::char_len(&cut) < len {
                cuts.push(cut);
            }
        }
    }
    let mut unique: Vec<String> = Vec::new();
    for text in names {
        if !unique.contains(&text) {
            unique.push(text);
        }
    }
    for cut in &cuts {
        if py::char_len(cut) + 3 <= len && !unique.contains(cut) {
            unique.push(cut.clone());
        }
    }
    let late = unique.len();
    for cut in cuts {
        if py::char_len(&cut) + 3 > len && !unique.contains(&cut) {
            unique.push(cut);
        }
    }
    SeatTexts { names: unique, whole, late }
}

pub fn seat_title<'a>(view: &'a MessagesView, seat_id: &str) -> &'a str {
    view.seats.get(seat_id).map(|seat| seat.title.as_str()).filter(|title| !title.is_empty()).unwrap_or(UNLISTED_TITLE)
}

pub fn seat_tip(title: &str, labels: &[String]) -> String {
    if labels.len() > 1 { format!("{title}\n{}", unlisted_tip(labels)) } else { title.into() }
}

pub fn seat_base_accessible_label(title: &str, app: &str, machine_name: &str, counts: SeatCounts) -> String {
    format!(
        "{title}, {}, {machine_name}: {} outgoing, {} incoming",
        activity_app_label(app),
        counts.sent,
        counts.received
    )
}

pub fn seat_accessible_label(base: &str, index: usize, total: usize) -> String {
    format!("{base}, seat {} of {total}", index + 1)
}

/// Tooltip of a seat pin: hidden when it shows label text 0 with no open thread and no unlisted-labels list.
pub fn pin_tooltip<'a>(shown: bool, text_index: usize, has_thread: bool, title: &str, tip: &'a str) -> Option<&'a str> {
    let whole = shown && text_index == 0 && !has_thread && tip == title;
    (!whole).then_some(tip)
}

/// The seated pairs with two different endpoints, in the order of `view.pairs`.
pub fn seated_chord_keys(view: &MessagesView, seated: &[String]) -> Vec<PairKey> {
    let placed: HashSet<&str> = seated.iter().map(String::as_str).collect();
    view.pairs
        .iter()
        .filter(|pair| {
            pair.key.0 != pair.key.1 && placed.contains(pair.key.0.as_str()) && placed.contains(pair.key.1.as_str())
        })
        .map(|pair| pair.key.clone())
        .collect()
}

/// Message counts of each seated chord for an open status or time thread; `None` otherwise.
pub fn thread_counts(
    thread: Option<&Thread>,
    view: &MessagesView,
    records: &[Message],
    chord_keys: &[PairKey],
) -> Option<HashMap<PairKey, usize>> {
    match thread? {
        Thread::Status(status) => Some(
            chord_keys
                .iter()
                .map(|key| {
                    let count = view.pair(key).map_or(0, |pair| pair.by_status[*status as usize]);
                    (key.clone(), count)
                })
                .collect(),
        ),
        Thread::Time(start, end) => {
            let mut unordered: HashMap<(&str, &str), &PairKey> = HashMap::with_capacity(chord_keys.len());
            let mut counts: HashMap<PairKey, usize> = HashMap::with_capacity(chord_keys.len());
            for key in chord_keys {
                let norm =
                    if key.0 <= key.1 { (key.0.as_str(), key.1.as_str()) } else { (key.1.as_str(), key.0.as_str()) };
                unordered.insert(norm, key);
                counts.insert(key.clone(), 0);
            }
            for record in records {
                let norm = if record.from <= record.to {
                    (record.from.as_str(), record.to.as_str())
                } else {
                    (record.to.as_str(), record.from.as_str())
                };
                if let Some(&key) = unordered.get(&norm)
                    && *start <= record.at_ms
                    && record.at_ms < *end
                    && let Some(slot) = counts.get_mut(key)
                {
                    *slot += 1;
                }
            }
            Some(counts)
        }
        _ => None,
    }
}

/// The name of an open status or time thread in the key and chord tooltips.
pub fn thread_label(thread: &Thread, weekday: bool) -> Result<String, BadReply> {
    match thread {
        Thread::Status(status) => Ok(status.label().into()),
        Thread::Time(start, end) => message_time_name((*start, *end), None, weekday),
        _ => Ok(String::new()),
    }
}

pub fn chord_accessible_name(view: &MessagesView, pair: &Pair) -> String {
    let plural = if pair.total == 1 { "" } else { "s" };
    format!(
        "{} and {}: {} message{plural}",
        seat_title(view, &pair.key.0),
        seat_title(view, &pair.key.1),
        format_count(pair.total as i64)
    )
}

pub fn chord_tooltip(
    view: &MessagesView,
    pair: &Pair,
    thread: Option<&Thread>,
    lit_count: Option<usize>,
) -> Result<String, BadReply> {
    let a = seat_title(view, &pair.key.0);
    let b = seat_title(view, &pair.key.1);
    let mut tip =
        format!("{a} → {b}: {}\n{b} → {a}: {}", format_count(pair.forward as i64), format_count(pair.back as i64));
    if pair.not_sent > 0 && !matches!(thread, Some(Thread::Status(_))) {
        tip.push_str(&format!("\nNot sent: {}", format_count(pair.not_sent as i64)));
    }
    if let (Some(count), Some(thread)) = (lit_count.filter(|&count| count > 0), thread) {
        tip.push_str(&format!("\n{}: {}", thread_label(thread, true)?, format_count(count as i64)));
    }
    Ok(tip)
}

pub fn chord_focus_label(
    plain_name: &str,
    chord_key: &PairKey,
    chord_from: Option<&str>,
    seat_chords: &[PairKey],
) -> String {
    if let Some(seat) = chord_from
        && (chord_key.0 == seat || chord_key.1 == seat)
        && let Some(index) = seat_chords.iter().position(|key| key == chord_key)
    {
        return format!("{plain_name}, line {} of {}", index + 1, seat_chords.len());
    }
    plain_name.into()
}

/// Allocation box of a chord proxy: `(x, y, width, height)` with 7 px padding around its curve.
pub fn chord_proxy_bounds(chord: &Chord) -> (i32, i32, i32, i32) {
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &(x, y) in &chord.table.points {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    if !min_x.is_finite() {
        return (0, 0, 0, 0);
    }
    let ox = (min_x - 7.0).floor() as i32;
    let oy = (min_y - 7.0).floor() as i32;
    let w = (max_x - min_x + 15.0).ceil() as i32;
    let h = (max_y - min_y + 15.0).ceil() as i32;
    (ox, oy, w, h)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRole {
    Text,
    Dim,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MachineLabelItem {
    pub text: String,
    pub size_px: f64,
    pub semibold: bool,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub role: TextRole,
    pub cos: f64,
    pub sin: f64,
}

/// Machine names and states outside the band.
pub fn machine_labels(
    geometry: &TableGeometry,
    machines: &[Machine],
    arcs: &[(String, MachineArc)],
    scale: f64,
    clamp: bool,
    measure: &mut dyn FnMut(&str, f64, bool) -> (f64, f64),
) -> Vec<(String, [MachineLabelItem; 2])> {
    let mut out = Vec::new();
    for machine in machines {
        let Some((_, arc)) = arcs.iter().rfind(|(id, _)| *id == machine.id) else {
            continue;
        };
        let (x, y) = geometry.point(geometry.outer + 26.0, arc.middle);
        let radians = arc.middle.to_radians();
        let (cos, sin) = (radians.cos(), radians.sin());
        let dy = if sin < -0.25 {
            -8.0 * scale
        } else if sin > 0.25 {
            8.0 * scale
        } else {
            0.0
        };
        let make = |text: &str,
                    size: f64,
                    semibold: bool,
                    offset: f64,
                    role: TextRole,
                    measure: &mut dyn FnMut(&str, f64, bool) -> (f64, f64)| {
            let (w, h) = measure(text, size * scale, semibold);
            let mut left = if cos > 0.25 {
                x
            } else if cos < -0.25 {
                x - w
            } else {
                x - w / 2.0
            };
            let mut top = y + dy + offset * scale - h / 2.0;
            if clamp {
                left = 12.0_f64.max(left.min(geometry.width - 12.0 - w));
                top = 12.0_f64.max(top.min(geometry.height - 12.0 - h));
            }
            MachineLabelItem {
                text: text.into(),
                size_px: size * scale,
                semibold,
                x: left,
                y: top,
                w,
                h,
                role,
                cos,
                sin,
            }
        };
        let name = make(&machine.name, 13.0, true, -7.0, TextRole::Text, measure);
        let state = make(machine_state_text(&machine.state), 11.0, false, 9.0, TextRole::Dim, measure);
        out.push((machine.id.clone(), [name, state]));
    }
    out
}

/// How much smaller the ring radius must be so each machine label stays 12 px or more inside the table.
pub fn label_overflow(geometry: &TableGeometry, items: &[(String, [MachineLabelItem; 2])]) -> f64 {
    let (width, height) = (geometry.width, geometry.height);
    let mut need = 0.0_f64;
    for (_, entries) in items {
        for item in entries {
            for (over, part) in [
                (12.0 - item.x, item.cos.abs()),
                (item.x + item.w - (width - 12.0), item.cos.abs()),
                (12.0 - item.y, item.sin.abs()),
                (item.y + item.h - (height - 12.0), item.sin.abs()),
            ] {
                if over > 0.0 && part >= 0.25 {
                    need = need.max(over / part);
                }
            }
        }
    }
    need
}

/// Runs up to 4 shrink attempts of `table_geometry` so machine labels fit within 12 px of the edges.
#[allow(clippy::too_many_arguments)]
pub fn layout_geometry_with_overflow(
    width: f64,
    height: f64,
    narrow: bool,
    reader_extra: f64,
    seated: &[String],
    seats: &Seats,
    machines: &[Machine],
    scale: f64,
    measure: &mut dyn FnMut(&str, f64, bool) -> (f64, f64),
) -> TableGeometry {
    let square = if narrow { height - reader_extra } else { height };
    let mut shrink = 0.0;
    let mut geometry = TableGeometry::default();
    for _ in 0..4 {
        geometry = table_geometry((width, square), seated, seats, machines, shrink, scale);
        geometry.key_height = height;
        let items = machine_labels(&geometry, machines, &geometry.machines, scale, false, measure);
        let need = label_overflow(&geometry, &items);
        if need <= 0.5 {
            break;
        }
        shrink += need;
    }
    geometry
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyGroup {
    pub x: f64,
    pub width: f64,
    pub text: String,
    pub tx: f64,
    pub h: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyItemKind {
    Scale,
    Chords,
    Bad,
    Mixed,
    Offline,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyItem {
    pub kind: KeyItemKind,
    pub x: f64,
    pub text: String,
    pub tx: f64,
    pub w: f64,
    pub h: f64,
    pub groups: Vec<KeyGroup>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyPlan {
    pub items: Vec<KeyItem>,
    pub bounds: Rect,
    pub middle: f64,
    pub shown: bool,
    pub widths: (f64, f64),
    pub accent: bool,
    pub description: Option<String>,
}

/// Plans the key line at the bottom left of the table.
#[allow(clippy::too_many_arguments)]
pub fn layout_key(
    geometry: &TableGeometry,
    view: &MessagesView,
    chords: &[Chord],
    chord_keys: &[PairKey],
    thread: Option<&Thread>,
    lit_counts: Option<&HashMap<PairKey, usize>>,
    machine_offline: &HashMap<String, bool>,
    machine_items: &[(String, [MachineLabelItem; 2])],
    scale: f64,
    measure: &mut dyn FnMut(&str, f64) -> (f64, f64),
) -> Result<Option<KeyPlan>, BadReply> {
    if chords.is_empty() {
        return Ok(None);
    }
    let status =
        lit_counts.is_some_and(|lit| matches!(thread, Some(Thread::Status(_))) || lit.values().any(|&count| count > 0));
    let counts: Vec<usize> = chord_keys
        .iter()
        .filter_map(|key| {
            let count = if status {
                lit_counts.and_then(|lit| lit.get(key)).copied().unwrap_or(0)
            } else {
                view.pair(key).map_or(0, |pair| pair.total)
            };
            (count > 0).then_some(count)
        })
        .collect();
    if counts.is_empty() {
        return Ok(None);
    }
    let low = counts.iter().copied().min().unwrap_or(0);
    let high = counts.iter().copied().max().unwrap_or(0);
    let middle = py::round_half_even(high as f64 / 4.0) as usize;
    let thread_suffix = match (status, thread) {
        (true, Some(thread)) => format!(" ({})", thread_label(thread, false)?),
        _ => String::new(),
    };
    let tail =
        format!("{}{}{thread_suffix}", format_count(high as i64), if high != 1 { " messages" } else { " message" });
    let text = if low != high { format!("{} to {tail}", format_count(low as i64)) } else { tail.clone() };
    let widths = if status { (status_chord_width(low, high), status_chord_width(high, high)) } else { (1.5, 8.5) };
    let mut rest: Vec<(KeyItemKind, &'static str)> = vec![(KeyItemKind::Bad, "Not sent")];
    if chords.iter().any(|chord| !chord.fails.is_empty()) {
        rest.push((KeyItemKind::Mixed, "Some not sent"));
    }
    if geometry.machines.iter().any(|(id, _)| machine_offline.get(id).copied().unwrap_or(false)) {
        rest.push((KeyItemKind::Offline, "Offline"));
    }
    let mut others: Vec<Rect> = pin_circles(geometry)
        .into_iter()
        .map(|Circle { x, y, radius }| Rect {
            left: x - radius,
            top: y - radius,
            right: x + radius,
            bottom: y + radius,
        })
        .collect();
    for (_, entries) in machine_items {
        for item in entries {
            others.push(Rect { left: item.x, top: item.y, right: item.x + item.w, bottom: item.y + item.h });
        }
    }

    let mut build = |scale_item: bool, extra: &[(KeyItemKind, &'static str)]| -> KeyPlan {
        let mut x = 12.0;
        let mut items = Vec::with_capacity(1 + extra.len());
        let (parts, mut words): (Vec<(f64, String)>, Vec<String>) = if scale_item {
            let parts = [low, middle, high]
                .into_iter()
                .enumerate()
                .map(|(index, count)| {
                    let w = 1.5 + 7.0 * (count as f64 / high as f64).sqrt();
                    let label = format!("{}{}", format_count(count as i64), if index == 2 { " messages" } else { "" });
                    (w, label)
                })
                .collect();
            let words = vec![format!(
                "Line width: {}, {}, and {} messages",
                format_count(low as i64),
                format_count(middle as i64),
                format_count(high as i64)
            )];
            (parts, words)
        } else {
            let parts = if low != high {
                vec![(widths.0, format!("{} to", format_count(low as i64))), (widths.1, tail.clone())]
            } else {
                vec![(widths.1, tail.clone())]
            };
            (parts, vec![format!("Line width: {text}")])
        };

        let (lw, lh) = measure("Line width:", 11.0 * scale);
        let mut groups = Vec::with_capacity(parts.len());
        let mut left = x + lw + 6.0;
        let mut height = lh;
        let part_count = parts.len();
        for (index, (width, part)) in parts.into_iter().enumerate() {
            let (pw, ph) = measure(&part, 11.0 * scale);
            groups.push(KeyGroup { x: left, width, text: part, tx: left + 20.0 * scale, h: ph });
            height = height.max(ph);
            left += 20.0 * scale + pw + if index + 1 < part_count { 10.0 * scale } else { 0.0 };
        }
        items.push(KeyItem {
            kind: if scale_item { KeyItemKind::Scale } else { KeyItemKind::Chords },
            x,
            text: "Line width:".into(),
            tx: x,
            w: left - x,
            h: height,
            groups,
        });
        x = left + 14.0;
        for &(kind, part) in extra {
            let (pw, ph) = measure(part, 11.0 * scale);
            let sample = if kind == KeyItemKind::Offline { 20.0 } else { 18.0 } * scale;
            items.push(KeyItem { kind, x, text: part.into(), tx: x + sample + 6.0, w: pw, h: ph, groups: Vec::new() });
            x += sample + 6.0 + pw + 14.0;
            words.push(part.into());
        }
        let max_h = items.iter().map(|item| item.h).fold(0.0_f64, f64::max);
        let bounds = Rect {
            left: 12.0,
            top: geometry.key_height - 12.0 - max_h,
            right: x - 14.0,
            bottom: geometry.key_height - 12.0,
        };
        let near_x = geometry.cx.max(bounds.left).min(bounds.right);
        let near_y = geometry.cy.max(bounds.top).min(bounds.bottom);
        let clear = bounds.right <= geometry.width - 12.0
            && hypot(&[near_x - geometry.cx, near_y - geometry.cy]) > geometry.outer + 2.0;
        let touches = others
            .iter()
            .any(|o| bounds.left < o.right && o.left < bounds.right && bounds.top < o.bottom && o.top < bounds.bottom);
        let shown = clear && !touches;
        KeyPlan {
            items,
            bounds,
            middle: bounds.top + max_h / 2.0,
            shown,
            widths,
            accent: status,
            description: shown.then(|| words.join(", ")),
        }
    };

    let mut plan = if !status && low < middle && middle < high { Some(build(true, &rest)) } else { None };
    if !plan.as_ref().is_some_and(|p| p.shown) {
        for count in (0..=rest.len()).rev() {
            let candidate = build(false, &rest[..count]);
            let shown = candidate.shown;
            plan = Some(candidate);
            if shown {
                break;
            }
        }
    }
    Ok(plan)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableHover {
    pub seat: Option<String>,
    pub chord: Option<PairKey>,
    pub focus: Option<String>,
    pub chord_focus: Option<PairKey>,
    pub row: Option<PairKey>,
}

impl TableHover {
    pub fn pointer_on(&self) -> bool {
        self.chord.is_some() || self.seat.is_some() || self.row.is_some()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Flight {
    pub key: PairKey,
    pub from: String,
    pub to: String,
    pub end: f64,
    pub start_us: i64,
    pub ringed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArrivalRing {
    pub seat: String,
    pub start_us: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HighlightState {
    pub chord: Option<PairKey>,
    pub seat: Option<String>,
    pub thread: Option<Thread>,
    pub flying: HashSet<PairKey>,
    pub pin: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadHover {
    Lit(PairKey),
    Other(PairKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChordTone {
    Rest,
    Lit,
    Dim,
    Hover,
    Top,
}

pub fn highlight_state(hover: &TableHover, thread: Option<&Thread>, flights: &[Flight], now_us: i64) -> HighlightState {
    let (chord, seat) = if hover.pointer_on() {
        let chord = hover.chord.clone().or_else(|| hover.row.clone());
        let seat = if chord.is_some() { None } else { hover.seat.clone() };
        (chord, seat)
    } else {
        let chord = hover.chord_focus.clone();
        let seat = if chord.is_some() { None } else { hover.focus.clone() };
        (chord, seat)
    };
    let active_thread = thread.filter(|t| !matches!(t, Thread::Status(_) | Thread::Time(_, _))).cloned();
    let flying = if chord.is_some() || seat.is_some() || active_thread.is_some() {
        HashSet::new()
    } else {
        flights.iter().filter(|f| f.start_us <= now_us).map(|f| f.key.clone()).collect()
    };
    let pin = seat.clone().or_else(|| match &active_thread {
        Some(Thread::Session(id)) => Some(id.clone()),
        _ => None,
    });
    HighlightState { chord, seat, thread: active_thread, flying, pin }
}

pub fn open_lit(
    thread: Option<&Thread>,
    chord_keys: &[PairKey],
    lit_counts: Option<&HashMap<PairKey, usize>>,
) -> (HashSet<PairKey>, HashSet<String>) {
    match thread {
        Some(Thread::Pair(key)) => (HashSet::from([key.clone()]), HashSet::from([key.0.clone(), key.1.clone()])),
        Some(Thread::Session(id)) => {
            let chords = chord_keys.iter().filter(|k| k.0 == *id || k.1 == *id).cloned().collect();
            (chords, HashSet::from([id.clone()]))
        }
        _ => {
            if let Some(lit) = lit_counts {
                let chords: HashSet<PairKey> =
                    lit.iter().filter(|&(_, &count)| count > 0).map(|(k, _)| k.clone()).collect();
                let pins: HashSet<String> = chords.iter().flat_map(|k| [k.0.clone(), k.1.clone()]).collect();
                (chords, pins)
            } else {
                (HashSet::new(), HashSet::new())
            }
        }
    }
}

pub fn ring_pins(
    thread: Option<&Thread>,
    chord_keys: &[PairKey],
    lit_counts: Option<&HashMap<PairKey, usize>>,
) -> HashSet<String> {
    if matches!(thread, Some(Thread::Pair(_) | Thread::Session(_))) {
        open_lit(thread, chord_keys, lit_counts).1
    } else {
        HashSet::new()
    }
}

pub fn thread_hover(
    state: &HighlightState,
    thread: Option<&Thread>,
    open_chords: &HashSet<PairKey>,
) -> Option<ThreadHover> {
    let _ = thread?;
    let chord = state.chord.as_ref()?;
    Some(if open_chords.contains(chord) { ThreadHover::Lit(chord.clone()) } else { ThreadHover::Other(chord.clone()) })
}

pub fn lit_items(
    state: &HighlightState,
    chord_keys: &[PairKey],
    open: &(HashSet<PairKey>, HashSet<String>),
) -> (HashSet<PairKey>, HashSet<String>) {
    let mut chords = open.0.clone();
    let mut pins = open.1.clone();
    if let Some(chord) = &state.chord {
        chords.insert(chord.clone());
        pins.insert(chord.0.clone());
        pins.insert(chord.1.clone());
    } else if let Some(seat) = &state.seat {
        pins.insert(seat.clone());
        for key in chord_keys {
            if key.0 == *seat || key.1 == *seat {
                chords.insert(key.clone());
                pins.insert(key.0.clone());
                pins.insert(key.1.clone());
            }
        }
    }
    (chords, pins)
}

pub fn hover_dims(
    state: &HighlightState,
    hover: &TableHover,
    thread: Option<&Thread>,
    open: &(HashSet<PairKey>, HashSet<String>),
    pointer: bool,
) -> bool {
    if pointer && !hover.pointer_on() {
        return false;
    }
    if thread.is_some() {
        state.chord.as_ref().is_some_and(|c| !open.0.contains(c))
            || state.seat.as_ref().is_some_and(|s| !open.1.contains(s))
    } else {
        state.chord.is_some() || state.seat.is_some()
    }
}

pub fn chord_tone(
    chord_key: &PairKey,
    state: &HighlightState,
    hover: &TableHover,
    thread: Option<&Thread>,
    open: &(HashSet<PairKey>, HashSet<String>),
    lit_chords: &HashSet<PairKey>,
) -> ChordTone {
    if let Some(th) = thread_hover(state, thread, &open.0) {
        match th {
            ThreadHover::Other(key) if key == *chord_key => return ChordTone::Hover,
            ThreadHover::Lit(key) if key == *chord_key => return ChordTone::Top,
            _ => {}
        }
    }
    if lit_chords.contains(chord_key) {
        return ChordTone::Lit;
    }
    if hover_dims(state, hover, thread, open, true) || (!state.flying.is_empty() && !state.flying.contains(chord_key)) {
        return ChordTone::Dim;
    }
    ChordTone::Rest
}

pub fn chosen_seats(hover: &TableHover, thread: Option<&Thread>, seated: &[String]) -> Vec<String> {
    let placed: HashSet<&str> = seated.iter().map(String::as_str).collect();
    let mut raw: Vec<&str> = Vec::new();
    if let Some(focus) = &hover.focus {
        raw.push(focus.as_str());
    }
    if let Some((a, b)) = &hover.chord_focus {
        raw.push(a.as_str());
        raw.push(b.as_str());
    }
    match thread {
        Some(Thread::Session(id)) => raw.push(id.as_str()),
        Some(Thread::Pair((a, b))) => {
            raw.push(a.as_str());
            raw.push(b.as_str());
        }
        _ => {}
    }
    let mut out = Vec::new();
    for seat in raw {
        if placed.contains(seat) && !out.iter().any(|s: &String| s == seat) {
            out.push(seat.into());
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlateCrossings {
    pub lit_over: HashMap<String, Vec<PairKey>>,
    pub rest_over: HashMap<String, Vec<PairKey>>,
    pub over: HashMap<String, Vec<PairKey>>,
}

/// Computes shown seat labels crossed by lit chords (`>= 1 px`) or wide/all-not-sent rest chords of other pairs (`> 12 * scale`).
pub fn plate_crossings(
    seated: &[String],
    labels: &[Option<SeatLabel>],
    pin_texts: &[PinTexts],
    chords: &[Chord],
    chord_keys: &[PairKey],
    hot_keys: &HashSet<PairKey>,
    scale: f64,
) -> PlateCrossings {
    let point_bounds =
        |points: &[Point]| -> Rect { Circle::bounds(&points.iter().map(|&p| Circle::new(p, 0.0)).collect::<Vec<_>>()) };
    struct ChordLine<'a> {
        bounds: Rect,
        width: f64,
        weight: f64,
        pieces: Vec<(Rect, &'a [Point])>,
        key: &'a PairKey,
    }
    let lines: Vec<ChordLine<'_>> = chords
        .iter()
        .zip(chord_keys)
        .map(|(chord, key)| {
            let pts = &chord.table.points;
            let pieces: Vec<(Rect, &[Point])> = (0..pts.len().saturating_sub(1))
                .step_by(8)
                .map(|start| {
                    let piece = &pts[start..pts.len().min(start + 9)];
                    (point_bounds(piece), piece)
                })
                .collect();
            ChordLine {
                bounds: point_bounds(pts),
                width: chord.width,
                weight: if chord.bad { 3.0 } else { 1.0 },
                pieces,
                key,
            }
        })
        .collect();

    let mut lit_over: HashMap<String, Vec<PairKey>> = HashMap::new();
    let mut rest_over: HashMap<String, Vec<PairKey>> = HashMap::new();
    let mut over: HashMap<String, Vec<PairKey>> = HashMap::new();

    for (seat_idx, seat_id) in seated.iter().enumerate() {
        let Some(label) = labels.get(seat_idx).copied().flatten() else {
            continue;
        };
        let Some(text_size) = pin_texts.get(seat_idx).and_then(|pt| pt.texts.get(label.text)) else {
            continue;
        };
        let plate = text_size.plate(label.area.left + 1.0, label.area.top);
        let mut seat_lit = Vec::new();
        let mut seat_rest = Vec::new();
        for ChordLine { bounds, width, weight, pieces, key } in &lines {
            if !bounds.touches(&plate) {
                continue;
            }
            let inside = sum(pieces
                .iter()
                .filter(|(part_bounds, _)| part_bounds.touches(&plate))
                .flat_map(|(_, part)| part.windows(2))
                .map(|seg| segment_inside(seg[0], seg[1], &plate)));
            if hot_keys.contains(*key) && inside >= 1.0 {
                seat_lit.push((*key).clone());
            }
            if key.0 != *seat_id && key.1 != *seat_id && inside > 12.0 * scale && (*width >= 5.0 || *weight == 3.0) {
                seat_rest.push((*key).clone());
            }
        }
        if !seat_lit.is_empty() || !seat_rest.is_empty() {
            let mut merged = Vec::new();
            for key in seat_lit.iter().chain(&seat_rest) {
                if !merged.contains(key) {
                    merged.push(key.clone());
                }
            }
            if !seat_lit.is_empty() {
                lit_over.insert(seat_id.clone(), seat_lit);
            }
            if !seat_rest.is_empty() {
                rest_over.insert(seat_id.clone(), seat_rest);
            }
            over.insert(seat_id.clone(), merged);
        }
    }

    PlateCrossings { lit_over, rest_over, over }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProxyKey {
    Pin(String),
    Chord(PairKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableStep {
    Next,
    Previous,
    First,
    Last,
    Down,
    Up,
}

/// Pointer hit test: pins (16 px) in circle order, then shown labels in placement order (`LabelPlaces::order`),
/// then nearest chord up to 7 px (`<=`, later wins on tie).
pub fn hit_test(
    geometry: &TableGeometry,
    labels: &[Option<SeatLabel>],
    label_order: &[usize],
    chords: &[Chord],
    chord_keys: &[PairKey],
    x: f64,
    y: f64,
) -> (Option<String>, Option<PairKey>) {
    for (index, seat_id) in geometry.ids.iter().enumerate() {
        let Some(&angle) = geometry.angles.get(index) else { continue };
        let (px, py) = geometry.point(geometry.seat_radius, angle);
        if hypot(&[x - px, y - py]) <= PIN_RADIUS {
            return (Some(seat_id.clone()), None);
        }
    }
    for &index in label_order {
        let Some(seat_id) = geometry.ids.get(index) else { continue };
        if let Some(label) = labels.get(index).copied().flatten() {
            let Rect { left, top, right, bottom } = label.area;
            if left <= x && x <= right && top <= y && y <= bottom {
                return (Some(seat_id.clone()), None);
            }
        }
    }
    let mut best = 7.0;
    let mut found = None;
    for (chord, key) in chords.iter().zip(chord_keys) {
        let dist = curve_distance(&chord.table, x, y);
        if dist <= best {
            best = dist;
            found = Some(key.clone());
        }
    }
    (None, found)
}

/// Chords of a seat for arrow-key stepping: widest rest width first, ties by circle order of the partner.
pub fn seat_chords(seat_id: &str, seated: &[String], chords: &[Chord], chord_keys: &[PairKey]) -> Vec<PairKey> {
    let mut mine: Vec<(f64, usize, PairKey)> = chords
        .iter()
        .zip(chord_keys)
        .filter(|(_, key)| key.0 == seat_id || key.1 == seat_id)
        .map(|(chord, key)| {
            let partner = if key.0 == seat_id { key.1.as_str() } else { key.0.as_str() };
            let pos = seated.iter().position(|id| id == partner).unwrap_or(seated.len());
            (chord.width, pos, key.clone())
        })
        .collect();
    mine.sort_by(|a, b| (-a.0).total_cmp(&(-b.0)).then(a.1.cmp(&b.1)));
    mine.into_iter().map(|(_, _, key)| key).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusStepResult {
    pub target: Option<ProxyKey>,
    pub chord_from: Option<String>,
}

/// Computes the next focused proxy and updated `chord_from`.
pub fn step_focus(
    key: &ProxyKey,
    step: TableStep,
    seated: &[String],
    chords: &[Chord],
    chord_keys: &[PairKey],
    chord_from: Option<&str>,
) -> FocusStepResult {
    let keep_from = chord_from.map(str::to_owned);
    match key {
        ProxyKey::Pin(seat_id) => {
            if step == TableStep::Down {
                let mine = seat_chords(seat_id, seated, chords, chord_keys);
                if let Some(first) = mine.into_iter().next() {
                    return FocusStepResult { target: Some(ProxyKey::Chord(first)), chord_from: Some(seat_id.clone()) };
                }
                return FocusStepResult { target: None, chord_from: keep_from };
            }
            if step == TableStep::Up || seated.is_empty() {
                return FocusStepResult { target: None, chord_from: keep_from };
            }
            let Some(index) = seated.iter().position(|id| id == seat_id) else {
                return FocusStepResult { target: None, chord_from: keep_from };
            };
            let len = seated.len();
            let target_idx = match step {
                TableStep::Next => (index + 1) % len,
                TableStep::Previous => (index + len - 1) % len,
                TableStep::First => 0,
                TableStep::Last => len - 1,
                TableStep::Down | TableStep::Up => return FocusStepResult { target: None, chord_from: keep_from },
            };
            FocusStepResult { target: Some(ProxyKey::Pin(seated[target_idx].clone())), chord_from: keep_from }
        }
        ProxyKey::Chord(pair_key) => {
            let seat_id = match chord_from {
                Some(from) if pair_key.0 == from || pair_key.1 == from => from,
                _ => pair_key.0.as_str(),
            };
            if step == TableStep::Up {
                return FocusStepResult { target: Some(ProxyKey::Pin(seat_id.into())), chord_from: keep_from };
            }
            if step == TableStep::Down {
                return FocusStepResult { target: None, chord_from: keep_from };
            }
            let mine = seat_chords(seat_id, seated, chords, chord_keys);
            let Some(index) = mine.iter().position(|k| k == pair_key) else {
                return FocusStepResult { target: None, chord_from: keep_from };
            };
            let len = mine.len();
            let target_idx = match step {
                TableStep::Next => (index + 1) % len,
                TableStep::Previous => (index + len - 1) % len,
                TableStep::First => 0,
                TableStep::Last => len - 1,
                TableStep::Down | TableStep::Up => return FocusStepResult { target: None, chord_from: keep_from },
            };
            FocusStepResult {
                target: Some(ProxyKey::Chord(mine[target_idx].clone())),
                chord_from: Some(seat_id.into()),
            }
        }
    }
}

/// Frame geometry and fade values computed by `compute_frame`.
#[derive(Clone, Debug, PartialEq)]
pub struct FramePlan {
    pub seats: Vec<(String, f64)>,
    pub arcs: Vec<(String, MachineArc)>,
    pub use_current_machine_items: bool,
    pub use_previous_chords: bool,
    pub chord_fade: f64,
    pub leaving: Vec<(String, f64)>,
    pub enter: HashMap<String, f64>,
}

pub fn compute_frame(
    geometry: &TableGeometry,
    move_start_us: Option<i64>,
    prev_geometry: Option<&TableGeometry>,
    prev_has_chords: bool,
    now_us: i64,
) -> FramePlan {
    let current_seats =
        || -> Vec<(String, f64)> { geometry.ids.iter().cloned().zip(geometry.angles.iter().copied()).collect() };
    let (Some(start_us), Some(previous)) = (move_start_us, prev_geometry) else {
        return FramePlan {
            seats: current_seats(),
            arcs: geometry.machines.clone(),
            use_current_machine_items: true,
            use_previous_chords: false,
            chord_fade: 1.0,
            leaving: Vec::new(),
            enter: HashMap::new(),
        };
    };
    let elapsed = (now_us - start_us) as f64 / 1000.0;
    let prev_seats: HashMap<&str, f64> =
        previous.ids.iter().map(String::as_str).zip(previous.angles.iter().copied()).collect();
    let cur_set: HashSet<&str> = geometry.ids.iter().map(String::as_str).collect();
    let enter: HashMap<String, f64> = geometry
        .ids
        .iter()
        .filter(|id| !prev_seats.contains_key(id.as_str()))
        .map(|id| (id.clone(), (elapsed.max(0.0) / 200.0).min(1.0)))
        .collect();
    let leaving: Vec<(String, f64)> = previous
        .ids
        .iter()
        .filter(|id| !cur_set.contains(id.as_str()))
        .map(|id| (id.clone(), (1.0 - elapsed / 150.0).max(0.0)))
        .collect();
    if elapsed >= 300.0 {
        return FramePlan {
            seats: current_seats(),
            arcs: geometry.machines.clone(),
            use_current_machine_items: true,
            use_previous_chords: false,
            chord_fade: ((elapsed - 300.0) / 200.0).min(1.0),
            leaving,
            enter,
        };
    }
    let k = ease_bars(elapsed.max(0.0) / 300.0);
    let seats = geometry
        .ids
        .iter()
        .zip(geometry.angles.iter().copied())
        .map(|(id, angle)| {
            let interp = match prev_seats.get(id.as_str()) {
                Some(&old) => old + (angle - old) * k,
                None => angle,
            };
            (id.clone(), interp)
        })
        .collect();
    let arcs = geometry
        .machines
        .iter()
        .map(|(machine, arc)| {
            let interp = match previous.arc(machine) {
                Some(old) => MachineArc {
                    start: old.start + (arc.start - old.start) * k,
                    end: old.end + (arc.end - old.end) * k,
                    middle: old.middle + (arc.middle - old.middle) * k,
                },
                None => *arc,
            };
            (machine.clone(), interp)
        })
        .collect();
    let fade = if prev_has_chords { (1.0 - elapsed / 100.0).max(0.0) } else { 0.0 };
    FramePlan {
        seats,
        arcs,
        use_current_machine_items: false,
        use_previous_chords: true,
        chord_fade: fade,
        leaving,
        enter,
    }
}

/// Computes `(reader_top, reader_extra)` for the reader under a small narrow table.
#[allow(clippy::too_many_arguments)]
pub fn reader_layout(
    geometry: &TableGeometry,
    narrow: bool,
    small: bool,
    reader_visible: bool,
    machine_items: &[(String, [MachineLabelItem; 2])],
    labels: &[Option<SeatLabel>],
    key: Option<&KeyPlan>,
    reader_height: f64,
    current_top: i32,
    current_extra: i32,
    scale: f64,
) -> (i32, i32) {
    if !(narrow && small && reader_visible) {
        return (current_top, 0);
    }
    let mut max_bottom = geometry.cy + geometry.outer;
    for (_, entries) in machine_items {
        for item in entries {
            max_bottom = max_bottom.max(item.y + item.h);
        }
    }
    for label in labels.iter().flatten() {
        max_bottom = max_bottom.max(label.area.bottom);
    }
    let reader_top = py::round_half_even(max_bottom + 12.0 * scale) as i32;
    let key_h = key.map_or(0.0, |k| k.bounds.bottom - k.bounds.top);
    let need = f64::from(reader_top) + reader_height + 8.0 + key_h + 12.0;
    let extra = (need - (geometry.key_height - f64::from(current_extra))).ceil().max(0.0) as i32;
    (reader_top, extra)
}

/// Enqueues message arrival flights up to `MESSAGE_FLIGHT_LIMIT`, 150 ms apart.
pub fn enqueue_flights(
    flights: &mut Vec<Flight>,
    send_until: &mut HashMap<String, i64>,
    records: &[Message],
    chord_keys: &[PairKey],
    now_us: i64,
) {
    let mut start = now_us;
    for record in records {
        if flights.len() >= MESSAGE_FLIGHT_LIMIT {
            break;
        }
        let found = chord_keys
            .iter()
            .find(|key| (key.0 == record.from && key.1 == record.to) || (key.0 == record.to && key.1 == record.from));
        let Some(key) = found else { continue };
        let end = if record.status == Status::NotSent { 0.85 } else { 1.0 };
        flights.push(Flight {
            key: key.clone(),
            from: record.from.clone(),
            to: record.to.clone(),
            end,
            start_us: start,
            ringed: false,
        });
        let until = send_until.get(&record.from).copied().unwrap_or(0).max(start + 160_000);
        send_until.insert(record.from.clone(), until);
        start += 150_000;
    }
}

/// Advances active flights and arrival rings; returns true if any flight, ring, or sender glow is still active.
pub fn tick_flights_and_rings(
    flights: &mut Vec<Flight>,
    rings: &mut Vec<ArrivalRing>,
    send_until: &HashMap<String, i64>,
    now_us: i64,
) -> bool {
    flights.retain_mut(|flight| {
        let elapsed = (now_us - flight.start_us) as f64 / 1000.0;
        if elapsed >= 900.0 && flight.end == 1.0 && !flight.ringed {
            flight.ringed = true;
            rings.push(ArrivalRing { seat: flight.to.clone(), start_us: flight.start_us + 900_000 });
        }
        elapsed < if flight.end < 1.0 { 1200.0 } else { 900.0 }
    });
    rings.retain(|ring| now_us - ring.start_us < 420_000);
    !flights.is_empty() || !rings.is_empty() || send_until.values().any(|&until| until > now_us)
}

/// Trimmed stroke points of a mixed chord (with dashed ends), or `None` when `trim.1 <= trim.0`.
/// Keeps the baseline bug where two gaps on a short chord invert `(low, high)`.
pub fn mixed_chord_stroke_points(chord: &Chord, width: f64, scale: f64) -> Option<Vec<Point>> {
    if chord.trim.1 <= chord.trim.0 {
        return None;
    }
    let length = chord.table.length();
    let (mut low, mut high) = chord.trim;
    let gap = (2.0 * scale + width / 2.0) / length;
    if low != 0.0 {
        low += gap;
    }
    if high < 1.0 {
        high -= gap;
    }
    let steps = (((high - low) * length / 4.0).ceil() as isize).max(2) as usize;
    Some((0..=steps).map(|index| curve_point(&chord.table, low + (high - low) * index as f64 / steps as f64)).collect())
}
