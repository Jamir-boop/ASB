//! The texts of a card that ASB cuts itself.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, pango};

use super::callback::{guard, when_idle};
use super::helpers::{c_text, set_accessible_label};
use super::host::{self, Card};
use super::subclass::{CssChanged, hook_css_changed};
use crate::logic::cards::ellipsis::ellipsis_cut;
use crate::logic::py;
use crate::logic::zoom::{corner_reserve, zoomed};

fn pixels(units: i32) -> f64 {
    pango::units_to_double(units)
}

/// `ellipsis_cut` of a Pango layout at a width in pixels; the layout keeps the shown text, which fits.
pub fn layout_cut(layout: &pango::Layout, text: &str, width: i32) -> String {
    layout.set_ellipsize(pango::EllipsizeMode::None);
    layout.set_width(-1);
    let shown = ellipsis_cut(text, f64::from(width) * f64::from(pango::SCALE), |value| width_of(layout, value));
    layout.set_text(c_text(&shown));
    shown
}

/// The width of a text in Pango units
fn width_of(layout: &pango::Layout, text: &str) -> f64 {
    layout.set_text(c_text(text));
    f64::from(layout.size().0)
}

/// A copy of the layout for the measure of single lines
fn measure_copy(layout: &pango::Layout) -> pango::Layout {
    let measure = layout.copy();
    measure.set_width(-1);
    measure.set_ellipsize(pango::EllipsizeMode::None);
    measure
}

/// The left edge, in the widget, of the wide, untagged pocket of its card while the card has hover or key focus; else `None`.
pub fn pocket_fade(widget: &impl IsA<gtk::Widget>) -> Option<f64> {
    let card = widget.ancestor(gtk::ListBoxRow::static_type())?;
    let pocket = Card::of(&card)?.parts.borrow().actions.clone()?;
    let is_covered = pocket.has_css_class("asb-corner-wide")
        && !pocket.has_css_class("asb-corner-tagged")
        && !card.has_css_class("asb-dismissed")
        && (card.has_css_class("asb-hovered") || card.has_css_class("asb-key-focus"));
    is_covered.then(|| pocket.compute_bounds(widget)).flatten().map(|bounds| f64::from(bounds.x()))
}

glib::wrapper! {
    /// One title, with a reserved first line and a full-width last line.
    pub struct CardTitle(ObjectSubclass<card_title::CardTitle>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

/// The two lines of a title at one width and corner size
pub struct TitleLayouts {
    key: (i32, i32),
    pub first: pango::Layout,
    pub second: pango::Layout,
    /// The place of the second line
    pub offset: f64,
    pub has_two_lines: bool,
}

mod card_title {
    use super::*;

    #[derive(Default)]
    pub struct CardTitle {
        pub text: RefCell<String>,
        pub layouts: RefCell<Option<Rc<TitleLayouts>>>,
        measured_two_lines: Cell<Option<bool>>,
        is_resize_queued: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CardTitle {
        const NAME: &'static str = "AsbCardTitle";
        type Type = super::CardTitle;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            hook_css_changed::<Self>(class);
        }
    }

    impl ObjectImpl for CardTitle {}

    impl CssChanged for CardTitle {
        fn css_changed(&self) {
            self.layouts.take();
            self.obj().queue_resize();
        }
    }

    impl WidgetImpl for CardTitle {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let is_width = orientation == gtk::Orientation::Horizontal;
            let height = if is_width { 0 } else { guard(0, || self.height_request()) };
            (height, height, -1, -1)
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            guard((), || {
                let has_two_lines = self.obj().title_layouts(width).has_two_lines;
                if Some(has_two_lines) != self.measured_two_lines.get() && !self.is_resize_queued.replace(true) {
                    when_idle(&*self.obj(), |title| {
                        title.imp().is_resize_queued.set(false);
                        title.queue_resize();
                    });
                }
            });
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || {
                let title = self.obj();
                let lines = title.title_layouts(title.width());
                let first = title.pocket_line(&lines.first);
                snapshot.append_layout(first.as_ref().unwrap_or(&lines.first), &title.color());
                if lines.has_two_lines {
                    snapshot.translate(&graphene::Point::new(0.0, lines.offset as f32));
                    snapshot.append_layout(&lines.second, &title.color());
                }
            });
        }
    }

    impl CardTitle {
        fn height_request(&self) -> i32 {
            let title = self.obj();
            // Every request uses the allocated width, so a parent that asks at another width gets the same lines.
            // Before the first allocation the request is the two-line block; the allocation then measures again.
            let width = title.width();
            let lines = title.title_layouts(if width == 0 { 203 } else { width });
            let has_two_lines = lines.has_two_lines || width == 0;
            self.measured_two_lines.set(Some(has_two_lines));
            // The two-line block keeps its 32 px (at the board zoom); a one-line block ends where line 2 would end, so the state line
            // moves up by line 2.
            let bottom = (lines.offset + f64::from(lines.second.pixel_size().1)).ceil() as i32;
            let block = zoomed(32.0, host::board_zoom(&*title)).max(bottom);
            if has_two_lines { block } else { block - py::round_half_even(lines.offset) as i32 }
        }
    }
}

impl Default for CardTitle {
    fn default() -> Self {
        Self::new()
    }
}

impl CardTitle {
    pub fn new() -> Self {
        let title: Self = glib::Object::builder().property("hexpand", true).build();
        title.add_css_class("asb-title");
        title
    }

    pub fn label(&self) -> String {
        self.imp().text.borrow().clone()
    }

    pub fn set_label(&self, text: &str) {
        if text != *self.imp().text.borrow() {
            self.imp().text.replace(text.into());
            self.imp().layouts.take();
            self.queue_resize();
        }
    }

    pub fn title_layouts(&self, width: i32) -> Rc<TitleLayouts> {
        let width = width.max(1);
        // Line 1 keeps clear of the corner at rest, which grows with the board zoom.
        let key = (width, corner_reserve(host::board_zoom(self)));
        let known = self.imp().layouts.borrow().clone().filter(|layouts| layouts.key == key);
        known.unwrap_or_else(|| {
            let layouts = Rc::new(self.new_layouts(key));
            self.imp().layouts.replace(Some(layouts.clone()));
            layouts
        })
    }

    fn new_layouts(&self, key: (i32, i32)) -> TitleLayouts {
        let (width, reserve) = key;
        let text = self.label();
        let first = self.create_pango_layout(Some(c_text(&format!("{text}\n."))));
        first.set_width((width - reserve).max(1) * pango::SCALE);
        first.set_wrap(pango::WrapMode::WordChar);
        // Line 2 starts where Pango puts the second line of one wrapped layout, as in the old two-line label.
        let mut lines = first.iter();
        lines.next_line();
        let offset = pixels(lines.line_yrange().0);
        first.set_text(c_text(&text));
        let end = first.line_readonly(0).map_or(0, |line| line.length() as usize);
        let (start, rest) = text.split_at_checked(end).unwrap_or((&text, ""));
        let rest = rest.trim_start_matches(py::is_space);
        first.set_text(c_text(start.trim_end_matches(py::is_space)));
        first.set_ellipsize(pango::EllipsizeMode::End);
        first.set_height(-1);
        let second = self.create_pango_layout(Some(c_text(rest)));
        // Line 2 ends with "…" right after its last visible character, not after a space.
        layout_cut(&second, rest, width);
        // Avoid a one-word last line when the preceding word fits there without a cut.
        let shown = first.text();
        let has_one_word = !rest.is_empty() && !rest.contains(' ') && !second.text().contains('…');
        if let Some((before, word)) = shown.rsplit_once(' ').filter(|(before, _)| has_one_word && before.contains(' '))
        {
            if width_of(&second, &format!("{word} {rest}")) <= f64::from(width) * f64::from(pango::SCALE) {
                first.set_text(before);
            } else {
                second.set_text(c_text(rest));
            }
        }
        second.set_width(width * pango::SCALE);
        second.set_ellipsize(pango::EllipsizeMode::End);
        second.set_height(-1);
        TitleLayouts { key, first, second, offset, has_two_lines: !rest.is_empty() }
    }

    /// Line 1 before an untagged, visible pocket that it reaches: a copy of the layout with the longest whole-word start whose
    /// "…" ends at or left of the fade; when not even the first word fits, the longest start in whole glyphs (the folder rule).
    /// `None` when line 1 ends left of the fade. Line breaks stay unchanged.
    pub fn pocket_line(&self, first: &pango::Layout) -> Option<pango::Layout> {
        let fade = pocket_fade(self)?;
        let text = first.text();
        let measure = measure_copy(first);
        let width = |value: &str| width_of(&measure, value) / f64::from(pango::SCALE);
        if text.is_empty() || width(&text) <= fade {
            return None;
        }
        let mut shown = None;
        for (end, _) in text.match_indices(' ') {
            let start = text[..end].trim_end_matches(py::is_space);
            if start.is_empty() {
                continue;
            }
            let start = format!("{start}…");
            if width(&start) > fade {
                break;
            }
            shown = Some(start);
        }
        let shown = shown.unwrap_or_else(|| ellipsis_cut(&text, fade, width));
        measure.set_text(&shown);
        Some(measure)
    }
}

glib::wrapper! {
    /// The Comfortable folder line. Before a pocket that it reaches, it ends with "…" at or left of the fade, as title line 1, but
    /// with whole glyphs: a folder name is one word. The label keeps its text and allocation; only the drawn text changes.
    pub struct FolderCaption(ObjectSubclass<folder::FolderCaption>)
        @extends gtk::Label, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget;
}

mod folder {
    use super::*;

    crate::private_parent!(gtk::Label, FolderCaption);

    #[derive(Default)]
    pub struct FolderCaption;

    #[glib::object_subclass]
    impl ObjectSubclass for FolderCaption {
        const NAME: &'static str = "AsbFolderCaption";
        type Type = super::FolderCaption;
        type ParentType = gtk::Label;
        type Instance = Instance;
        type Class = Class;
    }

    impl ObjectImpl for FolderCaption {}

    impl WidgetImpl for FolderCaption {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let label = self.obj();
            let Some(layout) = guard(None, || label.pocket_layout()) else {
                self.parent_snapshot(snapshot);
                return;
            };
            // The place where GtkLabel draws a start-aligned line: on the allocated baseline, else centered by its logical height.
            let (_, logical) = layout.pixel_extents();
            let y = match label.baseline() {
                -1 => {
                    let free = f64::from(label.height() - logical.height());
                    (free * f64::from(label.upcast_ref::<gtk::Label>().yalign())).floor()
                }
                baseline => f64::from(baseline) - pixels(layout.baseline()),
            };
            snapshot.translate(&graphene::Point::new(-logical.x() as f32, y as f32));
            snapshot.append_layout(&layout, &label.color());
        }
    }
}

impl Default for FolderCaption {
    fn default() -> Self {
        Self::new()
    }
}

impl FolderCaption {
    pub fn new() -> Self {
        glib::Object::builder().property("xalign", 0f32).build()
    }

    /// The cut folder line as a layout, or `None` when the folder line draws as it is.
    pub fn pocket_layout(&self) -> Option<pango::Layout> {
        let fade = pocket_fade(self)? * f64::from(pango::SCALE);
        let label: &gtk::Label = self.upcast_ref();
        let text = label.label();
        if text.is_empty() {
            return None;
        }
        let measure = measure_copy(&label.layout());
        if width_of(&measure, &text) <= fade {
            return None;
        }
        let shown = ellipsis_cut(&text, fade, |value| width_of(&measure, value));
        measure.set_text(&shown);
        Some(measure)
    }
}

glib::wrapper! {
    /// The one-line Compact title. When it does not fit, it shows its longest start that fits with "…" right after its last
    /// visible character (Pango's own cut can leave a space before the "…"). The size requests stay those of the full title,
    /// so the cut never changes the allocation: the cut follows in an idle callback after a text, style, or width change.
    ///
    /// Change the text only with `CompactTitle::set_label`, not with the function of `gtk::Label`.
    pub struct CompactTitle(ObjectSubclass<compact::CompactTitle>)
        @extends gtk::Label, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget;
}

/// The text, the width, and the font of a cut
type CutKey = (String, i32, String);

mod compact {
    use super::*;

    crate::private_parent!(gtk::Label, CompactTitle);

    #[derive(Default)]
    pub struct CompactTitle {
        pub text: RefCell<String>,
        /// The natural width of the full title
        pub natural: Cell<Option<i32>>,
        pub cut_key: RefCell<Option<CutKey>>,
        pub is_cut_queued: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CompactTitle {
        const NAME: &'static str = "AsbCompactTitle";
        type Type = super::CompactTitle;
        type ParentType = gtk::Label;
        type Instance = Instance;
        type Class = Class;

        fn class_init(class: &mut Self::Class) {
            hook_css_changed::<Self>(class);
        }
    }

    impl ObjectImpl for CompactTitle {}

    impl CssChanged for CompactTitle {
        fn css_changed(&self) {
            self.obj().queue_cut();
        }
    }

    impl WidgetImpl for CompactTitle {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (minimum, natural, low, high) = self.parent_measure(orientation, for_size);
            if orientation == gtk::Orientation::Horizontal {
                // A width has no baseline.
                return (minimum, self.natural.get().map_or(natural, |natural| natural.max(minimum)), -1, -1);
            }
            (minimum, natural, low, high)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if self.cut_key.borrow().as_ref().is_none_or(|key| key.1 != width) {
                self.obj().queue_cut();
            }
        }
    }

    impl CompactTitle {
        /// The natural width of the text that the label has now
        pub fn label_width(&self) -> i32 {
            self.parent_measure(gtk::Orientation::Horizontal, -1).1
        }
    }
}

impl Default for CompactTitle {
    fn default() -> Self {
        Self::new()
    }
}

impl CompactTitle {
    pub fn new() -> Self {
        let title: Self = glib::Object::builder()
            .property("xalign", 0f32)
            .property("single-line-mode", true)
            .property("ellipsize", pango::EllipsizeMode::End)
            .property("hexpand", true)
            .build();
        title.add_css_class("asb-title");
        title
    }

    fn base(&self) -> &gtk::Label {
        self.upcast_ref()
    }

    /// The full title
    pub fn label(&self) -> String {
        self.imp().text.borrow().clone()
    }

    pub fn set_label(&self, text: &str) {
        if text != *self.imp().text.borrow() {
            self.imp().text.replace(text.into());
            self.imp().natural.set(None);
            self.base().set_label(c_text(text));
            // The accessible name keeps the full title.
            set_accessible_label(self, text);
            self.queue_cut();
        }
    }

    fn queue_cut(&self) {
        if !self.imp().is_cut_queued.replace(true) {
            when_idle(self, |title| {
                title.show_cut();
                if let Some(caption) = title.downcast_ref::<WhereCaption>() {
                    caption.choose_age();
                }
            });
        }
    }

    fn show_cut(&self) {
        let imp = self.imp();
        imp.is_cut_queued.set(false);
        if self.root().is_none() {
            return;
        }
        let text = self.label();
        let font = self.pango_context().font_description().map_or_else(String::new, |font| font.to_string());
        let key = (text.clone(), self.width(), font);
        let old = imp.cut_key.borrow().clone();
        if old.as_ref() == Some(&key) {
            return;
        }
        if imp.natural.get().is_none() || old.is_none_or(|old| old.2 != key.2) {
            // The natural width of the full title, measured with the full text in the label.
            if self.base().label() != text {
                self.base().set_label(c_text(&text));
            }
            let natural = Some(imp.label_width());
            if imp.natural.replace(natural).is_some_and(|old| Some(old) != natural) {
                // GTK measured with the old natural width after the style change.
                self.queue_resize();
            }
        }
        let width = key.1;
        imp.cut_key.replace(Some(key));
        let shown = if width > 0 { self.cut_text(&text, width) } else { text.clone() };
        if self.base().label() != shown {
            self.base().set_label(c_text(&shown));
            set_accessible_label(self, &text);
        }
    }

    fn cut_text(&self, text: &str, width: i32) -> String {
        let layout = self.create_pango_layout(Some(""));
        if !self.is::<WhereCaption>() {
            return layout_cut(&layout, text, width);
        }
        let Some(name) = text.strip_suffix(" ·") else { return text.into() };
        let width = f64::from(width) * f64::from(pango::SCALE);
        ellipsis_cut(name, width, |value| width_of(&layout, &format!("{value} ·"))) + " ·"
    }
}

glib::wrapper! {
    /// The expanding start of a Comfortable footer where box: its width is the free width of the line. A width change asks the
    /// where caption to check its age form again. A plain widget: GTK skips the allocation function of a widget with a layout manager.
    pub struct FreeSpace(ObjectSubclass<free_space::FreeSpace>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod free_space {
    use super::*;

    #[derive(Default)]
    pub struct FreeSpace {
        pub caption: glib::WeakRef<super::WhereCaption>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FreeSpace {
        const NAME: &'static str = "AsbFreeSpace";
        type Type = super::FreeSpace;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for FreeSpace {}

    impl WidgetImpl for FreeSpace {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, _width: i32, _height: i32, _baseline: i32) {
            if let Some(caption) = self.caption.upgrade() {
                caption.upcast_ref::<super::CompactTitle>().queue_cut();
            }
        }
    }
}

glib::wrapper! {
    /// The Comfortable where caption, `<name> ·`. When it does not fit, the name shows its longest start that fits with "…" right
    /// after its last visible character, and the " ·" after it stays whole. A caption without the separator keeps the Pango cut.
    /// When the line has no room for the whole name and the whole age, the age after it drops " ago" first; the whole age comes
    /// back when the free width of the line (`free_space`) holds the " ago" width again. The checks run in the cut idle.
    pub struct WhereCaption(ObjectSubclass<where_caption::WhereCaption>)
        @extends CompactTitle, gtk::Label, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget;
}

mod where_caption {
    use super::*;

    crate::extends_private_parent!(WhereCaption: super::CompactTitle, gtk::Label);

    #[derive(Default)]
    pub struct WhereCaption {
        pub age: RefCell<Option<gtk::Label>>,
        pub age_text: RefCell<String>,
        pub is_age_short: Cell<bool>,
        pub space: RefCell<Option<super::FreeSpace>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WhereCaption {
        const NAME: &'static str = "AsbWhereCaption";
        type Type = super::WhereCaption;
        type ParentType = super::CompactTitle;
    }

    impl ObjectImpl for WhereCaption {}
    impl WidgetImpl for WhereCaption {}
}

const AGO: &str = " ago";

impl WhereCaption {
    pub fn new(age: Option<&gtk::Label>) -> Self {
        let caption: Self =
            glib::Object::builder().property("xalign", 0f32).property("ellipsize", pango::EllipsizeMode::End).build();
        caption.imp().age.replace(age.cloned());
        caption.imp().age_text.replace(age.map_or_else(String::new, |age| age.label().into()));
        caption
    }

    pub fn label(&self) -> String {
        self.upcast_ref::<CompactTitle>().label()
    }

    pub fn set_label(&self, text: &str) {
        self.upcast_ref::<CompactTitle>().set_label(text);
    }

    /// The widget for the free width of the line. The line adds it before the caption.
    pub fn free_space(&self) -> FreeSpace {
        let space: FreeSpace = glib::Object::builder()
            .property("hexpand", true)
            .property("can-target", false)
            .property("accessible-role", gtk::AccessibleRole::Presentation)
            .build();
        space.imp().caption.set(Some(self));
        self.imp().space.replace(Some(space.clone()));
        space
    }

    pub fn is_age_short(&self) -> bool {
        self.imp().is_age_short.get()
    }

    /// Show the age text in the age label: whole, or without " ago" while the line has no room for it.
    pub fn set_age(&self, text: &str) {
        self.imp().age_text.replace(text.into());
        self.show_age(self.is_age_short());
    }

    pub fn show_age(&self, is_short: bool) {
        let age_text = self.imp().age_text.borrow().clone();
        // The own `visible` property, as in the baseline: also true for a caption in a hidden box.
        let is_line = is_short && self.get_visible() && self.label().ends_with(" ·");
        let short = age_text.strip_suffix(AGO).filter(|_| is_line);
        self.imp().is_age_short.set(short.is_some());
        let shown = short.unwrap_or(&age_text);
        if let Some(age) = &*self.imp().age.borrow()
            && age.label() != shown
        {
            age.set_label(c_text(shown));
        }
    }

    /// After the cut of the caption
    fn choose_age(&self) {
        let imp = self.imp();
        let (age, space) = (imp.age.borrow().clone(), imp.space.borrow().clone());
        let natural = self.upcast_ref::<CompactTitle>().imp().natural.get();
        let width = self.width();
        let (Some(age), Some(space), Some(natural)) = (age, space, natural) else { return };
        if width <= 0 {
            return;
        }
        if !imp.is_age_short.get() {
            if width < natural {
                self.show_age(true);
            }
            return;
        }
        let measure = |text: &str| age.create_pango_layout(Some(c_text(text))).pixel_size().0;
        let age_text = imp.age_text.borrow().clone();
        // The whole age needs the " ago" width more than the short age; the free width of the line must hold it.
        let short: String = age_text.strip_suffix(AGO).unwrap_or(&age_text).into();
        if space.width() >= measure(&age_text) - measure(&short) && width >= natural {
            self.show_age(false);
        }
    }
}
