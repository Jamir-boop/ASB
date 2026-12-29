//! The ledger of the Messages window: the totals, the newest messages, the busiest pairs, the machines, and the apps.

use std::cell::{Cell, RefCell};
use std::rc::Weak;

use gtk::pango;
use gtk::prelude::*;

use super::layouts::TotalStack;
use super::messages::{MessagesWindow, call};
use super::shapes::{activity_layout, no_hyphens};
use super::strip::{CountStrip, StatusShare, StripHost};
use super::window::ActivityWindow;
use crate::logic::activity_text::{ACTIVITY_APP_ICONS, ACTIVITY_STATUS_ICONS, activity_app_label};
use crate::logic::messages::ledger::{
    BusyLine, Legend, MachineLine, Recent, ShareRow, busiest, legend, machine_lines, matrix_cell, recent, totals,
};
use crate::logic::messages::threads::{Thread, message_status_tip};
use crate::logic::messages::window::px;
use crate::logic::messages::{Message, MessagesView, PairKey, Status};
use crate::logic::row::BadReply;
use crate::logic::usage::number::Number;
use crate::logic::usage::parts::BarSegment;
use crate::ui::helpers::{c_text, label, remove_children, set_accessible_label};
use crate::usage::parts::UsageBar;

/// The widgets of the statistics page
pub struct Ledger {
    pub root: gtk::Box,
    pub first_column: gtk::Box,
    pub messages_section: gtk::Box,
    pub recent_section: gtk::Box,
    pub busiest_section: gtk::Box,
    pub machines_section: gtk::Box,
    pub apps_section: gtk::Box,
    pub total_row: gtk::Box,
    pub total: TotalStack,
    pub not_sent: gtk::Button,
    not_sent_content: gtk::Box,
    not_sent_label: gtk::Label,
    pub share: StatusShare,
    pub count_strip: CountStrip,
    pub legend: gtk::Box,
    pub recent: gtk::Box,
    pub busiest: gtk::Box,
    pub machine_rows: gtk::Box,
    pub matrix: gtk::Grid,
    pub recent_rows: RefCell<Vec<gtk::Button>>,
}

fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

fn line(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

/// An empty place at the end of a row
fn slot(width: i32) -> gtk::Box {
    gtk::Box::builder().width_request(width).build()
}

pub(super) fn status_icon(status: Status, size: i32) -> gtk::Image {
    gtk::Image::builder().icon_name(ACTIVITY_STATUS_ICONS[status as usize].1).pixel_size(size).build()
}

fn app_icon(app: &str) -> gtk::Image {
    let icon = ACTIVITY_APP_ICONS.iter().find(|(known, _)| *known == app).map(|(_, icon)| *icon);
    gtk::Image::builder().icon_name(icon.unwrap_or_default()).pixel_size(14).build()
}

/// The dim 12 px chevron at the end of a ledger row, in a 16 px slot (both times the text scale).
pub(super) fn chevron(scale: f64) -> gtk::Image {
    let size = px(scale, 12);
    let chevron = gtk::Image::builder().icon_name("go-next-symbolic").pixel_size(size).build();
    chevron.set_width_request(px(scale, 16));
    chevron.add_css_class("asb-dim");
    chevron
}

/// A flat button with the look of a ledger row
pub(super) fn ledger_button(classes: &[&str]) -> gtk::Button {
    let button = gtk::Button::builder().has_frame(false).build();
    classes.iter().for_each(|class| button.add_css_class(class));
    button
}

/// A count at the end of a row, in figures of one width
fn end_count(text: &str, class: &str) -> gtk::Label {
    let count = label(text, Some(class));
    count.set_xalign(1.0);
    count
}

pub(super) fn keep_hyphens(label: &gtk::Label) {
    label.set_attributes(Some(&no_hyphens(label.attributes())));
}

fn section(title: &str, target: &gtk::Box, is_first: bool) -> gtk::Box {
    let part = column(0);
    if !is_first {
        part.add_css_class("asb-msg-section-rule");
    }
    part.append(&label(title, Some("asb-msg-h2")));
    target.append(&part);
    part
}

/// The not-sent count opens the Not sent status thread; its icon is centered on its text, and the two stand on the baseline.
fn not_sent_button(scale: f64) -> (gtk::Button, gtk::Box, gtk::Label) {
    // The box has its natural height on the baseline, so the icon centers on the label text, not on the row.
    let content = line(px(scale, 4));
    content.set_valign(gtk::Align::BaselineCenter);
    let icon = status_icon(Status::NotSent, px(scale, 14));
    icon.set_valign(gtk::Align::Center);
    content.append(&icon);
    let text = gtk::Label::builder().valign(gtk::Align::BaselineFill).build();
    content.append(&text);
    // The dim row chevron after the text: the count opens a thread, as each other opener of the ledger.
    let chevron = gtk::Image::builder().icon_name("go-next-symbolic").pixel_size(px(scale, 12)).build();
    chevron.set_valign(gtk::Align::Center);
    chevron.add_css_class("asb-dim");
    content.append(&chevron);
    let button = ledger_button(&["asb-msg-notsent", "asb-msg-ledger-row"]);
    button.set_child(Some(&content));
    button.set_valign(gtk::Align::BaselineFill);
    button.set_visible(false);
    (button, content, text)
}

impl Ledger {
    pub(super) fn new(window: &Weak<MessagesWindow>, scale: f64) -> Self {
        let host: Weak<dyn StripHost> = window.clone();
        let root = column(0);
        root.add_css_class("asb-msg-stats");
        let (first_column, second) = (column(0), column(0));
        root.append(&first_column);
        root.append(&second);
        let messages_section = section("Messages", &first_column, true);
        // The total, and after it on its baseline the not-sent count.
        let total_row = line(10);
        let total = TotalStack::new();
        let stack = total.upcast_ref::<gtk::Stack>();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(300);
        stack.set_hhomogeneous(false);
        stack.set_valign(gtk::Align::BaselineFill);
        for name in ["a", "b"] {
            stack.add_named(&label("", Some("asb-msg-total")), Some(name));
        }
        total_row.append(&total);
        let (not_sent, not_sent_content, not_sent_label) = not_sent_button(scale);
        let open = call(window, |window| window.open_kind(Thread::Status(Status::NotSent), true));
        not_sent.connect_clicked(move |_| open());
        total_row.append(&not_sent);
        messages_section.append(&total_row);
        let share = StatusShare::new(host.clone());
        messages_section.append(&share);
        let count_strip = CountStrip::new(host, false);
        messages_section.append(&count_strip);
        let legend = column(2);
        messages_section.append(&legend);
        let list = |title, target, spacing| {
            let (section, rows) = (section(title, target, false), column(spacing));
            section.append(&rows);
            (section, rows)
        };
        let (recent_section, recent) = list("Recent", &first_column, 2);
        let (busiest_section, busiest) = list("Busiest pairs", &first_column, 2);
        let (machines_section, machine_rows) = list("Between machines", &second, 4);
        let apps_section = section("Between apps", &second, false);
        let matrix = gtk::Grid::builder().hexpand(true).build();
        apps_section.append(&matrix);
        Self {
            root,
            first_column,
            messages_section,
            recent_section,
            busiest_section,
            machines_section,
            apps_section,
            total_row,
            total,
            not_sent,
            not_sent_content,
            not_sent_label,
            share,
            count_strip,
            legend,
            recent,
            busiest,
            machine_rows,
            matrix,
            recent_rows: RefCell::default(),
        }
    }

    /// The label that the total shows now
    pub fn total_label(&self) -> gtk::Label {
        let shown = self.total.upcast_ref::<gtk::Stack>().visible_child();
        shown.and_downcast().expect("the total has two labels")
    }

    fn set_total(&self, text: &str, is_live: bool) {
        let stack = self.total.upcast_ref::<gtk::Stack>();
        let current = self.total_label();
        if current.label() == text {
            return;
        }
        let other = if stack.visible_child_name().is_some_and(|name| name == "a") { "b" } else { "a" };
        if let Some(next) = stack.child_by_name(other).and_downcast::<gtk::Label>() {
            next.set_label(text);
        }
        let fades = is_live && !current.label().is_empty();
        let transition = if fades { gtk::StackTransitionType::Crossfade } else { gtk::StackTransitionType::None };
        stack.set_visible_child_full(other, transition);
    }

    fn render_totals(&self, view: &MessagesView, scale: f64, is_live: bool) {
        let totals = totals(view);
        self.set_total(&totals.count, is_live);
        self.not_sent_label.set_label(&totals.failed);
        self.not_sent.set_tooltip_text(Some(&totals.failed_tip));
        set_accessible_label(&self.not_sent, &totals.failed_tip);
        let content = &self.not_sent_content;
        content.set_spacing(px(scale, 4));
        for (icon, size) in [(content.first_child(), 14), (content.last_child(), 12)] {
            if let Some(icon) = icon.and_downcast::<gtk::Image>() {
                icon.set_pixel_size(px(scale, size));
            }
        }
        self.not_sent.set_visible(totals.has_failed);
        set_accessible_label(&self.total_row, &totals.spoken);
    }

    fn render_matrix(&self, view: &MessagesView, scale: f64) {
        while let Some(child) = self.matrix.first_child() {
            self.matrix.remove(&child);
        }
        let corner = label("From ↓  To →", Some("asb-msg-tiny"));
        ["asb-dim", "asb-msg-head", "asb-msg-row-head"].iter().for_each(|class| corner.add_css_class(class));
        corner.set_size_request(118, -1);
        self.matrix.attach(&corner, 0, 0, 1, 1);
        for (column, app) in (1..).zip(&view.apps) {
            let head = app_icon(app);
            head.set_halign(gtk::Align::End);
            head.set_hexpand(true);
            head.set_tooltip_text(Some(activity_app_label(app)));
            head.add_css_class("asb-msg-head");
            set_accessible_label(&head, activity_app_label(app));
            self.matrix.attach(&head, column, 0, 1, 1);
        }
        for ((row, from), counts) in (1..).zip(&view.apps).zip(&view.matrix) {
            let name = line(6);
            // The row head starts at the section edge, and the row rule runs from there.
            ["asb-msg-head", "asb-msg-row-head", "asb-msg-ruled"].iter().for_each(|class| name.add_css_class(class));
            name.append(&app_icon(from));
            let text = label(activity_app_label(from), Some("asb-msg-small"));
            keep_hyphens(&text);
            name.append(&text);
            self.matrix.attach(&name, 0, row, 1, 1);
            for ((column, to), count) in (1..).zip(&view.apps).zip(counts) {
                let made = matrix_cell(from, to, *count);
                let cell = gtk::Label::builder().label(&made.count).xalign(1.0).hexpand(true).build();
                cell.add_css_class("asb-msg-cell");
                if made.is_empty {
                    cell.add_css_class("asb-dim");
                }
                set_accessible_label(&cell, &made.spoken);
                self.matrix.attach(&cell, column, row, 1, 1);
            }
        }
        let count = view.apps.len() as i32;
        self.matrix.attach(&slot(px(scale, 24)), count + 1, 0, 1, count + 1);
    }
}

fn legend_row(window: &MessagesWindow, item: &Legend, scale: f64) -> gtk::Widget {
    let status = item.status;
    let row = line(px(scale, 8));
    row.add_css_class("asb-msg-lrow");
    let size = px(scale, 8);
    let swatch = gtk::Box::builder().width_request(size).height_request(size).valign(gtk::Align::Center).build();
    swatch.add_css_class("asb-msg-swatch");
    swatch.add_css_class(&format!("asb-msg-sw-{}", status.id()));
    row.append(&swatch);
    let name = label(status.label(), Some("asb-msg-small"));
    row.append(&name);
    let value = end_count(&item.count, "asb-msg-small");
    value.add_css_class("asb-mono");
    value.set_hexpand(true);
    row.append(&value);
    if item.is_dim {
        // The usual outcomes are quiet; the ones to look at keep the text color.
        name.add_css_class("asb-dim");
        value.add_css_class("asb-dim");
    }
    let widget: gtk::Widget = if let Some(spoken) = &item.spoken {
        // A status with messages opens the status thread, as a Recent row does.
        row.append(&chevron(scale));
        let button = ledger_button(&["asb-msg-legend"]);
        button.set_child(Some(&row));
        set_accessible_label(&button, spoken);
        let open = window.call(move |window| window.open_kind(Thread::Status(status), true));
        button.connect_clicked(move |_| open());
        button.upcast()
    } else {
        // The empty chevron slot: all counts end at one x.
        row.append(&slot(px(scale, 16)));
        row.upcast()
    };
    widget.add_css_class("asb-msg-ledger-row");
    widget.set_tooltip_text(Some(message_status_tip(status)));
    widget
}

impl MessagesWindow {
    pub(super) fn render_ledger(&self, arrivals: &[Message], is_live: bool) -> Result<(), BadReply> {
        let Some(view) = self.view() else { return Ok(()) };
        let (scale, stats) = (self.base().text_scale(), &self.stats);
        stats.render_totals(&view, scale, is_live);
        // An empty period gives the whole width to the table and its empty center.
        let has_messages = view.total > 0;
        self.layout.ledger.set_visible(has_messages);
        for widget in [
            stats.messages_section.upcast_ref::<gtk::Widget>(),
            stats.share.upcast_ref(),
            stats.count_strip.upcast_ref(),
            stats.legend.upcast_ref(),
            stats.recent_section.upcast_ref(),
            stats.busiest_section.upcast_ref(),
            stats.machines_section.upcast_ref(),
            stats.apps_section.upcast_ref(),
        ] {
            widget.set_visible(has_messages);
        }
        stats.share.update(&view.by_status);
        // The strip stands 10 px under the share bar; the legend keeps the gap that it had under the share bar. The gaps keep the room of the
        // strip focus ring (6 px outside the strip content).
        stats.share.set_margin_bottom(px(scale, 10));
        stats.count_strip.set_margin_bottom(10);
        stats.count_strip.set_scale();
        stats.count_strip.update(&*self.loaded_reply()?)?;
        remove_children(&stats.legend);
        for item in legend(&view) {
            stats.legend.append(&legend_row(self, &item, scale));
        }
        stats.render_matrix(&view, scale);
        self.render_machines(&view, scale);
        self.render_recent(&view, arrivals, is_live, scale)?;
        self.render_busiest(&view, scale);
        Ok(())
    }

    /// The height of a text line in a ledger row
    fn line_height(&self, scale: f64) -> i32 {
        let text = activity_layout(self.base().window(), "Ay", 12.0 * scale, pango::Weight::Normal, false);
        text.pixel_extents().1.height()
    }

    /// The share of all messages, as the Usage share bars. It stands 4 px under the descender line of its row text.
    fn share_bar(&self, row: &ShareRow, scale: f64, [spacing, end]: [i32; 2]) -> gtk::Box {
        let palette = self.base().palette();
        let bar = UsageBar::new(px(scale, 3), Some(&palette.track), -1, 0.0);
        let segment = BarSegment { value: Number::Int(row.total as i128), color: palette.accent.clone(), tip: None };
        bar.set_segments([segment], row.fraction);
        let bars = line(px(scale, spacing));
        bars.set_margin_top(px(scale, 4));
        bars.set_margin_bottom(row.bottom);
        bars.add_css_class("asb-msg-bar-row");
        bars.append(&bar);
        bars.append(&slot(px(scale, end)));
        bars
    }

    fn render_machines(&self, view: &MessagesView, scale: f64) {
        remove_children(&self.stats.machine_rows);
        for MachineLine { name, dots, bar } in machine_lines(view, scale, self.line_height(scale)) {
            let row = line(px(scale, 6));
            row.set_margin_top(bar.top);
            row.add_css_class("asb-msg-machine-row");
            let marks = line(px(scale, 3));
            for (index, is_offline) in &dots {
                let dot = ActivityWindow::hue_dot(*index, *is_offline);
                dot.add_css_class("asb-msg-dot");
                dot.set_size_request(px(scale, 7), px(scale, 7));
                marks.append(&dot);
            }
            if dots.len() == 1 {
                // The empty place of a second dot: all names start at one x.
                marks.append(&slot(px(scale, 7)));
            }
            row.append(&marks);
            let text = label(&name, Some("asb-msg-small"));
            keep_hyphens(&text);
            text.set_ellipsize(pango::EllipsizeMode::End);
            row.append(&text);
            let value = end_count(&bar.count, "asb-msg-small");
            value.add_css_class("asb-mono");
            value.set_hexpand(true);
            row.append(&value);
            row.append(&slot(px(scale, 18)));
            let barred = column(0);
            barred.set_tooltip_text(Some(c_text(&bar.tip)));
            set_accessible_label(&barred, &bar.spoken);
            barred.append(&row);
            // The track starts at the section edge, under the dot slot, as the Busiest pairs track.
            barred.append(&self.share_bar(&bar, scale, [6, 18]));
            self.stats.machine_rows.append(&barred);
        }
    }

    fn render_recent(
        &self,
        view: &MessagesView,
        arrivals: &[Message],
        is_live: bool,
        scale: f64,
    ) -> Result<(), BadReply> {
        let list = &self.stats.recent;
        remove_children(list);
        self.stats.recent_rows.take();
        // The time column is as wide as its widest label, so the routes start at one x.
        let times = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        for item in recent(view, self.now_ms()?, &self.base().period(), arrivals, is_live)? {
            let row = self.recent_row(&item, &times, scale);
            if item.is_new {
                let slide = gtk::Revealer::builder()
                    .transition_type(gtk::RevealerTransitionType::SlideDown)
                    .transition_duration(200)
                    .child(&row)
                    .build();
                list.append(&slide);
                slide.set_reveal_child(true);
            } else {
                list.append(&row);
            }
            self.stats.recent_rows.borrow_mut().push(row);
        }
        let totals = totals(view);
        let row = ledger_button(&["asb-msg-recent", "asb-msg-ledger-row"]);
        row.set_tooltip_text(Some(&totals.all_tip));
        let content = line(px(scale, 8));
        content.append(&gtk::Label::builder().label("All messages").xalign(0.0).hexpand(true).build());
        content.append(&end_count(&totals.count, "asb-mono"));
        content.append(&chevron(scale));
        row.set_child(Some(&content));
        set_accessible_label(&row, &totals.all_spoken);
        let open = self.call(|window| window.open_kind(Thread::All, true));
        row.connect_clicked(move |_| open());
        list.append(&row);
        Ok(())
    }

    fn recent_row(&self, item: &Recent, times: &gtk::SizeGroup, scale: f64) -> gtk::Button {
        let row = ledger_button(&["asb-msg-recent", "asb-msg-ledger-row"]);
        let content = line(px(scale, 8));
        let when = label(&item.when, Some("asb-mono"));
        when.add_css_class("asb-dim");
        times.add_widget(&when);
        content.append(&when);
        let route = label(&item.route, None);
        route.set_hexpand(true);
        route.set_ellipsize(pango::EllipsizeMode::End);
        keep_hyphens(&route);
        content.append(&route);
        // A status shows only when it is not Accepted, as in a thread.
        if item.status != Status::Accepted {
            let icon = status_icon(item.status, px(scale, 14));
            icon.set_tooltip_text(Some(c_text(&item.label)));
            icon.add_css_class(&format!("asb-msg-stt-{}", item.status.id()));
            set_accessible_label(&icon, &item.label);
            content.append(&icon);
        }
        content.append(&chevron(scale));
        row.set_child(Some(&content));
        set_accessible_label(&row, &item.spoken);
        let (pair, id) = (item.pair.clone(), item.message_id.clone());
        let open = self.call(move |window| window.open_message(pair.clone(), id.clone()));
        row.connect_clicked(move |_| open());
        row
    }

    /// Busiest pairs: the 5 pairs with the most messages, in the Recent row style; a row lights its chord on the table.
    fn render_busiest(&self, view: &MessagesView, scale: f64) {
        remove_children(&self.stats.busiest);
        self.table.set_hover_row(None);
        for item in busiest(view, scale, self.line_height(scale)) {
            self.stats.busiest.append(&self.busiest_row(&item, scale));
        }
    }

    fn busiest_row(&self, item: &BusyLine<'_>, scale: f64) -> gtk::Button {
        let bar = &item.bar;
        let row = ledger_button(&["asb-msg-recent", "asb-msg-busy", "asb-msg-ledger-row"]);
        row.set_tooltip_text(Some(c_text(&bar.tip)));
        let content = column(0);
        let main = line(px(scale, 8));
        main.set_margin_top(bar.top);
        main.add_css_class("asb-msg-busy-main");
        let route = line(px(scale, 4));
        route.set_hexpand(true);
        let [a, b] = item.names;
        for (text, cut) in
            [(a, pango::EllipsizeMode::Middle), ("⇄", pango::EllipsizeMode::None), (b, pango::EllipsizeMode::Middle)]
        {
            let name = label(text, None);
            name.set_ellipsize(cut);
            keep_hyphens(&name);
            route.append(&name);
        }
        main.append(&route);
        main.append(&end_count(&bar.count, "asb-mono"));
        main.append(&chevron(scale));
        content.append(&main);
        if let Some(failed) = &bar.failed {
            // 2 px under the 26 px route line.
            let line = line(px(scale, 4));
            line.set_margin_top(bar.failed_top);
            line.add_css_class("asb-msg-busy-fail");
            let icon = status_icon(Status::NotSent, px(scale, 12));
            icon.add_css_class("asb-msg-stw-not-sent");
            line.append(&icon);
            line.append(&label(failed, Some("asb-dim")));
            content.append(&line);
        }
        // The bar ends at the right edge of the count column, not under the chevron.
        content.append(&self.share_bar(bar, scale, [8, 16]));
        row.set_child(Some(&content));
        set_accessible_label(&row, &bar.spoken);
        let key = item.key.clone();
        let open = self.call(move |window| window.open_kind(Thread::Pair(key.clone()), true));
        row.connect_clicked(move |_| open());
        self.light_with_row(&row, &item.key);
        row
    }

    /// The pointer or the focus on a row lights its chord as a chord hover does; a pair with an unseated session lights nothing.
    fn light_with_row(&self, row: &gtk::Button, key: &PairKey) {
        let flags = std::rc::Rc::new(Cell::new((false, false)));
        let change = |set: fn(&mut (bool, bool), bool), is_on: bool| {
            let (flags, key) = (flags.clone(), key.clone());
            self.call(move |window| {
                let mut now = flags.get();
                set(&mut now, is_on);
                flags.set(now);
                window.busiest_lit(&key, now.0 || now.1);
            })
        };
        let pointer = gtk::EventControllerMotion::new();
        let (enter, leave) =
            (change(|flags, is_on| flags.0 = is_on, true), change(|flags, is_on| flags.0 = is_on, false));
        pointer.connect_enter(move |_, _, _| enter());
        pointer.connect_leave(move |_| leave());
        row.add_controller(pointer);
        let focus = gtk::EventControllerFocus::new();
        let (enter, leave) =
            (change(|flags, is_on| flags.1 = is_on, true), change(|flags, is_on| flags.1 = is_on, false));
        focus.connect_enter(move |_| enter());
        focus.connect_leave(move |_| leave());
        row.add_controller(focus);
    }

    fn busiest_lit(&self, key: &PairKey, is_lit: bool) {
        let shown = self.table.hover().row;
        let is_shown = shown.as_ref() == Some(key);
        let wanted = if is_lit && self.table.chord_keys().contains(key) {
            Some(key.clone())
        } else if is_shown {
            None
        } else {
            return;
        };
        if wanted != shown {
            self.table.set_hover_row(wanted);
            self.table.changed();
        }
    }
}
