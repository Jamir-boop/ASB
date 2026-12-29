//! The calls of GObject, GLib, GDK, and Windows that no used crate has in a safe form.

use std::any::Any;
use std::rc::Rc;
use std::sync::LazyLock;

use gtk::glib::gobject_ffi;
use gtk::glib::translate::{FromGlibPtrBorrow, IntoGlib};
use gtk::prelude::*;
use gtk::{glib, glib::ffi as glib_ffi};

use super::callback::guard;
use super::host::Card;

static CARD: LazyLock<glib::Quark> = LazyLock::new(|| glib::Quark::from_str("asb-card"));

/// Keeps the data of a card with its widget, until the widget is gone.
#[allow(unsafe_code)]
pub fn set_card(widget: &gtk::Widget, card: Rc<Card>) {
    // Only this function and `card` use the key, so the type is always `Rc<Card>`.
    unsafe { widget.set_qdata(*CARD, card) };
}

#[allow(unsafe_code)]
pub fn card(widget: &gtk::Widget) -> Option<Rc<Card>> {
    // The widget owns the value during the clone, and only `set_card` sets it.
    unsafe { widget.qdata::<Rc<Card>>(*CARD).map(|card| card.as_ref().clone()) }
}

static DATA: LazyLock<glib::Quark> = LazyLock::new(|| glib::Quark::from_str("asb-data"));

/// Keeps a value with an object, until the object is gone or gets another value.
#[allow(unsafe_code)]
pub fn set_data<T: 'static>(object: &impl IsA<glib::Object>, data: Rc<T>) {
    // Only this function and `data` use the key, so the type is always `Rc<dyn Any>`.
    unsafe { object.set_qdata::<Rc<dyn Any>>(*DATA, data) };
}

/// The value of `set_data`. `None` without one, and for a value of another type.
#[allow(unsafe_code)]
pub fn data<T: 'static>(object: &impl IsA<glib::Object>) -> Option<Rc<T>> {
    // The object owns the value during the clone, and only `set_data` sets it.
    unsafe { object.qdata::<Rc<dyn Any>>(*DATA).map(|data| data.as_ref().clone()) }?.downcast().ok()
}

/// The sizes of a widget in px at zoom 100, which the board zoom scales
#[derive(Clone, Copy, Debug, Default)]
pub struct BaseSize {
    /// The size of an icon or of a drawn mark
    pub icon: Option<i32>,
    /// The space between the children of a box
    pub spacing: Option<i32>,
}

static BASE_SIZE: LazyLock<glib::Quark> = LazyLock::new(|| glib::Quark::from_str("asb-base-size"));

/// Keeps the sizes with the widget, so that a walk over a card, the row panel, or a tooltip finds them again.
#[allow(unsafe_code)]
pub fn set_base_size(widget: &gtk::Widget, size: BaseSize) {
    // Only this function and `base_size` use the key, so the type is always `BaseSize`.
    unsafe { widget.set_qdata(*BASE_SIZE, size) };
}

#[allow(unsafe_code)]
pub fn base_size(widget: &gtk::Widget) -> BaseSize {
    // The widget owns the value during the copy, and only `set_base_size` sets it.
    unsafe { widget.qdata::<BaseSize>(*BASE_SIZE).map(|size| *size.as_ref()) }.unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverChange {
    Map,
    Unmap,
}

type PopoverHook = Rc<dyn Fn(&gtk::Popover, PopoverChange)>;

/// The signals and the IDs of the hooks, which end with this value.
pub struct EmissionHook([(u32, std::ffi::c_ulong); 2]);

/// Calls `hook` for each popover of the program that maps or unmaps, also for those that GTK makes inside its widgets.
#[allow(unsafe_code)]
pub fn on_any_popover(hook: impl Fn(&gtk::Popover, PopoverChange) + 'static) -> EmissionHook {
    unsafe extern "C" fn emitted(
        _hint: *mut gobject_ffi::GSignalInvocationHint,
        count: u32,
        values: *const gobject_ffi::GValue,
        data: glib_ffi::gpointer,
    ) -> glib_ffi::gboolean {
        // GObject gives the widget as the first value, and `data` lives until `free` below.
        let (widget, (hook, change)) = unsafe {
            if count == 0 {
                return glib_ffi::GTRUE;
            }
            let widget = gobject_ffi::g_value_get_object(values).cast::<gtk::ffi::GtkWidget>();
            (gtk::Widget::from_glib_borrow(widget), &*data.cast::<(PopoverHook, PopoverChange)>())
        };
        if let Some(popover) = widget.downcast_ref::<gtk::Popover>() {
            guard((), || hook(popover, *change));
        }
        glib_ffi::GTRUE
    }
    unsafe extern "C" fn free(data: glib_ffi::gpointer) {
        drop(unsafe { Box::from_raw(data.cast::<(PopoverHook, PopoverChange)>()) });
    }
    let hook: PopoverHook = Rc::new(hook);
    // The class must exist before the search for its signals.
    let _class = glib::Class::<gtk::Popover>::from_type(gtk::Popover::static_type());
    EmissionHook([("map", PopoverChange::Map), ("unmap", PopoverChange::Unmap)].map(|(name, change)| {
        let signal = glib::subclass::SignalId::lookup(name, gtk::Widget::static_type()).map_or(0, |id| id.into_glib());
        let data = Box::into_raw(Box::new((hook.clone(), change)));
        let id = unsafe { gobject_ffi::g_signal_add_emission_hook(signal, 0, Some(emitted), data.cast(), Some(free)) };
        (signal, id)
    }))
}

impl Drop for EmissionHook {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        for (signal, id) in self.0 {
            unsafe { gobject_ffi::g_signal_remove_emission_hook(signal, id) };
        }
    }
}

/// Runs the callback in the main loop when the process gets the signal, for example `libc::SIGTERM`.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn on_unix_signal(signal: i32, callback: impl Fn() -> glib::ControlFlow + 'static) {
    use glib::ControlFlow;

    type Callback = Box<dyn Fn() -> ControlFlow>;
    unsafe extern "C" {
        // `glib-sys` has this function only for its own Unix crate. GLib is already linked.
        fn g_unix_signal_add_full(
            priority: i32,
            signal: i32,
            handler: glib_ffi::GSourceFunc,
            data: glib_ffi::gpointer,
            free: glib_ffi::GDestroyNotify,
        ) -> u32;
    }
    unsafe extern "C" fn received(data: glib_ffi::gpointer) -> glib_ffi::gboolean {
        let callback = unsafe { &*data.cast::<Callback>() };
        guard(ControlFlow::Break, callback).into_glib()
    }
    unsafe extern "C" fn free(data: glib_ffi::gpointer) {
        drop(unsafe { Box::from_raw(data.cast::<Callback>()) });
    }
    let callback: Callback = Box::new(callback);
    let data = Box::into_raw(Box::new(callback));
    // GLib frees the callback when the source ends.
    unsafe { g_unix_signal_add_full(glib_ffi::G_PRIORITY_DEFAULT, signal, Some(received), data.cast(), Some(free)) };
}

/// What the board on Windows does before its first thread and its first window. Only `main` calls it.
///
/// The launcher puts the folder of GTK first in PATH, because Windows looks there for the libraries at the start of the board. The programs that the board
/// starts must not find the programs of MSYS2 there, so PATH gets its old value again. Libraries that GTK opens later need the folder too.
///
/// Its own AppUserModelID gives the board its own taskbar button, with the name and the icon of the Start menu link.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn start_on_windows() {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, SetDllDirectoryW};
    use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows_sys::core::w;

    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let mut file = [0; 1024];
    // No used crate has these calls. Each text ends with a NUL and lives during its call, and the second call writes at most the length of `file`.
    let length = unsafe { GetModuleFileNameW(GetModuleHandleW(w!("libgtk-4-1.dll")), file.as_mut_ptr(), 1024) };
    let file = String::from_utf16_lossy(&file[..length as usize]);
    let folder = file.rsplit_once('\\').map_or("", |(folder, _)| folder);
    let path = std::env::var("PATH").unwrap_or_default();
    // Only this thread runs.
    unsafe {
        if let Some(path) = crate::logic::cards::start::path_without_library_folder(&path, folder)
            && SetDllDirectoryW(wide(folder).as_ptr()) != 0
        {
            std::env::set_var("PATH", path);
        }
        SetCurrentProcessExplicitAppUserModelID(wide(crate::logic::cards::APP_ID).as_ptr());
    }
}

/// The window handle of a surface, or `None` for a surface that is not one of Windows.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn window_handle(surface: &gtk::gdk::Surface) -> Option<isize> {
    use gtk::glib::translate::ToGlibPtr;

    unsafe extern "C" {
        // The crate `gdk4-win32` is not in use. The function is in the GTK library itself.
        fn gdk_win32_surface_get_handle(surface: *mut gtk::gdk::ffi::GdkSurface) -> isize;
    }
    let is_win32 = glib::Type::from_name("GdkWin32Surface").is_some_and(|kind| surface.type_().is_a(kind));
    is_win32.then(|| unsafe { gdk_win32_surface_get_handle(surface.to_glib_none().0) })
}

/// `user32.dll`
#[cfg(windows)]
pub struct System;

#[cfg(windows)]
#[allow(unsafe_code)]
impl super::icons::User32 for System {
    fn system_metric(&self, index: i32) -> i32 {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics(index) }
    }

    fn load_icon(&self, file: &std::path::Path, size: i32) -> isize {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::WindowsAndMessaging::{IMAGE_ICON, LR_LOADFROMFILE, LoadImageW};

        let file: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
        // The text ends with a zero and lives during the call.
        let icon = unsafe { LoadImageW(std::ptr::null_mut(), file.as_ptr(), IMAGE_ICON, size, size, LR_LOADFROMFILE) };
        icon as isize
    }

    fn set_window_icon(&self, window: isize, kind: usize, icon: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_SETICON};
        unsafe { SendMessageW(window as _, WM_SETICON, kind, icon) };
    }
}
