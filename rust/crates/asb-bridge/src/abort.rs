//! `AbortController` and its signal.

use std::io;

use asb_core::runtime_text::bun::TIMED_OUT;
use tokio::sync::watch;

pub struct AbortController(watch::Sender<bool>);

#[derive(Clone)]
pub struct AbortSignal(watch::Receiver<bool>);

impl Default for AbortController {
    fn default() -> Self {
        Self(watch::Sender::new(false))
    }
}

impl AbortController {
    pub fn signal(&self) -> AbortSignal {
        AbortSignal(self.0.subscribe())
    }

    pub fn abort(&self) {
        self.0.send_replace(true);
    }
}

impl AbortSignal {
    pub fn is_aborted(&self) -> bool {
        *self.0.borrow()
    }

    /// Ends at the abort. A controller that is gone never aborts.
    pub async fn aborted(&self) {
        if self.0.clone().wait_for(|aborted| *aborted).await.is_err() {
            std::future::pending().await
        }
    }
}

/// The `TimeoutError` of `AbortSignal.timeout`.
pub(crate) fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, TIMED_OUT.message)
}
