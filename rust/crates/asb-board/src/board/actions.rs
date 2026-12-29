//! The changes of the sessions: the actions of a card, their requests, and the drag of a pin. Also the close of the window.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gtk::gdk;
use gtk::prelude::*;
use serde_json::Value;

use super::dashboard::threads;
use super::panel::double_click;
use super::render::RenderOptions;
use super::scroll::monotonic_seconds;
use super::state::Source;
use super::window::SwitchboardWindow;
use crate::logic::cards::actions::{
    ActionInputs, PIN_DRAG, action_request, answered_list, dragged_pin, drop_body, thread_route,
};
use crate::logic::cards::panel::Press;
use crate::logic::cards::times::{mute_done, now_ms};
use crate::logic::cards::{MORE_ID, attention_indicator, attention_signature, ignore_discard_after_read};
use crate::logic::layout_file::BoardView;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::net::request::{Method, Reply, RequestError};
use crate::ui::host::Card;

/// The names of the window actions for one session
pub const ROW_ACTIONS: [&str; 12] = [
    "mark-unread",
    "mark-read",
    "pin",
    "unpin",
    "pin-up",
    "pin-down",
    "discard-result",
    "keep-result",
    "drawer-in",
    "drawer-out",
    "mute",
    "unmute",
];

/// The changes of the sessions
#[derive(Debug, Default)]
pub struct Actions {
    /// The sessions with a request that runs
    pub running: RefCell<HashSet<String>>,
    pub errors: RefCell<HashMap<String, String>>,
    pub context_menu: RefCell<Option<gtk::Popover>>,
    pub dragged: RefCell<Option<String>>,
    /// The card of the last Read and its index in the board order (no More card) at that time
    pub read_place: RefCell<Option<(String, usize)>>,
    /// The time and window point of the time list press that muted and closed the row panel
    pub pick_press: Cell<Option<Press>>,
    pub clock_timer: Source,
    /// The window has its controller for the pointer around the row panel.
    pub is_panel_pointer_watched: Cell<bool>,
}

/// What the board had when an action started
struct ActionStart {
    identity: String,
    action: &'static str,
    /// The card of the cache, for the time of the last Read
    cached: Option<gtk::Widget>,
    origin: Option<Origin>,
    /// The corner button or the chip that had the focus
    focused_action: Option<&'static str>,
    /// The text on the card after a mute
    mute_done: Option<String>,
}

/// The card that showed the session, and its attention
struct Origin {
    widget: gtk::Widget,
    read_generation: u64,
    attention: [Value; 22],
}

impl Origin {
    fn of(widget: &gtk::Widget) -> Option<Self> {
        let card = Card::of(widget)?;
        let attention = attention_signature(&card.row.borrow());
        Some(Self { widget: widget.clone(), read_generation: card.read_generation.get(), attention })
    }

    /// The card shows the session still, and its attention did not change.
    fn is_same(&self, current: Option<&gtk::Widget>) -> bool {
        let Some(now) = current.filter(|current| **current == self.widget).and_then(Self::of) else { return false };
        now.read_generation == self.read_generation
            && now.attention.iter().zip(&self.attention).all(|(now, old)| py::equals(now, old))
    }
}

impl SwitchboardWindow {
    fn focused_widget(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(self)
    }

    fn shown_card(&self, identity: &str) -> Option<gtk::Widget> {
        self.state().cards.focus_widgets.borrow().get(identity).cloned()
    }

    /// The name of a corner button, or the way of a chip (`asb_card_action`)
    pub(super) fn card_action_name(&self, widget: &gtk::Widget) -> Option<&'static str> {
        self.corner_name(widget).or_else(|| {
            let chip = widget.downcast_ref::<gtk::Button>().filter(|button| button.has_css_class("asb-open-chip"))?;
            self.corner_action(chip)
        })
    }

    /// One of `ROW_ACTIONS` for a session
    pub fn row_action(&self, name: &'static str, identity: &str) {
        let layout = self.state().layout.borrow().clone();
        let is_idle = || {
            let card = self.card_for(identity).and_then(|card| Card::of(&card));
            card.is_some_and(|card| card.row.borrow().text("state") == "idle")
        };
        let request = action_request(
            name,
            identity,
            &ActionInputs {
                rows: &self.visible_rows(),
                mute_for: layout.mute_for,
                drawer_for: layout.drawer_for,
                is_idle: name == "discard-result" && is_idle(),
            },
        );
        if let Some((action, body)) = request {
            self.session_action(identity, action, body);
        }
    }

    /// Sends a change of a session. A session has one change at a time.
    pub(super) fn session_action(&self, identity: &str, action: &'static str, body: Option<Value>) {
        let (state, actions) = (self.state(), &self.state().actions);
        if state.is_closed.get() || actions.running.borrow().contains(identity) {
            return;
        }
        let cached = self.cached_card(identity);
        let last_read_at = cached.as_ref().and_then(|card| Card::of(card)?.last_read_at.get());
        if ignore_discard_after_read(action, last_read_at, monotonic_seconds()) {
            return;
        }
        actions.running.borrow_mut().insert(identity.into());
        if action == "mark-read" {
            let place = {
                let order = state.cards.row_order.borrow();
                order.iter().filter(|key| *key != MORE_ID).position(|key| key == identity)
            };
            actions.read_place.replace(place.map(|place| (identity.into(), place)));
        }
        let origin = self.shown_card(identity);
        let focus = self.focused_widget().filter(|_| self.focus_key().as_deref() == Some(identity));
        let start = ActionStart {
            identity: identity.into(),
            action,
            cached,
            origin: origin.as_ref().and_then(Origin::of),
            focused_action: focus.and_then(|focus| self.card_action_name(&focus)),
            mute_done: match action {
                "mute" => Some(mute_done(state.layout.borrow().mute_for)),
                "unmute" => Some("Unmuted".into()),
                _ => None,
            },
        };
        if let Some(origin) = &origin {
            if matches!(action, "mute" | "unmute") {
                self.cancel_card_copy(origin);
                self.update_open_state(origin, now_ms());
            }
            self.update_card_actions(origin, false);
        }
        self.sync_row_panel();
        self.request(thread_route(identity, action), Method::POST, body, None, move |window, reply, _| {
            window.end_action(&start, reply);
        });
    }

    fn end_action(&self, start: &ActionStart, reply: Result<Reply, RequestError>) {
        let state = self.state();
        state.actions.running.borrow_mut().remove(&start.identity);
        if state.is_closed.get() {
            return;
        }
        match reply {
            Ok(Reply::Data(reply)) => self.take_action_reply(start, &reply),
            Ok(Reply::NotModified) => self.take_action_reply(start, &Row::new()),
            Err(error) => {
                state.actions.errors.borrow_mut().insert(start.identity.clone(), error.text);
                if let Some(current) = self.shown_card(&start.identity) {
                    self.update_card_actions(&current, false);
                    self.update_open_state(&current, now_ms());
                    if let Some(name) = start.focused_action.filter(|_| self.focused_widget().is_none()) {
                        let button = self.corner_button(&current, name).map(Cast::upcast);
                        gtk::prelude::GtkWindowExt::set_focus(self, Some(&button.unwrap_or(current)));
                    }
                }
            }
        }
        self.sync_row_panel();
    }

    fn take_action_reply(&self, start: &ActionStart, reply: &Row) {
        let (state, identity) = (self.state(), start.identity.as_str());
        let is_comfortable =
            |card: &gtk::Widget| Card::of(card).is_some_and(|card| card.view.get() == Some(BoardView::Comfortable));
        let is_read = start.action == "mark-read";
        let current = self.shown_card(identity);
        let has_same_attention = start.origin.as_ref().is_some_and(|origin| origin.is_same(current.as_ref()));
        let must_confirm = is_read && has_same_attention && current.as_ref().is_some_and(is_comfortable);
        state.actions.errors.borrow_mut().remove(identity);
        state.refresh.etag.take();
        if let Some(cached) = start.cached.as_ref().filter(|_| is_read)
            && self.cached_card(identity).as_ref() == Some(cached)
            && let Some(card) = Card::of(cached)
        {
            card.last_read_at.set(Some(monotonic_seconds()));
        }
        let takes_thread = !is_read || start.origin.is_none() || has_same_attention;
        let dashboard = state.refresh.dashboard.borrow().clone();
        if let Some(dashboard) = dashboard {
            let mut shown = state.refresh.shown.borrow_mut();
            let dashboard = answered_list(&dashboard, shown.as_mut(), identity, reply, takes_thread);
            state.refresh.dashboard.replace(Some(Rc::new(dashboard)));
        }
        let has_free_focus = self.focused_widget().is_none() || self.focus_key().as_deref() == Some(identity);
        let restored = start.focused_action.filter(|_| has_free_focus);
        self.render(RenderOptions {
            preserve_focus: restored.map(|_| identity.into()),
            preserve_action: restored.map(Into::into),
            ..RenderOptions::default()
        });
        if let Some(current) = self.shown_card(identity) {
            self.update_card_actions(&current, false);
            self.update_open_state(&current, now_ms());
            let is_origin = start.origin.as_ref().is_some_and(|origin| origin.widget == current);
            if is_origin && is_comfortable(&current) {
                if let Some(done) = &start.mute_done {
                    self.confirm_card_feedback(&current, Some(done.clone()));
                }
                let row = Card::of(&current).map(|card| card.row.borrow().clone()).unwrap_or_default();
                if must_confirm && row.text("state") != "working" && attention_indicator(&row, false).is_none() {
                    self.confirm_read(&current);
                }
            }
        }
        self.refresh(false, true);
    }

    // The drag of a pin

    /// The start of a drag of a card. `None`: the card is not a pin, or the drag starts on a button.
    pub fn pin_drag_prepare(&self, identity: &str, (x, y): (f64, f64)) -> Option<gdk::ContentProvider> {
        let widget = self.shown_card(identity)?;
        let is_pinned = Card::of(&widget)?.row.borrow().truthy("pinned");
        if !is_pinned || self.state().opening.sessions.borrow().contains(identity) {
            return None;
        }
        let picked = widget.pick(x, y, gtk::PickFlags::DEFAULT);
        let is_action = |widget: &gtk::Widget| self.card_action_name(widget).is_some();
        let is_on_button = picked.is_some_and(|picked| {
            is_action(&picked) || picked.ancestor(gtk::Button::static_type()).is_some_and(|button| is_action(&button))
        });
        if is_on_button {
            return None;
        }
        self.state().actions.dragged.replace(Some(identity.into()));
        Some(gdk::ContentProvider::for_value(&format!("{PIN_DRAG}{identity}").to_value()))
    }

    /// The drop of a pin on another one: it goes before or after it. `false` when the drop does nothing.
    pub fn pin_drop(&self, value: &str, y: f64, identity: &str) -> bool {
        let actions = &self.state().actions;
        let dashboard = self.state().refresh.dashboard.borrow().clone();
        let rows = threads(dashboard.as_ref()).iter().filter_map(Value::as_object);
        let pins: HashSet<&str> = rows.filter(|row| row.truthy("pinned")).map(|row| row.text("id")).collect();
        let source = dragged_pin(value).filter(|source| {
            Some(*source) == actions.dragged.borrow().as_deref()
                && *source != identity
                && pins.contains(source)
                && pins.contains(identity)
        });
        let (Some(source), Some(target)) = (source, self.shown_card(identity)) else { return false };
        self.session_action(source, "move-pin", Some(drop_body(identity, y, target.height())));
        actions.dragged.take();
        true
    }

    /// A press in the window just after the press that closed the row panel
    pub fn pick_press_guarded(&self, gesture: &gtk::GestureClick, x: f64, y: f64) {
        let pick_press = &self.state().actions.pick_press;
        let Some(press) = pick_press.get() else { return };
        let limit = double_click(self);
        if !limit.is_in_time(press, monotonic_seconds()) {
            pick_press.set(None);
        } else if limit.is_near(press, x, y) {
            gesture.set_state(gtk::EventSequenceState::Claimed);
        }
    }

    pub fn on_close(&self) {
        let state = self.state();
        if state.is_closed.replace(true) {
            return;
        }
        self.close_chat();
        self.report_ui_closed();
        self.end_work();
    }

    /// Ends the timers, the stream, and the parts of a closed window.
    pub(super) fn end_work(&self) {
        let state = self.state();
        state.messages.pending.take();
        if let Some(preferences) = self.take_preferences() {
            preferences.dispose();
        }
        self.cancel_scroll();
        self.cancel_motion();
        self.hide_numbers();
        let context_menu = state.actions.context_menu.borrow().clone();
        if let Some(panel) = &context_menu {
            self.clear_copy_feedback(panel);
        }
        state.keys.number_idle.stop();
        state.keys.number_scroll.stop();
        state.keys.popover_hook.take();
        state.keys.open_popovers.take();
        let strip = &self.widgets().list_body;
        strip.clear_hover(true);
        strip.clear_flights();
        state.stop_events();
        self.cancel_side_fill();
        for source in [
            &state.refresh.timer,
            &state.actions.clock_timer,
            &state.geometry.idle,
            &state.notice.timer,
            &state.cards.cache_trim,
            &state.refresh.heap_trim,
            &state.hold.timer,
            &state.geometry.zoom_badge_timer,
        ] {
            source.stop();
        }
        if let Some((surface, signal)) = state.geometry.surface.take() {
            surface.disconnect(signal);
        }
        if let Some(signal) = state.geometry.text_scale_signal.take() {
            self.settings().disconnect(signal);
        }
        if let Some(panel) = context_menu {
            panel.popdown();
        }
        for card in state.cards.row_cache.take().values() {
            self.release_row(card);
        }
        state.cards.focus_widgets.take();
        for column in state.cards.list_columns.take() {
            // The column ends here, and its activation handler with it.
            if column.parent().is_some() {
                strip.remove(&column);
            }
        }
        self.style().remove_providers(&gtk::prelude::WidgetExt::display(self));
        // The hidden Messages and Usage windows go with the board; a shown one stays until it closes.
        self.fixed().activity.destroy_hidden();
    }
}
