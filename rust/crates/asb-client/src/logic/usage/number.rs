//! The numbers of a usage reply as Python counts with them.

use std::cmp::Ordering;
use std::ffi::c_long;
use std::ops::{Add, AddAssign, Mul, Sub};

use serde_json::Value;

use crate::logic::py;

/// An `int` or a `float`. Python counts exactly with an `int`, and its [`sum`] treats the two kinds in different ways.
#[derive(Clone, Copy, Debug)]
pub enum Number {
    Int(i128),
    Float(f64),
}

impl Number {
    pub const ZERO: Self = Self::Int(0);

    /// `None` for a value that is no number. A bool is not a number.
    pub fn of(value: &Value) -> Option<Self> {
        let float = py::float_of(value)?;
        let whole = match value.as_i64() {
            Some(whole) => Some(whole.into()),
            None if py::is_int(value) => py::str_of(value).parse::<i128>().ok(),
            None => None,
        };
        // JavaScript writes a number from 1e21 up with an exponent, so the engine sends no larger `int`, and no sum or product here overflows.
        Some(whole.filter(|whole| whole.unsigned_abs() < 1 << 80).map_or(Self::Float(float), Self::Int))
    }

    pub fn float(self) -> f64 {
        match self {
            Self::Int(value) => value as f64,
            Self::Float(value) => value,
        }
    }

    /// `self / other`
    pub fn ratio(self, other: Self) -> f64 {
        match (self, other) {
            // Python rounds the exact quotient of two `int` values one time: these are its first bits, and the last one stands for the rest.
            (Self::Int(a), Self::Int(b)) if a > 0 && b > 0 => {
                let (a, b) = (a.unsigned_abs(), b.unsigned_abs());
                let shift = a.leading_zeros();
                let (first, rest) = ((a << shift) / b, (a << shift) % b);
                let more = first.leading_zeros().min(rest.leading_zeros());
                let quotient = (first << more) | ((rest << more) / b) | u128::from((rest << more) % b != 0);
                quotient as f64 / 2f64.powi((shift + more) as i32)
            }
            _ => self.float() / other.float(),
        }
    }

    /// `f"{self:,}"`
    pub fn grouped(self) -> String {
        match self {
            Self::Int(value) => py::group_thousands(&value.to_string()),
            Self::Float(value) => {
                let text = py::float_text(value);
                // `group_thousands` would count the exponent as digits.
                if text.contains('e') { text } else { py::group_thousands(&text) }
            }
        }
    }

    fn with(self, other: Self, whole: fn(i128, i128) -> i128, float: fn(f64, f64) -> f64) -> Self {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => Self::Int(whole(a, b)),
            _ => Self::Float(float(self.float(), other.float())),
        }
    }

    /// `sum` leaves its fast paths at an `int` that the C type cannot hold.
    fn is_large(self) -> bool {
        matches!(self, Self::Int(value) if c_long::try_from(value).is_err())
    }
}

impl Add for Number {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        self.with(other, Add::add, Add::add)
    }
}

impl AddAssign for Number {
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl Sub for Number {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        self.with(other, Sub::sub, Sub::sub)
    }
}

impl Mul for Number {
    type Output = Self;

    fn mul(self, other: Self) -> Self {
        self.with(other, Mul::mul, Mul::mul)
    }
}

/// Python compares an `int` and a `float` by their exact values.
impl Ord for Number {
    fn cmp(&self, other: &Self) -> Ordering {
        match (*self, *other) {
            (Self::Int(a), Self::Int(b)) => a.cmp(&b),
            (Self::Float(a), Self::Float(b)) => a.total_cmp(&b),
            (Self::Int(a), Self::Float(b)) => a.cmp(&(b.floor() as i128)).then(0f64.total_cmp(&(b - b.floor()))),
            (Self::Float(_), Self::Int(_)) => other.cmp(self).reverse(),
        }
    }
}

impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Number {}

/// `sum(numbers)` of Python 3.13. It adds the lost low digits of the floats at the end, but not those of an `int` after a float, and after a large
/// `int` it only adds.
pub fn sum(numbers: impl IntoIterator<Item = Number>) -> Number {
    let (mut total, mut lost, mut only_adds) = (Number::ZERO, 0.0, false);
    let settled = |total: Number, lost: f64| {
        if lost != 0.0 && lost.is_finite() { total + Number::Float(lost) } else { total }
    };
    for number in numbers {
        if number.is_large() {
            total = settled(total, std::mem::take(&mut lost));
            only_adds = true;
        }
        let next = total + number;
        if let (Number::Float(a), Number::Float(b), false) = (total, number, only_adds) {
            let next = a + b;
            lost += if a.abs() >= b.abs() { (a - next) + b } else { (b - next) + a };
        }
        only_adds |= next.is_large();
        total = next;
    }
    settled(total, lost)
}
