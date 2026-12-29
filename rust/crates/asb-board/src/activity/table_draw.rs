//! Drawing passes for the Messages round table.
//! Draws directly from borrowed table state without copying state per frame.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, graphene, gsk, pango};

use super::shapes::{alpha_color, circle_path, sector_path, snapshot_circle, snapshot_layout, snapshot_stroke};
use super::table_labels::{KeyVisual, MachineLabelVisual, PinVisual, build_machine_labels, label_plate};
use crate::logic::activity_text::{ACTIVITY_APP_ICONS, ActivityPalette};
use crate::logic::colors::mix_color;
use crate::logic::curve::{Point, curve_point, ease_bars, ease_flight};
use crate::logic::messages::labels::{SeatLabel, label_place};
use crate::logic::messages::round_table::{
    ArrivalRing, ChordTone, Flight, HighlightState, KeyItemKind, PlateCrossings, TableHover, TextRole, ThreadHover,
    chord_tone, compute_frame, hover_dims, lit_items, mixed_chord_stroke_points, open_lit, ring_pins, thread_hover,
};
use crate::logic::messages::status_colors::{
    chord_gray, dim_mark, message_status_color, offline_band_color, offline_ring_color,
};
use crate::logic::messages::table::{Chord, MachineArc, TableGeometry, offline_dashes, status_chord_width};
use crate::logic::messages::threads::Thread;
use crate::logic::messages::{Machine, PairKey, Status};
use crate::ui::helpers::rgba;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChordPart {
    All,
    Casing,
    Stroke,
    Ends,
}

/// Snapshot of the previous table frame saved during an animated seat move.
pub(crate) struct MovePrevious {
    pub geometry: TableGeometry,
    pub pins: Vec<PinVisual>,
    pub chords: Vec<Chord>,
    pub chord_keys: Vec<PairKey>,
    pub labels: Vec<Option<SeatLabel>>,
}

/// Borrowed view of all state needed to draw one frame of `RoundTable`.
pub(crate) struct DrawContext<'a> {
    pub widget: &'a gtk::Widget,
    pub geometry: &'a TableGeometry,
    pub machines: &'a [Machine],
    pub pins: &'a [PinVisual],
    pub chords: &'a [Chord],
    pub chord_keys: &'a [PairKey],
    pub labels: &'a [Option<SeatLabel>],
    pub label_order: &'a [usize],
    pub machine_items: &'a [(String, [MachineLabelVisual; 2])],
    pub machine_info: &'a HashMap<String, (String, bool)>,
    pub key: Option<&'a KeyVisual>,
    pub hover: &'a TableHover,
    pub thread: Option<&'a Thread>,
    pub lit_counts: Option<&'a HashMap<PairKey, usize>>,
    /// The largest of `lit_counts`
    pub largest_lit: usize,
    pub flights: &'a [Flight],
    pub rings: &'a [ArrivalRing],
    pub send_until: &'a HashMap<String, i64>,
    pub move_start_us: Option<i64>,
    pub move_previous: Option<&'a MovePrevious>,
    pub palette: &'a ActivityPalette,
    pub default_hue: &'a str,
    pub text_scale: f64,
    pub now_us: i64,
    pub icons: &'a RefCell<HashMap<String, gtk::IconPaintable>>,
    pub pin_focused: &'a dyn Fn(&str) -> bool,
    pub chord_focused: &'a dyn Fn(&PairKey) -> bool,
    pub crossings: &'a dyn Fn(&HashSet<PairKey>) -> Rc<PlateCrossings>,
}

const LIT_PASSES: &[(&[ChordTone], ChordPart)] = &[
    (&[ChordTone::Hover], ChordPart::Casing),
    (&[ChordTone::Hover], ChordPart::Stroke),
    (&[ChordTone::Lit], ChordPart::Casing),
    (&[ChordTone::Lit], ChordPart::Stroke),
    (&[ChordTone::Top], ChordPart::Casing),
    (&[ChordTone::Top], ChordPart::Stroke),
    (&[ChordTone::Hover, ChordTone::Lit, ChordTone::Top], ChordPart::Ends),
];

/// Draws the entire round table into `snapshot`.
pub(crate) fn draw_table(ctx: &DrawContext<'_>, snapshot: &gtk::Snapshot, state: &HighlightState) {
    let geometry = ctx.geometry;
    if geometry.machines.is_empty() {
        return;
    }
    let palette = ctx.palette;
    let open = open_lit(ctx.thread, ctx.chord_keys, ctx.lit_counts);
    let lit = lit_items(state, ctx.chord_keys, &open);
    let rings_open = ring_pins(ctx.thread, ctx.chord_keys, ctx.lit_counts);
    let gray = table_chord_gray(geometry, ctx.machine_info, palette);
    let bad_color = message_status_color(palette, Status::NotSent);

    // Fast path when no seat move is in progress: borrow geometry seats, arcs, machine labels, and chords directly.
    let moving_frame = ctx.move_start_us.and_then(|start| {
        ctx.move_previous.map(|prev| {
            let plan = compute_frame(geometry, Some(start), Some(&prev.geometry), !prev.chords.is_empty(), ctx.now_us);
            let moved_items = if plan.use_current_machine_items {
                None
            } else {
                Some(build_machine_labels(ctx.widget, geometry, ctx.machines, &plan.arcs, ctx.text_scale))
            };
            (plan, moved_items)
        })
    });

    let arcs: &[(String, MachineArc)] = match &moving_frame {
        Some((plan, _)) => &plan.arcs,
        None => &geometry.machines,
    };
    let items: &[(String, [MachineLabelVisual; 2])] = match &moving_frame {
        Some((_, Some(moved))) => moved,
        _ => ctx.machine_items,
    };
    let (chords, chord_keys, chord_fade, is_current_chords): (&[Chord], &[PairKey], f64, bool) = match &moving_frame {
        Some((plan, _)) if plan.use_previous_chords => {
            if let Some(prev) = ctx.move_previous {
                (&prev.chords, &prev.chord_keys, plan.chord_fade, false)
            } else {
                (ctx.chords, ctx.chord_keys, plan.chord_fade, true)
            }
        }
        Some((plan, _)) => (ctx.chords, ctx.chord_keys, plan.chord_fade, true),
        None => (ctx.chords, ctx.chord_keys, 1.0, true),
    };

    let (cx, cy) = (geometry.cx, geometry.cy);
    let inner = if geometry.has_disc() { geometry.disc_radius } else { 0.0 };

    // 1. Machine sector tints.
    for (machine, arc) in arcs {
        let (hue, offline) = machine_style(ctx.machine_info, machine, ctx.default_hue);
        let path = sector_path(cx, cy, inner, geometry.inner, arc.start, arc.end);
        snapshot.append_fill(&path, gsk::FillRule::Winding, &alpha_color(hue, if offline { 0.03 } else { 0.05 }));
    }

    // 2. Outer machine bands (solid online, dashed offline).
    for (machine, arc) in arcs {
        let (hue, offline) = machine_style(ctx.machine_info, machine, ctx.default_hue);
        if offline {
            let color = rgba(&offline_band_color(&palette.win, hue));
            for (start, end) in offline_dashes(geometry, *arc) {
                let path = sector_path(cx, cy, geometry.inner, geometry.outer, start, end);
                snapshot.append_fill(&path, gsk::FillRule::Winding, &color);
            }
        } else {
            let path = sector_path(cx, cy, geometry.inner, geometry.outer, arc.start, arc.end);
            snapshot.append_fill(&path, gsk::FillRule::Winding, &alpha_color(hue, 0.85));
        }
    }

    // 3. Chords.
    let mut current_tones: Option<Vec<ChordTone>> = None;
    if chord_fade > 0.0 {
        let tones: Vec<ChordTone> =
            chord_keys.iter().map(|key| chord_tone(key, state, ctx.hover, ctx.thread, &open, &lit.0)).collect();
        for ((chord, key), &tone) in chords.iter().zip(chord_keys).zip(&tones) {
            if matches!(tone, ChordTone::Rest | ChordTone::Dim) {
                snapshot_chord(ctx, snapshot, chord, key, chord_fade, tone, &gray, &bad_color, ChordPart::All);
            }
        }
        for &(group, part) in LIT_PASSES {
            for ((chord, key), &tone) in chords.iter().zip(chord_keys).zip(&tones) {
                if group.contains(&tone) {
                    snapshot_chord(ctx, snapshot, chord, key, chord_fade, tone, &gray, &bad_color, part);
                }
            }
        }
        if is_current_chords {
            current_tones = Some(tones);
        }
    }

    // 4. Center disc.
    if geometry.has_disc() {
        snapshot_circle(snapshot, cx, cy, geometry.disc_radius, &rgba(&palette.win));
        snapshot_stroke(
            snapshot,
            &circle_path(cx, cy, geometry.disc_radius),
            1.0,
            &rgba(&palette.rule),
            None,
            gsk::LineCap::Round,
        );
    }

    // 5. Flight lights.
    snapshot_lights(ctx, snapshot);

    // 6. Seat labels over their plates.
    let dims = hover_dims(state, ctx.hover, ctx.thread, &open, false);
    let th = thread_hover(state, ctx.thread, &open.0);
    let mut drawn: HashMap<&str, (&pango::Layout, f64, f64, f64, bool)> = HashMap::new();
    // The seats draw arc by arc. `ids` has another order when two of their machines are not in the reply.
    let mut arc_order: Vec<_> = geometry.ids.iter().enumerate().collect();
    arc_order.sort_by(|(a, _), (b, _)| geometry.angles[*a].total_cmp(&geometry.angles[*b]));
    for &(seat_idx, seat_id) in &arc_order {
        let angle = frame_angle(moving_frame.as_ref().map(|(p, _)| p), geometry, seat_idx);
        let Some(label) = ctx.labels.get(seat_idx).copied().flatten() else { continue };
        let Some(pin) = ctx.pins.get(seat_idx) else { continue };
        let Some(entry) = pin.entry(label.text) else { continue };
        let (x, y) = label_place(geometry, angle, &entry.metrics, label.place, ctx.text_scale, label.ring);
        let dim = match &th {
            Some(ThreadHover::Lit(pair)) => seat_id != &pair.0 && seat_id != &pair.1,
            _ => dims && !lit.1.contains(seat_id),
        };
        let alpha = moving_frame.as_ref().and_then(|(p, _)| p.enter.get(seat_id)).copied().unwrap_or(1.0);
        snapshot_label(ctx, snapshot, &entry.layout, x, y, alpha, dim, arcs);
        drawn.insert(seat_id.as_str(), (&entry.layout, x, y, alpha, dim));
    }

    // 7. Plate crossings: chords redraw inside clipped plate, then cased text redraws above them.
    if let Some(tones) = &current_tones {
        let hot_keys: HashSet<PairKey> = ctx
            .chord_keys
            .iter()
            .zip(tones)
            .filter(|(_, tone)| matches!(tone, ChordTone::Hover | ChordTone::Lit | ChordTone::Top))
            .map(|(key, _)| key.clone())
            .collect();
        let crossings = (ctx.crossings)(&hot_keys);
        // Preserve exact Python `lit_over | rest_over` order (both populated in `LabelPlaces::order`).
        let ordered_seats = crossing_seat_order(geometry, ctx.label_order, &crossings);
        for seat_id in ordered_seats {
            let Some(keys) = crossings.over.get(seat_id) else { continue };
            let Some(&(layout, x, y, alpha, dim)) = drawn.get(seat_id) else { continue };
            let plate = label_plate(layout, x, y);
            let left = plate.left.floor() - 1.0;
            let top = plate.top.floor() - 1.0;
            let right = plate.right.ceil() + 1.0;
            let bottom = plate.bottom.ceil() + 1.0;
            snapshot.push_clip(&graphene::Rect::new(
                left as f32,
                top as f32,
                (right - left) as f32,
                (bottom - top) as f32,
            ));
            for ((chord, key), &tone) in ctx.chords.iter().zip(ctx.chord_keys).zip(tones) {
                if matches!(tone, ChordTone::Rest | ChordTone::Dim) && keys.contains(key) {
                    snapshot_chord(ctx, snapshot, chord, key, chord_fade, tone, &gray, &bad_color, ChordPart::All);
                }
            }
            for &(group, part) in LIT_PASSES {
                for ((chord, key), &tone) in ctx.chords.iter().zip(ctx.chord_keys).zip(tones) {
                    if group.contains(&tone) && keys.contains(key) {
                        snapshot_chord(ctx, snapshot, chord, key, chord_fade, tone, &gray, &bad_color, part);
                    }
                }
            }
            snapshot.pop();
            snapshot_cased_text(ctx, snapshot, layout, x, y, alpha, dim);
        }
    }

    // 8. Seat pins.
    let empty_lit = (HashSet::new(), HashSet::new());
    for (seat_idx, seat_id) in arc_order {
        let Some(pin) = ctx.pins.get(seat_idx) else { continue };
        let angle = frame_angle(moving_frame.as_ref().map(|(p, _)| p), geometry, seat_idx);
        let (px, py) = geometry.point(geometry.seat_radius, angle);
        let alpha = moving_frame.as_ref().and_then(|(p, _)| p.enter.get(seat_id)).copied().unwrap_or(1.0);
        snapshot_pin(ctx, snapshot, pin, px, py, Some(seat_id.as_str()), state, &open, &lit, &rings_open, alpha);
    }

    // 9. Leaving seats during a move.
    if let (Some((plan, _)), Some(prev)) = (&moving_frame, ctx.move_previous) {
        for (seat_id, alpha) in &plan.leaving {
            if *alpha <= 0.0 {
                continue;
            }
            let Some(prev_idx) = prev.geometry.ids.iter().position(|id| id == seat_id) else { continue };
            let Some(&angle) = prev.geometry.angles.get(prev_idx) else { continue };
            let Some(pin) = prev.pins.get(prev_idx) else { continue };
            if let Some(old) = prev.labels.get(prev_idx).copied().flatten()
                && let Some(entry) = pin.entry(old.text)
            {
                let (x, y) = label_place(&prev.geometry, angle, &entry.metrics, old.place, ctx.text_scale, old.ring);
                snapshot_label(ctx, snapshot, &entry.layout, x, y, *alpha, false, arcs);
            }
            let (px, py) = prev.geometry.point(prev.geometry.seat_radius, angle);
            snapshot_pin(ctx, snapshot, pin, px, py, None, state, &open, &empty_lit, &rings_open, *alpha);
        }
    }

    // 10. Arrival rings.
    for ring in ctx.rings {
        let Some(seat_idx) = geometry.ids.iter().position(|id| id == &ring.seat) else { continue };
        let Some(&angle) = geometry.angles.get(seat_idx) else { continue };
        let value = ease_bars(((ctx.now_us - ring.start_us) as f64 / 420_000.0).min(1.0));
        let (px, py) = geometry.point(geometry.seat_radius, angle);
        snapshot_stroke(
            snapshot,
            &circle_path(px, py, 16.0 + 10.0 * value),
            1.5,
            &alpha_color(&palette.light, 1.0 - value),
            None,
            gsk::LineCap::Round,
        );
    }

    // 11. Machine labels.
    let text_rgba = rgba(&palette.text);
    let dim_rgba = rgba(&palette.dim);
    for (_, entries) in items {
        for entry in entries {
            let color = match entry.item.role {
                TextRole::Text => &text_rgba,
                TextRole::Dim => &dim_rgba,
            };
            snapshot_layout(snapshot, &entry.layout, entry.item.x, entry.item.y, color);
        }
    }

    // 12. Key line.
    if let Some(key) = ctx.key
        && key.plan.shown
    {
        snapshot_key(ctx, snapshot, key, &gray, &bad_color);
    }
}

fn frame_angle(
    plan: Option<&crate::logic::messages::round_table::FramePlan>,
    geometry: &TableGeometry,
    seat_idx: usize,
) -> f64 {
    if let Some(plan) = plan
        && let Some((_, angle)) = plan.seats.get(seat_idx)
    {
        return *angle;
    }
    geometry.angles.get(seat_idx).copied().unwrap_or(0.0)
}

fn machine_style<'a>(
    machine_info: &'a HashMap<String, (String, bool)>,
    machine: &str,
    default_hue: &'a str,
) -> (&'a str, bool) {
    machine_info.get(machine).map_or((default_hue, false), |(hue, offline)| (hue.as_str(), *offline))
}

pub(super) fn table_chord_gray(
    geometry: &TableGeometry,
    machine_info: &HashMap<String, (String, bool)>,
    palette: &ActivityPalette,
) -> String {
    let mut fills = Vec::new();
    for (machine, (hue, offline)) in machine_info {
        if geometry.arc(machine).is_some() {
            fills.push(mix_color(&palette.win, hue, if *offline { 0.03 } else { 0.05 }));
        }
    }
    let refs: Vec<&str> = fills.iter().map(String::as_str).collect();
    chord_gray(&palette.win, &palette.text, &refs)
}

fn crossing_seat_order<'a>(
    geometry: &'a TableGeometry,
    label_order: &[usize],
    crossings: &PlateCrossings,
) -> Vec<&'a str> {
    let mut out = Vec::with_capacity(crossings.over.len());
    for &idx in label_order {
        if let Some(seat_id) = geometry.ids.get(idx)
            && crossings.lit_over.contains_key(seat_id.as_str())
        {
            out.push(seat_id.as_str());
        }
    }
    for &idx in label_order {
        if let Some(seat_id) = geometry.ids.get(idx)
            && !crossings.lit_over.contains_key(seat_id.as_str())
            && crossings.rest_over.contains_key(seat_id.as_str())
        {
            out.push(seat_id.as_str());
        }
    }
    out
}

fn polyline_path(points: &[Point]) -> Option<gsk::Path> {
    let (&first, rest) = points.split_first()?;
    let builder = gsk::PathBuilder::new();
    builder.move_to(first.0 as f32, first.1 as f32);
    for &(x, y) in rest {
        builder.line_to(x as f32, y as f32);
    }
    Some(builder.to_path())
}

#[allow(clippy::too_many_arguments)]
fn snapshot_chord(
    ctx: &DrawContext<'_>,
    snapshot: &gtk::Snapshot,
    chord: &Chord,
    key: &PairKey,
    fade: f64,
    tone: ChordTone,
    gray: &str,
    bad_color: &str,
    part: ChordPart,
) {
    let [start, control, end] = chord.points;
    let builder = gsk::PathBuilder::new();
    builder.move_to(start.0 as f32, start.1 as f32);
    builder.quad_to(control.0 as f32, control.1 as f32, end.0 as f32, end.1 as f32);
    let path = builder.to_path();
    let win = &ctx.palette.win;
    let tone_color = |value: &str| -> gdk::RGBA {
        if tone == ChordTone::Dim { rgba(&mix_color(win, value, 0.35)) } else { rgba(value) }
    };
    let accent_buf;
    let accent: &str = if tone == ChordTone::Hover {
        accent_buf = mix_color(win, &ctx.palette.accent, 0.6);
        &accent_buf
    } else {
        &ctx.palette.accent
    };
    let is_lit = matches!(tone, ChordTone::Lit | ChordTone::Hover | ChordTone::Top);
    snapshot.push_opacity(fade);
    let scale = ctx.text_scale;
    let mut width = if chord.bad { if is_lit { 3.0 } else { 2.0 } } else { chord.width };
    if !chord.bad
        && let Some(counts) = ctx.lit_counts
        && let Some(&count) = counts.get(key)
        && count > 0
    {
        width = status_chord_width(count, ctx.largest_lit);
    }
    if tone == ChordTone::Top {
        width += 1.5;
    }
    if is_lit && matches!(part, ChordPart::All | ChordPart::Casing) {
        let extra = if tone == ChordTone::Top { 4.0 } else { 2.0 };
        snapshot_stroke(snapshot, &path, width + extra, &rgba(win), None, gsk::LineCap::Round);
    }
    if matches!(part, ChordPart::All | ChordPart::Stroke) {
        let cap = if chord.bad { gsk::LineCap::Butt } else { gsk::LineCap::Round };
        let line = gsk::Stroke::new(width as f32);
        line.set_line_cap(cap);
        if chord.bad {
            line.set_dash(&[5.0, 5.0]);
            snapshot.append_stroke(&path, &line, &tone_color(bad_color));
        } else if chord.fails.is_empty() {
            snapshot.append_stroke(&path, &line, &tone_color(if is_lit { accent } else { gray }));
        } else if let Some(points) = mixed_chord_stroke_points(chord, width, scale)
            && let Some(poly) = polyline_path(&points)
        {
            snapshot.append_stroke(&poly, &line, &tone_color(if is_lit { accent } else { gray }));
        }
    }
    if matches!(part, ChordPart::All | ChordPart::Casing) {
        let win_rgba = rgba(win);
        for points in &chord.fails {
            if let Some(poly) = polyline_path(points) {
                snapshot_stroke(snapshot, &poly, chord.end_width + 2.0 * scale, &win_rgba, None, gsk::LineCap::Butt);
            }
        }
    }
    if matches!(part, ChordPart::All | ChordPart::Ends) {
        let end_rgba =
            if tone == ChordTone::Dim { rgba(&dim_mark(win, bad_color, &[win.as_str()])) } else { rgba(bad_color) };
        let dash = [(4.0 * scale) as f32, (3.0 * scale) as f32];
        for points in &chord.fails {
            if let Some(poly) = polyline_path(points) {
                snapshot_stroke(snapshot, &poly, chord.end_width, &end_rgba, Some(&dash), gsk::LineCap::Butt);
            }
        }
    }
    snapshot.pop();
}

#[allow(clippy::too_many_arguments)]
fn snapshot_label(
    ctx: &DrawContext<'_>,
    snapshot: &gtk::Snapshot,
    layout: &pango::Layout,
    x: f64,
    y: f64,
    alpha: f64,
    dim: bool,
    arcs: &[(String, MachineArc)],
) {
    let geometry = ctx.geometry;
    let plate = label_plate(layout, x, y);
    let rect = graphene::Rect::new(
        plate.left as f32,
        plate.top as f32,
        (plate.right - plate.left) as f32,
        (plate.bottom - plate.top) as f32,
    );
    let rounded = gsk::RoundedRect::from_rect(rect, 3.0);
    let palette = ctx.palette;
    snapshot.push_opacity(alpha);
    snapshot.push_rounded_clip(&rounded);
    snapshot.append_color(&rgba(&palette.win), &rect);
    let (cx, cy) = (geometry.cx, geometry.cy);
    let disc = geometry.has_disc();
    let inner = if disc { geometry.disc_radius } else { 0.0 };
    for (machine, arc) in arcs {
        let (hue, offline) = machine_style(ctx.machine_info, machine, ctx.default_hue);
        let path = sector_path(cx, cy, inner, geometry.inner, arc.start, arc.end);
        snapshot.append_fill(&path, gsk::FillRule::Winding, &alpha_color(hue, if offline { 0.03 } else { 0.05 }));
    }
    if disc {
        snapshot_circle(snapshot, cx, cy, geometry.disc_radius, &rgba(&palette.win));
        snapshot_stroke(
            snapshot,
            &circle_path(cx, cy, geometry.disc_radius),
            1.0,
            &rgba(&palette.rule),
            None,
            gsk::LineCap::Round,
        );
    }
    snapshot.pop();
    snapshot_layout(snapshot, layout, x, y, &rgba(if dim { &palette.dim } else { &palette.text }));
    snapshot.pop();
}

fn snapshot_cased_text(
    ctx: &DrawContext<'_>,
    snapshot: &gtk::Snapshot,
    layout: &pango::Layout,
    x: f64,
    y: f64,
    alpha: f64,
    dim: bool,
) {
    let scale = ctx.text_scale;
    let win = rgba(&ctx.palette.win);
    snapshot.push_opacity(alpha);
    for (radius, count) in [(2.0 * scale, 16usize), (scale, 8)] {
        for index in 0..count {
            let angle = TAU * index as f64 / count as f64;
            snapshot_layout(snapshot, layout, x + radius * angle.cos(), y + radius * angle.sin(), &win);
        }
    }
    snapshot_layout(snapshot, layout, x, y, &rgba(if dim { &ctx.palette.dim } else { &ctx.palette.text }));
    snapshot.pop();
}

#[allow(clippy::too_many_arguments)]
fn snapshot_pin(
    ctx: &DrawContext<'_>,
    snapshot: &gtk::Snapshot,
    pin: &PinVisual,
    x: f64,
    y: f64,
    seat_id: Option<&str>,
    state: &HighlightState,
    open: &(HashSet<PairKey>, HashSet<String>),
    lit: &(HashSet<PairKey>, HashSet<String>),
    rings_open: &HashSet<String>,
    alpha: f64,
) {
    let chosen = seat_id.is_some_and(|id| lit.1.contains(id));
    let opened = seat_id.is_some_and(|id| rings_open.contains(id));
    let th = thread_hover(state, ctx.thread, &open.0);
    let mixed = match (seat_id, &th) {
        (Some(id), Some(ThreadHover::Other(pair))) => (id == pair.0 || id == pair.1) && !open.1.contains(id),
        _ => false,
    };
    let dim = hover_dims(state, ctx.hover, ctx.thread, open, true) && !chosen;
    let palette = ctx.palette;
    let win = &palette.win;
    let sector = mix_color(win, &pin.hue, if pin.offline { 0.03 } else { 0.05 });
    let fills = [win.as_str(), sector.as_str()];
    let tone = |color: &str| -> String { if dim { dim_mark(win, color, &fills) } else { color.into() } };
    let dashes: Option<&[f32]> = if pin.offline { Some(&[4.0, 3.0]) } else { None };
    let pin_hue =
        || -> String { if pin.offline { offline_ring_color(win, &palette.text, &pin.hue) } else { pin.hue.clone() } };

    snapshot.push_opacity(alpha);
    snapshot_circle(snapshot, x, y, 16.0, &rgba(win));
    let sending = seat_id
        .and_then(|id| ctx.send_until.get(id).copied())
        .is_some_and(|until| until > ctx.now_us && ctx.now_us >= until - 160_000);
    if opened {
        snapshot_stroke(snapshot, &circle_path(x, y, 16.0), 1.5, &rgba(&pin_hue()), dashes, gsk::LineCap::Round);
        snapshot_stroke(snapshot, &circle_path(x, y, 17.75), 2.0, &rgba(win), None, gsk::LineCap::Round);
        snapshot_stroke(snapshot, &circle_path(x, y, 20.25), 3.0, &rgba(&palette.accent), None, gsk::LineCap::Round);
    } else if chosen {
        let accent = if mixed { mix_color(win, &palette.accent, 0.6) } else { palette.accent.clone() };
        snapshot_stroke(snapshot, &circle_path(x, y, 16.0), 2.0, &rgba(&accent), dashes, gsk::LineCap::Round);
    } else {
        let base = if sending { palette.light.clone() } else { pin_hue() };
        snapshot_stroke(snapshot, &circle_path(x, y, 16.0), 1.5, &rgba(&tone(&base)), dashes, gsk::LineCap::Round);
    }

    let is_focused = seat_id.is_some_and(|id| {
        (ctx.pin_focused)(id)
            || ctx.hover.chord_focus.as_ref().is_some_and(|cf| (cf.0 == id || cf.1 == id) && (ctx.chord_focused)(cf))
    });
    if is_focused {
        let path = circle_path(x, y, if opened { 24.75 } else { 20.0 });
        snapshot_stroke(snapshot, &path, 4.0, &rgba(win), None, gsk::LineCap::Round);
        snapshot_stroke(snapshot, &path, 2.0, &rgba(&tone(&palette.accent)), None, gsk::LineCap::Round);
    }

    let icon = cached_app_icon(ctx.widget, ctx.icons, &pin.app);
    snapshot.save();
    snapshot.translate(&graphene::Point::new((x - 7.0) as f32, (y - 7.0) as f32));
    icon.snapshot_symbolic(snapshot, 14.0, 14.0, &[rgba(&tone(&palette.dim))]);
    snapshot.restore();
    snapshot.pop();
}

fn cached_app_icon(
    widget: &gtk::Widget,
    icons: &RefCell<HashMap<String, gtk::IconPaintable>>,
    app: &str,
) -> gtk::IconPaintable {
    if let Some(icon) = icons.borrow().get(app) {
        return icon.clone();
    }
    let icon_name = ACTIVITY_APP_ICONS
        .iter()
        .find(|&&(key, _)| key == app)
        .or_else(|| ACTIVITY_APP_ICONS.iter().find(|&&(key, _)| key.is_empty()))
        .map_or("asb-machine-symbolic", |&(_, name)| name);
    let theme = gtk::IconTheme::for_display(&widget.display());
    let paintable = theme.lookup_icon(
        icon_name,
        &[],
        14,
        widget.scale_factor(),
        gtk::TextDirection::None,
        gtk::IconLookupFlags::empty(),
    );
    icons.borrow_mut().insert(app.into(), paintable.clone());
    paintable
}

fn snapshot_lights(ctx: &DrawContext<'_>, snapshot: &gtk::Snapshot) {
    let palette = ctx.palette;
    for flight in ctx.flights {
        let elapsed = (ctx.now_us - flight.start_us) as f64 / 1000.0;
        let chord = ctx.chords.iter().zip(ctx.chord_keys).find(|(_, key)| **key == flight.key).map(|(c, _)| c);
        let Some(chord) = chord else { continue };
        if elapsed < 0.0 {
            continue;
        }
        let forward = flight.from == flight.key.0;
        let place = |ms: f64| -> Point {
            let distance = ease_flight(ms.min(900.0) / 900.0) * flight.end;
            curve_point(&chord.table, if forward { distance } else { 1.0 - distance })
        };
        let alpha = if elapsed <= 900.0 { 1.0 } else { (1.0 - (elapsed - 900.0) / 300.0).max(0.0) };
        let moment = elapsed.min(900.0);
        snapshot.push_opacity(alpha);
        let head = place(moment);
        snapshot_circle(snapshot, head.0, head.1, 6.0, &alpha_color(&palette.accent, 0.25));
        for index in (0..8).rev() {
            let t = (moment - (index + 1) as f64 / 8.0 * 0.2 * moment).max(0.0);
            let point = place(t);
            let radius = 2.6 - 2.0 * index as f64 / 7.0;
            let opacity = 0.5 - 0.45 * index as f64 / 7.0;
            snapshot_circle(snapshot, point.0, point.1, radius, &alpha_color(&palette.light, opacity));
        }
        snapshot_circle(snapshot, head.0, head.1, 3.0, &rgba(&palette.light));
        snapshot.pop();
    }
}

fn snapshot_key(ctx: &DrawContext<'_>, snapshot: &gtk::Snapshot, key: &KeyVisual, gray: &str, bad_color: &str) {
    let middle = key.plan.middle;
    let dim = rgba(&ctx.palette.dim);
    let scale = ctx.text_scale;
    let segment = |left: f64, right: f64, width: f64, color: &str, dash: Option<&[f32]>| {
        let builder = gsk::PathBuilder::new();
        builder.move_to(left as f32, middle as f32);
        builder.line_to(right as f32, middle as f32);
        snapshot_stroke(snapshot, &builder.to_path(), width, &rgba(color), dash, gsk::LineCap::Butt);
    };

    for item in &key.items {
        let x = item.item.x;
        match item.item.kind {
            KeyItemKind::Scale | KeyItemKind::Chords => {
                let color = if key.plan.accent { ctx.palette.accent.as_str() } else { gray };
                for group in &item.groups {
                    segment(group.group.x, group.group.x + 16.0 * scale, group.group.width, color, None);
                    snapshot_layout(snapshot, &group.layout, group.group.tx, middle - group.group.h / 2.0, &dim);
                }
            }
            KeyItemKind::Bad => {
                segment(x, x + 18.0 * scale, 2.0, bad_color, Some(&[5.0, 5.0]));
            }
            KeyItemKind::Mixed => {
                segment(x, x + 6.0 * scale, 2.0, gray, None);
                segment(x + 8.0 * scale, x + 18.0 * scale, 5.0, &ctx.palette.win, None);
                segment(x + 8.0 * scale, x + 18.0 * scale, 3.0, bad_color, Some(&[4.0, 3.0]));
            }
            KeyItemKind::Offline => {
                let mut offline_hues = ctx.machine_info.values().filter(|(_, off)| *off).map(|(h, _)| h.as_str());
                let first = offline_hues.next();
                let second = offline_hues.next();
                let color = match (first, second) {
                    (Some(hue), None) => hue,
                    _ => ctx.palette.dim.as_str(),
                };
                let band_color = rgba(&offline_band_color(&ctx.palette.win, color));
                let half = (ctx.geometry.outer - ctx.geometry.inner) / 2.0;
                for left in [x, x + 12.0 * scale] {
                    snapshot.append_color(
                        &band_color,
                        &graphene::Rect::new(
                            left as f32,
                            (middle - half) as f32,
                            (8.0 * scale) as f32,
                            (2.0 * half) as f32,
                        ),
                    );
                }
            }
        }
        snapshot_layout(snapshot, &item.layout, item.item.tx, middle - item.item.h / 2.0, &dim);
    }
}
