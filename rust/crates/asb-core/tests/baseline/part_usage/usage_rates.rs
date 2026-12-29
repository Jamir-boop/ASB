//! `test/usage-rates.test.mjs`: the LiteLLM rate loading with a fake download. A failed reply, also one with another status, is `None` here.

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};

use asb_core::platform::Platform;
use asb_core::safe_file::write_private_file;
use asb_core::usage::pricing::{Band, Rate};
use asb_core::usage::rates::{LITELLM_RATES_API_URL, LITELLM_RATES_URL, MAX_RATES_BYTES, RATES_TTL_MS, RateLoader};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::ms;
use crate::support::at;

const MAIN: (&str, &str) = (LITELLM_RATES_URL, "application/json");
const API: (&str, &str) = (LITELLM_RATES_API_URL, "application/vnd.github.raw+json");

fn document() -> Vec<u8> {
    json!({
        "gpt-test-1": { "input_cost_per_token": 1e-6, "output_cost_per_token": 4e-6, "cache_read_input_token_cost": 1e-7, "mode": "chat" },
        "claude-test-5": { "input_cost_per_token": 3e-6, "output_cost_per_token": 1.5e-5 },
    })
    .to_string()
    .into_bytes()
}

struct Setup {
    _dir: TempDir,
    file: String,
    now: Arc<AtomicI64>,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let now = Arc::new(AtomicI64::new(ms("2026-10-26T12:00:00Z") as i64));
        Self { file: at(&dir, "usage/usage-model-rates.json"), _dir: dir, now }
    }

    fn loader(&self) -> Arc<RateLoader> {
        let now = self.now.clone();
        Arc::new(RateLoader::new(&self.file, Platform::CURRENT, move || now.load(Relaxed) as f64))
    }

    fn now(&self) -> i64 {
        self.now.load(Relaxed)
    }

    fn advance(&self, ms: i64) {
        self.now.fetch_add(ms, Relaxed);
    }

    fn save(&self, text: &str) {
        write_private_file(&self.file, Platform::CURRENT, |handle| std::io::Write::write_all(handle, text.as_bytes()))
            .unwrap();
    }

    fn saved(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(&self.file).unwrap()).unwrap()
    }
}

fn pricing(status: &str, fetched_at_ms: Option<i64>, models: usize) -> Value {
    json!({ "source": "LiteLLM", "status": status, "fetchedAtMs": fetched_at_ms, "models": models })
}

/// Runs the load that `ensure` starts, with these replies, and gives the URL and the `Accept` header of each request.
fn load(rates: &Arc<RateLoader>, replies: Vec<Option<Vec<u8>>>) -> Vec<(String, String)> {
    let mut replies = replies.into_iter();
    let mut calls = Vec::new();
    if let Some(load) = rates.ensure() {
        load.run(|url, accept| {
            calls.push((url.to_owned(), accept.to_owned()));
            replies.next().flatten()
        });
    }
    calls
}

fn requests(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(url, accept)| ((*url).to_owned(), (*accept).to_owned())).collect()
}

#[test]
fn the_main_url_gives_fresh_rates_saved_privately_with_only_the_time_and_the_models() {
    let setup = Setup::new();
    let rates = setup.loader();
    assert_eq!(rates.pricing(), pricing("unavailable", None, 0));
    let started = rates.ensure().unwrap();
    assert_eq!(rates.pricing(), pricing("loading", None, 0));
    assert!(rates.ensure().is_none(), "only one load runs");
    drop(started);
    assert_eq!(rates.pricing(), pricing("unavailable", None, 0));
    assert_eq!(load(&rates, vec![Some(document())]), requests(&[MAIN]));
    assert_eq!(rates.pricing(), pricing("fresh", Some(setup.now()), 2));
    let base = Band { input: 3e-6, output: 1.5e-5, cache_read: None, cache_write: None, cache_write_1h: None };
    assert_eq!(rates.table().get("claude-test-5"), Some(&Rate { base, above_200k: None, above_272k: None }));
    let saved = setup.saved();
    assert_eq!(saved.as_object().unwrap().keys().collect::<Vec<_>>(), ["version", "fetchedAtMs", "models"]);
    assert_eq!(saved["version"], 2);
    assert_eq!(saved["models"].as_object().unwrap().keys().collect::<Vec<_>>(), ["gpt-test-1", "claude-test-5"]);
    #[cfg(unix)]
    {
        use asb_core::safe_file::mode;
        let folder = std::path::Path::new(&setup.file).parent().unwrap();
        assert_eq!(mode(&fs::metadata(&setup.file).unwrap()), 0o600);
        assert_eq!(mode(&fs::metadata(folder).unwrap()), 0o700);
    }
    // Within 24 hours a new call loads nothing.
    assert!(rates.ensure().is_none());
}

#[test]
fn a_failed_main_url_tries_the_git_hub_api_url_with_the_raw_accept_header() {
    let rates = Setup::new().loader();
    assert_eq!(load(&rates, vec![None, Some(document())]), requests(&[MAIN, API]));
    assert_eq!(rates.pricing()["status"], "fresh");
}

#[test]
fn both_urls_failing_gives_unavailable_and_no_new_try_within_60_s() {
    let setup = Setup::new();
    let rates = setup.loader();
    assert_eq!(load(&rates, vec![None, Some(b"{\"broken\":".to_vec())]).len(), 2);
    assert_eq!(rates.pricing(), pricing("unavailable", None, 0));
    setup.advance(59_000);
    assert!(rates.ensure().is_none());
    setup.advance(2_000);
    assert_eq!(load(&rates, vec![]).len(), 2, "a new try asks both URLs again");
}

#[test]
fn after_a_failure_the_status_is_unavailable_during_the_retry_floor_and_loading_only_during_a_real_try() {
    let setup = Setup::new();
    let rates = setup.loader();
    assert_eq!(load(&rates, vec![]).len(), 2);
    for step in [1_000, 29_000, 29_000] {
        setup.advance(step);
        assert!(rates.ensure().is_none());
        assert_eq!(rates.pricing()["status"], "unavailable");
    }
    setup.advance(2_000);
    let started = rates.ensure().unwrap();
    assert_eq!(rates.pricing()["status"], "loading");
    let mut calls = 0;
    started.run(|_, _| {
        calls += 1;
        assert_eq!(rates.pricing()["status"], "loading");
        None
    });
    assert_eq!(calls, 2);
    assert_eq!(rates.pricing()["status"], "unavailable");
}

#[test]
fn a_body_above_32_mib_and_a_table_with_no_model_are_failures() {
    let padded = |length: usize| {
        let mut body = document();
        body.resize(length, b' ');
        Some(body)
    };
    let rates = Setup::new().loader();
    let no_model = Some(b"{\"sample_spec\":{\"mode\":\"chat\"}}".to_vec());
    assert_eq!(load(&rates, vec![padded(MAX_RATES_BYTES + 1), no_model]).len(), 2);
    assert_eq!(rates.pricing()["status"], "unavailable");
    let rates = Setup::new().loader();
    assert_eq!(load(&rates, vec![padded(MAX_RATES_BYTES)]).len(), 1);
    assert_eq!(rates.pricing()["status"], "fresh");
}

#[test]
fn disk_rates_younger_than_24_hours_are_used_with_no_download_and_older_ones_start_one_in_the_background() {
    let setup = Setup::new();
    load(&setup.loader(), vec![Some(document())]);
    let saved_at = setup.now();
    setup.advance(RATES_TTL_MS as i64 - 1000);
    let young = setup.loader();
    assert_eq!(load(&young, vec![]), []);
    assert_eq!(young.pricing(), pricing("cached", Some(saved_at), 2));

    setup.advance(2000);
    let old = setup.loader();
    let mut calls = 0;
    old.ensure().unwrap().run(|_, _| {
        calls += 1;
        // The reply has the old rates while the download runs.
        assert_eq!(old.pricing(), pricing("cached", Some(saved_at), 2));
        Some(document())
    });
    assert_eq!(calls, 1);
    assert_eq!(old.pricing(), pricing("fresh", Some(setup.now()), 2));
}

#[test]
fn a_broken_disk_cache_is_ignored_and_replaced() {
    let setup = Setup::new();
    setup.save("{\"fetchedAtMs\":");
    let rates = setup.loader();
    load(&rates, vec![Some(document())]);
    assert_eq!(rates.pricing()["status"], "fresh");
    assert_eq!(setup.saved()["models"].as_object().unwrap().len(), 2);
}

/// The load runs on another thread, and no lock is held while the download waits.
#[test]
fn a_fetch_that_does_not_answer_does_not_block_and_the_reply_says_loading() {
    let rates = Setup::new().loader();
    let started = rates.ensure().unwrap();
    let (answer, wait) = std::sync::mpsc::channel::<()>();
    let (asked, is_asked) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        started.run(|_, _| {
            asked.send(()).unwrap();
            wait.recv().unwrap();
            None
        });
    });
    is_asked.recv().unwrap();
    assert_eq!(rates.pricing(), pricing("loading", None, 0));
    assert!(rates.table().is_empty() && rates.ensure().is_none());
    answer.send(()).unwrap();
    answer.send(()).unwrap();
    thread.join().unwrap();
    assert_eq!(rates.pricing(), pricing("unavailable", None, 0));
}

#[test]
fn a_disk_cache_without_version_2_gives_its_rates_at_once_and_starts_a_download_at_once() {
    let setup = Setup::new();
    let saved_at = setup.now() - 1000;
    let models = json!({ "gpt-test-1": { "input": 1e-6, "output": 4e-6, "cacheRead": 1e-7, "cacheWrite": null } });
    setup.save(&json!({ "fetchedAtMs": saved_at, "models": models }).to_string());
    let rates = setup.loader();
    let mut calls = 0;
    rates.ensure().unwrap().run(|_, _| {
        calls += 1;
        assert_eq!(rates.pricing(), pricing("cached", Some(saved_at), 1));
        assert_eq!(rates.table().get("gpt-test-1").unwrap().base.cache_write_1h, None);
        Some(document())
    });
    assert_eq!(calls, 1);
    assert_eq!(rates.pricing(), pricing("fresh", Some(setup.now()), 2));
    assert_eq!(setup.saved()["version"], 2);
    // The new version 2 cache keeps the 24-hour rule.
    let next = setup.loader();
    assert_eq!(load(&next, vec![]), []);
    assert_eq!(next.pricing()["status"], "cached");
}

#[test]
fn an_old_disk_cache_whose_download_fails_keeps_its_rates_and_tries_again_after_the_retry_floor() {
    let setup = Setup::new();
    let models = json!({ "gpt-test-1": { "input": 1e-6, "output": 4e-6, "cacheRead": null, "cacheWrite": null } });
    setup.save(&json!({ "version": 1, "fetchedAtMs": ms("2026-10-26T11:00:00Z"), "models": models }).to_string());
    let rates = setup.loader();
    assert_eq!(load(&rates, vec![]).len(), 2);
    assert_eq!(rates.pricing()["status"], "cached");
    assert!(rates.ensure().is_none());
    setup.advance(61_000);
    assert_eq!(load(&rates, vec![Some(document())]).len(), 1);
    assert_eq!(rates.pricing()["status"], "fresh");
}
