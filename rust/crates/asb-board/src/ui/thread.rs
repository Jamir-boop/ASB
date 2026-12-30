//! The line under the app icon of a card whose session works in multi-agent mode. A soft light goes down the line.

use std::cell::RefCell;
use std::time::Duration;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk};

use super::callback::{Source, guard};
use super::helpers::{faded, rgba, theme_color};
use super::host;
use super::strip::rect;
use crate::logic::cards::{THREAD_STEP_MS, thread_light};

/// The wait before the next look at a board that is not on the screen
const HIDDEN_WAIT_MS: u64 = 1000;

fn monotonic_ms() -> u64 {
    glib::monotonic_time() as u64 / 1000
}

glib::wrapper! {
    pub struct CardThread(ObjectSubclass<imp::CardThread>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct CardThread {
        /// The time until the next step
        pub timer: Source,
        pub motion_signal: RefCell<Option<(gtk::Settings, glib::SignalHandlerId)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CardThread {
        const NAME: &'static str = "AsbCardThread";
        type Type = super::CardThread;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for CardThread {}

    impl WidgetImpl for CardThread {
        fn map(&self) {
            self.parent_map();
            guard((), || self.obj().watch_motion());
            // GTK can keep the drawing from before the unmap, and then no draw starts the timer.
            self.obj().queue_draw();
        }

        fn unmap(&self) {
            guard((), || self.obj().stop());
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || self.obj().snapshot_line(snapshot));
        }
    }
}

impl Default for CardThread {
    fn default() -> Self {
        Self::new()
    }
}

impl CardThread {
    pub fn new() -> Self {
        let line: Self = glib::Object::builder()
            .property("can-target", false)
            .property("accessible-role", gtk::AccessibleRole::Presentation)
            .build();
        // The classes of the word Working, so the light has its color.
        line.add_css_class("asb-working");
        line.add_css_class("success");
        line
    }

    /// The light moves: the next step has its timer.
    pub fn is_moving(&self) -> bool {
        self.imp().timer.is_set()
    }

    fn watch_motion(&self) {
        let (settings, line) = (self.settings(), self.downgrade());
        let signal = settings.connect_gtk_enable_animations_notify(move |_| {
            if let Some(line) = line.upgrade() {
                guard((), || {
                    line.imp().timer.stop();
                    line.queue_draw();
                });
            }
        });
        self.imp().motion_signal.replace(Some((settings, signal)));
    }

    fn stop(&self) {
        self.imp().timer.stop();
        if let Some((settings, signal)) = self.imp().motion_signal.take() {
            settings.disconnect(signal);
        }
    }

    fn snapshot_line(&self, snapshot: &gtk::Snapshot) {
        let (color, height) = (self.color(), f64::from(self.height()));
        let line = rect(0.0, 0.0, f64::from(self.width()), height);
        if !self.settings().is_gtk_enable_animations() {
            snapshot.append_color(&faded(&color, 0.5), &line);
            return;
        }
        let caption = match host::of(self).and_then(|host| host.hover_colors()) {
            Some(colors) => rgba(&colors.muted),
            None => faded(&theme_color(self, "window_fg_color").unwrap_or(color), 0.55),
        };
        snapshot.append_color(&faded(&caption, 0.3), &line);
        let now = monotonic_ms();
        let [top, bottom] = thread_light(now / THREAD_STEP_MS, height).map(|y| graphene::Point::new(0.0, y as f32));
        let stops = [(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)];
        let stops = stops.map(|(place, alpha)| gsk::ColorStop::new(place, faded(&color, alpha)));
        snapshot.append_linear_gradient(&line, &top, &bottom, &stops);
        // Only a draw starts the timer, so a line outside the view stops by itself.
        if !self.is_moving() {
            // All lines step at the same time and share one frame.
            self.wait(THREAD_STEP_MS - now % THREAD_STEP_MS);
        }
    }

    fn wait(&self, milliseconds: u64) {
        let line = self.downgrade();
        self.imp().timer.set(glib::timeout_add_local_once(Duration::from_millis(milliseconds), move || {
            if let Some(line) = line.upgrade() {
                guard((), || line.next_step());
            }
        }));
    }

    fn next_step(&self) {
        self.imp().timer.end();
        if host::of(self).is_some_and(|host| host.is_board_shown()) {
            self.queue_draw();
        } else {
            self.wait(HIDDEN_WAIT_MS);
        }
    }
}
