//! Small Usage widgets and layout managers: `LinkedBox`, `BoldWidthLayout`, `UsageBar`, `FactsLabel`, `KeyLineLayout`, `UsageRowLayout`.

use std::cell::{Cell, OnceCell, RefCell};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk, pango};

use crate::activity::shapes::{alpha_color, no_hyphens, usage_rect};
use crate::logic::usage::parts::{
    BarSegment, BarState, KeyChild, RowWidthsInput, facts_text_for, key_lines_allocate, key_lines_measure_horizontal,
    key_lines_measure_vertical, plain_facts, row_allocate, row_for_width, row_measure_horizontal, row_measure_vertical,
    row_widths, split_facts,
};
use crate::ui::callback::{Source, guard};
use crate::ui::helpers::c_text;

// --- LinkedBox ---

glib::wrapper! {
    /// A row of linked buttons that draws its focused button last, so that the focus ring shows whole over its neighbors.
    pub struct LinkedBox(ObjectSubclass<linked_box::LinkedBox>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

mod linked_box {
    use super::*;

    #[derive(Default)]
    pub struct LinkedBox;

    #[glib::object_subclass]
    impl ObjectSubclass for LinkedBox {
        const NAME: &'static str = "AsbLinkedBox";
        type Type = super::LinkedBox;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for LinkedBox {}
    impl BoxImpl for LinkedBox {}

    impl WidgetImpl for LinkedBox {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || {
                let mut children = Vec::new();
                let mut next = self.obj().first_child();
                while let Some(child) = next {
                    next = child.next_sibling();
                    children.push(child);
                }
                children.sort_by_key(|item| item.has_focus());
                for child in children {
                    self.obj().snapshot_child(&child, snapshot);
                }
            });
        }
    }
}

impl LinkedBox {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

impl Default for LinkedBox {
    fn default() -> Self {
        Self::new()
    }
}

// --- BoldWidthLayout ---

glib::wrapper! {
    /// The layout of a linked toggle: as wide as its label in bold, so a toggle whose label weight changes moves nothing.
    pub struct BoldWidthLayout(ObjectSubclass<bold_width::BoldWidthLayout>)
        @extends gtk::LayoutManager;
}

mod bold_width {
    use super::*;

    #[derive(Default)]
    pub struct BoldWidthLayout {
        inner: OnceCell<gtk::BinLayout>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for BoldWidthLayout {
        const NAME: &'static str = "AsbBoldWidthLayout";
        type Type = super::BoldWidthLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for BoldWidthLayout {
        fn constructed(&self) {
            self.parent_constructed();
            let _ = self.inner.set(gtk::BinLayout::new());
        }
    }

    impl LayoutManagerImpl for BoldWidthLayout {
        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            guard((0, 0, -1, -1), || {
                let Some(child) = widget.first_child() else {
                    return self.inner.get().map_or((0, 0, -1, -1), |bin| bin.measure(widget, orientation, for_size));
                };
                let (mut minimum, mut natural, min_base, nat_base) = child.measure(orientation, for_size);
                if orientation == gtk::Orientation::Horizontal
                    && let Some(label) = child.downcast_ref::<gtk::Label>()
                {
                    let layout = label.create_pango_layout(Some(&label.label()));
                    let attributes = pango::AttrList::new();
                    attributes.insert(pango::AttrInt::new_weight(pango::Weight::Bold));
                    layout.set_attributes(Some(&attributes));
                    let extra = (layout.pixel_size().0 - natural).max(0);
                    minimum += extra;
                    natural += extra;
                }
                (minimum, natural, min_base, nat_base)
            })
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(bin) = self.inner.get() {
                bin.allocate(widget, width, height, baseline);
            }
        }
    }
}

impl BoldWidthLayout {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

impl Default for BoldWidthLayout {
    fn default() -> Self {
        Self::new()
    }
}

// --- UsageBar ---

glib::wrapper! {
    /// A share bar: an optional track, and stacked segments (radius 2, 1 px gaps) over a fraction of the width.
    pub struct UsageBar(ObjectSubclass<usage_bar::UsageBar>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod usage_bar {
    use super::*;

    #[derive(Default)]
    pub struct UsageBar {
        pub track: RefCell<Option<String>>,
        pub state: RefCell<BarState>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for UsageBar {
        const NAME: &'static str = "AsbUsageBar";
        type Type = super::UsageBar;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for UsageBar {}

    impl WidgetImpl for UsageBar {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || {
                let width = f64::from(self.obj().width());
                let height = f64::from(self.obj().height());
                let track = self.track.borrow().clone().filter(|t| !t.is_empty());
                let (layout, colors): (_, Vec<String>) = {
                    let state = self.state.borrow();
                    let layout = state.layout(width, track.is_some());
                    let colors = state.segments.iter().map(|s| s.color.clone()).collect();
                    (layout, colors)
                };
                if let (Some(track_rect), Some(track_color)) = (layout.track, track.as_deref()) {
                    usage_rect(
                        snapshot,
                        track_rect.x,
                        0.0,
                        track_rect.width,
                        height,
                        &alpha_color(track_color, 1.0),
                        2.0,
                    );
                }
                if layout.segments.is_empty() {
                    return;
                }
                if layout.clipped {
                    // The fill keeps the rounded end of the track.
                    let rounded =
                        gsk::RoundedRect::from_rect(graphene::Rect::new(0.0, 0.0, width as f32, height as f32), 2.0);
                    snapshot.push_rounded_clip(&rounded);
                }
                for (rect, color) in layout.segments.iter().zip(&colors) {
                    usage_rect(snapshot, rect.x, 0.0, rect.width, height, &alpha_color(color, 1.0), 2.0);
                }
                if layout.clipped {
                    snapshot.pop();
                }
            });
        }
    }
}

impl UsageBar {
    pub fn new(height: i32, track: Option<&str>, width: i32, least: f64) -> Self {
        let bar: Self = glib::Object::builder()
            .property("height-request", height)
            .property("width-request", width)
            .property("valign", gtk::Align::Center)
            .property("hexpand", width < 0)
            .build();
        bar.imp().track.replace(track.map(str::to_owned));
        bar.imp().state.replace(BarState::new(least));
        let weak = bar.downgrade();
        bar.connect_query_tooltip(move |_widget, x, _y, _keyboard, tooltip| {
            guard(false, || {
                let Some(bar) = weak.upgrade() else { return false };
                let tip = {
                    let state = bar.imp().state.borrow();
                    let idx = state.segment_at(f64::from(bar.width()), f64::from(x));
                    idx.and_then(|idx| state.segments.get(idx))
                        .and_then(|seg| seg.tip.as_deref())
                        .filter(|tip| !tip.is_empty())
                        .map(str::to_owned)
                };
                if let Some(tip) = tip {
                    tooltip.set_text(Some(c_text(&tip)));
                    true
                } else {
                    false
                }
            })
        });
        bar
    }

    pub fn set_track(&self, track: Option<&str>) {
        self.imp().track.replace(track.map(str::to_owned));
    }

    pub fn set_segments(&self, segments: impl IntoIterator<Item = BarSegment>, fraction: f64) {
        let has_tip = {
            let mut state = self.imp().state.borrow_mut();
            state.set_segments(segments, fraction);
            state.has_any_tip()
        };
        self.set_has_tooltip(has_tip);
        self.queue_draw();
    }

    pub fn filled(&self, width: f64) -> f64 {
        self.imp().state.borrow().filled(width)
    }

    pub fn segment_at(&self, x: f64) -> Option<usize> {
        self.imp().state.borrow().segment_at(f64::from(self.width()), x)
    }
}

// --- FactsLabel ---

glib::wrapper! {
    /// A line of facts joined by ` · `: breaks only between facts and drops the ` · ` at a break.
    /// `FactsLabel::label` returns the plain text; change text only via `FactsLabel::set_label`.
    pub struct FactsLabel(ObjectSubclass<facts_label::FactsLabel>)
        @extends gtk::Label, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget;
}

mod facts_label {
    use super::*;

    crate::private_parent!(gtk::Label, FactsLabel);

    #[derive(Default)]
    pub struct FactsLabel {
        pub facts: RefCell<Vec<String>>,
        pub idle: Source,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FactsLabel {
        const NAME: &'static str = "AsbFactsLabel";
        type Type = super::FactsLabel;
        type ParentType = gtk::Label;
        type Instance = Instance;
        type Class = Class;
    }

    impl ObjectImpl for FactsLabel {
        fn dispose(&self) {
            self.idle.stop();
        }
    }

    impl WidgetImpl for FactsLabel {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            guard((0, 0, -1, -1), || {
                if orientation == gtk::Orientation::Horizontal {
                    let (minimum, ..) = self.parent_measure(orientation, -1);
                    let full = self.obj().text_for(-1.0);
                    let natural = minimum.max(self.obj().width_of(&full) as i32);
                    return (minimum, natural, -1, -1);
                }
                let text = self.obj().text_for(f64::from(for_size));
                let layout = self.obj().create_pango_layout(Some(c_text(&text)));
                if for_size >= 0 {
                    layout.set_width(for_size * pango::SCALE);
                    layout.set_wrap(pango::WrapMode::WordChar);
                }
                let height = layout.pixel_size().1;
                (height, height, -1, -1)
            })
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            guard((), || {
                let obj = self.obj();
                let current = obj.upcast_ref::<gtk::Label>().label();
                if !self.idle.is_set() && current.as_str() != obj.text_for(f64::from(width)) {
                    // A new text in an allocation would lay out again inside it.
                    let weak = obj.downgrade();
                    let source = glib::idle_add_local_once(move || {
                        guard((), || {
                            if let Some(label) = weak.upgrade() {
                                label.break_lines();
                            }
                        });
                    });
                    self.idle.set(source);
                }
            });
        }
    }
}

impl FactsLabel {
    pub fn new() -> Self {
        let label: Self = glib::Object::builder()
            .property("wrap", true)
            .property("wrap-mode", pango::WrapMode::WordChar)
            .property("xalign", 0f32)
            .build();
        label.upcast_ref::<gtk::Label>().set_attributes(Some(&no_hyphens(None)));
        label
    }

    pub fn label(&self) -> String {
        plain_facts(&self.imp().facts.borrow())
    }

    pub fn set_label(&self, text: &str) {
        self.imp().facts.replace(split_facts(text));
        let width = if self.width() > 0 { f64::from(self.width()) } else { -1.0 };
        let shown = self.text_for(width);
        self.upcast_ref::<gtk::Label>().set_label(c_text(&shown));
    }

    pub fn width_of(&self, text: &str) -> f64 {
        f64::from(self.create_pango_layout(Some(c_text(text))).pixel_size().0)
    }

    pub fn text_for(&self, width: f64) -> String {
        let facts = self.imp().facts.borrow().clone();
        facts_text_for(&facts, width, |text| self.width_of(text))
    }

    fn break_lines(&self) {
        self.imp().idle.end();
        let shown = self.text_for(f64::from(self.width()));
        self.upcast_ref::<gtk::Label>().set_label(c_text(&shown));
    }
}

impl Default for FactsLabel {
    fn default() -> Self {
        Self::new()
    }
}

// --- KeyLineLayout ---

glib::wrapper! {
    /// Keys in lines that wrap at the width, each line centered: the ring keys stay centered on the ring also when they wrap.
    pub struct KeyLineLayout(ObjectSubclass<key_line::KeyLineLayout>)
        @extends gtk::LayoutManager;
}

mod key_line {
    use super::*;

    pub struct KeyLineLayout {
        pub column: Cell<i32>,
        pub row: Cell<i32>,
    }

    impl Default for KeyLineLayout {
        fn default() -> Self {
            Self { column: Cell::new(12), row: Cell::new(4) }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KeyLineLayout {
        const NAME: &'static str = "AsbKeyLineLayout";
        type Type = super::KeyLineLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for KeyLineLayout {}

    impl LayoutManagerImpl for KeyLineLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            guard((0, 0, -1, -1), || {
                let children = visible_key_children(widget);
                if orientation == gtk::Orientation::Horizontal {
                    let (min, nat) = key_lines_measure_horizontal(&children, self.column.get());
                    return (min, nat, -1, -1);
                }
                let (min, nat) = key_lines_measure_vertical(&children, for_size, self.column.get(), self.row.get());
                (min, nat, -1, -1)
            })
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _height: i32, _baseline: i32) {
            guard((), || {
                let (widgets, children) = visible_key_widgets_and_children(widget);
                let placements = key_lines_allocate(&children, width, self.column.get(), self.row.get());
                for place in placements {
                    if let Some(child) = widgets.get(place.index) {
                        let transform =
                            gsk::Transform::new().translate(&graphene::Point::new(place.x as f32, place.y as f32));
                        child.allocate(place.width, place.height, -1, Some(transform));
                    }
                }
            });
        }
    }

    fn visible_key_children(widget: &gtk::Widget) -> Vec<KeyChild> {
        visible_key_widgets_and_children(widget).1
    }

    fn visible_key_widgets_and_children(widget: &gtk::Widget) -> (Vec<gtk::Widget>, Vec<KeyChild>) {
        let mut widgets = Vec::new();
        let mut children = Vec::new();
        let mut next = widget.first_child();
        while let Some(child) = next {
            next = child.next_sibling();
            if child.get_visible() {
                let (min_w, nat_w, ..) = child.measure(gtk::Orientation::Horizontal, -1);
                let (_, nat_h, ..) = child.measure(gtk::Orientation::Vertical, -1);
                let index = widgets.len();
                widgets.push(child);
                children.push(KeyChild { index, min_width: min_w, natural_width: nat_w, natural_height: nat_h });
            }
        }
        (widgets, children)
    }
}

impl KeyLineLayout {
    pub fn new(column: i32, row: i32) -> Self {
        let layout: Self = glib::Object::new();
        layout.imp().column.set(column);
        layout.imp().row.set(row);
        layout
    }

    pub fn set_column(&self, column: i32) {
        self.imp().column.set(column);
    }

    pub fn set_row(&self, row: i32) {
        self.imp().row.set(row);
    }

    pub fn column(&self) -> i32 {
        self.imp().column.get()
    }

    pub fn row(&self) -> i32 {
        self.imp().row.get()
    }
}

impl Default for KeyLineLayout {
    fn default() -> Self {
        Self::new(12, 4)
    }
}

// --- UsageRowLayout ---

/// Child widgets bound to one [`UsageRowLayout`].
#[derive(Clone)]
pub struct UsageRowWidgets {
    pub slot: gtk::Widget,
    pub name: gtk::Widget,
    pub state: Option<gtk::Widget>,
    pub bar: gtk::Widget,
    pub value: gtk::Widget,
    pub share: gtk::Widget,
}

glib::wrapper! {
    /// Layout of one Usage overview row (slot, name, optional state, bar, value, share).
    pub struct UsageRowLayout(ObjectSubclass<usage_row::UsageRowLayout>)
        @extends gtk::LayoutManager;
}

mod usage_row {
    use super::*;

    pub struct UsageRowLayout {
        pub slot: glib::WeakRef<gtk::Widget>,
        pub name: glib::WeakRef<gtk::Widget>,
        pub state: glib::WeakRef<gtk::Widget>,
        pub bar: glib::WeakRef<gtk::Widget>,
        pub value: glib::WeakRef<gtk::Widget>,
        pub share: glib::WeakRef<gtk::Widget>,
        pub value_width: Cell<i32>,
        pub small: Cell<bool>,
        pub scale: Cell<f64>,
    }

    impl Default for UsageRowLayout {
        fn default() -> Self {
            Self {
                slot: glib::WeakRef::new(),
                name: glib::WeakRef::new(),
                state: glib::WeakRef::new(),
                bar: glib::WeakRef::new(),
                value: glib::WeakRef::new(),
                share: glib::WeakRef::new(),
                value_width: Cell::new(0),
                small: Cell::new(false),
                scale: Cell::new(1.0),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for UsageRowLayout {
        const NAME: &'static str = "AsbUsageRowLayout";
        type Type = super::UsageRowLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for UsageRowLayout {}

    impl UsageRowLayout {
        fn parts_widgets(&self) -> Option<UsageRowWidgets> {
            Some(UsageRowWidgets {
                slot: self.slot.upgrade()?,
                name: self.name.upgrade()?,
                state: self.state.upgrade(),
                bar: self.bar.upgrade()?,
                value: self.value.upgrade()?,
                share: self.share.upgrade()?,
            })
        }

        fn widths_input(&self, widgets: &UsageRowWidgets) -> RowWidthsInput {
            let slot_natural = f64::from(widgets.slot.measure(gtk::Orientation::Horizontal, -1).1);
            let share_zeros_width = f64::from(widgets.share.create_pango_layout(Some("000000")).pixel_size().0);
            let share_natural = f64::from(widgets.share.measure(gtk::Orientation::Horizontal, -1).1);
            RowWidthsInput {
                small: self.small.get(),
                scale: self.scale.get(),
                slot_natural,
                value_width: f64::from(self.value_width.get()),
                share_zeros_width,
                share_natural,
            }
        }

        fn measure_horizontal(&self, widgets: &UsageRowWidgets) -> (i32, i32) {
            let input = self.widths_input(widgets);
            let (name_min, name_nat, ..) = widgets.name.measure(gtk::Orientation::Horizontal, -1);
            let state_nat = widgets.state.as_ref().map(|s| f64::from(s.measure(gtk::Orientation::Horizontal, -1).1));
            row_measure_horizontal(&input, f64::from(name_min), f64::from(name_nat), state_nat)
        }
    }

    impl LayoutManagerImpl for UsageRowLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, _widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            guard((0, 0, -1, -1), || {
                let Some(widgets) = self.parts_widgets() else { return (0, 0, -1, -1) };
                if orientation == gtk::Orientation::Horizontal {
                    let (min, nat) = self.measure_horizontal(&widgets);
                    return (min, nat, -1, -1);
                }
                let width = if for_size >= 0 { for_size } else { self.measure_horizontal(&widgets).1 };
                let parts = row_widths(&self.widths_input(&widgets), f64::from(width));
                let name_h =
                    f64::from(widgets.name.measure(gtk::Orientation::Vertical, row_for_width(parts.name.width)).1);
                let state_h = widgets.state.as_ref().map_or(0.0, |s| {
                    f64::from(s.measure(gtk::Orientation::Vertical, row_for_width(parts.state.width)).1)
                });
                let others = [
                    f64::from(widgets.slot.measure(gtk::Orientation::Vertical, -1).1),
                    f64::from(widgets.bar.measure(gtk::Orientation::Vertical, -1).1),
                    f64::from(widgets.value.measure(gtk::Orientation::Vertical, -1).1),
                    f64::from(widgets.share.measure(gtk::Orientation::Vertical, -1).1),
                ];
                let (min, nat) = row_measure_vertical(name_h, state_h, others);
                (min, nat, -1, -1)
            })
        }

        fn allocate(&self, _widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            guard((), || {
                let Some(widgets) = self.parts_widgets() else { return };
                let parts = row_widths(&self.widths_input(&widgets), f64::from(width));
                let measure_v = |child: &gtk::Widget, span_w: f64| {
                    f64::from(child.measure(gtk::Orientation::Vertical, row_for_width(span_w)).1)
                };
                let name_h = measure_v(&widgets.name, parts.name.width);
                let state_h = widgets.state.as_ref().map(|s| measure_v(s, parts.state.width));
                let slot_h = measure_v(&widgets.slot, parts.slot.width);
                let bar_h = measure_v(&widgets.bar, parts.bar.width);
                let value_h = measure_v(&widgets.value, parts.value.width);
                let share_h = measure_v(&widgets.share, parts.share.width);
                let alloc = row_allocate(&parts, height, name_h, state_h, slot_h, bar_h, value_h, share_h);
                let place = |child: &gtk::Widget, a: crate::logic::usage::parts::RowChildAllocation| {
                    let transform = gsk::Transform::new().translate(&graphene::Point::new(a.x as f32, a.y as f32));
                    child.allocate(a.width, a.height, -1, Some(transform));
                };
                place(&widgets.slot, alloc.slot);
                place(&widgets.name, alloc.name);
                if let (Some(state_w), Some(state_a)) = (&widgets.state, alloc.state) {
                    place(state_w, state_a);
                }
                place(&widgets.bar, alloc.bar);
                place(&widgets.value, alloc.value);
                place(&widgets.share, alloc.share);
            });
        }
    }
}

impl UsageRowLayout {
    pub fn new(widgets: &UsageRowWidgets, small: bool, scale: f64) -> Self {
        let layout: Self = glib::Object::new();
        let imp = layout.imp();
        imp.slot.set(Some(&widgets.slot));
        imp.name.set(Some(&widgets.name));
        imp.state.set(widgets.state.as_ref());
        imp.bar.set(Some(&widgets.bar));
        imp.value.set(Some(&widgets.value));
        imp.share.set(Some(&widgets.share));
        imp.small.set(small);
        imp.scale.set(scale);
        layout
    }

    pub fn set_value_width(&self, width: i32) {
        self.imp().value_width.set(width);
    }

    pub fn value_width(&self) -> i32 {
        self.imp().value_width.get()
    }
}
