//! The icons of ASB.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use gtk::{gdk, gio};

thread_local! {
    static ICON_FILES: RefCell<HashMap<String, gio::FileIcon>> = RefCell::default();
}

/// Show a symbolic icon. GTK 4.18 does not recolor symbolic icons from the icon search path, so ASB glyphs load as files.
pub fn set_icon(image: &gtk::Image, name: Option<&str>) {
    match name.filter(|name| name.starts_with("asb-")) {
        Some(name) => image.set_from_gicon(&icon_file(name)),
        None => image.set_icon_name(name),
    }
}

/// One icon per glyph name: each card shows several glyphs, and a new icon for each call costs time on every new card.
fn icon_file(name: &str) -> gio::FileIcon {
    ICON_FILES.with_borrow_mut(|icons| {
        let file = || super::program_file(&format!("assets/icons/{name}.svg"));
        icons.entry(name.into()).or_insert_with(|| gio::FileIcon::new(&gio::File::for_path(file()))).clone()
    })
}

/// The calls of `user32.dll` for a window icon
pub trait User32 {
    fn system_metric(&self, index: i32) -> i32;
    /// 0 when the icon does not load
    fn load_icon(&self, file: &Path, size: i32) -> isize;
    fn set_window_icon(&self, window: isize, kind: usize, icon: isize);
}

/// The big icon and then the small one, at the sizes of the system.
pub fn set_icons_of_file(user32: &impl User32, window: isize, icon_file: &Path) {
    // ICON_BIG (1) at SM_CXICON (11) and ICON_SMALL (0) at SM_CXSMICON (49)
    for (kind, metric) in [(1, 11), (0, 49)] {
        let icon = user32.load_icon(icon_file, user32.system_metric(metric));
        if icon != 0 {
            user32.set_window_icon(window, kind, icon);
        }
    }
}

/// GTK makes a window icon only from an icon theme folder, and the ASB icon is a single file, so on Windows the board window had no icon.
/// The board loads asb.ico (16, 32, 48, and 256 px) at the sizes of the Windows big and small icons.
pub fn set_windows_icon(surface: Option<&gdk::Surface>) {
    #[cfg(windows)]
    if let Some(window) = surface.and_then(super::ffi::window_handle) {
        set_icons_of_file(&super::ffi::System, window, &super::program_file("assets/icons/asb.ico"));
    }
    #[cfg(not(windows))]
    let _ = surface;
}
