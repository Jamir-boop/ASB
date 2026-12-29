//! The text in the center of the round table, or under a small table in the reader.

use std::collections::HashMap;

use gtk::prelude::*;
use gtk::{glib, pango};

use super::layouts::{CenterLayout, Route, set_route};
use super::ledger::{keep_hyphens, status_icon};
use super::messages::MessagesWindow;
use super::shapes::activity_layout;
use crate::logic::messages::Status;
use crate::logic::messages::center::{Center, Disc, Figure, Line, broken_route};
use crate::logic::messages::status_colors::status_text_on;
use crate::logic::messages::threads::MESSAGE_CENTER_HINT;
use crate::logic::messages::window::px;
use crate::logic::row::BadReply;
use crate::ui::callback::print_error;
use crate::ui::helpers::{c_text, remove_children, set_accessible_label};

/// The lines of the center with the ones that change to fit
struct Lines<'a> {
    parent: &'a gtk::Box,
    is_reader: bool,
    scale: f64,
    routes: Vec<(gtk::Label, Route)>,
    hint: Option<gtk::Label>,
    empty_hint: Option<gtk::Label>,
}

impl Lines<'_> {
    fn align(&self) -> gtk::Align {
        if self.is_reader { gtk::Align::Start } else { gtk::Align::Center }
    }

    fn text(&self, parent: &gtk::Box, value: &str, class: &str, wraps: bool, is_dim: bool) -> gtk::Label {
        let text = gtk::Label::builder().label(c_text(value)).halign(self.align()).build();
        text.set_xalign(if self.is_reader { 0.0 } else { 0.5 });
        text.set_justify(if self.is_reader { gtk::Justification::Left } else { gtk::Justification::Center });
        text.add_css_class(class);
        keep_hyphens(&text);
        if is_dim {
            text.add_css_class("asb-dim");
        }
        if wraps {
            text.set_wrap(true);
            text.set_wrap_mode(pango::WrapMode::Word);
        } else if parent == self.parent {
            text.set_ellipsize(pango::EllipsizeMode::Middle);
        }
        parent.append(&text);
        text
    }

    /// A route breaks only before its arrow; each name ellipsizes on its own line, never at a literal hyphen.
    fn route(&mut self, value: &str) {
        let label = self.text(self.parent, value, "asb-msg-c-route", true, false);
        label.set_wrap(false);
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        label.set_tooltip_text(Some(c_text(value)));
        set_accessible_label(&label, value);
        self.routes.push((label, Route { whole: value.into(), broken: broken_route(value) }));
    }

    fn figures(&self, figures: &[Figure]) {
        let row = gtk::Box::builder().spacing(18).halign(self.align()).margin_top(4).build();
        for Figure { name, count, failed } in figures {
            let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).halign(self.align()).build();
            self.text(&column, name, "asb-msg-tiny", false, true);
            self.text(&column, count, "asb-msg-c-num", false, false);
            if let Some(failed) = failed {
                self.text(&column, failed, "asb-msg-c-fail", false, false);
            }
            row.append(&column);
        }
        self.parent.append(&row);
    }
}

impl MessagesWindow {
    /// The state of the table in the center of the table or, in the stacked layout, in the reader under a small table.
    pub fn render_center(&self) -> Result<(), BadReply> {
        let Some(view) = self.view() else { return Ok(()) };
        let (table, scale) = (&self.table, self.base().text_scale());
        let center = table.center();
        let Some(layout) = center.layout_manager().and_downcast::<CenterLayout>() else { return Ok(()) };
        // Only the narrow layout has the reader: there the table height does not depend on it. In the wide layout a shown reader would make the
        // table smaller, and the small table would keep the reader.
        let is_reader = table.small() && table.narrow();
        remove_children(&center);
        remove_children(&self.reader);
        layout.set_widths(HashMap::new());
        let is_empty = view.total == 0;
        center.set_visible(!table.small());
        // Only the empty center has a button.
        center.set_can_target(is_empty);
        layout.set_gap(if is_empty { px(scale, 12) } else { 3 });
        let geometry = table.geometry();
        self.reader.set_visible(is_reader && geometry.is_some());
        // A disc of 520 px or more across gets the larger icon and title.
        let is_large = geometry.as_ref().is_some_and(|geometry| 2.0 * geometry.disc_radius >= 520.0 * scale);
        let (period, clock_ms) = (self.base().period(), self.base().now_ms() as f64);
        let (thread, reply) = (self.open_thread_kind(), self.reply());
        let state = Center { view: &view, reply: reply.as_deref(), period: &period, clock_ms, is_large };
        let mut shown = Vec::new();
        let outcome = state.add_lines(thread.as_ref(), &table.state(), &mut shown);
        let mut lines = Lines {
            parent: if is_reader { &self.reader } else { &center },
            is_reader,
            scale,
            routes: Vec::new(),
            hint: None,
            empty_hint: None,
        };
        for line in shown {
            self.add_center_line(&mut lines, line);
        }
        outcome?;
        // The disc always has the hint in its tooltip and accessible description, also when the hint does not show.
        table.set_disc_tip(lines.hint.is_some().then(|| MESSAGE_CENTER_HINT.into()));
        if lines.hint.is_some() {
            center.update_property(&[gtk::accessible::Property::Description(MESSAGE_CENTER_HINT)]);
        } else {
            center.reset_property(gtk::AccessibleProperty::Description);
        }
        if is_reader {
            for (label, route) in &lines.routes {
                let measured = activity_layout(table, &route.whole, 13.0 * scale, pango::Weight::Semibold, false);
                set_route(label, route, measured.pixel_size().0 > table.width() - 32);
            }
            // The reader height sets the room under the table.
            if geometry.is_some() {
                table.place_reader();
            }
            table.queue_allocate();
        } else if let Some(geometry) = geometry.filter(|geometry| geometry.has_disc()) {
            fit(&center, &layout, geometry.disc_radius, is_empty, &lines);
        }
        Ok(())
    }

    fn add_center_line(&self, lines: &mut Lines<'_>, line: Line) {
        let (parent, scale) = (lines.parent, lines.scale);
        match line {
            Line::Text { text, class, is_dim } => {
                lines.text(parent, &text, class, false, is_dim);
            }
            Line::Route(text) => lines.route(&text),
            Line::Head(name, status) => {
                let head = gtk::Box::builder().spacing(px(scale, 4)).halign(lines.align()).build();
                if let Some(status) = status {
                    let icon = status_icon(status, px(scale, 15));
                    icon.add_css_class(&format!("asb-msg-stw-{}", status.id()));
                    head.append(&icon);
                }
                lines.text(&head, &name, "asb-msg-c-name", false, false);
                parent.append(&head);
            }
            Line::Figures(figures) => lines.figures(&figures),
            Line::Newest { when, label, status } => {
                let text = lines.text(parent, &format!("{when} · {label}"), "asb-msg-tiny", false, true);
                if status != Status::Accepted {
                    let palette = self.base().palette();
                    let color = status_text_on(&palette, status, &palette.win);
                    let escaped = |text| glib::markup_escape_text(c_text(text));
                    let (when, label) = (escaped(&when), escaped(&label));
                    text.set_markup(&format!("{when} · <span foreground=\"{color}\">{label}</span>"));
                }
            }
            Line::Hint => lines.hint = Some(lines.text(parent, MESSAGE_CENTER_HINT, "asb-msg-tiny", true, true)),
            Line::EmptyIcon { is_large } => {
                let size = px(scale, if is_large { 128 } else { 96 });
                let icon = gtk::Image::builder().icon_name("asb-messages-symbolic").pixel_size(size).build();
                icon.set_halign(lines.align());
                icon.add_css_class("asb-dim");
                parent.append(&icon);
            }
            Line::EmptyTitle { text, is_large } => {
                let title = lines.text(parent, &text, "asb-msg-empty-title", true, false);
                if is_large {
                    title.add_css_class("asb-msg-large");
                }
                title.set_lines(2);
                title.set_ellipsize(pango::EllipsizeMode::End);
            }
            Line::EmptyHint => {
                // The hint has the width of the Usage empty hint (52 characters), in the disc chord at its height less 12 px at each side.
                let text = "When an agent sends a message to another session with ASB\u{a0}Bridge, it shows here.";
                let hint = lines.text(parent, text, "asb-msg-small", true, true);
                hint.set_max_width_chars(52);
                lines.empty_hint = Some(hint);
            }
            Line::Period { text, period } => {
                let button = gtk::Button::builder().label(text).halign(lines.align()).build();
                button.add_css_class("suggested-action");
                button.add_css_class("pill");
                let show = self.call(move |window| {
                    if let Err(error) = window.base().set_period(period) {
                        print_error(error);
                    }
                });
                button.connect_clicked(move |_| show());
                parent.append(&button);
            }
        }
    }
}

/// Each center line gets the disc chord at its height, less 8 px at each side. The hint shows only when it fits whole and no name must be cut; a
/// route that does not fit breaks before its arrow, then ellipsizes each name in the middle. The empty block keeps 12 px times the text scale from
/// the disc edge.
fn fit(center: &gtk::Box, layout: &CenterLayout, disc_radius: f64, is_empty: bool, lines: &Lines<'_>) {
    let width = |widget: &gtk::Widget| widget.measure(gtk::Orientation::Horizontal, -1);
    // The planned width of each line, and if each line fits
    let plan = || {
        let children = std::iter::successors(center.first_child(), WidgetExt::next_sibling);
        let children: Vec<_> = children.filter(WidgetExt::get_visible).collect();
        let empty_hint = lines.empty_hint.as_ref().map(gtk::prelude::Cast::upcast_ref::<gtk::Widget>);
        let empty_hint = children.iter().position(|child| Some(child) == empty_hint);
        let set = |widths: &[f64]| layout.set_widths(children.iter().cloned().zip(widths.iter().copied()).collect());
        let measure = |widths: &[f64]| {
            set(widths);
            let size = |child| (width(child).0, layout.line_size(child, f64::INFINITY).1);
            children.iter().map(size).collect()
        };
        let disc = Disc {
            radius: disc_radius,
            scale: lines.scale,
            is_empty,
            gap: layout.gap(),
            lines: children.len(),
            empty_hint,
        };
        let (widths, fits) = disc.fit(measure);
        set(&widths);
        let planned: HashMap<gtk::Widget, f64> = children.iter().cloned().zip(widths).collect();
        (planned, fits)
    };
    let is_cut = |label: &gtk::Label, planned: &HashMap<gtk::Widget, f64>| {
        let label = label.upcast_ref::<gtk::Widget>();
        planned.get(label).is_some_and(|planned| f64::from(width(label).1) > *planned)
    };
    let place_routes = || {
        for (label, route) in &lines.routes {
            set_route(label, route, false);
        }
        let (planned, _) = plan();
        for (label, route) in lines.routes.iter().filter(|(label, _)| is_cut(label, &planned)) {
            set_route(label, route, true);
        }
        let (planned, fits) = plan();
        fits && !lines.routes.iter().any(|(label, _)| is_cut(label, &planned))
    };
    if !place_routes()
        && let Some(hint) = &lines.hint
    {
        center.remove(hint);
        place_routes();
    }
    center.queue_resize();
}
