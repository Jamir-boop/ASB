//! The session list: its reads, what a new list changes, and the lights of the messages between the sessions.

use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use super::render::RenderOptions;
use super::state::dashboard_route;
use super::window::SwitchboardWindow;
use crate::logic::cards::actions::ShownList;
use crate::logic::cards::refresh_interval;
use crate::logic::cards::source_form::source_revision;
use crate::logic::cards::start::{add_first_cards_watch, print_first_cards_time};
use crate::logic::cards::times::{now_ms, row_meta};
use crate::logic::filters::filter_profiles;
use crate::logic::layout_file::BoardView;
use crate::logic::light::{MESSAGE_FLIGHT_LIMIT, MESSAGE_LIGHT_MS, MessageKey, new_messages};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::net::request::{Method, Reply};
use crate::ui::callback::{guard, print_error, when_idle};
use crate::ui::helpers::{rgba, theme_color};
use crate::ui::host::Card;
use crate::ui::snapshot::SnapshotWatch;

pub(super) fn threads(dashboard: Option<&Rc<Row>>) -> &[Value] {
    dashboard.and_then(|dashboard| dashboard.get("threads")?.as_array()).map_or(&[], Vec::as_slice)
}

/// `type(row.get("sourceCount"))`: a card reads the count only when it is an integer, and `1 == 1.0 == True`.
fn source_count_type(session: &Value) -> &'static str {
    match session.get("sourceCount") {
        None | Some(Value::Null) => "NoneType",
        Some(Value::Bool(_)) => "bool",
        Some(Value::String(_)) => "str",
        Some(Value::Array(_)) => "list",
        Some(count) if py::is_int(count) => "int",
        Some(count) if py::float_of(count).is_some() => "float",
        Some(_) => "dict",
    }
}

/// The cards of these two lists are equal.
pub fn is_same_list(threads: &[Value], shown: &[Value]) -> bool {
    threads.len() == shown.len()
        && threads.iter().zip(shown).all(|(session, shown)| {
            py::equals(session, shown) && source_count_type(session) == source_count_type(shown)
        })
}

/// Takes a new list. `true`: the cards render again, because the list differs from the one that they show.
pub fn take_list(shown: &mut Option<ShownList>, list: &Rc<Row>) -> bool {
    match shown {
        Some(shown) if is_same_list(threads(Some(list)), threads(Some(&shown.list))) => {
            shown.keep_old_rows();
            false
        }
        _ => {
            *shown = Some(ShownList::new(list.clone()));
            true
        }
    }
}

/// The line over a saved list, with the age of the list when it is more than a minute old.
pub fn loading_text(saved_at_ms: Option<f64>, now_ms: f64) -> String {
    let age = saved_at_ms.filter(|saved_at| now_ms - saved_at > 60_000.0).and_then(|saved_at| {
        let meta = row_meta(&Row::from_iter([("updatedAtMs".to_owned(), json!(saved_at))]), now_ms);
        meta.split_once(" · ").map(|(_, age)| format!(" (list from {age})"))
    });
    format!("Reading sessions…{}", age.unwrap_or_default())
}

impl SwitchboardWindow {
    /// The list on the screen is the saved one of an engine that still reads the sessions.
    pub fn has_saved_dashboard(&self) -> bool {
        let dashboard = self.state().refresh.dashboard.borrow();
        dashboard.as_ref().is_some_and(|dashboard| dashboard.get("stale") == Some(&Value::Bool(true)))
    }

    /// Reads the session list. While a read runs, a forced or a queued one waits for its end. `false` when the system gives no thread, as for
    /// `request`.
    pub fn refresh(&self, is_forced: bool, is_queued: bool) -> bool {
        let state = self.state();
        if state.is_closed.get() {
            return true;
        }
        if is_forced {
            self.pages().refresh_button.set_sensitive(false);
        }
        if !state.refresh.queue.begin(is_forced, is_queued) {
            return true;
        }
        // Until the first fresh list arrives, every read also asks for the engine's saved list; an older engine ignores the query.
        let is_stale = state.refresh.dashboard.borrow().is_none() || self.has_saved_dashboard();
        // The open chat pane shows the request cards of its row, which only the text reply has.
        let route = dashboard_route(is_forced, is_stale, state.chat.borrow().is_some());
        let (etag, generation) = (state.refresh.etag.borrow().clone(), state.engine_generation.get());
        self.request(route, Method::GET, None, etag, move |window, reply, etag| {
            let state = window.state();
            if generation != state.engine_generation.get() {
                state.refresh.queue.is_loading.set(false);
                window.refresh(is_forced, true);
                return;
            }
            match reply {
                Ok(Reply::Data(dashboard)) => window.apply_dashboard(Some(dashboard), None, etag, is_forced),
                Ok(Reply::NotModified) => window.apply_dashboard(None, None, etag, is_forced),
                Err(error) => window.apply_dashboard(None, Some(&error.text), etag, is_forced),
            }
        })
    }

    /// The end of a read: a new list, an error, or no list when the engine has no change.
    pub fn apply_dashboard(&self, dashboard: Option<Row>, error: Option<&str>, etag: Option<String>, is_forced: bool) {
        let (state, widgets) = (self.state(), self.widgets());
        if state.is_closed.get() {
            return;
        }
        let queue = &state.refresh.queue;
        queue.is_loading.set(false);
        if is_forced && !queue.is_force_queued.get() {
            self.pages().refresh_button.set_sensitive(true);
        }
        if let Some(is_forced) = queue.take() {
            when_idle(self, move |window| {
                window.refresh(is_forced, false);
            });
        }
        if let Some(error) = error {
            // A later 304 changes no widget, so it must not keep this notice.
            state.refresh.etag.take();
            // A refresh error keeps the loading line while the saved rows stay on screen.
            widgets.loading_line.set_visible(self.has_saved_dashboard());
            self.set_notice(error, false);
            return;
        }
        let was_saved = self.has_saved_dashboard();
        let dashboard = dashboard.map(Rc::new);
        if let Some(dashboard) = &dashboard {
            state.refresh.dashboard.replace(Some(dashboard.clone()));
            state.refresh.etag.replace(etag);
            self.take_dashboard(dashboard);
        }
        let is_saved = self.has_saved_dashboard();
        if let Some(preferences) = self.preferences().filter(|_| !is_saved) {
            let revision = state.refresh.sources_revision.borrow().clone();
            preferences.observe_revision(revision.as_deref());
        }
        // The report also goes for a saved list: it registers the window, so the launcher focuses it instead of opening a second.
        if !self.report_ui() {
            return;
        }
        let Some(dashboard) = dashboard else { return };
        self.trim_heap_later();
        let interval = refresh_interval(&dashboard);
        if state.refresh.interval_ms.replace(interval) != interval {
            self.restart_tick();
        }
        self.sync_unread_setting(dashboard.get("persistentUnread").and_then(Value::as_bool).unwrap_or(true));
        let providers = dashboard.get("providers").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let messages = providers.iter().filter_map(Value::as_object).map(|provider| provider.text("message"));
        let messages: Vec<_> = messages.filter(|message| !message.is_empty()).collect();
        self.set_notice(&messages.join(" "), true);
        widgets.scroll.set_visible(true);
        widgets.loading_line.set_vexpand(false);
        widgets.loading_line.set_visible(is_saved);
        if is_saved {
            widgets.loading_line.set_label(&loading_text(dashboard.millis("savedAtMs"), now_ms()));
        }
        let has_cards = !threads(Some(&dashboard)).is_empty();
        let must_render = take_list(&mut state.refresh.shown.borrow_mut(), &dashboard);
        if must_render {
            self.render(RenderOptions::default());
        }
        // The first fresh list is the message baseline. No light or pet plays while a saved list shows or when it leaves.
        if !is_saved {
            if was_saved {
                self.take_as_seen(dashboard.get("messages"));
            } else {
                self.play_messages(dashboard.get("messages"));
            }
        }
        self.update_clock();
        if state.is_snapshot_pending.take()
            && let Some(output) = &self.fixed().hooks.snapshot
        {
            let watch = SnapshotWatch::new(output.clone());
            self.add_tick_callback(move |window, clock| {
                guard(glib::ControlFlow::Break, || watch.tick(window.upcast_ref(), clock))
            });
        }
        if has_cards {
            self.watch_first_cards();
        }
    }

    /// What a new list changes before the cards: the chat, the revision of the profiles, and the filters.
    fn take_dashboard(&self, dashboard: &Rc<Row>) {
        let state = self.state();
        let chat = state.chat.borrow().clone();
        if let Some(chat) = chat {
            let shown = chat.row.borrow().clone();
            let is_shown = |session: &&Row| session.get("id") == shown.get("id") && session.truthy("remote");
            let session = threads(Some(dashboard)).iter().filter_map(Value::as_object).find(is_shown);
            let session = session.cloned().unwrap_or_else(|| {
                let mut gone = shown.clone();
                let ended = [("chat", json!(false)), ("canMessage", json!(false)), ("question", Value::Null)];
                gone.extend(
                    ended.into_iter().chain([("approval", Value::Null)]).map(|(key, value)| (key.into(), value)),
                );
                gone
            });
            chat.update_row(session);
        }
        if !self.has_saved_dashboard() {
            let revision = dashboard.get("sourcesRevision").and_then(source_revision).map(str::to_owned);
            state.refresh.sources_revision.replace(revision);
        }
        let model = filter_profiles(dashboard);
        if model == *state.filters.model.borrow() {
            return;
        }
        let apps = model.iter().flat_map(|machine| &machine.apps);
        let known: HashSet<String> = apps.flat_map(|app| &app.profiles).map(|profile| profile.key.clone()).collect();
        state.filters.model.replace(model);
        let chosen = state.filters.filter.borrow().profiles.len();
        state.filters.filter.borrow_mut().profiles.retain(|profile| known.contains(profile));
        if state.filters.filter.borrow().profiles.len() != chosen {
            self.sync_filter_chips();
            // The rows render again also when the thread list did not change.
            state.refresh.shown.take();
        }
        state.filters.popover_model.take();
    }

    /// One trim a minute at most, and none while no list comes.
    fn trim_heap_later(&self) {
        let (timer, hooks) = (&self.state().refresh.heap_trim, &self.fixed().hooks);
        let Some(trim) = hooks.trim_heap.clone().filter(|_| !timer.is_set()) else { return };
        let window = self.downgrade();
        let trim_heap = move || {
            if let Some(window) = window.upgrade() {
                window.state().refresh.heap_trim.end();
                trim();
            }
        };
        timer.set(glib::timeout_add_local_once(hooks.heap_trim, trim_heap));
    }

    fn watch_first_cards(&self) {
        let start = self.fixed().hooks.program_start;
        add_first_cards_watch(|| {
            // A tick starts a frame, so this is the first frame with the first non-empty card list.
            self.add_tick_callback(move |_, _| {
                let mut line = Vec::new();
                print_first_cards_time(start, &mut line);
                print_error(String::from_utf8_lossy(&line).trim_end());
                glib::ControlFlow::Break
            });
        });
    }

    fn take_as_seen(&self, messages: Option<&Value>) {
        self.state().messages.seen.replace(Some(new_messages(messages, None, |_| false, 0.0, 0).1));
    }

    /// A minimized, hidden, or suspended board plays no message and counts it as seen; a visible board plays it also when not active.
    fn play_messages(&self, messages: Option<&Value>) {
        let state = self.state();
        let is_first = state.messages.seen.borrow().is_none();
        if is_first || !messages.is_some_and(py::truthy) || !self.is_board_shown() {
            self.take_as_seen(messages);
            return;
        }
        let strip = &self.widgets().list_body;
        let room = MESSAGE_FLIGHT_LIMIT.saturating_sub(strip.flights().len());
        let (play, seen) = {
            let (seen, columns) = (state.messages.seen.borrow(), state.cards.row_columns.borrow());
            new_messages(messages, seen.as_ref(), |identity| columns.contains_key(identity), now_ms(), room)
        };
        state.messages.seen.replace(Some(seen));
        // A message from or to a card far outside the view still shows its edge mark, so both cards must exist.
        for message in &play {
            self.card_for(&message.source);
            self.card_for(&message.target);
        }
        if !play.is_empty() {
            // New rows have their places only after the next layout.
            let window = self.downgrade();
            strip.add_tick_callback(move |_, _| {
                if let Some(window) = window.upgrade() {
                    let play = play.clone();
                    when_idle(&window, move |window| window.start_messages(play));
                }
                glib::ControlFlow::Break
            });
        }
    }

    pub fn is_board_shown(&self) -> bool {
        let Some(surface) = self.surface().filter(|_| self.is_mapped()) else { return false };
        let hidden = gdk::ToplevelState::MINIMIZED | gdk::ToplevelState::SUSPENDED;
        !surface.downcast_ref::<gdk::Toplevel>().is_some_and(|toplevel| toplevel.state().intersects(hidden))
    }

    /// Starts the lights or the pets of the messages. They wait while the cards move.
    pub fn start_messages(&self, play: Vec<MessageKey>) {
        let state = self.state();
        if state.is_closed.get() || !self.is_board_shown() {
            state.messages.pending.take();
            return;
        }
        let strip = &self.widgets().list_body;
        if !strip.motion().is_empty() {
            let mut pending = state.messages.pending.borrow_mut();
            for message in play {
                if !pending.contains(&message) {
                    pending.push(message);
                }
            }
            let old = pending.len().saturating_sub(MESSAGE_FLIGHT_LIMIT);
            pending.drain(..old);
            return;
        }
        let has_animations = self.settings().is_gtk_enable_animations();
        let sprites = if has_animations { self.pet_sprites() } else { None };
        let layout = state.layout.borrow().clone();
        for message in play {
            let card = |identity: &str| state.cards.focus_widgets.borrow().get(identity).cloned();
            let (Some(source), Some(target)) = (card(&message.source), card(&message.target)) else { continue };
            let cards = [source.clone(), target.clone()];
            // A message between two cards outside the viewport plays nothing.
            let Some(ends) = strip.message_ends(&cards).filter(|ends| !(ends[0].2 && ends[1].2)) else { continue };
            let has_room = strip.flights().len() < MESSAGE_FLIGHT_LIMIT;
            // A pet walks only between two cards inside the viewport; else the light shows its edge mark.
            if let Some(sprites) = sprites.clone().filter(|_| !ends[0].2 && !ends[1].2) {
                if has_room {
                    let scale = if layout.view == BoardView::Comfortable { 2 } else { 1 };
                    let color = self.message_color();
                    if let Err(error) = strip.start_pet(&source, &target, sprites, layout.pet, color, scale) {
                        print_error(error);
                        return;
                    }
                    self.light_row(&source, 400);
                }
            } else if !has_animations {
                for card in &cards {
                    self.light_row(card, MESSAGE_LIGHT_MS);
                }
            } else if has_room {
                strip.start_flight(&source, &target, self.message_color(), ends);
                self.light_row(&source, 160);
            }
        }
    }

    pub fn message_color(&self) -> gdk::RGBA {
        match self.hover_colors() {
            Some(colors) => rgba(&colors.accent),
            None => theme_color(self, "accent_color").unwrap_or_else(|| self.color()),
        }
    }

    pub fn light_row(&self, widget: &gtk::Widget, milliseconds: u32) {
        self.clear_message_light(widget);
        let Some(card) = Card::of(widget) else { return };
        let generation = card.light_generation.get();
        widget.add_css_class("asb-message-lit");
        let weak = widget.downgrade();
        let timer = glib::timeout_add_local_once(Duration::from_millis(milliseconds.into()), move || {
            if let Some(widget) = weak.upgrade()
                && let Some(card) = Card::of(&widget).filter(|card| card.light_generation.get() == generation)
            {
                card.light_timer.take();
                widget.remove_css_class("asb-message-lit");
            }
        });
        card.light_timer.replace(Some(timer));
    }

    pub fn clear_message_light(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        if let Some(timer) = card.light_timer.take() {
            timer.remove();
            widget.remove_css_class("asb-message-lit");
        }
        card.light_generation.set(card.light_generation.get() + 1);
    }
}
