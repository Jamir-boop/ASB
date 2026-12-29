//! What the board and the tray change in their own process before their first thread (`scripts/asb-board.py`, and Python itself).

use std::ffi::{CStr, OsStr, OsString};

use asb_core::platform::Platform;

use super::py;

/// The variables for the renderer of GTK: Cairo on Windows for a faster start, and on X11 for less memory and faster repaint. On Wayland with the NVIDIA
/// driver Vulkan, because GL goes through NVIDIA's egl-wayland, which shows a resized surface stretched for a frame, so tooltips look warped (GTK issue
/// 5832). Other Wayland setups keep the default of GTK. Settings of the user and Windows DirectComposition requests stay.
pub fn renderer_variables(
    env: impl Fn(&str) -> Option<OsString>,
    platform: Platform,
    has_nvidia: impl FnOnce() -> bool,
) -> &'static [(&'static str, &'static str)] {
    let text = |name| env(name).unwrap_or_default().to_string_lossy().into_owned();
    let is_set = |name| env(name).is_some_and(|value| !value.is_empty());
    if is_set("GSK_RENDERER") {
        return &[];
    }
    if platform.is_windows() {
        let is_free = !text("GDK_DEBUG").to_lowercase().contains("dcomp");
        return if is_free { &[("GSK_RENDERER", "cairo")] } else { &[] };
    }
    if is_set("GDK_DISABLE") {
        return &[];
    }
    let backend = text("GDK_BACKEND");
    let backend = py::strip(backend.split(',').next().unwrap_or_default());
    let has_wayland = is_set("WAYLAND_DISPLAY");
    if backend == "x11" || (matches!(backend, "" | "*") && !has_wayland && is_set("DISPLAY")) {
        &[("GSK_RENDERER", "cairo"), ("GDK_DISABLE", "gl,vulkan")]
    } else if has_wayland && has_nvidia() {
        &[("GSK_RENDERER", "vulkan")]
    } else {
        &[]
    }
}

/// glibc keeps two malloc arenas: each request thread can otherwise keep its own arena after it ends. A setting of the user wins, also an empty one.
pub fn limits_malloc_arenas(env: impl Fn(&str) -> Option<OsString>, platform: Platform) -> bool {
    platform == Platform::Linux && ["MALLOC_ARENA_MAX", "GLIBC_TUNABLES"].iter().all(|name| env(name).is_none())
}

/// The `LC_CTYPE` that Python sets in place of the `C` locale (PEP 538): the first one that `works`. A value in `LC_ALL` wins.
pub fn utf8_locale(lc_all: Option<&OsStr>, is_c: bool, works: impl FnMut(&&CStr) -> bool) -> Option<&'static CStr> {
    let may_change = is_c && lc_all.is_none_or(OsStr::is_empty);
    [c"C.UTF-8", c"C.utf8", c"UTF-8"].into_iter().filter(|_| may_change).find(works)
}

/// Takes the locale of the user for the encoding of texts, as Python at its start. In place of the `C` locale, this program and the ones that it starts get
/// UTF-8. Only `main` calls it, before the first thread.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn use_locale() {
    // No used crate has this call. The name ends with a NUL, and the text of the result is read before the next call.
    let set = |category, name: &CStr| unsafe {
        let name = libc::setlocale(category, name.as_ptr());
        (!name.is_null()).then(|| CStr::from_ptr(name).to_owned())
    };
    // After an error, the locale is still the one of the program start, `C`.
    let is_c = set(libc::LC_CTYPE, c"").is_none_or(|name| *name == *c"C");
    let lc_all = std::env::var_os("LC_ALL");
    if let Some(name) = utf8_locale(lc_all.as_deref(), is_c, |name| set(libc::LC_CTYPE, name).is_some()) {
        // Only this thread runs.
        unsafe { std::env::set_var("LC_CTYPE", name.to_str().unwrap_or_default()) };
        set(libc::LC_ALL, c"");
    }
}
