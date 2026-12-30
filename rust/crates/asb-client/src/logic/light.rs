//! The light that shows a message between two cards: which messages play, and the curve, the tail, and the edge marks.

use std::collections::HashSet;

use serde_json::Value;

use super::curve::{Point, hypot, power};
use super::py;

pub const MESSAGE_MAX_AGE_MS: f64 = 30_000.0;
pub const MESSAGE_FLIGHT_LIMIT: usize = 6;
pub const MESSAGE_LIGHT_MS: u32 = 2000;

/// A message of the dashboard. ASB knows it again by its sender, its receiver, and its time.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MessageKey {
    pub source: String,
    pub target: String,
    at_bits: u64,
}

impl MessageKey {
    pub fn new(source: &str, target: &str, at_ms: f64) -> Self {
        Self { source: source.into(), target: target.into(), at_bits: (at_ms + 0.0).to_bits() }
    }

    pub fn at_ms(&self) -> f64 {
        f64::from_bits(self.at_bits)
    }

    fn of(message: &Value) -> Option<Self> {
        let message = message.as_object()?;
        let text = |key: &str| message.get(key)?.as_str();
        Some(Self::new(text("from")?, text("to")?, message.get("atMs").and_then(py::float_of)?))
    }
}

/// Message keys to play now and the keys to keep as seen; the first dashboard (seen None) plays nothing.
pub fn new_messages(
    messages: Option<&Value>,
    seen: Option<&HashSet<MessageKey>>,
    is_visible: impl Fn(&str) -> bool,
    now_ms: f64,
    room: usize,
) -> (Vec<MessageKey>, HashSet<MessageKey>) {
    let messages = messages.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let mut keys = HashSet::new();
    let mut play: Vec<MessageKey> = Vec::new();
    for key in messages.iter().filter_map(MessageKey::of) {
        let plays = seen.is_some_and(|seen| !seen.contains(&key))
            && now_ms - key.at_ms() <= MESSAGE_MAX_AGE_MS
            && key.source != key.target
            && is_visible(&key.source)
            && is_visible(&key.target)
            && !play.iter().any(|other| (&other.source, &other.target) == (&key.source, &key.target))
            && play.len() < room;
        if plays {
            play.push(key.clone());
        }
        keys.insert(key);
    }
    (play, keys)
}

/// The flight time in ms of a distance in px.
pub fn message_duration(distance: f64) -> f64 {
    (distance / 1.5).clamp(480.0, 900.0)
}

/// Quadratic Bezier control point: bow to the upper side for mostly horizontal travel, else to the left.
pub fn message_control(start: Point, end: Point) -> Point {
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let distance = hypot(&[dx, dy]);
    let (mut x, mut y) = ((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0);
    if distance != 0.0 {
        let bow = (0.22 * distance).min(60.0);
        let (nx, ny) = (-dy / distance, dx / distance);
        let is_down_or_right = if dx.abs() >= dy.abs() { ny > 0.0 } else { nx > 0.0 };
        let sign = if is_down_or_right { -1.0 } else { 1.0 };
        x += sign * nx * bow;
        y += sign * ny * bow;
    }
    (x.max(2.0), y)
}

pub fn bezier_point(start: Point, control: Point, end: Point, t: f64) -> Point {
    let u = 1.0 - t;
    let axis = |a: f64, b: f64, c: f64| u * u * a + 2.0 * u * t * b + t * t * c;
    (axis(start.0, control.0, end.0), axis(start.1, control.1, end.1))
}

pub fn ease_in_out_cubic(t: f64) -> f64 {
    if t < 0.5 { 4.0 * power(t, 3.0) } else { 1.0 - power(-2.0 * t + 2.0, 3.0) / 2.0 }
}

/// A piece of the tail. `from` and `to` are eased path progress.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TailSegment {
    pub from: f64,
    pub to: f64,
    pub width: f64,
    pub alpha: f64,
}

/// Tail segments behind the head at linear time t.
/// The steps are in time, so the tail stretches with the speed of the light; it stops at 0.
pub fn message_tail(t: f64) -> Vec<TailSegment> {
    (1..=8)
        .map(f64::from)
        .map(|k| (k, t - (k - 1.0) * 0.025))
        .take_while(|(_, first)| *first > 0.0)
        .map(|(k, first)| TailSegment {
            from: ease_in_out_cubic(first),
            to: ease_in_out_cubic((t - k * 0.025).max(0.0)),
            width: 3.2 * (1.0 - k / 9.0),
            alpha: 0.7 * (1.0 - k / 9.0),
        })
        .collect()
}

/// An x outside the viewport moves to the edge on that side, 2 px inside.
pub fn message_edge(x: f64, left: f64, right: f64) -> f64 {
    if x < left {
        left + 2.0
    } else if x > right {
        right - 2.0
    } else {
        x
    }
}

/// Edge mark: 0 to 1 in 120 ms, hold 300 ms, to 0 in 300 ms.
pub fn edge_alpha(ms: f64) -> f64 {
    (ms / 120.0).min(1.0 - (ms - 420.0) / 300.0).clamp(0.0, 1.0)
}
