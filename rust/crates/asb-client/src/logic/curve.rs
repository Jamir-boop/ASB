//! Curves by points

use super::light::bezier_point;
use super::usage::number::{self, Number};

/// A place in px: x, y.
pub type Point = (f64, f64);

pub fn distance(a: Point, b: Point) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// `sum(values)` of floats
pub fn sum(values: impl IntoIterator<Item = f64>) -> f64 {
    number::sum(values.into_iter().map(Number::Float)).float()
}

/// A line through points on a curve, with the length up to each point, for positions by arc length.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CurveTable {
    pub points: Vec<Point>,
    pub lengths: Vec<f64>,
}

impl CurveTable {
    /// The length of the whole curve
    pub fn length(&self) -> f64 {
        self.lengths.last().copied().unwrap_or(0.0)
    }
}

/// A quadratic curve as 64 straight pieces.
pub fn curve_table(start: Point, control: Point, end: Point) -> CurveTable {
    const STEPS: usize = 64;
    let points: Vec<Point> =
        (0..=STEPS).map(|index| bezier_point(start, control, end, index as f64 / STEPS as f64)).collect();
    let mut lengths = vec![0.0];
    for pair in points.windows(2) {
        lengths.push(lengths[lengths.len() - 1] + distance(pair[0], pair[1]));
    }
    CurveTable { points, lengths }
}

/// The point at a fraction (0 to 1) of the length.
pub fn curve_point(table: &CurveTable, fraction: f64) -> Point {
    let goal = fraction.clamp(0.0, 1.0) * table.length();
    let Some(index) = (1..table.points.len()).find(|index| table.lengths[*index] >= goal) else {
        return table.points.last().copied().unwrap_or_default();
    };
    let part = table.lengths[index] - table.lengths[index - 1];
    let k = if part > 0.0 { (goal - table.lengths[index - 1]) / part } else { 0.0 };
    let (first, last) = (table.points[index - 1], table.points[index]);
    (first.0 + (last.0 - first.0) * k, first.1 + (last.1 - first.1) * k)
}

/// The distance of a point from the nearest piece of the curve.
pub fn curve_distance(table: &CurveTable, x: f64, y: f64) -> f64 {
    table.points.windows(2).fold(f64::INFINITY, |best, pair| {
        let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
        let (dx, dy) = (bx - ax, by - ay);
        let k = if dx != 0.0 || dy != 0.0 {
            (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        best.min((x - ax - dx * k).hypot(y - ay - dy * k))
    })
}

/// A CSS `cubic-bezier(x1, y1, x2, y2)` at a time from 0 to 1, by 30 halving steps.
pub fn cubic_bezier([x1, y1, x2, y2]: [f64; 4], x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let axis = |a: f64, b: f64, t: f64| 3.0 * a * t * (1.0 - t).powi(2) + 3.0 * b * t * t * (1.0 - t) + t.powi(3);
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..30 {
        let middle = (low + high) / 2.0;
        if axis(x1, x2, middle) < x {
            low = middle;
        } else {
            high = middle;
        }
    }
    axis(y1, y2, (low + high) / 2.0)
}

/// The flight of a message light along its chord
pub fn ease_flight(x: f64) -> f64 {
    cubic_bezier([0.45, 0.0, 0.2, 1.0], x)
}

/// The moves of seats and arcs, the ring of an arrival, and the growth of the usage chart
pub fn ease_bars(x: f64) -> f64 {
    cubic_bezier([0.16, 1.0, 0.3, 1.0], x)
}

/// The tangent at each point of a monotone cubic curve (T3 Code UsageProviderChart, MIT): no overshoot between points.
pub fn monotone_tangents(points: &[Point]) -> Vec<f64> {
    if points.len() < 2 {
        return vec![0.0];
    }
    let slope = |pair: &[Point]| {
        let dx = pair[1].0 - pair[0].0;
        if dx == 0.0 { 0.0 } else { (pair[1].1 - pair[0].1) / dx }
    };
    let slopes: Vec<f64> = points.windows(2).map(slope).collect();
    let mut tangents = vec![slopes[0]];
    tangents.extend(slopes.windows(2).map(|pair| {
        let (previous, following) = (pair[0], pair[1]);
        if previous * following <= 0.0 { 0.0 } else { (previous + following) / 2.0 }
    }));
    tangents.push(slopes[slopes.len() - 1]);
    for (index, slope) in slopes.into_iter().enumerate() {
        if slope == 0.0 {
            tangents[index] = 0.0;
            tangents[index + 1] = 0.0;
            continue;
        }
        let (a, b) = (tangents[index] / slope, tangents[index + 1] / slope);
        let magnitude = a * a + b * b;
        if magnitude > 9.0 {
            let scale = 3.0 / magnitude.sqrt();
            tangents[index] = scale * a * slope;
            tangents[index + 1] = scale * b * slope;
        }
    }
    tangents
}

/// Cubic segments (from, control 1, control 2, to) through the points, with the control points at one third of each step (T3 Code).
pub fn smooth_curve(points: &[Point]) -> Vec<[Point; 4]> {
    let tangents = monotone_tangents(points);
    let segment = |(pair, tangents): (&[Point], &[f64])| {
        let (from, to) = (pair[0], pair[1]);
        let dx = to.0 - from.0;
        [
            from,
            (from.0 + dx / 3.0, from.1 + tangents[0] * dx / 3.0),
            (to.0 - dx / 3.0, to.1 - tangents[1] * dx / 3.0),
            to,
        ]
    };
    points.windows(2).zip(tangents.windows(2)).map(segment).collect()
}
