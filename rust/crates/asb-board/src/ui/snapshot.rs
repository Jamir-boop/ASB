//! The window image for development checks (`ASB_SNAPSHOT`).

use std::cell::Cell;
use std::fmt;
use std::path::{Path, PathBuf};

use asb_core::program;
use gtk::glib::ControlFlow;
use gtk::prelude::*;
use gtk::{gdk, gsk};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// The window has no image now. A later frame can have one.
    NoImage(&'static str),
    Other(String),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoImage(text) => formatter.write_str(text),
            Self::Other(text) => formatter.write_str(text),
        }
    }
}

/// Development check: render only this GTK window.
pub fn save_snapshot(window: &gtk::Window, output: &Path) -> Result<(), SnapshotError> {
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(window.width()), f64::from(window.height()));
    let node = snapshot.to_node().ok_or(SnapshotError::NoImage("The native window has no rendered content."))?;
    let renderer = window.renderer().ok_or_else(|| SnapshotError::Other("The window has no renderer.".into()))?;
    let texture: gdk::Texture = gsk::prelude::GskRendererExt::render_texture(&renderer, node, None);
    texture.save_to_png(output).map_err(|_| SnapshotError::NoImage("Cannot save the native window image."))
}

/// Development check (`ASB_SNAPSHOT`): save the window image once, after GTK has drawn the first dashboard. Use `tick` in a tick callback.
/// A tick starts a frame, so the first tick is the first frame with the dashboard. The save comes one settle time later, because the
/// first layout renders the board again. A save that finds no content (the window is not mapped or has no size) runs again on the next frame.
pub struct SnapshotWatch {
    output: PathBuf,
    first: Cell<Option<i64>>,
}

impl SnapshotWatch {
    const SETTLE_US: i64 = 250_000;
    const LIMIT_US: i64 = 10_000_000;

    pub fn new(output: PathBuf) -> Self {
        Self { output, first: Cell::new(None) }
    }

    pub fn tick(&self, window: &gtk::Window, clock: &gdk::FrameClock) -> ControlFlow {
        match self.tick_at(clock.frame_time(), |output| save_snapshot(window, output)) {
            None => return ControlFlow::Continue,
            Some(Ok(text)) => program::log(text),
            Some(Err(text)) => program::log_error(&text),
        }
        ControlFlow::Break
    }

    /// The line for stdout or for stderr at the end, or `None` for one more frame.
    pub fn tick_at(
        &self,
        now: i64,
        save: impl FnOnce(&Path) -> Result<(), SnapshotError>,
    ) -> Option<Result<&'static str, String>> {
        let first = self.first.get().unwrap_or(now);
        self.first.set(Some(first));
        if now - first < Self::SETTLE_US {
            return None;
        }
        match save(&self.output) {
            Ok(()) => Some(Ok("Saved the native ASB window image.")),
            Err(SnapshotError::NoImage(_)) if now - first < Self::LIMIT_US => None,
            Err(error) => Some(Err(format!("Cannot save the native GTK image: {error}"))),
        }
    }
}
