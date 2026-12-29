//! The places of the seat labels at the round table.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::table::{Chord, Circle, PIN_RADIUS, Rect, TableGeometry, segment_inside};
use crate::logic::curve::{Point, curve_point, hypot, sum};
use crate::logic::py;

/// How far the largest rings that a pin can get reach past its 16 px, in every state: the focus ring of an open pin, which an end pin of a
/// focused chord also draws (its 2 px ring at radius 24.75 and its 1 px casing). Labels place from there, so a lit or focused seat or chord
/// moves no label.
pub const PIN_RING: f64 = 11.0;
const PLACES: usize = 9;

pub fn seat_label_text(title: &str) -> String {
    if py::char_len(title) <= 24 { title.into() } else { format!("{}…", py::first_chars(title, 24)) }
}

/// How far a seat label sits inward from its pin: 30px, or more where a wide label would touch its own pin. `scale` is the text scale: a taller
/// label keeps the same room.
pub fn seat_label_offset(angle: f64, half_width: f64, scale: f64) -> f64 {
    let radians = angle.to_radians();
    let (ux, uy) = (radians.cos().abs(), radians.sin().abs());
    let beside = if ux > 0.01 { (20.0 + half_width) / ux } else { f64::INFINITY };
    let under = if uy > 0.01 { 27.0 * scale / uy } else { f64::INFINITY };
    beside.min(under).max(30.0 * scale)
}

/// The size of a label text in px, and the box of its ink from its top left corner
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LabelText {
    pub width: f64,
    pub height: f64,
    pub ink: Rect,
}

impl LabelText {
    /// The plate of a label: 3 px outside the ink of all its lines.
    pub fn plate(&self, x: f64, y: f64) -> Rect {
        let ink = self.ink;
        Rect {
            left: x + ink.left - 3.0,
            top: y + ink.top - 3.0,
            right: x + ink.right + 3.0,
            bottom: y + ink.bottom + 3.0,
        }
    }
}

/// The texts of a seat, from the whole name to the shortest cut
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PinTexts {
    pub texts: Vec<LabelText>,
    /// The count of the texts with the whole name
    pub whole: usize,
    /// The index of the first late text: a cut that saves less than 3 characters
    pub late: usize,
}

/// The top left of a seat label: inward from the pin (place 0), or 3 px under (1), over (2), left of (3), or right of (4) the 32 px pin and its
/// rings, or under-right (5), under-left (6), over-right (7), or over-left (8) of it, with the label corner nearest the pin at 45 degrees and the
/// same gap. `ring` is how far the rings reach past the pin.
pub fn label_place(
    geometry: &TableGeometry,
    angle: f64,
    LabelText { width, height, .. }: &LabelText,
    place: usize,
    scale: f64,
    ring: f64,
) -> Point {
    if place == 0 {
        let radius = geometry.seat_radius - seat_label_offset(angle, width / 2.0, scale) - ring;
        let (x, y) = geometry.point(radius, angle);
        return (x - width / 2.0, y - height / 2.0);
    }
    let (x, y) = geometry.point(geometry.seat_radius, angle);
    let gap = PIN_RADIUS + ring + 3.0 * scale;
    let side = gap * 0.5f64.sqrt();
    match place {
        1 => (x - width / 2.0, y + gap),
        2 => (x - width / 2.0, y - gap - height),
        3 => (x - gap - width, y - height / 2.0),
        4 => (x + gap, y - height / 2.0),
        5 => (x + side, y + side),
        6 => (x - side - width, y + side),
        7 => (x + side, y - side - height),
        _ => (x - side - width, y - side - height),
    }
}

/// The circle of each pin with its largest ring
pub fn pin_circles(geometry: &TableGeometry) -> Vec<Circle> {
    let circle = |angle: &f64| Circle::new(geometry.point(geometry.seat_radius, *angle), PIN_RADIUS + PIN_RING);
    geometry.angles.iter().map(circle).collect()
}

/// The table that the labels go on. A seat is its index in the geometry, and a chord is its index in `chords`.
pub struct LabelTable<'a> {
    pub geometry: &'a TableGeometry,
    pub scale: f64,
    pub pins: &'a [PinTexts],
    pub chords: &'a [Chord],
    /// The boxes of the machine labels, and of the key line when it shows
    pub obstacles: &'a [Rect],
    /// The number of messages of each seat, and the time of the newest one
    pub messages: &'a [(usize, f64)],
}

/// What the open thread and the keyboard focus light
#[derive(Clone, Debug, Default)]
pub struct Emphasis {
    /// The seats whose labels place first and always show whole: the focused seat, the two seats of the focused chord, the seat of an open
    /// session thread, and the two seats of an open pair thread. Pointer hover does not move labels.
    pub chosen: Vec<usize>,
    pub open_chords: HashSet<usize>,
    pub open_seats: HashSet<usize>,
    pub focus: Option<usize>,
    pub chord_focus: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SeatLabel {
    pub area: Rect,
    /// The index of the text and of the place
    pub text: usize,
    pub place: usize,
    pub ring: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LabelPlaces {
    /// The label of each seat; `None` hides it.
    pub labels: Vec<Option<SeatLabel>>,
    /// The seats in the order of their places
    pub order: Vec<usize>,
}

impl LabelPlaces {
    /// A label that found no free place can stand on the key line, which then hides.
    pub fn covers(&self, key: &Rect) -> bool {
        self.labels.iter().flatten().any(|label| hit(&label.area, key))
    }
}

/// The boxes overlap by more than 0.5 px in both directions.
fn hit(a: &Rect, b: &Rect) -> bool {
    a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5
}

/// The distance of a point from a box
fn near(area: &Rect, x: f64, y: f64) -> f64 {
    hypot(&[x.max(area.left).min(area.right) - x, y.max(area.top).min(area.bottom) - y])
}

/// The facts of a candidate that depend only on the geometry.
struct Facts {
    /// The center line length of the chords under the plate times the rest width, 3 times for an all-not-sent chord
    ink: f64,
    /// The plate covers more than 12 px of a chord of 5 px or more, or of a chord of another pair at each width.
    heavy: bool,
    /// The box stands on the exit of the widest chord of the seat.
    on_widest: bool,
    /// The box is off the exits of the seat and off each all-not-sent chord.
    strict: bool,
    /// The chords that do not end at the seat, with more than 12 px under the plate
    covered: Vec<usize>,
}

type Rank = (bool, bool, bool, bool, usize, bool, i64, usize);

/// How strict a pass is: the px that the own pin must be nearer than each other pin, and the px that each pin circle is smaller.
#[derive(Clone, Copy)]
struct Rules {
    margin: f64,
    shrink: f64,
}

const USUAL: Rules = Rules { margin: 4.0, shrink: 0.0 };
/// For a crowded seat: its own pin may be nearer by 2 px only.
const CROWDED: Rules = Rules { margin: 2.0, shrink: 0.0 };
/// The last try before a hidden label: places from the 16 px pin itself, as if no pin had rings. The label still does not move when a seat
/// lights; a ring that it gets can then draw under the label.
const NO_RINGS: Rules = Rules { margin: 2.0, shrink: PIN_RING };

/// Circles that a label keeps off, with the box around them
struct Shapes {
    bounds: Rect,
    circles: Vec<Circle>,
}

impl Shapes {
    fn new(circles: Vec<Circle>) -> Self {
        Self { bounds: Circle::bounds(&circles), circles }
    }

    fn touch(circles: &[Circle], area: &Rect) -> bool {
        circles.iter().any(|circle| near(area, circle.x, circle.y) < circle.radius)
    }
}

/// The center line of a chord in pieces of 8 segments with their box, for the ink under a plate
struct Line<'a> {
    bounds: Rect,
    pieces: Vec<(Rect, &'a [Point])>,
}

fn point_bounds(points: &[Point]) -> Rect {
    Circle::bounds(&points.iter().map(|point| Circle::new(*point, 0.0)).collect::<Vec<_>>())
}

impl<'a> Line<'a> {
    fn new(points: &'a [Point]) -> Self {
        let pieces = (0..points.len().saturating_sub(1)).step_by(8).map(|start| {
            let piece = &points[start..points.len().min(start + 9)];
            (point_bounds(piece), piece)
        });
        Self { bounds: point_bounds(points), pieces: pieces.collect() }
    }

    fn inside(&self, plate: &Rect) -> f64 {
        let pieces = self.pieces.iter().filter(|(bounds, _)| bounds.touches(plate));
        sum(pieces.flat_map(|(_, points)| points.windows(2)).map(|pair| segment_inside(pair[0], pair[1], plate)))
    }
}

struct Placer<'a> {
    table: &'a LabelTable<'a>,
    chosen: &'a [usize],
    circles: Vec<Circle>,
    /// The points of the dashed not-sent ends
    ends: Vec<Circle>,
    /// The exits of the chords of each seat, and those of its widest chord
    exits: Vec<Vec<Circle>>,
    widest: Vec<Vec<Circle>>,
    dashed: Vec<Shapes>,
    lines: Vec<Line<'a>>,
    facts: HashMap<(usize, usize, usize, bool), Rc<Facts>>,
    labels: Vec<Option<SeatLabel>>,
}

/// Each seat label takes the first free candidate (a text in a place) in a fixed order. The places are nine: inward, under, over, left, or right
/// of its pin, then under-right, under-left, over-right, or over-left. The chosen seats place first, then the seats lit by an open thread or by
/// the keyboard focus, then the others; within each group by message count, then the newest, then circle order.
///
/// `previous` has the text and the place of each label that shows now: a label first tries these, so a selection, a focus, or a refresh does not
/// move a valid label. A seat that is not chosen does not keep a label whose plate covers more than 12 px of a chord of another pair that the open
/// thread or the keyboard focus lights: it takes its first free candidate.
///
/// When no candidate is free, the repair step moves the one other (not chosen) label that blocks a candidate to a free candidate of its own, and
/// the seat then takes its first free candidate. When that also fails, the seat tries its candidates again with 2 px times the text scale for the
/// own-pin rule, then from the 16 px pin itself (no rings). A chosen seat that still finds no place shows its one-line whole name inward. Another
/// seat then tries its late texts in the same three ways, and hides its label only when they also find no place.
pub fn place_labels(table: &LabelTable, emphasis: &Emphasis, previous: &[Option<(usize, usize)>]) -> LabelPlaces {
    let Emphasis { chosen, open_chords, open_seats, focus, chord_focus } = emphasis;
    let focused = |chord: &Chord| focus.is_some_and(|seat| chord.has(seat));
    let mut lit: HashSet<usize> = open_seats.clone();
    let mut lit_chords: HashSet<usize> = open_chords.clone();
    lit_chords.extend(chord_focus);
    for (index, chord) in table.chords.iter().enumerate() {
        if open_chords.contains(&index) || focused(chord) {
            lit.extend([chord.seats.0, chord.seats.1]);
        }
        if chord_focus.is_none() && focused(chord) {
            lit_chords.insert(index);
        }
    }
    let mut order: Vec<usize> = (0..table.pins.len()).collect();
    order.sort_by(|a, b| {
        let group = |seat: &usize| {
            let first = chosen.iter().position(|chosen| chosen == seat).unwrap_or(chosen.len());
            (first, !lit.contains(seat), Reverse(table.messages[*seat].0))
        };
        group(a).cmp(&group(b)).then(table.messages[*b].1.total_cmp(&table.messages[*a].1))
    });
    let mut placer = Placer::new(table, chosen);
    for seat in &order {
        let kept = previous.get(*seat).copied().flatten();
        let label = kept.and_then(|kept| placer.kept(*seat, kept, &lit_chords)).or_else(|| placer.place(*seat));
        placer.labels[*seat] = label;
    }
    LabelPlaces { labels: placer.labels, order }
}

impl<'a> Placer<'a> {
    fn new(table: &'a LabelTable<'a>, chosen: &'a [usize]) -> Self {
        let scale = table.scale;
        let mut exits = vec![Vec::new(); table.pins.len()];
        let mut dashed = Vec::new();
        for chord in table.chords {
            let length = chord.table.length();
            if length <= 0.0 {
                continue;
            }
            // The own exits of a seat: its chords from the pin rim, 16 px from the pin center, to 28 px farther, or 40 px at a not-sent end
            // of the chord at that seat, every 4 px, at the rest width plus 2 px at each side.
            for (seat, forward, end) in [(chord.seats.0, true, chord.ends[0]), (chord.seats.1, false, chord.ends[1])] {
                for index in 0..=if end { 10 } else { 7 } {
                    let fraction = (f64::from(16 + 4 * index) * scale / length).min(1.0);
                    let point = curve_point(&chord.table, if forward { fraction } else { 1.0 - fraction });
                    exits[seat].push(Circle::new(point, chord.width / 2.0 + 2.0 * scale));
                }
            }
            // Every all-not-sent chord, its width plus 3 px at each side, for every label.
            if chord.bad {
                let steps = (length / 4.0).ceil().max(1.0) as usize;
                let circle = |index: usize| {
                    let point = curve_point(&chord.table, index as f64 / steps as f64);
                    Circle::new(point, chord.width / 2.0 + 3.0 * scale)
                };
                dashed.push(Shapes::new((0..=steps).map(circle).collect()));
            }
        }
        let widest = |circles: &Vec<Circle>| {
            let top = circles.iter().fold(0f64, |top, circle| top.max(circle.radius));
            circles.iter().filter(|circle| circle.radius >= top - 1e-6).copied().collect()
        };
        let end = |chord: &'a Chord| {
            let radius = chord.end_width / 2.0 + 1.0;
            chord.fails.iter().flatten().map(move |point| Circle::new(*point, radius))
        };
        Self {
            table,
            chosen,
            circles: pin_circles(table.geometry),
            ends: table.chords.iter().flat_map(end).collect(),
            widest: exits.iter().map(widest).collect(),
            exits,
            dashed,
            lines: table.chords.iter().map(|chord| Line::new(&chord.table.points)).collect(),
            facts: HashMap::new(),
            labels: vec![None; table.pins.len()],
        }
    }

    fn text(&self, seat: usize, text: usize) -> &'a LabelText {
        &self.table.pins[seat].texts[text]
    }

    fn candidate(&self, seat: usize, text: usize, place: usize, ring: f64) -> SeatLabel {
        let geometry = self.table.geometry;
        let size = self.text(seat, text);
        let (x, y) = label_place(geometry, geometry.angles[seat], size, place, self.table.scale, ring);
        let area = Rect { left: x - 1.0, top: y, right: x + size.width + 1.0, bottom: y + size.height };
        SeatLabel { area, text, place, ring }
    }

    /// The other labels that touch the box; they are 6 px times the text scale wider at each side.
    fn blockers(&self, seat: usize, area: &Rect) -> Vec<usize> {
        let room = 6.0 * self.table.scale;
        let wide =
            |label: &SeatLabel| Rect { left: label.area.left - room, right: label.area.right + room, ..label.area };
        let labels = self.labels.iter().enumerate();
        let touching =
            labels.filter(|(other, label)| *other != seat && label.is_some_and(|label| hit(&wide(&label), area)));
        touching.map(|(other, _)| other).collect()
    }

    /// The candidate stays 2 px inside the table, off the center disc and the machine band, and touches no pin ring, machine label, not-sent end,
    /// or the key line. Its box is also nearer its own pin circle than every other pin circle by the margin times the text scale or more. Each pin
    /// counts with the largest ring that it can get, so a label keeps its place when its seat lights.
    fn fits(&self, seat: usize, label: &SeatLabel, Rules { margin, shrink }: Rules) -> bool {
        let (geometry, area) = (self.table.geometry, &label.area);
        let (cx, cy) = (geometry.cx, geometry.cy);
        let corners = [area.left, area.right].into_iter().flat_map(|x| [area.top, area.bottom].map(|y| (x, y)));
        let far = corners.fold(0f64, |far, (x, y)| far.max(hypot(&[x - cx, y - cy])));
        let center = near(area, cx, cy);
        let gap = |circle: &Circle| near(area, circle.x, circle.y) - circle.radius + shrink;
        let own = gap(&self.circles[seat]);
        let limit = own + margin * self.table.scale;
        area.left >= 2.0
            && area.top >= 2.0
            && area.right <= geometry.width - 2.0
            && area.bottom <= geometry.height - 2.0
            && !(geometry.has_disc() && center < geometry.disc_radius + 2.0)
            && !(center < geometry.outer + 2.0 && far > geometry.inner - 2.0)
            && !self.table.obstacles.iter().any(|other| hit(area, other))
            && self.circles.iter().all(|circle| near(area, circle.x, circle.y) > circle.radius - shrink - 0.5)
            && self.circles.iter().enumerate().all(|(other, circle)| other == seat || gap(circle) >= limit)
            && self.ends.iter().all(|end| near(area, end.x, end.y) >= end.radius)
    }

    /// A candidate that fits and touches no other label. In the small table (no center disc) a candidate with the stacked fault is not free for a
    /// seat that is not chosen, so such a label hides.
    fn is_free(&self, seat: usize, label: &SeatLabel, rules: Rules) -> bool {
        let may_stack = self.table.geometry.has_disc() || self.chosen.contains(&seat);
        self.fits(seat, label, rules)
            && self.blockers(seat, &label.area).is_empty()
            && (may_stack || !self.is_stacked(seat, &label.area))
    }

    fn facts(&mut self, seat: usize, label: &SeatLabel) -> Rc<Facts> {
        let key = (seat, label.text, label.place, label.ring > 0.0);
        if let Some(facts) = self.facts.get(&key) {
            return facts.clone();
        }
        let area = &label.area;
        let plate = self.text(seat, label.text).plate(area.left + 1.0, area.top);
        let (mut ink, mut heavy, mut covered) = (0.0, false, Vec::new());
        for (index, (line, chord)) in self.lines.iter().zip(self.table.chords).enumerate() {
            if !line.bounds.touches(&plate) {
                continue;
            }
            let inside = line.inside(&plate);
            ink += inside * chord.width * if chord.bad { 3.0 } else { 1.0 };
            if inside > 12.0 * self.table.scale {
                heavy = heavy || chord.width >= 5.0 || !chord.has(seat);
                if !chord.has(seat) {
                    covered.push(index);
                }
            }
        }
        let on_dashed = |shapes: &Shapes| shapes.bounds.touches(area) && Shapes::touch(&shapes.circles, area);
        let facts = Rc::new(Facts {
            ink,
            heavy,
            on_widest: Shapes::touch(&self.widest[seat], area),
            strict: !Shapes::touch(&self.exits[seat], area) && !self.dashed.iter().any(on_dashed),
            covered,
        });
        self.facts.insert(key, facts.clone());
        facts
    }

    /// A shown label of another seat overlaps the box in x by more than 0.5 px with a vertical gap under 12 px, or under 4 px more than the gap of
    /// one of the two labels to its own 16 px pin.
    fn is_stacked(&self, seat: usize, area: &Rect) -> bool {
        let scale = self.table.scale;
        let pin_gap = |seat: usize, area: &Rect| near(area, self.circles[seat].x, self.circles[seat].y) - PIN_RADIUS;
        let own = pin_gap(seat, area);
        self.labels.iter().enumerate().any(|(other, label)| {
            let Some(SeatLabel { area: theirs, .. }) = label else { return false };
            if other == seat || area.right.min(theirs.right) - area.left.max(theirs.left) <= 0.5 {
                return false;
            }
            let gap = (theirs.top - area.bottom).max(area.top - theirs.bottom);
            gap < 12.0 * scale || gap < own.max(pin_gap(other, theirs)) + 4.0 * scale
        })
    }

    /// Stacked, or stray: the center of the box is not 4 px or more nearer its own pin center than each other pin center.
    fn has_fault(&self, seat: usize, area: &Rect) -> bool {
        let (x, y) = ((area.left + area.right) / 2.0, (area.top + area.bottom) / 2.0);
        let distance = |pin: &Circle| hypot(&[x - pin.x, y - pin.y]);
        let mine = distance(&self.circles[seat]);
        let near_other =
            |(other, pin): (usize, &Circle)| other != seat && distance(pin) - mine < 4.0 * self.table.scale;
        self.is_stacked(seat, area) || self.circles.iter().enumerate().any(near_other)
    }

    /// The order of the candidates: the whole names before the cut ones first; then no stacked or stray fault; then a plate that is not heavy; off
    /// the exit of the seat's widest chord; one line before two (and 10 before 7 characters); off the seat's own chord exits and off each
    /// all-not-sent chord; less chord ink under the plate, in steps of 8 px²; and last the order of the nine places.
    fn rank(&mut self, seat: usize, label: &SeatLabel) -> Rank {
        let facts = self.facts(seat, label);
        let is_cut = label.text >= self.table.pins[seat].whole;
        let ink = (facts.ink / 8.0).floor() as i64;
        let fault = self.has_fault(seat, &label.area);
        (is_cut, fault, facts.heavy, facts.on_widest, label.text, !facts.strict, ink, label.place)
    }

    fn ranked(&mut self, seat: usize, texts: std::ops::Range<usize>, ring: f64) -> Vec<SeatLabel> {
        let places = texts.flat_map(|text| (0..PLACES).map(move |place| (text, place)));
        let mut labels: Vec<SeatLabel> = places.map(|(text, place)| self.candidate(seat, text, place, ring)).collect();
        labels.sort_by_cached_key(|label| self.rank(seat, label));
        labels
    }

    fn first_free(&self, seat: usize, options: &[SeatLabel], rules: Rules) -> Option<SeatLabel> {
        options.iter().find(|label| self.is_free(seat, label, rules)).copied()
    }

    /// The texts of the usual passes, and the late ones
    fn texts(&self, seat: usize) -> [std::ops::Range<usize>; 2] {
        let pin = &self.table.pins[seat];
        if self.chosen.contains(&seat) { [0..pin.whole, 0..0] } else { [0..pin.late, pin.late..pin.texts.len()] }
    }

    fn kept(&mut self, seat: usize, (text, place): (usize, usize), lit_chords: &HashSet<usize>) -> Option<SeatLabel> {
        if !self.texts(seat).iter().any(|texts| texts.contains(&text)) {
            return None;
        }
        let label = self.candidate(seat, text, place, PIN_RING);
        let may_cover = self.chosen.contains(&seat);
        let keep = self.is_free(seat, &label, USUAL)
            && (may_cover || !self.facts(seat, &label).covered.iter().any(|chord| lit_chords.contains(chord)));
        keep.then_some(label)
    }

    fn place(&mut self, seat: usize) -> Option<SeatLabel> {
        let [texts, late] = self.texts(seat);
        let options = self.ranked(seat, texts.clone(), PIN_RING);
        let usual = self.first_free(seat, &options, USUAL).or_else(|| self.repair(seat, &options));
        if let Some(label) = usual.or_else(|| self.first_free(seat, &options, CROWDED)) {
            return Some(label);
        }
        let options = self.ranked(seat, texts, 0.0);
        if let Some(label) = self.first_free(seat, &options, NO_RINGS) {
            return Some(label);
        }
        if self.chosen.contains(&seat) {
            return Some(self.candidate(seat, 0, 0, PIN_RING));
        }
        // A short cut is better than a hidden label.
        let options = self.ranked(seat, late.clone(), PIN_RING);
        if let Some(label) = [USUAL, CROWDED].into_iter().find_map(|rules| self.first_free(seat, &options, rules)) {
            return Some(label);
        }
        let options = self.ranked(seat, late, 0.0);
        self.first_free(seat, &options, NO_RINGS)
    }

    fn repair(&mut self, seat: usize, options: &[SeatLabel]) -> Option<SeatLabel> {
        for label in options {
            let blockers = self.blockers(seat, &label.area);
            let [other] = blockers[..] else { continue };
            if self.chosen.contains(&other) || !self.fits(seat, label, USUAL) {
                continue;
            }
            let old = self.labels[other]?;
            self.labels[seat] = Some(*label);
            for moved in self.ranked(other, old.text..old.text + 1, PIN_RING) {
                if !self.is_free(other, &moved, USUAL) {
                    continue;
                }
                self.labels[other] = Some(moved);
                if self.is_free(seat, label, USUAL) {
                    // The move can free a candidate that comes earlier in the order: the seat takes the first free one.
                    return self.first_free(seat, options, USUAL);
                }
                self.labels[other] = Some(old);
            }
            self.labels[seat] = None;
        }
        None
    }
}
