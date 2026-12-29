//! Work that GTK, GLib, or another thread calls.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::{fmt, io};

use asb_core::program;
use gtk::glib;
use gtk::glib::thread_guard::ThreadGuard;
use gtk::prelude::*;

use crate::net::start_thread;

/// Runs the work of a callback. A panic prints its text, and the board goes on, as Python does after an error in a callback. Without this, a
/// panic in a callback of GTK or GLib ends the process, because it cannot go through C code.
pub fn guard<T>(default: T, work: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or(default)
}

/// Prints the line of an error that the baseline does not catch in a callback. The caller then ends the work of this callback.
pub fn print_error(error: impl fmt::Display) {
    program::log_error(&error.to_string());
}

/// `GLib.idle_add` for a widget that can be gone by then.
pub fn when_idle<T: IsA<glib::Object>>(object: &T, work: impl FnOnce(&T) + 'static) {
    let object = object.downgrade();
    glib::idle_add_local_once(move || {
        guard((), || {
            if let Some(object) = object.upgrade() {
                work(&object);
            }
        });
    });
}

/// A timer or an idle of the main loop. A callback that ends its source calls `end`, because GLib does not know the ID after that.
#[derive(Debug, Default)]
pub struct Source(RefCell<Option<glib::SourceId>>);

impl Source {
    pub fn is_set(&self) -> bool {
        self.0.borrow().is_some()
    }

    /// Keeps the ID, and stops the old source.
    pub fn set(&self, source: glib::SourceId) {
        self.stop();
        self.0.replace(Some(source));
    }

    /// The source ends by itself.
    pub fn end(&self) {
        self.0.take();
    }

    pub fn stop(&self) {
        if let Some(source) = self.0.take() {
            source.remove();
        }
    }
}

/// A function for another thread: each call puts its value in the queue of the GTK thread, and `work` takes it there. So a caller that holds a
/// lock does not wait.
pub fn to_main_thread<T: Send + 'static>(
    priority: glib::Priority,
    work: impl Fn(T) + 'static,
) -> impl Fn(T) + Send + Sync + 'static {
    let sender = MainSender { priority, work: Some(Arc::new(ThreadGuard::new(work))) };
    move |value| sender.send(value)
}

struct MainSender<F: 'static> {
    priority: glib::Priority,
    work: Option<Arc<ThreadGuard<F>>>,
}

impl<F> MainSender<F> {
    fn send<T: Send + 'static>(&self, value: T)
    where
        F: Fn(T),
    {
        let Some(work) = self.work.clone() else { return };
        let mut value = Some(value);
        glib::idle_add_full(self.priority, move || {
            if let Some(value) = value.take() {
                guard((), || work.get_ref()(value));
            }
            glib::ControlFlow::Break
        });
    }
}

impl<F> Drop for MainSender<F> {
    /// The work has widgets, so only the GTK thread can drop it.
    fn drop(&mut self) {
        let work = self.work.take();
        glib::idle_add_full(self.priority, move || {
            let _ = &work;
            glib::ControlFlow::Break
        });
    }
}

/// Runs `work` in a new thread and then `done` with its result in the GTK thread. An error when the system gives no thread. When `work` panics,
/// `done` does not run, as in Python.
pub fn in_thread<T: Send + 'static>(
    priority: glib::Priority,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) -> io::Result<JoinHandle<()>> {
    let done = ThreadGuard::new(done);
    start_thread(move || {
        let mut result = catch_unwind(AssertUnwindSafe(work)).ok();
        let mut done = Some(done);
        glib::idle_add_full(priority, move || {
            if let Some(done) = done.take().map(ThreadGuard::into_inner)
                && let Some(result) = result.take()
            {
                guard((), || done(result));
            }
            glib::ControlFlow::Break
        });
    })
}
