//! The colors of the board: its CSS, the badge colors, the colors that the phone gets, and the theme pickers of Preferences.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib, pango};
use serde_json::Value;

use super::events::PRIORITY;
use super::state::PaletteShare;
use super::window::SwitchboardWindow;
use crate::logic::board_css::{BoardColors, BoardCss, badge_class_name, badge_css};
use crate::logic::cards::source_marker_color;
use crate::logic::colors::{Palette as SentPalette, ThemeColors, palette_payload, validate_theme};
use crate::logic::layout_file::write_theme;
use crate::logic::py::format_general;
use crate::net::request::{Method, Reply, RequestError};
use crate::ui::callback::print_error;
use crate::ui::helpers::{hex_color, native_colors, rgba, theme_color};
use crate::ui::host::Card;
use crate::ui::requests::request_async;

/// The colors that the board shows
#[derive(Debug, Default)]
pub struct Palette {
    /// The custom colors, or `None` for the GNOME colors
    pub hover_colors: RefCell<Option<Rc<ThemeColors>>>,
    pub share: PaletteShare,
    /// The background and the hover color of a card
    pub profile_surfaces: RefCell<[String; 2]>,
    pub chat_code_backgrounds: RefCell<[String; 2]>,
    /// Each class name with its color, in the order of the first use
    pub badge_colors: RefCell<Vec<(String, String)>>,
    /// The caption size of the CSS that is loaded now
    pub caption_size: Cell<Option<f64>>,
    pub caption_rule: RefCell<String>,
}

/// The CSS of the window
pub struct Style {
    css: gtk::CssProvider,
    /// One provider for all profile badges: a provider per badge made each new card slow.
    badge_css: gtk::CssProvider,
    caption_css: gtk::CssProvider,
    /// The hidden label with the caption size of the theme
    pub caption_probe: gtk::Label,
    pub content_overlay: gtk::Overlay,
}

impl Style {
    pub fn new(display: &gdk::Display) -> Self {
        let provider = |priority| {
            let provider = gtk::CssProvider::new();
            gtk::style_context_add_provider_for_display(
                display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_USER + priority,
            );
            provider
        };
        let caption_probe = gtk::Label::builder().accessible_role(gtk::AccessibleRole::Presentation).build();
        caption_probe.add_css_class("caption");
        let (css, badge_css, caption_css) = (provider(1), provider(2), provider(1));
        Self { css, badge_css, caption_css, caption_probe, content_overlay: gtk::Overlay::new() }
    }

    pub fn remove_providers(&self, display: &gdk::Display) {
        for provider in [&self.css, &self.badge_css, &self.caption_css] {
            gtk::style_context_remove_provider_for_display(display, provider);
        }
    }

    /// The CSS that is loaded now: the main text, and the one of the badges
    pub fn css_texts(&self) -> [glib::GString; 2] {
        [self.css.to_str(), self.badge_css.to_str()]
    }
}

impl SwitchboardWindow {
    /// The GNOME popover surface and text of the row panel; the window colors where the theme has none.
    fn popover_colors(&self, native: &ThemeColors) -> [String; 2] {
        [("popover_bg_color", &native.background), ("popover_fg_color", &native.text)]
            .map(|(name, fallback)| theme_color(self, name).map_or_else(|| fallback.clone(), |color| hex_color(&color)))
    }

    /// The theme caption size in px at zoom 100, in the card text size (a relative theme size such as Adwaita's 82% follows the card text).
    pub fn caption_px(&self) -> Option<f64> {
        let (style, scale) = (self.style(), self.state().geometry.text_scale.get());
        let rule = format!(".asb-caption-probe {{ font-size: {}px; }}", format_general(13.0 * scale));
        if self.state().palette.caption_rule.replace(rule.clone()) != rule {
            style.caption_css.load_from_string(&rule);
        }
        // A new Pango context reads the current style; GTK gives an absolute size, and a size in points uses the screen resolution.
        let font = style.caption_probe.create_pango_context().font_description()?;
        let size = f64::from(font.size()) / f64::from(pango::SCALE);
        Some(if font.is_size_absolute() { size } else { size * 96.0 * scale / 72.0 })
    }

    /// Shows the custom colors, or the GNOME colors. `false` when the Messages or the Usage window could not draw them: the callback of the caller
    /// then ends, as with the error of 1.26.0.
    #[must_use]
    pub fn set_palette(&self, colors: Option<Rc<ThemeColors>>) -> bool {
        let (state, style) = (self.state(), self.style());
        // The card captions get the theme caption size in px, so the zoom scales it also when a theme sets it in points.
        state.palette.caption_size.set(self.caption_px());
        let (native, popover);
        let board_colors = match &colors {
            Some(colors) => {
                self.add_css_class("asb-custom");
                BoardColors::Custom(colors)
            }
            None => {
                self.remove_css_class("asb-custom");
                native = native_colors(self);
                popover = self.popover_colors(&native);
                BoardColors::Gnome { colors: &native, popover: &popover }
            }
        };
        let css = BoardCss {
            colors: board_colors,
            text_scale: state.geometry.text_scale.get(),
            zoom: state.board_zoom(),
            card_heights: state.geometry.card_heights.get(),
            pocket_bottom: state.geometry.pocket_bottom.get(),
            caption_px: state.palette.caption_size.get(),
        };
        let board_style = css.style();
        state.palette.profile_surfaces.replace(board_style.profile_surfaces);
        let code_backgrounds = board_style.chat_code_backgrounds;
        if state.palette.chat_code_backgrounds.replace(code_backgrounds.clone()) != code_backgrounds {
            let chat = state.chat.borrow().clone();
            if let Some(chat) = chat {
                chat.restyle();
            }
        }
        state.palette.badge_colors.borrow_mut().clear();
        style.badge_css.load_from_string("");
        style.css.load_from_string(&board_style.css);
        state.palette.hover_colors.replace(colors.clone());
        let cards: Vec<_> = state.cards.row_cache.borrow().values().filter_map(Card::of).collect();
        for card in cards {
            card.tooltip.take();
            let badge = card.parts.borrow().badge.clone();
            if let Some(badge) = badge {
                badge.set_color(&source_marker_color(&card.row.borrow()).map_or(Value::Null, Value::from));
            }
        }
        // badge_css was rebuilt empty: repaint the chip dots so their color rules return.
        self.repaint_chip_dots();
        // The Filters popover makes its rows again at the next open, so their dots get rules.
        state.filters.popover_model.take();
        if let Some(preferences) = self.preferences() {
            preferences.set_custom(colors.is_some());
        }
        // The theme reaches the Messages and Usage windows too.
        self.fixed().activity.set_palette(colors.as_deref())
    }

    /// The style class of a profile badge color; the rules of all badge colors are in one provider.
    pub fn badge_class(&self, displayed: &str) -> String {
        let (palette, name) = (&self.state().palette, badge_class_name(displayed));
        if !palette.badge_colors.borrow().iter().any(|(known, _)| *known == name) {
            palette.badge_colors.borrow_mut().push((name.clone(), displayed.into()));
            let css = badge_css(&palette.badge_colors.borrow(), &palette.profile_surfaces.borrow());
            self.style().badge_css.load_from_string(&css);
        }
        name
    }

    /// With GNOME colors, the Messages and Usage windows wrote the old accent into their CSS: give them the new one.
    pub fn follow_system_style(&self) {
        if !self.state().is_closed.get() && self.hover_colors().is_none() && !self.set_palette(None) {
            return;
        }
        self.publish_palette();
    }

    /// Gives the colors to the engine for the phone, when it does not have them. `false` when the system gives no thread, as for `request`.
    pub fn publish_palette(&self) -> bool {
        if self.state().is_closed.get() {
            return true;
        }
        let wanted = match self.hover_colors() {
            Some(colors) => palette_payload(&SentPalette::Custom(&colors)),
            None => {
                let [success, warning] = ["success_color", "warning_color"]
                    .map(|name| theme_color(self, name).map(|color| hex_color(&color)));
                palette_payload(&SentPalette::Gnome {
                    colors: &native_colors(self),
                    success: success.as_deref(),
                    warning: warning.as_deref(),
                })
            }
        };
        let Some(sent) = self.state().palette.share.begin(wanted) else { return true };
        let (base, body, window) = (self.state().base.borrow().clone(), Some(sent.clone()), self.downgrade());
        // Not `request`: the line of an error also comes when the window is gone.
        let done = move |reply: Result<Reply, RequestError>, _| {
            let error = reply.err();
            if let Some(error) = &error {
                // The next palette apply tries again.
                print_error(format!("ASB cannot share its palette with the phone: {}", error.text));
            }
            if let Some(window) = window.upgrade()
                && window.state().palette.share.end(sent, error.is_some())
            {
                window.publish_palette();
            }
        };
        Self::print_failure(request_async(base, "/api/palette".into(), Method::POST, body, None, PRIORITY, done))
            .is_some()
    }

    pub fn set_theme_pickers(&self, colors: &ThemeColors) {
        let pages = self.pages();
        pages.is_syncing_theme.set(true);
        let colors = [&colors.background, &colors.text, &colors.accent, &colors.muted, &colors.divider];
        for (picker, color) in pages.color_buttons.iter().zip(colors) {
            picker.set_rgba(&rgba(color));
        }
        pages.is_syncing_theme.set(false);
    }

    /// The user chose a color.
    pub fn theme_color_changed(&self) {
        let pages = self.pages();
        if !pages.is_syncing_theme.get() {
            pages.theme_mode.set_selected(1);
            pages.theme_error.remove_css_class("warning");
            pages.theme_error.set_label("Colors changed. Select Apply theme to save.");
        }
    }

    fn chosen_colors(&self) -> ThemeColors {
        let [background, text, accent, muted, divider] =
            self.pages().color_buttons.each_ref().map(|picker| hex_color(&picker.rgba()));
        ThemeColors { background, text, accent, muted, divider }
    }

    pub fn apply_theme(&self) {
        let pages = self.pages();
        let colors = match pages.theme_mode.selected() {
            0 => Ok(None),
            _ => validate_theme(&self.chosen_colors().to_map().into()).map(Some),
        };
        let saved = colors.and_then(|colors| {
            let written = write_theme(&self.fixed().theme_path, colors.as_ref());
            written.map(|()| colors.map(Rc::new)).map_err(|error| error.to_string())
        });
        match saved {
            Ok(colors) => {
                let is_custom = colors.is_some();
                if !self.set_palette(colors) || !self.publish_palette() {
                    return;
                }
                pages.theme_error.remove_css_class("warning");
                pages.theme_error.set_label(if is_custom { "Custom theme saved." } else { "GNOME colors applied." });
            }
            Err(error) => {
                pages.theme_error.add_css_class("warning");
                pages.theme_error.set_label(&error);
            }
        }
    }

    pub fn reset_theme(&self) {
        let pages = self.pages();
        if write_theme(&self.fixed().theme_path, None).is_err() {
            pages.theme_error.add_css_class("warning");
            pages.theme_error.set_label("Cannot reset the ASB theme. Check its config folder.");
            return;
        }
        if !self.set_palette(None) || !self.publish_palette() {
            return;
        }
        pages.theme_mode.set_selected(0);
        self.set_theme_pickers(&native_colors(self));
        pages.theme_error.remove_css_class("warning");
        pages.theme_error.set_label("Reset to GNOME colors.");
    }
}
