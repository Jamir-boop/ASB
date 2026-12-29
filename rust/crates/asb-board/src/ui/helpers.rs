//! Small pieces of the windows: keys, labels, and colors.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib};

use super::callback::guard;
use crate::logic::colors::{ThemeColors, contrast};
use crate::logic::py;

/// Ctrl, Alt, Super, or Meta with a key turns off the plain keys of a widget.
pub const SHORTCUT_MASK: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK
    .union(gdk::ModifierType::ALT_MASK)
    .union(gdk::ModifierType::SUPER_MASK)
    .union(gdk::ModifierType::META_MASK);
/// The card keys take Alt alone: Ctrl, Shift, Super, or Meta with them keeps the native key handling.
pub const CARD_KEY_MASK: gdk::ModifierType = SHORTCUT_MASK.union(gdk::ModifierType::SHIFT_MASK);
pub const CARD_KEY_ALT: gdk::ModifierType = gdk::ModifierType::ALT_MASK;
pub const CARD_KEY_SLOTS: [(gdk::Key, &str); 6] = [
    (gdk::Key::r, "read"),
    (gdk::Key::d, "drawer"),
    (gdk::Key::m, "mute"),
    (gdk::Key::p, "pin"),
    (gdk::Key::c, "copy"),
    (gdk::Key::w, "discard"),
];

/// The text as GTK takes it: up to a NUL character. Give each text of a session or another program through this function, because the
/// crate panics in a debug build for a NUL.
pub fn c_text(text: &str) -> &str {
    text.split('\0').next().unwrap_or_default()
}

pub fn label(text: &str, css_class: Option<&str>) -> gtk::Label {
    let label = gtk::Label::builder().label(c_text(text)).xalign(0.0).build();
    if let Some(css_class) = css_class {
        label.add_css_class(css_class);
    }
    label
}

/// Adds or removes a class.
pub fn set_css_class(widget: &impl IsA<gtk::Widget>, class: &str, is_on: bool) {
    if is_on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

/// Set the label of a row panel action row; the label is its accessible name.
pub fn set_panel_label(button: &gtk::Button, label: &gtk::Label, text: &str) {
    label.set_label(c_text(text));
    set_accessible_label(button, text);
}

pub fn set_accessible_label(widget: &impl IsA<gtk::Accessible>, text: &str) {
    widget.update_property(&[gtk::accessible::Property::Label(c_text(text))]);
}

/// A failure shows no message.
pub fn open_uri(parent: &impl IsA<gtk::Window>, url: &str) {
    gtk::UriLauncher::new(c_text(url)).launch(Some(parent), gtk::gio::Cancellable::NONE, |_| {});
}

/// The color of a CSS text. A text that is not a color gives a transparent one.
pub fn rgba(value: &str) -> gdk::RGBA {
    gdk::RGBA::parse(c_text(value)).unwrap_or(gdk::RGBA::TRANSPARENT)
}

pub fn hex_color(color: &gdk::RGBA) -> String {
    let channels = [color.red(), color.green(), color.blue()];
    channels.into_iter().fold("#".into(), |text, channel| {
        let channel = py::round_half_even(f64::from(channel) * 255.0).clamp(0, 255);
        format!("{text}{channel:02x}")
    })
}

/// The color with its alpha times `factor`
pub fn faded(color: &gdk::RGBA, factor: f64) -> gdk::RGBA {
    color.with_alpha((f64::from(color.alpha()) * factor) as f32)
}

/// A named color of the GTK theme
pub fn theme_color(widget: &impl IsA<gtk::Widget>, name: &str) -> Option<gdk::RGBA> {
    // GTK has no other call for this.
    #[allow(deprecated)]
    widget.style_context().lookup_color(name)
}

/// The colors that the widget has from the GTK theme. Muted and divider are mixes of the text into the background.
pub fn native_colors(widget: &impl IsA<gtk::Widget>) -> ThemeColors {
    let color = |name| hex_color(&theme_color(widget, name).unwrap_or_else(|| widget.color()));
    let (background, text) = (color("window_bg_color"), color("window_fg_color"));
    let mut accent = color("accent_color");
    // GNOME colors seed the editor. Custom text must pass the same contrast check.
    if contrast(&accent, &background) < 4.5 {
        accent.clone_from(&text);
    }
    let (front, back) = (rgba(&text), rgba(&background));
    let mix = |fraction: f64| {
        let channel = |front: f32, back: f32| (f64::from(front) * fraction + f64::from(back) * (1.0 - fraction)) as f32;
        let (red, green) = (channel(front.red(), back.red()), channel(front.green(), back.green()));
        hex_color(&gdk::RGBA::new(red, green, channel(front.blue(), back.blue()), 1.0))
    };
    let (muted, divider) = (mix(0.72), mix(0.3));
    ThemeColors { background, text, accent, muted, divider }
}

pub fn remove_children(parent: &gtk::Box) {
    while let Some(child) = parent.first_child() {
        parent.remove(&child);
    }
}

/// The button that copies the prompt for an AI account with waiting messages.
pub fn copy_prompt_button() -> gtk::Button {
    let button = gtk::Button::builder().valign(gtk::Align::Center).build();
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&gtk::Image::builder().icon_name("edit-copy-symbolic").pixel_size(14).build());
    let caption = label("Copy prompt", None);
    content.append(&caption);
    button.set_child(Some(&content));
    button.add_css_class("asb-copy-prompt");
    let timer = Rc::new(RefCell::new(None::<glib::SourceId>));
    button.connect_clicked(move |button| {
        guard((), || {
            button.clipboard().set_text("Check your ASB inbox.");
            caption.set_label("Copied");
            button.add_css_class("asb-inbox-gold");
            if let Some(timer) = timer.take() {
                timer.remove();
            }
            let (weak_button, weak_caption, ended) = (button.downgrade(), caption.downgrade(), timer.clone());
            let reset = glib::timeout_add_local_once(Duration::from_secs(2), move || {
                ended.take();
                if let (Some(button), Some(caption)) = (weak_button.upgrade(), weak_caption.upgrade()) {
                    caption.set_label("Copy prompt");
                    button.remove_css_class("asb-inbox-gold");
                }
            });
            timer.replace(Some(reset));
        });
    });
    button
}
