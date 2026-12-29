//! Widgets of the Usage window (and `UsageBar` for Messages): linked box, bars, facts, key lines, rows, ring, and time chart.

pub mod chart;
pub mod parts;
pub mod round;
pub mod tables;
pub mod window;

use std::rc::Rc;

use gtk::prelude::*;

use crate::activity::shapes::no_hyphens;
use crate::activity::window::ActivityWindow;
use crate::logic::activity_text::{ACTIVITY_APP_ICONS, ActivityPalette, activity_palette};
use crate::logic::colors::ThemeColors;
use crate::logic::messages::window::px;
use crate::logic::phone_text::table_text;
use crate::logic::usage::window::MachineDot;
use crate::ui::helpers::c_text;
use crate::ui::icons::set_icon;

/// Fallback palette before `set_palette` runs (never used once a window attaches its palette).
pub(crate) fn default_palette() -> Rc<ActivityPalette> {
    Rc::new(activity_palette(&ThemeColors {
        background: "#242424".into(),
        text: "#ffffff".into(),
        accent: "#3584e4".into(),
        muted: "#9a9996".into(),
        divider: "#383838".into(),
    }))
}

fn text(value: &str, classes: &[&str], xalign: f32) -> gtk::Label {
    let label = gtk::Label::builder().label(c_text(value)).xalign(xalign).build();
    style_text(label, classes)
}

/// A text that a screen reader does not get
fn silent_text(value: &str, classes: &[&str], xalign: f32) -> gtk::Label {
    let role = gtk::AccessibleRole::Presentation;
    let label = gtk::Label::builder().label(c_text(value)).xalign(xalign).accessible_role(role).build();
    style_text(label, classes)
}

fn style_text(label: gtk::Label, classes: &[&str]) -> gtk::Label {
    label.set_attributes(Some(&no_hyphens(None)));
    classes.iter().for_each(|class| label.add_css_class(class));
    label
}

fn section_heading(text: &str) -> gtk::Label {
    let heading = gtk::Label::builder().label(text).xalign(0.0).margin_bottom(12).build();
    heading.add_css_class("asb-usage-heading");
    heading
}

/// The machine dot at the text scale
fn machine_dot(machine: &MachineDot, scale: f64) -> gtk::Box {
    let dot = ActivityWindow::hue_dot(machine.hue, machine.is_offline);
    dot.set_size_request(px(scale, 7), px(scale, 7));
    dot
}

fn app_mark(app: &str, size: i32) -> gtk::Image {
    let image = gtk::Image::builder().pixel_size(size).valign(gtk::Align::Center).build();
    set_icon(&image, table_text(&ACTIVITY_APP_ICONS, app));
    image
}
