//! The LiteLLM price list, downloaded at run time with a 24-hour disk cache (port of `src/usage-rates.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), apps/server/src/usage/UsageService.ts (the rate loading), commit 3cb16cf. MIT
//! License, Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.
//! A load never blocks a reply: the caller gets the rates it has now, and a download runs in the background. The disk cache holds only the
//! parsed rates per model. Version 2 has the tier rates; an older cache gives its rates until the download at once replaces it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};

use super::pricing::{RateTable, parse_rate_table, rate_table_from_models, rate_table_models};
use crate::js;
use crate::platform::Platform;
use crate::safe_file::{read_private_json, write_private_json};

pub const LITELLM_RATES_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
pub const LITELLM_RATES_API_URL: &str =
    "https://api.github.com/repos/BerriAI/litellm/contents/model_prices_and_context_window.json?ref=main";
pub const RATES_TTL_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
pub const RATES_REFRESH_FLOOR_MS: f64 = 60.0 * 1000.0;
/// The limits that a `fetch` of `RateLoad::run` must keep.
pub const RATES_FETCH_TIMEOUT_MS: u64 = 10_000;
pub const MAX_RATES_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateStatus {
    Unavailable,
    Loading,
    Cached,
    Fresh,
}

impl RateStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Loading => "loading",
            Self::Cached => "cached",
            Self::Fresh => "fresh",
        }
    }
}

struct RateState {
    rates: Arc<RateTable>,
    fetched_at_ms: Option<f64>,
    last_failed_at_ms: Option<f64>,
    status: RateStatus,
    disk_read: bool,
    old_cache: bool,
    running: bool,
    /// True only while the disk read or a download runs: a load that returns at once (TTL, retry floor) is not loading.
    busy: bool,
}

impl RateState {
    /// The rates are of this version of the cache and younger than 24 hours.
    fn is_fresh_at(&self, now_ms: f64) -> bool {
        !self.old_cache && self.fetched_at_ms.is_some_and(|at_ms| now_ms - at_ms < RATES_TTL_MS)
    }

    /// A download failed less than a minute ago.
    fn must_wait_at(&self, now_ms: f64) -> bool {
        self.last_failed_at_ms.is_some_and(|at_ms| now_ms - at_ms < RATES_REFRESH_FLOOR_MS)
    }
}

/// The rates and the state of their load. The lock is never held during a disk read, a download, or a save.
pub struct RateLoader {
    file: String,
    platform: Platform,
    now_ms: Box<dyn Fn() -> f64 + Send + Sync>,
    state: Mutex<RateState>,
}

impl RateLoader {
    pub fn new(file: &str, platform: Platform, now_ms: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        let state = RateState {
            rates: Arc::default(),
            fetched_at_ms: None,
            last_failed_at_ms: None,
            status: RateStatus::Unavailable,
            disk_read: false,
            old_cache: false,
            running: false,
            busy: false,
        };
        Self { file: file.to_owned(), platform, now_ms: Box::new(now_ms), state: Mutex::new(state) }
    }

    fn state(&self) -> MutexGuard<'_, RateState> {
        // No step under the lock can panic between two changes that belong together.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a load when none runs and the rates are not younger than 24 hours. The caller gives the load to a thread that can block.
    /// `busy` is set here, so that a reply between this call and the start of the thread already says `loading`.
    #[must_use = "the load does nothing before `run`"]
    pub fn ensure(self: &Arc<Self>) -> Option<RateLoad> {
        let start_ms = (self.now_ms)();
        let mut state = self.state();
        if state.running || state.is_fresh_at(start_ms) || (state.disk_read && state.must_wait_at(start_ms)) {
            return None;
        }
        state.running = true;
        state.busy = true;
        Some(RateLoad { loader: Arc::clone(self), start_ms })
    }

    pub fn table(&self) -> Arc<RateTable> {
        Arc::clone(&self.state().rates)
    }

    /// The `prices` part of the usage report.
    pub fn pricing(&self) -> Value {
        let state = self.state();
        let (status, fetched_at_ms) = match (state.rates.is_empty(), state.busy) {
            (true, true) => (RateStatus::Loading, None),
            (true, false) => (RateStatus::Unavailable, None),
            (false, _) => (state.status, state.fetched_at_ms),
        };
        json!({
            "source": "LiteLLM",
            "status": status.name(),
            "fetchedAtMs": fetched_at_ms.map(js::number),
            "models": state.rates.len(),
        })
    }
}

/// One load, from `RateLoader::ensure`. The next load can start when it is gone.
pub struct RateLoad {
    loader: Arc<RateLoader>,
    start_ms: f64,
}

impl Drop for RateLoad {
    fn drop(&mut self) {
        let mut state = self.loader.state();
        state.running = false;
        state.busy = false;
    }
}

impl RateLoad {
    /// Reads the disk cache the first time, then downloads the list when the cache is old. `fetch(url, accept)` gives the body of a 2xx reply,
    /// and `None` for another status, an error, more than `RATES_FETCH_TIMEOUT_MS`, or a body above `MAX_RATES_BYTES`.
    pub fn run(self, mut fetch: impl FnMut(&str, &str) -> Option<Vec<u8>>) {
        let loader = &self.loader;
        let is_first = !std::mem::replace(&mut loader.state().disk_read, true);
        if is_first {
            let saved = self.read_disk_cache();
            let mut state = loader.state();
            state.busy = false;
            if let Some((rates, fetched_at_ms, is_old)) = saved {
                state.rates = Arc::new(rates);
                state.fetched_at_ms = Some(fetched_at_ms);
                state.status = RateStatus::Cached;
                state.old_cache = is_old;
            }
            if state.is_fresh_at(self.start_ms) || state.must_wait_at(self.start_ms) {
                return;
            }
            state.busy = true;
        }
        let mut fetch_rates = |url: &str, accept: &str| {
            let body = fetch(url, accept).filter(|body| body.len() <= MAX_RATES_BYTES)?;
            let rates = parse_rate_table(&js::parse(&String::from_utf8_lossy(&body)).ok()?);
            (!rates.is_empty()).then_some(rates)
        };
        let fetched = fetch_rates(LITELLM_RATES_URL, "application/json")
            .or_else(|| fetch_rates(LITELLM_RATES_API_URL, "application/vnd.github.raw+json"));
        let Some(fetched) = fetched else {
            let failed_at_ms = (loader.now_ms)();
            let mut state = loader.state();
            state.busy = false;
            state.last_failed_at_ms = Some(failed_at_ms);
            if !state.rates.is_empty() {
                state.status = RateStatus::Cached;
            }
            return;
        };
        let fetched = Arc::new(fetched);
        let mut state = loader.state();
        state.busy = false;
        state.rates = Arc::clone(&fetched);
        state.fetched_at_ms = Some(self.start_ms);
        state.old_cache = false;
        state.last_failed_at_ms = None;
        state.status = RateStatus::Fresh;
        drop(state);
        let saved =
            json!({ "version": 2, "fetchedAtMs": js::number(self.start_ms), "models": rate_table_models(&fetched) });
        // Without the file, the next start downloads the list again.
        let _ = write_private_json(&loader.file, &saved, loader.platform);
    }

    /// The rates, their time, and if the cache is of an older version.
    fn read_disk_cache(&self) -> Option<(RateTable, f64, bool)> {
        let saved = read_private_json(&self.loader.file, self.loader.platform)?;
        let rates = rate_table_from_models(saved.get("models")?);
        let fetched_at_ms = saved.get("fetchedAtMs")?.as_f64()?;
        let is_old = saved.get("version").and_then(Value::as_f64) != Some(2.0);
        (!rates.is_empty()).then_some((rates, fetched_at_ms, is_old))
    }
}
