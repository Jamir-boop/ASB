//! The corner buttons of a Comfortable card, and the tags with their choices.

use std::cell::RefCell;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;

use super::cards::CardPart;
use super::keys::{CornerChoice, corner_choice};
use super::scroll::monotonic_seconds;
use super::window::SwitchboardWindow;
use crate::logic::cards::copy::{COPY_KINDS, COPY_REST_S, CopyKind};
use crate::logic::cards::corner::{CornerButton, CornerState, corner_buttons, corner_signature};
use crate::logic::cards::times::{DRAWER_CHOICES, MUTE_CHOICES, limit_left, now_ms, time_choice};
use crate::logic::cards::{CARD_ACTION_KEYS, MORE_ID, POCKET_TAG_FADE, POCKET_TAG_START};
use crate::logic::layout_file::BoardView;
use crate::logic::row::RowRead;
use crate::logic::zoom::zoomed;
use crate::ui::helpers::{c_text, label, set_accessible_label, set_css_class};
use crate::ui::host::{Card, CardParts, ChoiceTag};
use crate::ui::icons::set_icon;

const ACROSS: gtk::Orientation = gtk::Orientation::Horizontal;

/// The corner buttons that a card gets at its first hover or key focus
pub(super) fn is_hover_action(name: &str) -> bool {
    matches!(name, "mute" | "copy" | "drawer")
}

/// The key of a corner button, for example `Alt+R`
fn action_key(name: &str) -> &'static str {
    CARD_ACTION_KEYS.iter().find(|(action, _)| *action == name).map_or("", |(_, key)| key)
}

fn natural_width(widget: &impl IsA<gtk::Widget>) -> i32 {
    widget.measure(ACROSS, -1).1
}

/// The width that a tag still gets by its slide
fn missing_width(tag: &gtk::Widget) -> i32 {
    tag.first_child().map_or(0, |child| natural_width(&child)) - natural_width(tag)
}

fn buttons_of(parts: &CardParts) -> [(&'static str, Option<&gtk::Button>); 5] {
    [
        ("read", parts.read_button.as_ref()),
        ("pin", parts.pin_button.as_ref()),
        ("copy", parts.copy_button.as_ref()),
        ("mute", parts.mute_button.as_ref()),
        ("drawer", parts.drawer_button.as_ref()),
    ]
}

/// Shows the choice of a tag: its word and its dot. A word that comes later in the choices slides up.
fn show_choice(tag: &ChoiceTag, names: &[&'static str], name: &str, is_later: bool) {
    let old = tag.words.visible_child_name().unwrap_or_default();
    if old != name {
        tag.words.set_transition_type(if is_later {
            gtk::StackTransitionType::SlideUp
        } else {
            gtk::StackTransitionType::SlideDown
        });
        tag.words.set_visible_child_name(name);
    }
    for (known, dot) in names.iter().zip(&tag.dots) {
        set_css_class(dot, "asb-copy-tag-on", *known == name);
    }
}

fn write_button(button: &gtk::Button, shown: &CornerButton) {
    use gtk::accessible::{Property, State};
    button.set_visible(shown.is_visible);
    button.set_sensitive(shown.is_sensitive);
    for (class, is_on) in &shown.classes {
        set_css_class(button, class, *is_on);
    }
    if let (Some(name), Some(icon)) = (shown.icon, button.child().and_downcast::<gtk::Image>()) {
        set_icon(&icon, Some(name));
    }
    // GTK queries the tooltip again at each set, which is slow for a card under the pointer.
    let tooltip = c_text(&shown.tooltip);
    if button.tooltip_text().as_deref() != Some(tooltip) {
        button.set_tooltip_text(Some(tooltip));
    }
    set_accessible_label(button, &shown.name);
    match shown.description {
        Some(description) => button.update_property(&[Property::Description(description)]),
        None => button.reset_property(gtk::AccessibleProperty::Description),
    }
    match shown.is_busy {
        Some(is_busy) => button.update_state(&[State::Busy(is_busy), State::Disabled(shown.is_disabled)]),
        None => button.update_state(&[State::Disabled(shown.is_disabled)]),
    }
}

impl SwitchboardWindow {
    // The tags

    /// The tag of a corner button, or with no `is_revealed` the one of the row panel, which shows at once.
    /// `is_time`: the times of Mute or of the drawer.
    pub(crate) fn choice_tag<'a>(
        choices: impl IntoIterator<Item = (&'a str, &'a str)>,
        is_time: bool,
        is_revealed: bool,
    ) -> ChoiceTag {
        let words = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::SlideUp)
            .transition_duration(if is_revealed { 200 } else { 0 })
            .hhomogeneous(true)
            .vhomogeneous(true)
            .build();
        let dot_box = gtk::Box::builder()
            .orientation(if is_time { gtk::Orientation::Horizontal } else { gtk::Orientation::Vertical })
            .spacing(2)
            .valign(gtk::Align::Center)
            .build();
        let mut dots = Vec::new();
        for (name, word) in choices {
            words.add_named(&label(word, Some("asb-copy-tag-word")), Some(name));
            if name != "unmute" {
                let dot = gtk::Box::default();
                dot.add_css_class("asb-copy-tag-dot");
                dot_box.append(&dot);
                dots.push(dot);
            }
        }
        let content = gtk::Box::builder().spacing(6).valign(gtk::Align::Center).build();
        content.add_css_class("asb-copy-tag");
        if is_time {
            content.add_css_class("asb-mute-tag");
        }
        content.append(&words);
        content.append(&dot_box);
        if !is_revealed {
            return ChoiceTag { root: content.upcast(), words, dots };
        }
        // A closed tag is not visible, so the corner box adds no spacing for it.
        let revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideRight)
            .transition_duration(200)
            .reveal_child(false)
            .child(&content)
            .visible(false)
            .build();
        revealer.connect_child_revealed_notify(|tag| {
            if !tag.is_child_revealed() && !tag.reveals_child() {
                tag.set_visible(false);
            }
        });
        ChoiceTag { root: revealer.upcast(), words, dots }
    }

    /// Draws title line 1 and the folder line again: they end with "…" before the pocket on hover and key focus.
    pub(crate) fn draw_pocket_text(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        let parts = card.parts.borrow();
        if let Some(title) = &parts.title {
            title.queue_draw();
        }
        if let Some(folder) = &parts.folder {
            folder.queue_draw();
        }
    }

    /// While a corner tag shows, the pocket covers the text column from its edge; else it fades over 16 px.
    fn sync_pocket(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        let parts = card.parts.borrow().clone();
        let (Some(spacer), Some(corner)) = (&parts.corner_spacer, &parts.actions) else { return };
        let tags = [&parts.copy_tag, &parts.mute_tag, &parts.drawer_tag].into_iter().flatten();
        let shown: Vec<_> = tags.map(|tag| &tag.root).filter(|tag| tag.get_visible()).collect();
        let mut has_tag = !shown.is_empty();
        if has_tag && !spacer.get_visible() {
            // A tag that reaches into the mark-to-text gap keeps the old 16 px pocket, so GTK never allocates the corner below its size.
            // A revealer starts at width 0; use the full tag width before its slide so the corner cannot overflow at the end.
            let slide: i32 = shown.into_iter().map(missing_width).sum();
            let width = natural_width(corner) - 16 + POCKET_TAG_FADE + slide;
            has_tag = width <= widget.width() - zoomed(5.0, self.state().board_zoom()) - POCKET_TAG_START;
        }
        if has_tag == spacer.get_visible() {
            return;
        }
        spacer.set_visible(has_tag);
        corner.set_halign(if has_tag { gtk::Align::Fill } else { gtk::Align::End });
        corner.set_margin_start(if has_tag { POCKET_TAG_START } else { 0 });
        set_css_class(corner, "asb-corner-tagged", has_tag);
        self.draw_pocket_text(widget);
    }

    /// Shows the time of Mute or of the drawer in its tag. A muted card shows "Unmute" and no dots.
    pub(crate) fn update_mute_tag(&self, tag: &ChoiceTag, is_muted: bool, is_drawer: bool) {
        let layout = self.state().layout.borrow().clone();
        let (choices, name) = match (is_drawer, is_muted) {
            (true, _) => (&DRAWER_CHOICES[..], layout.drawer_for),
            (false, true) => (&MUTE_CHOICES[..], "unmute"),
            (false, false) => (&MUTE_CHOICES[..], layout.mute_for),
        };
        let names: Vec<_> = choices.iter().map(|choice| choice.name).collect();
        let place = |name: &str| names.iter().position(|known| *known == name);
        let old = tag.words.visible_child_name().and_then(|old| place(&old));
        let is_later = old.zip(place(name)).is_some_and(|(old, new)| new > old);
        if let Some(dots) = tag.dots.first().and_then(WidgetExt::parent) {
            dots.set_visible(!is_muted);
        }
        show_choice(tag, &names, name, is_later);
    }

    fn update_copy_tag(tag: &ChoiceTag, kind: &CopyKind) {
        let names = COPY_KINDS.map(|kind| kind.name);
        let place = |name: &str| names.iter().position(|known| *known == name);
        let old = tag.words.visible_child_name().map_or(Some(0), |old| place(&old));
        show_choice(tag, &names, kind.name, place(kind.name) > old);
    }

    /// Shows the text after a copy or a mute in the place of the footer line.
    pub(crate) fn update_copy_feedback(&self, widget: &gtk::Widget, done: Option<&str>) {
        if done.is_some() {
            self.ensure_card_part(widget, CardPart::Feedback);
        }
        let Some(card) = Card::of(widget) else { return };
        let (footer, feedback) = {
            let parts = card.parts.borrow();
            (parts.footer_stack.clone(), parts.feedback.clone())
        };
        let (Some(footer), Some(feedback)) = (footer, feedback) else { return };
        if let Some(done) = done {
            feedback.set_label(c_text(done));
        }
        footer.set_visible_child_name(if done.is_some() { "copied" } else { "line" });
    }

    // The buttons

    /// Makes a button a corner button with this name.
    /// A clicked handler, not an action name: GTK made each card move slower over time with action names on card buttons.
    pub(super) fn add_corner_action(&self, button: &gtk::Button, name: &'static str, identity: &str) {
        for class in ["flat", "asb-card-action", &format!("asb-{name}-button")] {
            button.add_css_class(class);
        }
        if name != "read" {
            button.update_property(&[gtk::accessible::Property::KeyShortcuts(action_key(name))]);
        }
        let identity = identity.to_owned();
        let clicked = self.on(move |window, button: gtk::Button| {
            if let Some(action) = window.corner_action(&button) {
                let _ = WidgetExt::activate_action(window, action, Some(&identity.to_variant()));
            }
        });
        button.connect_clicked(move |button| clicked(button.clone()));
    }

    /// Builds the hover controls once; the read and pin slots already have their final places.
    pub fn ensure_card_controls(&self, widget: &gtk::Widget) {
        let Some(card) = Card::of(widget) else { return };
        let actions = card.parts.borrow().actions.clone();
        let is_done = card.parts.borrow().copy_button.is_some();
        let Some(actions) = actions.filter(|_| !is_done && card.row.borrow().text("id") != MORE_ID) else { return };
        let icon = |image: gtk::Image| self.zoom_icon(image, 12);
        let drawer = gtk::Button::builder().child(&icon(gtk::Image::new())).visible(false).build();
        let copy = gtk::Button::builder().child(&icon(gtk::Image::from_icon_name("edit-copy-symbolic"))).build();
        let mute = gtk::Button::builder().child(&icon(gtk::Image::new())).build();
        let copy_tag = Self::choice_tag(COPY_KINDS.iter().map(|kind| (kind.name, kind.word)), false, true);
        let drawer_tag = Self::choice_tag(DRAWER_CHOICES.iter().map(|choice| (choice.name, choice.word)), true, true);
        let times = MUTE_CHOICES.iter().map(|choice| (choice.name, choice.word));
        let mute_tag = Self::choice_tag(times.chain([("unmute", "Unmute")]), true, true);
        for (button, name) in [(&mute, "mute"), (&copy, "copy"), (&drawer, "drawer")] {
            self.add_corner_action(button, name, &card.focus_key);
        }
        for button in [&copy, &mute, &drawer] {
            self.watch_rest(button);
        }
        // The drawer is at the left end, so the other controls keep their x when it shows; the Tab order follows.
        // The spacer shows only with a tag out: it fills the pocket to the text edge, so no title ink shows left of the tag.
        let spacer = gtk::Box::builder().hexpand(true).visible(false).build();
        let children: [&gtk::Widget; 7] = [
            copy.upcast_ref(),
            mute.upcast_ref(),
            &mute_tag.root,
            &copy_tag.root,
            drawer.upcast_ref(),
            &drawer_tag.root,
            spacer.upcast_ref(),
        ];
        children.into_iter().for_each(|child| actions.prepend(child));
        for tag in [&copy_tag.root, &mute_tag.root, &drawer_tag.root] {
            let changed = self.on(|window, tag: gtk::Widget| {
                if let Some(card) = tag.ancestor(gtk::ListBoxRow::static_type()) {
                    window.sync_pocket(&card);
                }
            });
            tag.connect_visible_notify(move |tag| changed(tag.clone()));
        }
        {
            let mut parts = card.parts.borrow_mut();
            parts.copy_button = Some(copy);
            parts.copy_tag = Some(copy_tag);
            parts.mute_button = Some(mute);
            parts.mute_tag = Some(mute_tag);
            parts.drawer_button = Some(drawer);
            parts.drawer_tag = Some(drawer_tag);
            parts.corner_spacer = Some(spacer);
        }
        self.update_card_actions(widget, true);
    }

    /// The pointer that rests on a button opens its tag.
    fn watch_rest(&self, button: &gtk::Button) {
        let motion = gtk::EventControllerMotion::new();
        let button_of = |controller: &gtk::EventControllerMotion| controller.widget().and_downcast::<gtk::Button>();
        let entered = self.on(|window, button| window.copy_button_enter(&button));
        motion.connect_enter(move |controller, _, _| {
            if let Some(button) = button_of(controller) {
                entered(button);
            }
        });
        let left = self.on(|window, button| window.copy_button_leave(&button));
        motion.connect_leave(move |controller| {
            if let Some(button) = button_of(controller) {
                left(button);
            }
        });
        button.add_controller(motion);
        let unmapped = self.on(|window, button: gtk::Button| window.hide_copy_tag(&button, false));
        button.connect_unmap(move |button| unmapped(button.clone()));
    }

    /// The corner button of a card with this name: `read`, `pin`, `copy`, `mute`, or `drawer`
    pub(crate) fn corner_button(&self, card: &gtk::Widget, name: &str) -> Option<gtk::Button> {
        let card = Card::of(card)?;
        let parts = card.parts.borrow();
        buttons_of(&parts).into_iter().find(|(known, _)| *known == name)?.1.cloned()
    }

    /// The name of a corner button
    pub(crate) fn corner_name(&self, widget: &gtk::Widget) -> Option<&'static str> {
        let card = Card::of(&widget.ancestor(gtk::ListBoxRow::static_type())?)?;
        let parts = card.parts.borrow();
        let is_button =
            |button: Option<&gtk::Button>| button.is_some_and(|button| button.upcast_ref::<gtk::Widget>() == widget);
        buttons_of(&parts).into_iter().find(|(_, button)| is_button(*button)).map(|(name, _)| name)
    }

    /// The action of a click on a corner button now (`asb_action`), for example `win.drawer-in`; for a chip the way that it opens the session.
    pub(crate) fn corner_action(&self, button: &gtk::Button) -> Option<&'static str> {
        if button.has_css_class("asb-open-chip") {
            return Some(if button.prev_sibling().is_none() { "cli" } else { "rune" });
        }
        let name = self.corner_name(button.upcast_ref())?;
        let card = Card::of(&button.ancestor(gtk::ListBoxRow::static_type())?)?;
        let corner = card.corner.borrow();
        let corner = corner.as_ref()?;
        match (name, &corner.hover) {
            ("read", _) => corner.read.action,
            ("pin", _) => corner.pin.action,
            ("copy", Some(hover)) => hover.copy.action,
            ("mute", Some(hover)) => hover.mute.action,
            (_, Some(hover)) => hover.drawer.action,
            (_, None) => None,
        }
    }

    /// The chips CLI and App of an OpenCode session, while its card has the hover or the key focus
    fn sync_open_chips(&self, widget: &gtk::Widget, card: &Card, is_active: bool) {
        let (parts, row) = (card.parts.borrow().clone(), card.row.borrow().clone());
        let (Some(line), Some(age)) = (&parts.where_box, &parts.age) else { return };
        let chips = match parts.open_chips {
            Some(chips) if !row.truthy("openChoice") => {
                line.remove(&chips);
                card.parts.borrow_mut().open_chips = None;
                return;
            }
            None if row.truthy("openChoice") => {
                let chips = self.make_open_chips(widget);
                line.append(&chips);
                card.parts.borrow_mut().open_chips = Some(chips.clone());
                chips
            }
            Some(chips) => chips,
            None => return,
        };
        let is_shown = is_active && !widget.has_css_class("asb-dismissed");
        chips.set_visible(is_shown);
        age.set_visible(!is_shown && limit_left(&row, now_ms()) == 0);
    }

    fn make_open_chips(&self, widget: &gtk::Widget) -> gtk::Box {
        let chips = self.zoom_spacing(gtk::Box::builder().valign(gtk::Align::Center).build(), 4);
        for (via, name, glyph, tip) in [
            ("cli", "CLI", "asb-terminal-symbolic", "Open on the CLI"),
            ("rune", "App", "asb-opencode-symbolic", "Open in the OpenCode app"),
        ] {
            let content = self.zoom_spacing(gtk::Box::default(), 4);
            let icon = self.zoom_icon(gtk::Image::new(), 11);
            set_icon(&icon, Some(glyph));
            content.append(&icon);
            content.append(&gtk::Label::new(Some(name)));
            let chip = gtk::Button::builder().child(&content).tooltip_text(tip).build();
            chip.add_css_class("flat");
            chip.add_css_class("asb-open-chip");
            set_accessible_label(&chip, tip);
            let card = widget.downgrade();
            let clicked = self.call(move |window| {
                if let Some(card) = card.upgrade() {
                    window.open_row(&card, Some(via));
                }
            });
            chip.connect_clicked(move |_| clicked());
            chips.append(&chip);
        }
        chips
    }

    /// Shows the state of the session on the corner buttons. With `is_forced`, also when nothing changed (`asb_action_signature = None`).
    pub fn update_card_actions(&self, widget: &gtk::Widget, is_forced: bool) {
        let Some(card) = Card::of(widget).filter(|card| card.view.get() == Some(BoardView::Comfortable)) else {
            return;
        };
        let (state, parts, row) = (self.state(), card.parts.borrow().clone(), card.row.borrow().clone());
        let (Some(actions), Some(read), Some(pin)) = (&parts.actions, &parts.read_button, &parts.pin_button) else {
            return;
        };
        if is_forced {
            card.action_signature.take();
        }
        if row.text("id") == MORE_ID {
            // No card actions: the whole corner goes, so its title fade does not paint on hover.
            actions.set_visible(false);
            return;
        }
        let is_this = |other: &RefCell<Option<gtk::Widget>>| other.borrow().as_ref() == Some(widget);
        let is_active = is_this(&state.cards.hovered_card) || is_this(&state.keys.key_focus_row);
        self.sync_open_chips(widget, &card, is_active);
        let layout = state.layout.borrow().clone();
        let corner_state = CornerState {
            zoom: layout.zoom,
            column_width: state.geometry.column_pixel_width.get(),
            mute_for: layout.mute_for,
            drawer_for: layout.drawer_for,
            copy_kind: layout.copy_kind,
            is_active,
            is_pending: state.actions.running.borrow().contains(row.text("id")),
            is_read_confirmed: card.read_timer.is_set(),
            has_copy_timer: card.copy_timer.is_set(),
            mute_done: card.mute_done.borrow().clone(),
            is_copy_tag_shown: parts.copy_button.as_ref().is_some_and(|copy| self.is_copy_tag_shown(copy)),
            drawer_button: parts.drawer_button.as_ref().map(WidgetExt::get_visible),
            now_ms: now_ms(),
        };
        let signature = corner_signature(&row, &corner_state);
        if card.action_signature.borrow().as_ref() == Some(&signature) {
            return;
        }
        card.action_signature.replace(Some(signature));
        let shown = corner_buttons(&row, &corner_state);
        if shown.ends_read_check {
            self.clear_read_feedback(widget);
        }
        card.corner.replace(Some(shown.clone()));
        write_button(read, &shown.read);
        read.set_focusable(shown.is_read_focusable);
        if shown.read.action == Some("win.mark-read") {
            read.update_property(&[gtk::accessible::Property::KeyShortcuts(action_key("read"))]);
        } else {
            read.reset_property(gtk::AccessibleProperty::KeyShortcuts);
        }
        write_button(pin, &shown.pin);
        let Some(hover) = &shown.hover else { return };
        if let (Some(drawer), Some(tag)) = (&parts.drawer_button, &parts.drawer_tag) {
            write_button(drawer, &hover.drawer);
            self.update_mute_tag(tag, false, true);
        }
        if let (Some(copy), Some(tag)) = (&parts.copy_button, &parts.copy_tag) {
            // The corner fades the title for the copy button at every width that shows it.
            write_button(copy, &hover.copy);
            set_css_class(actions, "asb-corner-wide", hover.copy.is_visible);
            Self::update_copy_tag(tag, hover.copy_kind);
            let time = self.time_without_tag(widget);
            self.update_copy_feedback(widget, hover.feedback.as_deref().or(time.as_deref()));
        }
        if let (Some(mute), Some(tag)) = (&parts.mute_button, &parts.mute_tag) {
            write_button(mute, &hover.mute);
            self.update_mute_tag(tag, hover.is_muted, false);
        }
    }

    // The rest of the pointer on a button

    pub(crate) fn copy_has_keyboard_focus(&self, button: &gtk::Button) -> bool {
        let focus = gtk::prelude::GtkWindowExt::focus(self);
        focus.as_ref() == Some(button.upcast_ref()) && self.gets_focus_visible()
    }

    /// The pointer is over the widget or over a widget inside it.
    pub(crate) fn pointer_on(&self, widget: &gtk::Widget) -> bool {
        self.picked_widget().is_some_and(|picked| picked == *widget || picked.is_ancestor(widget))
    }

    /// The card has room for the tag of its Mute or Drawer button.
    pub(crate) fn mute_tag_fits(&self, button: &gtk::Button) -> bool {
        let Some((choice, card)) = corner_choice(button.upcast_ref()) else { return false };
        let Some(row) = button.ancestor(gtk::ListBoxRow::static_type()) else { return false };
        let (parts, zoom) = (card.parts.borrow().clone(), self.state().board_zoom());
        let tag = match choice {
            CornerChoice::Copy => parts.copy_tag,
            CornerChoice::Mute => parts.mute_tag,
            CornerChoice::Drawer => parts.drawer_tag,
        };
        let mut width = tag.and_then(|tag| tag.root.first_child()).map_or(0, |content| natural_width(&content));
        if choice == CornerChoice::Drawer {
            if self.corner_action(button) != Some("win.drawer-in") {
                return false;
            }
        } else if let Some(drawer) = parts.drawer_button.filter(WidgetExt::get_visible) {
            // A shown drawer button moves left of the tag, so it must fit too.
            width += drawer.width() + zoomed(2.0, zoom);
        }
        // The word and dots must fit inside the content; the pocket keeps its fade in the mark-to-text gap.
        button
            .compute_bounds(&row)
            .is_some_and(|place| f64::from(place.x()) - f64::from(width + zoomed(2.0, zoom)) >= 8.0)
    }

    /// The time of the button under the pointer when the card has no room for its tag. The footer line shows it.
    fn time_without_tag(&self, card: &gtk::Widget) -> Option<String> {
        let (copy, layout) = (&self.state().copy, self.state().layout.borrow());
        let button = copy.choice_button.borrow().clone();
        let button = button.filter(|button| !copy.is_tag_shown.get() && button.is_ancestor(card))?;
        match self.corner_action(&button)? {
            "win.drawer-in" => Some(format!("Drawer: {}", time_choice(&DRAWER_CHOICES, layout.drawer_for).word)),
            "win.mute" => Some(format!("Mute: {}", time_choice(&MUTE_CHOICES, layout.mute_for).word)),
            _ => None,
        }
    }

    pub fn show_copy_tag(&self, button: &gtk::Button, is_shown: bool) {
        let Some((choice, card)) = corner_choice(button.upcast_ref()) else { return };
        let copy = &self.state().copy;
        let mut is_shown = is_shown;
        let other = copy.choice_button.borrow().clone();
        if is_shown {
            if let Some(other) = other.filter(|other| other != button) {
                self.show_copy_tag(&other, false);
            }
            copy.choice_button.replace(Some(button.clone()));
            if choice != CornerChoice::Copy {
                is_shown = self.mute_tag_fits(button);
            }
            copy.is_tag_shown.set(is_shown);
        } else if other.as_ref() == Some(button) {
            copy.choice_button.take();
            copy.is_tag_shown.set(false);
        }
        let tag = {
            let parts = card.parts.borrow();
            match choice {
                CornerChoice::Copy => parts.copy_tag.as_ref(),
                CornerChoice::Mute => parts.mute_tag.as_ref(),
                CornerChoice::Drawer => parts.drawer_tag.as_ref(),
            }
            .map(|tag| tag.root.clone())
        };
        if let Some(tag) = tag.and_downcast::<gtk::Revealer>() {
            if is_shown {
                tag.set_visible(true);
            }
            tag.set_reveal_child(is_shown);
        }
        if let Some(row) = button.ancestor(gtk::ListBoxRow::static_type()) {
            self.update_card_actions(&row, true);
        }
    }

    /// Hides the tag of a corner button. With `keep_focused`, a tag with visible key focus stays.
    /// A safety net when leave does not fire: card hover ends, the button unmaps, or the card is released.
    pub fn hide_copy_tag(&self, button: &gtk::Button, keep_focused: bool) {
        let copy = &self.state().copy;
        self.end_rest(button);
        if !(keep_focused && self.copy_has_keyboard_focus(button)) {
            let is_choice = copy.choice_button.borrow().as_ref() == Some(button);
            if is_choice {
                self.show_copy_tag(button, false);
            }
        }
    }

    /// The pointer is not on the button any more.
    fn end_rest(&self, button: &gtk::Button) {
        let copy = &self.state().copy;
        let is_hovered = copy.hovered.borrow().as_ref() == Some(button);
        if is_hovered {
            copy.hovered.take();
            copy.rested_at.set(None);
            copy.rest_timer.stop();
        }
    }

    fn copy_button_enter(&self, button: &gtk::Button) {
        let copy = &self.state().copy;
        // The rest counts from the enter into the button. Motion inside it does not restart the timer.
        let old = copy.hovered.borrow().clone();
        if old.as_ref() == Some(button) {
            return;
        }
        if let Some(old) = old {
            self.hide_copy_tag(&old, true);
        }
        copy.hovered.replace(Some(button.clone()));
        copy.rested_at.set(Some(monotonic_seconds()));
        let weak = button.downgrade();
        let due = self.call(move |window| {
            let copy = &window.state().copy;
            copy.rest_timer.end();
            let button = weak.upgrade().filter(|button| copy.hovered.borrow().as_ref() == Some(button));
            if let Some(button) = button {
                window.show_copy_tag(&button, true);
            }
        });
        copy.rest_timer.set(glib::timeout_add_local_once(Duration::from_secs_f64(COPY_REST_S), due));
    }

    /// Leave runs before contains-pointer turns false, so this handler must not read it.
    fn copy_button_leave(&self, button: &gtk::Button) {
        self.end_rest(button);
        if self.copy_has_keyboard_focus(button) {
            return;
        }
        self.show_copy_tag(button, false);
        let focused = self.state().copy.focused.borrow().clone();
        if let Some(focused) = focused.filter(|focused| self.copy_has_keyboard_focus(focused)) {
            self.show_copy_tag(&focused, true);
        }
    }
}
