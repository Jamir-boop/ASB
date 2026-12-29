//! Drawing and Pango layout helpers shared by the activity windows (P11, P12, P14).

use gtk::prelude::*;
use gtk::{gdk, graphene, gsk, pango};

use crate::ui::helpers::{c_text, faded, rgba};

pub fn snapshot_circle(snapshot: &gtk::Snapshot, x: f64, y: f64, radius: f64, color: &gdk::RGBA) {
    snapshot.append_fill(&circle_path(x, y, radius), gsk::FillRule::Winding, color);
}

pub fn snapshot_stroke(
    snapshot: &gtk::Snapshot,
    path: &gsk::Path,
    width: f64,
    color: &gdk::RGBA,
    dash: Option<&[f32]>,
    cap: gsk::LineCap,
) {
    let line = gsk::Stroke::new(width as f32);
    line.set_line_cap(cap);
    if let Some(dash) = dash
        && !dash.is_empty()
    {
        line.set_dash(dash);
    }
    snapshot.append_stroke(path, &line, color);
}

pub fn circle_path(x: f64, y: f64, radius: f64) -> gsk::Path {
    let builder = gsk::PathBuilder::new();
    builder.add_circle(&graphene::Point::new(x as f32, y as f32), radius as f32);
    builder.to_path()
}

pub fn sector_path(cx: f64, cy: f64, inner: f64, outer: f64, start: f64, end: f64) -> gsk::Path {
    let point = |radius: f64, degrees: f64| -> (f32, f32) {
        let angle = degrees.to_radians();
        ((cx + radius * angle.cos()) as f32, (cy + radius * angle.sin()) as f32)
    };
    let builder = gsk::PathBuilder::new();
    // A full ring is two halves in one path: one arc cannot end where it starts, and two fills would show a seam.
    let full = [(start, start + 180.0), (start + 180.0, start + 360.0)];
    let single = [(start, end)];
    let spans: &[(f64, f64)] = if end - start >= 359.99 { &full } else { &single };
    for &(first, last) in spans {
        let large = last - first > 180.0;
        let (x0, y0) = point(outer, first);
        let (x1, y1) = point(outer, last);
        let (x2, y2) = point(inner, last);
        let (x3, y3) = point(inner, first);
        builder.move_to(x0, y0);
        builder.svg_arc_to(outer as f32, outer as f32, 0.0, large, true, x1, y1);
        builder.line_to(x2, y2);
        if inner > 0.0 {
            builder.svg_arc_to(inner as f32, inner as f32, 0.0, large, false, x3, y3);
        }
        builder.close();
    }
    builder.to_path()
}

pub fn alpha_color(value: &str, alpha: f64) -> gdk::RGBA {
    faded(&rgba(value), alpha)
}

pub fn activity_layout(
    widget: &impl IsA<gtk::Widget>,
    text: &str,
    size: f64,
    weight: pango::Weight,
    mono: bool,
) -> pango::Layout {
    let layout = widget.create_pango_layout(Some(c_text(text)));
    let mut font = widget.pango_context().font_description().unwrap_or_default();
    let attributes = no_hyphens(None);
    if mono {
        // Figures: tabular numerals in the UI font, as the .asb-mono CSS.
        attributes.insert(pango::AttrFontFeatures::new("tnum=1"));
    }
    layout.set_attributes(Some(&attributes));
    font.set_absolute_size(size * f64::from(pango::SCALE));
    font.set_weight(weight);
    layout.set_font_description(Some(&font));
    layout
}

/// Names never get an inserted hyphen where a line breaks.
pub fn no_hyphens(attributes: Option<pango::AttrList>) -> pango::AttrList {
    let attributes = attributes.unwrap_or_default();
    attributes.insert(pango::AttrInt::new_insert_hyphens(false));
    attributes
}

pub fn snapshot_layout(snapshot: &gtk::Snapshot, layout: &pango::Layout, x: f64, y: f64, color: &gdk::RGBA) {
    snapshot.save();
    snapshot.translate(&graphene::Point::new(x as f32, y as f32));
    snapshot.append_layout(layout, color);
    snapshot.restore();
}

pub fn animations_enabled(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.settings().is_gtk_enable_animations()
}

pub fn usage_rect(snapshot: &gtk::Snapshot, x: f64, y: f64, width: f64, height: f64, color: &gdk::RGBA, radius: f64) {
    let bounds = graphene::Rect::new(x as f32, y as f32, width as f32, height as f32);
    if radius != 0.0 {
        let corner = graphene::Size::new(radius as f32, radius as f32);
        let rounded = gsk::RoundedRect::new(bounds, corner, corner, corner, corner);
        snapshot.push_rounded_clip(&rounded);
        snapshot.append_color(color, &bounds);
        snapshot.pop();
    } else {
        snapshot.append_color(color, &bounds);
    }
}
