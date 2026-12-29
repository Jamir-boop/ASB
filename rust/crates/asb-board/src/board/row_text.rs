//! The texts of a card that follow the clock, and the timer for their next change.

use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;
use serde_json::Value;

use super::cards::CardPart;
use super::dashboard::threads;
use super::open::set_card_title;
use super::window::SwitchboardWindow;
use crate::logic::cards::corner::shows_discard_ring;
use crate::logic::cards::row_text::{MoreCard, RowTimes};
use crate::logic::cards::times::{clock_wait, now_ms};
use crate::logic::cards::{RowMark, attention_indicator};
use crate::logic::layout_file::BoardView;
use crate::logic::row::Row;
use crate::ui::helpers::{c_text, label, set_accessible_label, set_css_class};
use crate::ui::host::Card;
use crate::ui::icons::set_icon;

impl SwitchboardWindow {
    /// Writes the times of the cards again, and starts the timer for the next change.
    pub fn update_clock(&self) {
        let (state, timer) = (self.state(), &self.state().actions.clock_timer);
        if state.is_closed.get() {
            return;
        }
        let now_ms = now_ms();
        let cards: Vec<_> = state.cards.focus_widgets.borrow().values().cloned().collect();
        for card in &cards {
            self.update_row_text(card, now_ms);
        }
        self.sync_row_panel();
        self.update_inbox_ages();
        timer.stop();
        // All rows, not only the shown ones: a filter change can show a countdown before the next tick.
        let dashboard = state.refresh.dashboard.borrow().clone();
        let rows = threads(dashboard.as_ref());
        if rows.is_empty() && state.inbox.accounts.borrow().is_empty() {
            return;
        }
        // Times show whole minutes: the clock wakes at the next minute that changes a caption, a new timer each time.
        let wait = clock_wait(rows.iter().filter_map(Value::as_object), now_ms);
        let wait = Duration::from_millis((wait * 1000.0).ceil() as u64);
        let due = self.call(|window| {
            window.state().actions.clock_timer.end();
            window.update_clock();
        });
        timer.set(glib::timeout_add_local_once(wait, due));
    }

    /// Shows the title, the state, the times, and the accessible name of the session on its card.
    pub(crate) fn update_row_text(&self, widget: &gtk::Widget, now_ms: f64) {
        let Some(card) = Card::of(widget) else { return };
        let (row, times) = (card.row.borrow().clone(), RowTimes::new(&card.row.borrow(), now_ms));
        if card.time_signature.borrow().as_ref() == Some(&times) {
            return;
        }
        card.time_signature.replace(Some(times.clone()));
        card.duration.replace(times.duration.clone());
        self.update_discard_dot(widget, now_ms);
        let is_comfortable = card.view.get() == Some(BoardView::Comfortable);
        if let Some(more) = times.more_card(&row, is_comfortable) {
            write_more_card(widget, &card, &more);
            return;
        }
        if times.is_muted && is_comfortable {
            self.ensure_card_part(widget, CardPart::Mute);
        }
        let mute_glyph = card.parts.borrow().mute_glyph.clone();
        if let Some(glyph) = &mute_glyph {
            glyph.set_visible(times.is_muted);
        }
        if !times.mute_time.is_empty() && mute_glyph.is_some() {
            self.ensure_card_part(widget, CardPart::MuteTime);
        }
        let (mute_box, mute_time) = {
            let parts = card.parts.borrow();
            (parts.mute_box.clone(), parts.mute_time.clone())
        };
        if let (Some(mute_box), Some(mute_time)) = (mute_box, mute_time) {
            mute_box.set_visible(times.is_muted);
            mute_time.set_label(&times.mute_time);
            mute_time.set_visible(!times.mute_time.is_empty());
        }
        if times.is_in_drawer {
            self.ensure_drawer_time(widget, &card);
        }
        let drawer = card.parts.borrow().drawer_time.clone();
        if let Some((place, clock)) = drawer {
            place.set_visible(times.is_in_drawer);
            clock.set_label(&times.drawer_time);
            clock.set_visible(!times.drawer_time.is_empty());
        }
        if is_comfortable {
            self.update_card_actions(widget, false);
        }
        self.update_limit(widget, &card, times.is_limited());
        write_times(&card, &row, &times, is_comfortable);
        card.accessible_name.replace(times.accessible_name(&row, now_ms));
        self.update_open_state(widget, now_ms);
    }

    /// The drawer glyph and its time go after the mute mark. They stay for the life of the content.
    fn ensure_drawer_time(&self, widget: &gtk::Widget, card: &Card) {
        if card.parts.borrow().drawer_time.is_some() {
            return;
        }
        self.ensure_card_part(widget, CardPart::Mute);
        let anchor: gtk::Widget = {
            let parts = card.parts.borrow();
            match (&parts.mute_box, &parts.mute_glyph) {
                (Some(pair), _) => pair.clone().upcast(),
                (None, Some(glyph)) => glyph.clone().upcast(),
                (None, None) => return,
            }
        };
        let Some(line) = anchor.parent().and_downcast::<gtk::Box>() else { return };
        let place = gtk::Box::builder().spacing(4).valign(gtk::Align::Center).build();
        let glyph = self.zoom_icon(gtk::Image::new(), 12);
        set_icon(&glyph, Some("asb-drawer-symbolic"));
        glyph.add_css_class("dim-label");
        place.append(&glyph);
        let is_comfortable = card.view.get() == Some(BoardView::Comfortable);
        let clock = label("", Some(if is_comfortable { "caption" } else { "asb-state" }));
        clock.add_css_class("asb-mute-time");
        clock.add_css_class("dim-label");
        place.append(&clock);
        line.insert_child_after(&place, Some(&anchor));
        card.parts.borrow_mut().drawer_time = Some((place, clock));
    }

    /// The row class keeps the grey look across a view change; at the reset the next tick lifts it.
    fn update_limit(&self, widget: &gtk::Widget, card: &Card, is_limited: bool) {
        if is_limited {
            self.ensure_card_part(widget, CardPart::Clock);
        }
        let was_limited = std::mem::replace(&mut card.parts.borrow_mut().is_limited, is_limited);
        if is_limited == was_limited {
            return;
        }
        set_css_class(widget, "asb-limited", is_limited);
        let clock = card.parts.borrow().limit_clock.clone();
        if let Some(clock) = clock {
            clock.set_visible(is_limited);
        }
        // At the reset a limit stop gets its stop square with no new data.
        self.update_indicator(widget);
        if card.view.get() == Some(BoardView::Comfortable) {
            self.update_card_actions(widget, true);
        }
    }

    /// Shows the attention dot or the Discard offer; a timed mute that ends brings the offer back.
    pub(crate) fn update_discard_dot(&self, widget: &gtk::Widget, now_ms: f64) {
        let Some(card) = Card::of(widget) else { return };
        let (dot, row) = (card.parts.borrow().dot.clone(), card.row.borrow().clone());
        let Some(dot) = dot else { return };
        let mark = attention_indicator(&row, true);
        let has_offer = self.is_comfortable_view() && shows_discard_ring(&row, now_ms);
        dot.set_visible(mark.is_some() || has_offer);
        set_css_class(&dot, "asb-discard", mark == Some(RowMark::Discard) || has_offer);
    }
}

fn write_more_card(widget: &gtk::Widget, card: &Card, more: &MoreCard) {
    let parts = card.parts.borrow().clone();
    if let Some(state) = &parts.state {
        state.set_label("Show all");
        state.add_css_class("dim-label");
    }
    if let Some(age) = &parts.age {
        age.set_label(c_text(&more.age));
    } else if let Some(place) = &parts.where_label {
        place.set_label(c_text(&more.age));
        place.set_visible(true);
    }
    set_card_title(card, "More sessions");
    card.open_signature.replace(Some((false, String::new())));
    set_accessible_label(widget, &more.accessible_name);
}

fn write_times(card: &Card, row: &Row, times: &RowTimes, is_comfortable: bool) {
    let parts = card.parts.borrow().clone();
    if let Some(state) = &parts.state {
        state.set_label(&times.state_text(row));
    }
    if let Some(working) = &parts.working_time {
        let time = times.compact_time();
        working.set_label(&time);
        working.set_visible(!time.is_empty());
    }
    let Some(age) = parts.age.filter(|_| is_comfortable) else { return };
    let has_chips = parts.open_chips.is_some_and(|chips| chips.get_visible());
    age.set_visible(!times.is_limited() && !has_chips);
    let caption = parts.where_caption;
    if let (Some(caption), Some(place)) = (&caption, times.comfortable_where(row)) {
        caption.set_label(&place);
    }
    age.set_label(times.comfortable_age());
    if let Some(caption) = &caption {
        caption.set_age(times.comfortable_age());
    }
}
