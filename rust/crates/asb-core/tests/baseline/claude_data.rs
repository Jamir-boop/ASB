//! `test/claude-data.test.mjs`: the test of `claudeTitle`. The others go with claude-data.

use asb_core::text::claude_title;

#[test]
fn a_claude_title_cut_keeps_whole_emoji() {
    let title = claude_title(&format!("{}😀{}", "x".repeat(136), "y".repeat(9)));
    assert_eq!(title, format!("{}😀...", "x".repeat(136)));
}

/// No baseline test: `mapWithConcurrency` keeps the order of the items and its limit.
#[test]
fn results_come_in_item_order_with_at_most_the_given_calls_at_a_time() {
    use std::sync::{Condvar, Mutex};
    // The running calls, and the most at one time.
    let (calls, changed) = (Mutex::new((0, 0)), Condvar::new());
    let items: Vec<usize> = (0..40).collect();
    let results = asb_core::concurrency::map_with_concurrency(&items, 4, |item, index| {
        let mut now = calls.lock().unwrap();
        now.0 += 1;
        now.1 = now.1.max(now.0);
        changed.notify_all();
        // Each call waits until four ran at one time, so the first one ends after others began.
        let limit = std::time::Duration::from_secs(60);
        now = changed.wait_timeout_while(now, limit, |now| now.1 < 4).unwrap().0;
        now.0 -= 1;
        (index, item * 2)
    });
    assert_eq!(results, items.iter().map(|item| (*item, item * 2)).collect::<Vec<_>>());
    assert_eq!(calls.into_inner().unwrap(), (0, 4));
    assert_eq!(asb_core::concurrency::map_with_concurrency(&items[..3], 0, |item, _| *item), [0, 1, 2]);
    assert!(asb_core::concurrency::map_with_concurrency(&items[..0], 4, |item, _| *item).is_empty());
}

/// No baseline test: Node.js has its threads from its start on, so a process limit that is full does not stop a load.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn a_system_that_gives_no_thread_gives_the_same_results() {
    let results = crate::support::with_refused_call("thread", rustix::io::Errno::AGAIN, || {
        assert!(std::thread::Builder::new().spawn(|| ()).is_err());
        asb_core::concurrency::map_with_concurrency(&[1, 2, 3], 4, |item, index| (index, item * 2))
    });
    assert_eq!(results, [(0, 2), (1, 4), (2, 6)]);
}
