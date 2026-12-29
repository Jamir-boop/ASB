//! `asb-tray --probe`: the versions of the libraries of the board, for `asb_core::linux_system`. This program links no GTK, so it also runs where the board
//! cannot start.

use std::ffi::{CStr, c_uint, c_void};

use asb_client::logic::py;
use gio::prelude::*;
use serde_json::{Value, json};

use crate::tray::{BUS, WATCHER};

#[allow(unsafe_code)]
unsafe extern "C" {
    // `glib-sys` has no version of the library that runs.
    safe static glib_major_version: c_uint;
    safe static glib_minor_version: c_uint;
    safe static glib_micro_version: c_uint;
}

/// The versions as one JSON object. A library that is not there is null.
pub fn probe() -> String {
    let gtk = [c"gtk_get_major_version", c"gtk_get_minor_version", c"gtk_get_micro_version"];
    let adw = [c"adw_get_major_version", c"adw_get_minor_version", c"adw_get_micro_version"];
    py::json_dumps(&json!({
        "gtk": library_version(c"libgtk-4.so.1", gtk),
        "adw": library_version(c"libadwaita-1.so.0", adw),
        "glib": [glib_major_version, glib_minor_version, glib_micro_version],
        "trayHost": has_tray_host(),
    }))
}

/// The library starts nothing by itself, and needs no display for these calls.
#[allow(unsafe_code)]
fn library_version(file: &CStr, functions: [&CStr; 3]) -> Option<[c_uint; 3]> {
    // No used crate opens a library. The names end with a NUL, each function takes no argument and gives an `unsigned int`, and the library stays open.
    unsafe {
        let library = libc::dlopen(file.as_ptr(), libc::RTLD_LAZY);
        if library.is_null() {
            return None;
        }
        let mut version = [0; 3];
        for (number, name) in version.iter_mut().zip(functions) {
            let function = libc::dlsym(library, name.as_ptr());
            let function = std::mem::transmute::<*mut c_void, Option<extern "C" fn() -> c_uint>>(function);
            *number = function?();
        }
        Some(version)
    }
}

/// If the desktop shows tray icons. `None` without an answer of the session bus.
fn has_tray_host() -> Value {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none_or(|address| address.is_empty()) {
        return Value::Null;
    }
    let reply = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).and_then(|bus| {
        let (path, name) = ("/org/freedesktop/DBus", (WATCHER,).to_variant());
        let flags = gio::DBusCallFlags::NONE;
        let kind = Some(glib::VariantTy::new("(b)").expect("a fixed type"));
        bus.call_sync(Some(BUS), path, BUS, "NameHasOwner", Some(&name), kind, flags, 1000, gio::Cancellable::NONE)
    });
    reply.ok().and_then(|reply| reply.get::<(bool,)>()).map(|(has_owner,)| has_owner).into()
}
