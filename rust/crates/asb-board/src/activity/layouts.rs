//! The layouts of the Messages window: a message block and its head, the lines of the table center, a capped child, and the stacks of the ledger.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk};

use crate::ui::callback::guard;
use crate::ui::helpers::{c_text, set_accessible_label};

type Sizes = (i32, i32, i32, i32);

const NO_SIZE: Sizes = (0, 0, -1, -1);

fn minimum_width(child: &gtk::Widget) -> i32 {
    child.measure(gtk::Orientation::Horizontal, -1).0
}

fn natural_width(child: &gtk::Widget) -> i32 {
    child.measure(gtk::Orientation::Horizontal, -1).1
}

fn natural_height(child: &gtk::Widget, width: i32) -> i32 {
    child.measure(gtk::Orientation::Vertical, width).1
}

/// The children that take part in the layout
fn shown_children(widget: &gtk::Widget) -> impl Iterator<Item = gtk::Widget> {
    std::iter::successors(widget.first_child(), WidgetExt::next_sibling).filter(WidgetExt::should_layout)
}

fn moved(x: f64, y: f64) -> Option<gsk::Transform> {
    Some(gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32)))
}

glib::wrapper! {
    /// The layout of a thread message block, a vertical box: at any height its width is its natural width. The grid asks a start or end aligned
    /// block for its width at a height, and a wrapped label finds that width by a slow search.
    pub struct ThreadBlockLayout(ObjectSubclass<thread_block::ThreadBlockLayout>)
        @extends gtk::LayoutManager;
}

mod thread_block {
    use super::*;

    #[derive(Default)]
    pub struct ThreadBlockLayout {
        inner: OnceCell<gtk::BoxLayout>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ThreadBlockLayout {
        const NAME: &'static str = "AsbThreadBlockLayout";
        type Type = super::ThreadBlockLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for ThreadBlockLayout {
        fn constructed(&self) {
            self.parent_constructed();
            let _ = self.inner.set(gtk::BoxLayout::new(gtk::Orientation::Vertical));
        }
    }

    impl LayoutManagerImpl for ThreadBlockLayout {
        /// The rule of `GtkBoxLayout`. The inner layout has no widget to read it from.
        fn request_mode(&self, widget: &gtk::Widget) -> gtk::SizeRequestMode {
            guard(gtk::SizeRequestMode::ConstantSize, || {
                let modes: Vec<_> = shown_children(widget).map(|child| child.request_mode()).collect();
                let count = |wanted| modes.iter().filter(|mode| **mode == wanted).count();
                let by_height = count(gtk::SizeRequestMode::WidthForHeight);
                match count(gtk::SizeRequestMode::HeightForWidth) {
                    0 if by_height == 0 => gtk::SizeRequestMode::ConstantSize,
                    by_width if by_height > by_width => gtk::SizeRequestMode::WidthForHeight,
                    _ => gtk::SizeRequestMode::HeightForWidth,
                }
            })
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> Sizes {
            let for_size = if orientation == gtk::Orientation::Horizontal { -1 } else { for_size };
            self.inner.get().map_or(NO_SIZE, |inner| inner.measure(widget, orientation, for_size))
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(inner) = self.inner.get() {
                inner.allocate(widget, width, height, baseline);
            }
        }
    }
}

impl ThreadBlockLayout {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

impl Default for ThreadBlockLayout {
    fn default() -> Self {
        Self::new()
    }
}

glib::wrapper! {
    /// Keeps the sender and the time together. The status goes below them when the head is wider than the block.
    pub struct ThreadHeadLayout(ObjectSubclass<thread_head::ThreadHeadLayout>)
        @extends gtk::LayoutManager;
}

mod thread_head {
    use super::*;

    #[derive(Default)]
    pub struct ThreadHeadLayout {
        pub gap: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ThreadHeadLayout {
        const NAME: &'static str = "AsbThreadHeadLayout";
        type Type = super::ThreadHeadLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for ThreadHeadLayout {}

    impl LayoutManagerImpl for ThreadHeadLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> Sizes {
            guard(NO_SIZE, || {
                let Some((first, mark)) = widget.first_child().zip(widget.last_child()) else { return NO_SIZE };
                let gap = self.gap.get();
                let (a, b) = (first.measure(orientation_x(), -1), mark.measure(orientation_x(), -1));
                let whole = a.1 + gap + b.1;
                if orientation == orientation_x() {
                    return (a.0.max(b.0), whole, -1, -1);
                }
                if for_size < 0 {
                    let height = natural_height(&first, -1).max(natural_height(&mark, -1));
                    return (height, height, -1, -1);
                }
                let is_stacked = whole > for_size;
                let first_height = natural_height(&first, a.0.max(for_size));
                let mark_width = b.0.max(if is_stacked { for_size } else { for_size - a.1 - gap });
                let mark_height = natural_height(&mark, mark_width);
                let height = if is_stacked { first_height + 2 + mark_height } else { first_height.max(mark_height) };
                (height, height, -1, -1)
            })
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _height: i32, _baseline: i32) {
            guard((), || {
                let Some((first, mark)) = widget.first_child().zip(widget.last_child()) else { return };
                let gap = self.gap.get();
                let (a, (least, b, ..)) = (natural_width(&first), mark.measure(orientation_x(), -1));
                let is_stacked = a + gap + b > width;
                let first_width = if is_stacked { width } else { a };
                let first_height = natural_height(&first, first_width);
                let mark_width = least.max(if is_stacked { width } else { width - a - gap });
                let mark_height = natural_height(&mark, mark_width);
                first.allocate(first_width, first_height, -1, None);
                let (x, y) = if is_stacked { (0, first_height + 2) } else { (a + gap, 0) };
                mark.allocate(mark_width, mark_height, -1, moved(x.into(), y.into()));
            });
        }
    }

    fn orientation_x() -> gtk::Orientation {
        gtk::Orientation::Horizontal
    }
}

impl ThreadHeadLayout {
    /// The gap is the room between the sender and the status on one line.
    pub fn new(gap: i32) -> Self {
        let layout: Self = glib::Object::new();
        layout.imp().gap.set(gap);
        layout
    }
}

glib::wrapper! {
    /// The lines of the table center, one under another and each centered at its planned width (the disc chord at the height of the line). A line
    /// with no plan takes the whole width.
    pub struct CenterLayout(ObjectSubclass<center::CenterLayout>)
        @extends gtk::LayoutManager;
}

mod center {
    use super::*;

    pub struct CenterLayout {
        pub widths: RefCell<HashMap<gtk::Widget, f64>>,
        pub gap: Cell<i32>,
    }

    impl Default for CenterLayout {
        fn default() -> Self {
            Self { widths: RefCell::default(), gap: Cell::new(3) }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CenterLayout {
        const NAME: &'static str = "AsbCenterLayout";
        type Type = super::CenterLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for CenterLayout {}

    impl LayoutManagerImpl for CenterLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> Sizes {
            guard(NO_SIZE, || {
                let lines: Vec<_> = shown_children(widget).collect();
                let size = |line: &gtk::Widget, width| self.obj().line_size(line, width);
                if orientation == gtk::Orientation::Horizontal {
                    let minimum = lines.iter().map(minimum_width).fold(0, i32::max);
                    let natural = lines.iter().map(|line| size(line, f64::INFINITY).0).fold(0.0, f64::max);
                    return (minimum, natural as i32, -1, -1);
                }
                let width = if for_size < 0 { f64::INFINITY } else { for_size.into() };
                let gaps = self.gap.get() * lines.len().saturating_sub(1) as i32;
                let height = lines.iter().map(|line| size(line, width).1).sum::<i32>() + gaps;
                (height, height, -1, -1)
            })
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _height: i32, _baseline: i32) {
            guard((), || {
                let mut y = 0;
                for line in shown_children(widget) {
                    let (line_width, height) = self.obj().line_size(&line, width.into());
                    let x = (f64::from(width) - line_width) / 2.0;
                    line.allocate(line_width as i32, height, -1, moved(x, y.into()));
                    y += height + self.gap.get();
                }
            });
        }
    }
}

impl CenterLayout {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// The planned width of each line
    pub fn set_widths(&self, widths: HashMap<gtk::Widget, f64>) {
        self.imp().widths.replace(widths);
    }

    pub fn gap(&self) -> i32 {
        self.imp().gap.get()
    }

    /// The room between two lines
    pub fn set_gap(&self, gap: i32) {
        self.imp().gap.set(gap);
    }

    /// The width and the height of a line in this free width. GTK gets the width without its fraction.
    pub fn line_size(&self, line: &gtk::Widget, width: f64) -> (f64, i32) {
        let (minimum, natural, ..) = line.measure(gtk::Orientation::Horizontal, -1);
        let planned = self.imp().widths.borrow().get(line).map_or(width, |planned| planned.min(width));
        let line_width = f64::from(natural).min(planned).max(minimum.into());
        (line_width, natural_height(line, line_width as i32))
    }
}

impl Default for CenterLayout {
    fn default() -> Self {
        Self::new()
    }
}

glib::wrapper! {
    /// One child at the left edge, as wide as the cap, or the free width if that is less. No cap gives the free width.
    pub struct CapLayout(ObjectSubclass<cap::CapLayout>)
        @extends gtk::LayoutManager;
}

mod cap {
    use super::*;

    #[derive(Default)]
    pub struct CapLayout {
        pub cap: Cell<Option<i32>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CapLayout {
        const NAME: &'static str = "AsbCapLayout";
        type Type = super::CapLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for CapLayout {}

    impl LayoutManagerImpl for CapLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> Sizes {
            guard(NO_SIZE, || {
                let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else { return NO_SIZE };
                // With no cap the child keeps its natural width.
                let cap = self.cap.get().unwrap_or_else(|| natural_width(&child));
                let least = minimum_width(&child);
                if orientation == gtk::Orientation::Horizontal {
                    return (least, least.max(cap), -1, -1);
                }
                let width = if for_size < 0 { cap } else { least.max(self.capped(for_size)) };
                let (minimum, natural, ..) = child.measure(orientation, width);
                (minimum, natural, -1, -1)
            })
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            guard((), || {
                if let Some(child) = widget.first_child().filter(WidgetExt::should_layout) {
                    child.allocate(minimum_width(&child).max(self.capped(width)), height, -1, None);
                }
            });
        }
    }

    impl CapLayout {
        fn capped(&self, width: i32) -> i32 {
            self.cap.get().map_or(width, |cap| cap.min(width))
        }
    }
}

impl CapLayout {
    pub fn new(cap: Option<i32>) -> Self {
        let layout: Self = glib::Object::new();
        layout.set_cap(cap);
        layout
    }

    /// The caller asks for a new layout.
    pub fn set_cap(&self, cap: Option<i32>) {
        self.imp().cap.set(cap);
    }
}

glib::wrapper! {
    /// The stack of the ledger total: it gives the baseline of its shown label, so the not-sent count stands on the same baseline.
    pub struct TotalStack(ObjectSubclass<total_stack::TotalStack>)
        @extends gtk::Stack, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod total_stack {
    use super::*;

    #[derive(Default)]
    pub struct TotalStack;

    crate::private_parent!(gtk::Stack, TotalStack);

    #[glib::object_subclass]
    impl ObjectSubclass for TotalStack {
        const NAME: &'static str = "AsbTotalStack";
        type Type = super::TotalStack;
        type ParentType = gtk::Stack;
        type Instance = Instance;
        type Class = Class;
    }

    impl ObjectImpl for TotalStack {}

    impl WidgetImpl for TotalStack {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> Sizes {
            let (minimum, natural, ..) = self.parent_measure(orientation, for_size);
            let shown = self.obj().upcast_ref::<gtk::Stack>().visible_child();
            let shown = shown.filter(|_| orientation == gtk::Orientation::Vertical);
            let (_, _, least_line, natural_line) = shown.map_or(NO_SIZE, |child| child.measure(orientation, for_size));
            (minimum, natural, least_line, natural_line)
        }
    }
}

impl TotalStack {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

impl Default for TotalStack {
    fn default() -> Self {
        Self::new()
    }
}

glib::wrapper! {
    /// The ledger column. In the wide layout its natural width is its minimum, the 340 px times the text scale of its size request: the window box
    /// asks it for its width at its height, and a wrapped head label can give a wider width for that height.
    pub struct LedgerStack(ObjectSubclass<ledger_stack::LedgerStack>)
        @extends gtk::Stack, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod ledger_stack {
    use super::*;

    #[derive(Default)]
    pub struct LedgerStack;

    crate::private_parent!(gtk::Stack, LedgerStack);

    #[glib::object_subclass]
    impl ObjectSubclass for LedgerStack {
        const NAME: &'static str = "AsbLedgerStack";
        type Type = super::LedgerStack;
        type ParentType = gtk::Stack;
        type Instance = Instance;
        type Class = Class;
    }

    impl ObjectImpl for LedgerStack {}

    impl WidgetImpl for LedgerStack {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> Sizes {
            let (minimum, natural, ..) = self.parent_measure(orientation, for_size);
            let is_wide = orientation == gtk::Orientation::Horizontal && self.obj().size_request().0 > 0;
            (minimum, if is_wide { minimum } else { natural }, -1, -1)
        }
    }
}

impl LedgerStack {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

impl Default for LedgerStack {
    fn default() -> Self {
        Self::new()
    }
}

/// A route of the table center: its whole text, and the text with a line break before its arrow
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub whole: String,
    pub broken: String,
}

/// Shows a route whole or broken before its arrow. The full route stays its accessible label.
pub fn set_route(label: &gtk::Label, route: &Route, is_broken: bool) {
    label.set_label(c_text(if is_broken { &route.broken } else { &route.whole }));
    set_accessible_label(label, &route.whole);
}
