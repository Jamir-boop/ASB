//! The sizes of the board: its toolbar, its columns and cards, its zoom, and the saved options that change them.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib, graphene, pango};

use super::keys::is_comfortable;
use super::render::RenderOptions;
use super::state::Source;
use super::window::SwitchboardWindow;
use crate::logic::cards::copy::COPY_KINDS;
use crate::logic::cards::times::{DRAWER_CHOICES, MUTE_CHOICES, mute_active, mute_step, now_ms};
use crate::logic::cards::{
    CARD_LIMITS, COMFORTABLE_ROW_HEIGHT, DEFAULT_COLUMN_WIDTH, POCKET_BOTTOM, ROW_HEIGHT, drawer_offer, text_scale,
};
use crate::logic::filters::pack_columns;
use crate::logic::layout_file::{BoardLayout, BoardView, LayoutError, reset_layout_width, write_layout};
use crate::logic::pets::{PET_FILE, Pets, load_pets};
use crate::logic::row::Row;
use crate::logic::zoom::{DEFAULT_ZOOM, zoomed};
use crate::ui::callback::{print_error, when_idle};
use crate::ui::helpers::set_accessible_label;
use crate::ui::host::Card;
use crate::ui::program_file;
use crate::ui::titles::CardTitle;

/// The time that the badge shows 100% after a reset
const ZOOM_RESET_MS: u32 = 1500;
/// The time of the ring of the badge after another change
const ZOOM_RING_MS: u32 = 400;

/// The sizes of the board and of its cards, and the zoom
#[derive(Debug)]
pub struct Geometry {
    /// The space of the cards
    pub size: Cell<Option<(i32, i32)>>,
    pub idle: Source,
    pub surface: RefCell<Option<(gdk::Surface, glib::SignalHandlerId)>>,
    /// The GNOME text scale
    pub text_scale: Cell<f64>,
    pub text_scale_signal: RefCell<Option<glib::SignalHandlerId>>,
    /// A Compact and a Comfortable card
    pub card_heights: Cell<[i32; 2]>,
    pub pocket_bottom: Cell<i32>,
    /// The height that the cards of this view have at this zoom
    pub row_height: Cell<i32>,
    pub column_pixel_width: Cell<i32>,
    pub actual_columns: Cell<usize>,
    pub is_dragging: Cell<bool>,
    pub drag_start_width: Cell<i32>,
    pub is_wide: Cell<bool>,
    pub is_tiny: Cell<bool>,
    /// The sum of the small steps of a touchpad
    pub zoom_total: Cell<f64>,
    pub zoom_frame: RefCell<Option<glib::SignalHandlerId>>,
    pub zoom_badge_timer: Source,
    /// `ZOOM_RESET_MS`. Only tests change it.
    pub zoom_reset_ms: Cell<u32>,
    /// The place of the refresh button in Preferences while the toolbar has no room for it
    pub refresh_row: OnceCell<gtk::Box>,
    pub has_pet_load_failed: Cell<bool>,
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            size: Cell::default(),
            idle: Source::default(),
            surface: RefCell::default(),
            text_scale: Cell::new(1.0),
            text_scale_signal: RefCell::default(),
            card_heights: Cell::new([ROW_HEIGHT, COMFORTABLE_ROW_HEIGHT]),
            pocket_bottom: Cell::new(POCKET_BOTTOM),
            row_height: Cell::new(ROW_HEIGHT),
            column_pixel_width: Cell::new(DEFAULT_COLUMN_WIDTH),
            actual_columns: Cell::default(),
            is_dragging: Cell::default(),
            drag_start_width: Cell::default(),
            is_wide: Cell::default(),
            is_tiny: Cell::default(),
            zoom_total: Cell::default(),
            zoom_frame: RefCell::default(),
            zoom_badge_timer: Source::default(),
            zoom_reset_ms: Cell::new(ZOOM_RESET_MS),
            refresh_row: OnceCell::default(),
            has_pet_load_failed: Cell::default(),
        }
    }
}

/// GTK4 X11 feedback can halve cadence; its deprecated API has no replacement.
// shortcut: X11 fallback can cap at 60 Hz; revisit when compositor feedback is reliable.
#[cfg(unix)]
fn frame_sync_end(surface: &gdk::Surface) -> Option<impl FnOnce() + use<>> {
    type SetFrameSync = unsafe extern "C" fn(*mut gtk::gdk::ffi::GdkSurface, glib::ffi::gboolean);
    glib::Type::from_name("GdkX11Surface").filter(|x11| surface.type_().is_a(*x11))?;
    // The function has this form in each GTK 4. A GTK without X11 does not have it, so the board finds it only now.
    #[allow(unsafe_code)]
    let set_frame_sync = unsafe {
        let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"gdk_x11_surface_set_frame_sync_enabled".as_ptr());
        std::mem::transmute::<*mut libc::c_void, Option<SetFrameSync>>(symbol)
    }?;
    let surface = surface.clone();
    Some(move || {
        // The surface is an X11 surface.
        #[allow(unsafe_code)]
        unsafe {
            set_frame_sync(surface.as_ptr(), glib::ffi::GFALSE);
        }
    })
}

#[cfg(not(unix))]
fn frame_sync_end(_surface: &gdk::Surface) -> Option<fn()> {
    None
}

/// Ends the frame sync, where GTK has it, only on a composited display.
pub fn end_frame_sync(end: Option<impl FnOnce()>, is_composited: impl FnOnce() -> bool) {
    if let Some(end) = end
        && is_composited()
    {
        end();
    }
}

/// The Compact and Comfortable card heights: 22 and 68 px at text scale 1.0, plus the growth of their measured lines
/// (Compact one 13 px line; Comfortable two 13 px title lines, the folder line, and the 11 px state line).
pub fn grown_card_heights(growth: impl Fn(i32) -> i32) -> [i32; 2] {
    [ROW_HEIGHT + growth(13), COMFORTABLE_ROW_HEIGHT + 2 * growth(13) + 2 * growth(11)]
}

impl SwitchboardWindow {
    /// The window has its surface.
    pub fn watch_layout(&self) {
        let Some(surface) = self.surface() else { return };
        end_frame_sync(frame_sync_end(&surface), || WidgetExt::display(self).is_composited());
        let changed = self.call(Self::queue_geometry);
        let signal = surface.connect_layout(move |_, _, _| changed());
        self.state().geometry.surface.replace(Some((surface, signal)));
        self.queue_geometry();
    }

    /// The heights of a card at zoom 100
    pub fn measure_card_heights(&self) -> [i32; 2] {
        let scale = self.state().geometry.text_scale.get();
        // No growth, and no Pango work at the usual scale.
        if scale == 1.0 {
            [ROW_HEIGHT, COMFORTABLE_ROW_HEIGHT]
        } else {
            grown_card_heights(|size| self.line_growth(size, scale))
        }
    }

    /// How many px a line of the size at text scale 1.0 grows at the scale.
    pub fn line_growth(&self, size: i32, scale: f64) -> i32 {
        let layout = self.create_pango_layout(Some("Ag"));
        let mut font = self.pango_context().font_description().unwrap_or_default();
        let [base, grown] = [f64::from(size), f64::from(size) * scale].map(|px| {
            font.set_absolute_size(px * f64::from(pango::SCALE));
            layout.set_font_description(Some(&font));
            layout.pixel_size().1
        });
        grown - base
    }

    /// The bottom padding of the hover pocket: it ends at the top of title line 2 (y 34 at text scale 1.0). Before a Comfortable card has a layout,
    /// the estimate grows with the folder line and title line 1; `check_geometry` measures it. The board zoom scales the text and the corner
    /// buttons, so the pocket follows both at the zoom.
    pub fn measure_pocket_bottom(&self) -> i32 {
        let (scale, zoom) = (self.state().geometry.text_scale.get(), self.state().board_zoom());
        if scale == 1.0 && zoom == DEFAULT_ZOOM {
            return POCKET_BOTTOM;
        }
        for card in self.shown_cards() {
            let title = Card::of(&card).and_then(|card| card.parts.borrow().title.clone()).and_downcast::<CardTitle>();
            let Some(title) = title.filter(|title| title.width() > 0) else { continue };
            let line = graphene::Point::new(0.0, title.title_layouts(title.width()).offset as f32);
            if let Some(point) = title.compute_point(&card, &line) {
                // The top padding and the corner buttons both follow the zoom.
                return (f64::from(point.y()).ceil() as i32 - zoomed(2.0, zoom) - zoomed(24.0, zoom)).max(0);
            }
        }
        let scale = scale * f64::from(zoom) / 100.0;
        POCKET_BOTTOM + self.line_growth(13, scale) + self.line_growth(11, scale)
    }

    /// The board CSS and the card heights follow the GNOME text scale; `check_geometry` repacks with the measured cards.
    pub fn text_scale_changed(&self) {
        if self.state().is_closed.get() {
            return;
        }
        self.state().geometry.text_scale.set(text_scale(self.settings().gtk_xft_dpi()));
        self.measure_sizes();
        if self.set_palette(self.hover_colors()) {
            self.queue_geometry();
        }
    }

    fn measure_sizes(&self) {
        let geometry = &self.state().geometry;
        geometry.card_heights.set(self.measure_card_heights());
        geometry.pocket_bottom.set(self.measure_pocket_bottom());
    }

    /// `check_geometry` runs in an idle.
    pub fn queue_geometry(&self) {
        let (state, idle) = (self.state(), &self.state().geometry.idle);
        if !state.is_closed.get() && !idle.is_set() {
            idle.set(glib::idle_add_local_once(self.call(Self::check_geometry)));
        }
    }

    /// Lays the board out again when its space or the height of its cards is another one.
    pub fn check_geometry(&self) {
        let (state, widgets) = (self.state(), self.widgets());
        let geometry = &state.geometry;
        geometry.idle.end();
        if state.is_closed.get() || geometry.zoom_frame.borrow().is_some() {
            return;
        }
        self.size_chat();
        let (is_wide, is_tiny) = (self.width() >= 680, self.width() < 320);
        if (is_wide, is_tiny) != (geometry.is_wide.get(), geometry.is_tiny.get()) {
            geometry.is_wide.set(is_wide);
            geometry.is_tiny.set(is_tiny);
            self.update_toolbar_presentation();
        }
        // A scrollbar that is not an overlay takes height from the viewport, and the font sets the real row height.
        let size = widgets.scroll.child().map_or((0, 0), |viewport| (viewport.width(), viewport.height()));
        let shown_height = state.cards.focus_widgets.borrow().values().map(WidgetExt::height).max().unwrap_or(0);
        let row_height = if shown_height == 0 { geometry.row_height.get() } else { shown_height };
        let (zoom, index) = (state.board_zoom(), usize::from(self.is_comfortable_view()));
        let is_scaled = geometry.text_scale.get() != 1.0 || zoom != DEFAULT_ZOOM;
        let mut must_restyle = false;
        let mut heights = geometry.card_heights.get();
        if is_scaled && row_height > zoomed(heights[index].into(), zoom) {
            // Lines of two fonts on one baseline can be taller than their estimate: every card takes the tallest card height.
            // The heights are at zoom 100; the zoom scales their CSS min-height (zoom_css), so the stored height rounds up.
            heights[index] = (f64::from(row_height * 100) / f64::from(zoom)).ceil() as i32;
            geometry.card_heights.set(heights);
            must_restyle = true;
        }
        if is_scaled && index == 1 {
            // The pocket ends at title line 2 as the cards lay it out, not at its estimate.
            let pocket = self.measure_pocket_bottom();
            must_restyle |= geometry.pocket_bottom.replace(pocket) != pocket;
        }
        if must_restyle && !self.set_palette(self.hover_colors()) {
            return;
        }
        let is_same = (geometry.size.get(), geometry.row_height.get()) == (Some(size), row_height);
        if size.0 > 0 && size.1 > 0 && !is_same {
            if widgets.search_row.is_child_revealed() != widgets.search_row.reveals_child() {
                // The 150 ms slide changes the viewport height on each frame; one render follows when the slide ends.
                return;
            }
            self.cancel_scroll();
            widgets.list_body.clear_hover(true);
            geometry.size.set(Some(size));
            geometry.row_height.set(row_height);
            self.render(RenderOptions { reveal_focus: true, ..RenderOptions::default() });
        }
    }

    pub fn is_comfortable_view(&self) -> bool {
        self.state().layout.borrow().view == BoardView::Comfortable
    }

    /// Refresh is in the toolbar of a wide window, and in Preferences of a smaller one.
    fn update_toolbar_presentation(&self) {
        let (geometry, widgets, button) = (&self.state().geometry, self.widgets(), &self.pages().refresh_button);
        let (is_wide, has_room) = (geometry.is_wide.get(), !geometry.is_tiny.get());
        widgets.app_mark.set_visible(has_room);
        widgets.search_button.set_visible(has_room);
        let Some(place) = button.parent().and_downcast::<gtk::Box>() else { return };
        // The first place of the button is the one in Preferences.
        let row = geometry.refresh_row.get_or_init(|| place.clone());
        if is_wide != (place == widgets.toolbar_end) {
            place.remove(button);
            if is_wide {
                button.set_icon_name("view-refresh-symbolic");
                widgets.toolbar_end.insert_child_after(button, Some(&widgets.zoom_badge));
            } else {
                button.set_label("Refresh sessions");
                row.append(button);
            }
        }
        row.set_visible(!is_wide);
    }

    /// The wheel over the chips
    pub fn scroll_toolbar(&self, dx: f64, dy: f64) -> glib::Propagation {
        let adjustment = self.widgets().toolbar_scroll.hadjustment();
        let distance = if dx == 0.0 { dy } else { dx };
        let before = adjustment.value();
        adjustment.set_value((before + distance * 40.0).min(adjustment.upper() - adjustment.page_size()).max(0.0));
        if adjustment.value() == before { glib::Propagation::Proceed } else { glib::Propagation::Stop }
    }

    // The saved options

    /// Saves the options with a change, and keeps the change. After an error the old options stay.
    pub fn save_layout(&self, change: impl FnOnce(&mut BoardLayout)) -> Result<(), LayoutError> {
        let mut layout = self.state().layout.borrow().clone();
        change(&mut layout);
        write_layout(&self.fixed().layout_path, &layout)?;
        self.state().layout.replace(layout);
        Ok(())
    }

    /// Shows the error of a save below the options of Preferences. `true` when there is none.
    pub(super) fn show_layout_result(&self, result: &Result<(), LayoutError>) -> bool {
        let text = result.as_ref().err().map(ToString::to_string).unwrap_or_default();
        self.pages().layout_error.set_label(&text);
        result.is_ok()
    }

    pub fn save_width(&self) {
        self.show_layout_result(&self.save_layout(|_| {}));
    }

    /// The choice in Preferences changed.
    pub fn change_card_limit(&self) {
        let (state, pages) = (self.state(), self.pages());
        let old = state.layout.borrow().card_limit;
        let Some((selected, _)) = CARD_LIMITS.get(pages.card_limit_setting.selected() as usize) else { return };
        if *selected == old {
            return;
        }
        if let Err(error) = self.save_layout(|layout| layout.card_limit = *selected) {
            let place = CARD_LIMITS.iter().position(|(limit, _)| *limit == old).unwrap_or_default();
            pages.card_limit_setting.set_selected(place as u32);
            pages.card_limit_error.set_label(&error.to_string());
            return;
        }
        pages.card_limit_error.set_label("");
        state.filters.shows_all_cards.set(false);
        self.filter_changed();
    }

    /// Saves the pet. `false` when the old one stays. A pet that already runs finishes; the next message uses the new pet.
    pub fn change_pet(&self, pet: &'static str) -> bool {
        pet == self.state().layout.borrow().pet || self.show_layout_result(&self.save_layout(|layout| layout.pet = pet))
    }

    /// `None` for `off`, and when the file does not load.
    pub fn pet_sprites(&self) -> Option<Arc<Pets>> {
        let has_failed = &self.state().geometry.has_pet_load_failed;
        if self.state().layout.borrow().pet == "off" || has_failed.get() {
            return None;
        }
        match load_pets(&program_file(PET_FILE)) {
            Ok(pets) => Some(pets),
            Err(LayoutError::Uncaught(line)) => {
                print_error(line);
                None
            }
            Err(error) => {
                // The light plays instead, and the error prints only once.
                has_failed.set(true);
                print_error(format!("Cannot load the pets: {error}"));
                None
            }
        }
    }

    /// Saves what the copy button copies. A failed save keeps the old kind and shows the error.
    pub fn change_copy_kind(&self, kind: &'static str) {
        if kind != self.state().layout.borrow().copy_kind {
            self.change_corner_choice(|layout| layout.copy_kind = kind);
        }
    }

    /// Saves the time of a mute, or of the drawer.
    pub fn change_mute_for(&self, choice: &'static str, is_drawer: bool) {
        let layout = self.state().layout.borrow().clone();
        if choice != (if is_drawer { layout.drawer_for } else { layout.mute_for })
            && self.change_corner_choice(|layout| {
                *(if is_drawer { &mut layout.drawer_for } else { &mut layout.mute_for }) = choice;
            })
        {
            self.sync_row_panel();
        }
    }

    /// Saves a choice of the corner buttons and shows it on them. `false` when the old one stays.
    fn change_corner_choice(&self, change: impl FnOnce(&mut BoardLayout)) -> bool {
        let result = self.save_layout(change);
        self.show_layout_result(&result);
        if let Err(error) = result {
            self.set_notice(&error.to_string(), true);
            return false;
        }
        for card in self.shown_cards().iter().filter(|card| is_comfortable(card)) {
            self.update_card_actions(card, true);
        }
        true
    }

    pub fn step_drawer_for(&self, card: &Card, step: isize) {
        if drawer_offer(&card.row.borrow()) {
            let choice = self.state().layout.borrow().drawer_for;
            self.change_mute_for(mute_step(&DRAWER_CHOICES, choice, step), true);
        }
    }

    pub fn step_mute_for(&self, card: &Card, step: isize) {
        if !mute_active(&card.row.borrow(), now_ms()) {
            let choice = self.state().layout.borrow().mute_for;
            self.change_mute_for(mute_step(&MUTE_CHOICES, choice, step), false);
        }
    }

    pub fn step_copy_kind(&self, step: isize) {
        let kind = self.state().layout.borrow().copy_kind;
        let index = COPY_KINDS.iter().position(|known| known.name == kind).unwrap_or_default();
        self.change_copy_kind(COPY_KINDS[(index as isize + step).rem_euclid(COPY_KINDS.len() as isize) as usize].name);
    }

    /// The width in Preferences changed.
    pub fn set_column_width(&self) {
        let state = self.state();
        let width = self.pages().width_control.value_as_int();
        if width != state.layout.borrow().column_width {
            self.cancel_scroll();
            state.layout.borrow_mut().column_width = width;
            let (space, height) = state.geometry.size.get().unwrap_or((self.default_size().0, 600));
            let fits = pack_columns::<Row>(&[], space.into(), height.into(), self.zoomed_column_width(), ROW_HEIGHT);
            if fits.columns != state.cards.columns.get() {
                self.render(RenderOptions { reveal_focus: true, ..RenderOptions::default() });
            }
        }
        if !state.geometry.is_dragging.get() {
            self.save_width();
        }
    }

    pub fn reset_width(&self) {
        let geometry = &self.state().geometry;
        geometry.is_dragging.set(true);
        self.pages().width_control.set_value(DEFAULT_COLUMN_WIDTH.into());
        geometry.is_dragging.set(false);
        let layout = self.state().layout.borrow().clone();
        let is_saved = reset_layout_width(&self.fixed().layout_path, &layout).is_ok();
        let error = if is_saved { "" } else { "Cannot reset the width. Check the ASB config folder." };
        self.pages().layout_error.set_label(error);
    }

    /// The choice in Preferences changed.
    pub fn change_view(&self) {
        let state = self.state();
        let is_comfortable = self.pages().view_filter.selected() == 1;
        if is_comfortable == self.is_comfortable_view() {
            return;
        }
        self.cancel_scroll();
        let focused = self.focused_session();
        state.layout.borrow_mut().view = if is_comfortable { BoardView::Comfortable } else { BoardView::Compact };
        state.geometry.row_height.set(self.default_row_height());
        if is_comfortable {
            self.add_css_class("asb-comfortable");
        } else {
            self.remove_css_class("asb-comfortable");
        }
        self.render(RenderOptions { preserve_focus: focused, reveal_focus: true, ..RenderOptions::default() });
        self.save_width();
    }

    /// The session that has the focus, or the one that had it last
    fn focused_session(&self) -> Option<String> {
        self.focus_key().or_else(|| self.state().keys.focused_id.borrow().clone())
    }

    // The zoom. It scales the CSS text and minimum sizes, the card captions, and the card, row panel, and card tooltip icons (zoom_icon);
    // paddings, margins, and spacing stay at 100%, except the title indent under the provider mark.

    /// The row height before the first cards measure it: the card height at the GNOME text scale, at the board zoom.
    pub fn default_row_height(&self) -> i32 {
        let heights = self.state().geometry.card_heights.get();
        zoomed(heights[usize::from(self.is_comfortable_view())].into(), self.state().board_zoom())
    }

    pub fn zoomed_column_width(&self) -> i32 {
        let layout = self.state().layout.borrow();
        zoomed(layout.column_width.into(), layout.zoom)
    }

    /// Shows the board at a zoom level and saves it; the cards measure their new height at the next layout. `Some(false)` when nothing
    /// changes, and `None` when the new colors failed: only the badge, the card heights, and the CSS have the new zoom then.
    pub fn set_board_zoom(&self, zoom: i32) -> Option<bool> {
        let (state, geometry) = (self.state(), &self.state().geometry);
        if zoom == state.board_zoom() || state.is_closed.get() {
            return Some(false);
        }
        self.cancel_scroll();
        let focused = self.focused_session();
        state.layout.borrow_mut().zoom = zoom;
        self.show_zoom_badge(true);
        // The card heights and the pocket at the new zoom: a height that the last zoom measured does not stay.
        self.measure_sizes();
        if !self.set_palette(self.hover_colors()) {
            return None;
        }
        geometry.row_height.set(self.default_row_height());
        self.render(RenderOptions { preserve_focus: focused, reveal_focus: true, ..RenderOptions::default() });
        // The cards keep their old heights until the next frame lays them out with the new CSS; check_geometry waits for it,
        // so an old height does not grow the card heights.
        if geometry.zoom_frame.borrow().is_none()
            && let Some(clock) = self.frame_clock()
        {
            let painted = self.on(|window, clock: gdk::FrameClock| {
                if let Some(signal) = window.state().geometry.zoom_frame.take() {
                    clock.disconnect(signal);
                }
                window.queue_geometry();
            });
            let signal = clock.connect_after_paint(move |clock| painted(clock.clone()));
            geometry.zoom_frame.replace(Some(signal));
        }
        self.queue_geometry();
        self.save_width();
        let panel = state.actions.context_menu.borrow().clone();
        if let Some(panel) = panel {
            self.zoom_widget_icons(panel.upcast_ref());
            // An open row panel fits its labels again once its rows have the new text size.
            when_idle(&panel, move |panel| {
                if panel.get_visible() {
                    Self::fit_row_panel(panel, zoomed(260.0, zoom));
                }
            });
        }
        Some(true)
    }

    /// The toolbar badge shows the zoom level while it is not 100%. A change rings it for 400 ms; a reset to 100% shows 100% with the ring for
    /// 1.5 s, then hides it. A new change starts its own time again.
    pub fn show_zoom_badge(&self, has_changed: bool) {
        let (geometry, badge, zoom) = (&self.state().geometry, &self.widgets().zoom_badge, self.state().board_zoom());
        badge.set_label(&format!("{zoom}%"));
        set_accessible_label(badge, &format!("Zoom {zoom}%. Reset to 100%"));
        geometry.zoom_badge_timer.stop();
        if !has_changed {
            badge.set_visible(zoom != DEFAULT_ZOOM);
            return;
        }
        badge.set_visible(true);
        badge.add_css_class("asb-zoom-ring");
        let time = if zoom == DEFAULT_ZOOM { geometry.zoom_reset_ms.get() } else { ZOOM_RING_MS };
        let rest = glib::timeout_add_local_once(Duration::from_millis(time.into()), self.call(Self::rest_zoom_badge));
        geometry.zoom_badge_timer.set(rest);
        badge.announce(&format!("Zoom {zoom}%"), gtk::AccessibleAnnouncementPriority::Medium);
    }

    pub fn rest_zoom_badge(&self) {
        let (badge, state) = (&self.widgets().zoom_badge, self.state());
        state.geometry.zoom_badge_timer.end();
        badge.remove_css_class("asb-zoom-ring");
        if state.board_zoom() == DEFAULT_ZOOM {
            // A keyboard reset on the badge keeps the focus in the toolbar.
            if badge.has_focus() {
                self.widgets().menu_button.grab_focus();
            }
            badge.set_visible(false);
        }
    }
}
