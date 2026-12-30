//! The render of the session list: which cards the board shows, in which columns, and the frames in which the columns get their cards.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::Value;

use super::corner::is_hover_action;
use super::hold::{BoardOrder, OrderInputs};
use super::state::Source;
use super::window::SwitchboardWindow;
use crate::logic::cards::MORE_ID;
use crate::logic::cards::motion::motion_allowed;
use crate::logic::cards::plan::{
    BoardShape, ColumnPlaces, LayoutChange, LayoutSignature, column_pixel_width, drawer_count, empty_text,
    first_columns, order_gap, pin_order, side_columns,
};
use crate::logic::cards::times::now_ms;
use crate::logic::filters::pack_columns;
use crate::logic::layout_file::BoardView;
use crate::logic::row::{Row, RowRead};
use crate::logic::zoom::zoomed;
use crate::ui::callback::{guard, when_idle};
use crate::ui::columns::SessionColumn;
use crate::ui::helpers::{label, set_accessible_label, set_css_class};
use crate::ui::host::Card;

/// What a render keeps
#[derive(Debug, Default)]
pub struct RenderOptions {
    /// The session that gets the focus
    pub preserve_focus: Option<String>,
    pub reveal_focus: bool,
    /// The corner button that gets the focus
    pub preserve_action: Option<String>,
    /// The order of the cards does not wait for the pointer.
    pub order_now: bool,
}

/// The cards that show now, in the order of the board
#[derive(Debug, Default)]
pub struct ShownCards {
    cards: Vec<(String, gtk::Widget)>,
    places: HashMap<String, usize>,
}

impl ShownCards {
    pub fn get(&self, identity: &str) -> Option<&gtk::Widget> {
        self.places.get(identity).map(|place| &self.cards[*place].1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &gtk::Widget)> {
        self.cards.iter().map(|(identity, card)| (identity, card))
    }

    pub fn values(&self) -> impl Iterator<Item = &gtk::Widget> {
        self.cards.iter().map(|(_, card)| card)
    }
}

impl FromIterator<(String, gtk::Widget)> for ShownCards {
    fn from_iter<T: IntoIterator<Item = (String, gtk::Widget)>>(cards: T) -> Self {
        let cards: Vec<_> = cards.into_iter().collect();
        let places = cards.iter().enumerate().map(|(place, (identity, _))| (identity.clone(), place)).collect();
        Self { cards, places }
    }
}

/// The cards and their columns
#[derive(Debug, Default)]
pub struct Cards {
    /// The number of renders, for the tests: one change of the user must give only one.
    pub renders: Cell<u64>,
    pub list_columns: RefCell<Vec<SessionColumn>>,
    /// A replaced column stays alive: a card can keep a pointer into its internal list until the card is inserted again.
    pub retired_columns: RefCell<Vec<SessionColumn>>,
    /// Each card that the board has, by the ID of the session
    pub row_cache: RefCell<HashMap<String, gtk::Widget>>,
    pub focus_widgets: RefCell<ShownCards>,
    /// The card that has the hover
    pub hovered_card: RefCell<Option<gtk::Widget>>,
    /// The sessions in the order of the board
    pub row_order: RefCell<Vec<String>>,
    pub columns: Cell<usize>,
    pub capacity: Cell<usize>,
    pub column_parts: RefCell<Vec<Vec<Rc<Row>>>>,
    /// The column of each session that passes the filters
    pub row_columns: RefCell<HashMap<String, usize>>,
    /// The columns that have their cards
    pub filled_columns: RefCell<BTreeSet<usize>>,
    /// Cards whose column filled after the last render: a glide that starts now does not fade them in.
    pub late_cards: RefCell<HashSet<String>>,
    pub layout_signature: RefCell<Option<LayoutSignature>>,
    /// The columns have no room for the Copy and Drawer buttons, and no room for the Mute button.
    pub corner_narrow: Cell<Option<(bool, bool)>>,
    /// The columns that still get their cards, one for each painted frame
    pub side_columns: RefCell<Vec<usize>>,
    /// The columns of the view that the side columns are for. The end can be past the last column.
    pub fill_view: Cell<Option<(i64, i64)>>,
    pub side_fill_tick: RefCell<Option<gtk::TickCallbackId>>,
    pub side_fill_frame: RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>,
    pub side_fill_idle: Source,
    pub cache_trim: Source,
}

/// Takes the popover hook away for its life. Card moves map and unmap thousands of widgets, and the hook runs for each one.
/// No popover opens inside a render, and the row panel has its own check in `numbers_blocked`.
struct PopoverHookPause<'a>(&'a SwitchboardWindow, bool);

impl<'a> PopoverHookPause<'a> {
    fn new(window: &'a SwitchboardWindow) -> Self {
        Self(window, window.state().keys.popover_hook.take().is_some())
    }
}

impl Drop for PopoverHookPause<'_> {
    fn drop(&mut self) {
        if self.1 && !self.0.state().is_closed.get() {
            self.0.watch_popovers();
        }
    }
}

/// The card leaves its column.
fn leave_parent(card: &gtk::Widget) {
    if let Some(column) = card.parent().and_downcast::<gtk::ListBox>() {
        column.remove(card);
    }
}

fn focus_of(window: &SwitchboardWindow) -> Option<gtk::Widget> {
    gtk::prelude::GtkWindowExt::focus(window)
}

/// Where the focus and the scroll go after a render
struct Restore {
    focused: Option<String>,
    position: f64,
    is_revealed: bool,
    /// The corner button that had the focus
    action: Option<String>,
    focus_generation: u64,
    /// The control of the row panel that had the focus
    panel_focus: Option<gtk::Widget>,
}

impl SwitchboardWindow {
    /// Shows the session list with the filters.
    pub fn render(&self, options: RenderOptions) {
        let renders = &self.state().cards.renders;
        renders.set(renders.get() + 1);
        let _pause = PopoverHookPause::new(self);
        self.render_board(options);
    }

    fn new_column(&self) -> SessionColumn {
        let column = SessionColumn::new();
        let list = column.upcast_ref::<gtk::ListBox>();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_activate_on_single_click(true);
        column.set_valign(gtk::Align::Start);
        column.set_hexpand(false);
        column.set_width_request(self.state().geometry.column_pixel_width.get());
        column.add_css_class("asb-column");
        let opened = self.on(|window, card: gtk::Widget| window.open_row(&card, None));
        column.set_activation(move |card| opened(card.clone()));
        column
    }

    /// Replaces all columns when one of them lists a card that is no child, a card twice, or (with `is_exact`) not its target.
    /// Returns the cards that it took out of their columns. GTK has no call that removes a stale entry from the internal list.
    fn mend_columns(
        &self,
        columns: &mut [SessionColumn],
        targets: &[Vec<gtk::Widget>],
        is_exact: bool,
    ) -> Vec<gtk::Widget> {
        let is_whole = |column: &SessionColumn, target: &Vec<gtk::Widget>| {
            let cards = column.cards();
            cards == column.listed_cards() && (!is_exact || cards == *target)
        };
        if columns.iter().zip(targets).all(|(column, target)| is_whole(column, target)) {
            return Vec::new();
        }
        let detached: Vec<_> = columns.iter().flat_map(SessionColumn::cards).collect();
        for card in &detached {
            card.unparent();
        }
        let strip = &self.widgets().list_body;
        for (column, target) in columns.iter_mut().zip(targets) {
            let old = std::mem::replace(column, self.new_column());
            if old.parent().is_some() {
                strip.insert_child_after(column, Some(&old));
                strip.remove(&old);
            }
            old.end_activation();
            self.state().cards.retired_columns.borrow_mut().push(old);
            for card in target.iter().filter(|card| card.parent().is_none()) {
                column.append(card);
            }
        }
        detached
    }

    fn render_board(&self, options: RenderOptions) {
        let (state, cards, widgets) = (self.state(), &self.state().cards, self.widgets());
        let dashboard = state.refresh.dashboard.borrow().clone();
        let Some(dashboard) = dashboard.filter(|_| !state.is_closed.get()) else { return };
        self.cancel_side_fill();
        let mut focused = options.preserve_focus.or_else(|| self.focus_key());
        let focus_widget = focus_of(self);
        let has_action = options.preserve_action.is_some();
        let focused_action = options
            .preserve_action
            .or_else(|| focus_widget.as_ref().and_then(|focus| self.corner_name(focus)).map(str::to_owned));
        let panel = state.actions.context_menu.borrow().clone();
        let panel_focus =
            focus_widget.clone().filter(|focus| panel.as_ref().is_some_and(|panel| focus.is_ancestor(panel)));
        if state.chat.borrow().is_some() {
            // The chat covers the cards, so no card takes the focus from it.
            focused = None;
        } else if options.reveal_focus && focused.is_none() && focus_widget.is_none() {
            focused = state.keys.focused_id.borrow().clone();
        }
        let adjustment = widgets.scroll.hadjustment();
        let position = adjustment.value();
        let rows = self.visible_rows();
        let (width, height) = state.geometry.size.get().unwrap_or((self.default_size().0, 600));
        let (column_width, row_height) = (self.zoomed_column_width(), state.geometry.row_height.get());
        let packed = pack_columns(&rows, width.into(), height.into(), column_width, row_height);
        cards.columns.set(packed.columns);
        cards.capacity.set(packed.capacity);
        let parts = packed.parts.into_iter().map(<[_]>::to_vec).collect();
        let layout = state.layout.borrow().clone();
        let filter = self.board_filter();
        let is_archive_shown = filter.archived;
        let is_drawer_view = filter.drawer_only;
        // The zoomed width is an input: a zoom change lays the board out again, as a width change does.
        let inputs = OrderInputs {
            filter,
            view: layout.view,
            card_limit: layout.card_limit,
            shows_all_cards: state.filters.shows_all_cards.get(),
            size: (width, height),
            column_width,
            row_height,
        };
        let order = BoardOrder { inputs, pins: pin_order(&dashboard) };
        let parts = self.hold_board_parts(&rows, parts, order, options.order_now);
        let rows: Vec<Rc<Row>> = parts.iter().flatten().cloned().collect();
        // The copy and drawer buttons show from 190 px, the mute button from 240 px.
        let pixel_width = column_pixel_width(width, cards.columns.get());
        state.geometry.column_pixel_width.set(pixel_width);
        let is_narrow = |least: f64| pixel_width < zoomed(least, layout.zoom);
        let narrow = Some((is_narrow(190.0), is_narrow(240.0)));
        let has_narrow_changed = cards.corner_narrow.replace(narrow) != narrow;
        state.geometry.actual_columns.set(parts.len());
        cards.row_order.replace(rows.iter().map(|row| row.text("id").to_owned()).collect());
        cards.column_parts.replace(parts.clone());
        let columns_of = |(number, part): (usize, &Vec<Rc<Row>>)| -> Vec<_> {
            part.iter().map(|row| (row.text("id").to_owned(), number)).collect()
        };
        cards.row_columns.replace(parts.iter().enumerate().flat_map(columns_of).collect());
        let drawer = drawer_count(&dashboard, is_archive_shown);
        let signature = LayoutSignature {
            shape: BoardShape {
                columns: cards.columns.get(),
                capacity: cards.capacity.get(),
                column_width: pixel_width,
                view: layout.view,
            },
            empty_text: empty_text(&dashboard, is_drawer_view, drawer),
            parts: parts
                .iter()
                .map(|part| part.iter().map(|row| (row.text("id").to_owned(), order_gap(row))).collect())
                .collect(),
        };
        let old_shape = cards.layout_signature.borrow().as_ref().map(|old| old.shape);
        let change = signature.change_from(cards.layout_signature.borrow().as_ref());
        let is_repack = change == LayoutChange::Repack;
        if change != LayoutChange::Nothing {
            state.scrolling.must_hover_after_layout.set(true);
            // A board in the background shows the new places at once, as with animations off.
            let has_animations = self.settings().is_gtk_enable_animations();
            if state.scrolling.motion_animation.get().is_some()
                && motion_allowed(
                    old_shape.as_ref(),
                    &signature.shape,
                    has_animations,
                    self.is_mapped() && self.is_active(),
                )
            {
                // A second change before the next layout keeps the places that are on the screen.
                if state.scrolling.motion_from.borrow().is_none() {
                    let places = self.painted_places();
                    state.scrolling.motion_from.replace(Some(Some(places)));
                }
            } else {
                self.cancel_motion();
                // Until the next layout the row places are not valid as a start for motion.
                state.scrolling.motion_from.replace(Some(None));
            }
        }
        if is_repack {
            self.cancel_scroll();
            widgets.list_body.clear_hover(false);
        }
        let sessions = dashboard.get("threads").and_then(Value::as_array).into_iter().flatten();
        let session_ids: HashSet<&str> = sessions.filter_map(Value::as_object).map(|row| row.text("id")).collect();
        // The cards live until the end of the render: a damaged column can still list one, and `mend_columns` reads that list.
        let _gone = self.release_gone_cards(&session_ids);
        // Start with at most two columns; the rest of the view and its side columns follow one per painted frame.
        // The columns of the focused card, the card to focus, and the open row panel also fill, so none loses its card.
        let old_filled = if is_repack { BTreeSet::new() } else { cards.filled_columns.borrow().clone() };
        let page = Some(adjustment.page_size()).filter(|page| *page != 0.0).unwrap_or(width.into());
        let restored = self.column_places().restored(position, page, parts.len());
        let shown = self.column_range(Some(restored), Some(page), false);
        let panel_session = panel.as_ref().and_then(|panel| self.panel_session(panel));
        let kept = {
            let columns = cards.row_columns.borrow();
            let kept = [focused.clone(), self.focus_key(), panel_session].into_iter().flatten();
            kept.filter_map(|identity| columns.get(&identity).copied()).collect::<Vec<_>>()
        };
        let has_view_changed = old_shape.is_some_and(|shape| shape.view != layout.view);
        let has_two = layout.view == BoardView::Comfortable && !has_view_changed;
        let filled = first_columns(shown, has_two, old_filled.iter().copied().chain(kept), parts.len());
        cards.filled_columns.replace(filled.clone());
        for row in filled.iter().flat_map(|number| &parts[*number]) {
            self.prepare_card(row, has_narrow_changed);
        }
        let visible: ShownCards = {
            let cache = cards.row_cache.borrow();
            let filled = filled.iter().flat_map(|number| &parts[*number]).map(|row| row.text("id"));
            filled.filter_map(|identity| Some((identity.to_owned(), cache.get(identity)?.clone()))).collect()
        };
        if change != LayoutChange::Nothing {
            cards.layout_signature.replace(Some(signature.clone()));
            cards.late_cards.take();
            let old: Vec<_> = {
                let shown = cards.focus_widgets.borrow();
                shown
                    .iter()
                    .filter(|(identity, _)| visible.get(identity).is_none())
                    .map(|(_, card)| card.clone())
                    .collect()
            };
            // A card whose column empties leaves its column here or in the moves below.
            for card in &old {
                self.clear_read_feedback(card);
                self.clear_message_light(card);
                leave_parent(card);
            }
        }
        cards.focus_widgets.replace(visible);
        if change == LayoutChange::Nothing {
            for number in filled.difference(&old_filled) {
                self.attach_column(*number);
            }
        } else {
            self.place_columns(&parts, &filled, focus_widget.as_ref());
            if rows.is_empty() {
                let empty = label(signature.empty_text, Some("dim-label"));
                empty.set_wrap(true);
                empty.set_hexpand(true);
                empty.set_margin_top(24);
                widgets.list_body.append(&empty);
            }
        }
        let kept_columns = session_ids.len().div_ceil(cards.capacity.get());
        let mut columns = cards.list_columns.take();
        let old_columns = columns.split_off(kept_columns.min(columns.len()));
        for column in old_columns {
            if column.parent().is_some() || column.first_child().is_some() {
                columns.push(column);
            } else {
                column.end_activation();
            }
        }
        cards.list_columns.replace(columns);
        if state.filters.drawer_count.replace(drawer) != drawer {
            let has_sessions = drawer != 0;
            widgets.drawer_dot.set_visible(has_sessions);
            set_css_class(&widgets.drawer_only, "asb-drawer-filled", has_sessions);
            let name = if has_sessions { "The drawer has sessions." } else { "The drawer is empty." };
            set_accessible_label(&widgets.drawer_only, &format!("Drawer only. {name}"));
        }
        if is_repack || options.reveal_focus || has_action {
            let restore = Restore {
                focused,
                position,
                is_revealed: options.reveal_focus,
                action: focused_action,
                focus_generation: state.keys.focus_generation.get(),
                panel_focus,
            };
            when_idle(self, move |window| window.restore_position(&restore));
        }
        self.queue_number_keys(false);
        // After the queued restore, so that a panel control that gets its focus back does not cancel the scroll restore.
        self.sync_row_panel();
        // Hidden cards stay cached for a quick return, up to twice the card limit (+1 is the More card); an idle step releases the rest after the
        // frame.
        if self.has_full_cache() && !cards.cache_trim.is_set() {
            cards.cache_trim.set(glib::idle_add_local_once(self.call(Self::trim_row_cache)));
        }
        self.queue_column_fill(Some(restored), Some(page));
    }

    /// The cards of the sessions that are not there any more. The More card stays in the cache when it is not on the board.
    fn release_gone_cards(&self, session_ids: &HashSet<&str>) -> Vec<gtk::Widget> {
        let (cards, errors) = (&self.state().cards, &self.state().actions.errors);
        let is_gone = |identity: &str| identity != MORE_ID && !session_ids.contains(identity);
        let gone: Vec<_> = cards.row_cache.borrow().keys().filter(|identity| is_gone(identity)).cloned().collect();
        let mut released = Vec::new();
        if gone.is_empty() {
            return released;
        }
        for identity in &gone {
            let card = cards.row_cache.borrow_mut().remove(identity);
            if let Some(card) = card {
                self.release_row(&card);
                released.push(card);
            }
            errors.borrow_mut().remove(identity);
        }
        let shown = cards.focus_widgets.take();
        cards.focus_widgets.replace(shown.cards.into_iter().filter(|(identity, _)| !is_gone(identity)).collect());
        released
    }

    /// Puts the cards of the filled columns into their places.
    fn place_columns(&self, parts: &[Vec<Rc<Row>>], filled: &BTreeSet<usize>, focus_widget: Option<&gtk::Widget>) {
        let (cards, strip) = (&self.state().cards, &self.widgets().list_body);
        let width = self.state().geometry.column_pixel_width.get();
        let mut columns = cards.list_columns.borrow().clone();
        while columns.len() < parts.len() {
            columns.push(self.new_column());
        }
        cards.list_columns.replace(columns.clone());
        for (index, column) in columns.iter().enumerate() {
            if index >= parts.len() {
                if column.parent().is_some() {
                    strip.remove(column);
                }
                continue;
            }
            if column.width_request() != width {
                column.set_size_request(width, -1);
            }
            if column.parent().is_none() {
                strip.append(column);
            }
        }
        let mut next = strip.first_child();
        while let Some(child) = next {
            next = child.next_sibling();
            if !child.is::<gtk::ListBox>() {
                strip.remove(&child);
            }
        }
        // Each column moves only the cards outside its longest run in target order; all removals come before the inserts.
        // The cards of a column come from the widget tree, which is what GTK draws.
        let targets: Vec<Vec<_>> = {
            let shown = cards.focus_widgets.borrow();
            let target = |number: usize| -> Vec<_> {
                let part = parts.get(number).filter(|_| filled.contains(&number));
                part.into_iter().flatten().filter_map(|row| shown.get(row.text("id")).cloned()).collect()
            };
            (0..columns.len()).map(target).collect()
        };
        let focus_row = self.focus_key().and_then(|identity| cards.focus_widgets.borrow().get(&identity).cloned());
        let has_focus_row = |cards: &[gtk::Widget]| focus_row.as_ref().is_some_and(|row| cards.contains(row));
        let detached = self.mend_columns(&mut columns, &targets, false);
        let column_moves = self.fixed().hooks.column_moves;
        let moves: Vec<_> =
            columns.iter().zip(&targets).map(|(column, target)| column_moves(&column.cards(), target)).collect();
        let mut must_focus = has_focus_row(&detached) || moves.iter().any(|(removals, _)| has_focus_row(removals));
        for card in moves.iter().flat_map(|(removals, _)| removals) {
            leave_parent(card);
        }
        for (column, (_, inserts)) in columns.iter().zip(&moves) {
            for (index, card) in inserts {
                // A card that still has a parent (the same card twice in a column target) leaves it first, or GTK lists it twice.
                leave_parent(card);
                if card.parent().is_some() {
                    card.unparent();
                }
                column.insert(card, *index);
            }
        }
        // GTK lays out the internal list of a column, so a column that differs from its cards or its target shows a gap.
        let detached = self.mend_columns(&mut columns, &targets, true);
        must_focus |= has_focus_row(&detached);
        cards.list_columns.replace(columns);
        // GTK 4 keeps the window focus on a removed row until the next frame, then moves it to the first row of a column;
        // that frame can come before the queued restore, so a repack also sets the focus again now.
        if let Some(focus) = focus_widget.filter(|focus| must_focus && focus.get_visible() && focus.get_sensitive()) {
            gtk::prelude::GtkWindowExt::set_focus(self, Some(focus));
        }
    }

    /// The card of a session from the cache, up to date, or a new card.
    fn prepare_card(&self, row: &Rc<Row>, has_narrow_changed: bool) {
        let (state, identity) = (self.state(), row.text("id"));
        let known = self.cached_card(identity);
        let is_new = known.is_none();
        let widget = known.unwrap_or_else(|| {
            let widget = self.session_row(row);
            state.cards.row_cache.borrow_mut().insert(identity.into(), widget.clone());
            widget
        });
        let Some(card) = Card::of(&widget) else { return };
        if !is_new {
            self.update_session_row(&widget, row);
            let is_shown = state.cards.focus_widgets.borrow().get(identity).is_some();
            if !is_shown {
                let is_opening = state.opening.sessions.borrow().contains(identity);
                let error = state.actions.errors.borrow().get(identity).cloned().unwrap_or_default();
                if *card.open_signature.borrow() != Some((is_opening, error)) {
                    card.time_signature.take();
                }
                self.update_row_text(&widget, now_ms());
                self.update_card_actions(&widget, false);
            } else if has_narrow_changed {
                self.update_card_actions(&widget, false);
            }
        }
        if card.zoom.get() != Some(state.board_zoom()) {
            self.zoom_card_sizes(&widget);
        }
        widget.set_margin_top(order_gap(row) as i32 * state.geometry.row_height.get());
    }

    // The columns that get their cards later

    fn attach_column(&self, number: usize) {
        let cards = &self.state().cards;
        let Some(column) = cards.list_columns.borrow().get(number).cloned() else { return };
        let part: Vec<_> = {
            let (parts, shown) = (cards.column_parts.borrow(), cards.focus_widgets.borrow());
            let part = parts.get(number).into_iter().flatten();
            part.filter_map(|row| shown.get(row.text("id")).cloned()).collect()
        };
        for card in &part {
            leave_parent(card);
            column.append(card);
        }
    }

    fn column_places(&self) -> ColumnPlaces {
        let strip = &self.widgets().list_body;
        ColumnPlaces {
            width: self.state().geometry.column_pixel_width.get(),
            start: strip.margin_start(),
            gap: strip.spacing(),
        }
    }

    /// The place and the width of the view: the current ones by default
    fn view(&self, value: Option<f64>, page: Option<f64>) -> (f64, f64) {
        let adjustment = self.widgets().scroll.hadjustment();
        let current_page = || {
            let width = self.state().geometry.size.get().map_or(0, |(width, _)| width);
            Some(adjustment.page_size()).filter(|page| *page != 0.0).unwrap_or(width.into())
        };
        (value.unwrap_or_else(|| adjustment.value()), page.unwrap_or_else(current_page))
    }

    /// The first and the end number of the columns that touch the view, with one column on each side for `has_sides`. The place and the width of
    /// the view are the current ones by default. A number can be past the last column.
    pub fn column_range(&self, value: Option<f64>, page: Option<f64>, has_sides: bool) -> (i64, i64) {
        let (value, page) = self.view(value, page);
        self.column_places().range(value, page, has_sides)
    }

    /// Gives the columns with these numbers their cards. `true` when one of them had none.
    pub fn fill_columns(&self, numbers: &[usize]) -> bool {
        let (state, cards) = (self.state(), &self.state().cards);
        let count = cards.column_parts.borrow().len();
        let numbers: BTreeSet<usize> = {
            let filled = cards.filled_columns.borrow();
            numbers.iter().copied().filter(|number| *number < count && !filled.contains(number)).collect()
        };
        if numbers.is_empty() || state.is_closed.get() || cards.list_columns.borrow().len() < count {
            return false;
        }
        let rows: Vec<Rc<Row>> = {
            let parts = cards.column_parts.borrow();
            numbers.iter().flat_map(|number| parts[*number].iter().cloned()).collect()
        };
        for row in &rows {
            self.prepare_card(row, false);
        }
        cards.filled_columns.borrow_mut().extend(&numbers);
        let shown = {
            let (cache, columns) = (cards.row_cache.borrow(), cards.row_columns.borrow());
            let (order, filled) = (cards.row_order.borrow(), cards.filled_columns.borrow());
            // Board order, as the number keys need it.
            let shown =
                order.iter().filter(|identity| columns.get(*identity).is_some_and(|number| filled.contains(number)));
            shown.filter_map(|identity| Some((identity.clone(), cache.get(identity)?.clone()))).collect()
        };
        cards.focus_widgets.replace(shown);
        cards.late_cards.borrow_mut().extend(rows.iter().map(|row| row.text("id").to_owned()));
        for number in &numbers {
            self.attach_column(*number);
        }
        self.queue_number_keys(false);
        true
    }

    pub fn cancel_side_fill(&self) {
        let cards = &self.state().cards;
        cards.side_fill_idle.stop();
        if let Some(tick) = cards.side_fill_tick.take() {
            tick.remove();
        }
        if let Some((clock, handler)) = cards.side_fill_frame.take() {
            clock.disconnect(handler);
        }
        cards.side_columns.take();
    }

    /// Fills the next side column in an idle after the paint of the next frame.
    fn fill_after_frame(&self) {
        let window = self.downgrade();
        let tick = self.widgets().list_body.add_tick_callback(move |_, clock| {
            if let Some(window) = window.upgrade() {
                guard((), || window.side_fill_after_frame(clock));
            }
            glib::ControlFlow::Break
        });
        self.state().cards.side_fill_tick.replace(Some(tick));
    }

    fn side_fill_after_frame(&self, clock: &gdk::FrameClock) {
        self.state().cards.side_fill_tick.take();
        let painted = self.call(|window| {
            let cards = &window.state().cards;
            if let Some((clock, handler)) = cards.side_fill_frame.take() {
                clock.disconnect(handler);
            }
            cards.side_fill_idle.set(glib::idle_add_local_once(window.call(|window| {
                window.state().cards.side_fill_idle.end();
                window.fill_side_column();
            })));
        });
        let handler = clock.connect_after_paint(move |_| painted());
        self.state().cards.side_fill_frame.replace(Some((clock.clone(), handler)));
    }

    fn queue_column_fill(&self, value: Option<f64>, page: Option<f64>) {
        self.cancel_side_fill();
        let cards = &self.state().cards;
        let (value, page) = self.view(value, page);
        let view = self.column_range(Some(value), Some(page), false);
        cards.fill_view.set(Some(view));
        let wide = self.column_range(Some(value - page), Some(3.0 * page), false);
        // Input and render callbacks precede the frame clock and replace this queue before it fills another column.
        let columns = side_columns(view, wide, &cards.filled_columns.borrow(), cards.column_parts.borrow().len());
        let has_columns = !columns.is_empty();
        cards.side_columns.replace(columns);
        if has_columns {
            self.fill_after_frame();
        }
    }

    fn fill_side_column(&self) {
        let (state, cards) = (self.state(), &self.state().cards);
        let mut columns = cards.side_columns.take();
        columns.retain(|number| !cards.filled_columns.borrow().contains(number));
        let first = columns.first().copied();
        cards.side_columns.replace(columns);
        let Some(number) = first.filter(|_| !state.is_closed.get()) else { return };
        let (start, end) = cards.fill_view.get().unwrap_or_default();
        if state.scrolling.target.get().is_some() && !(start - 1..=end).contains(&(number as i64)) {
            // A wheel glide is input: the columns past the side columns wait until it settles.
            self.fill_after_frame();
            return;
        }
        cards.side_columns.borrow_mut().remove(0);
        self.fill_columns(&[number]);
        if !cards.side_columns.borrow().is_empty() {
            self.fill_after_frame();
        }
    }

    pub fn fill_visible_columns(&self) {
        let (state, cards) = (self.state(), &self.state().cards);
        let count = cards.column_parts.borrow().len();
        if count == 0 || state.is_closed.get() {
            return;
        }
        // GTK clamps the old scroll position during a repack; that planned view must keep its frame-paced fill.
        if Some(self.column_range(None, None, false)) != cards.fill_view.get() {
            let (first, end) = self.column_range(None, None, true);
            let numbers: Vec<_> = (0..count).filter(|number| (first..end).contains(&(*number as i64))).collect();
            self.fill_columns(&numbers);
        }
        self.queue_column_fill(None, None);
    }

    /// The card of a visible session. A session with no card yet gets its column filled, with the column on each side.
    pub fn card_for(&self, identity: &str) -> Option<gtk::Widget> {
        let cards = &self.state().cards;
        let card = || cards.focus_widgets.borrow().get(identity).cloned();
        if let Some(card) = card() {
            return Some(card);
        }
        let number = cards.row_columns.borrow().get(identity).copied()?;
        let sides: Vec<_> = (number.saturating_sub(1)..=number + 1).collect();
        self.fill_columns(&sides);
        card()
    }

    /// The cache has more cards than two boards at the card limit.
    fn has_full_cache(&self) -> bool {
        let limit = self.state().layout.borrow().card_limit;
        limit != 0
            && !self.state().filters.shows_all_cards.get()
            && self.state().cards.row_cache.borrow().len() > 2 * limit + 1
    }

    fn trim_row_cache(&self) {
        let cards = &self.state().cards;
        cards.cache_trim.end();
        if self.state().is_closed.get() || !self.has_full_cache() {
            return;
        }
        // The row keeps its other state (open errors): a new card for it shows that state.
        // The cards of the shown rows stay, also in columns that have no cards yet.
        let old: Vec<_> = {
            let (shown, columns) = (cards.focus_widgets.borrow(), cards.row_columns.borrow());
            let is_old = |identity: &&String| {
                shown.get(identity).is_none() && !columns.contains_key(*identity) && *identity != MORE_ID
            };
            cards.row_cache.borrow().keys().filter(is_old).cloned().collect()
        };
        for identity in old {
            let card = cards.row_cache.borrow_mut().remove(&identity);
            if let Some(card) = card {
                self.release_row(&card);
            }
        }
    }

    // The focus and the scroll after a render

    fn restore_position(&self, restore: &Restore) {
        let state = self.state();
        if state.is_closed.get() || restore.focus_generation != state.keys.focus_generation.get() {
            return;
        }
        self.cancel_scroll();
        let panel = state.actions.context_menu.borrow().clone().filter(WidgetExt::is_mapped);
        let panel_focus = restore.panel_focus.as_ref().filter(|focus| {
            panel.as_ref().is_some_and(|panel| focus.is_ancestor(panel)) && focus.get_visible() && focus.get_sensitive()
        });
        let focused = restore.focused.as_deref();
        if panel_focus.is_some() {
            // The repack moved the row with its open panel; the focus goes back to the panel control.
            gtk::prelude::GtkWindowExt::set_focus(self, panel_focus);
        } else if let Some(card) = focused.and_then(|focused| self.card_for(focused)) {
            if restore.action.as_deref().is_some_and(is_hover_action) {
                self.ensure_card_controls(&card);
            }
            let control = restore.action.as_deref().and_then(|action| self.corner_button(&card, action));
            let control = control.filter(|control| control.get_visible() && control.get_sensitive());
            gtk::prelude::GtkWindowExt::set_focus(self, Some(&control.map_or(card, Cast::upcast)));
        }
        let adjustment = self.widgets().scroll.hadjustment();
        adjustment.set_value(restore.position.min((adjustment.upper() - adjustment.page_size()).max(0.0)));
        if let Some(focused) = focused.filter(|focused| restore.is_revealed && self.card_for(focused).is_some()) {
            self.reveal_row(focused);
            self.reveal_after_layout(focused);
        }
    }

    /// `reveal_row` in an idle of the next frame
    fn reveal_after_layout(&self, identity: &str) {
        let (window, identity) = (self.downgrade(), identity.to_owned());
        self.widgets().list_body.add_tick_callback(move |_, _| {
            if let Some(window) = window.upgrade() {
                if let Some(card) = window.cached_card(&identity).as_ref().and_then(Card::of) {
                    card.is_reveal_due.set(false);
                }
                let identity = identity.clone();
                when_idle(&window, move |window| {
                    window.reveal_row(&identity);
                });
            }
            glib::ControlFlow::Break
        });
    }

    /// Scrolls to the card of a session.
    pub(crate) fn reveal_row(&self, identity: &str) {
        let Some(card) = self.card_for(identity).filter(|_| !self.state().is_closed.get()) else { return };
        if card.width() == 0 {
            // A card that has just got its column has no place before the next layout.
            if card.is_mapped() && Card::of(&card).is_some_and(|card| !card.is_reveal_due.replace(true)) {
                self.reveal_after_layout(identity);
            }
            return;
        }
        let Some(place) = card.compute_bounds(&self.widgets().list_body) else { return };
        let adjustment = self.widgets().scroll.hadjustment();
        let left = f64::from(place.x());
        let right = left + f64::from(place.width());
        if left < adjustment.value() {
            self.cancel_scroll();
            adjustment.set_value(left);
        } else if right > adjustment.value() + adjustment.page_size() {
            self.cancel_scroll();
            adjustment.set_value(right - adjustment.page_size());
        }
    }
}
