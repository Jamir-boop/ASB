//! The tray icon of ASB. On Linux it is a StatusNotifierItem with a dbusmenu, for the ASB engine.

#[cfg(unix)]
pub mod menu;
#[cfg(unix)]
pub mod probe;
#[cfg(unix)]
pub mod settings;
#[cfg(unix)]
pub mod tray;
#[cfg(windows)]
pub mod windows;
pub mod windows_state;
