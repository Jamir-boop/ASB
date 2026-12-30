//! The open of a session, in its app or in the chat over the board, and the toast that says why a card does not open.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use gtk::prelude::*;
use gtk::{gio, graphene, pango};

use super::render::RenderOptions;
use super::window::SwitchboardWindow;
use crate::chat::view::RemoteChat;
use crate::logic::cards::actions::{OpenWay, activation_body, open_way, thread_route};
use crate::logic::cards::ellipsis::card_title;
use crate::logic::cards::row_text::spoken_name;
use crate::logic::cards::times::now_ms;
use crate::logic::cards::{MORE_ID, no_open_title};
use crate::logic::phone_text::home_folder;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::logic::tooltip::{tooltip_description, tooltip_model};
use crate::net::request::Method;
use crate::ui::callback::when_idle;
use crate::ui::helpers::c_text;
use crate::ui::host::Card;
use crate::ui::labels::ToastTitle;
use crate::ui::titles::{CardTitle, CompactTitle};

/// The sessions that open now
#[derive(Debug, Default)]
pub struct Opening {
    pub sessions: RefCell<HashSet<String>>,
    /// The last press on the cards
    pub card_pointer: Cell<Option<(f64, f64)>>,
    /// The toast that says why a card does not open, with its session
    pub no_open_toast: RefCell<Option<(adw::Toast, String)>>,
}

fn set_title(title: Option<&gtk::Widget>, text: &str) {
    let Some(title) = title else { return };
    if let Some(title) = title.downcast_ref::<CardTitle>() {
        title.set_label(text);
    } else if let Some(title) = title.downcast_ref::<CompactTitle>() {
        title.set_label(text);
    }
}

pub(super) fn set_card_title(card: &Card, text: &str) {
    set_title(card.parts.borrow().title.as_ref(), text);
}

impl SwitchboardWindow {
    /// The title and the accessible texts of a card while its session opens, and after that.
    pub(crate) fn update_open_state(&self, widget: &gtk::Widget, now_ms: f64) {
        use gtk::accessible::{Property, State};
        let Some(card) = Card::of(widget) else { return };
        let (state, row) = (self.state(), card.row.borrow().clone());
        let identity = row.text("id");
        let is_opening = state.opening.sessions.borrow().contains(identity);
        let error = state.actions.errors.borrow().get(identity).cloned().unwrap_or_default();
        card.open_signature.replace(Some((is_opening, error.clone())));
        // One paragraph: the line limit of the label is for each paragraph, so a title with line breaks made a card many lines high.
        set_card_title(&card, &if is_opening { "Opening…".into() } else { card_title(row.text("title")) });
        let name = spoken_name(&card.accessible_name.borrow(), &row, &card.duration.borrow(), is_opening, now_ms);
        let has_background = state.layout.borrow().background_counts;
        let tooltip = tooltip_model(&row, now_ms, &home_folder(), &error, false, has_background);
        let mute_done = card.mute_done.borrow().clone();
        let description = mute_done.unwrap_or_else(|| tooltip_description(&tooltip));
        widget.update_property(&[Property::Label(c_text(&name)), Property::Description(c_text(&description))]);
        widget.update_state(&[State::Busy(is_opening)]);
    }

    /// A press or a release on the cards
    pub fn card_pointer_event(&self, x: f64, y: f64) {
        if let Some(identity) = self.card_at((x, y)).filter(|identity| !identity.is_empty()) {
            self.dismiss_no_open_toast(Some(&identity));
        }
        self.state().opening.card_pointer.set(Some((x, y)));
        when_idle(self, |window| window.state().opening.card_pointer.set(None));
    }

    // The chat

    /// The board below an open chat takes no input.
    fn set_board_sensitive(&self, is_sensitive: bool) {
        if let Some(board) = self.widgets().content_overlay.child() {
            board.set_sensitive(is_sensitive);
        }
    }

    /// Closes the chat. The card of its session gets the focus, and the board keeps its scroll position.
    pub fn close_chat(&self) {
        let Some(chat) = self.state().chat.take() else { return };
        chat.stop();
        self.set_board_sensitive(true);
        if !self.state().is_closed.get() {
            let adjustment = self.widgets().scroll.hadjustment();
            let position = adjustment.value();
            let card = self.card_for(chat.row.borrow().text("id"));
            gtk::prelude::GtkWindowExt::set_focus(self, card.as_ref());
            // GTK scrolls to the focus.
            adjustment.set_value(position);
        }
        self.widgets().content_overlay.remove_overlay(&chat.widget());
    }

    fn show_chat(&self, row: &Row) {
        self.dismiss_no_open_toast(None);
        let known = self.state().chat.borrow().clone();
        let chat = known.filter(|chat| chat.row.borrow().text("id") == row.text("id")).unwrap_or_else(|| {
            self.close_chat();
            let chat = RemoteChat::new(self, row.clone());
            self.state().chat.replace(Some(chat.clone()));
            self.set_board_sensitive(false);
            self.widgets().content_overlay.add_overlay(&chat.widget());
            self.refresh(false, true);
            chat
        });
        chat.focus_entry();
    }

    // The open

    /// The More card shows all cards. The focus goes to the first card that it stood for; a pointer click keeps the scroll position.
    fn show_all_cards(&self, widget: &gtk::Widget, row: &Row) {
        let has_focus = gtk::prelude::GtkWindowExt::focus(self).as_ref() == Some(widget);
        let first = has_focus.then(|| row.text("asbFirst").to_owned());
        self.state().filters.shows_all_cards.set(true);
        self.sync_filter_chips();
        let reveal_focus = first.as_ref().is_some_and(|first| !first.is_empty()) && self.gets_focus_visible();
        self.render(RenderOptions { preserve_focus: first, reveal_focus, ..RenderOptions::default() });
    }

    /// While the cards glide, a click opens a card only when it is painted under the pointer.
    fn is_painted_at_pointer(&self, widget: &gtk::Widget) -> bool {
        let (state, strip) = (self.state(), &self.widgets().list_body);
        let Some((x, y)) = state.opening.card_pointer.get().filter(|_| !strip.motion().is_empty()) else {
            return true;
        };
        let Some(point) = strip.compute_point(&self.widgets().scroll, &graphene::Point::new(x as f32, y as f32)) else {
            return false;
        };
        let (x, y) = (f64::from(point.x()), f64::from(point.y()));
        let places = self.painted_places();
        let is_under = |(identity, card): &(&String, &gtk::Widget)| {
            places.get(*identity).is_some_and(|(left, top, _)| {
                (*left..left + f64::from(card.width())).contains(&x)
                    && (*top..top + f64::from(card.height())).contains(&y)
            })
        };
        let cards = state.cards.focus_widgets.borrow();
        cards.iter().find(is_under).is_some_and(|(_, card)| card == widget)
    }

    /// Opens the session of a card. `via` is the choice of a chip: `cli` or `rune`.
    pub fn open_row(&self, widget: &gtk::Widget, via: Option<&'static str>) {
        let Some(card) = Card::of(widget) else { return };
        let (state, row) = (self.state(), card.row.borrow().clone());
        let identity = row.text("id").to_owned();
        if identity == MORE_ID {
            self.show_all_cards(widget, &row);
            return;
        }
        if !self.is_painted_at_pointer(widget) {
            return;
        }
        // A real click on a card button does not reach the row (the button has no action name to lose, so GTK keeps its claim).
        // A click on the card body while a card action is in flight does, so the busy guard stays.
        if state.opening.sessions.borrow().contains(&identity) || state.actions.running.borrow().contains(&identity) {
            return;
        }
        let via = match open_way(&row, via) {
            OpenWay::Chat => return self.show_chat(&row),
            OpenWay::Refused => return self.show_no_open_toast(&row),
            OpenWay::App(via) => via,
        };
        state.opening.sessions.borrow_mut().insert(identity.clone());
        state.actions.errors.borrow_mut().remove(&identity);
        self.update_open_state(widget, now_ms());
        self.sync_row_panel();
        // A Wayland display gives this open its activation token, so the app window comes to the front (brief WA item 3).
        let body = activation_body(via, self.activation_token().as_deref());
        self.request(thread_route(&identity, "open"), Method::POST, body, None, move |window, reply, _| {
            let state = window.state();
            if state.is_closed.get() {
                return;
            }
            state.opening.sessions.borrow_mut().remove(&identity);
            let has_failed = reply.is_err();
            if let Err(error) = reply {
                state.actions.errors.borrow_mut().insert(identity.clone(), error.text);
            }
            let card = state.cards.focus_widgets.borrow().get(&identity).cloned();
            if let Some(card) = card {
                window.update_open_state(&card, now_ms());
            }
            window.sync_row_panel();
            if !has_failed {
                window.refresh(false, true);
            }
        });
    }

    /// Only a display of Wayland has a token.
    fn activation_token(&self) -> Option<String> {
        let display = WidgetExt::display(self);
        let is_wayland = display.type_().name() == "GdkWaylandDisplay";
        let context = is_wayland.then(|| display.app_launch_context())?;
        context.startup_notify_id(gio::AppInfo::NONE, &[]).map(Into::into)
    }

    // The toast

    /// Ends the toast that says why a card does not open, but not the one of this session: input on the same card keeps it. `false` when it
    /// stays, and without one.
    pub fn dismiss_no_open_toast(&self, identity: Option<&str>) -> bool {
        let shown = self.state().opening.no_open_toast.borrow().clone();
        let Some((toast, _)) = shown.filter(|(_, session)| identity != Some(session)) else { return false };
        toast.dismiss();
        true
    }

    /// Says why a card does not open, with Show messages for its session. A new toast first dismisses the shown one.
    fn show_no_open_toast(&self, row: &Row) {
        self.dismiss_no_open_toast(None);
        let (identity, title) = (row.text("id").to_owned(), row.text("title"));
        let title = py::split_whitespace_join(if title.is_empty() { "Untitled session" } else { title });
        let reason = no_open_title(row);
        let toast = adw::Toast::builder().button_label("Show messages").timeout(4).build();
        let words = ToastTitle::new(&reason);
        let text = words.upcast_ref::<gtk::Label>();
        text.set_wrap(true);
        text.set_wrap_mode(pango::WrapMode::WordChar);
        text.set_lines(3);
        text.set_ellipsize(pango::EllipsizeMode::End);
        words.add_css_class("heading");
        toast.set_custom_title(Some(&words));
        let session = identity.clone();
        let show = self.call(move |window| {
            window.fixed().activity.show_activity("messages", Some(&session), Some(&title));
        });
        toast.connect_button_clicked(move |_| show());
        let dismissed = self.on(|window, toast: adw::Toast| {
            let shown = &window.state().opening.no_open_toast;
            let is_shown = shown.borrow().as_ref().is_some_and(|(shown, _)| *shown == toast);
            if is_shown {
                shown.take();
            }
        });
        toast.connect_dismissed(move |toast| dismissed(toast.clone()));
        self.state().opening.no_open_toast.replace(Some((toast.clone(), identity)));
        let overlay = &self.widgets().toast_overlay;
        overlay.add_toast(toast);
        // Adwaita announces only the title string of a toast, and this toast has a custom title.
        overlay.upcast_ref::<gtk::Widget>().announce(c_text(&reason), gtk::AccessibleAnnouncementPriority::Medium);
    }
}
