//! The columns of the board and their horizontal scroll.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene};

use super::callback::guard;
use super::host::{self, Card};
use super::strip::SessionStrip;

glib::wrapper! {
    /// One column of cards
    pub struct SessionColumn(ObjectSubclass<column::SessionColumn>)
        @extends gtk::ListBox, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod column {
    use super::*;

    crate::private_parent!(gtk::ListBox, SessionColumn);

    #[derive(Default)]
    pub struct SessionColumn {
        pub is_snapshot_skipped: Cell<bool>,
        pub activation: RefCell<Option<glib::SignalHandlerId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SessionColumn {
        const NAME: &'static str = "AsbSessionColumn";
        type Type = super::SessionColumn;
        type ParentType = gtk::ListBox;
        type Instance = Instance;
        type Class = Class;
    }

    impl ObjectImpl for SessionColumn {}

    impl WidgetImpl for SessionColumn {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (minimum, natural, low, high) = self.parent_measure(orientation, for_size);
            if orientation == gtk::Orientation::Horizontal {
                // Long titles must not let spare strip width make a column wider than the shared width.
                return (minimum, minimum, -1, -1);
            }
            // GtkListBox sets no baseline, and the baseline board then gives 0.
            (minimum, natural, low.max(0), high.max(0))
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || self.obj().snapshot_cards(snapshot));
        }

        fn focus(&self, direction: gtk::DirectionType) -> bool {
            guard((), || self.obj().fill_before_focus());
            self.parent_focus(direction)
        }
    }
}

impl Default for SessionColumn {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionColumn {
    pub fn new() -> Self {
        glib::Object::new()
    }

    fn base(&self) -> &gtk::ListBox {
        self.upcast_ref()
    }

    /// The cards that are children of the column, in the order that GTK draws them
    pub fn cards(&self) -> Vec<gtk::Widget> {
        std::iter::successors(self.first_child(), WidgetExt::next_sibling).collect()
    }

    /// The cards in the internal list of the column. GTK lays out this list: an entry that is no child leaves an empty slot.
    pub fn listed_cards(&self) -> Vec<gtk::Widget> {
        (0..).map_while(|index| self.base().row_at_index(index)).map(Cast::upcast).collect()
    }

    pub fn append(&self, card: &gtk::Widget) {
        self.base().append(card);
    }

    pub fn insert(&self, card: &gtk::Widget, index: usize) {
        self.base().insert(card, index as i32);
    }

    /// The call for a click on a card or for its activation
    pub fn set_activation(&self, activated: impl Fn(&gtk::Widget) + 'static) {
        let handler = self.base().connect_row_activated(move |_, card| activated(card.upcast_ref()));
        if let Some(old) = self.imp().activation.replace(Some(handler)) {
            self.disconnect(old);
        }
    }

    /// Ends the call of `set_activation`.
    pub fn end_activation(&self) {
        if let Some(handler) = self.imp().activation.take() {
            self.disconnect(handler);
        }
    }

    /// The last draw skipped the cards, because the column was outside the view.
    pub fn is_snapshot_skipped(&self) -> bool {
        self.imp().is_snapshot_skipped.get()
    }

    pub fn set_snapshot_skipped(&self, is_skipped: bool) {
        self.imp().is_snapshot_skipped.set(is_skipped);
    }

    fn strip(&self) -> Option<SessionStrip> {
        self.parent()?.downcast().ok()
    }

    /// `None` when the place is not known
    fn is_in_view(&self) -> Option<bool> {
        let host = host::of(self)?;
        let scroll = host.scroll();
        let viewport = scroll.child()?;
        let bounds = self.compute_bounds(&viewport)?;
        let mut left = f64::from(bounds.x());
        let mut right = left + f64::from(bounds.width());
        if self.strip()?.motion_progress() != 0.0
            && let Some(motion) = host.motion_bounds(self)
        {
            let position = scroll.hadjustment().value();
            left = left.min(motion.0 - position);
            right = right.max(motion.1 - position);
        }
        Some(right > 0.0 && left < f64::from(viewport.width()))
    }

    /// Card motion is paint only: the column moves the whole row box, so allocation, input, and focus keep the final layout.
    fn snapshot_cards(&self, snapshot: &gtk::Snapshot) {
        let is_skipped = self.is_in_view() == Some(false);
        self.set_snapshot_skipped(is_skipped);
        if is_skipped {
            return;
        }
        let strip = self.strip();
        let progress = strip.as_ref().map_or(0.0, SessionStrip::motion_progress);
        let mut next = self.first_child();
        while let Some(child) = next {
            let key = || Card::of(&child).map(|card| card.focus_key.clone());
            let strip = strip.as_ref().filter(|_| progress != 0.0);
            match strip.and_then(|strip| strip.motion().get(&key()?).copied()) {
                Some((x, y, fade)) => {
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new((x * progress) as f32, (y * progress) as f32));
                    if fade != 0.0 {
                        snapshot.push_opacity(1.0 - fade * progress);
                    }
                    self.snapshot_child(&child, snapshot);
                    if fade != 0.0 {
                        snapshot.pop();
                    }
                    snapshot.restore();
                }
                None => self.snapshot_child(&child, snapshot),
            }
            next = child.next_sibling();
        }
    }

    /// Tab can move into a column that has no cards yet, so the column gets its cards first.
    fn fill_before_focus(&self) {
        let Some(host) = host::of(self).filter(|_| self.first_child().is_none()) else { return };
        if let Some(number) = host.list_columns().iter().position(|column| column == self) {
            host.fill_columns(&[number]);
        }
    }
}

glib::wrapper! {
    pub struct ColumnScroll(ObjectSubclass<scroll::ColumnScroll>)
        @extends gtk::ScrolledWindow, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod scroll {
    use super::*;

    crate::private_parent!(gtk::ScrolledWindow, ColumnScroll);

    #[derive(Default)]
    pub struct ColumnScroll {
        pub after_layout: RefCell<Option<Rc<dyn Fn()>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ColumnScroll {
        const NAME: &'static str = "AsbColumnScroll";
        type Type = super::ColumnScroll;
        type ParentType = gtk::ScrolledWindow;
        type Instance = Instance;
        type Class = Class;
    }

    impl ObjectImpl for ColumnScroll {}

    impl WidgetImpl for ColumnScroll {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            // Row count follows viewport height; it must not set the window's minimum height.
            if orientation == gtk::Orientation::Vertical {
                return (0, 0, -1, -1);
            }
            let (minimum, natural, ..) = self.parent_measure(orientation, for_size);
            (minimum, natural, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            let after_layout = self.after_layout.borrow().clone();
            if let Some(after_layout) = after_layout {
                guard((), || after_layout());
            }
        }
    }
}

impl Default for ColumnScroll {
    fn default() -> Self {
        Self::new()
    }
}

impl ColumnScroll {
    pub fn new() -> Self {
        glib::Object::new()
    }

    fn base(&self) -> &gtk::ScrolledWindow {
        self.upcast_ref()
    }

    /// New row places are known in the callback, after allocation and before the paint of the same frame.
    pub fn set_after_layout(&self, after_layout: impl Fn() + 'static) {
        self.imp().after_layout.replace(Some(Rc::new(after_layout)));
    }

    pub fn hadjustment(&self) -> gtk::Adjustment {
        self.base().hadjustment()
    }

    /// The viewport
    pub fn child(&self) -> Option<gtk::Widget> {
        self.base().child()
    }
}
