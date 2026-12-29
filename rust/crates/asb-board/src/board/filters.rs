//! The search, the filters with their chips, the drawer switch, and the Filters popover.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gdk, glib, graphene};

use super::render::RenderOptions;
use super::window::SwitchboardWindow;
use crate::logic::cards::motion::popover_shift;
use crate::logic::cards::{STATES, app_name, provider_icon};
use crate::logic::colors::{display_source_color, validate_source_color};
use crate::logic::filters::{
    AppProfiles, BoardFilter, FilterChip, MachineProfiles, Profile, filter_chips, filtered_rows, limit_rows,
};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::ui::callback::when_idle;
use crate::ui::helpers::{SHORTCUT_MASK, c_text, label, set_accessible_label};
use crate::ui::host::Card;
use crate::ui::icons::set_icon;
use crate::ui::popover::popover_press_inside;

/// The sessions of a list that a render already copied, so the next render of this list copies none.
#[derive(Debug, Default)]
pub struct SharedRows {
    dashboard: Weak<Row>,
    /// By the place of the session in the memory of the list
    rows: HashMap<usize, Rc<Row>>,
}

/// The search, the filters, and their popover
#[derive(Debug, Default)]
pub struct Filters {
    /// The query is in the search field. `drawer_only` is `drawer_view` of the baseline.
    pub filter: RefCell<BoardFilter>,
    pub model: RefCell<Vec<MachineProfiles>>,
    pub shows_all_cards: Cell<bool>,
    pub shared_rows: RefCell<SharedRows>,
    pub is_search_expanded: Cell<bool>,
    /// A reset changes several controls, and only its end counts.
    pub is_resetting: Cell<bool>,
    pub is_drawer_peek: Cell<bool>,
    pub drawer_count: Cell<usize>,
    /// The chips that show
    pub chips: RefCell<Option<Vec<FilterChip>>>,
    /// The widgets of the chips, in the order in which the board made them
    pub chip_widgets: RefCell<Vec<ChipWidgets>>,
    pub popover: RefCell<Option<gtk::Popover>>,
    /// The model of the rows in the popover. `None`: it makes its rows again at the next open.
    pub popover_model: RefCell<Option<Vec<MachineProfiles>>>,
    pub popover_rows: RefCell<Vec<(FilterRow, gtk::Widget)>>,
    pub machine_heads: RefCell<Vec<MachineHead>>,
    pub clear_button: RefCell<Option<gtk::Button>>,
    /// The code sets a check of the popover, not the user.
    pub is_syncing_checks: Cell<bool>,
    /// The focus moves out of the popover, and the move has not ended.
    pub is_focus_leaving: Cell<bool>,
}

#[derive(Clone, Debug)]
pub struct ChipWidgets {
    /// `FilterChip::key`
    pub key: String,
    pub button: gtk::Button,
    pub name: gtk::Label,
    pub dot: gtk::Box,
    /// The child of the chip box: a revealer with animations, else the button
    pub wrapper: gtk::Widget,
}

/// What a row of the Filters popover changes
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterRow {
    Pending,
    State(&'static str),
    /// The key of a profile
    Profile(String),
    /// `<machine>:<app>`: the profiles of an app
    App(String),
    Archive,
}

/// The line of a machine that folds its profiles in the Filters popover
#[derive(Clone, Debug)]
pub struct MachineHead {
    pub machine: String,
    pub button: gtk::Button,
    pub chevron: gtk::Image,
    pub count: gtk::Label,
    /// The rows that fold
    pub rows: Vec<gtk::Widget>,
    pub profiles: Vec<String>,
}

fn profiles(model: &[MachineProfiles]) -> impl Iterator<Item = &Profile> {
    model.iter().flat_map(|machine| &machine.apps).flat_map(|app| &app.profiles)
}

/// The profile keys of an app row of the Filters popover
pub fn app_profile_keys(model: &[MachineProfiles], app_row: &str) -> Vec<String> {
    let (machine, provider) = app_row.split_once(':').unwrap_or_default();
    let mut apps = model.iter().filter(|entry| entry.machine == machine).flat_map(|entry| &entry.apps);
    let app = apps.rfind(|app| app.provider == provider);
    app.map_or(Vec::new(), |app| app.profiles.iter().map(|profile| profile.key.clone()).collect())
}

/// Changes the filter as the check of a row does. `false` when the board must not show it again.
pub fn set_filter_row(filter: &mut BoardFilter, model: &[MachineProfiles], row: &FilterRow, is_on: bool) -> bool {
    match row {
        FilterRow::Pending => return std::mem::replace(&mut filter.pending_only, is_on) != is_on,
        FilterRow::Archive => return std::mem::replace(&mut filter.archived, is_on) != is_on,
        FilterRow::State(state) if is_on => {
            filter.states.insert(state);
        }
        FilterRow::State(state) => {
            filter.states.remove(state);
        }
        // A popover row can be older than the model; a profile that left the model is not added.
        FilterRow::Profile(key) if is_on => filter.profiles.extend(profile_key_in(model, key)),
        FilterRow::Profile(key) => {
            filter.profiles.remove(key);
        }
        FilterRow::App(app) => {
            let keys = app_profile_keys(model, app);
            if is_on {
                filter.profiles.extend(keys.iter().cloned());
            } else {
                filter.profiles.retain(|key| !keys.contains(key));
            }
            return !keys.is_empty();
        }
    }
    true
}

fn profile_key_in(model: &[MachineProfiles], key: &str) -> Option<String> {
    profiles(model).any(|profile| profile.key == key).then(|| key.to_owned())
}

/// If the check of a row is on, and if it is mixed. A row whose app left the model is on, because all of its 0 profiles are.
pub fn filter_row_state(filter: &BoardFilter, model: &[MachineProfiles], row: &FilterRow) -> (bool, bool) {
    let is_on = match row {
        FilterRow::Pending => filter.pending_only,
        FilterRow::Archive => filter.archived,
        FilterRow::State(state) => filter.states.contains(state),
        FilterRow::Profile(key) => filter.profiles.contains(key),
        FilterRow::App(app) => {
            let keys = app_profile_keys(model, app);
            let on = keys.iter().filter(|key| filter.profiles.contains(*key)).count();
            return (on == keys.len(), 0 < on && on < keys.len());
        }
    };
    (is_on, false)
}

/// Changes the filter as the click on a chip does. `pending` and `archive` are switches, so they only name their row.
pub fn chip_row(key: &str) -> Option<FilterRow> {
    match key.split_once(':') {
        None if key == "pending" => Some(FilterRow::Pending),
        None if key == "archive" => Some(FilterRow::Archive),
        Some(("state", state)) => STATES.iter().find(|known| **known == state).map(|state| FilterRow::State(state)),
        Some(("profile", profile)) => Some(FilterRow::Profile(profile.into())),
        _ => None,
    }
}

/// The folded machines after a click on one. Machines that left the group go out of the list.
pub fn toggled_fold(folded: &[String], model: &[MachineProfiles], machine: &str) -> Vec<String> {
    let is_known = |folded: &&String| model.iter().any(|entry| entry.machine == **folded);
    let mut folded: Vec<String> = folded.iter().filter(is_known).cloned().collect();
    match folded.iter().position(|folded| folded == machine) {
        Some(place) => {
            folded.remove(place);
        }
        None => folded.push(machine.into()),
    }
    folded
}

/// The name on a chip: at most 18 characters
pub fn chip_name(title: &str) -> String {
    if py::char_len(title) <= 18 { title.into() } else { format!("{}…", py::first_chars(title, 17)) }
}

/// The 8 px profile color dot of a filter chip and of a Filters popover row
pub(crate) fn chip_dot() -> gtk::Box {
    let dot = gtk::Box::default();
    dot.set_size_request(8, 8);
    dot.set_valign(gtk::Align::Center);
    dot.set_halign(gtk::Align::Center);
    dot.add_css_class("asb-chip-dot");
    dot
}

fn separator() -> gtk::Separator {
    gtk::Separator::builder().margin_top(4).margin_bottom(4).build()
}

fn header(text: &str) -> gtk::Label {
    let head = label(text, Some("caption"));
    head.add_css_class("asb-filter-head");
    head.add_css_class("asb-filter-head-top");
    head.set_halign(gtk::Align::Start);
    head.set_margin_start(8);
    head.set_margin_end(8);
    head
}

/// How a row of the Filters popover looks, besides its name
#[derive(Clone, Copy, Default)]
struct CheckLook<'a> {
    is_indented: bool,
    glyph: Option<&'static str>,
    color: &'a str,
}

impl SwitchboardWindow {
    // The filters

    /// The filters with the text of the search field
    pub(super) fn board_filter(&self) -> BoardFilter {
        let filter = self.state().filters.filter.borrow().clone();
        BoardFilter { query: self.widgets().search.text().into(), ..filter }
    }

    /// The sessions that pass the filters, up to the card limit
    pub fn visible_rows(&self) -> Vec<Rc<Row>> {
        let state = self.state();
        let Some(dashboard) = state.refresh.dashboard.borrow().clone() else { return Vec::new() };
        let limit = state.layout.borrow().card_limit;
        let filter = self.board_filter();
        let rows = limit_rows(filtered_rows(&dashboard, &filter), limit, state.filters.shows_all_cards.get());
        let mut shared = state.filters.shared_rows.borrow_mut();
        if !std::ptr::eq(shared.dashboard.as_ptr(), Rc::as_ptr(&dashboard)) {
            *shared = SharedRows { dashboard: Rc::downgrade(&dashboard), rows: HashMap::new() };
        }
        let mut share = |row: &Row| {
            let place = std::ptr::from_ref(row) as usize;
            shared.rows.entry(place).or_insert_with(|| Rc::new(row.clone())).clone()
        };
        rows.into_iter()
            .map(|row| match row {
                Cow::Borrowed(row) => share(row),
                Cow::Owned(more) => Rc::new(more),
            })
            .collect()
    }

    /// A filter or the search text changed.
    pub fn filter_changed(&self) {
        if self.state().filters.is_resetting.get() {
            return;
        }
        self.sync_filter_chips();
        self.cancel_scroll();
        self.widgets().list_body.clear_hover(true);
        self.render(RenderOptions::default());
    }

    /// `filter_changed` of the search field itself
    pub fn search_changed(&self) {
        if !self.state().filters.is_resetting.get() {
            self.sync_search_visibility();
            self.filter_changed();
        }
    }

    pub fn filters_active(&self) -> bool {
        let filter = self.state().filters.filter.borrow();
        filter.pending_only || filter.archived || !filter.states.is_empty() || !filter.profiles.is_empty()
    }

    pub fn active_filter_chips(&self) -> Vec<FilterChip> {
        let (filters, limit) = (&self.state().filters, self.state().layout.borrow().card_limit);
        filter_chips(&filters.filter.borrow(), &filters.model.borrow(), filters.shows_all_cards.get().then_some(limit))
    }

    fn filter_description(&self) -> String {
        let chips = self.active_filter_chips();
        let names: Vec<_> = chips.iter().filter(|chip| chip.key != "all").map(|chip| chip.label.as_str()).collect();
        if names.is_empty() { "No filters".into() } else { names.join(", ") }
    }

    /// Changes a filter as its row in the popover does.
    pub fn set_filter(&self, row: &FilterRow, is_on: bool) {
        let filters = &self.state().filters;
        let drawer = &self.widgets().drawer_only;
        if *row == FilterRow::Pending && is_on && drawer.is_active() {
            drawer.set_active(false);
        }
        let model = filters.model.borrow().clone();
        let is_changed = set_filter_row(&mut filters.filter.borrow_mut(), &model, row, is_on);
        if is_changed {
            self.filter_changed();
        }
    }

    fn reset_filters(&self) {
        let mut filter = self.state().filters.filter.borrow_mut();
        *filter = BoardFilter { drawer_only: filter.drawer_only, ..BoardFilter::default() };
    }

    fn clear_filters(&self) {
        self.reset_filters();
        self.filter_changed();
    }

    /// Clears the search and all filters with one render.
    pub fn reset_view(&self) {
        let (state, widgets) = (self.state(), self.widgets());
        state.filters.is_resetting.set(true);
        self.reset_filters();
        state.filters.shows_all_cards.set(false);
        widgets.drawer_only.set_active(false);
        state.filters.filter.borrow_mut().drawer_only = false;
        widgets.search.set_text("");
        widgets.search_row.set_reveal_child(false);
        if state.geometry.is_tiny.get() {
            widgets.menu_button.grab_focus();
        } else {
            widgets.search_button.grab_focus();
        }
        state.filters.is_resetting.set(false);
        self.filter_changed();
    }

    /// Escape in the search field. `false` when nothing was set.
    pub fn clear_search(&self) -> bool {
        let filters = &self.state().filters;
        let is_set = !self.widgets().search.text().is_empty()
            || filters.is_search_expanded.get()
            || self.filters_active()
            || filters.shows_all_cards.get()
            || filters.filter.borrow().drawer_only;
        if is_set {
            self.reset_view();
        }
        is_set
    }

    pub fn sync_search_visibility(&self) {
        let widgets = self.widgets();
        let is_used = !widgets.search.text().is_empty() || widgets.search_focus.contains_focus();
        widgets.search_row.set_reveal_child(is_used);
    }

    pub fn open_search(&self) {
        self.widgets().search_row.set_reveal_child(true);
        self.widgets().search.grab_focus();
    }

    pub fn open_search_from_preferences(&self) {
        if let Some(preferences) = self.preferences() {
            preferences.window().set_visible(false);
        }
        self.present();
        self.open_search();
    }

    // The drawer

    pub fn drawer_toggled(&self) {
        let filters = &self.state().filters;
        if filters.is_resetting.get() {
            return;
        }
        let is_active = self.widgets().drawer_only.is_active();
        let mut filter = filters.filter.borrow_mut();
        filter.drawer_only = is_active;
        filter.pending_only &= !is_active;
        drop(filter);
        self.filter_changed();
    }

    /// The pointer is on the drawer switch: the cards in the drawer show as unread.
    pub fn set_drawer_peek(&self, is_active: bool) {
        self.state().filters.is_drawer_peek.set(is_active);
        for card in self.shown_cards() {
            if Card::of(&card).is_some_and(|card| card.row.borrow().truthy("drawer")) {
                self.update_drawer_style(&card);
            }
        }
    }

    pub fn update_drawer_style(&self, card: &gtk::Widget) {
        let Some(row) = Card::of(card).map(|card| card.row.borrow().clone()) else { return };
        let filters = &self.state().filters;
        let is_lit = row.truthy("drawer") && (filters.filter.borrow().drawer_only || filters.is_drawer_peek.get());
        if is_lit == card.has_css_class("asb-drawer-lit") {
            return;
        }
        if is_lit {
            card.add_css_class("asb-drawer-lit");
        } else {
            card.remove_css_class("asb-drawer-lit");
        }
        // Only a drawer permission wait looks different outside the drawer view (update_indicator).
        if row.text("state") == "waiting" && row.truthy("actionRequired") {
            self.update_indicator(card);
        }
    }

    pub fn drawer_glyph() -> gtk::Box {
        // hexpand=false stops the expand of the handle here: without it the Drawer pill takes all free width.
        let part = |css_class, is_expanded: bool| {
            let part =
                gtk::Box::builder().halign(gtk::Align::Center).valign(gtk::Align::Center).hexpand(is_expanded).build();
            part.add_css_class(css_class);
            part
        };
        let glyph = part("asb-drawer-glyph", false);
        glyph.append(&part("asb-drawer-handle", true));
        glyph
    }

    // The chips

    fn chip(&self, key: &str) -> Option<ChipWidgets> {
        self.state().filters.chip_widgets.borrow().iter().find(|chip| chip.key == key).cloned()
    }

    fn open_popover(&self) -> Option<gtk::Popover> {
        self.state().filters.popover.borrow().clone().filter(|popover| popover.get_visible())
    }

    /// Shows one chip for each active filter.
    pub fn sync_filter_chips(&self) {
        let filters = &self.state().filters;
        let chips = self.active_filter_chips();
        // The chips wait for the Filters popover to close, so the pill and the popover do not move under the pointer.
        if self.open_popover().is_some() || filters.chips.borrow().as_ref() == Some(&chips) {
            self.update_filters_pill();
            return;
        }
        filters.chips.replace(Some(chips.clone()));
        let mut old_chips = filters.chip_widgets.borrow().clone();
        old_chips.retain(|old| !chips.iter().any(|chip| chip.key == old.key));
        old_chips.iter().for_each(|old| self.remove_filter_chip(old));
        let has_animations = self.settings().is_gtk_enable_animations() && self.is_mapped();
        let mut previous = None;
        for chip in &chips {
            let widgets = match self.chip(&chip.key) {
                Some(widgets) => {
                    widgets.name.set_label(c_text(&chip_name(&chip.label)));
                    widgets.button.set_tooltip_text(Some(c_text(&chip.detail)));
                    set_accessible_label(&widgets.button, &chip.detail);
                    self.paint_dot(&widgets.dot, &chip.color);
                    widgets
                }
                None => {
                    let widgets = self.make_filter_chip(chip, has_animations, previous.as_ref());
                    filters.chip_widgets.borrow_mut().push(widgets.clone());
                    widgets
                }
            };
            previous = Some(widgets.wrapper);
        }
        self.update_filters_pill();
        if chips.is_empty() {
            return;
        }
        if filters.is_focus_leaving.get() && !old_chips.is_empty() {
            // The old chips go in the next idle, and the strip needs the layout without them.
            when_idle(self, |window| when_idle(window, Self::scroll_chip_into_view));
        } else {
            when_idle(self, Self::scroll_chip_into_view);
        }
    }

    fn make_filter_chip(&self, chip: &FilterChip, has_animations: bool, after: Option<&gtk::Widget>) -> ChipWidgets {
        let button = gtk::Button::builder().tooltip_text(c_text(&chip.detail)).build();
        button.add_css_class("asb-filter-pill");
        set_accessible_label(&button, &chip.detail);
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let dot = chip_dot();
        dot.set_visible(false);
        content.append(&dot);
        let name = label(&chip_name(&chip.label), None);
        content.append(&name);
        content.append(&gtk::Image::builder().icon_name("window-close-symbolic").pixel_size(12).build());
        button.set_child(Some(&content));
        let key = chip.key.clone();
        let clicked = self.call(move |window| window.clear_filter_chip(&key));
        button.connect_clicked(move |_| clicked());
        let keys = gtk::EventControllerKey::new();
        let chip_key = chip.key.clone();
        let pressed = self.with(glib::Propagation::Proceed, move |window, key| window.chip_key(key, &chip_key));
        keys.connect_key_pressed(move |_, key, _, _| pressed(key));
        button.add_controller(keys);
        self.paint_dot(&dot, &chip.color);
        let wrapper = if has_animations {
            let revealer = gtk::Revealer::builder()
                .transition_type(gtk::RevealerTransitionType::SlideRight)
                .transition_duration(200)
                .child(&button)
                .build();
            revealer.upcast::<gtk::Widget>()
        } else {
            button.clone().upcast()
        };
        let chip_box = &self.widgets().chip_box;
        match after.filter(|after| after.parent().as_ref() == Some(chip_box.upcast_ref())) {
            Some(after) => chip_box.insert_child_after(&wrapper, Some(after)),
            None => chip_box.prepend(&wrapper),
        }
        if let Some(revealer) = wrapper.downcast_ref::<gtk::Revealer>() {
            revealer.set_reveal_child(true);
        }
        ChipWidgets { key: chip.key.clone(), button, name, dot, wrapper }
    }

    fn remove_filter_chip(&self, chip: &ChipWidgets) {
        fn remove(widget: &gtk::Widget) {
            if let Some(parent) = widget.parent().and_downcast::<gtk::Box>() {
                parent.remove(widget);
            }
        }
        self.state().filters.chip_widgets.borrow_mut().retain(|shown| shown.key != chip.key);
        let has_animations = self.settings().is_gtk_enable_animations();
        let Some(revealer) = chip.wrapper.downcast_ref::<gtk::Revealer>().filter(|_| has_animations) else {
            // GTK does not end the move of the focus to a chip that goes in the middle of it (1.26.0 stops there).
            if self.state().filters.is_focus_leaving.get() {
                when_idle(&chip.wrapper, remove);
            } else {
                remove(&chip.wrapper);
            }
            return;
        };
        revealer.connect_child_revealed_notify(|revealer| {
            if !revealer.reveals_child() {
                remove(revealer.upcast_ref());
            }
        });
        revealer.set_reveal_child(false);
    }

    /// Gives the dots of the chips their classes again, after the badge CSS became empty.
    pub fn repaint_chip_dots(&self) {
        for chip in self.active_filter_chips() {
            if let Some(widgets) = self.chip(&chip.key) {
                self.paint_dot(&widgets.dot, &chip.color);
            }
        }
    }

    /// Another machine sends its colors: a text that is not a color shows no dot.
    pub(crate) fn paint_dot(&self, dot: &gtk::Box, color: &str) {
        let color = validate_source_color(&color.into()).ok();
        let surfaces = self.state().palette.profile_surfaces.borrow().clone();
        let displayed = color.and_then(|color| display_source_color(&color, &surfaces.each_ref().map(String::as_str)));
        dot.set_visible(displayed.is_some());
        let name = displayed.map(|displayed| self.badge_class(&displayed));
        let old = dot.css_classes().into_iter().find(|name| name.starts_with("asb-badge-"));
        if old.as_deref() == name.as_deref() {
            return;
        }
        if let Some(old) = old {
            dot.remove_css_class(&old);
        }
        if let Some(name) = name {
            dot.add_css_class(&name);
        }
    }

    /// Shows the newest chip.
    // GTK has no other call for the width with the margins and the border.
    #[allow(deprecated)]
    fn scroll_chip_into_view(&self) {
        let Some(last) = self.state().filters.chip_widgets.borrow().last().map(|chip| chip.wrapper.clone()) else {
            return;
        };
        let mut left = 0;
        let mut next = self.widgets().chip_box.first_child();
        while let Some(child) = next.filter(|child| *child != last) {
            left += child.allocated_width();
            next = child.next_sibling();
        }
        let (left, width) = (f64::from(left), f64::from(last.allocated_width()));
        let adjustment = self.widgets().toolbar_scroll.hadjustment();
        let (page, value) = (adjustment.page_size(), adjustment.value());
        if left < value {
            adjustment.set_value(left.max(0.0));
        } else if width != 0.0 && left + width > value + page {
            adjustment.set_value((left + width - page).min(adjustment.upper() - page));
        }
    }

    fn update_filters_pill(&self) {
        self.widgets().filters_pill.update_property(&[
            gtk::accessible::Property::Label("Filters"),
            gtk::accessible::Property::Description(c_text(&self.filter_description())),
        ]);
    }

    /// Takes the filter of a chip away. The focus of the chip goes to the first other one.
    fn clear_filter_chip(&self, key: &str) {
        let filters = &self.state().filters;
        let chip = self.chip(key).map(|chip| chip.button);
        let focus = gtk::prelude::GtkWindowExt::focus(self);
        let has_focus = focus.zip(chip.as_ref()).is_some_and(|(focus, chip)| focus == *chip || focus.is_ancestor(chip));
        if key == "all" {
            filters.shows_all_cards.set(false);
            self.filter_changed();
        } else if let Some(row) = chip_row(key) {
            self.set_filter(&row, false);
        }
        if has_focus {
            let others = filters.chip_widgets.borrow().clone();
            let next = others.into_iter().map(|chip| chip.button).find(|other| Some(other) != chip.as_ref());
            next.as_ref().unwrap_or(&self.widgets().filters_pill).grab_focus();
        }
    }

    pub fn chip_key(&self, key: gdk::Key, chip_key: &str) -> glib::Propagation {
        if !matches!(key, gdk::Key::Delete | gdk::Key::BackSpace) {
            return glib::Propagation::Proceed;
        }
        self.clear_filter_chip(chip_key);
        glib::Propagation::Stop
    }

    // The popover

    /// The click on the Filters pill: opens the popover, or closes the open one.
    pub fn open_filters_popover(&self) {
        let pill = &self.widgets().filters_pill;
        if let Some(popover) = self.open_popover() {
            popover.popdown();
            pill.grab_focus();
            return;
        }
        let made = self.state().filters.popover.borrow().clone();
        let popover = made.unwrap_or_else(|| self.make_filters_popover());
        self.rebuild_filters_popover(&popover);
        pill.set_has_tooltip(false);
        // GTK measures a hidden popover as zero; show it before measuring and opening it.
        popover.set_visible(true);
        let width = popover.measure(gtk::Orientation::Horizontal, -1).1;
        let shift = pill.compute_bounds(self).map_or(0, |bounds| {
            popover_shift(bounds.x().into(), bounds.width().into(), width.into(), self.width().into())
        });
        popover.set_offset(shift, 0);
        popover.popup();
        popover.child_focus(gtk::DirectionType::TabForward);
    }

    fn make_filters_popover(&self) -> gtk::Popover {
        let pill = &self.widgets().filters_pill;
        let popover =
            gtk::Popover::builder().position(gtk::PositionType::Bottom).has_arrow(true).autohide(false).build();
        popover.set_parent(pill);
        // GTK gives a warning for a button that goes away with a child.
        let child = popover.downgrade();
        pill.connect_destroy(move |_| {
            if let Some(popover) = child.upgrade() {
                popover.unparent();
            }
        });
        popover.set_size_request(280, -1);
        let closed = self.call(|window| {
            window.widgets().filters_pill.set_has_tooltip(true);
            window.sync_filter_chips();
        });
        popover.connect_closed(move |_| closed());
        let keys = gtk::EventControllerKey::new();
        let pressed =
            self.with(glib::Propagation::Proceed, |window, (key, modifiers)| window.filter_popover_key(key, modifiers));
        keys.connect_key_pressed(move |_, key, _, modifiers| pressed((key, modifiers)));
        popover.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        let left = self.call(|window| {
            let is_leaving = &window.state().filters.is_focus_leaving;
            is_leaving.set(true);
            window.close_filters_popover();
            is_leaving.set(false);
        });
        focus.connect_leave(move |_| left());
        popover.add_controller(focus);
        // Keep focus inside until the pill toggles the popover.
        pill.set_focus_on_click(false);
        let press = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
        let pressed = self.on(|window, (gesture, x, y)| window.filters_outside_press(&gesture, x, y));
        press.connect_pressed(move |gesture, _, x, y| pressed((gesture.clone(), x, y)));
        self.add_controller(press);
        let changed = self.call(|window| {
            if !window.is_active() {
                window.close_filters_popover();
            }
        });
        self.connect_is_active_notify(move |_| changed());
        let unmapped = self.call(Self::close_filters_popover);
        self.connect_unmap(move |_| unmapped());
        let closed = self.call(Self::close_filters_popover);
        self.connect_close_request(move |_| {
            closed();
            glib::Propagation::Proceed
        });
        self.state().filters.popover.replace(Some(popover.clone()));
        popover
    }

    pub fn close_filters_popover(&self) {
        let popover = self.state().filters.popover.borrow().clone();
        if let Some(popover) = popover {
            popover.popdown();
        }
    }

    /// The click on the pill itself toggles the popover.
    fn filters_outside_press(&self, gesture: &gtk::GestureClick, x: f64, y: f64) {
        let Some(popover) = self.open_popover() else { return };
        let point = graphene::Point::new(x as f32, y as f32);
        let is_on_pill =
            self.widgets().filters_pill.compute_bounds(self).is_some_and(|bounds| bounds.contains_point(&point));
        if !is_on_pill && !popover_press_inside(gesture, &point, self.upcast_ref(), &popover) {
            popover.popdown();
        }
    }

    pub fn filter_popover_key(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> glib::Propagation {
        let pill = &self.widgets().filters_pill;
        let Some(popover) = self.state().filters.popover.borrow().clone() else { return glib::Propagation::Proceed };
        if key == gdk::Key::Escape {
            popover.popdown();
            pill.grab_focus();
            return glib::Propagation::Stop;
        }
        let direction = match key {
            gdk::Key::Down => gtk::DirectionType::TabForward,
            gdk::Key::Up => gtk::DirectionType::TabBackward,
            _ => return glib::Propagation::Proceed,
        };
        if modifiers.intersects(SHORTCUT_MASK) {
            return glib::Propagation::Proceed;
        }
        let focused =
            gtk::prelude::GtkWindowExt::focus(self).and_then(|focus| focus.ancestor(gtk::Popover::static_type()));
        if focused.as_ref() != Some(popover.upcast_ref()) {
            pill.grab_focus();
        } else if !popover.child_focus(direction) {
            if let Some(child) = popover.child() {
                child.set_focus_child(gtk::Widget::NONE);
            }
            popover.child_focus(direction);
        }
        glib::Propagation::Stop
    }

    fn rebuild_filters_popover(&self, popover: &gtk::Popover) {
        let filters = &self.state().filters;
        let model = filters.model.borrow().clone();
        if filters.popover_model.borrow().as_ref() == Some(&model) && popover.child().is_some() {
            self.sync_filters_popover_checks();
            return;
        }
        filters.popover_rows.take();
        filters.machine_heads.take();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let body = gtk::Box::builder().orientation(gtk::Orientation::Vertical).margin_end(10).build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .build();
        scroller.set_max_content_height(440);
        scroller.set_propagate_natural_height(true);
        scroller.set_child(Some(&body));
        root.append(&scroller);
        let check = |row, name: &str| self.add_check(row, name, CheckLook::default());
        body.append(&check(FilterRow::Pending, "Pending"));
        body.append(&separator());
        body.append(&header("State"));
        for state in STATES {
            body.append(&check(FilterRow::State(state), &py::capitalize(state)));
        }
        body.append(&separator());
        body.append(&header("Profiles"));
        for machine in &model {
            let rows: Vec<_> = machine.apps.iter().flat_map(|app| self.add_app(&machine.machine, app)).collect();
            if model.len() > 1 {
                body.append(&self.add_machine_head(machine, &rows));
            }
            rows.iter().for_each(|row| body.append(row));
        }
        body.append(&separator());
        body.append(&self.add_archive_switch());
        let clear = gtk::Button::builder().label("Clear filters").hexpand(true).build();
        clear.add_css_class("asb-filter-footer");
        clear.set_sensitive(self.filters_active());
        let clicked = self.call(|window| {
            window.clear_filters();
            window.close_filters_popover();
            window.widgets().filters_pill.grab_focus();
        });
        clear.connect_clicked(move |_| clicked());
        root.append(&clear);
        filters.clear_button.replace(Some(clear));
        filters.popover_model.replace(Some(model));
        popover.set_child(Some(&root));
    }

    /// Two rows with one key both show, and only the last one follows the filter.
    fn keep_filter_row(&self, row: FilterRow, widget: gtk::Widget) {
        let mut rows = self.state().filters.popover_rows.borrow_mut();
        match rows.iter_mut().find(|(known, _)| *known == row) {
            Some((_, shown)) => *shown = widget,
            None => rows.push((row, widget)),
        }
    }

    fn add_check(&self, row: FilterRow, name: &str, look: CheckLook) -> gtk::CheckButton {
        let check = gtk::CheckButton::new();
        check.add_css_class("asb-filter-row");
        if look.is_indented {
            check.add_css_class("asb-filter-indent");
        }
        let content =
            gtk::Box::builder().spacing(10).margin_top(3).margin_bottom(3).margin_start(10).margin_end(8).build();
        if let Some(glyph) = look.glyph {
            let icon = gtk::Image::builder().pixel_size(14).build();
            set_icon(&icon, Some(glyph));
            content.append(&icon);
        }
        if !look.color.is_empty() {
            let dot = chip_dot();
            content.append(&dot);
            self.paint_dot(&dot, look.color);
        }
        let text = label(name, Some("body"));
        text.set_hexpand(true);
        content.append(&text);
        check.set_child(Some(&content));
        let filters = &self.state().filters;
        let (is_on, is_mixed) = filter_row_state(&filters.filter.borrow(), &filters.model.borrow(), &row);
        check.set_active(is_on);
        check.set_inconsistent(is_mixed);
        let action = row.clone();
        let toggled = self.on(move |window, is_on| window.filter_row_toggled(&action, is_on));
        check.connect_toggled(move |check| toggled(check.is_active()));
        set_accessible_label(&check, name);
        self.keep_filter_row(row, check.clone().upcast());
        check
    }

    /// The rows of an app: its only profile, or the app with all of its profiles.
    fn add_app(&self, machine: &str, app: &AppProfiles) -> Vec<gtk::Widget> {
        let glyph = Some(provider_icon(&app.provider));
        let look = CheckLook { glyph, ..CheckLook::default() };
        if let [profile] = &app.profiles[..] {
            return vec![self.add_profile(profile, look)];
        }
        if app.profiles.is_empty() {
            return Vec::new();
        }
        let row = FilterRow::App(format!("{machine}:{}", app.provider));
        let all = self.add_check(row, app_name(&app.provider).unwrap_or(&app.provider), look);
        let look = CheckLook { is_indented: true, ..CheckLook::default() };
        let profiles = app.profiles.iter().map(|profile| self.add_profile(profile, look));
        [all.upcast()].into_iter().chain(profiles).collect()
    }

    /// The Only button is a sibling of the check, so a click on it does not toggle the check.
    fn add_profile(&self, profile: &Profile, look: CheckLook) -> gtk::Widget {
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let look = CheckLook { color: &profile.color, ..look };
        let check = self.add_check(FilterRow::Profile(profile.key.clone()), &profile.label, look);
        check.set_hexpand(true);
        line.append(&check);
        let only = gtk::Button::builder().label("Only").valign(gtk::Align::Center).margin_end(4).build();
        only.add_css_class("flat");
        only.add_css_class("asb-filter-only");
        set_accessible_label(&only, &format!("Show only {}", profile.label));
        let key = profile.key.clone();
        let clicked = self.call(move |window| window.show_only_profile(&key));
        only.connect_clicked(move |_| clicked());
        line.append(&only);
        line.upcast()
    }

    fn add_archive_switch(&self) -> gtk::Box {
        let name = "Include archived";
        let row = gtk::Box::builder().spacing(10).margin_top(3).margin_bottom(3).margin_start(8).margin_end(8).build();
        row.add_css_class("asb-filter-row");
        let text = label(name, Some("body"));
        text.set_hexpand(true);
        row.append(&text);
        let is_archived = self.state().filters.filter.borrow().archived;
        let switch = gtk::Switch::builder().active(is_archived).valign(gtk::Align::Center).build();
        switch.set_can_target(true);
        switch.set_focusable(true);
        set_accessible_label(&switch, name);
        let toggled = self.on(|window, is_on| window.filter_row_toggled(&FilterRow::Archive, is_on));
        switch.connect_active_notify(move |switch| toggled(switch.is_active()));
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(|keys, key, _, modifiers| {
            let is_space = matches!(key, gdk::Key::space | gdk::Key::KP_Space) && !modifiers.intersects(SHORTCUT_MASK);
            match keys.widget().and_downcast::<gtk::Switch>().filter(|_| is_space) {
                Some(switch) => {
                    switch.set_active(!switch.is_active());
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            }
        });
        switch.add_controller(keys);
        row.append(&switch);
        let press = gtk::GestureClick::new();
        let pressed = switch.downgrade();
        press.connect_pressed(move |_, _, _, _| {
            if let Some(switch) = pressed.upgrade() {
                switch.set_active(!switch.is_active());
            }
        });
        text.add_controller(press);
        set_accessible_label(&row, name);
        self.keep_filter_row(FilterRow::Archive, switch.upcast());
        row
    }

    fn add_machine_head(&self, machine: &MachineProfiles, rows: &[gtk::Widget]) -> gtk::Button {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let chevron = gtk::Image::builder().pixel_size(12).accessible_role(gtk::AccessibleRole::Presentation).build();
        content.append(&chevron);
        let name = if machine.machine_name.is_empty() { "This machine" } else { &machine.machine_name };
        let name_label = label(name, Some("caption"));
        name_label.set_hexpand(true);
        let count = label("", Some("caption"));
        for part in [&name_label, &count] {
            part.add_css_class("asb-filter-head");
            content.append(part);
        }
        let button = gtk::Button::builder().child(&content).margin_top(4).build();
        button.add_css_class("flat");
        set_accessible_label(&button, name);
        let id = machine.machine.clone();
        let clicked = self.call(move |window| window.fold_filter_machine(&id));
        button.connect_clicked(move |_| clicked());
        let profiles = profiles(std::slice::from_ref(machine)).map(|profile| profile.key.clone()).collect();
        let machine = machine.machine.clone();
        let head = MachineHead { machine, button: button.clone(), chevron, count, rows: rows.to_vec(), profiles };
        self.show_filter_machine(&head);
        self.state().filters.machine_heads.borrow_mut().push(head);
        button
    }

    /// Only: show the sessions of this one profile; the other filters stay.
    fn show_only_profile(&self, key: &str) {
        let filters = &self.state().filters;
        let known = profile_key_in(&filters.model.borrow(), key);
        if let Some(key) = known {
            filters.filter.borrow_mut().profiles = [key].into();
            self.filter_changed();
        }
        self.sync_filters_popover_checks();
    }

    /// Folds or unfolds a machine section of the Filters popover, and saves the folded machines of this board.
    fn fold_filter_machine(&self, machine: &str) {
        let state = self.state();
        let folded = toggled_fold(&state.layout.borrow().folded_machines, &state.filters.model.borrow(), machine);
        if let Err(error) = self.save_layout(|layout| layout.folded_machines.clone_from(&folded)) {
            // The section folds also when the save fails; the next start shows it open.
            self.set_notice(&error.to_string(), true);
        }
        state.layout.borrow_mut().folded_machines = folded;
        let heads = state.filters.machine_heads.borrow().clone();
        for head in heads.iter().filter(|head| head.machine == machine) {
            self.show_filter_machine(head);
        }
    }

    fn show_filter_machine(&self, head: &MachineHead) {
        let is_folded = self.state().layout.borrow().folded_machines.contains(&head.machine);
        set_icon(&head.chevron, Some(if is_folded { "pan-end-symbolic" } else { "pan-down-symbolic" }));
        head.button.update_state(&[gtk::accessible::State::Expanded(Some(!is_folded))]);
        for row in &head.rows {
            row.set_visible(!is_folded);
        }
        let (on, all) = {
            let filter = self.state().filters.filter.borrow();
            (head.profiles.iter().filter(|key| filter.profiles.contains(*key)).count(), head.profiles.len())
        };
        head.count.set_label(&if on == 0 { all.to_string() } else { format!("{on} of {all}") });
    }

    fn filter_row_toggled(&self, row: &FilterRow, is_on: bool) {
        if !self.state().filters.is_syncing_checks.get() {
            self.set_filter(row, is_on);
            self.sync_filters_popover_checks();
        }
    }

    fn sync_filters_popover_checks(&self) {
        let filters = &self.state().filters;
        let rows = filters.popover_rows.borrow().clone();
        for (row, widget) in &rows {
            let (is_on, is_mixed) = filter_row_state(&filters.filter.borrow(), &filters.model.borrow(), row);
            filters.is_syncing_checks.set(true);
            if let Some(check) = widget.downcast_ref::<gtk::CheckButton>() {
                check.set_active(is_on);
                check.set_inconsistent(is_mixed);
            } else if let Some(switch) = widget.downcast_ref::<gtk::Switch>() {
                switch.set_active(is_on);
            }
            filters.is_syncing_checks.set(false);
        }
        if let Some(clear) = &*filters.clear_button.borrow() {
            clear.set_sensitive(self.filters_active());
        }
        let heads = filters.machine_heads.borrow().clone();
        heads.iter().for_each(|head| self.show_filter_machine(head));
        self.update_filters_pill();
    }
}
