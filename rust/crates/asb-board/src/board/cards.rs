//! The cards: their content in each view, their marks and sizes, the hover, and the settings of Preferences that change them.

use std::f64::consts::PI;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{cairo, gdk, gio, glib, graphene, pango};
use serde_json::{Value, json};

use super::render::RenderOptions;
use super::window::SwitchboardWindow;
use crate::logic::cards::actions::ShownList;
use crate::logic::cards::corner::card_mark;
use crate::logic::cards::times::now_ms;
use crate::logic::cards::{
    INK_MOVES, MORE_ID, RowMark, STATES, WHERE_GLYPH_INK, attention_indicator, attention_signature, background_counts,
    background_gaps, can_open_row, provider_icon, quiet_card, row_where, shows_multi_agent_mode, source_marker_color,
    view_only_tone,
};
use crate::logic::layout_file::BoardView;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::logic::zoom::{corner_reserve, zoomed};
use crate::net::request::{Method, Reply};
use crate::ui::callback::{guard, print_error};
use crate::ui::helpers::{c_text, label, rgba, set_css_class, theme_color};
use crate::ui::host::{BackgroundItem, BackgroundParts, Card, CardParts, InkGlyph, InkPlace};
use crate::ui::icons::set_icon;
use crate::ui::marker::SourceMarker;
use crate::ui::thread::CardThread;
use crate::ui::titles::{CardTitle, CompactTitle, FolderCaption, WhereCaption};
use crate::ui::{BaseSize, base_size, set_base_size};

/// A part of a card that ASB makes only when the card first needs it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardPart {
    /// The clock of a usage limit
    Clock,
    Mute,
    MuteTime,
    /// Where the session runs
    Where,
    Background,
    /// The text after a copy or a mute
    Feedback,
    /// The line of the multi-agent mode, only in Comfortable
    Thread,
}

fn set_activatable(widget: &gtk::Widget, is_activatable: bool) {
    if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
        row.set_activatable(is_activatable);
    }
}

fn dim_icon(css_class: &str) -> gtk::Image {
    let icon = gtk::Image::builder().visible(false).valign(gtk::Align::Center).build();
    icon.add_css_class(css_class);
    icon.add_css_class("dim-label");
    icon
}

fn baseline_label(css_class: &str) -> gtk::Label {
    let label = label("", Some(css_class));
    label.set_valign(gtk::Align::BaselineCenter);
    label
}

/// An icon whose ink center goes on the cap band of the caption beside it (`center_on_caption`); 1 px down until the font is measured
fn caption_icon(icon: gtk::Image, caption: &gtk::Label) -> InkGlyph<gtk::Image> {
    icon.add_css_class("asb-ink-y1");
    let place = Rc::new(InkPlace::default());
    place.moved.set((0, 1));
    let (measured, weak) = (place.clone(), caption.downgrade());
    icon.connect_map(move |icon| {
        if let Some(caption) = weak.upgrade() {
            measure_icon(icon, &measured, &caption);
        }
    });
    InkGlyph { widget: icon, place }
}

fn circle(context: &cairo::Context, center: f64, radius: f64) {
    context.arc(center, center, radius, 0.0, 2.0 * PI);
}

fn set_source(context: &cairo::Context, color: &gdk::RGBA) {
    let [red, green, blue, alpha] = [color.red(), color.green(), color.blue(), color.alpha()].map(f64::from);
    context.set_source_rgba(red, green, blue, alpha);
}

/// The card ring: 10 px outer, 2 px stroke, eight 27° dashes with the first centered at the top.
pub(crate) fn draw_discard_offer(area: &gtk::DrawingArea, context: &cairo::Context, width: i32, height: i32) {
    set_source(context, &area.color());
    // The ring is 12 px at zoom 100 and scales with the board zoom.
    context.scale(f64::from(width) / 12.0, f64::from(height) / 12.0);
    context.set_line_width(2.0);
    let half = 13.5_f64.to_radians();
    for index in 0..8 {
        let middle = -PI / 2.0 + f64::from(index) * PI / 4.0;
        context.new_sub_path();
        context.arc(6.0, 6.0, 4.0, middle - half, middle + half);
        let _ = context.stroke();
    }
}

/// The move of a glyph: a step only for more than half a pixel
fn ink_step(error: f64) -> i32 {
    if error.abs() > 0.5 { py::round_half_even(error) as i32 } else { 0 }
}

fn within_moves(moved: i32) -> i32 {
    moved.clamp(INK_MOVES[0], INK_MOVES[INK_MOVES.len() - 1])
}

fn move_glyph(glyph: &impl IsA<gtk::Widget>, place: &InkPlace, (x, y): (i32, i32)) {
    clear_glyph_moves(glyph, place);
    for (axis, moved) in [("x", x), ("y", y)] {
        if moved != 0 {
            glyph.add_css_class(&format!("asb-ink-{axis}{moved}"));
        }
    }
    place.moved.set((x, y));
}

fn clear_glyph_moves(glyph: &impl IsA<gtk::Widget>, place: &InkPlace) {
    glyph.set_margin_start(0);
    glyph.set_margin_end(0);
    glyph.set_margin_top(0);
    glyph.set_margin_bottom(0);
    for axis in ["x", "y"] {
        for moved in INK_MOVES {
            glyph.remove_css_class(&format!("asb-ink-{axis}{moved}"));
        }
    }
    place.moved.set((0, 0));
}

/// Runs `center` in the next three layout frames, once at a time.
fn measure_frames<T: IsA<gtk::Widget>>(glyph: &T, place: &Rc<InkPlace>, center: impl Fn(&T, &InkPlace) + 'static) {
    if place.frames.get() > 0 {
        return;
    }
    place.frames.set(3);
    let place = place.clone();
    glyph.add_tick_callback(move |glyph, _| {
        guard((), || center(glyph, &place));
        place.frames.set(place.frames.get().saturating_sub(1));
        if place.frames.get() > 0 { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
    });
}

/// The box that a mark glyph is centered in by its ink: the Comfortable read button for a bare passive "?", the disc
/// for a "?" or "!" disc in both views. A Compact passive "?" has no read button and keeps its place.
/// `true`: the box is the disc.
fn glyph_center(card: &Card) -> Option<(gtk::Widget, bool)> {
    let parts = card.parts.borrow();
    let dot = parts.dot.as_ref()?;
    if !dot.has_css_class("asb-question") && !dot.has_css_class("asb-alert") {
        return None;
    }
    if !dot.has_css_class("asb-passive") {
        return Some((dot.clone().upcast(), true));
    }
    Some((parts.read_button.clone()?.upcast(), false))
}

/// The place of the line of the multi-agent mode: from below the app icon to the middle of the footer line
fn thread_place(overlay: &gtk::Overlay, mark: &gtk::Image, footer: &gtk::Stack) -> Option<gdk::Rectangle> {
    let (icon, line) = (mark.compute_bounds(overlay)?, footer.compute_bounds(overlay)?);
    let middle = |bounds: &graphene::Rect| bounds.y() + bounds.height() / 2.0;
    // The icon is in the middle of its widget, which can be as high as the folder line.
    let size = mark.pixel_size() as f32;
    let top = (middle(&icon) + size / 2.0).round() + (size * 0.3).round();
    let left = (icon.x() + (icon.width() - 1.0) / 2.0).floor();
    let height = middle(&line).round() - top;
    Some(gdk::Rectangle::new(left as i32, top as i32, 1, height.max(0.0) as i32))
}

fn card_of(widget: &impl IsA<gtk::Widget>) -> Option<Rc<Card>> {
    Card::of(&widget.ancestor(gtk::ListBoxRow::static_type())?)
}

/// The centering reads the font and allocation of the mapped label, so a new card or a font change runs it again.
fn measure_glyph(glyph: &gtk::Label, place: &Rc<InkPlace>) {
    if glyph.is_mapped() && card_of(glyph).as_deref().and_then(glyph_center).is_some() {
        measure_frames(glyph, place, center_glyph);
    }
}

/// Centers a mark glyph by its actual font ink after style and allocation, with at most three layout frames.
fn center_glyph(glyph: &gtk::Label, place: &InkPlace) {
    let Some((center, is_disc)) = card_of(glyph).as_deref().and_then(glyph_center) else { return };
    let Some(point) = glyph.compute_point(&center, &graphene::Point::new(0.0, 0.0)) else { return };
    let (ink, _) = glyph.layout().extents();
    let (x, y) = glyph.layout_offsets();
    let middle = |start: i32, size: i32| (f64::from(start) + f64::from(size) / 2.0) / f64::from(pango::SCALE);
    let error_x = f64::from(center.width()) / 2.0 - f64::from(point.x()) - f64::from(x) - middle(ink.x(), ink.width());
    let error_y =
        f64::from(center.height()) / 2.0 - f64::from(point.y()) - f64::from(y) - middle(ink.y(), ink.height());
    if is_disc {
        // A disc keeps its size: a CSS margin pair of n and -n moves the glyph n px (INK_MOVES).
        let (old_x, old_y) = place.moved.get();
        let moved = (within_moves(old_x + ink_step(error_x)), within_moves(old_y + ink_step(error_y)));
        if moved != (old_x, old_y) {
            move_glyph(glyph, place, moved);
        }
    } else {
        // Whole-pixel steps: a margin pair that changes by 2 px moves the centered label 1 px with no rounding of the parent.
        let x = glyph.margin_start() - glyph.margin_end() + 2 * ink_step(error_x);
        let y = glyph.margin_top() - glyph.margin_bottom() + 2 * ink_step(error_y);
        glyph.set_margin_start(x.max(0));
        glyph.set_margin_end((-x).max(0));
        glyph.set_margin_top(y.max(0));
        glyph.set_margin_bottom((-y).max(0));
    }
}

/// As `measure_glyph`: a new card, a new glyph, a font change, or a zoom measures the icon again.
fn measure_icon(icon: &gtk::Image, place: &Rc<InkPlace>, caption: &gtk::Label) {
    if icon.is_mapped() {
        let caption = caption.downgrade();
        measure_frames(icon, place, move |icon, place| {
            if let Some(caption) = caption.upgrade() {
                center_on_caption(icon, place, &caption);
            }
        });
    }
}

/// The first and the last ink row of a footer glyph, from the name of its file
fn glyph_ink(icon: &gtk::Image) -> Option<(f64, f64)> {
    let file = icon.gicon().and_downcast::<gio::FileIcon>()?.file().path()?;
    let name = file.file_stem()?.to_str()?;
    WHERE_GLYPH_INK.into_iter().find(|(known, _)| *known == name).map(|(_, rows)| rows)
}

/// Moves a footer glyph (terminal, machine, command, or agent) in whole px so that its ink center is on the center of the
/// cap band (the ink of H) of the caption beside it, with at most three layout frames.
fn center_on_caption(icon: &gtk::Image, place: &InkPlace, caption: &gtk::Label) {
    let Some(rows) = glyph_ink(icon).filter(|_| caption.is_mapped()) else { return };
    let Some(card) = icon.ancestor(gtk::ListBoxRow::static_type()) else { return };
    let (Some(bounds), Some(point)) =
        (icon.compute_bounds(&card), caption.compute_point(&card, &graphene::Point::new(0.0, 0.0)))
    else {
        return;
    };
    let size = f64::from(icon.pixel_size());
    let ink = f64::from(bounds.y()) + (f64::from(bounds.height()) - size) / 2.0 + (rows.0 + rows.1) / 2.0 / 12.0 * size;
    let (_, y) = caption.layout_offsets();
    let cap = caption.create_pango_layout(Some("H"));
    let (cap_ink, _) = cap.extents();
    let units = |value: f64| value / f64::from(pango::SCALE);
    let shift = units(f64::from(caption.layout().baseline() - cap.baseline()));
    let cap_middle = units(f64::from(cap_ink.y()) + f64::from(cap_ink.height()) / 2.0);
    let error = f64::from(point.y()) + f64::from(y) + shift + cap_middle - ink;
    let old = place.moved.get().1;
    let moved = within_moves(old + ink_step(error));
    if moved != old {
        move_glyph(icon, place, (0, moved));
    }
}

impl SwitchboardWindow {
    // The sizes

    /// The card sizes that the code sets and that stand for CSS sizes the zoom scales: the folder line keeps clear of the corner
    /// at rest, the Read slot is as large as its button, and the Compact mark cell holds its zoomed marks.
    pub(super) fn zoom_card_sizes(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        let zoom = self.state().board_zoom();
        let size = |px: i32| zoomed(px.into(), zoom);
        card.zoom.set(Some(zoom));
        let parts = card.parts.borrow().clone();
        if let Some(workspace) = &parts.workspace {
            workspace.set_margin_end(corner_reserve(zoom));
        }
        if let Some(actions) = &parts.actions {
            actions.set_spacing(size(2));
            actions.set_margin_end(size(5));
        }
        if let Some(slot) = &parts.read_slot {
            slot.set_size_request(size(24), size(24));
        }
        if let Some(cell) = &parts.mark_cell {
            cell.set_size_request(size(14), -1);
        }
        if let (Some(title), Some(footer)) = (&parts.title, &parts.footer_stack) {
            // The title and the footer start under the folder: the zoomed provider mark and its 7 px spacing.
            title.set_margin_start(size(14) + 7);
            footer.set_margin_start(size(14) + 7);
        }
        self.zoom_background_gap(widget);
        self.zoom_widget_icons(widget);
    }

    /// The zoomed gap from the state to the background counters: the margin adds to the spacing of the parent line.
    fn zoom_background_gap(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        let root = card.parts.borrow().background.as_ref().map(|background| background.root.clone());
        if let (Some(root), Some(view)) = (root, card.view.get())
            && let Some(line) = root.parent().and_downcast::<gtk::Box>()
        {
            let gap = zoomed(background_gaps(view)[0].into(), self.state().board_zoom());
            root.set_margin_start((gap - line.spacing()).max(0));
        }
    }

    fn size_icon(&self, icon: &gtk::Widget, px: i32) {
        let size = zoomed(px.into(), self.state().board_zoom());
        match icon.downcast_ref::<gtk::Image>() {
            Some(image) => image.set_pixel_size(size),
            None => icon.set_size_request(size, size),
        }
    }

    /// An image or drawn mark of a card, the row panel, or the card tooltip: px at zoom 100, in whole px at the board zoom.
    pub(crate) fn zoom_icon<T: IsA<gtk::Widget>>(&self, icon: T, px: i32) -> T {
        let widget = icon.upcast_ref();
        set_base_size(widget, BaseSize { icon: Some(px), ..base_size(widget) });
        self.size_icon(widget, px);
        icon
    }

    /// The space between the children of a box: px at zoom 100, in whole px at the board zoom.
    pub(crate) fn zoom_spacing(&self, line: gtk::Box, px: i32) -> gtk::Box {
        let widget = line.upcast_ref();
        set_base_size(widget, BaseSize { spacing: Some(px), ..base_size(widget) });
        line.set_spacing(zoomed(px.into(), self.state().board_zoom()));
        line
    }

    /// Gives each `zoom_icon` image and `zoom_spacing` gap below this widget its size at the board zoom.
    pub(crate) fn zoom_widget_icons(&self, root: &gtk::Widget) {
        let mut widgets = vec![root.clone()];
        while let Some(widget) = widgets.pop() {
            let size = base_size(&widget);
            if let Some(px) = size.icon {
                self.size_icon(&widget, px);
            }
            if let (Some(px), Some(line)) = (size.spacing, widget.downcast_ref::<gtk::Box>()) {
                line.set_spacing(zoomed(px.into(), self.state().board_zoom()));
            }
            widgets.extend(std::iter::successors(widget.first_child(), WidgetExt::next_sibling));
        }
    }

    // The settings of Preferences

    /// Saves the Sounds option. Off: this board plays no sound for the engine's sound events.
    pub fn change_sounds(&self) {
        let setting = &self.pages().sounds_setting;
        let (is_on, old) = (setting.is_active(), self.state().layout.borrow().sounds);
        if is_on != old && !self.show_layout_result(&self.save_layout(|layout| layout.sounds = is_on)) {
            setting.set_active(old);
        }
    }

    /// Saves the Background counts option; the cards on screen and an open row panel follow at once.
    pub fn change_background_counts(&self) {
        let setting = &self.pages().background_counts_setting;
        let (is_on, old) = (setting.is_active(), self.state().layout.borrow().background_counts);
        if is_on == old {
            return;
        }
        if !self.show_layout_result(&self.save_layout(|layout| layout.background_counts = is_on)) {
            setting.set_active(old);
            return;
        }
        for widget in self.shown_cards() {
            let row = Card::of(&widget).map(|card| card.row.borrow().clone()).unwrap_or_default();
            if row.text("id") != MORE_ID {
                self.update_background_items(&widget);
                self.update_open_state(&widget, now_ms());
                widget.trigger_tooltip_query();
            }
        }
        self.sync_row_panel();
    }

    /// The engine has this value of Persistent unread.
    pub fn sync_unread_setting(&self, is_persistent: bool) {
        let pages = self.pages();
        if !pages.is_unread_loading.get() {
            pages.is_syncing_unread.set(true);
            pages.persistent_unread.set_active(is_persistent);
            pages.is_syncing_unread.set(false);
        }
    }

    /// The choice in Preferences changed.
    pub fn change_unread_setting(&self) {
        let pages = self.pages();
        if pages.is_syncing_unread.get() || pages.is_unread_loading.replace(true) {
            return;
        }
        pages.persistent_unread.set_sensitive(false);
        let body = json!({ "persistentUnread": pages.persistent_unread.is_active() });
        self.request("/api/settings/unread".into(), Method::POST, Some(body), None, |window, reply, _| {
            if window.state().is_closed.get() {
                return;
            }
            let pages = window.pages();
            pages.is_unread_loading.set(false);
            pages.persistent_unread.set_sensitive(true);
            let error = reply.as_ref().err().map(|error| error.text.clone()).unwrap_or_default();
            pages.unread_setting_error.set_label(c_text(&error));
            match reply {
                Ok(Reply::Data(reply)) => window.take_unread_setting(reply),
                _ => window.sync_unread_setting(window.saved_unread_setting()),
            }
        });
    }

    /// The value of Persistent unread in the list
    fn saved_unread_setting(&self) -> bool {
        let dashboard = self.state().refresh.dashboard.borrow();
        dashboard.as_ref().and_then(|dashboard| dashboard.get("persistentUnread")?.as_bool()).unwrap_or(true)
    }

    fn take_unread_setting(&self, mut reply: Row) {
        let Some(is_persistent) = reply.get("persistentUnread") else {
            print_error("KeyError: 'persistentUnread'");
            return;
        };
        self.sync_unread_setting(is_persistent.as_bool().unwrap_or(true));
        let Some(Value::Object(dashboard)) = reply.remove("dashboard") else {
            print_error("KeyError: 'dashboard'");
            return;
        };
        let (refresh, dashboard) = (&self.state().refresh, Rc::new(dashboard));
        refresh.dashboard.replace(Some(dashboard.clone()));
        refresh.etag.take();
        refresh.shown.replace(Some(ShownList::new(dashboard)));
        self.render(RenderOptions::default());
        self.refresh(true, false);
    }

    pub fn quit_engine(&self) {
        let pages = self.pages();
        pages.quit_engine_button.set_sensitive(false);
        pages.quit_engine_error.set_label("");
        self.request("/api/engine/stop".into(), Method::POST, Some(json!({})), None, |window, reply, _| {
            if window.state().is_closed.get() {
                return;
            }
            match reply {
                Err(error) => {
                    window.pages().quit_engine_button.set_sensitive(true);
                    window.pages().quit_engine_error.set_label(c_text(&error.text));
                }
                Ok(_) => window.close(),
            }
        });
    }

    // A card

    /// A new card for a session
    pub(super) fn session_row(&self, row: &Rc<Row>) -> gtk::Widget {
        let widget: gtk::Widget = gtk::ListBoxRow::builder().selectable(false).build().upcast();
        widget.add_css_class("asb-session");
        widget.add_css_class("asb-unhovered");
        let identity = row.text("id");
        let card = Card::attach(&widget, identity, CardParts::default());
        widget.set_has_tooltip(true);
        let query = self.with(false, |window, (widget, tooltip): (gtk::Widget, gtk::Tooltip)| {
            window.query_row_tooltip(&widget, &tooltip)
        });
        let handler =
            widget.connect_query_tooltip(move |widget, _, _, _, tooltip| query((widget.clone(), tooltip.clone())));
        card.tooltip_handler.replace(Some(handler));
        for (controller, handlers) in self.card_controllers(identity) {
            widget.add_controller(controller.clone());
            card.controllers.borrow_mut().push((controller, handlers));
        }
        self.update_session_row(&widget, row);
        widget
    }

    fn card_controllers(&self, identity: &str) -> Vec<(gtk::EventController, Vec<glib::SignalHandlerId>)> {
        let key: Rc<str> = identity.into();
        let capture = gtk::PropagationPhase::Capture;
        let mut controllers: Vec<(gtk::EventController, Vec<glib::SignalHandlerId>)> = Vec::new();

        let keys = gtk::EventControllerKey::builder().propagation_phase(capture).build();
        let (identity, stop) = (key.clone(), glib::Propagation::Stop);
        let pressed = self.with(glib::Propagation::Proceed, move |window, (key, modifiers)| {
            if window.row_key(key, modifiers, &identity) { stop } else { glib::Propagation::Proceed }
        });
        let handler = keys.connect_key_pressed(move |_, key, _, modifiers| pressed((key, modifiers)));
        controllers.push((keys.upcast(), vec![handler]));

        let focus = gtk::EventControllerFocus::new();
        let identity = key.clone();
        let entered = self.on(move |window, controller: gtk::EventControllerFocus| {
            window.state().keys.focused_id.replace(Some(identity.to_string()));
            if let Some(card) = controller.widget() {
                window.ensure_card_controls(&card);
            }
        });
        let handler = focus.connect_enter(move |controller| entered(controller.clone()));
        controllers.push((focus.upcast(), vec![handler]));

        let motion = gtk::EventControllerMotion::new();
        let hovered = self.on(|window, controller: gtk::EventControllerMotion| window.row_hover(&controller));
        let handler = motion.connect_contains_pointer_notify(move |controller| hovered(controller.clone()));
        controllers.push((motion.upcast(), vec![handler]));

        // The row panel opens on the right-button release. A panel that maps while the button is down gets the
        // pointer grab with no pointer enter, and GDK then takes the next click on the panel for a click outside it.
        let context = gtk::GestureClick::builder().button(3).build();
        let identity = key.clone();
        let released = self.on(move |window, (gesture, x, y): (gtk::GestureClick, f64, f64)| {
            window.row_context(gesture.upcast_ref(), &identity, x, y);
        });
        let handler = context.connect_released(move |gesture, _, x, y| released((gesture.clone(), x, y)));
        controllers.push((context.upcast(), vec![handler]));

        let click = gtk::GestureClick::builder().button(1).build();
        let released = self.on(|window, (gesture, count): (gtk::GestureClick, i32)| {
            if let Some(card) = gesture.widget() {
                window.row_no_open_click(&card, count);
            }
        });
        let handler = click.connect_released(move |gesture, count, _, _| released((gesture.clone(), count)));
        controllers.push((click.upcast(), vec![handler]));

        let drag = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        let identity = key.clone();
        let prepared = self.with(None, move |window, point| window.pin_drag_prepare(&identity, point));
        let ended = self.call(|window| {
            window.state().actions.dragged.take();
        });
        let handlers =
            vec![drag.connect_prepare(move |_, x, y| prepared((x, y))), drag.connect_drag_end(move |_, _, _| ended())];
        controllers.push((drag.upcast(), handlers));

        let drop = gtk::DropTarget::new(glib::Type::STRING, gdk::DragAction::MOVE);
        let identity = key.clone();
        let dropped = self.with(false, move |window, (value, y): (String, f64)| window.pin_drop(&value, y, &identity));
        let handler = drop.connect_drop(move |_, value, _, y| value.get().is_ok_and(|value| dropped((value, y))));
        controllers.push((drop.upcast(), vec![handler]));

        if &*key != MORE_ID {
            let press = gtk::GestureLongPress::builder().touch_only(true).propagation_phase(capture).build();
            let pressed = self.on(move |window, (gesture, x, y): (gtk::GestureLongPress, f64, f64)| {
                if window.state().cards.focus_widgets.borrow().get(&key).is_some() {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                }
                window.row_context(gesture.upcast_ref(), &key, x, y);
            });
            let handler = press.connect_pressed(move |gesture, x, y| pressed((gesture.clone(), x, y)));
            controllers.push((press.upcast(), vec![handler]));
        }
        controllers
    }

    fn row_context(&self, gesture: &gtk::Gesture, identity: &str, x: f64, y: f64) {
        let card = self.state().cards.focus_widgets.borrow().get(identity).cloned();
        if let Some(card) = card {
            self.show_context(&card, Some((x, y)), Some(gesture));
        }
    }

    /// A primary click on the body of a card that ASB cannot open says why (`open_row`); a card button claims its own click.
    fn row_no_open_click(&self, widget: &gtk::Widget, count: i32) {
        let can_open = widget.downcast_ref::<gtk::ListBoxRow>().is_some_and(ListBoxRowExt::is_activatable);
        if count >= 1 && !can_open && self.open_panel().is_none() {
            self.open_row(widget, None);
        }
    }

    /// The card leaves the board for good.
    pub fn release_row(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        self.restore_card_controls(Some(widget));
        self.clear_read_feedback(widget);
        self.cancel_card_copy(widget);
        self.clear_message_light(widget);
        card.last_read_at.set(None);
        card.tooltip.take();
        card.tooltip_key.take();
        if let Some(handler) = card.tooltip_handler.take() {
            widget.disconnect(handler);
        }
        for (controller, handlers) in card.controllers.take() {
            for handler in handlers {
                controller.disconnect(handler);
            }
            widget.remove_controller(&controller);
        }
        self.drop_hover_buttons(&card);
        // Free the panel first, or GTK frees its card and leaves the panel pointing to freed memory.
        let children: Vec<_> = std::iter::successors(widget.first_child(), WidgetExt::next_sibling).collect();
        for panel in children.iter().filter_map(|child| child.downcast_ref::<gtk::Popover>()) {
            panel.popdown();
            panel.unparent();
        }
        if let Some(column) = widget.parent().and_downcast::<gtk::ListBox>() {
            column.remove(widget);
        }
    }

    /// Hides the tags of the Copy, Mute, and Drawer buttons, and takes the buttons out of the card.
    fn drop_hover_buttons(&self, card: &Card) {
        let parts = card.parts.borrow().clone();
        for button in [parts.copy_button, parts.mute_button, parts.drawer_button].iter().flatten() {
            self.hide_copy_tag(button, false);
        }
        let mut parts = card.parts.borrow_mut();
        parts.copy_button = None;
        parts.mute_button = None;
        parts.drawer_button = None;
    }

    pub fn clear_read_feedback(&self, widget: &gtk::Widget) {
        if let Some(card) = Card::of(widget) {
            card.read_timer.stop();
            card.read_generation.set(card.read_generation.get() + 1);
        }
    }

    // The hover

    /// A class on the card in place of the hover pseudo-class, so a hover change on the strip or a column does not restyle every card.
    fn row_hover(&self, controller: &gtk::EventControllerMotion) {
        let Some(widget) = controller.widget() else { return };
        let is_hovered = controller.contains_pointer();
        // A stale GTK pointer target under a still pointer on the row panel is not a hover of a card behind it.
        let panel = self.open_panel().filter(|panel| is_hovered && panel.parent().as_ref() != Some(&widget));
        if !panel.is_some_and(|panel| Self::pointer_on_panel(&panel)) {
            self.set_row_hover(&widget, is_hovered);
        }
    }

    pub fn set_row_hover(&self, widget: &gtk::Widget, is_hovered: bool) {
        let hovered_card = &self.state().cards.hovered_card;
        let previous = hovered_card.borrow().clone();
        let is_same = previous.as_ref() == Some(widget);
        if is_hovered {
            self.ensure_card_controls(widget);
            if !is_same && !self.card_dismissed(widget) {
                self.restore_card_controls(None);
            }
            if let Some(previous) = previous.filter(|_| !is_same) {
                self.set_row_hover(&previous, false);
            }
            hovered_card.replace(Some(widget.clone()));
        } else if is_same {
            hovered_card.take();
        }
        widget.add_css_class(if is_hovered { "asb-hovered" } else { "asb-unhovered" });
        widget.remove_css_class(if is_hovered { "asb-unhovered" } else { "asb-hovered" });
        self.draw_pocket_text(widget);
        self.update_card_actions(widget, false);
        if !is_hovered {
            let parts = Card::of(widget).map(|card| card.parts.borrow().clone()).unwrap_or_default();
            for button in [parts.copy_button, parts.mute_button, parts.drawer_button].iter().flatten() {
                self.hide_copy_tag(button, true);
            }
        }
    }

    /// The widget under the pointer
    pub(super) fn picked_widget(&self) -> Option<gtk::Widget> {
        let pointer = WidgetExt::display(self).default_seat()?.pointer()?;
        let (x, y, _) = self.surface()?.device_position(&pointer)?;
        let (left, top) = self.surface_transform();
        self.pick(x - left, y - top, gtk::PickFlags::DEFAULT)
    }

    /// Gives the hover to the card under the pointer after the cards moved.
    pub(crate) fn sync_row_hover(&self) {
        let cards = &self.state().cards;
        let row = self.picked_widget().and_then(|picked| picked.ancestor(gtk::ListBoxRow::static_type()));
        let row = row.filter(|row| {
            row.is_ancestor(&self.widgets().list_body) && cards.focus_widgets.borrow().values().any(|card| card == row)
        });
        let hovered = cards.hovered_card.borrow().clone();
        match (row, hovered) {
            (Some(row), _) => self.set_row_hover(&row, true),
            (None, Some(hovered)) => self.set_row_hover(&hovered, false),
            (None, None) => {}
        }
    }

    // The content of a card

    /// Builds a rarely shown Comfortable part in its fixed place; Compact builds them with the card.
    pub fn ensure_card_part(&self, widget: &gtk::Widget, part: CardPart) {
        let Some(card) = Card::of(widget) else { return };
        let parts = card.parts.borrow().clone();
        match part {
            CardPart::Clock if parts.limit_clock.is_none() => {
                let Some(line) = &parts.footer_line else { return };
                let clock = self.limit_clock();
                line.prepend(&clock);
                card.parts.borrow_mut().limit_clock = Some(clock);
            }
            CardPart::Mute if parts.mute_glyph.is_none() => {
                let (Some(folder), Some(workspace)) = (&parts.folder, &parts.workspace) else { return };
                let glyph = self.mute_glyph();
                workspace.insert_child_after(&glyph, Some(folder));
                card.parts.borrow_mut().mute_glyph = Some(glyph);
            }
            CardPart::MuteTime if parts.mute_time.is_none() => {
                let Some(glyph) = &parts.mute_glyph else { return };
                let Some(line) = glyph.parent().and_downcast::<gtk::Box>() else { return };
                let is_comfortable = card.view.get() == Some(BoardView::Comfortable);
                let time = label("", Some(if is_comfortable { "caption" } else { "asb-state" }));
                time.add_css_class("asb-mute-time");
                time.add_css_class("dim-label");
                // The glyph and the time share a 4 px box in the glyph's place; the line keeps its own spacing.
                let pair = gtk::Box::builder().spacing(4).valign(gtk::Align::Center).build();
                line.insert_child_after(&pair, Some(glyph));
                line.remove(glyph);
                pair.append(glyph);
                pair.append(&time);
                let mut parts = card.parts.borrow_mut();
                parts.mute_box = Some(pair);
                parts.mute_time = Some(time);
            }
            CardPart::Where if parts.where_caption.is_none() => self.add_where(&card, &parts),
            CardPart::Background if parts.background.is_none() => {
                let Some(background) = self.add_background(&card, &parts) else { return };
                card.parts.borrow_mut().background = Some(background);
                self.zoom_background_gap(widget);
            }
            CardPart::Feedback if parts.feedback.is_none() => {
                let Some(footer) = &parts.footer_stack else { return };
                let feedback = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                feedback.add_css_class("asb-copy-feedback");
                feedback.append(&self.zoom_icon(gtk::Image::from_icon_name("object-select-symbolic"), 12));
                let text = label("", Some("caption"));
                text.add_css_class("asb-copy-feedback");
                feedback.append(&text);
                footer.add_named(&feedback, Some("copied"));
                card.parts.borrow_mut().feedback = Some(text);
            }
            CardPart::Thread if parts.thread.is_none() => {
                let (Some(actions), Some(mark), Some(footer)) = (&parts.actions, &parts.mark, &parts.footer_stack)
                else {
                    return;
                };
                let Some(overlay) = actions.parent().and_downcast::<gtk::Overlay>() else { return };
                let (mark, footer) = (mark.downgrade(), footer.downgrade());
                overlay.connect_get_child_position(move |overlay, child| {
                    let place = || thread_place(overlay, &mark.upgrade()?, &footer.upgrade()?);
                    if child.is::<CardThread>() { guard(None, place) } else { None }
                });
                let thread = CardThread::new();
                overlay.add_overlay(&thread);
                card.parts.borrow_mut().thread = Some(thread);
            }
            _ => {}
        }
    }

    fn limit_clock(&self) -> gtk::Image {
        let clock = gtk::Image::builder().icon_name("preferences-system-time-symbolic").visible(false).build();
        clock.add_css_class("asb-limit-clock");
        self.zoom_icon(clock, 12)
    }

    fn mute_glyph(&self) -> gtk::Image {
        let glyph = self.zoom_icon(dim_icon("asb-mute-glyph"), 12);
        set_icon(&glyph, Some("asb-muted-symbolic"));
        glyph
    }

    fn add_where(&self, card: &Card, parts: &CardParts) {
        let (Some(age), Some(line)) = (&parts.age, &parts.where_box) else { return };
        let caption = WhereCaption::new(Some(age));
        caption.add_css_class("caption");
        caption.add_css_class("asb-where");
        caption.add_css_class("dim-label");
        let text = caption.upcast_ref::<gtk::Label>();
        text.set_max_width_chars(12);
        caption.set_visible(false);
        caption.set_valign(gtk::Align::BaselineCenter);
        line.prepend(&caption);
        let icon = caption_icon(self.zoom_icon(dim_icon("asb-where-icon"), 11), text);
        // Gtk.Image exposes a baseline with an extra descent pixel; a centered box keeps it out of the text baseline.
        let icon_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
        icon_box.append(&icon.widget);
        line.prepend(&icon_box);
        // The free width of the line comes first, so the where box fills the line and the caption knows the room it has.
        // The 4 px gaps move to margins, so the empty space adds no gap of its own; a hidden age takes its gap with it.
        line.prepend(&caption.free_space());
        line.set_spacing(0);
        icon_box.set_margin_end(4);
        age.set_margin_start(4);
        line.set_halign(gtk::Align::Fill);
        let mut parts = card.parts.borrow_mut();
        parts.where_icon = Some(icon);
        parts.where_caption = Some(caption);
    }

    /// The counters after the state, commands first: a 12 px glyph and the count in the quiet caption color; a kind at 0 hides.
    fn add_background(&self, card: &Card, parts: &CardParts) -> Option<BackgroundParts> {
        let [_, kinds_gap, glyph_gap] = background_gaps(card.view.get()?);
        let line =
            |is_visible: bool| gtk::Box::builder().visible(is_visible).valign(gtk::Align::BaselineCenter).build();
        let root = self.zoom_spacing(line(true), kinds_gap);
        let items = ["command", "agent"].map(|kind| {
            let item = self.zoom_spacing(line(false), glyph_gap);
            let icon = self.zoom_icon(gtk::Image::builder().valign(gtk::Align::Center).build(), 12);
            set_icon(&icon, Some(&format!("asb-{kind}-symbolic")));
            let count = baseline_label("asb-background-count");
            for part in [icon.upcast_ref::<gtk::Widget>(), count.upcast_ref()] {
                part.add_css_class("asb-background");
                part.add_css_class("dim-label");
            }
            let icon = caption_icon(icon, &count);
            let icon_box =
                gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
            icon_box.append(&icon.widget);
            item.append(&icon_box);
            item.append(&count);
            root.append(&item);
            BackgroundItem { kind, root: item, icon, count }
        });
        let anchor: gtk::Widget = match &parts.state_box {
            Some(state) => state.clone().upcast(),
            None => parts.state.clone()?.upcast(),
        };
        anchor.parent().and_downcast::<gtk::Box>()?.insert_child_after(&root, Some(&anchor));
        Some(BackgroundParts { root, items })
    }

    /// The background counter items of a card; none while the Background counts option is off.
    pub(crate) fn update_background_items(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        let is_on = self.state().layout.borrow().background_counts;
        let counts = if is_on { background_counts(&card.row.borrow()) } else { Vec::new() };
        if !counts.is_empty() {
            self.ensure_card_part(widget, CardPart::Background);
        }
        let Some(background) = card.parts.borrow().background.clone() else { return };
        for item in &background.items {
            let shown = counts.iter().find(|count| count.kind == item.kind);
            if let Some(shown) = shown {
                item.count.set_label(&shown.count.to_string());
                item.root.set_tooltip_text(Some(&shown.words));
            }
            item.root.set_visible(shown.is_some());
            measure_icon(&item.icon.widget, &item.icon.place, &item.count);
        }
        background.root.set_visible(!counts.is_empty());
    }

    /// Shows the data of a session on its card.
    pub(crate) fn update_session_row(&self, widget: &gtk::Widget, row: &Rc<Row>) {
        let Some(card) = Card::of(widget) else { return };
        let (view, old) = (self.state().layout.borrow().view, card.row.borrow().clone());
        let (is_new, is_other_view) = (card.view.get().is_none(), card.view.get() != Some(view));
        let is_equal = || {
            Rc::ptr_eq(&old, row) || py::equal_maps(&old, row) && source_marker_color(&old) == source_marker_color(row)
        };
        if !is_other_view && is_equal() {
            self.update_drawer_style(widget);
            return;
        }
        let has_mark = matches!(
            attention_indicator(row, false),
            Some(RowMark::Question | RowMark::Alert | RowMark::Dot | RowMark::Stop)
        );
        let value = |row: &Row, key: &str| row.get(key).cloned().unwrap_or_default();
        let is_other = |key: &str| !py::equals(&value(&old, key), &value(row, key));
        let has_other_attention = || {
            let (old, new) = (attention_signature(&old), attention_signature(row));
            !old.iter().zip(&new).all(|(old, new)| py::equals(old, new))
        };
        if is_other_view || (has_mark || is_other("discardResult")) && has_other_attention() {
            self.clear_read_feedback(widget);
        }
        if !is_new && is_other("state") {
            self.state().actions.errors.borrow_mut().remove(row.text("id"));
        }
        card.row.replace(row.clone());
        self.update_drawer_style(widget);
        set_css_class(widget, "asb-idle-read", quiet_card(row));
        set_activatable(widget, can_open_row(row));
        if is_other_view {
            self.build_content(widget, &card, view);
        }
        self.update_content(widget, &card);
        card.time_signature.take();
        self.update_row_text(widget, now_ms());
    }

    /// Makes the content of a card for a view, with no data.
    fn build_content(&self, widget: &gtk::Widget, card: &Card, view: BoardView) {
        // The buttons that Escape hid go with the old content.
        self.restore_card_controls(Some(widget));
        card.view.set(Some(view));
        card.action_signature.take();
        self.cancel_card_copy(widget);
        self.drop_hover_buttons(card);
        let old = card.parts.take();
        let number = old.number.map(|number| number.label()).unwrap_or_default();
        card.corner.take();
        card.zoom.set(None);
        let mark = self.zoom_icon(gtk::Image::new(), 14);
        mark.add_css_class("asb-provider");
        let mark_overlay = gtk::Overlay::builder().child(&mark).build();
        let badge = SourceMarker::new(self.owner(), &Value::Null);
        mark_overlay.add_overlay(&badge);
        mark_overlay.set_measure_overlay(&badge, false);
        // The Ctrl-number keycap covers the provider mark and its Soft dot, with no layout change.
        let has_number = !number.is_empty();
        let number = label(&number, Some("asb-number"));
        number.set_xalign(0.5);
        number.set_halign(gtk::Align::Center);
        number.set_valign(gtk::Align::Center);
        number.set_can_target(false);
        number.set_visible(has_number);
        if has_number && self.state().keys.are_numbers_shown.get() {
            number.add_css_class("asb-number-shown");
        }
        mark_overlay.add_overlay(&number);
        mark_overlay.set_measure_overlay(&number, false);
        // Homogeneous: the glyph gets the whole box, so it is centered in the 16 px disc of the read slot.
        let dot = gtk::Box::builder().valign(gtk::Align::Center).homogeneous(true).build();
        dot.add_css_class("asb-dot");
        let letter = label("?", None);
        letter.set_xalign(0.5);
        let glyph = InkGlyph { widget: letter.clone(), place: Rc::default() };
        let place = glyph.place.clone();
        letter.connect_map(move |letter| measure_glyph(letter, &place));
        dot.append(&letter);
        dot.set_halign(gtk::Align::Center);
        let state = label("", Some("asb-state"));
        // One baseline for the state and the age: fonts such as Cascadia Code give the two labels different heights.
        state.set_valign(gtk::Align::BaselineCenter);
        let parts = CardParts {
            mark: Some(mark),
            badge: Some(badge),
            number: Some(number),
            dot: Some(dot),
            glyph: Some(glyph),
            state: Some(state),
            ..CardParts::default()
        };
        let (content, parts) = match view {
            BoardView::Comfortable => self.comfortable_content(&mark_overlay, parts, &card.focus_key),
            BoardView::Compact => self.compact_content(&mark_overlay, parts),
        };
        card.parts.replace(parts);
        // Tooltips set before the card is rooted cause no tooltip query.
        self.update_card_actions(widget, false);
        if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
            row.set_child(Some(&content));
        }
        if widget.has_css_class("asb-hovered") || widget.has_focus() || widget.is_focus() {
            self.ensure_card_controls(widget);
        }
    }

    fn comfortable_content(&self, mark: &gtk::Overlay, parts: CardParts, identity: &str) -> (gtk::Widget, CardParts) {
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_start(8)
            .margin_end(8)
            .margin_top(2)
            .margin_bottom(2)
            .valign(gtk::Align::Start)
            .build();
        let workspace = gtk::Box::new(gtk::Orientation::Horizontal, 7);
        workspace.append(mark);
        let folder = FolderCaption::new();
        folder.add_css_class("caption");
        folder.add_css_class("asb-folder");
        folder.add_css_class("dim-label");
        folder.upcast_ref::<gtk::Label>().set_ellipsize(pango::EllipsizeMode::End);
        // The folder does not expand, so it ellipsizes before the mute icon, which stays right after the name.
        folder.set_hexpand(false);
        workspace.append(&folder);
        content.append(&workspace);
        let indent = zoomed(14.0, self.state().board_zoom()) + 7;
        let title = CardTitle::new();
        title.set_margin_start(indent);
        content.append(&title);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        if let Some(state) = &parts.state {
            line.append(state);
        }
        let age = label("", Some("caption"));
        age.add_css_class("asb-age");
        age.add_css_class("dim-label");
        age.set_ellipsize(pango::EllipsizeMode::End);
        age.set_halign(gtk::Align::End);
        age.set_valign(gtk::Align::BaselineCenter);
        // Where a view-only session runs, before the age; the machine name ellipsizes first.
        let where_box = gtk::Box::builder()
            .spacing(4)
            .hexpand(true)
            .halign(gtk::Align::End)
            .valign(gtk::Align::BaselineCenter)
            .build();
        where_box.append(&age);
        line.append(&where_box);
        // The done text replaces the footer line for 1.6 s; the limit clock keeps its own rule on the line.
        let footer = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(100)
            .hhomogeneous(true)
            .vhomogeneous(true)
            .margin_start(indent)
            .build();
        footer.add_css_class("asb-footer");
        footer.add_named(&line, Some("line"));
        content.append(&footer);
        let overlay = gtk::Overlay::builder().child(&content).build();
        let actions =
            gtk::Box::builder().spacing(2).halign(gtk::Align::End).valign(gtk::Align::Start).margin_end(5).build();
        actions.add_css_class("asb-corner");
        let read_slot = gtk::Box::default();
        let read = gtk::Button::builder().child(&self.read_mark(&parts)).build();
        let pin_icon = self.zoom_icon(gtk::Image::new(), 12);
        set_icon(&pin_icon, Some("asb-pin-outline-symbolic"));
        let pin = gtk::Button::builder().child(&pin_icon).build();
        // The read button gets Alt+R in update_card_actions, only while it marks read.
        self.add_corner_action(&read, "read", identity);
        self.add_corner_action(&pin, "pin", identity);
        read_slot.append(&read);
        actions.append(&read_slot);
        actions.append(&pin);
        overlay.add_overlay(&actions);
        overlay.set_measure_overlay(&actions, false);
        let parts = CardParts {
            title: Some(title.upcast()),
            workspace: Some(workspace),
            folder: Some(folder),
            footer_line: Some(line),
            footer_stack: Some(footer),
            age: Some(age),
            where_box: Some(where_box),
            actions: Some(actions),
            read_slot: Some(read_slot),
            read_button: Some(read),
            pin_button: Some(pin),
            ..parts
        };
        (overlay.upcast(), parts)
    }

    /// The marks of the Read button: the dot, the check of the hover, and the Discard offer
    fn read_mark(&self, parts: &CardParts) -> gtk::Overlay {
        let mark = gtk::Overlay::new();
        mark.set_child(parts.dot.as_ref());
        let center = gtk::Align::Center;
        let check = gtk::Image::builder().icon_name("object-select-symbolic").halign(center).valign(center).build();
        check.add_css_class("asb-read-cue");
        mark.add_overlay(&self.zoom_icon(check, 12));
        // The Discard offer: 8 equal dashes, as the row panel glyph; a CSS dashed border has uneven dashes.
        let offer = gtk::DrawingArea::builder().halign(center).valign(center).can_target(false).build();
        offer.set_draw_func(draw_discard_offer);
        offer.add_css_class("asb-discard-cue");
        mark.add_overlay(&self.zoom_icon(offer, 12));
        mark
    }

    fn compact_content(&self, mark: &gtk::Overlay, parts: CardParts) -> (gtk::Widget, CardParts) {
        let content = gtk::Box::builder().spacing(6).margin_start(5).margin_end(5).valign(gtk::Align::Center).build();
        let title = CompactTitle::new();
        let (clock, mute) = (self.limit_clock(), self.mute_glyph());
        let place = label("", Some("caption"));
        place.add_css_class("asb-where");
        place.add_css_class("dim-label");
        place.set_ellipsize(pango::EllipsizeMode::End);
        place.set_max_width_chars(10);
        place.set_visible(false);
        // The mark cell is always 14 px wide, so the marks of a column share one x. Only one of its
        // children shows at a time, and a homogeneous box gives it the whole cell to center in.
        let cell = gtk::Box::builder().homogeneous(true).build();
        let center = gtk::Align::Center;
        let pin = self.zoom_icon(gtk::Image::builder().visible(false).halign(center).valign(center).build(), 10);
        set_icon(&pin, Some("asb-pin-symbolic"));
        pin.add_css_class("asb-compact-pin");
        if let Some(dot) = &parts.dot {
            cell.append(dot);
        }
        cell.append(&pin);
        let duration = label("", Some("asb-state"));
        duration.add_css_class("asb-age");
        duration.add_css_class("dim-label");
        duration.set_valign(gtk::Align::BaselineCenter);
        let state_box = gtk::Box::builder().valign(center).build();
        if let Some(state) = &parts.state {
            state_box.append(state);
        }
        state_box.append(&duration);
        let children: [&gtk::Widget; 7] = [
            mark.upcast_ref(),
            title.upcast_ref(),
            clock.upcast_ref(),
            state_box.upcast_ref(),
            place.upcast_ref(),
            mute.upcast_ref(),
            cell.upcast_ref(),
        ];
        children.into_iter().for_each(|child| content.append(child));
        let parts = CardParts {
            title: Some(title.upcast()),
            limit_clock: Some(clock),
            mute_glyph: Some(mute),
            where_label: Some(place),
            mark_cell: Some(cell),
            compact_pin: Some(pin),
            working_time: Some(duration),
            state_box: Some(state_box),
            ..parts
        };
        (content.upcast(), parts)
    }

    /// Shows the data of the session on the content, but not its title and its times.
    fn update_content(&self, widget: &gtk::Widget, card: &Card) {
        let row = card.row.borrow().clone();
        let is_comfortable = card.view.get() == Some(BoardView::Comfortable);
        let place = row_where(&row);
        if is_comfortable && place.is_some() {
            self.ensure_card_part(widget, CardPart::Where);
        }
        let parts = card.parts.borrow().clone();
        if let (Some(mark), Some(badge)) = (&parts.mark, &parts.badge) {
            let name = provider_icon(row.text("provider"));
            set_icon(mark, Some(name));
            set_css_class(mark, "asb-claude", name == "asb-claude-symbolic");
            set_css_class(mark, "asb-opencode", name == "asb-opencode-symbolic");
            badge.set_color(&source_marker_color(&row).map_or(Value::Null, Value::from));
        }
        if let (Some(icon), Some(caption)) = (&parts.where_icon, &parts.where_caption) {
            if let Some((name, _)) = &place {
                set_icon(&icon.widget, Some(name));
            }
            icon.widget.set_visible(place.is_some());
            measure_icon(&icon.widget, &icon.place, caption.upcast_ref());
            caption.set_label(&place.as_ref().map(|(_, text)| format!("{text} ·")).unwrap_or_default());
            caption.set_visible(place.is_some());
            caption.show_age(caption.is_age_short());
        }
        if let Some(caption) = &parts.where_label {
            caption.set_label(c_text(&place.as_ref().map(|(_, text)| format!("· {text}")).unwrap_or_default()));
            caption.set_visible(place.is_some());
        }
        self.update_background_items(widget);
        let is_threaded = is_comfortable && shows_multi_agent_mode(&row);
        if is_threaded {
            self.ensure_card_part(widget, CardPart::Thread);
        }
        if let Some(thread) = &card.parts.borrow().thread {
            thread.set_visible(is_threaded);
        }
        let tone = view_only_tone(&row);
        set_css_class(widget, "asb-view-only-quiet", tone.is_some());
        set_css_class(widget, "asb-view-only-rest", tone == Some("rest"));
        self.update_indicator(widget);
        let Some(state) = &parts.state else { return };
        for name in STATES {
            state.remove_css_class(&format!("asb-{name}"));
        }
        state.remove_css_class("success");
        state.remove_css_class("dim-label");
        let name = row.get("state").and_then(Value::as_str).unwrap_or("unknown");
        state.add_css_class(c_text(&format!("asb-{name}")));
        if name == "working" {
            state.add_css_class("success");
        } else if !row.truthy("pending") {
            state.add_css_class("dim-label");
        }
        if let Some(folder) = &parts.folder {
            let name = Some(row.text("projectName")).filter(|name| !name.is_empty()).unwrap_or("No project");
            folder.upcast_ref::<gtk::Label>().set_label(c_text(name));
            self.update_card_actions(widget, false);
        }
        if row.text("id") == MORE_ID {
            self.update_more_card(widget, card, &parts, &row);
        }
    }

    fn update_more_card(&self, widget: &gtk::Widget, card: &Card, parts: &CardParts, row: &Row) {
        if let Some(mark) = &parts.mark {
            mark.set_icon_name(Some("view-more-horizontal-symbolic"));
        }
        set_activatable(widget, true);
        if let Some(folder) = &parts.folder {
            let limit = row.get("asbLimit").map_or("".into(), py::str_of);
            folder.upcast_ref::<gtk::Label>().set_label(c_text(&format!("After the first {limit}")));
            if let (Some(line), Some(state), None) = (&parts.footer_line, &parts.state, &parts.more_glyph) {
                let glyph = gtk::Image::builder().icon_name("go-next-symbolic").valign(gtk::Align::Center).build();
                let glyph = self.zoom_icon(glyph, 11);
                glyph.add_css_class("dim-label");
                line.insert_child_after(&glyph, Some(state));
                card.parts.borrow_mut().more_glyph = Some(glyph);
            }
        }
    }

    /// Shows the mark of the session on its card; a usage-limit stop changes it at the reset with no new data.
    pub(crate) fn update_indicator(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        let (row, parts) = (card.row.borrow().clone(), card.parts.borrow().clone());
        let (Some(dot), Some(glyph)) = (&parts.dot, &parts.glyph) else { return };
        let mark = card_mark(&row, widget.has_css_class("asb-drawer-lit"));
        let letter = &glyph.widget;
        set_css_class(widget, "asb-unread", mark.is_unread);
        set_css_class(widget, "asb-drawer", mark.is_stored);
        letter.set_visible(mark.glyph().is_some());
        letter.set_label(mark.glyph().unwrap_or("?"));
        set_css_class(dot, "asb-alert", mark.mark == Some(RowMark::Alert));
        set_css_class(dot, "asb-question", mark.mark == Some(RowMark::Question));
        set_css_class(dot, "asb-stop", mark.mark == Some(RowMark::Stop));
        set_css_class(widget, "asb-drawer-wait", mark.is_stored_wait);
        set_css_class(dot, "asb-passive", mark.is_passive);
        // A "?" or "!" is centered by its ink: the bare passive "?" in the Comfortable read slot, a disc in both views.
        let kind = mark.glyph().map(|letter| (mark.is_passive, letter));
        if glyph.place.kind.replace(kind) != kind {
            clear_glyph_moves(letter, &glyph.place);
        }
        if kind.is_some() {
            measure_glyph(letter, &glyph.place);
        }
        self.update_discard_dot(widget, now_ms());
        if let Some(pin) = &parts.compact_pin {
            pin.set_visible(row.truthy("pinned") && mark.mark.is_none());
        }
    }

    /// The time list radio: a 14 px ring, or an accent disc with a 6 px foreground dot.
    pub fn draw_radio_mark(&self, area: &gtk::DrawingArea, context: &cairo::Context, width: i32, height: i32) {
        set_source(context, &area.color());
        // The mark is 14 px at zoom 100 and scales with the board zoom.
        context.scale(f64::from(width) / 14.0, f64::from(height) / 14.0);
        // The errors of cairo stay in its context.
        if area.has_css_class("asb-radio-on") {
            circle(context, 7.0, 7.0);
            let _ = context.fill();
            let dot = match self.hover_colors() {
                Some(colors) => rgba(&colors.background),
                None => theme_color(area, "accent_fg_color").unwrap_or(gdk::RGBA::TRANSPARENT),
            };
            set_source(context, &dot);
            circle(context, 7.0, 3.0);
            let _ = context.fill();
        } else {
            context.set_line_width(1.5);
            circle(context, 7.0, 6.25);
            let _ = context.stroke();
        }
    }
}
