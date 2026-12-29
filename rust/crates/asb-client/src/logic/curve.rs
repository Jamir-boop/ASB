//! Curves by points, and the `math.hypot` and the `sum` of Python that the places and the colors go through.

use std::hint::black_box;

use super::light::bezier_point;
use super::usage::number::{self, Number};

/// A place in px: x, y.
pub type Point = (f64, f64);

/// `math.hypot(*parts)`, which is also `math.dist(a, b)` of the differences. Python does not use the one of the C library.
pub fn hypot(parts: &[f64]) -> f64 {
    let max = parts.iter().fold(0f64, |max, part| if part.abs() > max { part.abs() } else { max });
    if max.is_infinite() {
        return max;
    }
    if parts.iter().any(|part| part.is_nan()) {
        return f64::NAN;
    }
    if max == 0.0 || parts.len() <= 1 {
        return max;
    }
    if max < f64::MIN_POSITIVE {
        let normal: Vec<f64> = parts.iter().map(|part| part / f64::MIN_POSITIVE).collect();
        return f64::MIN_POSITIVE * hypot(&normal);
    }
    // The power of two that brings the largest part to 0.5 up to 1. A large number has no such factor in one step.
    let exponent = (max.to_bits() >> 52) as i32 - 1022;
    let scale = |value: f64, power: i32| value * two_to(power / 2) * two_to(power - power / 2);
    let square = |value: f64, factor: f64| {
        let product = value * factor;
        (product, value.mul_add(factor, -product))
    };
    let (mut total, mut low_products, mut low_sums) = (1.0, 0.0, 0.0);
    let mut add = |(high, low): (f64, f64)| {
        let sum = total + high;
        low_products += low;
        low_sums += (total - sum) + high;
        total = sum;
        total - 1.0 + (low_products + low_sums)
    };
    let mut squares = 0.0;
    for part in parts {
        let part = scale(part.abs(), -exponent);
        squares = add(square(part, part));
    }
    let root = squares.sqrt();
    let rest = add(square(-root, root));
    scale(root + rest / (2.0 * root), exponent)
}

fn two_to(power: i32) -> f64 {
    f64::from_bits(((power + 1023) as u64) << 52)
}

/// `math.dist(a, b)`
pub fn distance(a: Point, b: Point) -> f64 {
    hypot(&[a.0 - b.0, a.1 - b.1])
}

/// `sum(values)` of floats
pub fn sum(values: impl IntoIterator<Item = f64>) -> f64 {
    number::sum(values.into_iter().map(Number::Float)).float()
}

/// `value ** power` of floats. The compiler makes `x * x` of a power of 2, and the last digit of the C library can differ.
pub fn power(value: f64, power: f64) -> f64 {
    value.powf(black_box(power))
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
        best.min(hypot(&[x - ax - dx * k, y - ay - dy * k]))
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
    let axis = |a: f64, b: f64, t: f64| 3.0 * a * t * power(1.0 - t, 2.0) + 3.0 * b * t * t * (1.0 - t) + power(t, 3.0);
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
