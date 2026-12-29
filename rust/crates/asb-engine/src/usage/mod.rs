//! The token usage of this machine and its group: the scans, the ledger, and the daily backups. The state is on the thread of the `LocalSet`; files,
//! databases, and JSON of big files are on blocking threads.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::{self, AbortHandle, spawn_local};

mod backup;
mod service;

pub use backup::*;
pub use service::*;

pub type LocalFuture<T> = Pin<Box<dyn Future<Output = T>>>;

/// A task whose end several callers can wait for. They go on in the order of their calls, as the ones of a promise do. A caller that goes away does
/// not stop it.
pub(crate) struct Shared<T: Clone>(Rc<RefCell<Progress<T>>>);

enum Progress<T> {
    /// The callers that wait.
    Running(Vec<oneshot::Sender<T>>),
    /// `None` when the task ended without a value: it panicked, or the program ends.
    Ended(Option<T>),
}

/// Ends the wait also when the task ends without a value.
struct EndAtDrop<T: Clone>(Shared<T>);

impl<T: Clone> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Clone> Shared<T> {
    pub(crate) fn spawn(work: impl Future<Output = T> + 'static) -> Self
    where
        T: 'static,
    {
        let shared = Self(Rc::new(RefCell::new(Progress::Running(Vec::new()))));
        let end = EndAtDrop(shared.clone());
        spawn_local(async move {
            let value = work.await;
            end.0.end(Some(value));
        });
        shared
    }

    /// Only the first end counts.
    fn end(&self, value: Option<T>) {
        let waiting = match &mut *self.0.borrow_mut() {
            Progress::Running(waiting) => std::mem::take(waiting),
            Progress::Ended(_) => return,
        };
        self.0.replace(Progress::Ended(value.clone()));
        for caller in waiting {
            if let Some(value) = &value {
                // A caller that went away takes nothing.
                let _ = caller.send(value.clone());
            }
        }
    }

    /// `None` when the task ended without a value. The caller has its place in the order from this call on.
    pub(crate) fn wait(self) -> impl Future<Output = Option<T>> + use<T> {
        let end = match &mut *self.0.borrow_mut() {
            Progress::Running(waiting) => {
                let (caller, end) = oneshot::channel();
                waiting.push(caller);
                Ok(end)
            }
            Progress::Ended(value) => Err(value.clone()),
        };
        async {
            match end {
                Ok(end) => end.await.ok(),
                Err(value) => value,
            }
        }
    }
}

impl<T: Clone> Drop for EndAtDrop<T> {
    fn drop(&mut self) {
        self.0.end(None);
    }
}

/// Runs `work` on a blocking thread; `None` when it panicked.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    task::spawn_blocking(work).await.ok()
}

/// `setTimeout`: it ends when the value goes away. It does not keep the program alive.
pub(crate) struct Timer(AbortHandle);

impl Timer {
    pub(crate) fn new(delay: Duration, run: impl FnOnce() + 'static) -> Self {
        let task = spawn_local(async move {
            tokio::time::sleep(delay).await;
            run();
        });
        Self(task.abort_handle())
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.0.abort();
    }
}
