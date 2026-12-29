//! Labels that break their lines at sentences.

use std::cell::{Cell, RefCell};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, pango};

use super::callback::{guard, when_idle};
use super::helpers::c_text;
use crate::logic::py;

glib::wrapper! {
    /// A wrapped label. When its text does not fit on one line, each sentence starts a line, if the label line limit allows it.
    /// A one-word last line of a sentence takes the word above when it fits there, as in `CardTitle`.
    /// `SentenceLabel::label` gives the plain text: a break replaces one space with a newline, so both texts have the same byte offsets.
    ///
    /// Change the text only with `SentenceLabel::set_label`, not with the function of `gtk::Label`.
    pub struct SentenceLabel(ObjectSubclass<sentence::SentenceLabel>)
        @extends gtk::Label, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget;
}

mod sentence {
    use super::*;

    crate::private_parent!(gtk::Label, SentenceLabel);

    #[derive(Default)]
    pub struct SentenceLabel {
        pub shown: RefCell<super::Shown>,
        pub is_balance_queued: Cell<bool>,
        pub no_hyphens: Cell<bool>,
        pub fit_sentences: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SentenceLabel {
        const NAME: &'static str = "AsbSentenceLabel";
        type Type = super::SentenceLabel;
        type ParentType = gtk::Label;
        type Instance = Instance;
        type Class = Class;
    }

    impl ObjectImpl for SentenceLabel {}

    impl WidgetImpl for SentenceLabel {
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            guard((), || self.obj().queue_balance(width));
        }
    }
}

/// The lines that a label shows
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// The byte offsets of the spaces that start a sentence on a new line
    pub breaks: Vec<usize>,
    /// The byte ranges that stay on the last line of a sentence
    pub glued: Vec<(usize, usize)>,
}

impl SentenceLabel {
    pub fn new(text: &str) -> Self {
        glib::Object::builder().property("label", c_text(text)).property("xalign", 0f32).build()
    }

    fn base(&self) -> &gtk::Label {
        self.upcast_ref()
    }

    /// The status lines of a tooltip: never add hyphens.
    pub fn set_no_hyphens(&self, no_hyphens: bool) {
        self.imp().no_hyphens.set(no_hyphens);
    }

    /// Break at sentences only when each of them fits on one line.
    pub fn set_fit_sentences(&self, fit_sentences: bool) {
        self.imp().fit_sentences.set(fit_sentences);
    }

    pub fn shown(&self) -> Shown {
        self.imp().shown.borrow().clone()
    }

    pub fn label(&self) -> String {
        self.base().label().replace('\n', " ")
    }

    pub fn set_label(&self, text: &str) {
        if text == self.label() {
            return;
        }
        // Old breaks must not stay on new text; the next allocation breaks and balances again.
        self.imp().shown.take();
        let no_hyphens = self.imp().no_hyphens.get();
        self.base().set_attributes(no_hyphens.then(|| kept(&[], true)).as_ref());
        self.base().set_label(c_text(text));
    }

    fn wrapped(&self, text: &str, width: i32) -> pango::Layout {
        let layout = self.create_pango_layout(Some(text));
        layout.set_width(width.max(1) * pango::SCALE);
        layout.set_wrap(self.base().wrap_mode());
        if self.imp().no_hyphens.get() {
            layout.set_attributes(Some(&kept(&[], true)));
        }
        layout
    }

    /// The spaces that start a sentence on a new line, or none when the greedy wrap stays.
    fn breaks_at(&self, text: &str, width: i32) -> Vec<usize> {
        let spaces = sentence_spaces(text);
        if !self.base().wraps() || spaces.is_empty() || self.wrapped(text, width).line_count() < 2 {
            return Vec::new();
        }
        let broken_lines = self.wrapped(&broken(text, &spaces), width).line_count();
        let fits_on_own_lines = broken_lines as usize == spaces.len() + 1;
        if (1..broken_lines).contains(&self.base().lines()) || self.imp().fit_sentences.get() && !fits_on_own_lines {
            return Vec::new();
        }
        spaces
    }

    /// The byte ranges kept on the last line of a sentence, or none when the greedy breaks stay.
    fn glue_at(&self, text: &str, width: i32, breaks: &[usize]) -> Vec<(usize, usize)> {
        if !self.base().wraps() || !text.contains(' ') {
            return Vec::new();
        }
        let layout = self.wrapped(&broken(text, breaks), width);
        let count = layout.line_count();
        if count < 2 || (1..count).contains(&self.base().lines()) {
            return Vec::new();
        }
        let lines: Vec<_> = layout.lines_readonly().iter().map(|line| (line.start_index(), line.length())).collect();
        let lines: Vec<_> = lines.into_iter().map(|(start, length)| (start as usize, length as usize)).collect();
        let (mut glued, mut begin) = (Vec::new(), 0);
        for end in breaks.iter().copied().chain([text.len()]) {
            // A word never moves to another sentence.
            let sentence: Vec<_> = lines.iter().filter(|line| (begin..end).contains(&line.0)).collect();
            begin = end + 1;
            let [.., (above, length), (last, _)] = sentence[..] else { continue };
            let part = |from: usize, to: usize| text.get(from..to).unwrap_or_default();
            let words = part(*above, above + length).trim_end_matches(py::is_space);
            if py::strip(part(*last, end)).contains(' ') || words.split(' ').count() < 3 {
                continue;
            }
            let start = above + words.rfind(' ').unwrap_or(0) + 1;
            layout.set_attributes(Some(&kept(&[(start, end)], false)));
            // The same number of lines, and the moved word is not cut.
            let moves = |line: &pango::LayoutLine| {
                line.start_index() as usize == start && line.extents().1.width() <= width * pango::SCALE
            };
            if layout.line_count() == count && layout.lines_readonly().iter().any(moves) {
                glued.push((start, end));
            }
        }
        glued
    }

    fn shown_at(&self, width: i32) -> Shown {
        let text = self.label();
        let breaks = self.breaks_at(&text, width);
        let glued = self.glue_at(&text, width, &breaks);
        Shown { breaks, glued }
    }

    fn queue_balance(&self, width: i32) {
        if !self.imp().is_balance_queued.get() && self.shown_at(width) != *self.imp().shown.borrow() {
            self.imp().is_balance_queued.set(true);
            when_idle(self, Self::balance);
        }
    }

    fn balance(&self) {
        self.imp().is_balance_queued.set(false);
        let shown = self.shown_at(self.width());
        let old = self.imp().shown.replace(shown.clone());
        if shown.breaks != old.breaks {
            self.base().set_label(&broken(&self.label(), &shown.breaks));
        }
        let no_hyphens = self.imp().no_hyphens.get();
        let has_attributes = !shown.glued.is_empty() || no_hyphens;
        self.base().set_attributes(has_attributes.then(|| kept(&shown.glued, no_hyphens)).as_ref());
    }
}

/// A sentence ends with ".", "?", or "!" and a space follows; a sentence break replaces that space.
fn sentence_spaces(text: &str) -> Vec<usize> {
    // Python tests the bytes here, so only the white space of ASCII counts.
    let is_break =
        |around: &[u8]| matches!(around, [b'.' | b'?' | b'!', b' ', after] if !matches!(after, b' ' | b'\t'..=b'\r'));
    text.as_bytes().windows(3).enumerate().filter(|(_, around)| is_break(around)).map(|(index, _)| index + 1).collect()
}

fn broken(text: &str, breaks: &[usize]) -> String {
    text.char_indices().map(|(index, char)| if breaks.contains(&index) { '\n' } else { char }).collect()
}

/// Attributes with no line break in each (start, end) range, and optionally no inserted hyphens.
fn kept(ranges: &[(usize, usize)], no_hyphens: bool) -> pango::AttrList {
    let attributes = pango::AttrList::new();
    if no_hyphens {
        attributes.insert(pango::AttrInt::new_insert_hyphens(false));
    }
    for (start, end) in ranges {
        let mut keep = pango::AttrInt::new_allow_breaks(false);
        keep.set_start_index(*start as u32);
        keep.set_end_index(*end as u32);
        attributes.insert(keep);
    }
    attributes
}

glib::wrapper! {
    /// The toast overlay clamps its preferred width without measuring its height again.
    pub struct ToastTitle(ObjectSubclass<toast::ToastTitle>)
        @extends SentenceLabel, gtk::Label, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget;
}

mod toast {
    use super::*;

    crate::extends_private_parent!(ToastTitle: super::SentenceLabel, gtk::Label);

    #[derive(Default)]
    pub struct ToastTitle {
        width: Cell<Option<i32>>,
        is_resize_queued: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ToastTitle {
        const NAME: &'static str = "AsbToastTitle";
        type Type = super::ToastTitle;
        type ParentType = super::SentenceLabel;
    }

    impl ObjectImpl for ToastTitle {}

    impl WidgetImpl for ToastTitle {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                let (minimum, natural, ..) = self.parent_measure(orientation, -1);
                return (minimum, guard(natural, || self.whole_width(natural)), -1, -1);
            }
            let for_size = match self.width.get() {
                Some(width) if for_size >= 0 => for_size.min(width),
                Some(width) => width,
                None => for_size,
            };
            self.parent_measure(orientation, for_size)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if self.width.replace(Some(width)) != Some(width) && !self.is_resize_queued.replace(true) {
                when_idle(&*self.obj(), |title| {
                    title.imp().is_resize_queued.set(false);
                    title.queue_resize();
                });
            }
        }
    }

    impl ToastTitle {
        /// The natural width stays the whole text on one line, so a board that becomes wide shows one line again.
        fn whole_width(&self, natural: i32) -> i32 {
            let title = self.obj();
            let title: &super::SentenceLabel = title.upcast_ref();
            if title.imp().shown.borrow().breaks.is_empty() {
                return natural;
            }
            let width = title.create_pango_layout(Some(&title.label())).extents().1.width();
            natural.max(pango::units_to_double(width).ceil() as i32)
        }
    }
}

impl ToastTitle {
    pub fn new(text: &str) -> Self {
        glib::Object::builder().property("label", c_text(text)).property("xalign", 0f32).build()
    }
}

/// `PanelCaption`: a row panel caption, with the sentence breaks and the balance of `SentenceLabel`.
pub fn panel_caption() -> SentenceLabel {
    let caption = SentenceLabel::new("");
    caption.add_css_class("asb-panel-caption");
    caption
}
