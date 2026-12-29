//! Pure geometry, state, animation targets, paths, labels, and tooltip layout for `UsageChart`.

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::logic::activity_text::{
    ACTIVITY_MONTHS, Buckets, format_clock, format_day, usage_bucket_progress, usage_first_label, usage_partial_first,
    weekday,
};
use crate::logic::curve::{self, Point};
use crate::logic::py;
use crate::logic::py::time::datetime_at;
use crate::logic::row::BadReply;
use crate::logic::usage::number::{self, Number};
use crate::logic::usage::round::NavKey;
use crate::logic::usage::{Metric, usage_axis, usage_end_label_tops};

pub const CHART_PLOT: f64 = 136.0;
pub const CHART_RING: f64 = 8.0;
pub const CHART_TOTAL: &str = "asb-total";
pub const CHART_LABEL: &str = "Usage over time";
pub const CHART_KEY_WIDTH: f64 = 520.0;

pub fn header_prefix(unit: &str) -> Result<&'static str, BadReply> {
    match unit {
        "hour" => Ok("This hour so far"),
        "day" => Ok("Today so far"),
        "week" => Ok("This week so far"),
        "month" => Ok("This month so far"),
        other => Err(BadReply(format!("KeyError: {}", py::repr_text(other)))),
    }
}

/// Font weight used in chart text measurements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChartWeight {
    Normal,
    Semibold,
    Bold,
}

/// Measured pixel width and height of a chart text layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChartTextSize {
    pub width: i32,
    pub height: i32,
}

/// One series in `UsageChart`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartSeries {
    pub id: String,
    pub label: String,
    pub color: String,
}

/// Tooltip state built by `tip_box`.
#[derive(Clone, Debug, PartialEq)]
pub struct ChartTip {
    pub index: usize,
    pub title: String,
    pub rows: Vec<(String, String)>,
    pub total: f64,
    pub total_text: String,
    pub bounds: [f64; 4],
    pub colors: Vec<String>,
}

/// Result of `end_label_tops`: `(keys, line_ends, label_tops)`.
pub type EndLabelTops = (Vec<String>, Vec<f64>, Vec<f64>);

/// One end label of a wide chart.
#[derive(Clone, Debug, PartialEq)]
pub struct EndLabel {
    pub key: String,
    pub text: String,
    pub left: f64,
    pub top: f64,
    pub width: i32,
    pub height: f64,
}

/// One entry of the key under a narrow chart.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyEntry {
    pub key: String,
    pub name: String,
    pub value: String,
    pub left: f64,
    pub top: f64,
    pub width: f64,
}

/// Header lines and their top-left position.
#[derive(Clone, Debug, PartialEq)]
pub struct HeaderPlace {
    pub lines: Vec<String>,
    pub left: f64,
    pub top: f64,
}

/// Key that controls when `series_paths` rebuilds.
#[derive(Clone, Debug, PartialEq)]
pub struct PathsKey {
    pub width: i32,
    pub progress: f64,
    pub left: f64,
    pub right: f64,
    pub accent: String,
    pub dotted: bool,
}

/// Pure geometric description of one drawn series line and area.
#[derive(Clone, Debug, PartialEq)]
pub struct SeriesPathPlan {
    pub key: String,
    pub color: String,
    /// `Some(point)` when there is only one bucket (a 3 px hollow point, no curve).
    pub single_point: Option<Point>,
    /// Start point and cubic segments of the solid part (buckets before the current bucket).
    pub solid_start: Option<Point>,
    pub solid_segments: Vec<[Point; 4]>,
    /// Total area polygon (only for `CHART_TOTAL` when there are >= 2 buckets): same solid curves, then down to `bottom`.
    pub has_area: bool,
    pub area_end_x: f64,
    pub area_start_x: f64,
    pub area_bottom: f64,
}

/// Pure geometric description of the current (last) bucket of one line.
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentSegmentPlan {
    pub key: String,
    pub color: String,
    pub dash_segment: [Point; 4],
    pub end_point: Point,
    pub ring_radius: f64,
    pub casing_radius: Option<f64>,
}

/// Pure geometric description of a partial first bucket ring.
#[derive(Clone, Debug, PartialEq)]
pub struct FirstRingPlan {
    pub key: String,
    pub color: String,
    pub point: Point,
}

/// All cached path geometry of `UsageChart::series_paths`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChartPathsPlan {
    pub paths: Vec<SeriesPathPlan>,
    pub current: Vec<CurrentSegmentPlan>,
    pub first_rings: Vec<FirstRingPlan>,
    pub dots: Vec<Point>,
}

/// Pure state of `UsageChart`.
#[derive(Clone, Debug, PartialEq)]
pub struct ChartState {
    pub narrow: bool,
    pub series: Vec<ChartSeries>,
    pub bars: Vec<HashMap<String, Number>>,
    pub buckets: Buckets,
    pub sums: Vec<Number>,
    pub step: f64,
    pub axis: Vec<String>,
    pub targets: HashMap<(usize, String), f64>,
    pub starts: HashMap<(usize, String), f64>,
    pub progress: f64,
    pub hover: Option<usize>,
    pub tip: Option<ChartTip>,
    pub pointer: Option<(f64, f64)>,
    pub order: Vec<String>,
    pub paths_key: Option<PathsKey>,
    pub path_builds: usize,
    pub cached_paths: ChartPathsPlan,
    pub text_scale: f64,
    pub label_height: f64,
    pub top: f64,
    pub bottom: f64,
    pub height: f64,
    pub left: f64,
    pub right: f64,
    /// Insertion-ordered `(key, text)` for end labels.
    pub end_texts: Vec<(String, String)>,
    /// Insertion-ordered `(key, name, value)` for the narrow key.
    pub key_values: Vec<(String, String, String)>,
    /// Last accessible label set by `set_hover` (starts as `CHART_LABEL`).
    pub accessible_label: String,
}

impl Default for ChartState {
    fn default() -> Self {
        Self {
            narrow: false,
            series: Vec::new(),
            bars: Vec::new(),
            buckets: Buckets { unit: "day".into(), starts_ms: Vec::new(), first_ms: None, now_ms: None },
            sums: Vec::new(),
            step: 1.0,
            axis: Vec::new(),
            targets: HashMap::new(),
            starts: HashMap::new(),
            progress: 1.0,
            hover: None,
            tip: None,
            pointer: None,
            order: Vec::new(),
            paths_key: None,
            path_builds: 0,
            cached_paths: ChartPathsPlan::default(),
            text_scale: 1.0,
            label_height: 0.0,
            top: 8.0,
            bottom: 8.0 + CHART_PLOT,
            height: 0.0,
            left: 48.0,
            right: 0.0,
            end_texts: Vec::new(),
            key_values: Vec::new(),
            accessible_label: CHART_LABEL.into(),
        }
    }
}

/// View context needed for width/height/scale-dependent pure operations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChartViewport {
    pub width: i32,
    pub height: i32,
    pub scale_factor: i32,
}

/// Outcome of `set_hover`: whether the hover changed and whether the accessible label changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChartHoverChange {
    pub changed: bool,
}

/// Pending data step returned by `prepare_data` so GTK can reset/play its animation before `restore_hover`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingData {
    pub animate: bool,
    pub cursor: Option<usize>,
}

/// Outcome of `set_data`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetDataOutcome {
    pub animate: bool,
    pub hover_changed: bool,
}

/// `values.get(id, 0)`
fn value_of(values: &HashMap<String, Number>, id: &str) -> Number {
    values.get(id).copied().unwrap_or(Number::ZERO)
}

impl ChartState {
    pub fn y(&self, value: f64) -> f64 {
        let denom = if self.axis.is_empty() { 1.0 } else { self.step * self.axis.len() as f64 };
        self.bottom - (self.bottom - self.top) * value / denom
    }

    pub fn gap(&self) -> f64 {
        3.0 + 6.0 * self.text_scale
    }

    pub fn dot_room(&self) -> f64 {
        12.0 * self.text_scale
    }

    pub fn key_top(&self) -> f64 {
        self.height + 8.0
    }

    pub fn key_gutter(&self) -> f64 {
        16.0 * self.text_scale
    }

    pub fn row_height(&self) -> i64 {
        py::round_half_even(18.0 * self.text_scale)
    }

    pub fn plot_right(&self, width: i32) -> f64 {
        f64::from(width) - self.right
    }

    pub fn label_column_width(&self, width: i32) -> f64 {
        if self.narrow {
            f64::from(width) - 16.0 * self.text_scale
        } else {
            self.right - self.gap() - 8.0 * self.text_scale
        }
    }

    pub fn header(&self) -> Result<String, BadReply> {
        let progress = usage_bucket_progress(&self.buckets, self.buckets.now_ms)?;
        let prefix = header_prefix(&self.buckets.unit)?;
        Ok(if progress.is_empty() { prefix.into() } else { format!("{prefix} · {progress}") })
    }

    pub fn header_lines(
        &self,
        width: f64,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<Vec<String>, BadReply> {
        let text = self.header()?;
        let measured = measure(&text, 11.0 * self.text_scale, ChartWeight::Normal, false).width;
        if f64::from(measured) <= width || !text.contains(" · ") {
            return Ok(vec![text]);
        }
        let Some((first, second)) = text.split_once(" · ") else { return Ok(vec![text]) };
        Ok(vec![first.into(), second.into()])
    }

    pub fn header_width(
        &self,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<i32, BadReply> {
        let text = self.header()?;
        let mut widest = 0;
        for part in text.split(" · ") {
            let width = measure(part, 11.0 * self.text_scale, ChartWeight::Normal, false).width;
            if width > widest {
                widest = width;
            }
        }
        Ok(widest)
    }

    pub fn set_text_scale(
        &mut self,
        scale: f64,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<(), BadReply> {
        self.text_scale = scale;
        self.label_height = f64::from(measure("Ag", 11.0 * scale, ChartWeight::Normal, false).height);
        self.top = (self.label_height / 2.0 + CHART_RING).ceil();
        self.bottom = self.top + CHART_PLOT;
        self.height = self.bottom + 6.0 + self.label_height + 6.0 * scale + 2.0;
        self.measure_insets(viewport, format, measure)
    }

    pub fn measure_insets(
        &mut self,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<(), BadReply> {
        let mut max_axis = 0.0f64;
        for label in &self.axis {
            let width = f64::from(measure(label, 11.0 * self.text_scale, ChartWeight::Normal, false).width);
            if width > max_axis {
                max_axis = width;
            }
        }
        self.left = max_axis.ceil() + 8.0 + 8.0 * self.text_scale;
        let labels: HashMap<&str, &str> = self.series.iter().map(|s| (s.id.as_str(), s.label.as_str())).collect();
        self.end_texts.clear();
        self.key_values.clear();
        if let (Some(last_bar), Some(&last_sum)) = (self.bars.last(), self.sums.last())
            && !self.order.is_empty()
        {
            let total_text = format(last_sum.float())?;
            self.end_texts.push((CHART_TOTAL.into(), format!("Total {total_text}")));
            self.key_values.push((CHART_TOTAL.into(), "Total".into(), total_text));
            for key in &self.order {
                let label = labels.get(key.as_str()).copied().unwrap_or("");
                let formatted = format(value_of(last_bar, key).float())?;
                self.end_texts.push((key.clone(), format!("{label} {formatted}")));
                self.key_values.push((key.clone(), label.into(), formatted));
            }
        }
        let mut widths: Vec<i32> = self
            .end_texts
            .iter()
            .map(|(key, text)| {
                let weight = if key == CHART_TOTAL { ChartWeight::Bold } else { ChartWeight::Normal };
                measure(text, 11.0 * self.text_scale, weight, false).width
            })
            .collect();
        if !widths.is_empty() {
            widths.push(self.header_width(measure)?);
        }
        self.right = if let Some(&widest) = widths.iter().max() {
            if self.narrow {
                8.0 * self.text_scale
            } else {
                (self.gap() + self.dot_room() + f64::from(widest) + 8.0 * self.text_scale).ceil()
            }
        } else {
            8.0 * self.text_scale
        };
        self.paths_key = None;
        self.tip = match self.hover {
            Some(index) => Some(self.tip_box(index, viewport, format, measure)?),
            None => None,
        };
        Ok(())
    }

    pub fn key_columns(
        &self,
        width: f64,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> usize {
        let column = (width - 16.0 * self.text_scale - self.key_gutter()) / 2.0;
        for (key, name, value) in &self.key_values {
            let weight = if key == CHART_TOTAL { ChartWeight::Bold } else { ChartWeight::Normal };
            let chars: Vec<char> = name.chars().collect();
            let shortest = if chars.len() <= 4 {
                name.clone()
            } else {
                format!("{}{}…{}{}", chars[0], chars[1], chars[chars.len() - 2], chars[chars.len() - 1])
            };
            let value_width = f64::from(measure(value, 11.0 * self.text_scale, weight, true).width);
            let room = column - 14.0 * self.text_scale - value_width - 8.0;
            let short_width = f64::from(measure(&shortest, 11.0 * self.text_scale, weight, false).width);
            if short_width > room {
                return 1;
            }
        }
        2
    }

    pub fn height_for(
        &self,
        width: i32,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<f64, BadReply> {
        let width_f = f64::from(width);
        if !self.end_texts.is_empty() && width >= 0 && width_f < CHART_KEY_WIDTH * self.text_scale {
            let columns = self.key_columns(width_f, measure);
            let lines = self.header_lines(width_f - 16.0 * self.text_scale, measure)?.len();
            let rows = self.end_texts.len().div_ceil(columns);
            return Ok((self.key_top()
                + lines as f64 * self.label_height
                + 4.0
                + rows as f64 * self.row_height() as f64
                + CHART_RING)
                .ceil());
        }
        Ok(self.height)
    }

    /// Handles allocation width change; returns true if `narrow` changed and insets were remeasured.
    pub fn size_allocate(
        &mut self,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<bool, BadReply> {
        let narrow = f64::from(viewport.width) < CHART_KEY_WIDTH * self.text_scale;
        if narrow != self.narrow {
            self.narrow = narrow;
            self.measure_insets(viewport, format, measure)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// First half of `set_data`: updates series, bars, buckets, axis, targets, starts, order, and insets.
    /// The caller resets the animation, sets `progress`, starts the animation if `animate`, and calls `restore_hover`.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_data(
        &mut self,
        series: Vec<ChartSeries>,
        bars: Vec<HashMap<String, Number>>,
        buckets: Buckets,
        metric: Metric,
        animate: bool,
        has_focus: bool,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<PendingData, BadReply> {
        let cursor = if has_focus { self.hover } else { None };
        let shown: Option<HashMap<(usize, String), f64>> = if buckets.starts_ms == self.buckets.starts_ms {
            Some(self.targets.keys().map(|(index, key)| ((*index, key.clone()), self.value_y(*index, key))).collect())
        } else {
            None
        };
        self.series = series;
        self.bars = bars;
        self.buckets = buckets;
        self.sums =
            self.bars.iter().map(|bar| number::sum(self.series.iter().map(|item| value_of(bar, &item.id)))).collect();
        let largest = self.sums.iter().copied().max().unwrap_or(Number::ZERO);
        let (step, axis) = usage_axis(largest.float(), metric)?;
        self.step = step;
        self.axis = axis;

        // Preserve insertion order of unique series keys as Python dict comprehension does.
        let mut total_order: Vec<String> = Vec::new();
        let mut totals: HashMap<String, Number> = HashMap::new();
        for item in &self.series {
            let total = number::sum(self.bars.iter().map(|bar| value_of(bar, &item.id)));
            if !totals.contains_key(&item.id) {
                total_order.push(item.id.clone());
            }
            totals.insert(item.id.clone(), total);
        }

        self.targets.clear();
        for (index, bar) in self.bars.iter().enumerate() {
            for key in &total_order {
                if value_of(&totals, key) > Number::ZERO {
                    self.targets.insert((index, key.clone()), self.y(value_of(bar, key).float()));
                }
            }
        }
        if !self.targets.is_empty() {
            for (index, &value) in self.sums.iter().enumerate() {
                self.targets.insert((index, CHART_TOTAL.into()), self.y(value.float()));
            }
        }

        let animate = animate && shown.is_some();
        self.starts = if animate {
            let shown = shown.as_ref();
            self.targets
                .keys()
                .map(|point| (point.clone(), shown.and_then(|map| map.get(point).copied()).unwrap_or(self.bottom)))
                .collect()
        } else {
            self.targets.clone()
        };

        let mut order: Vec<String> =
            total_order.into_iter().filter(|key| value_of(&totals, key) > Number::ZERO).collect();
        order.sort_by_key(|key| Reverse(value_of(&totals, key)));
        self.order = order;

        self.hover = None;
        self.measure_insets(viewport, format, measure)?;
        Ok(PendingData { animate, cursor })
    }

    /// Second half of `set_data`: restores pointer or keyboard hover after the animation has been reset/started.
    pub fn restore_hover(
        &mut self,
        cursor: Option<usize>,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<bool, BadReply> {
        if let Some((x, y)) = self.pointer {
            let hit = self.bar_at(x, y, viewport.width);
            Ok(self.set_hover(hit, viewport, format, measure)?.changed)
        } else if let Some(cursor) = cursor
            && !self.bars.is_empty()
        {
            let target = cursor.min(self.bars.len() - 1);
            Ok(self.set_hover(Some(target), viewport, format, measure)?.changed)
        } else {
            Ok(false)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_data(
        &mut self,
        series: Vec<ChartSeries>,
        bars: Vec<HashMap<String, Number>>,
        buckets: Buckets,
        metric: Metric,
        animate: bool,
        has_focus: bool,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<SetDataOutcome, BadReply> {
        let pending =
            self.prepare_data(series, bars, buckets, metric, animate, has_focus, viewport, format, measure)?;
        self.progress = if pending.animate { 0.0 } else { 1.0 };
        let hover_changed = self.restore_hover(pending.cursor, viewport, format, measure)?;
        Ok(SetDataOutcome { animate: pending.animate, hover_changed })
    }

    /// Updates `now_ms`. Returns true if the header text changed (and insets were remeasured).
    pub fn set_now(
        &mut self,
        now_ms: Option<f64>,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<bool, BadReply> {
        if now_ms == self.buckets.now_ms {
            return Ok(false);
        }
        let previous = self.header()?;
        self.buckets.now_ms = now_ms;
        if self.header()? != previous {
            self.measure_insets(viewport, format, measure)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn value_y(&self, index: usize, key: &str) -> f64 {
        let start = self.starts.get(&(index, key.to_owned())).copied().unwrap_or(self.bottom);
        let target = self.targets.get(&(index, key.to_owned())).copied().unwrap_or(self.bottom);
        start + (target - start) * self.progress
    }

    pub fn advance(&mut self, value: f64) {
        self.progress = curve::ease_bars(value);
    }

    pub fn centers(&self, width: i32) -> Vec<f64> {
        let count = self.bars.len();
        let right = self.plot_right(width);
        if count == 0 {
            return Vec::new();
        }
        if count == 1 {
            return vec![(self.left + right) / 2.0];
        }
        (0..count).map(|index| self.left + index as f64 * (right - self.left) / (count - 1) as f64).collect()
    }

    pub fn end_label_tops(
        &self,
        width: i32,
        final_pos: bool,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<EndLabelTops, BadReply> {
        if self.end_texts.is_empty() || self.narrow {
            return Ok((Vec::new(), Vec::new(), Vec::new()));
        }
        let Some(last) = self.bars.len().checked_sub(1) else {
            return Ok((Vec::new(), Vec::new(), Vec::new()));
        };
        let keys: Vec<String> = self.end_texts.iter().map(|(key, _)| key.clone()).collect();
        let ends: Vec<f64> = keys
            .iter()
            .map(|key| {
                if final_pos {
                    self.targets.get(&(last, key.clone())).copied().unwrap_or(self.bottom)
                } else {
                    self.value_y(last, key)
                }
            })
            .collect();
        let height = self.label_height;
        let header_lines = self.header_lines(self.label_column_width(width), measure)?.len();
        let top = self.top.max(CHART_RING + header_lines as f64 * height + 4.0);
        let mut tops = usage_end_label_tops(&ends, height, top, self.bottom);
        for (index, &end) in ends.iter().enumerate() {
            let at = end - height / 2.0;
            let diff = (tops[index] - at).abs();
            if diff > 0.0
                && diff < 6.0
                && top <= at
                && at <= self.bottom - height
                && tops.iter().enumerate().all(|(pos, &other)| pos == index || (at - other).abs() >= height + 2.0)
            {
                tops[index] = at;
            }
        }
        Ok((keys, ends, tops))
    }

    pub fn dotted_ends(
        &self,
        width: i32,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<bool, BadReply> {
        let (_keys, ends, tops) = self.end_label_tops(width, true, measure)?;
        let count =
            ends.iter().zip(&tops).filter(|&(&end, &top)| (top + self.label_height / 2.0 - end).abs() >= 6.0).count();
        Ok(count >= 2)
    }

    pub fn end_labels(
        &self,
        width: i32,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<Vec<EndLabel>, BadReply> {
        let (keys, _ends, tops) = self.end_label_tops(width, false, measure)?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let centers = self.centers(width);
        let last_x = centers.last().copied().unwrap_or(0.0);
        let dotted = self.dotted_ends(width, measure)?;
        let left = last_x + self.gap() + if dotted { self.dot_room() } else { 0.0 };
        let texts: HashMap<&str, &str> = self.end_texts.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let mut out = Vec::with_capacity(keys.len());
        for (key, top) in keys.into_iter().zip(tops) {
            let text = texts.get(key.as_str()).copied().unwrap_or("");
            let weight = if key == CHART_TOTAL { ChartWeight::Bold } else { ChartWeight::Normal };
            let text_width = measure(text, 11.0 * self.text_scale, weight, false).width;
            out.push(EndLabel { key, text: text.into(), left, top, width: text_width, height: self.label_height });
        }
        Ok(out)
    }

    pub fn key_entries(
        &self,
        width: i32,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<Vec<KeyEntry>, BadReply> {
        if !self.narrow {
            return Ok(Vec::new());
        }
        let inner = self.label_column_width(width);
        let columns = self.key_columns(f64::from(width), measure);
        let row = self.row_height() as f64;
        let entry_width = if columns == 2 { (inner - self.key_gutter()) / 2.0 } else { inner };
        let top = self.key_top() + self.header_lines(inner, measure)?.len() as f64 * self.label_height + 4.0;
        let entries = self
            .key_values
            .iter()
            .enumerate()
            .map(|(index, (key, name, value))| KeyEntry {
                key: key.clone(),
                name: name.clone(),
                value: value.clone(),
                left: 8.0 * self.text_scale + (index % columns) as f64 * (entry_width + self.key_gutter()),
                top: top + (index / columns) as f64 * row,
                width: entry_width,
            })
            .collect();
        Ok(entries)
    }

    pub fn header_place(
        &self,
        width: i32,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<Option<HeaderPlace>, BadReply> {
        let lines = self.header_lines(self.label_column_width(width), measure)?;
        let labels = self.end_labels(width, measure)?;
        if !labels.is_empty() {
            let min_top = labels.iter().map(|label| label.top).fold(f64::INFINITY, f64::min);
            let last_x = self.centers(width).last().copied().unwrap_or(0.0);
            let top = min_top - 4.0 - lines.len() as f64 * self.label_height;
            return Ok(Some(HeaderPlace { lines, left: last_x + self.gap(), top }));
        }
        if !self.key_entries(width, measure)?.is_empty() {
            return Ok(Some(HeaderPlace { lines, left: 8.0 * self.text_scale, top: self.key_top() }));
        }
        Ok(None)
    }

    pub fn bar_at(&self, x: f64, y: f64, width: i32) -> Option<usize> {
        if self.bars.is_empty() || !(self.top <= y && y <= self.bottom) || !(self.left <= x && x <= f64::from(width)) {
            return None;
        }
        let centers = self.centers(width);
        let mut best_index = None;
        let mut best_dist = f64::INFINITY;
        for (index, &center) in centers.iter().enumerate() {
            let dist = (center - x).abs();
            if dist < best_dist {
                best_dist = dist;
                best_index = Some(index);
            }
        }
        best_index
    }

    pub fn set_hover(
        &mut self,
        index: Option<usize>,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<ChartHoverChange, BadReply> {
        if index == self.hover {
            return Ok(ChartHoverChange { changed: false });
        }
        self.hover = index;
        self.tip = match index {
            Some(index) => Some(self.tip_box(index, viewport, format, measure)?),
            None => None,
        };
        self.accessible_label = match &self.tip {
            None => CHART_LABEL.into(),
            Some(tip) => {
                let mut parts = Vec::with_capacity(tip.rows.len() + 1);
                parts.push(format!("{}: Total {}", tip.title, tip.total_text));
                for (label, text) in &tip.rows {
                    parts.push(format!("{label} {text}"));
                }
                parts.join(", ")
            }
        };
        Ok(ChartHoverChange { changed: true })
    }

    pub fn pointer_motion(
        &mut self,
        x: f64,
        y: f64,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<ChartHoverChange, BadReply> {
        self.pointer = Some((x, y));
        let hit = self.bar_at(x, y, viewport.width);
        self.set_hover(hit, viewport, format, measure)
    }

    pub fn pointer_leave(
        &mut self,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<ChartHoverChange, BadReply> {
        self.pointer = None;
        self.set_hover(None, viewport, format, measure)
    }

    pub fn focus_leave(
        &mut self,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<ChartHoverChange, BadReply> {
        if self.pointer.is_none() {
            self.set_hover(None, viewport, format, measure)
        } else {
            Ok(ChartHoverChange { changed: false })
        }
    }

    pub fn key_step(
        &mut self,
        key: NavKey,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<Option<ChartHoverChange>, BadReply> {
        let Some(last) = self.bars.len().checked_sub(1) else {
            return Ok(None);
        };
        let index = match key {
            NavKey::Home => 0,
            NavKey::End => last,
            NavKey::Left | NavKey::Right => {
                let step: isize = if key == NavKey::Right { 1 } else { -1 };
                match self.hover {
                    None => last,
                    Some(current) => (current as isize + step).clamp(0, last as isize) as usize,
                }
            }
        };
        Ok(Some(self.set_hover(Some(index), viewport, format, measure)?))
    }

    pub fn tip_box(
        &self,
        index: usize,
        viewport: ChartViewport,
        format: &dyn Fn(f64) -> Result<String, BadReply>,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<ChartTip, BadReply> {
        let bar = self.bars.get(index).ok_or_else(|| BadReply("IndexError: list index out of range".into()))?;
        let mut sorted: Vec<&ChartSeries> = self.series.iter().collect();
        sorted.sort_by_key(|item| Reverse(value_of(bar, &item.id)));
        let mut rows: Vec<(String, String, String)> = Vec::with_capacity(sorted.len());
        for item in sorted {
            let text = format(value_of(bar, &item.id).float())?;
            rows.push((item.label.clone(), text, item.color.clone()));
        }
        let full = if index + 1 == self.bars.len() { self.header()? } else { self.full_label(index)? };
        let size12 = 12.0 * self.text_scale;
        let title_size = measure(&full, size12, ChartWeight::Semibold, false);
        let total_value =
            self.sums.get(index).ok_or_else(|| BadReply("IndexError: list index out of range".into()))?.float();
        let total_text = format(total_value)?;

        let total_name_w = f64::from(measure("Total", size12, ChartWeight::Normal, false).width);
        let total_val_w = f64::from(measure(&total_text, size12, ChartWeight::Normal, true).width);
        let mut max_line = total_name_w + 8.0 + 12.0 + total_val_w + 16.0 * self.text_scale;
        for (label, text, _) in &rows {
            let nw = f64::from(measure(label, size12, ChartWeight::Normal, false).width);
            let vw = f64::from(measure(text, size12, ChartWeight::Normal, true).width);
            let line = nw + 8.0 + 12.0 + vw + 16.0 * self.text_scale;
            if line > max_line {
                max_line = line;
            }
        }
        let box_width = 150.0f64.max(22.0 + max_line.max(f64::from(title_size.width)));
        let box_height = 2.0
            + 16.0
            + f64::from(title_size.height)
            + 4.0
            + (self.row_height() * (rows.len() as i64 + 1)) as f64
            + 9.0;
        let centers = self.centers(viewport.width);
        let x = centers.get(index).copied().ok_or_else(|| BadReply("IndexError: list index out of range".into()))?;
        let right_side = index + 2 < self.bars.len() && self.plot_right(viewport.width) - x > x - self.left;
        let mut left = if right_side { x + 12.0 } else { x - 12.0 - box_width };
        left = 6.0f64.max(left.min(f64::from(viewport.width) - box_width - 6.0));
        let chart_h = self.height.max(f64::from(viewport.height));
        let mut top = 6.0f64.max((self.y(total_value) - box_height / 2.0).min(chart_h - box_height - 6.0));
        // The 1 px edge of the box lies on whole device pixels.
        let scale = f64::from(viewport.scale_factor);
        left = py::round_half_even(left * scale) as f64 / scale;
        top = py::round_half_even(top * scale) as f64 / scale;
        let box_width = (box_width * scale).ceil() / scale;
        let box_height = (box_height * scale).ceil() / scale;
        Ok(ChartTip {
            index,
            title: full,
            rows: rows.iter().map(|(label, text, _)| (label.clone(), text.clone())).collect(),
            total: total_value,
            total_text,
            bounds: [left, top, box_width, box_height],
            colors: rows.into_iter().map(|(_, _, color)| color).collect(),
        })
    }

    pub fn label_step(&self) -> usize {
        let count = self.bars.len();
        match self.buckets.unit.as_str() {
            "month" => {
                if count <= 12 {
                    1
                } else if count <= 36 {
                    3
                } else {
                    12
                }
            }
            "week" => {
                if count <= 8 {
                    1
                } else if count <= 52 {
                    4
                } else {
                    8
                }
            }
            "hour" => 3,
            _ => {
                if count <= 7 {
                    1
                } else if count <= 31 {
                    5
                } else {
                    15
                }
            }
        }
    }

    pub fn full_label(&self, index: usize) -> Result<String, BadReply> {
        if index == 0 && usage_partial_first(&self.buckets)? {
            return usage_first_label(&self.buckets);
        }
        let &ms =
            self.buckets.starts_ms.get(index).ok_or_else(|| BadReply("IndexError: list index out of range".into()))?;
        match self.buckets.unit.as_str() {
            "week" => Ok(format!("Week of {}", format_day(ms)?)),
            "month" => {
                let month = datetime_at(ms)?;
                let name = ACTIVITY_MONTHS.get(month.month as usize).copied().unwrap_or("");
                Ok(format!("{name} {}", month.year))
            }
            "hour" => Ok(format!("{} {}", weekday(ms)?, format_clock(ms)?)),
            _ => format_day(ms),
        }
    }

    pub fn colors<'a>(&'a self, accent: &'a str) -> HashMap<&'a str, &'a str> {
        let mut map: HashMap<&'a str, &'a str> =
            self.series.iter().map(|item| (item.id.as_str(), item.color.as_str())).collect();
        map.insert(CHART_TOTAL, accent);
        map
    }

    pub fn lines(&self) -> Vec<&str> {
        if self.order.is_empty() {
            return Vec::new();
        }
        let mut lines: Vec<&str> = self.order.iter().map(String::as_str).collect();
        lines.push(CHART_TOTAL);
        lines
    }

    /// Rebuilds the cached path geometry only when `PathsKey` changes. Returns whether it rebuilt.
    pub fn ensure_paths(
        &mut self,
        width: i32,
        accent: &str,
        measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
    ) -> Result<bool, BadReply> {
        let dotted = self.dotted_ends(width, measure)?;
        let key = PathsKey {
            width,
            progress: self.progress,
            left: self.left,
            right: self.right,
            accent: accent.into(),
            dotted,
        };
        if self.paths_key.as_ref() == Some(&key) {
            return Ok(false);
        }
        self.paths_key = Some(key);
        self.path_builds += 1;

        let centers = self.centers(width);
        let partial = usage_partial_first(&self.buckets)?;
        let colors = self.colors(accent);
        let line_keys: Vec<String> = self.lines().into_iter().map(str::to_owned).collect();

        let mut paths = Vec::new();
        let mut raw_current: Vec<(String, String, [Point; 4], Point)> = Vec::new();
        let mut first_rings = Vec::new();
        let mut dots = Vec::new();

        for series in line_keys {
            let color = colors.get(series.as_str()).copied().unwrap_or(accent).to_owned();
            let points: Vec<Point> =
                centers.iter().enumerate().map(|(index, &x)| (x, self.value_y(index, &series))).collect();
            if points.len() == 1 {
                paths.push(SeriesPathPlan {
                    key: series,
                    color,
                    single_point: Some(points[0]),
                    solid_start: None,
                    solid_segments: Vec::new(),
                    has_area: false,
                    area_end_x: 0.0,
                    area_start_x: 0.0,
                    area_bottom: self.bottom,
                });
                continue;
            }
            if points.is_empty() {
                continue;
            }
            let segments = curve::smooth_curve(&points);
            let solid_len = segments.len().saturating_sub(1);
            let solid_segments = segments[..solid_len].to_vec();
            let dash_segment = segments[segments.len() - 1];
            let end = dash_segment[3];

            if partial {
                first_rings.push(FirstRingPlan { key: series.clone(), color: color.clone(), point: points[0] });
            }
            let start_idx = usize::from(partial);
            let complete = &points[start_idx..points.len() - 1];
            if series == CHART_TOTAL && points.len() <= 12 && !complete.is_empty() {
                dots.extend_from_slice(complete);
            }
            let is_total = series == CHART_TOTAL;
            paths.push(SeriesPathPlan {
                key: series.clone(),
                color: color.clone(),
                single_point: None,
                solid_start: Some(points[0]),
                solid_segments,
                has_area: is_total,
                area_end_x: points[points.len() - 2].0,
                area_start_x: points[0].0,
                area_bottom: self.bottom,
            });
            raw_current.push((series, color, dash_segment, end));
        }

        let ends: Vec<(String, Point)> = raw_current.iter().map(|(series, _, _, end)| (series.clone(), *end)).collect();
        let mut current = Vec::with_capacity(raw_current.len());
        for (series, color, dash_segment, end) in raw_current {
            let close = ends.iter().any(|(other, point)| *other != series && curve::distance(end, *point) < 8.0);
            let small = dotted && series != CHART_TOTAL;
            let ring_radius = if small {
                1.25
            } else if close {
                2.5
            } else {
                3.0
            };
            let casing_radius = if close || small { Some(ring_radius + 0.75 + 1.0) } else { None };
            current.push(CurrentSegmentPlan {
                key: series,
                color,
                dash_segment,
                end_point: end,
                ring_radius,
                casing_radius,
            });
        }

        self.cached_paths = ChartPathsPlan { paths, current, first_rings, dots };
        Ok(true)
    }

    /// Inner edge of the focus ring: plot and drawn label boxes, 6 px out.
    pub fn ring_box(&self, width: i32, drawn: &[[f64; 4]]) -> [f64; 4] {
        let mut left = self.left;
        let mut top = self.top;
        let mut right = self.plot_right(width);
        let mut bottom = self.bottom;
        for &[b0, b1, b2, b3] in drawn {
            if b0 < left {
                left = b0;
            }
            if b1 < top {
                top = b1;
            }
            if b2 > right {
                right = b2;
            }
            if b3 > bottom {
                bottom = b3;
            }
        }
        [left - 6.0, top - 6.0, right + 6.0, bottom + 6.0]
    }
}
