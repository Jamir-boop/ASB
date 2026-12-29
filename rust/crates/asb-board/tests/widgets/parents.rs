//! The proof for `ui::subclass`: a subclass of a widget with private structs works as this widget.

use std::cell::Cell;

use asb_board::ui::subclass::{CssChanged, PRIVATE_ROOM, check_parents, check_sizes, hook_css_changed};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, pango};

use crate::harness::{node, picture, settle};

/// A subclass of a private parent and a subclass of this one. Both only call the parent.
macro_rules! private_children {
    ($module:ident, $parent:ty, $child:literal, $grandchild:literal, [$($interface:ty),*]) => {
        mod $module {
            use super::*;

            glib::wrapper! {
                pub struct Child(ObjectSubclass<child::Child>)
                    @extends $parent, gtk::Widget,
                    @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget $(, $interface)*;
            }
            glib::wrapper! {
                pub struct Grandchild(ObjectSubclass<grandchild::Grandchild>)
                    @extends Child, $parent, gtk::Widget,
                    @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget $(, $interface)*;
            }

            private_children!(@class child, Child, $child, $parent, {
                asb_board::private_parent!($parent, Child);
            }, [type Instance = Instance; type Class = Class;]);
            private_children!(@class grandchild, Grandchild, $grandchild, super::Child, {
                asb_board::extends_private_parent!(Grandchild: super::Child, $parent);
            }, []);

            pub fn types() -> [glib::Type; 2] {
                [Child::static_type(), Grandchild::static_type()]
            }
        }
    };
    (@class $module:ident, $name:ident, $type:literal, $parent:ty, { $($structs:tt)* }, [$($types:tt)*]) => {
        mod $module {
            use super::*;

            $($structs)*

            #[derive(Default)]
            pub struct $name {
                text: String,
                allocations: Cell<usize>,
            }

            #[glib::object_subclass]
            impl ObjectSubclass for $name {
                const NAME: &'static str = $type;
                type Type = super::$name;
                type ParentType = $parent;
                $($types)*
            }

            impl ObjectImpl for $name {
                fn constructed(&self) {
                    // A write into the own data must not reach the data of the parent.
                    assert_eq!((self.text.as_str(), self.allocations.get()), ("", 0));
                    self.parent_constructed();
                }
            }

            impl WidgetImpl for $name {
                fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
                    self.parent_measure(orientation, for_size)
                }

                fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
                    self.allocations.set(self.allocations.get() + 1);
                    self.parent_size_allocate(width, height, baseline);
                }

                fn snapshot(&self, snapshot: &gtk::Snapshot) {
                    // GTK does not call the function of a widget with a layout manager, which GtkOverlay has.
                    assert!(self.allocations.get() > 0 || self.obj().layout_manager().is_some());
                    self.parent_snapshot(snapshot);
                }
            }
        }
    };
}

private_children!(label, gtk::Label, "TestLabel", "TestLabelChild", [gtk::AccessibleText]);
private_children!(list_box, gtk::ListBox, "TestListBox", "TestListBoxChild", []);
private_children!(overlay, gtk::Overlay, "TestOverlay", "TestOverlayChild", []);
private_children!(scrolled, gtk::ScrolledWindow, "TestScrolled", "TestScrolledChild", []);
private_children!(stack, gtk::Stack, "TestStack", "TestStackChild", []);

pub fn the_room_holds_the_private_parts_of_the_parents() {
    check_parents().unwrap();
    let room = PRIVATE_ROOM * 8;
    let sizes: Vec<_> = ["GtkLabel", "GtkListBox", "GtkOverlay", "GtkScrolledWindow", "GtkStack"]
        .into_iter()
        .map(|name| (name, glib::Type::from_name(name).unwrap().query_sizes()))
        .collect();
    println!("sizes of (class, instance): {sizes:?}, room {room} for the private part of each");
    assert_eq!(
        check_sizes(&[("GtkLabel", (10, 20)), ("GtkStack", (11, 20))], (10, 20)).unwrap_err(),
        "ASB cannot use this version of GTK: GtkStack needs 11 and 20 bytes, and ASB has room for 10 and 20."
    );
    assert_eq!(check_sizes(&[("GtkLabel", (10, 21))], (10, 20)).unwrap_err().matches("21").count(), 1);
}

trait QuerySizes {
    fn query_sizes(self) -> (u32, u32);
}

impl QuerySizes for glib::Type {
    #[allow(unsafe_code)]
    fn query_sizes(self) -> (u32, u32) {
        use glib::translate::IntoGlib;
        let mut query =
            glib::gobject_ffi::GTypeQuery { type_: 0, type_name: std::ptr::null(), class_size: 0, instance_size: 0 };
        // The call only writes the struct.
        unsafe { glib::gobject_ffi::g_type_query(self.into_glib(), &mut query) };
        (query.class_size, query.instance_size)
    }
}

type Setup = fn(&gtk::Widget);

fn text(text: &str) -> gtk::Label {
    gtk::Label::new(Some(text))
}

fn wrapped(widget: &gtk::Widget) {
    let label: &gtk::Label = widget.downcast_ref().unwrap();
    label.set_label("One sentence that is too long for its line. Another one, with <b>no</b> markup.");
    label.set_wrap(true);
    label.set_selectable(true);
    label.set_natural_wrap_mode(gtk::NaturalWrapMode::Word);
}

fn marked(widget: &gtk::Widget) {
    let label: &gtk::Label = widget.downcast_ref().unwrap();
    label.set_markup("<b>Bold</b> and <a href=\"https://example.com\">a link</a> in one line with an end that is cut");
    label.set_ellipsize(pango::EllipsizeMode::End);
    label.set_lines(2);
    label.set_yalign(1.0);
}

fn listed(widget: &gtk::Widget) {
    let list: &gtk::ListBox = widget.downcast_ref().unwrap();
    for name in ["delta", "alpha", "charlie", "bravo"] {
        list.append(&text(name));
    }
    list.set_sort_func(|one, two| {
        let name = |row: &gtk::ListBoxRow| row.child().and_downcast::<gtk::Label>().unwrap().label();
        name(one).cmp(&name(two)).into()
    });
    list.set_header_func(|row, before| {
        row.set_header(before.map(|_| gtk::Separator::new(gtk::Orientation::Horizontal)).as_ref());
    });
    list.set_filter_func(|row| row.child().and_downcast::<gtk::Label>().unwrap().label() != "delta");
    list.select_row(list.row_at_index(1).as_ref());
}

fn empty_list(widget: &gtk::Widget) {
    widget.downcast_ref::<gtk::ListBox>().unwrap().set_placeholder(Some(&text("No sessions")));
}

fn laid_over(widget: &gtk::Widget) {
    let overlay: &gtk::Overlay = widget.downcast_ref().unwrap();
    overlay.set_child(Some(&text("The content of the overlay")));
    let badge = gtk::Button::with_label("badge");
    badge.set_halign(gtk::Align::End);
    badge.set_valign(gtk::Align::End);
    overlay.add_overlay(&badge);
    let large = text("A second widget over the content that gives the size");
    overlay.add_overlay(&large);
    overlay.set_measure_overlay(&large, true);
    overlay.set_clip_overlay(&badge, true);
}

fn scrolled_content(widget: &gtk::Widget) {
    let scroll: &gtk::ScrolledWindow = widget.downcast_ref().unwrap();
    let lines: Vec<_> = (0..40).map(|line| format!("Line {line} of a text that is wider than the view")).collect();
    scroll.set_child(Some(&text(&lines.join("\n"))));
    scroll.set_policy(gtk::PolicyType::Always, gtk::PolicyType::Always);
    scroll.set_overlay_scrolling(false);
    scroll.set_min_content_height(80);
    scroll.set_has_frame(true);
}

fn stacked(widget: &gtk::Widget) {
    let stack: &gtk::Stack = widget.downcast_ref().unwrap();
    stack.add_titled(&text("short"), Some("one"), "One");
    stack.add_titled(&text("a page\nwith three\nlines"), Some("two"), "Two");
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);
    stack.set_visible_child_name("two");
}

/// A change after the first frames
fn change(widget: &gtk::Widget) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        label.set_label("A new text.\nIt has two lines.");
        label.add_css_class("title-2");
    } else if let Some(list) = widget.downcast_ref::<gtk::ListBox>() {
        list.insert(&text("echo"), 0);
        if let Some(row) = list.row_at_index(2) {
            list.remove(&row);
        }
    } else if let Some(overlay) = widget.downcast_ref::<gtk::Overlay>() {
        overlay.set_child(Some(&text("New content")));
    } else if let Some(scroll) = widget.downcast_ref::<gtk::ScrolledWindow>() {
        scroll.vadjustment().set_value(123.0);
        scroll.set_vscrollbar_policy(gtk::PolicyType::Never);
    } else if let Some(stack) = widget.downcast_ref::<gtk::Stack>() {
        stack.set_visible_child_name("one");
    }
}

/// Everything that the parent class decides about a widget
#[derive(PartialEq)]
struct State {
    sizes: Vec<(i32, i32, i32, i32)>,
    allocation: [i32; 3],
    request_mode: gtk::SizeRequestMode,
    node: Vec<u8>,
    picture: Vec<u8>,
}

fn state(widget: &gtk::Widget) -> State {
    let both = [gtk::Orientation::Horizontal, gtk::Orientation::Vertical];
    // GTK warns for a size below the minimum of the other side.
    let sizes_of = |side: gtk::Orientation, other| {
        let (minimum, natural, ..) = widget.measure(other, -1);
        [-1, minimum, natural, natural + 200].map(|size| widget.measure(side, size))
    };
    let sizes =
        [(both[0], both[1]), (both[1], both[0])].into_iter().flat_map(|(side, other)| sizes_of(side, other)).collect();
    // The drawing has the place of the widget in its parent, which is equal for all: each one has its own parent.
    let node = node(widget).map(|node| node.serialize().to_vec()).unwrap_or_default();
    State {
        sizes,
        allocation: [widget.width(), widget.height(), widget.baseline()],
        request_mode: widget.request_mode(),
        node,
        picture: picture(widget).to_vec(),
    }
}

pub fn a_subclass_of_each_private_parent_is_equal_to_the_parent() {
    let cases: [(glib::Type, [glib::Type; 2], &[Setup]); 5] = [
        (gtk::Label::static_type(), label::types(), &[wrapped, marked]),
        (gtk::ListBox::static_type(), list_box::types(), &[listed, empty_list]),
        (gtk::Overlay::static_type(), overlay::types(), &[laid_over]),
        (gtk::ScrolledWindow::static_type(), scrolled::types(), &[scrolled_content]),
        (gtk::Stack::static_type(), stack::types(), &[stacked]),
    ];
    for (parent, children, setups) in cases {
        for setup in setups {
            // Each widget gets a window of its own, so all have the same place.
            let make = |kind: glib::Type| {
                let widget = glib::Object::with_type(kind).downcast::<gtk::Widget>().unwrap();
                setup(&widget);
                let clamp = adw::Clamp::builder().maximum_size(150).tightening_threshold(150).child(&widget).build();
                let window = gtk::Window::builder().default_width(200).default_height(200).child(&clamp).build();
                window.present();
                settle(&window);
                let first = state(&widget);
                change(&widget);
                settle(&window);
                let second = state(&widget);
                let weak = widget.downgrade();
                window.destroy();
                drop((widget, clamp, window));
                assert!(weak.upgrade().is_none(), "{kind} stays in memory");
                [first, second]
            };
            let expected = make(parent);
            assert!(expected.iter().all(|state| !state.picture.is_empty()), "{parent} draws nothing");
            assert!(expected[0].picture != expected[1].picture, "{parent}: the change shows nothing");
            for child in children {
                assert!(child.is_a(parent));
                assert!(make(child) == expected, "{child} is not equal to {parent}");
            }
            println!("{parent}: 2 subclasses, 2 states: 0 different sizes, drawings, and pixels");
        }
    }
}

mod styled {
    use super::*;

    asb_board::private_parent!(gtk::Label, Styled);

    #[derive(Default)]
    pub struct Styled {
        pub changes: Cell<usize>,
        pub color_seen: Cell<f32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Styled {
        const NAME: &'static str = "TestStyled";
        type Type = super::Styled;
        type ParentType = gtk::Label;
        type Instance = Instance;
        type Class = Class;

        fn class_init(class: &mut Self::Class) {
            hook_css_changed::<Self>(class);
        }
    }

    impl ObjectImpl for Styled {}
    impl WidgetImpl for Styled {}

    impl CssChanged for Styled {
        fn css_changed(&self) {
            self.changes.set(self.changes.get() + 1);
            let label = self.obj();
            let font = label.create_pango_context().font_description().unwrap();
            self.color_seen.set(font.size() as f32);
        }
    }
}

glib::wrapper! {
    pub struct Styled(ObjectSubclass<styled::Styled>)
        @extends gtk::Label, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget;
}

pub fn the_style_hook_calls_the_parent_and_then_the_subclass() {
    let make = |kind: glib::Type| glib::Object::with_type(kind).downcast::<gtk::Label>().unwrap();
    let [plain, styled] = [gtk::Label::static_type(), Styled::static_type()].map(make);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    for label in [&plain, &styled] {
        label.set_label("Text");
        content.append(label);
    }
    let window = gtk::Window::builder().child(&content).build();
    window.present();
    settle(&window);
    let own = styled.downcast_ref::<Styled>().unwrap().imp();
    let (changes, size) = (own.changes.get(), own.color_seen.get());
    assert!(changes > 0);
    for label in [&plain, &styled] {
        label.add_css_class("title-1");
    }
    settle(&window);
    assert!(own.changes.get() > changes);
    assert!(own.color_seen.get() > size, "the hook sees the new style");
    // GtkLabel drops its layout in its own function, so the label has the new size.
    let height = |label: &gtk::Label| label.measure(gtk::Orientation::Vertical, -1);
    assert_eq!(height(&plain), height(&styled));
    window.destroy();
}

mod inner {
    use super::*;

    #[derive(Default)]
    pub struct Inner {
        pub layout: std::cell::OnceCell<gtk::LayoutManager>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Inner {
        const NAME: &'static str = "TestInnerLayout";
        type Type = super::Inner;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for Inner {}

    impl LayoutManagerImpl for Inner {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, widget: &gtk::Widget, side: gtk::Orientation, size: i32) -> (i32, i32, i32, i32) {
            self.layout.get().unwrap().measure(widget, side, size)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            self.layout.get().unwrap().allocate(widget, width, height, baseline);
        }
    }
}

glib::wrapper! {
    pub struct Inner(ObjectSubclass<inner::Inner>) @extends gtk::LayoutManager;
}

pub fn a_layout_manager_can_use_another_one() {
    let box_layout = || gtk::BoxLayout::builder().spacing(7).baseline_child(0).build().upcast();
    let bin_layout = || gtk::BinLayout::new().upcast();
    let layouts: [fn() -> gtk::LayoutManager; 2] = [box_layout, bin_layout];
    for layout in layouts {
        let make = |is_inner: bool| {
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            let wide = text("A text that wraps when the box is narrow");
            wide.set_wrap(true);
            wide.set_hexpand(true);
            content.append(&wide);
            content.append(&gtk::Button::with_label("Open"));
            if is_inner {
                let inner: Inner = glib::Object::new();
                let _ = inner.imp().layout.set(layout());
                content.set_layout_manager(Some(inner));
            } else {
                content.set_layout_manager(Some(layout()));
            }
            let clamp = adw::Clamp::builder().maximum_size(180).tightening_threshold(180).child(&content).build();
            let window = gtk::Window::builder().default_width(200).default_height(200).child(&clamp).build();
            window.present();
            settle(&window);
            let sizes = [-1, 150, 180].map(|size| content.measure(gtk::Orientation::Vertical, size));
            let places: Vec<_> = [content.first_child(), content.last_child()]
                .into_iter()
                .map(|child| child.unwrap().compute_bounds(&content).unwrap())
                .collect();
            let result = (sizes, places, picture(&content));
            window.destroy();
            result
        };
        assert!(make(true) == make(false));
    }
}
