use std::cell::Cell;

use tokio::sync::Notify;

/// A mark that a task can wait for.
#[derive(Default)]
pub(super) struct Flag {
    set: Cell<bool>,
    changed: Notify,
}

impl Flag {
    pub fn is_set(&self) -> bool {
        self.set.get()
    }

    pub fn set(&self) {
        self.set.set(true);
        self.changed.notify_waiters();
    }

    pub fn clear(&self) {
        self.set.set(false);
    }

    pub async fn wait(&self) {
        // One thread: nothing sets the mark between the check and the first poll of `notified`.
        while !self.is_set() {
            self.changed.notified().await;
        }
    }
}
