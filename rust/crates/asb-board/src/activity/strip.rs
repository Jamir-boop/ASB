//! The messages over time, and the bar with the share of each status.

use std::cell::{OnceCell, RefCell};
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};

use super::shapes::{
    activity_layout, alpha_color, circle_path, snapshot_circle, snapshot_layout, snapshot_stroke, usage_rect,
};
use super::window::EscapeCursor;
use crate::logic::activity_text::ActivityPalette;
use crate::logic::curve::smooth_curve;
use crate::logic::messages::status_colors::message_status_color;
use crate::logic::messages::strip::{
    NameRow, RowText, StripAction, StripKey, StripSize, StripState, status_share_label, status_share_sizes,
};
use crate::logic::messages::{MessagesReply, Status};
use crate::logic::py;
use crate::logic::row::BadReply;
use crate::ui::callback::{guard, print_error};
use crate::ui::helpers::{c_text, rgba, set_accessible_label};

/// What the strips and the status bar read from the Messages window, and what they call
pub trait StripHost {
    fn text_scale(&self) -> f64;
    fn palette(&self) -> Rc<ActivityPalette>;
    /// The color of the chords of the round table at rest
    fn chord_gray(&self) -> String;
    /// Opens the messages of a bucket. From the strip of a time thread, they replace this thread.
    fn open_time(&self, index: usize, in_thread: bool);
}

type Host = OnceCell<Weak<dyn StripHost>>;

fn host_of(host: &Host) -> Option<Rc<dyn StripHost>> {
    host.get()?.upgrade()
}

glib::wrapper! {
    /// The status share bar of the ledger: one segment for each status with messages, 1 px apart.
    pub struct StatusShare(ObjectSubclass<share::StatusShare>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod share {
    use super::*;

    #[derive(Default)]
    pub struct StatusShare {
        pub host: Host,
        pub counts: RefCell<Vec<(Status, usize)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for StatusShare {
        const NAME: &'static str = "AsbStatusShare";
        type Type = super::StatusShare;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for StatusShare {}

    impl WidgetImpl for StatusShare {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || self.obj().draw(snapshot));
        }
    }
}

impl StatusShare {
    pub fn new(host: Weak<dyn StripHost>) -> Self {
        let share: Self = glib::Object::builder()
            .property("accessible-role", gtk::AccessibleRole::Img)
            .property("height-request", 8)
            .property("hexpand", true)
            .property("margin-top", 8)
            .property("margin-bottom", 10)
            .build();
        let _ = share.imp().host.set(host);
        share
    }

    /// Takes the count of each status.
    pub fn update(&self, counts: &[usize; 5]) {
        let shown: Vec<_> = Status::ALL.into_iter().zip(*counts).filter(|(_, count)| *count > 0).collect();
        set_accessible_label(self, &status_share_label(&shown));
        self.imp().counts.replace(shown);
        self.queue_draw();
    }

    fn draw(&self, snapshot: &gtk::Snapshot) {
        let counts = self.imp().counts.borrow();
        let Some(host) = host_of(&self.imp().host).filter(|_| !counts.is_empty() && self.width() != 0) else { return };
        let palette = host.palette();
        let sizes = status_share_sizes(&counts.iter().map(|(_, count)| *count).collect::<Vec<_>>(), self.width());
        let mut x = 0.0;
        for ((status, _), size) in counts.iter().zip(sizes) {
            let bounds = graphene::Rect::new(x as f32, 0.0, size as f32, self.height() as f32);
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(bounds, 2.0));
            snapshot.append_color(&rgba(&message_status_color(&palette, *status)), &bounds);
            snapshot.pop();
            x += size + 1.0;
        }
    }
}

glib::wrapper! {
    /// Messages over time: a 2 px line of the bucket counts in the rest chord gray over a 1 px zero baseline, with a not-sent dot on each bucket
    /// that has a not-sent message, and the bucket name row under it (the first and the last name and a caption). The current bucket (the last
    /// one, when it holds the time of the reply) has a dashed segment into a hollow point. One Tab stop: Left, Right, Home, and End move a cursor.
    /// The focus ring is drawn here, 4 px outside the plot and the name row; the margins keep its room at rest.
    pub struct CountStrip(ObjectSubclass<count::CountStrip>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod count {
    use super::*;

    #[derive(Default)]
    pub struct CountStrip {
        pub host: Host,
        /// The strip of a time thread: a bucket replaces the thread in place.
        pub in_thread: OnceCell<bool>,
        pub state: RefCell<StripState>,
        /// The chevron, with the size and the scale factor that it was made for
        pub chevron: RefCell<Option<((i32, i32), gtk::IconPaintable)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CountStrip {
        const NAME: &'static str = "AsbCountStrip";
        type Type = super::CountStrip;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_css_name("asb-message-strip");
        }
    }

    impl ObjectImpl for CountStrip {}

    impl WidgetImpl for CountStrip {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || {
                if let Err(error) = self.obj().draw(snapshot) {
                    print_error(error);
                }
            });
        }
    }
}

/// A text of the name row. The trait and the Pango type are both of other crates.
struct RowLayout(pango::Layout);

impl RowText for RowLayout {
    fn width(&self) -> i32 {
        self.0.pixel_extents().1.width()
    }

    fn height(&self) -> i32 {
        self.0.pixel_extents().1.height()
    }

    fn cut(&self, units: i32) {
        self.0.set_width(units);
        self.0.set_ellipsize(pango::EllipsizeMode::End);
    }
}

fn strip_key(key: gdk::Key) -> Option<StripKey> {
    use gdk::Key;
    Some(match key {
        Key::Left | Key::KP_Left => StripKey::Previous,
        Key::Right | Key::KP_Right => StripKey::Next,
        Key::Home | Key::KP_Home => StripKey::First,
        Key::End | Key::KP_End => StripKey::Last,
        Key::Return | Key::KP_Enter | Key::ISO_Enter | Key::space | Key::KP_Space => StripKey::Open,
        _ => return None,
    })
}

impl CountStrip {
    pub fn new(host: Weak<dyn StripHost>, in_thread: bool) -> Self {
        let strip: Self = glib::Object::builder()
            .property("accessible-role", gtk::AccessibleRole::Img)
            .property("hexpand", true)
            .property("focusable", true)
            .build();
        let _ = strip.imp().host.set(host);
        let _ = strip.imp().in_thread.set(in_thread);
        let focus = gtk::EventControllerFocus::new();
        let entered = strip.on(|strip, ()| strip.focus_entered());
        focus.connect_enter(move |_| entered(()));
        strip.add_controller(focus);
        strip.set_has_tooltip(true);
        let weak = strip.downgrade();
        strip.connect_query_tooltip(move |_, _, _, _, tooltip| {
            guard(false, || weak.upgrade().is_some_and(|strip| strip.query_tooltip(tooltip)))
        });
        let redraw = strip.on(|strip, ()| strip.queue_draw());
        strip.connect_state_flags_changed(move |_, _| redraw(()));
        let motion = gtk::EventControllerMotion::new();
        let moved = strip.on(|strip, x| strip.pointer_moved(x));
        motion.connect_motion(move |_, x, _| moved(x));
        let left = strip.on(|strip, ()| strip.set_hover(None));
        motion.connect_leave(move |_| left(()));
        strip.add_controller(motion);
        let keys = gtk::EventControllerKey::new();
        let weak = strip.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            guard(false, || weak.upgrade().is_some_and(|strip| strip.key_pressed(key))).into()
        });
        strip.add_controller(keys);
        // A click on the plot opens the messages of its bucket.
        let click = gtk::GestureClick::new();
        let clicked = strip.on(|strip, x| strip.clicked(x));
        click.connect_released(move |_, _, x, _| clicked(x));
        strip.add_controller(click);
        strip.set_scale();
        strip
    }

    fn on<A: 'static>(&self, work: impl Fn(&Self, A) + 'static) -> impl Fn(A) + 'static {
        let weak = self.downgrade();
        move |argument| {
            guard((), || {
                if let Some(strip) = weak.upgrade() {
                    work(&strip, argument);
                }
            });
        }
    }

    fn host(&self) -> Option<Rc<dyn StripHost>> {
        host_of(&self.imp().host)
    }

    fn size(&self) -> StripSize {
        let text_scale = self.host().map_or(1.0, |host| host.text_scale());
        StripSize { width: self.width(), text_scale, factor: self.scale_factor() }
    }

    /// What the strip shows now
    pub fn state(&self) -> StripState {
        self.imp().state.borrow().clone()
    }

    pub fn pointer_moved(&self, x: f64) {
        self.imp().state.borrow_mut().is_keyboard = false;
        let index = self.imp().state.borrow().bucket_at(x, self.size());
        self.set_hover(index);
        let is_target = index.is_some_and(|index| self.imp().state.borrow().is_target(index));
        self.set_cursor_from_name(is_target.then_some("pointer"));
    }

    /// The plot and the name row under a bucket open its messages.
    pub fn clicked(&self, x: f64) {
        let index = self.imp().state.borrow().bucket_at(x, self.size());
        if let Some(index) = index.filter(|index| self.imp().state.borrow().is_target(*index)) {
            self.open_time(index);
        }
    }

    fn open_time(&self, index: usize) {
        if let Some(host) = self.host() {
            host.open_time(index, self.imp().in_thread.get() == Some(&true));
        }
    }

    /// In a time thread the keyboard cursor starts on the open bucket.
    pub fn focus_entered(&self) {
        let open = {
            let mut state = self.imp().state.borrow_mut();
            let open = state.open.filter(|_| state.hover.is_none());
            state.is_keyboard |= open.is_some();
            open
        };
        if open.is_some() {
            self.set_hover(open);
        }
    }

    /// Takes the text scale of the window.
    pub fn set_scale(&self) {
        let scale = self.size().text_scale;
        let height = {
            let mut state = self.imp().state.borrow_mut();
            state.set_scale(scale);
            state.height()
        };
        self.set_size_request(-1, height);
    }

    /// The bucket of the open time thread. The caller also gives the strip its reply after that.
    pub fn set_open(&self, open: Option<usize>) {
        self.imp().state.borrow_mut().open = open;
    }

    pub fn update(&self, reply: &MessagesReply) -> Result<(), BadReply> {
        self.imp().state.borrow_mut().update(reply)?;
        let label = self.imp().state.borrow().accessible_label();
        set_accessible_label(self, &label);
        self.reset_property(gtk::AccessibleProperty::Description);
        self.queue_draw();
        Ok(())
    }

    /// The cursor on a bucket
    pub fn set_hover(&self, index: Option<usize>) {
        if self.imp().state.borrow().hover == index {
            return;
        }
        self.imp().state.borrow_mut().hover = index;
        let description = index.map(|index| self.imp().state.borrow().description(index));
        match description {
            None => self.reset_property(gtk::AccessibleProperty::Description),
            Some(Ok(text)) => self.update_property(&[gtk::accessible::Property::Description(c_text(&text))]),
            Some(Err(error)) => return print_error(error),
        }
        self.trigger_tooltip_query();
        self.queue_draw();
    }

    /// `true` for a key that the strip takes
    pub fn key_pressed(&self, key: gdk::Key) -> bool {
        let action = strip_key(key).map(|key| self.imp().state.borrow().key(key));
        match action {
            None | Some(StripAction::Unused) => return false,
            Some(StripAction::Nothing) => {}
            Some(StripAction::Open(index)) => self.open_time(index),
            Some(StripAction::Move(index)) => {
                self.imp().state.borrow_mut().is_keyboard = true;
                self.set_hover(Some(index));
            }
        }
        true
    }

    fn query_tooltip(&self, tooltip: &gtk::Tooltip) -> bool {
        let text = self.imp().state.borrow().tooltip();
        match text {
            Ok(Some(text)) => {
                tooltip.set_text(Some(c_text(&text)));
                true
            }
            Ok(None) => false,
            Err(error) => {
                print_error(error);
                false
            }
        }
    }

    fn row_text(&self, size: StripSize) -> impl Fn(&str) -> RowLayout {
        move |text| RowLayout(activity_layout(self, text, 11.0 * size.text_scale, pango::Weight::Normal, false))
    }

    /// The chevron of a row (`go-next-symbolic`)
    fn draw_chevron(&self, snapshot: &gtk::Snapshot, x: f64, y: f64, size: i32, color: gdk::RGBA) {
        let wanted = (size, self.scale_factor());
        let known =
            self.imp().chevron.borrow().as_ref().filter(|(made, _)| *made == wanted).map(|(_, icon)| icon.clone());
        let icon = known.unwrap_or_else(|| {
            let theme = gtk::IconTheme::for_display(&self.display());
            let (direction, flags) = (gtk::TextDirection::None, gtk::IconLookupFlags::empty());
            let icon = theme.lookup_icon("go-next-symbolic", &[], wanted.0, wanted.1, direction, flags);
            self.imp().chevron.replace(Some((wanted, icon.clone())));
            icon
        });
        snapshot.save();
        snapshot.translate(&graphene::Point::new(x as f32, y as f32));
        icon.snapshot_symbolic(snapshot, size.into(), size.into(), &[color]);
        snapshot.restore();
    }

    fn draw(&self, snapshot: &gtk::Snapshot) -> Result<(), BadReply> {
        let (state, size) = (self.imp().state.borrow(), self.size());
        let Some(host) = self.host().filter(|_| !state.buckets.is_empty() && size.width != 0) else { return Ok(()) };
        let (palette, scale) = (host.palette(), size.text_scale);
        let (window, text, gray) = (rgba(&palette.win), rgba(&palette.text), rgba(&host.chord_gray()));
        let (accent, dim) = (rgba(&palette.accent), rgba(&palette.dim));
        let not_sent = rgba(&message_status_color(&palette, Status::NotSent));
        let points = state.points(size);
        let last = points.len() - 1;
        let is_partial = state.is_partial && last > 0;
        let radius = state.dot_radius(size);
        if let Some(index) = state.hover.filter(|index| state.is_target(*index)) {
            // The slot of the bucket at the cursor has the hover fill of a ledger row, under the baseline, the line, and the dots.
            let (left, right) = state.slot(index, size);
            usage_rect(snapshot, left, 0.0, right - left, state.plot, &alpha_color(&palette.text, 0.06), 0.0);
        }
        // The zero baseline under the line, as the Usage chart baseline
        let (start, end, zero) = (points[0].0, points[last].0, size.snap(state.y(0, size)) - 0.5);
        usage_rect(snapshot, start, zero, end - start, 1.0, &rgba(&palette.rule), 0.0);
        if let Some(index) = state.open {
            // The open bucket of a time thread: a 2 px accent line over the plot height, on device pixels
            let factor = f64::from(size.factor);
            let x = py::round_half_even(state.x(index, size) * factor) as f64 / factor;
            usage_rect(snapshot, x - 1.0, 0.0, 2.0, state.plot, &accent, 0.0);
        }
        if let Some(index) = state.hover {
            let x = state.point(index, size)?.0 as f32;
            let line = gsk::PathBuilder::new();
            line.move_to(x, 0.0);
            line.line_to(x, state.plot as f32);
            snapshot_stroke(snapshot, &line.to_path(), 1.0, &dim, None, gsk::LineCap::Butt);
        }
        // The monotone curve of the Usage chart through the points
        let segments = smooth_curve(&points);
        let curve = |segments: &[[(f64, f64); 4]]| {
            let path = gsk::PathBuilder::new();
            path.move_to(segments[0][0].0 as f32, segments[0][0].1 as f32);
            for segment in segments {
                let [_, first, second, to] = segment.map(|(x, y)| (x as f32, y as f32));
                path.cubic_to(first.0, first.1, second.0, second.1, to.0, to.1);
            }
            path.to_path()
        };
        let solid = &segments[..segments.len() - usize::from(is_partial)];
        if !solid.is_empty() {
            let line = gsk::Stroke::new(2.0);
            line.set_line_cap(gsk::LineCap::Round);
            line.set_line_join(gsk::LineJoin::Round);
            snapshot.append_stroke(&curve(solid), &line, &gray);
        }
        let has_ring = is_partial && state.buckets[last].not_sent > 0;
        if is_partial {
            // The current bucket is not complete: a dashed segment into a hollow point. With a not-sent message the point is a ring in the not-sent
            // color, so a hollow point always means so far.
            let dash = Some(&[3.0, 3.0][..]);
            snapshot_stroke(snapshot, &curve(&segments[segments.len() - 1..]), 2.0, &gray, dash, gsk::LineCap::Butt);
            let ((x, y), radius) = (points[last], if has_ring { radius } else { 3.0 * scale });
            snapshot_circle(snapshot, x, y, radius, &window);
            let color = if has_ring { &not_sent } else { &gray };
            snapshot_stroke(snapshot, &circle_path(x, y, radius), 1.5, color, None, gsk::LineCap::Round);
        }
        for (index, ((x, y), bucket)) in points.iter().zip(&state.buckets).enumerate() {
            if bucket.not_sent > 0 && !(has_ring && index == last) {
                snapshot_circle(snapshot, *x, *y, radius, &not_sent);
            }
        }
        // The outer edge of a not-sent mark
        let edge = |index: usize| radius + if has_ring && index == last { 0.75 } else { 0.0 };
        let ring = |(x, y): (f64, f64), radius: f64, width: f64, color: &gdk::RGBA| {
            snapshot_stroke(snapshot, &circle_path(x, y, radius), width, color, None, gsk::LineCap::Round);
        };
        // A dot of 3 px on the count line, over a 1 px casing in the window color
        let dot = |(x, y): (f64, f64), color: &gdk::RGBA| {
            snapshot_circle(snapshot, x, y, 3.0 * scale + 1.0, &window);
            snapshot_circle(snapshot, x, y, 3.0 * scale, color);
        };
        if let Some(index) = state.open {
            let point = state.point(index, size)?;
            if state.buckets[index].not_sent > 0 {
                // A not-sent mark keeps its color and form, with a 1.5 px accent ring around it (a 1 px gap).
                ring(point, edge(index) + 1.75, 1.5, &accent);
            } else {
                dot(point, &accent);
            }
        }
        if let Some(index) = state.hover {
            let point = state.point(index, size)?;
            if state.buckets[index].not_sent > 0 {
                // A not-sent mark keeps its color and gets a 1 px ring in the text color just outside it.
                ring(point, edge(index) + 0.5, 1.0, &text);
            } else {
                dot(point, &text);
            }
        }
        let top = state.plot + 2.0 * scale;
        let make = self.row_text(size);
        let NameRow { mut ends, mut caption, mut dot_x } = state.names(size, &make)?;
        if let Some(index) = state.hover {
            // The readout of the bucket at the cursor stands in place of the caption, with the row chevron after it.
            let readout = state.hover_names(index, size, &make)?;
            (ends, caption, dot_x) = (readout.ends, Vec::new(), None);
            snapshot_layout(snapshot, &readout.text.0, readout.x, top, &text);
            if readout.icon > 0 {
                let y = top + f64::from(readout.text.0.pixel_size().1 - readout.icon) / 2.0;
                self.draw_chevron(snapshot, readout.icon_x, y, readout.icon, dim);
            }
        }
        for (layout, x) in ends.iter().chain(&caption) {
            snapshot_layout(snapshot, &layout.0, *x, top, &dim);
        }
        if let (Some(x), Some((layout, _))) = (dot_x, caption.first()) {
            snapshot_circle(snapshot, x, top + f64::from(layout.height()) / 2.0, 3.0 * scale, &not_sent);
        }
        if self.state_flags().contains(gtk::StateFlags::FOCUS_VISIBLE) {
            // The 2 px accent focus ring with 6 px corners, its inner edge 4 px outside the plot and the name row
            let bottoms =
                state.names(size, &make)?.ends.into_iter().map(|(layout, _)| top + f64::from(layout.height()));
            let bottom = bottoms.fold(state.plot, f64::max);
            let reach = 4.0 * scale + 2.0;
            let (width, height) = (f64::from(size.width) + 2.0 * reach, bottom + 2.0 * reach);
            let bounds = graphene::Rect::new(-reach as f32, -reach as f32, width as f32, height as f32);
            snapshot.append_border(&gsk::RoundedRect::from_rect(bounds, 6.0), &[2.0; 4], &[accent; 4]);
        }
        Ok(())
    }
}

impl EscapeCursor for CountStrip {
    fn has_hover(&self) -> bool {
        self.imp().state.borrow().hover.is_some()
    }

    fn is_mapped(&self) -> bool {
        WidgetExt::is_mapped(self)
    }

    fn clear_hover(&self) {
        self.set_hover(None);
    }
}
