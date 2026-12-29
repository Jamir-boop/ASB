//! The widgets of the row panel, and the write of the session data on them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::accessible::{Property, State};
use gtk::prelude::*;
use gtk::{glib, pango};

use super::window::SwitchboardWindow;
use crate::logic::cards::copy::{COPY_KINDS, WheelState};
use crate::logic::cards::panel::{PANEL_SLOTS, PanelData, PanelPresses, PanelState, PanelView};
use crate::logic::cards::times::{DRAWER_CHOICES, MUTE_CHOICES, now_ms};
use crate::logic::cards::{CARD_ACTION_KEYS, PANEL_SLOT_LABELS};
use crate::logic::phone_text::home_folder;
use crate::logic::row::{Row, RowRead};
use crate::ui::callback::Source;
use crate::ui::helpers::{c_text, label, set_accessible_label, set_css_class, set_panel_label};
use crate::ui::host::ChoiceTag;
use crate::ui::icons::set_icon;
use crate::ui::labels::{SentenceLabel, panel_caption};
use crate::ui::{data, set_data};

/// A row of the panel: a flat button that stays for its slot, so an update keeps the focus on it.
#[derive(Debug)]
pub struct PanelRow {
    pub button: gtk::Button,
    /// An image, or the radio mark of a time
    pub icon: gtk::Widget,
    pub label: gtk::Label,
    pub caption: Option<SentenceLabel>,
    /// The key of the row
    pub hint: Option<gtk::Label>,
    /// The end of a mute for this time
    pub end: Option<gtk::Label>,
    pub wheel: Cell<WheelState>,
}

/// The press that the panel takes for the row under the pointer, because GTK has an old pointer target
#[derive(Clone, Debug)]
pub enum Forward {
    /// A time tag: `true` for the one of the drawer
    Tag(bool),
    Row(gtk::Button),
}

/// What the baseline keeps as `asb_*` attributes on the popover. It does not hold the popover itself.
#[derive(Debug)]
pub struct RowPanel {
    pub identity: String,
    /// A pointer opened the panel, so it closes when the pointer goes away.
    pub is_from_pointer: bool,
    pub root: gtk::Box,
    pub title: gtk::Label,
    pub background: gtk::Label,
    /// The pages `main` and `times`
    pub pages: gtk::Stack,
    pub error: gtk::Label,
    pub open: PanelRow,
    pub cli: PanelRow,
    pub messages: PanelRow,
    /// In the order of `PANEL_SLOTS`
    pub actions: Vec<PanelRow>,
    /// In the order of `COPY_KINDS`
    pub copies: Vec<PanelRow>,
    pub mute_tag: ChoiceTag,
    pub drawer_tag: ChoiceTag,
    pub times_back: PanelRow,
    pub time_group: gtk::Box,
    /// In the order of `MUTE_CHOICES`
    pub times: Vec<PanelRow>,
    /// The time list is the one of the drawer.
    pub is_drawer_times: Cell<bool>,
    pub end_timer: Source,
    pub copy_timer: Source,
    pub close_timer: Source,
    /// The copy row that shows its check
    pub copied: Cell<Option<&'static str>>,
    pub copy_error: RefCell<String>,
    pub data: RefCell<Option<PanelData>>,
    /// The action slots that showed at open; they keep their places until the panel closes.
    pub first_slots: RefCell<Option<Vec<&'static str>>>,
    pub presses: Cell<PanelPresses>,
    /// The widget under a still pointer went away: GTK keeps an old pointer target until the pointer moves.
    pub is_misrouted: Cell<bool>,
    pub forward: RefCell<Option<Forward>>,
    /// Where the panel points in its card
    pub point: Cell<(i32, i32)>,
    pub is_above: Cell<bool>,
}

impl RowPanel {
    /// `None` for a popover that is not a row panel
    pub fn of(popover: &gtk::Popover) -> Option<Rc<Self>> {
        data(popover)
    }

    /// The panel that a widget is in
    pub fn around(widget: &impl IsA<gtk::Widget>) -> Option<(gtk::Popover, Rc<Self>)> {
        let popover = widget.ancestor(gtk::Popover::static_type()).and_downcast::<gtk::Popover>()?;
        let panel = Self::of(&popover)?;
        Some((popover, panel))
    }

    pub fn action(&self, slot: &str) -> &PanelRow {
        &self.actions[PANEL_SLOTS.iter().position(|known| *known == slot).unwrap_or_default()]
    }

    pub fn time(&self, choice: &str) -> &PanelRow {
        &self.times[MUTE_CHOICES.iter().position(|known| known.name == choice).unwrap_or_default()]
    }

    pub fn copy(&self, kind: &str) -> &PanelRow {
        &self.copies[COPY_KINDS.iter().position(|known| known.name == kind).unwrap_or_default()]
    }

    pub fn shows_times(&self) -> bool {
        self.pages.visible_child_name().as_deref() == Some("times")
    }

    /// The panel offers this action, and its row shows.
    pub(super) fn offers(&self, slot: &str) -> bool {
        self.first_slots.borrow().as_ref().is_some_and(|slots| slots.contains(&slot))
            && self.data.borrow().as_ref().is_some_and(|data| data.controls.get(slot).is_some())
    }
}

fn describe(button: &gtk::Button, description: Option<&str>) {
    match description {
        Some(description) => button.update_property(&[Property::Description(c_text(description))]),
        None => button.reset_property(gtk::AccessibleProperty::Description),
    }
}

fn vertical() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, 0)
}

fn separator() -> gtk::Separator {
    gtk::Separator::new(gtk::Orientation::Horizontal)
}

fn action_hint(slot: &str) -> Option<&'static str> {
    CARD_ACTION_KEYS.iter().find(|(action, _)| *action == slot).map(|(_, key)| *key)
}

fn key_label(text: &str) -> gtk::Label {
    let hint = label(text, Some("asb-panel-caption"));
    hint.add_css_class("asb-panel-key");
    hint
}

impl PanelRow {
    fn image(&self) -> Option<&gtk::Image> {
        self.icon.downcast_ref()
    }

    pub(super) fn set_label(&self, text: &str) {
        set_panel_label(&self.button, &self.label, text);
    }

    fn set_caption(&self, text: &str) {
        if let Some(caption) = &self.caption {
            caption.set_label(text);
            caption.set_visible(!text.is_empty());
        }
        set_css_class(&self.button, "asb-panel-captioned", !text.is_empty());
    }

    /// The label and its hint are on one baseline. The line has the place of the label.
    fn add_hint(&mut self, line: gtk::Box, key: &str) {
        let Some(parent) = self.label.parent().and_downcast::<gtk::Box>() else { return };
        let hint = key_label(key);
        parent.insert_child_after(&line, Some(&self.label));
        parent.remove(&self.label);
        for part in [&self.label, &hint] {
            part.set_valign(gtk::Align::BaselineCenter);
            line.append(part);
        }
        self.button.update_property(&[Property::KeyShortcuts(key)]);
        self.hint = Some(hint);
    }
}

impl SwitchboardWindow {
    // The widgets

    fn panel_row(
        &self,
        parent: &gtk::Box,
        icon: Option<&str>,
        role: gtk::AccessibleRole,
        clicked: impl Fn(&Self, gtk::Button) + 'static,
    ) -> PanelRow {
        let content = self.zoom_spacing(gtk::Box::default(), 10);
        let button = gtk::Button::builder().child(&content).accessible_role(role).build();
        let image = self.zoom_icon(gtk::Image::new(), 14);
        set_icon(&image, icon);
        let text = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(pango::EllipsizeMode::End).build();
        content.append(&image);
        content.append(&text);
        button.add_css_class("flat");
        button.add_css_class("asb-panel-action");
        let clicked = self.on(clicked);
        button.connect_clicked(move |button| clicked(button.clone()));
        parent.append(&button);
        PanelRow {
            button,
            icon: image.upcast(),
            label: text,
            caption: None,
            hint: None,
            end: None,
            wheel: Cell::default(),
        }
    }

    /// The caption or the reason goes under the label.
    fn add_panel_caption(&self, row: &mut PanelRow, wraps: bool, is_cut: bool) {
        let Some(content) = row.button.child().and_downcast::<gtk::Box>() else { return };
        row.label.add_css_class("asb-panel-label");
        let words = vertical();
        words.set_hexpand(true);
        words.set_valign(gtk::Align::Center);
        let words = self.zoom_spacing(words, 1);
        content.remove(&row.label);
        words.append(&row.label);
        let caption = panel_caption();
        let text = caption.upcast_ref::<gtk::Label>();
        text.set_wrap(wraps);
        text.set_wrap_mode(pango::WrapMode::WordChar);
        // Pango shows one line of a wrapped, ellipsized label with no line limit. The Open, Read, and drawer captions show
        // all their words; the Mute caption is one line, and the copy captions set their line limit in show_copy_rows.
        if is_cut {
            text.set_ellipsize(pango::EllipsizeMode::End);
        }
        text.set_max_width_chars(1);
        words.append(&caption);
        content.append(&words);
        row.caption = Some(caption);
    }

    /// A time of the time list: the radio mark takes the icon column, and the end of the mute is at the row end.
    fn time_row(&self, group: &gtk::Box, name: &'static str, word: &str) -> PanelRow {
        let mut row = self.panel_row(group, None, gtk::AccessibleRole::Radio, move |window, button| {
            window.panel_mute_pick(&button, name);
        });
        row.set_label(word);
        let center = gtk::Align::Center;
        let mark = gtk::DrawingArea::builder().halign(center).valign(center).can_target(false).build();
        let mark = self.zoom_icon(mark, 14);
        let draw =
            self.on(|window, (area, context, width, height): (gtk::DrawingArea, gtk::cairo::Context, i32, i32)| {
                window.draw_radio_mark(&area, &context, width, height);
            });
        mark.set_draw_func(move |area, context, width, height| draw((area.clone(), context.clone(), width, height)));
        mark.add_css_class("asb-radio-mark");
        let end = key_label("");
        if let Some(content) = row.button.child().and_downcast::<gtk::Box>() {
            content.remove(&row.icon);
            content.prepend(&mark);
            content.append(&end);
        }
        for part in [&row.label, &end] {
            part.set_valign(gtk::Align::BaselineCenter);
        }
        row.icon = mark.upcast();
        row.end = Some(end);
        row
    }

    /// The panel of a card with its rows, and no data.
    pub(super) fn make_row_panel(&self, identity: &str, is_from_pointer: bool) -> (gtk::Popover, Rc<RowPanel>) {
        let popover = gtk::Popover::builder().has_arrow(false).autohide(false).build();
        popover.add_css_class("asb-row-panel");
        let button_role = gtk::AccessibleRole::Button;
        let root = vertical();
        root.set_width_request(260);
        let title = label("", Some("asb-panel-title"));
        title.set_ellipsize(pango::EllipsizeMode::End);
        // A small natural width keeps a long title from widening the panel; the label fills the panel width.
        title.set_max_width_chars(1);
        title.set_hexpand(true);
        root.append(&title);
        let background = label("", Some("asb-panel-caption"));
        background.add_css_class("asb-panel-background");
        background.set_visible(false);
        root.append(&background);
        // The Mute time list fits its rows; its pointing point keeps the header in place above the anchor.
        let pages = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::SlideLeftRight)
            .transition_duration(200)
            .vhomogeneous(false)
            .build();
        root.append(&pages);
        let main = vertical();
        pages.add_named(&main, Some("main"));

        let mut open = self.panel_row(&main, None, button_role, |window, button| window.panel_open(&button, None));
        let mut cli = self.panel_row(&main, Some("asb-terminal-symbolic"), button_role, |window, button| {
            window.panel_open(&button, Some("cli"));
        });
        // Every row has messages to show: local, remote, and view-only, so the row is always sensitive.
        let mut messages = self.panel_row(&main, Some("asb-messages-symbolic"), button_role, |window, button| {
            window.panel_show_messages(&button);
        });
        messages.set_label("Show messages");
        main.append(&separator());
        let mut actions: Vec<_> = PANEL_SLOTS
            .into_iter()
            .map(|slot| {
                self.panel_row(&main, None, button_role, move |window, button| match slot {
                    "pin-up" | "pin-down" => window.panel_move_pin(&button, slot),
                    _ => window.panel_action(&button, slot),
                })
            })
            .collect();
        main.append(&separator());
        let mut copies: Vec<_> = COPY_KINDS
            .into_iter()
            .map(|kind| {
                self.panel_row(&main, Some("edit-copy-symbolic"), button_role, move |window, button| {
                    window.panel_copy(&button, &kind);
                })
            })
            .collect();
        self.add_panel_caption(&mut messages, true, false);
        self.add_panel_caption(&mut open, true, false);
        cli.set_label("Open on the CLI");
        self.add_panel_caption(&mut cli, true, true);
        for (row, slot) in actions.iter_mut().zip(PANEL_SLOTS) {
            match slot {
                "mute" => {
                    row.set_label("Mute");
                    self.add_panel_caption(row, false, true);
                }
                "read" | "drawer" => self.add_panel_caption(row, true, false),
                _ => {}
            }
        }
        for (row, kind) in copies.iter_mut().zip(COPY_KINDS) {
            row.set_label(&format!("Copy {}", kind.object));
            self.add_panel_caption(row, true, true);
        }
        for (row, caption, description) in [
            (&cli, "Starts it in kitty.", "Starts it in kitty."),
            (&messages, "Between sessions", "Messages between this session and other sessions"),
        ] {
            row.set_caption(caption);
            describe(&row.button, Some(description));
        }
        let hinted = actions.iter_mut().zip(PANEL_SLOTS).chain(copies.iter_mut().map(|row| (row, "copy")));
        for (row, slot) in hinted {
            if let Some(key) = action_hint(slot) {
                let line = gtk::Box::builder().hexpand(true).valign(gtk::Align::Center).build();
                row.add_hint(self.zoom_spacing(line, 10), key);
            }
        }
        let mute_tag = Self::choice_tag(MUTE_CHOICES.iter().map(|choice| (choice.name, choice.word)), true, false);
        let drawer_tag = Self::choice_tag(DRAWER_CHOICES.iter().map(|choice| (choice.name, choice.word)), true, false);
        for (row, slot) in actions.iter().zip(PANEL_SLOTS) {
            let tag = match slot {
                "mute" => &mute_tag,
                "drawer" => &drawer_tag,
                _ => continue,
            };
            self.add_time_tag(row, tag, slot == "mute");
        }
        mute_tag.root.set_tooltip_text(Some("Choose how long to mute"));

        let times_page = vertical();
        times_page.set_valign(gtk::Align::Start);
        pages.add_named(&times_page, Some("times"));
        let times_back = self.panel_row(&times_page, Some("go-previous-symbolic"), button_role, |window, button| {
            if let Some((popover, _)) = RowPanel::around(&button) {
                window.show_mute_times(&popover, None);
            }
        });
        times_back.set_label("Mute");
        set_accessible_label(&times_back.button, "Back to Mute");
        times_page.append(&separator());
        let time_group = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::RadioGroup)
            .build();
        set_accessible_label(&time_group, "Mute time");
        times_page.append(&time_group);
        let times = MUTE_CHOICES.iter().map(|choice| self.time_row(&time_group, choice.name, choice.word)).collect();
        // The absolute reference has no spaces: a plain tooltip would be one very wide line.
        for row in &copies {
            row.button.set_has_tooltip(true);
            row.button.connect_query_tooltip(query_copy_tooltip);
        }
        // The card tooltip shows a failed action, but the panel covers the card.
        let error = label("", Some("asb-panel-error"));
        error.add_css_class("error");
        error.set_wrap(true);
        error.set_wrap_mode(pango::WrapMode::WordChar);
        error.set_max_width_chars(1);
        main.append(&error);
        // The clamp keeps a long label from widening the panel past about 280px.
        let clamp = adw::Clamp::builder().maximum_size(260).tightening_threshold(260).child(&root).build();
        popover.set_child(Some(&clamp));
        let panel = Rc::new(RowPanel {
            identity: identity.into(),
            is_from_pointer,
            root,
            title,
            background,
            pages,
            error,
            open,
            cli,
            messages,
            actions,
            copies,
            mute_tag,
            drawer_tag,
            times_back,
            time_group,
            times,
            is_drawer_times: Cell::default(),
            end_timer: Source::default(),
            copy_timer: Source::default(),
            close_timer: Source::default(),
            copied: Cell::default(),
            copy_error: RefCell::default(),
            data: RefCell::default(),
            first_slots: RefCell::default(),
            presses: Cell::default(),
            is_misrouted: Cell::default(),
            forward: RefCell::default(),
            point: Cell::default(),
            is_above: Cell::default(),
        });
        set_data(&popover, panel.clone());
        self.update_mute_ends(&popover, &panel);
        (popover, panel)
    }

    /// The tag of a time goes after the label. The wheel on the row changes the time.
    fn add_time_tag(&self, row: &PanelRow, tag: &ChoiceTag, is_mute: bool) {
        let Some(line) = row.label.parent().and_downcast::<gtk::Box>() else { return };
        let line = self.zoom_spacing(line, 8);
        line.insert_child_after(&tag.root, Some(&row.label));
        if is_mute {
            row.label.set_hexpand(false);
            line.insert_child_after(&gtk::Box::builder().hexpand(true).build(), Some(&tag.root));
        }
        let wheel = gtk::EventControllerScroll::builder()
            .flags(gtk::EventControllerScrollFlags::VERTICAL)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let scrolled = self.on(|window, (controller, dx, dy): (gtk::EventControllerScroll, f64, f64)| {
            window.panel_mute_scroll(&controller, dx, dy);
        });
        wheel.connect_scroll(move |controller, dx, dy| {
            scrolled((controller.clone(), dx, dy));
            glib::Propagation::Stop
        });
        row.button.add_controller(wheel);
    }

    // The data

    /// Shows the row data in the open panel; an unchanged row keeps every widget as it is.
    pub fn update_row_panel(&self, popover: &gtk::Popover, row: &Row) {
        let Some(panel) = RowPanel::of(popover) else { return };
        let (state, identity) = (self.state(), row.text("id"));
        let layout = state.layout.borrow().clone();
        let panel_state = PanelState {
            mute_for: layout.mute_for,
            drawer_for: layout.drawer_for,
            copy_kind: layout.copy_kind,
            is_drawer_times: panel.is_drawer_times.get(),
            is_pending: state.actions.running.borrow().contains(identity),
            is_opening: state.opening.sessions.borrow().contains(identity),
            open_error: state.actions.errors.borrow().get(identity).cloned().unwrap_or_default(),
            copied: panel.copied.get(),
            copy_error: panel.copy_error.borrow().clone(),
        };
        let view = PanelView {
            now_ms: now_ms(),
            home_folder: &home_folder(),
            is_drawer_view: state.filters.filter.borrow().drawer_only,
            has_background_counts: layout.background_counts,
        };
        let old = panel.data.borrow().clone();
        let old_controls = old.as_ref().map(|old| &old.controls);
        let shown = PanelData::new(row, &self.visible_rows(), panel_state, old_controls, view);
        if old.as_ref() == Some(&shown) {
            return;
        }
        panel.data.replace(Some(shown.clone()));
        let slots = panel.first_slots.borrow().clone();
        let first_slots = slots.unwrap_or_else(|| shown.controls.0.iter().map(|control| control.slot).collect());
        panel.first_slots.replace(Some(first_slots.clone()));
        if !old.is_some_and(|old| old.has_same_copies(&shown)) {
            // A new value or an availability change ends the feedback of a copy of the old one.
            self.clear_copy_feedback(popover);
        }
        set_accessible_label(popover, &shown.title);
        panel.title.set_label(c_text(&shown.title_line()));
        panel.title.set_tooltip_text(Some(c_text(&shown.title_tooltip(row))));
        panel.background.set_label(&shown.background);
        panel.background.set_visible(!shown.background.is_empty());
        panel.error.set_label(c_text(shown.error()));
        panel.error.set_visible(!shown.error().is_empty());
        write_open_rows(&panel, &shown, row);
        for (button, slot) in panel.actions.iter().zip(PANEL_SLOTS) {
            write_action_row(button, &shown, slot, &first_slots);
        }
        panel.drawer_tag.root.set_visible(shown.has_drawer_offer());
        self.update_mute_tag(&panel.drawer_tag, false, true);
        panel.drawer_tag.root.set_tooltip_text(shown.action_row("drawer", &first_slots).tooltip);
        panel.mute_tag.root.set_visible(shown.mute_caption.is_empty());
        self.update_mute_tag(&panel.mute_tag, false, false);
        for (button, choice) in panel.times.iter().zip(&MUTE_CHOICES) {
            let is_selected = choice.name == shown.selected_time();
            if button.icon.has_css_class("asb-radio-on") != is_selected {
                set_css_class(&button.icon, "asb-radio-on", is_selected);
                button.icon.queue_draw();
            }
            let checked = if is_selected { gtk::AccessibleTristate::True } else { gtk::AccessibleTristate::False };
            button.button.update_state(&[State::Checked(checked)]);
        }
        if !shown.can_pick_time() && panel.shows_times() {
            self.show_mute_times(popover, None);
        }
        // Alt+C follows the card choice, not the last panel copy.
        for (button, kind) in panel.copies.iter().zip(COPY_KINDS) {
            let is_choice = kind.name == layout.copy_kind;
            if let Some(hint) = &button.hint {
                hint.set_visible(is_choice);
            }
            match action_hint("copy").filter(|_| is_choice) {
                Some(key) => button.button.update_property(&[Property::KeyShortcuts(key)]),
                None => button.button.reset_property(gtk::AccessibleProperty::KeyShortcuts),
            }
        }
        self.show_copy_rows(&panel);
    }

    /// Shows the copy rows from the checked values: caption or reason, tooltip, description, and the copied check.
    pub(super) fn show_copy_rows(&self, panel: &RowPanel) {
        let data = panel.data.borrow().clone();
        let Some(data) = data else { return };
        let is_pending = self.state().actions.running.borrow().contains(&panel.identity);
        for (row, kind) in panel.copies.iter().zip(COPY_KINDS) {
            let shown = data.copy_row(kind.name, panel.copied.get());
            let is_off = !shown.is_available;
            if let Some(caption) = &row.caption {
                caption.set_label(&shown.note);
                caption.upcast_ref::<gtk::Label>().set_lines(if is_off { 2 } else { 1 });
                caption.set_visible(!shown.note.is_empty());
            }
            for (class, is_on) in [
                ("asb-copy-off", is_off),
                ("asb-panel-captioned", true),
                ("asb-copy-done", shown.is_copied),
                ("asb-action-pending", is_pending),
                ("asb-panel-off", is_off && !is_pending),
            ] {
                set_css_class(&row.button, class, is_on);
            }
            row.button.update_state(&[State::Busy(is_pending), State::Disabled(is_off || is_pending)]);
            if let Some(icon) = row.image() {
                set_icon(icon, Some(if shown.is_copied { "object-select-symbolic" } else { "edit-copy-symbolic" }));
            }
            describe(&row.button, Some(&shown.description));
        }
    }

    /// Fits the panel to its longest row label at open, also the labels that its slots can change to; the minimum is 260 px at the
    /// board zoom.
    pub(crate) fn fit_row_panel(popover: &gtk::Popover, minimum: i32) {
        let Some(panel) = RowPanel::of(popover) else { return };
        let mut width = minimum;
        let mut fit = |row: &PanelRow| width = width.max(row.button.measure(gtk::Orientation::Horizontal, -1).1);
        for row in [&panel.open, &panel.cli, &panel.messages, &panel.times_back]
            .into_iter()
            .chain(&panel.copies)
            .chain(&panel.times)
        {
            fit(row);
        }
        let tags = [&panel.mute_tag.root, &panel.drawer_tag.root];
        let shown_tags = tags.map(|tag| tag.get_visible());
        for (row, slot) in panel.actions.iter().zip(PANEL_SLOTS).filter(|(row, _)| row.button.get_visible()) {
            let shown = row.label.label();
            let labels =
                PANEL_SLOT_LABELS.iter().find(|(known, _)| *known == slot).map_or(&[][..], |(_, labels)| labels);
            for text in std::iter::once(shown.as_str()).chain(labels.iter().copied()) {
                row.label.set_label(text);
                // Mute has its time tag; Unmute has none.
                match slot {
                    "mute" => tags[0].set_visible(text == "Mute"),
                    "drawer" => tags[1].set_visible(text == "Put in drawer"),
                    _ => {}
                }
                fit(row);
            }
            row.label.set_label(&shown);
        }
        for (tag, is_shown) in tags.into_iter().zip(shown_tags) {
            tag.set_visible(is_shown);
        }
        panel.root.set_size_request(width, -1);
        if let Some(clamp) = popover.child().and_downcast::<adw::Clamp>() {
            clamp.set_maximum_size(width);
            clamp.set_tightening_threshold(width);
        }
    }
}

fn query_copy_tooltip(button: &gtk::Button, _: i32, _: i32, _: bool, tooltip: &gtk::Tooltip) -> bool {
    let Some((_, panel)) = RowPanel::around(button) else { return false };
    let kind = panel.copies.iter().zip(COPY_KINDS).find(|(row, _)| row.button == *button).map(|(_, kind)| kind.name);
    let tip = panel.data.borrow().as_ref().zip(kind).map(|(data, kind)| data.copy_row(kind, None).tip);
    let text = label(&tip.unwrap_or_default(), None);
    text.set_wrap(true);
    text.set_max_width_chars(36);
    text.set_wrap_mode(pango::WrapMode::WordChar);
    tooltip.set_custom(Some(&text));
    true
}

fn write_open_rows(panel: &RowPanel, data: &PanelData, row: &Row) {
    let (open, cli, shown) = (&panel.open, &panel.cli, data.open_row(row));
    open.set_label(&shown.label);
    set_css_class(&open.button, "asb-panel-where", shown.has_where_look);
    open.button.set_sensitive(shown.is_sensitive);
    if let Some(main) = open.button.parent().and_downcast::<gtk::Box>() {
        let is_in_panel = cli.button.parent().is_some();
        if data.has_open_choice && !is_in_panel {
            main.insert_child_after(&cli.button, Some(&open.button));
        } else if !data.has_open_choice && is_in_panel {
            main.remove(&cli.button);
        }
    }
    cli.button.set_visible(data.has_open_choice);
    cli.button.set_sensitive(shown.is_sensitive);
    if let Some(icon) = open.image() {
        set_icon(icon, Some(shown.icon));
        set_css_class(icon, "asb-opencode", shown.icon == "asb-opencode-symbolic");
    }
    open.set_caption(&data.open_caption);
    describe(&open.button, Some(data.open_caption.as_str()).filter(|caption| !caption.is_empty()));
    for button in [&open.button, &cli.button] {
        write_off(button, data.state.is_pending, data.state.is_pending);
    }
}

/// A control that turned insensitive under the pointer made GTK pick a new pointer target in the board: the panel got a leave and closed. So a
/// row that does nothing stays sensitive. An unavailable row has the floor tone; a busy row keeps its half opacity.
fn write_off(button: &gtk::Button, is_off: bool, is_pending: bool) {
    set_css_class(button, "asb-action-pending", is_off);
    set_css_class(button, "asb-panel-off", is_off && !is_pending);
    button.update_state(&[State::Busy(is_pending), State::Disabled(is_off || !button.get_sensitive())]);
}

fn write_action_row(button: &PanelRow, data: &PanelData, slot: &'static str, first_slots: &[&str]) {
    let shown = data.action_row(slot, first_slots);
    button.button.set_visible(shown.is_visible);
    if let Some((text, icon)) = shown.label {
        button.set_label(text);
        if let Some(image) = button.image() {
            set_icon(image, Some(icon));
        }
    }
    if let Some(name) = shown.accessible_name {
        set_accessible_label(&button.button, name);
    }
    if let Some(caption) = &shown.caption {
        button.set_caption(caption);
    }
    button.button.set_tooltip_text(shown.tooltip);
    write_off(&button.button, shown.is_off, data.state.is_pending);
    describe(&button.button, shown.description.as_deref());
}
