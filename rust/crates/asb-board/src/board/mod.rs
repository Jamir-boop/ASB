//! The main window of the board (`SwitchboardWindow` of 1.26.0). Its methods are in the files here, and the state of each file is a group of
//! fields in `window::SwitchboardWindow::state`.

pub mod actions;
pub mod cards;
mod construct;
pub mod copy;
pub mod corner;
pub mod dashboard;
pub mod events;
pub mod filters;
pub mod geometry;
pub mod hold;
pub mod inbox;
pub mod keys;
pub mod open;
pub mod palette;
pub mod panel;
pub mod panel_rows;
pub mod preferences_pages;
pub mod render;
pub mod row_text;
pub mod scroll;
pub mod state;
pub mod tooltip;
pub mod window;
