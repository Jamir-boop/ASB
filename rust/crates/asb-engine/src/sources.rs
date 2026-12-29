//! The app source registry for the async engine: its reads and saves are on blocking threads.

use std::future::Future;
use std::io;
use std::sync::Arc;

use asb_core::js::Lossless;
use asb_core::sources::{AppSource, AppSourceRegistry, SourceError};
use tokio::sync::Mutex;
use tokio::task::JoinError;

use crate::tasks::spawn_blocking;

#[derive(Clone)]
pub struct SourceRegistry {
    pub registry: Arc<AppSourceRegistry>,
    /// The saves run in the order of their calls: this lock is fair, and the one of the registry is not.
    saves: Arc<Mutex<()>>,
}

fn stopped(error: JoinError) -> SourceError {
    SourceError::Io(io::Error::other(error))
}

impl SourceRegistry {
    pub fn new(registry: Arc<AppSourceRegistry>) -> Self {
        Self { registry, saves: Arc::default() }
    }

    pub async fn read(&self) -> io::Result<Vec<AppSource>> {
        let registry = self.registry.clone();
        spawn_blocking(move || registry.read()).await.map_err(io::Error::other)
    }

    /// Adds or changes a source, and gives the new revision.
    pub fn update(
        &self,
        source: Lossless,
        expected_revision: Option<String>,
    ) -> impl Future<Output = Result<String, SourceError>> + use<> {
        self.save(move |registry| registry.update(&source, expected_revision.as_deref()))
    }

    /// Removes an added source, and gives the new revision.
    pub fn remove(
        &self,
        id: String,
        expected_revision: Option<String>,
    ) -> impl Future<Output = Result<String, SourceError>> + use<> {
        self.save(move |registry| registry.remove(&id, expected_revision.as_deref()))
    }

    /// The save starts now, not at the first poll, and a caller that goes away does not stop it. One that fails does not stop the next.
    fn save<W>(&self, work: W) -> impl Future<Output = Result<String, SourceError>> + use<W>
    where
        W: FnOnce(&AppSourceRegistry) -> Result<String, SourceError> + Send + 'static,
    {
        let Self { registry, saves } = self.clone();
        let save = tokio::spawn(async move {
            let _turn = saves.lock().await;
            spawn_blocking(move || work(&registry)).await.map_err(stopped)?
        });
        async move { save.await.map_err(stopped)? }
    }
}
