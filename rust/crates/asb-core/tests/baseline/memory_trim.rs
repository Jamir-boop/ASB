//! `test/memory-trim.test.mjs`. "the engine settings are the measured ones" has no V8 flags here, and "the default gc function exists on
//! V8 12" is now the test of `system_trim`.

use std::cell::{Cell, RefCell};

use asb_core::memory_trim::*;

use crate::support::env;

const MB: u64 = 1024 * 1024;

/// A clock and one planned run: the test moves the time, and the run happens when the time reaches it. The memory is `base` bytes and
/// grows `growth_per_second`; a trim sets it to `after_trim`.
struct Trimmer {
    trim: MemoryTrim,
    at: f64,
    due: Option<f64>,
    calls: RefCell<Vec<f64>>,
    base: Cell<u64>,
    since: Cell<f64>,
    growth_per_second: u64,
    after_trim: u64,
}

impl Trimmer {
    fn new(trim: MemoryTrim) -> Self {
        Self {
            trim,
            at: 0.0,
            due: None,
            calls: RefCell::default(),
            base: Cell::new(100 * MB),
            since: Cell::new(0.0),
            growth_per_second: 100 * MB,
            after_trim: 100 * MB,
        }
    }

    fn scan_ended(&mut self) {
        if let Some(wait) = self.trim.scan_ended(self.at) {
            assert_eq!(self.due.replace(self.at + wait), None, "one timer at a time");
        }
    }

    fn advance(&mut self, ms: f64) {
        let end = self.at + ms;
        if let Some(due) = self.due.filter(|due| *due <= end) {
            self.due = None;
            self.at = due;
            let rss =
                || Some(self.base.get() + (self.growth_per_second as f64 * (due - self.since.get()) / 1000.0) as u64);
            self.trim.run(due, rss, || {
                self.calls.borrow_mut().push(due);
                self.base.set(self.after_trim);
                self.since.set(due);
            });
        }
        self.at = end;
    }

    fn calls(&self) -> Vec<f64> {
        self.calls.borrow().clone()
    }
}

#[test]
fn the_engine_settings_are_the_measured_ones() {
    let names = [("MALLOC_ARENA_MAX", "2"), ("MALLOC_MMAP_THRESHOLD_", "131072"), ("MALLOC_TRIM_THRESHOLD_", "131072")];
    assert_eq!(MALLOC_ENV, names);
    assert_eq!((TRIM_INTERVAL_MS, TRIM_SETTLE_MS, TRIM_GROWTH_BYTES), (30_000.0, 3_000.0, 128 * MB));
}

#[test]
fn no_trim_runs_before_the_settle_time_then_one_trim_runs_after_a_scan_end() {
    let mut t = Trimmer::new(MemoryTrim::default());
    t.advance(60_000.0);
    assert!(t.calls().is_empty(), "no scan, no trim");
    t.scan_ended();
    t.advance(TRIM_SETTLE_MS - 1.0);
    assert!(t.calls().is_empty());
    t.advance(1.0);
    assert_eq!(t.calls(), [60_000.0 + TRIM_SETTLE_MS]);
    t.advance(10.0 * TRIM_INTERVAL_MS);
    assert_eq!(t.calls().len(), 1, "no scan end, no second trim");
}

#[test]
fn scan_ends_before_the_timer_fires_share_one_trim() {
    let mut t = Trimmer::new(MemoryTrim::default());
    t.scan_ended();
    t.scan_ended();
    t.advance(100.0);
    t.scan_ended();
    assert_eq!(t.due, Some(TRIM_SETTLE_MS));
    t.advance(TRIM_SETTLE_MS);
    assert_eq!(t.calls().len(), 1);
}

#[test]
fn a_burst_of_scans_gets_at_most_one_trim_in_each_interval_and_the_last_scan_end_gets_a_trim() {
    let mut t = Trimmer::new(MemoryTrim::new(5000.0, 1000.0, TRIM_GROWTH_BYTES));
    // A scan end each 100 ms for 12 s.
    for _ in 0..120 {
        t.scan_ended();
        t.advance(100.0);
    }
    assert_eq!(t.calls(), [1000.0, 6000.0, 11_000.0]);
    // The last scan end was at 11 900 ms, after the trim at 11 000 ms: the next trim comes at the end of the interval.
    t.advance(10_000.0);
    assert_eq!(t.calls(), [1000.0, 6000.0, 11_000.0, 16_000.0]);
    // A scan end after a long wait needs only the settle time.
    t.advance(60_000.0);
    t.scan_ended();
    t.advance(999.0);
    assert_eq!(t.calls().len(), 4);
    t.advance(1.0);
    assert_eq!(t.calls().len(), 5);
}

#[test]
fn a_scan_end_right_after_a_trim_waits_for_the_rest_of_the_interval() {
    let mut t = Trimmer::new(MemoryTrim::new(5000.0, 1000.0, TRIM_GROWTH_BYTES));
    t.scan_ended();
    t.advance(1000.0);
    assert_eq!(t.calls(), [1000.0]);
    t.advance(200.0);
    t.scan_ended();
    t.advance(4799.0);
    assert_eq!(t.calls(), [1000.0]);
    t.advance(1.0);
    assert_eq!(t.calls(), [1000.0, 6000.0]);
}

/// A trim costs CPU, so it runs only when the memory is `growth_bytes` above the level after the last trim (or the lowest level since).
#[test]
fn a_trim_runs_only_when_the_memory_grew_enough_above_the_level_after_the_last_trim() {
    let mut t = Trimmer::new(MemoryTrim::new(1000.0, 100.0, 64 * MB));
    t.growth_per_second = 0;
    // The first check has no level yet: it trims, also when the memory is small. Then 50 MB above the level is no trim, and 70 MB is.
    // glibc gave memory back by itself (80 MB): the level goes down to it, so 140 MB is no trim and 150 MB is.
    for (used, trims) in [(10, 1), (150, 1), (170, 2), (80, 2), (140, 2), (150, 3)] {
        t.base.set(used * MB);
        t.scan_ended();
        t.advance(2000.0);
        assert_eq!(t.calls().len(), trims, "{used} MB");
    }
}

/// The gc function of the baseline is `malloc_trim` here, and a system without glibc has none.
#[test]
fn without_a_gc_function_no_timer_starts_and_nothing_throws() {
    let mut t = Trimmer::new(MemoryTrim::of_system(None));
    t.scan_ended();
    t.scan_ended();
    assert_eq!(t.due, None);
    t.advance(60_000.0);
    assert!(t.calls().is_empty());
    let mut t = Trimmer::new(MemoryTrim::of_system(Some(|| {})));
    t.scan_ended();
    assert_eq!(t.due, Some(TRIM_SETTLE_MS));
}

/// The baseline also checks a gc function that throws; a trim here cannot fail.
#[test]
fn a_memory_reader_that_fails_runs_no_trim_and_the_next_scan_end_plans_a_new_trim() {
    let mut trim = MemoryTrim::default();
    assert_eq!(trim.scan_ended(0.0), Some(TRIM_SETTLE_MS));
    trim.run(TRIM_SETTLE_MS, || None, || panic!("no trim"));
    assert_eq!(trim.scan_ended(TRIM_SETTLE_MS), Some(TRIM_SETTLE_MS));
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn the_system_trim_runs_and_the_resident_memory_is_known() {
    let used = resident_bytes().unwrap();
    assert!((MB..64 * 1024 * MB).contains(&used), "{used}");
    system_trim().unwrap()();
}

#[test]
fn forget_malloc_env_removes_the_glibc_settings_and_keeps_the_others() {
    let mut both = env(&MALLOC_ENV);
    both.extend(env(&[("PATH", "/usr/bin"), ("MALLOC_CHECK_", "3")]));
    forget_malloc_env(&mut both);
    assert_eq!(both, env(&[("PATH", "/usr/bin"), ("MALLOC_CHECK_", "3")]));
    // A second call is no error.
    forget_malloc_env(&mut both);
    let mut none = env(&[("HOME", "/home/synthetic")]);
    forget_malloc_env(&mut none);
    assert_eq!(none, env(&[("HOME", "/home/synthetic")]));
}

#[test]
fn forget_malloc_env_keeps_a_glibc_value_that_the_user_set_also_an_empty_one_and_removes_only_the_asb_values() {
    let mut values = env(&MALLOC_ENV);
    let own = env(&[("MALLOC_ARENA_MAX", "8"), ("MALLOC_TRIM_THRESHOLD_", ""), ("MALLOC_CHECK_", "3")]);
    values.extend(own.clone());
    forget_malloc_env(&mut values);
    assert_eq!(values, own);
}

/// The part of `runEngine` for the environment of the process: a program with no own environment gets no ASB value. The user value stays.
#[cfg(unix)]
#[test]
fn a_program_that_the_engine_starts_gets_no_glibc_setting_of_asb() {
    use asb_core::platform::current_env;
    use asb_core::process::{RunOptions, run_command};

    let set = [("MALLOC_ARENA_MAX", "2"), ("MALLOC_TRIM_THRESHOLD_", "7")];
    let name = "memory_trim::a_program_that_the_engine_starts_gets_no_glibc_setting_of_asb";
    if crate::support::in_own_process(name, &set).is_none() {
        return;
    }
    let child = || run_command("/bin/sh", &["-c", "env | grep MALLOC | sort"], &RunOptions::default()).unwrap().stdout;
    assert_eq!(child(), "MALLOC_ARENA_MAX=2\nMALLOC_TRIM_THRESHOLD_=7\n");
    forget_process_malloc_env();
    assert_eq!(child(), "MALLOC_TRIM_THRESHOLD_=7\n");
    let own = current_env();
    assert_eq!((own.get("MALLOC_ARENA_MAX"), own["MALLOC_TRIM_THRESHOLD_"].as_str()), (None, "7"));
}
