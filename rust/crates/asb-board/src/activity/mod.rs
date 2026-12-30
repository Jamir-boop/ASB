//! The activity windows: their base, and the Messages window.

pub mod center;
pub mod layouts;
pub mod ledger;
pub mod messages;
pub mod shapes;
pub mod strip;
pub mod table;
pub mod table_draw;
pub mod table_labels;
pub mod thread_list;
pub mod window;

use crate::logic::colors::ThemeColors;

/// The Messages and Usage windows of the application, for the board. It must hold the application only as a weak reference.
pub trait ActivityWindows {
    /// Shows the window `messages` or `usage`, and makes it on its first use. `session` and `title` are of the session whose messages it shows.
    fn show_activity(&self, kind: &str, session: Option<&str>, title: Option<&str>);
    /// The windows that are open take these colors, or the GNOME colors.
    fn set_palette(&self, colors: Option<&ThemeColors>);
    /// Ends the windows that do not show, at the close of the board.
    fn destroy_hidden(&self);
}
