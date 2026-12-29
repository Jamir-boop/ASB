//! Engine memory settings (port of `src/memory-trim.mjs`). A scan frees much memory, and glibc keeps the freed blocks, so the engine
//! would hold more memory than its live data needs. Two settings give most of it back:
//! 1. `malloc_trim` after a scan (`MemoryTrim`), where the baseline runs a full GC of V8;
//! 2. glibc settings that return freed blocks to the system (`MALLOC_ENV`, read by glibc at process start). The start of the engine
//!    passes them, and a setting that the user set stays.
//!
//! The V8 flags (`ENGINE_NODE_FLAGS`) have no port: there is no V8 heap.

use crate::platform::{Env, current_env, delete_env};

pub const MALLOC_ENV: [(&str, &str); 3] =
    [("MALLOC_ARENA_MAX", "2"), ("MALLOC_MMAP_THRESHOLD_", "131072"), ("MALLOC_TRIM_THRESHOLD_", "131072")];

/// A trim must pay: it runs only when the memory is at least `GROWTH_BYTES` above the level after the last trim (or above the lowest
/// level since then). It runs at the earliest `SETTLE_MS` after a scan end (the answers of the scan are free by then), and at most once
/// in `INTERVAL_MS`.
pub const TRIM_INTERVAL_MS: f64 = 30_000.0;
pub const TRIM_SETTLE_MS: f64 = 3_000.0;
pub const TRIM_GROWTH_BYTES: u64 = 128 * 1024 * 1024;

/// Removes the ASB glibc settings from an environment: the message relay, the tray, and the apps that ASB opens have their own needs.
/// shortcut: a user value that equals the ASB value is also removed from the children, upgrade to a list of the names that the start set if that matters.
pub fn forget_malloc_env(env: &mut Env) {
    env.retain(|name, value| !MALLOC_ENV.contains(&(name.as_str(), value.as_str())));
}

/// `forget_malloc_env` for the environment of this process (`forgetMallocEnv(process.env)`): the engine calls it at its start, and then no
/// later program gets the ASB values.
pub fn forget_process_malloc_env() {
    let env = current_env();
    for (name, value) in MALLOC_ENV {
        if env.get(name).is_some_and(|current| current == value) {
            delete_env(name);
        }
    }
}

/// When to give memory back. It has no timer of its own: `scan_ended` tells the engine when to call `run`.
pub struct MemoryTrim {
    interval_ms: f64,
    settle_ms: f64,
    growth_bytes: u64,
    available: bool,
    planned: bool,
    last_at_ms: f64,
    /// The memory after the last trim, or the lowest memory since then (glibc can also give memory back by itself). 0: no trim yet.
    floor: u64,
}

impl Default for MemoryTrim {
    fn default() -> Self {
        Self::new(TRIM_INTERVAL_MS, TRIM_SETTLE_MS, TRIM_GROWTH_BYTES)
    }
}

impl MemoryTrim {
    pub fn new(interval_ms: f64, settle_ms: f64, growth_bytes: u64) -> Self {
        Self {
            interval_ms,
            settle_ms,
            growth_bytes,
            available: true,
            planned: false,
            last_at_ms: f64::NEG_INFINITY,
            floor: 0,
        }
    }

    /// The one of the engine. `trim` is the result of `system_trim`: with `None`, no run is ever planned.
    pub fn of_system(trim: Option<fn()>) -> Self {
        Self { available: trim.is_some(), ..Self::default() }
    }

    /// The ms until the engine must call `run`. `None` when a run is already planned: one timer covers every scan end before it fires.
    /// `now_ms` is a monotonic clock.
    pub fn scan_ended(&mut self, now_ms: f64) -> Option<f64> {
        if self.planned || !self.available {
            return None;
        }
        self.planned = true;
        Some(self.settle_ms.max(self.last_at_ms + self.interval_ms - now_ms))
    }

    /// `rss` is `resident_bytes` and `trim` is the function of `system_trim` outside tests. A failed read is no engine error: the
    /// memory stays until the next scan end.
    pub fn run(&mut self, now_ms: f64, rss: impl Fn() -> Option<u64>, trim: impl FnOnce()) {
        self.planned = false;
        let Some(used) = rss() else { return };
        if self.floor != 0 {
            self.floor = self.floor.min(used);
            if used - self.floor < self.growth_bytes {
                return;
            }
        }
        self.last_at_ms = now_ms;
        trim();
        if let Some(floor) = rss() {
            self.floor = floor;
        }
    }
}

/// Gives free memory back to the system. `None` on a system without glibc: see `MemoryTrim::of_system`.
pub fn system_trim() -> Option<fn()> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        #[allow(unsafe_code)]
        fn trim() {
            unsafe extern "C" {
                safe fn malloc_trim(pad: usize) -> i32;
            }
            // A glibc call that no used crate has. It takes a number and may run at any time, on any thread.
            malloc_trim(0);
        }
        Some(trim)
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    None
}

/// `process.memoryUsage.rss()`, from `/proc`.
pub fn resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"))?;
    Some(line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024)
}
