//! Subclasses of the GTK widgets whose parent structs are private in the C headers, and the style hook that the crate does not have.

use std::ffi::c_char;

use gtk::glib::translate::IntoGlib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{ffi, glib};

/// The room for the private part of a parent struct, in pointers. GTK 4.18 uses at most 28 of an instance and 8 of a class, both for `GtkListBox`.
pub const PRIVATE_ROOM: usize = 64;

/// Names `Instance` and `Class` for the subclass `$imp` of a GTK widget whose own structs are private. The real structs are smaller:
/// `check_parents` proves it at the start of the program.
///
/// A subclass of such a subclass needs only `extends_private_parent!`.
#[macro_export]
macro_rules! private_parent {
    ($parent:ty, $imp:ty) => {
        #[repr(C)]
        pub struct Instance {
            parent: ::gtk::ffi::GtkWidget,
            room: [usize; $crate::ui::subclass::PRIVATE_ROOM],
        }

        #[repr(C)]
        pub struct Class {
            parent: ::gtk::ffi::GtkWidgetClass,
            room: [usize; $crate::ui::subclass::PRIVATE_ROOM],
        }

        // Each instance and class struct starts with the one of its parent, and has room for the private part of it.
        #[allow(unsafe_code)]
        unsafe impl ::gtk::glib::subclass::types::InstanceStruct for Instance {
            type Type = $imp;
        }
        #[allow(unsafe_code)]
        unsafe impl ::gtk::glib::subclass::types::ClassStruct for Class {
            type Type = $imp;
        }
        $crate::extends_private_parent!($imp: $parent);
    };
}

/// Lets `$imp` extend each of `$parent`, which is the complete parent chain below `gtk::Widget`.
#[macro_export]
macro_rules! extends_private_parent {
    ($imp:ty: $($parent:ty),+) => {
        // The parents have no virtual methods of their own that a subclass here replaces; `gtk::Widget` sets up its own.
        $(
            #[allow(unsafe_code)]
            unsafe impl ::gtk::glib::subclass::types::IsSubclassable<$imp> for $parent {}
        )+
    };
}

/// The parents of `private_parent!` whose structs are larger here than the room for them, as the text of an error.
pub fn check_parents() -> Result<(), String> {
    let parents = [
        gtk::Label::static_type(),
        gtk::ListBox::static_type(),
        gtk::Overlay::static_type(),
        gtk::ScrolledWindow::static_type(),
        gtk::Stack::static_type(),
    ];
    let room = PRIVATE_ROOM * size_of::<usize>();
    check_sizes(
        &parents.map(|parent| (parent.name(), type_sizes(parent))),
        (size_of::<ffi::GtkWidgetClass>() + room, size_of::<ffi::GtkWidget>() + room),
    )
}

/// Compares the sizes of (class, instance) with the room.
pub fn check_sizes(parents: &[(&str, (usize, usize))], room: (usize, usize)) -> Result<(), String> {
    let too_large = parents.iter().find(|(_, sizes)| sizes.0 > room.0 || sizes.1 > room.1);
    too_large.map_or(Ok(()), |(name, sizes)| {
        Err(format!(
            "ASB cannot use this version of GTK: {name} needs {} and {} bytes, and ASB has room for {} and {}.",
            sizes.0, sizes.1, room.0, room.1
        ))
    })
}

#[allow(unsafe_code)]
fn type_sizes(parent: glib::Type) -> (usize, usize) {
    let no_name: *const c_char = std::ptr::null();
    let mut query = glib::gobject_ffi::GTypeQuery { type_: 0, type_name: no_name, class_size: 0, instance_size: 0 };
    // The crate has no safe form of this call. It only writes the struct.
    unsafe { glib::gobject_ffi::g_type_query(parent.into_glib(), &mut query) };
    (query.class_size as usize, query.instance_size as usize)
}

/// `do_css_changed`: `WidgetImpl` has no such method.
pub trait CssChanged: ObjectSubclass {
    /// Comes after the one of the parent.
    fn css_changed(&self);
}

/// For `class_init`. A subclass inherits it.
#[allow(unsafe_code)]
pub fn hook_css_changed<T: CssChanged>(class: &mut T::Class)
where
    T::Type: IsA<gtk::Widget>,
{
    // The class struct of each widget starts with the one of `GtkWidget`.
    let class = std::ptr::from_mut(class).cast::<ffi::GtkWidgetClass>();
    unsafe { (*class).css_changed = Some(css_changed::<T>) };
}

#[allow(unsafe_code)]
unsafe extern "C" fn css_changed<T: CssChanged>(widget: *mut ffi::GtkWidget, change: *mut ffi::GtkCssStyleChange) {
    // GTK calls this only for an instance of the class that `hook_css_changed` changed.
    unsafe {
        let parent = T::type_data().as_ref().parent_class().cast::<ffi::GtkWidgetClass>();
        if let Some(parent_changed) = (*parent).css_changed {
            parent_changed(widget, change);
        }
        let instance = &*widget.cast::<T::Instance>();
        super::callback::guard((), || instance.imp().css_changed());
    }
}
