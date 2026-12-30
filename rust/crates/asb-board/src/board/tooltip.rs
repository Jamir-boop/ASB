//! The tooltip of a card.

use gtk::pango;
use gtk::prelude::*;
use serde_json::Value;

use super::window::SwitchboardWindow;
use crate::logic::cards::times::now_ms;
use crate::logic::cards::{MORE_ID, RowMark, TOOLTIP_WIDTH, provider_icon};
use crate::logic::layout_file::BoardLayout;
use crate::logic::phone_text::home_folder;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::logic::tooltip::{TooltipModel, tooltip_model, tooltip_note_text, tooltip_path_text};
use crate::logic::zoom::zoomed;
use crate::ui::helpers::{c_text, label};
use crate::ui::host::{Card, TooltipKey};
use crate::ui::icons::set_icon;
use crate::ui::labels::SentenceLabel;
use crate::ui::marker::SourceMarker;

/// A label that wraps with no hyphens
fn text(value: &str, css_class: Option<&str>) -> gtk::Label {
    let text = label(value, css_class);
    wrap(&text);
    text
}

/// A label whose lines break at the sentences when each of them fits on one line
fn sentences(value: &str) -> SentenceLabel {
    let text = SentenceLabel::new(value);
    text.set_no_hyphens(true);
    text.set_fit_sentences(true);
    wrap(text.upcast_ref());
    text
}

fn wrap(text: &gtk::Label) {
    text.set_hexpand(true);
    text.set_wrap(true);
    text.set_wrap_mode(pango::WrapMode::WordChar);
    end_hyphens(text);
}

fn end_hyphens(text: &gtk::Label) {
    let attributes = pango::AttrList::new();
    attributes.insert(pango::AttrInt::new_insert_hyphens(false));
    text.set_attributes(Some(&attributes));
}

/// A muted text
fn muted(value: &str, css_class: Option<&str>) -> gtk::Label {
    let text = text(value, css_class);
    text.add_css_class("asb-tooltip-muted");
    text
}

fn column(spacing: i32, indent: i32) -> gtk::Box {
    gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(spacing).margin_start(indent).build()
}

/// The flags that go below the path with no divider
const PLAIN_FLAGS: [&str; 3] =
    ["Opens in the OpenCode app.", "Open in Rune now.", "Opens in the OpenCode app. Can open on the CLI."];

/// Puts an item of `size` px in the middle of a line: the space above it
fn space_above(line_height: i32, size: i32) -> i32 {
    py::round_half_even(f64::from(line_height - size) / 2.0).max(0) as i32
}

impl SwitchboardWindow {
    /// GTK asks for the tooltip of a card. `false`: it shows none.
    pub(super) fn query_row_tooltip(&self, widget: &gtk::Widget, tooltip: &gtk::Tooltip) -> bool {
        let state = self.state();
        let Some(card) = Card::of(widget).filter(|_| !state.is_closed.get()) else { return false };
        let row = card.row.borrow().clone();
        if row.text("id") == MORE_ID {
            let number = |key: &str| row.get(key).map_or("".into(), py::str_of);
            let (more, limit) = (number("asbMore"), number("asbLimit"));
            let text = format!("{more} more sessions after the first {limit}. Click to show all cards.");
            tooltip.set_text(Some(c_text(&text)));
            return true;
        }
        let BoardLayout { background_counts, zoom, .. } = *state.layout.borrow();
        let error = state.actions.errors.borrow().get(row.text("id")).cloned().unwrap_or_default();
        let is_drawer_view = state.filters.filter.borrow().drawer_only;
        let model = tooltip_model(&row, now_ms(), &home_folder(), &error, is_drawer_view, background_counts);
        let key = TooltipKey {
            model,
            has_custom_colors: self.hover_colors().is_some(),
            provider: row.get("provider").cloned(),
            is_pending: row.truthy("pending"),
            zoom,
        };
        let known = card.tooltip.borrow().clone().filter(|_| card.tooltip_key.borrow().as_ref() == Some(&key));
        let content = known.unwrap_or_else(|| {
            let content = self.tooltip_content(&row, &key.model);
            card.tooltip.replace(Some(content.clone()));
            card.tooltip_key.replace(Some(key));
            content
        });
        tooltip.set_custom(Some(&content));
        true
    }

    /// Pixel height of one line at px scaled by the active text scale and board zoom.
    pub(crate) fn tooltip_line_height(&self, px: i32) -> i32 {
        let layout = self.create_pango_layout(Some("Ag"));
        let mut font = self.pango_context().font_description().unwrap_or_default();
        let zoom = f64::from(self.state().board_zoom());
        let size = f64::from(px) * self.state().geometry.text_scale.get() * zoom / 100.0;
        font.set_absolute_size(size * f64::from(pango::SCALE));
        layout.set_font_description(Some(&font));
        layout.pixel_size().1
    }

    /// A line with the mark of the session, or with "!" for an error
    fn indicator_line(&self, mark: RowMark, value: &str) -> gtk::Box {
        let zoom = self.state().board_zoom();
        let line = gtk::Box::new(gtk::Orientation::Horizontal, zoomed(7.0, zoom));
        let (size, class, letter) = match mark {
            RowMark::Question => (zoomed(16.0, zoom), "asb-question", Some("?")),
            RowMark::Alert => (zoomed(16.0, zoom), "asb-alert", Some("!")),
            RowMark::Discard => (zoomed(6.0, zoom) + 2 * zoomed(2.0, zoom), "asb-discard", None),
            RowMark::Stop => (zoomed(7.0, zoom), "asb-stop", None),
            RowMark::Dot => (zoomed(7.0, zoom), "", None),
        };
        let top = space_above(self.tooltip_line_height(12), size);
        let dot = gtk::Box::builder().valign(gtk::Align::Start).homogeneous(true).margin_top(top).build();
        dot.add_css_class("asb-dot");
        if !class.is_empty() {
            dot.add_css_class(class);
        }
        if let Some(letter) = letter {
            let glyph = label(letter, None);
            glyph.set_xalign(0.5);
            dot.append(&glyph);
        }
        line.append(&dot);
        line.append(&sentences(&tooltip_note_text(value)));
        line
    }

    pub fn tooltip_content(&self, row: &Row, model: &TooltipModel) -> gtk::Widget {
        let zoom = self.state().board_zoom();
        let size = |px: i32| zoomed(px.into(), zoom);
        let (width, gap, icon_size) = (size(TOOLTIP_WIDTH), size(7), size(14));
        let indent = icon_size + gap;
        let root = column(size(6), 0);
        root.set_size_request(width, -1);
        let clamp = adw::Clamp::builder().maximum_size(width).tightening_threshold(width).child(&root).build();
        clamp.add_css_class("asb-tooltip");
        if self.hover_colors().is_some() {
            clamp.add_css_class("asb-custom");
        }
        // 1. Provider mark + title (mark aligned to the first line of the title).
        let header = gtk::Box::new(gtk::Orientation::Horizontal, gap);
        let mark = self.zoom_icon(gtk::Image::builder().valign(gtk::Align::Start).build(), 14);
        mark.set_margin_top(space_above(self.tooltip_line_height(13), icon_size));
        let icon = provider_icon(row.text("provider"));
        set_icon(&mark, Some(icon));
        mark.add_css_class("asb-provider");
        if icon == "asb-opencode-symbolic" {
            mark.add_css_class("asb-opencode");
        }
        header.append(&mark);
        header.append(&text(&model.title, Some("asb-tooltip-title")));
        root.append(&header);
        root.append(&self.tooltip_status(model, indent));
        self.add_tooltip_path(&root, model, indent);
        clamp.upcast()
    }

    /// 2. Status group: footer row + indicator note, background line, limit line, and open error line (3 px inner spacing).
    fn tooltip_status(&self, model: &TooltipModel, indent: i32) -> gtk::Box {
        let zoom = self.state().board_zoom();
        let size = |px: f64| zoomed(px, zoom);
        let status = column(size(3.0), indent);
        let footer = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(false)
            .min_children_per_line(1)
            .max_children_per_line(2)
            .column_spacing(size(10.0) as u32)
            .row_spacing(size(2.0) as u32)
            .build();
        footer.add_css_class("asb-tooltip-footer");
        let state_box = gtk::Box::builder().spacing(0).hexpand(true).build();
        let (word, age) = match model.state_text.split_once(" · ") {
            Some((word, age)) => (word, Some(age)),
            None => (model.state_text.as_str(), None),
        };
        let word = label(word, Some("asb-state"));
        word.set_hexpand(false);
        word.set_wrap(false);
        end_hyphens(&word);
        word.add_css_class(&format!("asb-{}", model.state));
        word.add_css_class("asb-tooltip-state-word");
        state_box.append(&word);
        if let Some(age) = age {
            let age = text(&format!(" · {age}"), Some("asb-tooltip-muted"));
            age.add_css_class("asb-tooltip-state-age");
            state_box.append(&age);
        }
        footer.append(&state_box);
        let app = gtk::Box::builder().spacing(size(5.0)).halign(gtk::Align::End).build();
        if let Some(color) = &model.app_color {
            app.append(&SourceMarker::new(self.owner(), &Value::from(color.as_str())));
        }
        let name = text(&model.app, Some("asb-tooltip-muted"));
        name.set_xalign(1.0);
        app.append(&name);
        footer.append(&app);
        status.append(&footer);
        if let Some(mark) = model.indicator.filter(|_| !model.note.is_empty()) {
            status.append(&self.indicator_line(mark, &model.note));
        }
        if !model.background.is_empty() {
            status.append(&text(&model.background, Some("asb-tooltip-muted")));
        }
        if !model.mode.is_empty() {
            status.append(&text(&model.mode, Some("asb-tooltip-muted")));
        }
        if !model.limit.is_empty() {
            status.append(&sentences(&tooltip_note_text(&model.limit)));
        }
        if !model.error.is_empty() {
            status.append(&self.indicator_line(RowMark::Alert, &model.error));
        }
        status
    }

    /// 3. Folder path (muted, in the text column, no mark of its own; breaks after '/' without splitting inside names).
    /// 4. Divider (margin 0; root 6 px spacing on each side) + trailing plain note / flags.
    fn add_tooltip_path(&self, root: &gtk::Box, model: &TooltipModel, indent: i32) {
        let zoom = self.state().board_zoom();
        let path = muted(&tooltip_path_text(&model.path), Some("asb-tooltip-path"));
        let note = if model.indicator.is_none() { model.note.as_str() } else { "" };
        let flags = model.flags.as_str();
        let hint = if !note.is_empty() && flags.is_empty() {
            Some((note, "asb-tooltip-muted"))
        } else if note.is_empty() && PLAIN_FLAGS.contains(&flags) {
            Some((flags, "asb-tooltip-flags"))
        } else {
            None
        };
        if let Some((hint, class)) = hint {
            let group = column(zoomed(8.0, zoom), indent);
            group.append(&path);
            group.append(&muted(&tooltip_note_text(hint), Some(class)));
            root.append(&group);
            return;
        }
        path.set_margin_start(indent);
        root.append(&path);
        if note.is_empty() && flags.is_empty() {
            return;
        }
        root.append(&gtk::Separator::builder().orientation(gtk::Orientation::Horizontal).margin_start(indent).build());
        let trailing = column(zoomed(4.0, zoom), indent);
        if !note.is_empty() {
            trailing.append(&muted(&tooltip_note_text(note), None));
        }
        if !flags.is_empty() {
            trailing.append(&muted(flags, Some("asb-tooltip-flags")));
        }
        root.append(&trailing);
    }
}
