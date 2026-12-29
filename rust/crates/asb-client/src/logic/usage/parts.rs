//! Pure layout and geometry for the small usage widgets: `UsageBar`, `FactsLabel`, `KeyLineLayout`, and `UsageRowLayout`.

use crate::logic::py;
use crate::logic::usage::facts_lines;
use crate::logic::usage::number::{self, Number};

/// One segment of a [`BarState`].
#[derive(Clone, Debug, PartialEq)]
pub struct BarSegment {
    pub value: Number,
    pub color: String,
    pub tip: Option<String>,
}

/// The pure state of `UsageBar`: filtered positive segments, clamped fraction, and smallest fill.
#[derive(Clone, Debug, PartialEq)]
pub struct BarState {
    pub segments: Vec<BarSegment>,
    pub fraction: f64,
    pub least: f64,
}

impl Default for BarState {
    fn default() -> Self {
        Self { segments: Vec::new(), fraction: 1.0, least: 0.0 }
    }
}

/// One rectangle of a drawn bar: `(x, width)` in px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarRect {
    pub x: f64,
    pub width: f64,
}

/// The rectangles that `UsageBar::snapshot` draws at a width.
#[derive(Clone, Debug, PartialEq)]
pub struct BarLayout {
    pub track: Option<BarRect>,
    pub clipped: bool,
    pub segments: Vec<BarRect>,
}

impl BarState {
    pub fn new(least: f64) -> Self {
        Self { segments: Vec::new(), fraction: 1.0, least }
    }

    /// Drops segments with value 0 or less and clamps the fraction to 0..=1.
    pub fn set_segments(&mut self, segments: impl IntoIterator<Item = BarSegment>, fraction: f64) {
        self.segments = segments.into_iter().filter(|segment| segment.value > Number::ZERO).collect();
        self.fraction = clamp_unit(fraction);
    }

    pub fn has_any_tip(&self) -> bool {
        self.segments.iter().any(|segment| segment.tip.as_deref().is_some_and(|tip| !tip.is_empty()))
    }

    /// The width of the filled part: its share of `width`, and at least `least` px for a share above 0.
    pub fn filled(&self, width: f64) -> f64 {
        let floor = if self.fraction > 0.0 && !self.segments.is_empty() { self.least } else { 0.0 };
        width.min((width * self.fraction).max(floor))
    }

    /// The index of the segment under `x`, or `None`.
    pub fn segment_at(&self, width: f64, x: f64) -> Option<usize> {
        let total = number::sum(self.segments.iter().map(|segment| segment.value)).float();
        let room = self.filled(width) - (self.segments.len() as f64 - 1.0);
        let mut left = 0.0;
        for (index, segment) in self.segments.iter().enumerate() {
            let size = if total != 0.0 { room * segment.value.float() / total } else { 0.0 };
            if left <= x && x < left + size {
                return Some(index);
            }
            left += size + 1.0;
        }
        None
    }

    /// The track and segment rectangles at `width`.
    pub fn layout(&self, width: f64, has_track: bool) -> BarLayout {
        let filled = self.filled(width);
        let track = has_track.then(|| {
            let gap = if !self.segments.is_empty() && self.fraction > 0.0 { 1.0 } else { 0.0 };
            let start = width.min(filled + gap);
            BarRect { x: start, width: width - start }
        });
        let total = number::sum(self.segments.iter().map(|segment| segment.value)).float();
        let room = filled - (self.segments.len() as f64 - 1.0);
        if total == 0.0 || room <= 0.0 {
            return BarLayout { track, clipped: false, segments: Vec::new() };
        }
        let mut segments = Vec::with_capacity(self.segments.len());
        let mut x = 0.0;
        for segment in &self.segments {
            let size = room * segment.value.float() / total;
            segments.push(BarRect { x, width: size });
            x += size + 1.0;
        }
        BarLayout { track, clipped: has_track, segments }
    }
}

fn clamp_unit(value: f64) -> f64 {
    // Python `max(0, min(1, x))`: -0.0 becomes +0.0.
    let capped = if value < 1.0 { value } else { 1.0 };
    if capped > 0.0 { capped } else { 0.0 }
}

/// Splits plain text on ` · ` and keeps the words of each fact together with no-break spaces.
pub fn split_facts(text: &str) -> Vec<String> {
    if text.is_empty() { Vec::new() } else { text.split(" · ").map(|fact| fact.replace(' ', "\u{00a0}")).collect() }
}

/// The plain text of `FactsLabel::label`: normal spaces, joined by ` · `.
pub fn plain_facts(facts: &[String]) -> String {
    facts.iter().map(|fact| fact.replace('\u{00a0}', " ")).collect::<Vec<_>>().join(" · ")
}

/// The text of `FactsLabel` at `width` (`< 0` gives one unbroken line).
pub fn facts_text_for(facts: &[String], width: f64, width_of: impl Fn(&str) -> f64) -> String {
    if width < 0.0 {
        return facts.join(" · ");
    }
    let refs: Vec<&str> = facts.iter().map(String::as_str).collect();
    facts_lines(&refs, width, width_of).join("\n")
}

/// One visible child of `KeyLineLayout`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyChild {
    pub index: usize,
    pub min_width: i32,
    pub natural_width: i32,
    pub natural_height: i32,
}

/// One wrapped line of keys: child indices into the input slice, and total natural width.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyLine {
    pub children: Vec<usize>,
    pub width: i32,
}

/// The placed rectangle of one key child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyPlacement {
    pub index: usize,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Wraps visible keys into lines of at most `width` px (`< 0` puts all keys on one line).
pub fn key_lines(children: &[KeyChild], width: i32, column: i32) -> Vec<KeyLine> {
    let mut lines: Vec<KeyLine> = Vec::new();
    for (position, child) in children.iter().enumerate() {
        if let Some(last) = lines.last_mut()
            && (width < 0 || last.width + column + child.natural_width <= width)
        {
            last.children.push(position);
            last.width += column + child.natural_width;
        } else {
            lines.push(KeyLine { children: vec![position], width: child.natural_width });
        }
    }
    lines
}

/// Horizontal measure of `KeyLineLayout`: `(minimum, natural)`.
pub fn key_lines_measure_horizontal(children: &[KeyChild], column: i32) -> (i32, i32) {
    let minimum = children.iter().map(|child| child.min_width).max().unwrap_or(0);
    let natural: i32 = children.iter().map(|child| child.natural_width).sum::<i32>()
        + column * (children.len().saturating_sub(1) as i32);
    (minimum, minimum.max(natural))
}

/// Vertical measure of `KeyLineLayout` at `for_size`: `(minimum, natural)`.
pub fn key_lines_measure_vertical(children: &[KeyChild], for_size: i32, column: i32, row: i32) -> (i32, i32) {
    let lines = key_lines(children, for_size, column);
    let sum_heights: i32 =
        lines.iter().map(|line| line.children.iter().map(|&pos| children[pos].natural_height).max().unwrap_or(0)).sum();
    let height = sum_heights + row * (lines.len().saturating_sub(1) as i32);
    (height, height)
}

/// Placement of each visible key child at `width`.
pub fn key_lines_allocate(children: &[KeyChild], width: i32, column: i32, row: i32) -> Vec<KeyPlacement> {
    let lines = key_lines(children, width, column);
    let mut placements = Vec::with_capacity(children.len());
    let mut y = 0;
    for line in lines {
        let mut x = f64::from(width - line.width) / 2.0;
        let height = line.children.iter().map(|&pos| children[pos].natural_height).max().unwrap_or(0);
        for pos in line.children {
            let child = children[pos];
            placements.push(KeyPlacement {
                index: child.index,
                x: py::round_half_even(x.max(0.0)) as i32,
                y,
                width: child.natural_width.min(width),
                height,
            });
            x += f64::from(child.natural_width + column);
        }
        y += height + row;
    }
    placements
}

/// Inputs to `UsageRowLayout::widths`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowWidthsInput {
    pub small: bool,
    pub scale: f64,
    pub slot_natural: f64,
    pub value_width: f64,
    pub share_zeros_width: f64,
    pub share_natural: f64,
}

/// Horizontal span `(x, width)` of one row part.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowSpan {
    pub x: f64,
    pub width: f64,
}

/// The `(x, width)` of all six parts of a usage overview row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowParts {
    pub slot: RowSpan,
    pub name: RowSpan,
    pub bar: RowSpan,
    pub value: RowSpan,
    pub share: RowSpan,
    pub state: RowSpan,
}

/// `UsageRowLayout.widths(width)` in exact floating-point order.
pub fn row_widths(input: &RowWidthsInput, width: f64) -> RowParts {
    let s = input.scale;
    let slot = input.slot_natural;
    let value = input.value_width;
    let share = input.share_zeros_width.ceil().max(input.share_natural);
    let bar_gap = if input.small { 8.0 } else { 14.0 };
    let mut value_gap = 16.0 * s;
    let mut share_gap = 24.0 * s;
    let (bar_min, bar_max, name_room) = (24.0 * s, 200.0 * s, 72.0 * s);
    let fixed = |value_gap: f64, share_gap: f64| slot + 6.0 + bar_gap + value_gap + value + share_gap + share;
    let mut short = name_room + bar_min - (width - fixed(value_gap, share_gap));
    for _ in 0..2 {
        // Only in the narrowest windows: the share gutter, then the value gap, go down to 8 px.
        if short > 0.0 && share_gap > 8.0 {
            let cut = short.min(share_gap - 8.0);
            share_gap -= cut;
            short -= cut;
        } else if short > 0.0 && value_gap > 8.0 {
            let cut = short.min(value_gap - 8.0);
            value_gap -= cut;
            short -= cut;
        }
    }
    let free = width - fixed(value_gap, share_gap);
    let bar = bar_min.max(bar_max.min(free - name_room));
    let name = 0.0f64.max(free - bar);
    let x = slot + 6.0;
    let bar_x = x + name + bar_gap;
    let value_x = bar_x + bar + value_gap;
    let share_x = value_x + value + share_gap;
    RowParts {
        slot: RowSpan { x: 0.0, width: slot },
        name: RowSpan { x, width: name },
        bar: RowSpan { x: bar_x, width: bar },
        value: RowSpan { x: value_x, width: value },
        share: RowSpan { x: share_x, width: share },
        state: RowSpan { x, width: name + bar_gap + bar },
    }
}

/// Horizontal measure of `UsageRowLayout`: `(minimum, natural)`.
pub fn row_measure_horizontal(
    input: &RowWidthsInput,
    name_min: f64,
    name_natural: f64,
    state_natural: Option<f64>,
) -> (i32, i32) {
    let parts = row_widths(input, 0.0);
    let least = parts.share.x + parts.share.width - parts.name.width + name_min;
    let name = state_natural.map_or(name_natural, |state| name_natural.max(state));
    let wide = row_widths(input, 1_000_000.0);
    let natural = wide.share.x + wide.share.width - wide.name.width + name;
    (least.ceil() as i32, least.max(natural).ceil() as i32)
}

/// Vertical measure of `UsageRowLayout`: returns `(height, height)`.
pub fn row_measure_vertical(name_height: f64, state_height: f64, other_heights: [f64; 4]) -> (i32, i32) {
    let mut tallest = name_height + state_height;
    for other in other_heights {
        if other > tallest {
            tallest = other;
        }
    }
    let height = tallest.ceil() as i32;
    (height, height)
}

/// Integer allocation rectangle for one child of `UsageRowLayout`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowChildAllocation {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Allocations of all parts of `UsageRowLayout`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowAllocation {
    pub slot: RowChildAllocation,
    pub name: RowChildAllocation,
    pub state: Option<RowChildAllocation>,
    pub bar: RowChildAllocation,
    pub value: RowChildAllocation,
    pub share: RowChildAllocation,
}

/// Computes the rounded integer `for_size` width that `UsageRowLayout` passes to vertical `measure`.
pub fn row_for_width(span_width: f64) -> i32 {
    py::round_half_even(span_width).max(0) as i32
}

/// Computes all child allocations for `UsageRowLayout::allocate`.
/// `slot_h`, `bar_h`, `value_h`, `share_h` are vertical natural heights measured at `row_for_width(span.width)`.
#[allow(clippy::too_many_arguments)]
pub fn row_allocate(
    parts: &RowParts,
    row_height: i32,
    name_h: f64,
    state_h: Option<f64>,
    slot_h: f64,
    bar_h: f64,
    value_h: f64,
    share_h: f64,
) -> RowAllocation {
    let state_total = state_h.unwrap_or(0.0);
    let top = (f64::from(row_height) - name_h - state_total) / 2.0;
    let middle = top + name_h / 2.0;
    let place_centered = |span: RowSpan, child_h: f64| RowChildAllocation {
        x: py::round_half_even(span.x) as i32,
        y: py::round_half_even(middle - child_h / 2.0) as i32,
        width: py::round_half_even(span.width).max(0) as i32,
        height: py::round_half_even(child_h).max(0) as i32,
    };
    let place_at = |span: RowSpan, y: f64, child_h: f64| RowChildAllocation {
        x: py::round_half_even(span.x) as i32,
        y: py::round_half_even(y) as i32,
        width: py::round_half_even(span.width).max(0) as i32,
        height: py::round_half_even(child_h).max(0) as i32,
    };
    RowAllocation {
        slot: place_centered(parts.slot, slot_h),
        name: place_at(parts.name, top, name_h),
        state: state_h.map(|height| place_at(parts.state, top + name_h, height)),
        bar: place_centered(parts.bar, bar_h),
        value: place_centered(parts.value, value_h),
        share: place_centered(parts.share, share_h),
    }
}
