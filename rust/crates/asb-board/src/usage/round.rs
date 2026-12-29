//! The round chart widget (`UsageRound`, CSS name `asb-usage-round`).

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};

use super::default_palette;
use crate::activity::shapes::{
    activity_layout, alpha_color, circle_path, sector_path, snapshot_layout, snapshot_stroke,
};
use crate::logic::activity_text::ActivityPalette;
use crate::logic::usage::round::{
    HoverChange, NavKey, RING_HOLE, RING_LABEL, RING_OUTER, RING_SIZE, RingArc, RingState, TextMetrics,
};
use crate::ui::callback::guard;
use crate::ui::helpers::{c_text, set_accessible_label};

glib::wrapper! {
    /// The round chart: machines on the inner ring, their apps on the outer ring, and the total or the hovered arc in the center.
    pub struct UsageRound(ObjectSubclass<imp::UsageRound>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod imp {
    use super::*;

    pub struct UsageRound {
        pub state: RefCell<RingState>,
        pub palette: RefCell<Rc<ActivityPalette>>,
        pub animation: RefCell<Option<adw::TimedAnimation>>,
    }

    impl Default for UsageRound {
        fn default() -> Self {
            Self {
                state: RefCell::new(RingState::default()),
                palette: RefCell::new(default_palette()),
                animation: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for UsageRound {
        const NAME: &'static str = "AsbUsageRound";
        type Type = super::UsageRound;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_css_name("asb-usage-round");
        }
    }

    impl ObjectImpl for UsageRound {
        fn dispose(&self) {
            if let Some(animation) = self.animation.take() {
                animation.reset();
            }
        }
    }

    impl WidgetImpl for UsageRound {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            if self.state.borrow().fill {
                gtk::SizeRequestMode::HeightForWidth
            } else {
                gtk::SizeRequestMode::ConstantSize
            }
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            guard((0, 0, -1, -1), || {
                let (min, nat) = self.state.borrow().measure(orientation == gtk::Orientation::Horizontal, for_size);
                (min, nat, -1, -1)
            })
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            guard((), || {
                let changed = self.state.borrow_mut().size_allocate(width, height);
                if changed {
                    self.obj().queue_draw();
                }
            });
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || self.obj().snapshot_ring(snapshot));
        }
    }
}

impl UsageRound {
    pub const SIZE: f64 = RING_SIZE;
    pub const HOLE: f64 = RING_HOLE;
    pub const OUTER: f64 = RING_OUTER;
    pub const LABEL: &'static str = RING_LABEL;

    pub fn new() -> Self {
        let round: Self = glib::Object::builder()
            .property("accessible-role", gtk::AccessibleRole::Img)
            .property("halign", gtk::Align::Start)
            .property("valign", gtk::Align::Center)
            .property("focusable", true)
            .build();
        set_accessible_label(&round, RING_LABEL);

        let weak = round.downgrade();
        round.connect_query_tooltip(move |_widget, x, y, keyboard, tooltip| {
            guard(false, || {
                let Some(round) = weak.upgrade() else { return false };
                let tip =
                    round.imp().state.borrow().tooltip_at(f64::from(x), f64::from(y), keyboard).map(str::to_owned);
                if let Some(tip) = tip {
                    tooltip.set_text(Some(c_text(&tip)));
                    true
                } else {
                    false
                }
            })
        });

        let motion = gtk::EventControllerMotion::new();
        let weak_move = round.downgrade();
        motion.connect_motion(move |_ctrl, x, y| {
            guard((), || {
                if let Some(round) = weak_move.upgrade() {
                    let change = round.imp().state.borrow_mut().pointer_motion(x, y);
                    round.apply_hover_change(change);
                }
            });
        });
        let weak_leave = round.downgrade();
        motion.connect_leave(move |_ctrl| {
            guard((), || {
                if let Some(round) = weak_leave.upgrade() {
                    let change = round.imp().state.borrow_mut().pointer_leave();
                    round.apply_hover_change(change);
                }
            });
        });
        round.add_controller(motion);

        // The app split without a pointer: Left and Right step through the arcs in drawing order, Home and End go to the ends.
        let keys = gtk::EventControllerKey::new();
        let weak_keys = round.downgrade();
        keys.connect_key_pressed(move |_ctrl, keyval, _code, _state| {
            guard(glib::Propagation::Proceed, || {
                let Some(round) = weak_keys.upgrade() else { return glib::Propagation::Proceed };
                let Some(nav) = nav_key(keyval) else { return glib::Propagation::Proceed };
                let result = round.imp().state.borrow_mut().key_step(nav);
                let Some(change) = result else { return glib::Propagation::Proceed };
                round.apply_hover_change(change);
                round.trigger_tooltip_query();
                glib::Propagation::Stop
            })
        });
        round.add_controller(keys);

        let focus = gtk::EventControllerFocus::new();
        let weak_focus = round.downgrade();
        focus.connect_leave(move |_ctrl| {
            guard((), || {
                if let Some(round) = weak_focus.upgrade() {
                    let change = round.imp().state.borrow_mut().focus_leave();
                    round.apply_hover_change(change);
                }
            });
        });
        round.add_controller(focus);

        let weak_anim = round.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            guard((), || {
                if let Some(round) = weak_anim.upgrade() {
                    round.imp().state.borrow_mut().raised = value;
                    round.queue_draw();
                }
            });
        });
        let animation = adw::TimedAnimation::new(&round, 0.0, 1.0, 150, target);
        animation.set_easing(adw::Easing::EaseOutCubic);
        round.imp().animation.replace(Some(animation));
        round
    }

    pub fn set_palette(&self, palette: Rc<ActivityPalette>) {
        self.imp().palette.replace(palette);
        self.queue_draw();
    }

    pub fn set_text_scale(&self, scale: f64) {
        self.imp().state.borrow_mut().text_scale = scale;
        self.queue_draw();
    }

    pub fn text_scale(&self) -> f64 {
        self.imp().state.borrow().text_scale
    }

    pub fn set_size(&self, size: f64) {
        let changed = self.imp().state.borrow_mut().set_size(size);
        if changed {
            self.queue_resize();
        }
    }

    pub fn set_fill(&self, limit: f64) {
        let changed = self.imp().state.borrow_mut().set_fill(limit);
        if changed {
            self.queue_resize();
        }
    }

    pub fn set_arcs(&self, arcs: Vec<RingArc>, total_text: String, sub_text: String, note_text: String) {
        let has_focus = self.has_focus();
        let change = self.imp().state.borrow_mut().set_arcs(arcs, total_text, sub_text, note_text, has_focus);
        self.apply_hover_change(change);
        self.update_label();
        self.queue_draw();
    }

    pub fn set_hover(&self, arc: Option<usize>) {
        let change = self.imp().state.borrow_mut().set_hover(arc);
        self.apply_hover_change(change);
    }

    pub fn hover(&self) -> Option<usize> {
        self.imp().state.borrow().hover
    }

    pub fn set_raised_for_test(&self, raised: f64) {
        self.imp().state.borrow_mut().raised = raised;
        self.queue_draw();
    }

    pub fn pointer_motion_at(&self, x: f64, y: f64) {
        let change = self.imp().state.borrow_mut().pointer_motion(x, y);
        self.apply_hover_change(change);
    }

    pub fn pointer_leave_now(&self) {
        let change = self.imp().state.borrow_mut().pointer_leave();
        self.apply_hover_change(change);
    }

    pub fn key_press(&self, key: NavKey) -> bool {
        let result = self.imp().state.borrow_mut().key_step(key);
        let Some(change) = result else { return false };
        self.apply_hover_change(change);
        self.trigger_tooltip_query();
        true
    }

    pub fn center(&self) -> (String, String) {
        let state = self.imp().state.borrow();
        let (val, sub) = state.center();
        (val.to_owned(), sub.to_owned())
    }

    pub fn note_text(&self) -> String {
        self.imp().state.borrow().note_text.clone()
    }

    pub fn focus_radius(&self) -> f64 {
        self.imp().state.borrow().focus_radius()
    }

    pub fn frame_for(&self, width: f64) -> f64 {
        self.imp().state.borrow().frame_for(width)
    }

    pub fn arc_at(&self, x: f64, y: f64) -> Option<usize> {
        self.imp().state.borrow().arc_at(x, y)
    }

    fn apply_hover_change(&self, change: HoverChange) {
        if !change.changed {
            return;
        }
        let animation = self.imp().animation.borrow().clone();
        if let Some(animation) = animation {
            animation.reset();
            if change.play {
                animation.play();
            }
        }
        self.update_label();
        self.queue_draw();
    }

    fn update_label(&self) {
        let label = self.imp().state.borrow().accessible_label().to_owned();
        set_accessible_label(self, &label);
    }

    fn center_layouts(
        &self,
        state: &RingState,
        palette: &ActivityPalette,
    ) -> Vec<(pango::Layout, f64, f64, gdk::RGBA)> {
        let mut label_layout: Option<pango::Layout> = None;
        let mut value_layout: Option<pango::Layout> = None;
        let note_scratch = activity_layout(self, "", 11.0 * state.text_scale, pango::Weight::Normal, false);
        note_scratch.set_alignment(pango::Alignment::Center);
        note_scratch.set_wrap(pango::WrapMode::Word);
        note_scratch.set_ellipsize(pango::EllipsizeMode::End);
        note_scratch.set_height(-2);

        let plan = state.center_plan(
            |text, size, width_px| {
                let layout = activity_layout(self, text, size, pango::Weight::Normal, false);
                layout.set_width(width_px * pango::SCALE);
                layout.set_ellipsize(pango::EllipsizeMode::End);
                let logical = layout.pixel_extents().1;
                let metrics =
                    TextMetrics { width: logical.width(), height: logical.height(), baseline: layout.baseline() };
                label_layout = Some(layout);
                metrics
            },
            |text, _size| {
                note_scratch.set_width(-1);
                note_scratch.set_text(c_text(text));
                note_scratch.pixel_extents().1.width()
            },
            |text, _size, width_px| {
                note_scratch.set_text(c_text(text));
                note_scratch.set_width(width_px * pango::SCALE);
                note_scratch.pixel_extents().1.height()
            },
            |text, size| {
                let layout = activity_layout(self, text, size, pango::Weight::Semibold, true);
                let logical = layout.pixel_extents().1;
                let metrics =
                    TextMetrics { width: logical.width(), height: logical.height(), baseline: layout.baseline() };
                value_layout = Some(layout);
                metrics
            },
        );

        let mut lines = Vec::with_capacity(3);
        if let Some(layout) = value_layout {
            lines.push((layout, plan.value_x, plan.value_y, alpha_color(&palette.text, 1.0)));
        }
        if let Some(layout) = label_layout {
            lines.push((layout, plan.label_x, plan.label_y, alpha_color(&palette.dim, 1.0)));
        }
        if let Some(note) = plan.note {
            lines.push((note_scratch, note.x, note.y, alpha_color(&palette.dim, 1.0)));
        }
        lines
    }

    fn snapshot_ring(&self, snapshot: &gtk::Snapshot) {
        let state = self.imp().state.borrow();
        let palette = self.imp().palette.borrow();
        let half = RING_SIZE / 2.0;

        snapshot.save();
        snapshot.translate(&graphene::Point::new(state.origin as f32, 0.0));
        snapshot.save();
        let scale = (state.size / RING_SIZE) as f32;
        snapshot.scale(scale, scale);

        for (index, arc) in state.arcs.iter().enumerate() {
            let offset = state.raised_offset(index);
            if let Some((dx, dy)) = offset {
                snapshot.save();
                snapshot.translate(&graphene::Point::new(dx as f32, dy as f32));
            }
            let path = sector_path(half, half, arc.r0, arc.r1, arc.a0, arc.a1);
            if state.hover == Some(index) && state.size != 0.0 {
                // Strokes sit outside the fill: 1 px surface gap, then 2 px accent.
                let inv = RING_SIZE / state.size;
                snapshot_stroke(
                    snapshot,
                    &path,
                    6.0 * inv,
                    &alpha_color(&palette.accent, 1.0),
                    None,
                    gsk::LineCap::Round,
                );
                snapshot_stroke(snapshot, &path, 2.0 * inv, &alpha_color(&palette.win, 1.0), None, gsk::LineCap::Round);
            }
            snapshot.append_fill(&path, gsk::FillRule::Winding, &alpha_color(&arc.color, 1.0));
            if offset.is_some() {
                snapshot.restore();
            }
        }
        snapshot.restore();

        for (layout, x, y, color) in self.center_layouts(&state, &palette) {
            snapshot_layout(snapshot, &layout, x, y, &color);
        }
        snapshot.restore();

        if self.state_flags().contains(gtk::StateFlags::FOCUS_VISIBLE) {
            // After the arcs: a raised arc never covers the circle.
            let circle = circle_path(state.origin + state.size / 2.0, state.size / 2.0, state.focus_radius());
            snapshot_stroke(snapshot, &circle, 2.0, &alpha_color(&palette.accent, 1.0), None, gsk::LineCap::Round);
        }
    }
}

impl Default for UsageRound {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn nav_key(keyval: gdk::Key) -> Option<NavKey> {
    match keyval {
        gdk::Key::Left | gdk::Key::KP_Left => Some(NavKey::Left),
        gdk::Key::Right | gdk::Key::KP_Right => Some(NavKey::Right),
        gdk::Key::Home | gdk::Key::KP_Home => Some(NavKey::Home),
        gdk::Key::End | gdk::Key::KP_End => Some(NavKey::End),
        _ => None,
    }
}
