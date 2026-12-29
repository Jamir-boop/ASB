//! The pages Sessions and Appearance of Preferences. The board makes them with its window and changes them; Preferences only shows them.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;

use super::window::SwitchboardWindow;
use crate::logic::cards::CARD_LIMITS;
use crate::logic::colors::THEME_KEYS;
use crate::logic::layout_file::BoardView;
use crate::logic::py;
use crate::ui::helpers::{label, native_colors, rgba, set_accessible_label};
use crate::ui::pets::{PetStage, PetTiles};

pub struct Pages {
    pub sessions: gtk::Box,
    pub appearance: gtk::Box,
    pub refresh_button: gtk::Button,
    pub card_limit_setting: gtk::DropDown,
    pub card_limit_error: gtk::Label,
    pub persistent_unread: gtk::CheckButton,
    /// The code sets the check, not the user.
    pub is_syncing_unread: Cell<bool>,
    /// The engine saves the choice.
    pub is_unread_loading: Cell<bool>,
    pub unread_setting_error: gtk::Label,
    pub quit_engine_button: gtk::Button,
    pub quit_engine_error: gtk::Label,
    pub view_filter: gtk::DropDown,
    pub background_counts_setting: adw::SwitchRow,
    pub sounds_setting: adw::SwitchRow,
    /// `None` when the pets file has an error that the baseline does not catch
    pub pet_tiles: Option<PetTiles>,
    pub pet_stage: Rc<PetStage>,
    pub width_control: gtk::SpinButton,
    pub layout_error: gtk::Label,
    pub theme_mode: gtk::DropDown,
    /// One picker for each of `THEME_KEYS`
    pub color_buttons: [gtk::ColorDialogButton; 5],
    /// The code sets the pickers, not the user.
    pub is_syncing_theme: Cell<bool>,
    pub theme_error: gtk::Label,
}

/// A name that takes the free width, and its control
fn setting_row(name: &str, spacing: i32, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
    let name = label(name, None);
    name.set_hexpand(true);
    row.append(&name);
    row.append(control);
    row
}

fn caption(text: &str) -> gtk::Label {
    let caption = label(text, Some("caption"));
    caption.set_wrap(true);
    caption
}

/// The place for an error below a setting
fn error_line(text: &str, max_width_chars: i32) -> gtk::Label {
    let line = label(text, Some("warning"));
    line.set_wrap(true);
    line.set_max_width_chars(max_width_chars);
    line
}

fn button(text: &str, clicked: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::with_label(text);
    button.connect_clicked(move |_| clicked());
    button
}

impl Pages {
    pub fn new(window: &SwitchboardWindow, refresh_button: &gtk::Button, layout_error: &str) -> Self {
        let on = |work: fn(&SwitchboardWindow)| window.call(work);
        let layout = window.state().layout.borrow().clone();
        let sessions = gtk::Box::new(gtk::Orientation::Vertical, 12);
        sessions.append(&label("Show sessions", Some("heading")));
        let card_limit_setting = gtk::DropDown::from_strings(&CARD_LIMITS.map(|(_, title)| title));
        set_accessible_label(&card_limit_setting, "Cards on the board");
        let limit = CARD_LIMITS.iter().position(|(limit, _)| *limit == layout.card_limit);
        card_limit_setting.set_selected(limit.unwrap_or_default() as u32);
        let changed = on(SwitchboardWindow::change_card_limit);
        card_limit_setting.connect_selected_notify(move |_| changed());
        sessions.append(&setting_row("Cards on the board", 12, &card_limit_setting));
        sessions.append(&caption(
            "The board shows the first cards in its order. A More card at the end shows the rest. \
             Search and filters look at all sessions.",
        ));
        let card_limit_error = error_line("", -1);
        sessions.append(&card_limit_error);
        sessions.append(&button("Find a session or folder", on(SwitchboardWindow::open_search_from_preferences)));
        let refresh_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        refresh_button.add_css_class("asb-toolbar-button");
        refresh_button.set_label("Refresh sessions");
        refresh_row.append(refresh_button);
        sessions.append(&refresh_row);
        sessions.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        sessions.append(&label("Unread", Some("heading")));
        let persistent_unread = gtk::CheckButton::builder().label("Persistent unread").active(true).build();
        let changed = on(SwitchboardWindow::change_unread_setting);
        persistent_unread.connect_toggled(move |_| changed());
        sessions.append(&persistent_unread);
        sessions.append(&caption("Use Mark read in the row panel to clear dots."));
        let unread_setting_error = error_line("", 32);
        sessions.append(&unread_setting_error);
        sessions.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let quit_engine_button = button("Quit ASB", on(SwitchboardWindow::quit_engine));
        quit_engine_button.set_halign(gtk::Align::Start);
        sessions.append(&quit_engine_button);
        sessions.append(&caption("Stops ASB and phone access. Closing the window keeps them running."));
        let quit_engine_error = error_line("", 32);
        sessions.append(&quit_engine_error);

        let appearance = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let view_filter = gtk::DropDown::from_strings(&["Compact", "Comfortable"]);
        view_filter.set_selected((layout.view == BoardView::Comfortable).into());
        set_accessible_label(&view_filter, "View");
        let changed = on(SwitchboardWindow::change_view);
        view_filter.connect_selected_notify(move |_| changed());
        appearance.append(&setting_row("View", 12, &view_filter));
        let card_options = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        card_options.add_css_class("boxed-list");
        let switch = |title: &str, subtitle: &str, is_active: bool, changed: Box<dyn Fn()>| {
            let row = adw::SwitchRow::builder().title(title).subtitle(subtitle).active(is_active).build();
            row.set_subtitle_lines(0);
            row.connect_active_notify(move |_| changed());
            card_options.append(&row);
            row
        };
        let background_counts_setting = switch(
            "Background counts",
            "Show the commands and subagents that a session runs in the background.",
            layout.background_counts,
            Box::new(on(SwitchboardWindow::change_background_counts)),
        );
        let sounds_setting = switch(
            "Sounds",
            "Play a sound on this PC when a session is done, needs input, or fails.",
            layout.sounds,
            Box::new(on(SwitchboardWindow::change_sounds)),
        );
        appearance.append(&card_options);
        appearance.append(&label("Pets", None));
        let pet_tiles = SwitchboardWindow::print_failure(PetTiles::new(window.owner()));
        if let Some(tiles) = &pet_tiles {
            appearance.append(tiles);
        }
        appearance.append(&caption("A pixel pet carries each message from card to card."));
        let pet_stage = PetStage::new(window.owner());
        appearance.append(pet_stage.widget());
        let width_control = gtk::SpinButton::with_range(160.0, 600.0, 10.0);
        width_control.set_numeric(true);
        width_control.set_width_chars(4);
        width_control.set_value(layout.column_width.into());
        set_accessible_label(&width_control, "Column width in pixels");
        width_control.set_tooltip_text(Some("Drag any column divider to change all columns. 160–600 px."));
        let changed = on(SwitchboardWindow::set_column_width);
        width_control.connect_value_changed(move |_| changed());
        appearance.append(&setting_row("Column width", 8, &width_control));
        appearance.append(&button("Reset width", on(SwitchboardWindow::reset_width)));
        let layout_error = error_line(layout_error, 32);
        appearance.append(&layout_error);
        appearance.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let theme_mode = gtk::DropDown::from_strings(&["GNOME colors", "Custom colors"]);
        set_accessible_label(&theme_mode, "Colors");
        appearance.append(&setting_row("Colors", 12, &theme_mode));
        let native = native_colors(window);
        let colors = [&native.background, &native.text, &native.accent, &native.muted, &native.divider];
        let color_buttons = std::array::from_fn(|index| {
            let (key, name) = (THEME_KEYS[index], py::capitalize(THEME_KEYS[index]));
            let dialog = gtk::ColorDialog::builder().title(format!("ASB {key} color")).with_alpha(false).build();
            let picker = gtk::ColorDialogButton::new(Some(dialog));
            for accessible in [Some(picker.clone().upcast::<gtk::Widget>()), picker.first_child()].into_iter().flatten()
            {
                set_accessible_label(&accessible, &format!("{name} color"));
            }
            picker.set_rgba(&rgba(colors[index]));
            let changed = on(SwitchboardWindow::theme_color_changed);
            picker.connect_rgba_notify(move |_| changed());
            appearance.append(&setting_row(&name, 12, &picker));
            picker
        });
        let theme_error = error_line("", 32);
        appearance.append(&theme_error);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        actions.append(&button("Apply theme", on(SwitchboardWindow::apply_theme)));
        actions.append(&button("Reset to GNOME", on(SwitchboardWindow::reset_theme)));
        appearance.append(&actions);
        appearance.append(&label("Colors apply only to ASB.", Some("caption")));
        Self {
            sessions,
            appearance,
            refresh_button: refresh_button.clone(),
            card_limit_setting,
            card_limit_error,
            persistent_unread,
            is_syncing_unread: Cell::default(),
            is_unread_loading: Cell::default(),
            unread_setting_error,
            quit_engine_button,
            quit_engine_error,
            view_filter,
            background_counts_setting,
            sounds_setting,
            pet_tiles,
            pet_stage,
            width_control,
            layout_error,
            theme_mode,
            color_buttons,
            is_syncing_theme: Cell::default(),
            theme_error,
        }
    }
}
