//! Pure geometry, state, hit testing, keyboard steps, and center layout for `UsageRound`.

use crate::logic::curve;
use crate::logic::py;
use crate::logic::usage::facts_lines;

/// The frame of `usage_round_arcs`.
pub const RING_SIZE: f64 = 320.0;
/// The inner radius of the rings in `usage_round_arcs`.
pub const RING_HOLE: f64 = 109.0;
/// The outer radius of the apps band in `usage_round_arcs`.
pub const RING_OUTER: f64 = 146.0;
pub const RING_LABEL: &str = "Usage by machine and app";
pub const PANGO_SCALE: f64 = 1024.0;

/// Navigation key for the ring and the chart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKey {
    Left,
    Right,
    Home,
    End,
}

/// One arc of the ring chart.
#[derive(Clone, Debug, PartialEq)]
pub struct RingArc {
    /// `<machineId>` for a machine arc, `<machineId>/<app>` for an app arc.
    pub id: String,
    pub label: String,
    pub value: f64,
    pub value_text: String,
    pub r0: f64,
    pub r1: f64,
    pub a0: f64,
    pub a1: f64,
    pub color: String,
    pub tip: String,
    pub share: String,
}

/// Pure state of `UsageRound`.
#[derive(Clone, Debug, PartialEq)]
pub struct RingState {
    pub size: f64,
    pub limit: f64,
    pub fill: bool,
    pub origin: f64,
    pub arcs: Vec<RingArc>,
    pub total_text: String,
    pub sub_text: String,
    pub note_text: String,
    pub text_scale: f64,
    /// Index into `arcs`: mirrors Python `arc is self.hover`.
    pub hover: Option<usize>,
    pub raised: f64,
    pub pointer: Option<(f64, f64)>,
}

impl Default for RingState {
    fn default() -> Self {
        Self {
            size: RING_SIZE,
            limit: RING_SIZE,
            fill: false,
            origin: 0.0,
            arcs: Vec::new(),
            total_text: String::new(),
            sub_text: String::new(),
            note_text: String::new(),
            text_scale: 1.0,
            hover: None,
            raised: 0.0,
            pointer: None,
        }
    }
}

/// Result of calling `set_hover`: whether the hover changed and whether the raise animation should start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoverChange {
    pub changed: bool,
    pub play: bool,
}

/// Measured pixel size and Pango baseline of one text layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextMetrics {
    pub width: i32,
    pub height: i32,
    /// In Pango units (`layout.baseline()`).
    pub baseline: i32,
}

/// The three possible center texts placed in `UsageRound::center_layouts`.
#[derive(Clone, Debug, PartialEq)]
pub struct RingCenterPlan {
    pub value_text: String,
    pub value_size: f64,
    pub value_x: f64,
    pub value_y: f64,
    pub label_text: String,
    pub label_size: f64,
    pub label_width_px: i32,
    pub label_x: f64,
    pub label_y: f64,
    pub note: Option<RingNotePlan>,
}

/// The optional third line in the ring center.
#[derive(Clone, Debug, PartialEq)]
pub struct RingNotePlan {
    pub text: String,
    pub size: f64,
    pub width_px: i32,
    pub x: f64,
    pub y: f64,
}

impl RingState {
    /// Fixed frame of `size` px; returns true if a resize is needed.
    pub fn set_size(&mut self, size: f64) -> bool {
        if self.fill || size != self.size {
            self.fill = false;
            self.limit = size;
            self.size = size;
            true
        } else {
            false
        }
    }

    /// Stacked layout: the frame follows the column width up to `limit`, with 16 px outside the outer ring on each side.
    pub fn set_fill(&mut self, limit: f64) -> bool {
        if !self.fill || limit != self.limit {
            self.fill = true;
            self.limit = limit;
            true
        } else {
            false
        }
    }

    pub fn frame_for(&self, width: f64) -> f64 {
        if !self.fill {
            return self.size;
        }
        if width >= 0.0 {
            0.0f64.max(self.limit.min((width - 32.0) / 2.0 * RING_SIZE / RING_OUTER))
        } else {
            self.limit
        }
    }

    pub fn outer_radius(&self) -> f64 {
        self.size * RING_OUTER / RING_SIZE
    }

    /// Center radius of the 2 px focus circle.
    pub fn focus_radius(&self) -> f64 {
        self.outer_radius() + 4.0 * self.size / RING_SIZE + 1.0 + 2.0 + 4.0 * self.text_scale + 1.0
    }

    pub fn measure(&self, is_horizontal: bool, for_size: i32) -> (i32, i32) {
        if self.fill && is_horizontal {
            return (0, self.limit.ceil() as i32);
        }
        let size = self.frame_for(f64::from(for_size)).ceil() as i32;
        (size, size)
    }

    /// Updates `size` and `origin` on allocation; returns true if they changed.
    pub fn size_allocate(&mut self, width: i32, height: i32) -> bool {
        let size = if self.fill { self.frame_for(f64::from(width)).min(f64::from(height)) } else { self.size };
        let origin = if self.fill { (f64::from(width) - size) / 2.0 } else { 0.0 };
        if (size, origin) != (self.size, self.origin) {
            self.size = size;
            self.origin = origin;
            true
        } else {
            false
        }
    }

    /// First arc in drawing order whose radius and angle hold `(x, y)` (edges inclusive).
    pub fn arc_at(&self, x: f64, y: f64) -> Option<usize> {
        if self.size == 0.0 {
            return None;
        }
        let scale = RING_SIZE / self.size;
        let (x, y) = ((x - self.origin) * scale, y * scale);
        let half = RING_SIZE / 2.0;
        let radius = curve::hypot(&[x - half, y - half]);
        let mut angle = (y - half).atan2(x - half).to_degrees();
        if angle < -90.0 {
            angle += 360.0;
        }
        self.arcs.iter().position(|arc| arc.r0 <= radius && radius <= arc.r1 && arc.a0 <= angle && angle <= arc.a1)
    }

    pub fn set_hover(&mut self, arc: Option<usize>) -> HoverChange {
        if arc == self.hover {
            return HoverChange { changed: false, play: false };
        }
        self.hover = arc;
        self.raised = 0.0;
        HoverChange { changed: true, play: arc.is_some() }
    }

    pub fn pointer_motion(&mut self, x: f64, y: f64) -> HoverChange {
        self.pointer = Some((x, y));
        let hit = self.arc_at(x, y);
        self.set_hover(hit)
    }

    pub fn pointer_leave(&mut self) -> HoverChange {
        self.pointer = None;
        self.set_hover(None)
    }

    pub fn focus_leave(&mut self) -> HoverChange {
        if self.pointer.is_none() { self.set_hover(None) } else { HoverChange { changed: false, play: false } }
    }

    /// Steps the keyboard cursor. Returns `Some(change)` if the key was handled, `None` when there are no arcs.
    pub fn key_step(&mut self, key: NavKey) -> Option<HoverChange> {
        let last = self.arcs.len().checked_sub(1)?;
        let index = match key {
            NavKey::Home => 0,
            NavKey::End => last,
            NavKey::Left | NavKey::Right => {
                let step: isize = if key == NavKey::Right { 1 } else { -1 };
                if let Some(current) = self.hover.and_then(|idx| self.arcs.get(idx))
                    && let Some(pos) = self.arcs.iter().position(|arc| arc == current)
                {
                    (pos as isize + step).clamp(0, last as isize) as usize
                } else if step > 0 {
                    0
                } else {
                    last
                }
            }
        };
        Some(self.set_hover(Some(index)))
    }

    /// Replaces arcs and texts. Pointer wins over keyboard cursor (baseline behavior).
    pub fn set_arcs(
        &mut self,
        arcs: Vec<RingArc>,
        total_text: String,
        sub_text: String,
        note_text: String,
        has_focus: bool,
    ) -> HoverChange {
        let cursor = if self.pointer.is_none() && has_focus {
            self.hover.and_then(|idx| self.arcs.get(idx)).map(|arc| arc.id.clone())
        } else {
            None
        };
        self.arcs = arcs;
        self.total_text = total_text;
        self.sub_text = sub_text;
        self.note_text = note_text;
        self.hover = None;
        if let Some((x, y)) = self.pointer {
            let hit = self.arc_at(x, y);
            self.set_hover(hit)
        } else if let Some(cursor_id) = cursor {
            let found = self.arcs.iter().position(|arc| arc.id == cursor_id);
            self.set_hover(found)
        } else {
            HoverChange { changed: false, play: false }
        }
    }

    pub fn accessible_label(&self) -> &str {
        self.hover
            .and_then(|idx| self.arcs.get(idx))
            .map(|arc| arc.tip.as_str())
            .filter(|tip| !tip.is_empty())
            .unwrap_or(RING_LABEL)
    }

    /// The tooltip text for `(x, y)` or the keyboard cursor.
    pub fn tooltip_at(&self, x: f64, y: f64, keyboard: bool) -> Option<&str> {
        let idx = if keyboard { self.hover } else { self.arc_at(x, y) };
        idx.and_then(|idx| self.arcs.get(idx)).map(|arc| arc.tip.as_str()).filter(|tip| !tip.is_empty())
    }

    /// Center value and subtitle: the hovered arc, else the total.
    pub fn center(&self) -> (&str, &str) {
        if let Some(arc) = self.hover.and_then(|idx| self.arcs.get(idx)) {
            (&arc.value_text, &arc.label)
        } else {
            (&self.total_text, &self.sub_text)
        }
    }

    /// Offset `(dx, dy)` in frame px for `arc_index` when raised.
    pub fn raised_offset(&self, arc_index: usize) -> Option<(f64, f64)> {
        if self.hover == Some(arc_index) && self.raised != 0.0 {
            let arc = self.arcs.get(arc_index)?;
            let middle = ((arc.a0 + arc.a1) / 2.0).to_radians();
            Some((4.0 * self.raised * middle.cos(), 4.0 * self.raised * middle.sin()))
        } else {
            None
        }
    }

    /// Places the center texts using `measure_label`, `measure_note_unwrapped`, `measure_note_wrapped`, and `measure_value`.
    pub fn center_plan(
        &self,
        mut measure_label: impl FnMut(&str, f64, i32) -> TextMetrics,
        measure_note_line: impl Fn(&str, f64) -> i32,
        mut measure_note_wrapped: impl FnMut(&str, f64, i32) -> i32,
        mut measure_value: impl FnMut(&str, f64) -> TextMetrics,
    ) -> RingCenterPlan {
        let half = self.size / 2.0;
        let scale = self.size / RING_SIZE;
        let s = self.text_scale;
        let radius = RING_HOLE * scale;
        let room = 2.0 * radius - 16.0;
        let (value, sub) = self.center();
        let note = match self.hover.and_then(|idx| self.arcs.get(idx)) {
            Some(arc) => arc.share.as_str(),
            None => self.note_text.as_str(),
        };
        let label_size = 12.0 * s;
        let label_width_px = room.trunc() as i32;
        let label_metrics = measure_label(sub, label_size, label_width_px);

        let mut lift = 0.0;
        let mut note_plan = None;
        if !note.is_empty() {
            let note_size = 11.0 * s;
            let facts: Vec<&str> = note.split(" · ").collect();
            let mut note_room = room;
            let mut chosen_text = String::new();
            let mut chosen_width_px = 1;
            for _ in 0..2 {
                let lines = facts_lines(&facts, note_room, |text| f64::from(measure_note_line(text, note_size)));
                chosen_text = if lines.len() <= 2 { lines.join("\n") } else { note.to_owned() };
                chosen_width_px = 1.0f64.max(note_room).trunc() as i32;
                let height = f64::from(measure_note_wrapped(&chosen_text, note_size, chosen_width_px));
                lift = (height + 4.0 * s) / 2.0;
                let below = 18.0 * s - lift + 4.0 * s + height;
                note_room = 2.0 * 0.0f64.max(radius * radius - below * below).sqrt() - 16.0;
            }
            note_plan = Some(RingNotePlan {
                text: chosen_text,
                size: note_size,
                width_px: chosen_width_px,
                x: half - f64::from(chosen_width_px) / 2.0,
                y: half + 18.0 * s - lift + 4.0 * s,
            });
        }

        let mut value_size = py::round_half_even(26.0 * s) as f64;
        let value_metrics = loop {
            let metrics = measure_value(value, value_size);
            let above = 6.0 * s + lift + f64::from(metrics.baseline) / PANGO_SCALE;
            let limit = 2.0 * 0.0f64.max(radius * radius - above * above).sqrt() - 16.0;
            if f64::from(metrics.width) <= limit || value_size <= 15.0 * s {
                break metrics;
            }
            value_size = (15.0 * s).max(value_size - 1.0);
        };

        let value_baseline = half - 6.0 * s - lift;
        let label_baseline = half + 18.0 * s - lift;
        RingCenterPlan {
            value_text: value.to_owned(),
            value_size,
            value_x: half - f64::from(value_metrics.width) / 2.0,
            value_y: value_baseline - f64::from(value_metrics.baseline) / PANGO_SCALE,
            label_text: sub.to_owned(),
            label_size,
            label_width_px,
            label_x: half - f64::from(label_metrics.width) / 2.0,
            label_y: label_baseline - f64::from(label_metrics.baseline) / PANGO_SCALE,
            note: note_plan,
        }
    }
}
