//! The count strip and the status bar of the ledger without widgets: places, the cursor, and the texts of the name row.

use super::buckets::{Bucket, message_bucket_partial, message_bucket_readout, message_bucket_tip, message_buckets};
use super::{MessagesReply, Status};
use crate::logic::activity_text::{format_clock, format_day, weekday};
use crate::logic::curve::sum;
use crate::logic::py;
use crate::logic::py::time::local_day;
use crate::logic::row::BadReply;

/// The width of each segment of the status bar, 1 px apart: its share of the width, but at least 2 px, then all of them scaled to fit.
pub fn status_share_sizes(counts: &[usize], width: i32) -> Vec<f64> {
    let total: usize = counts.iter().sum();
    let free = f64::from(width) - (counts.len() as f64 - 1.0);
    let sizes: Vec<f64> = counts.iter().map(|count| (free * *count as f64 / total as f64).max(2.0)).collect();
    let scale = free / sum(sizes.iter().copied());
    sizes.into_iter().map(|size| size * scale).collect()
}

/// `Accepted 465, No receipt 8`
pub fn status_share_label(counts: &[(Status, usize)]) -> String {
    let parts: Vec<_> = counts.iter().map(|(status, count)| format!("{} {count}", status.label())).collect();
    parts.join(", ")
}

/// A key of the strip
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripKey {
    Previous,
    Next,
    First,
    Last,
    Open,
}

/// What a key does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripAction {
    /// The strip does not take the key.
    Unused,
    /// The key is taken, and nothing happens.
    Nothing,
    Open(usize),
    Move(usize),
}

/// The size of the strip and of its pixels
#[derive(Clone, Copy, Debug)]
pub struct StripSize {
    pub width: i32,
    pub text_scale: f64,
    /// Device pixels for each px
    pub factor: i32,
}

impl StripSize {
    /// The center of the device pixel at a value
    pub fn snap(self, value: f64) -> f64 {
        let factor = f64::from(self.factor);
        ((value * factor).floor() + 0.5) / factor
    }
}

/// A text of the name row in its font, with its size in px
pub trait RowText {
    fn width(&self) -> i32;
    fn height(&self) -> i32;
    /// Cuts the text at its end, so that it is not wider than this number of Pango units.
    fn cut(&self, units: i32);
}

/// The texts of the name row, each with its x
pub struct NameRow<T> {
    /// The first and the last bucket name, or only the first one
    pub ends: Vec<(T, f64)>,
    pub caption: Vec<(T, f64)>,
    /// The center of the not-sent dot of the caption
    pub dot_x: Option<f64>,
}

/// The name row while a bucket has the cursor
pub struct Readout<T> {
    /// Empty when the readout needs their room
    pub ends: Vec<(T, f64)>,
    pub text: T,
    pub x: f64,
    pub icon_x: f64,
    /// The size of the chevron. 0 for a bucket that opens nothing.
    pub icon: i32,
}

/// The state of the strip. `inset`, `plot`, and `ticks` have the text scale of the last `set_scale`.
#[derive(Clone, Debug, Default)]
pub struct StripState {
    pub buckets: Vec<Bucket>,
    pub unit: String,
    /// The last bucket is not complete.
    pub is_partial: bool,
    pub hover: Option<usize>,
    /// The bucket of the open time thread
    pub open: Option<usize>,
    /// The cursor came from the keyboard: the tooltip then names Enter.
    pub is_keyboard: bool,
    pub inset: f64,
    pub plot: f64,
    pub ticks: f64,
}

/// The buckets at the ends of the plot have this height less over the zero line (the top and the bottom inset).
const PLOT_RANGE: f64 = 24.0 - 6.0;

impl StripState {
    pub fn set_scale(&mut self, scale: f64) {
        (self.inset, self.plot, self.ticks) = (3.0 * scale, 24.0 * scale, 16.0 * scale);
    }

    pub fn height(&self) -> i32 {
        py::round_half_even(self.plot + self.ticks) as i32
    }

    /// Takes a new reply. The cursor goes.
    pub fn update(&mut self, reply: &MessagesReply) -> Result<(), BadReply> {
        self.unit.clone_from(&reply.unit);
        self.buckets = message_buckets(reply);
        self.is_partial = message_bucket_partial(reply)?;
        self.hover = None;
        Ok(())
    }

    fn unit_word(&self) -> &'static str {
        if self.unit == "hour" { "hour" } else { "day" }
    }

    pub fn accessible_label(&self) -> String {
        format!("Messages per {}", self.unit_word())
    }

    /// A bucket that opens its messages: it has messages, and it is not the open bucket of a time thread.
    pub fn is_target(&self, index: usize) -> bool {
        self.buckets.get(index).is_some_and(|bucket| bucket.count > 0) && self.open != Some(index)
    }

    pub fn x(&self, index: usize, size: StripSize) -> f64 {
        let span = f64::from(size.width) - 2.0 * self.inset;
        let last = self.buckets.len().saturating_sub(1);
        self.inset + if last > 0 { index as f64 * span / last as f64 } else { span / 2.0 }
    }

    pub fn y(&self, count: usize, size: StripSize) -> f64 {
        let largest = self.buckets.iter().map(|bucket| bucket.count).fold(1, usize::max);
        self.plot - self.inset - PLOT_RANGE * size.text_scale * count as f64 / largest as f64
    }

    /// The point of each bucket on the center of a device pixel
    pub fn points(&self, size: StripSize) -> Vec<(f64, f64)> {
        let point =
            |(index, bucket): (usize, &Bucket)| (size.snap(self.x(index, size)), size.snap(self.y(bucket.count, size)));
        self.buckets.iter().enumerate().map(point).collect()
    }

    /// The point of the open bucket or of the cursor
    pub fn point(&self, index: usize, size: StripSize) -> Result<(f64, f64), BadReply> {
        Ok((size.snap(self.x(index, size)), size.snap(self.y(self.bucket(index)?.count, size))))
    }

    /// The bucket at a place. The hit areas split at the midpoints between the buckets, and the first of two equal distances counts.
    pub fn bucket_at(&self, x: f64, size: StripSize) -> Option<usize> {
        let distance = |index: usize| (self.x(index, size) - x).abs();
        (0..self.buckets.len()).reduce(|best, index| if distance(index) < distance(best) { index } else { best })
    }

    fn is_current(&self, index: usize) -> bool {
        self.is_partial && index + 1 == self.buckets.len()
    }

    fn bucket(&self, index: usize) -> Result<Bucket, BadReply> {
        self.buckets.get(index).copied().ok_or_else(|| BadReply("IndexError: list index out of range".into()))
    }

    pub fn tip(&self, index: usize) -> Result<String, BadReply> {
        message_bucket_tip(self.bucket(index)?, &self.unit, self.is_current(index))
    }

    pub fn readout(&self, index: usize) -> Result<String, BadReply> {
        message_bucket_readout(self.bucket(index)?, &self.unit, self.is_current(index))
    }

    /// The accessible description of a bucket at the cursor
    pub fn description(&self, index: usize) -> Result<String, BadReply> {
        let tip = self.tip(index)?;
        Ok(if self.is_target(index) { format!("{tip}. Press Enter to read these messages") } else { tip })
    }

    /// The tooltip of the bucket at the cursor
    pub fn tooltip(&self) -> Result<Option<String>, BadReply> {
        let Some(index) = self.hover else { return Ok(None) };
        let (tip, action) = (self.tip(index)?, if self.is_keyboard { "Press Enter" } else { "Click" });
        Ok(Some(if self.is_target(index) { format!("{tip}\n{action} to read these messages") } else { tip }))
    }

    /// The radius of a not-sent dot: 2 px when two buckets are less than 14 px apart, else 3 px.
    pub fn dot_radius(&self, size: StripSize) -> f64 {
        let pitch = if self.buckets.len() > 1 { self.x(1, size) - self.x(0, size) } else { f64::INFINITY };
        (if pitch < 14.0 * size.text_scale { 2.0 } else { 3.0 }) * size.text_scale
    }

    /// The hover slot of a bucket: from the middle to the bucket before it to the middle to the bucket after it. The first and the last slot end
    /// at the plot edge.
    pub fn slot(&self, index: usize, size: StripSize) -> (f64, f64) {
        let x = self.x(index, size);
        let left = if index > 0 { (self.x(index - 1, size) + x) / 2.0 } else { 0.0 };
        let is_last = index + 1 >= self.buckets.len();
        (left, if is_last { size.width.into() } else { (x + self.x(index + 1, size)) / 2.0 })
    }

    pub fn key(&self, key: StripKey) -> StripAction {
        let Some(last) = self.buckets.len().checked_sub(1) else { return StripAction::Unused };
        StripAction::Move(match (key, self.hover) {
            (StripKey::Open, Some(index)) if self.is_target(index) => return StripAction::Open(index),
            (StripKey::Open, Some(_)) => return StripAction::Nothing,
            (StripKey::Open, None) => return StripAction::Unused,
            (StripKey::First, _) => 0,
            (StripKey::Last, _) | (StripKey::Previous | StripKey::Next, None) => last,
            (StripKey::Previous, Some(index)) => index.saturating_sub(1),
            (StripKey::Next, Some(index)) => (index + 1).min(last),
        })
    }

    /// The names of the first and the last bucket. In 24 hours the first one has its weekday when its bucket is on an earlier day than the last.
    fn end_names(&self) -> Result<Vec<String>, BadReply> {
        let (first, last) = (self.bucket(0)?.start_ms, self.bucket(self.buckets.len() - 1)?.start_ms);
        let mut names = if self.unit == "hour" {
            let mut name = format_clock(first)?;
            if local_day(first)? < local_day(last)? {
                name = format!("{} {name}", weekday(first)?);
            }
            vec![name, format_clock(last)?]
        } else {
            vec![format_day(first)?, format_day(last)?]
        };
        names.truncate(self.buckets.len());
        Ok(names)
    }

    /// The bucket name row. `make` gives a text in the font of 11 px times the text scale. Needs a bucket.
    pub fn names<T: RowText>(&self, size: StripSize, make: impl Fn(&str) -> T) -> Result<NameRow<T>, BadReply> {
        let scale = size.text_scale;
        let mut ends: Vec<(T, f64)> = self.end_names()?.iter().map(|name| (make(name), 0.0)).collect();
        let [(first, _), (last, last_x)] = &mut ends[..] else {
            return Ok(NameRow { ends, caption: Vec::new(), dot_x: None });
        };
        *last_x = f64::from(size.width - last.width());
        // The caption, centered between the names, keeps 12 px from each. When it does not fit, the not-sent part goes first.
        let (left, right, dot) = (f64::from(first.width()) + 12.0 * scale, *last_x - 12.0 * scale, 6.0 * scale);
        let has_not_sent = self.buckets.iter().any(|bucket| bucket.not_sent > 0);
        for with_not_sent in [true, false] {
            if with_not_sent && !has_not_sent {
                continue;
            }
            let mut parts = vec![Some(make(&format!("per {}", self.unit_word())))];
            if with_not_sent {
                // The dot has the place between these two texts.
                parts.extend([Some(make(" · ")), None, Some(make(" not sent"))]);
            }
            let width = |part: &Option<T>| part.as_ref().map_or(dot, |text| f64::from(text.width()));
            let total = sum(parts.iter().map(width));
            if total > right - left {
                continue;
            }
            let (mut x, mut caption, mut dot_x) = (left + (right - left - total) / 2.0, Vec::new(), None);
            for part in parts {
                let width = width(&part);
                match part {
                    Some(text) => caption.push((text, x)),
                    None => dot_x = Some(x + dot / 2.0),
                }
                x += width;
            }
            return Ok(NameRow { ends, caption, dot_x });
        }
        Ok(NameRow { ends, caption: Vec::new(), dot_x: None })
    }

    /// The name row while the bucket has the cursor. The readout keeps 12 px from each end name. When it does not fit, the end names hide, and then
    /// it gets an ellipsis at its end.
    pub fn hover_names<T: RowText>(
        &self,
        index: usize,
        size: StripSize,
        make: impl Fn(&str) -> T,
    ) -> Result<Readout<T>, BadReply> {
        let scale = size.text_scale;
        let ends = self.names(size, &make)?.ends;
        let text = make(&self.readout(index)?);
        // A bucket that opens nothing has no chevron.
        let (icon, gap) =
            if self.is_target(index) { (py::round_half_even(12.0 * scale) as i32, 4.0 * scale) } else { (0, 0.0) };
        let (wide, icon_width) = (f64::from(text.width()), f64::from(icon));
        if let [(first, _), (_, last_x)] = &ends[..] {
            let (left, right) = (f64::from(first.width()) + 12.0 * scale, last_x - 12.0 * scale);
            if wide + gap + icon_width <= right - left {
                let x = left + (right - left - wide - gap - icon_width) / 2.0;
                return Ok(Readout { ends, text, x, icon_x: x + wide + gap, icon });
            }
        }
        let free = f64::from(size.width) - gap - icon_width;
        let mut wide = wide;
        if wide > free {
            text.cut(((free * PANGO_SCALE) as i32).max(1));
            wide = text.width().into();
        }
        let x = (f64::from(size.width) - wide - gap - icon_width) / 2.0;
        Ok(Readout { ends: Vec::new(), text, x, icon_x: x + wide + gap, icon })
    }
}

/// `Pango.SCALE`
const PANGO_SCALE: f64 = 1024.0;
