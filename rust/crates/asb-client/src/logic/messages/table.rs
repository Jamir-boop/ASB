//! The round table of the Messages window: the places of the machine arcs, the seats, and the chords, in px and degrees.

use std::collections::HashMap;

use super::{Machine, Pair, Seats, index_of};
use crate::logic::curve::{CurveTable, Point, curve_point, curve_table, hypot};
use crate::logic::py;

/// The table shows its center disc from this size up.
const DISC_SIZE: f64 = 480.0;
/// The radius of a pin
pub const PIN_RADIUS: f64 = 16.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Rect {
    pub fn touches(&self, other: &Self) -> bool {
        self.left <= other.right && other.left <= self.right && self.top <= other.bottom && other.top <= self.bottom
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    pub x: f64,
    pub y: f64,
    pub radius: f64,
}

impl Circle {
    pub fn new((x, y): Point, radius: f64) -> Self {
        Self { x, y, radius }
    }

    /// The box around circles
    pub fn bounds(circles: &[Self]) -> Rect {
        let start =
            Rect { left: f64::INFINITY, top: f64::INFINITY, right: f64::NEG_INFINITY, bottom: f64::NEG_INFINITY };
        circles.iter().fold(start, |bounds, Self { x, y, radius }| Rect {
            left: bounds.left.min(x - radius),
            top: bounds.top.min(y - radius),
            right: bounds.right.max(x + radius),
            bottom: bounds.bottom.max(y + radius),
        })
    }
}

/// An arc of the band, in degrees
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MachineArc {
    pub start: f64,
    pub end: f64,
    pub middle: f64,
}

impl MachineArc {
    fn new(start: f64, length: f64) -> Self {
        Self { start, end: start + length, middle: start + length / 2.0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableGeometry {
    pub width: f64,
    pub height: f64,
    /// The height with the reader under a small table; the key line stands at its end.
    pub key_height: f64,
    pub size: f64,
    pub cx: f64,
    pub cy: f64,
    /// The radii of the machine band
    pub outer: f64,
    pub inner: f64,
    pub seat_radius: f64,
    pub disc_radius: f64,
    pub ids: Vec<String>,
    pub machines: Vec<(String, MachineArc)>,
    /// The angle of each seat of `ids`
    pub angles: Vec<f64>,
    /// The degrees of one seat
    pub slot: f64,
}

impl TableGeometry {
    pub fn point(&self, radius: f64, degrees: f64) -> Point {
        let angle = degrees.to_radians();
        (self.cx + radius * angle.cos(), self.cy + radius * angle.sin())
    }

    pub fn has_disc(&self) -> bool {
        self.size >= DISC_SIZE
    }

    pub fn arc(&self, machine: &str) -> Option<MachineArc> {
        self.machines.iter().rfind(|(id, _)| id == machine).map(|(_, arc)| *arc)
    }
}

/// The ring radii and the angle of each machine arc and seat. `shrink` makes the ring smaller, so that the machine labels stay inside the
/// table. With no seats, each machine gets an equal arc. `scale` is the text scale: the center disc grows with its text, up to half the inner
/// radius.
pub fn table_geometry(
    (width, height): (f64, f64),
    seated: &[String],
    seats: &Seats,
    machines: &[Machine],
    shrink: f64,
    scale: f64,
) -> TableGeometry {
    let size = width.min(height) - 16.0;
    let outer = (size / 2.0 - 56.0 - shrink).max(24.0);
    // With no seats the band is 8 px times the text scale, and the disc takes the free radius inside it.
    let inner = outer - if seated.is_empty() { 8.0 * scale } else { 10.0 };
    let disc_radius = if seated.is_empty() {
        (inner - 24.0 * scale).max(0.0)
    } else {
        (120.0 * scale).min(inner * 0.4 * scale.min(1.25))
    };
    let mut geometry = TableGeometry {
        width,
        height,
        key_height: height,
        size,
        cx: width / 2.0,
        cy: height / 2.0,
        outer,
        inner,
        seat_radius: inner - 36.0,
        disc_radius,
        ids: seated.to_vec(),
        ..TableGeometry::default()
    };
    if seated.is_empty() {
        let count = machines.len() as f64;
        let arc = (360.0 - 6.0 * count) / count;
        let mut start = -90.0 - arc / 2.0;
        for machine in machines {
            geometry.machines.push((machine.id.clone(), MachineArc::new(start, arc)));
            start += arc + 6.0;
        }
        return geometry;
    }
    let machine_of = |id: &String| seats.get(id).and_then(|seat| seat.machine_id.clone()).unwrap_or_default();
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, id) in seated.iter().enumerate() {
        let machine = machine_of(id);
        match groups.iter_mut().find(|(known, _)| *known == machine) {
            Some((_, ids)) => ids.push(index),
            None => groups.push((machine, vec![index])),
        }
    }
    let machine_index = index_of(machines.iter().map(|machine| &machine.id));
    groups.sort_by_key(|(machine, _)| machine_index(machine));
    let slot = (360.0 - 6.0 * groups.len() as f64) / seated.len() as f64;
    geometry.slot = slot;
    geometry.angles = vec![0.0; seated.len()];
    // The first machine with seats is centered at the top.
    let mut start = -90.0 - groups[0].1.len() as f64 * slot / 2.0;
    for (machine, ids) in groups {
        let length = ids.len() as f64 * slot;
        geometry.machines.push((machine, MachineArc::new(start, length)));
        for (index, seat) in ids.into_iter().enumerate() {
            geometry.angles[seat] = start + (index as f64 + 0.5) * slot;
        }
        start += length + 6.0;
    }
    geometry
}

/// The start, the control point, and the end of the quadratic curve between two seats; its middle keeps clear of the center disc.
pub fn chord_curve(geometry: &TableGeometry, (a, b): (usize, usize), same_machine: bool) -> [Point; 3] {
    let start = geometry.point(geometry.seat_radius, geometry.angles[a]);
    let end = geometry.point(geometry.seat_radius, geometry.angles[b]);
    let (cx, cy) = (geometry.cx, geometry.cy);
    let (mx, my) = ((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0);
    let distance = hypot(&[mx - cx, my - cy]);
    let (ux, uy) = if distance > 1.0 {
        ((mx - cx) / distance, (my - cy) / distance)
    } else {
        let angle = (geometry.angles[a] + 90.0).to_radians();
        (angle.cos(), angle.sin())
    };
    let reach = if same_machine { 0.775 } else { 0.625 } * distance;
    let reach = if geometry.has_disc() { reach.max(geometry.disc_radius + 24.0) } else { reach };
    let (wx, wy) = (cx + ux * reach, cy + uy * reach);
    [start, (2.0 * wx - mx, 2.0 * wy - my), end]
}

/// The messages between two seats as a curve
#[derive(Clone, Debug, PartialEq)]
pub struct Chord {
    /// The indexes of the seats, in the order of the pair
    pub seats: (usize, usize),
    pub points: [Point; 3],
    pub table: CurveTable,
    /// Each message was not sent.
    pub bad: bool,
    pub width: f64,
    /// The dashed ends at a receiver that did not get messages: the points from the pin
    pub fails: Vec<Vec<Point>>,
    /// The part of the curve for the plain stroke
    pub trim: (f64, f64),
    pub end_width: f64,
    /// There is a dashed end at the first and at the second seat.
    pub ends: [bool; 2],
}

impl Chord {
    pub fn has(&self, seat: usize) -> bool {
        self.seats.0 == seat || self.seats.1 == seat
    }
}

/// The chords of the pairs with two different sessions at the table, in the order of the view.
pub fn table_chords(geometry: &TableGeometry, seats: &Seats, pairs: &[Pair], scale: f64) -> Vec<Chord> {
    let places: HashMap<&str, usize> =
        geometry.ids.iter().enumerate().map(|(index, id)| (id.as_str(), index)).collect();
    let seated: Vec<(&Pair, (usize, usize))> = pairs
        .iter()
        .filter(|pair| pair.key.0 != pair.key.1)
        .filter_map(|pair| Some((pair, (*places.get(pair.key.0.as_str())?, *places.get(pair.key.1.as_str())?))))
        .collect();
    let largest = seated.iter().map(|(pair, _)| pair.total).max().unwrap_or(1);
    let machine = |id: &String| seats.get(id).and_then(|seat| seat.machine_id.as_deref()).unwrap_or("");
    seated
        .into_iter()
        .map(|(pair, places)| {
            let points = chord_curve(geometry, places, machine(&pair.key.0) == machine(&pair.key.1));
            let table = curve_table(points[0], points[1], points[2]);
            let bad = pair.not_sent == pair.total;
            let width = if bad { 2.0 } else { 1.5 + 7.0 * (pair.total as f64 / largest as f64).sqrt() };
            let mut chord = Chord {
                seats: places,
                points,
                table,
                bad,
                width,
                fails: Vec::new(),
                trim: (0.0, 1.0),
                end_width: 3.0 * scale,
                ends: [false; 2],
            };
            if !bad && chord.table.length() > 0.0 {
                chord.add_dashed_ends(pair, scale);
            }
            chord
        })
        .collect()
}

impl Chord {
    /// The receiver end of each direction with not-sent messages: from the pin rim (16 px times the text scale from its center) 15% of the
    /// chord, 24 px times the text scale or more, and at most half of the chord.
    fn add_dashed_ends(&mut self, pair: &Pair, scale: f64) {
        let length = self.table.length();
        let (part, rim) = ((24.0 * scale).min(length / 2.0), PIN_RADIUS * scale);
        let steps = (part / 4.0).ceil().max(1.0) as usize;
        for (count, forward) in [(pair.not_sent_forward, true), (pair.not_sent_back, false)] {
            if count == 0 {
                continue;
            }
            let near = if forward { (length - rim).max(0.0) } else { length.min(rim) };
            let far = if forward { (near - part).max(0.0) } else { length.min(near + part) };
            let point =
                |index: usize| curve_point(&self.table, (near + (far - near) * index as f64 / steps as f64) / length);
            self.fails.push((0..=steps).map(point).collect());
            self.ends[usize::from(forward)] = true;
            // The stroke ends where the dashed end starts.
            if forward {
                self.trim.1 = self.trim.1.min(far / length);
            } else {
                self.trim.0 = self.trim.0.max(far / length);
            }
        }
    }
}

/// The length of the segment inside the box, by Liang-Barsky clipping.
pub fn segment_inside((ax, ay): Point, (bx, by): Point, area: &Rect) -> f64 {
    let (dx, dy) = (bx - ax, by - ay);
    let (mut low, mut high) = (0f64, 1f64);
    for (p, q) in [(-dx, ax - area.left), (dx, area.right - ax), (-dy, ay - area.top), (dy, area.bottom - ay)] {
        if p == 0.0 {
            if q < 0.0 {
                return 0.0;
            }
        } else if p < 0.0 {
            low = low.max(q / p);
        } else {
            high = high.min(q / p);
        }
    }
    (high - low).max(0.0) * hypot(&[dx, dy])
}

/// The dashes of an offline band as (start, end) angles: about 12 px dashes and 4 px gaps at the middle radius of the band (not times the text
/// scale), a whole number of them, so that the arc starts and ends with a whole dash.
pub fn offline_dashes(geometry: &TableGeometry, arc: MachineArc) -> Vec<(f64, f64)> {
    let middle = (geometry.inner + geometry.outer) / 2.0;
    let length = (arc.end - arc.start).to_radians() * middle;
    let count = py::round_half_even((length + 4.0) / 16.0).max(1);
    let dash = (length + 4.0) / count as f64 - 4.0;
    let degrees = |pixels: f64| if middle > 0.0 { (pixels / middle).to_degrees() } else { 0.0 };
    let start = |index: i64| index as f64 * (dash + 4.0);
    (0..count).map(|index| (arc.start + degrees(start(index)), arc.start + degrees(start(index) + dash))).collect()
}

/// The width of a chord lit by a status thread: linear up to 7 messages, so one message adds at most 1 px.
pub fn status_chord_width(count: usize, largest: usize) -> f64 {
    let count = count as f64;
    1.5 + count.min(7.0 * count / largest as f64)
}
