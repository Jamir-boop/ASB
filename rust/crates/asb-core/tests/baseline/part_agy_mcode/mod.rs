//! Part 1E: the agy and mcode readers, their terminals and mailboxes, and the resume of a session. One module for each baseline test file,
//! and `oracle` for `fixtures/agy-mcode.json`.

mod agy_chat;
mod agy_hook;
#[cfg(unix)]
mod antigravity_data;
#[cfg(unix)]
mod antigravity_focus;
mod asb_agy_hook;
#[cfg(unix)]
mod asb_doctor;
mod mcode_console;
mod mcode_data;
mod mcode_hook;
mod mcode_kitty;
mod mcode_screens;
mod mcode_windows;
#[cfg(unix)]
mod oracle;
mod place;
mod session_resume;
mod session_targets;
