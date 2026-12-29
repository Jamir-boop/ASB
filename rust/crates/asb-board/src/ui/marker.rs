//! The color dot of an app profile.

use std::cell::{OnceCell, RefCell};

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use serde_json::Value;

use super::host::Owner;
use crate::logic::colors::{display_source_color, validate_source_color};

glib::wrapper! {
    pub struct SourceMarker(ObjectSubclass<imp::SourceMarker>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct SourceMarker {
        pub owner: OnceCell<Owner>,
        pub color_class: RefCell<String>,
        pub configured_color: RefCell<String>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SourceMarker {
        const NAME: &'static str = "AsbSourceMarker";
        type Type = super::SourceMarker;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for SourceMarker {}
    impl WidgetImpl for SourceMarker {}
    impl BoxImpl for SourceMarker {}
}

impl SourceMarker {
    /// `color` is a value of the profile, which can be of any type.
    pub fn new(owner: Owner, color: &Value) -> Self {
        let marker: Self = glib::Object::builder()
            .property("halign", gtk::Align::Start)
            .property("valign", gtk::Align::End)
            .property("can-target", false)
            .build();
        let _ = marker.imp().owner.set(owner);
        marker.add_css_class("asb-source-badge");
        marker.set_color(color);
        marker
    }

    /// The valid color of the profile, or an empty text
    pub fn configured_color(&self) -> String {
        self.imp().configured_color.borrow().clone()
    }

    pub fn set_color(&self, color: &Value) {
        let configured = validate_source_color(color).unwrap_or_default();
        self.imp().configured_color.replace(configured.clone());
        let name =
            self.imp().owner.get().and_then(Owner::upgrade).filter(|_| !configured.is_empty()).and_then(|owner| {
                let surfaces = owner.profile_surfaces();
                let shown = display_source_color(&configured, &surfaces.each_ref().map(String::as_str))?;
                Some(owner.badge_class(&shown))
            });
        self.set_visible(name.is_some());
        let name = name.unwrap_or_default();
        let old = self.imp().color_class.replace(name.clone());
        if name != old {
            if !old.is_empty() {
                self.remove_css_class(&old);
            }
            if !name.is_empty() {
                self.add_css_class(&name);
            }
        }
    }
}
